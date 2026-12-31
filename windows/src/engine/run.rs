//! Runs containers through the Host Compute Service, the part of Windows that isolates processes from each other.
use super::layer::check;
use crate::Res;
use serde_json::{Value, json};
use std::{
    os::windows::io::RawHandle,
    ptr::{null, null_mut},
};
use tokio::net::windows::named_pipe::NamedPipeClient;
use windows_sys::Win32::{Foundation::*, System::HostComputeSystem::*};
use windows_sys::core::{HRESULT, PWSTR};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Takes over a string Windows allocated.
pub fn take_text(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: Windows gives us a NUL-terminated string that we own and must free with LocalFree.
    unsafe {
        let len = (0..).take_while(|i| *p.add(*i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        LocalFree(p.cast());
        s
    }
}

/// Starts an operation, waits for it, and turns its report into JSON or a readable error.
fn operate(what: &str, seconds: u32, info: Option<&mut HCS_PROCESS_INFORMATION>, start: impl FnOnce(HCS_OPERATION) -> HRESULT) -> Res<Value> {
    // SAFETY: the operation lives until the end of this block; out pointers are to live locals.
    let (hr, doc) = unsafe {
        let op = HcsCreateOperation(null(), None);
        let mut hr = start(op);
        let mut doc = null_mut();
        if hr >= 0 {
            hr = match info {
                Some(i) => HcsWaitForOperationResultAndProcessInfo(op, seconds * 1000, i, &mut doc),
                None => HcsWaitForOperationResult(op, seconds * 1000, &mut doc),
            };
        } else {
            HcsGetOperationResult(op, &mut doc);
        }
        HcsCloseOperation(op);
        (hr, take_text(doc))
    };
    let v: Value = serde_json::from_str(&doc).unwrap_or_default();
    match (check(what, hr), v["ErrorMessage"].as_str()) {
        (Ok(()), _) => Ok(v),
        (Err(e), Some(more)) if !more.trim().is_empty() => Err(format!("{e} {}", more.trim()).into()),
        (Err(e), _) => Err(e),
    }
}

/// A running container. Windows ends it when this is dropped, so nothing outlives the engine unnoticed.
pub struct System(HCS_SYSTEM);
// SAFETY: the Host Compute Service accepts its handles from any thread.
unsafe impl Send for System {}
unsafe impl Sync for System {}
impl Drop for System {
    fn drop(&mut self) {
        // SAFETY: closed once.
        unsafe { HcsCloseComputeSystem(self.0) };
    }
}

impl System {
    pub fn start(id: &str, config: Value) -> Res<System> {
        let (id, doc) = (wide(id), wide(&config.to_string()));
        let mut h = null_mut();
        // SAFETY: both strings are NUL-terminated and outlive the call.
        let mut create = || operate("creating the container failed", 120, None, |op| unsafe { HcsCreateComputeSystem(id.as_ptr(), doc.as_ptr(), op, null(), &mut h) });
        let mut created = create();
        // Windows can answer "Incorrect function" when several containers are made at the same time.
        for wait in [100, 300, 900] {
            match &created {
                Err(e) if e.to_string().contains("-2147024895") => {
                    // TEMPORARY, to find the cause
                    use std::io::Write;
                    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(r"C:\Windows\Temp\cr8-retry.txt") {
                        let _ = writeln!(f, "{:?} wait {wait}: {e} {}", std::time::SystemTime::now(), config["Container"]["MappedDirectories"]);
                    }
                }
                _ => break,
            }
            std::thread::sleep(std::time::Duration::from_millis(wait));
            created = create();
        }
        let sys = System(h);
        if let Err(e) = created {
            if h.is_null() {
                std::mem::forget(sys);
            }
            return Err(e);
        }
        // SAFETY: the handle is valid; null options are allowed.
        if let Err(e) = operate("starting the container failed", 120, None, |op| unsafe { HcsStartComputeSystem(sys.0, op, null()) }) {
            sys.end();
            return Err(e);
        }
        Ok(sys)
    }

    /// Adds something to a running machine, or takes it away.
    pub fn modify(&self, what: Value) -> Res<()> {
        let doc = wide(&what.to_string());
        // SAFETY: the document is NUL-terminated and outlives the call; without an identity the service's own is used.
        operate("changing the machine failed", 30, None, |op| unsafe { HcsModifyComputeSystem(self.0, op, doc.as_ptr(), null_mut()) }).map(drop)
    }

    /// Ends every process inside.
    pub fn end(&self) {
        // SAFETY: the handle is valid; ending a container that already ended only returns an error.
        let _ = operate("", 30, None, |op| unsafe { HcsTerminateComputeSystem(self.0, op, null()) });
    }

    pub fn pause(&self, _on: bool) -> Res<()> {
        Err("Windows can only pause containers that are virtual machines, and Cr8 does not use those".into())
    }

    fn query(&self, kind: &str) -> Res<Value> {
        let q = wide(&json!({ "PropertyTypes": [kind] }).to_string());
        // SAFETY: the query is NUL-terminated and outlives the call.
        operate("reading the container's state failed", 10, None, |op| unsafe { HcsGetComputeSystemProperties(self.0, op, q.as_ptr()) })
    }

    /// Whether it runs, and what Windows knows it by.
    pub fn state(&self) -> Res<Value> {
        // SAFETY: the handle is valid; without a query Windows gives the basic facts.
        operate("reading the machine's state failed", 10, None, |op| unsafe { HcsGetComputeSystemProperties(self.0, op, null()) })
    }

    pub fn statistics(&self) -> Res<Value> {
        Ok(self.query("Statistics")?["Statistics"].take())
    }

    pub fn processes(&self) -> Res<Value> {
        Ok(self.query("ProcessList")?["ProcessList"].take())
    }

    pub fn run(&self, spec: &Spec) -> Res<(Process, Pipes)> {
        let doc = json!({
            "CommandLine": spec.command_line, "User": spec.user, "WorkingDirectory": spec.dir, "Environment": spec.env,
            "EmulateConsole": spec.tty, "ConsoleSize": [spec.size.0, spec.size.1],
            "CreateStdInPipe": spec.stdin, "CreateStdOutPipe": true, "CreateStdErrPipe": !spec.tty,
        });
        let doc = wide(&doc.to_string());
        let (mut h, mut info) = (null_mut(), HCS_PROCESS_INFORMATION::default());
        // SAFETY: the document is NUL-terminated and outlives the call; h receives the new handle.
        let r = operate(&format!("starting {:?} failed", spec.command_line), 120, Some(&mut info), |op| unsafe { HcsCreateProcess(self.0, doc.as_ptr(), op, null(), &mut h) });
        let process = Process { handle: h, id: info.ProcessId };
        if h.is_null() {
            std::mem::forget(process);
            return Err(r.err().unwrap_or("Windows returned no process".into()));
        }
        r?;
        // SAFETY: these handles are new, ours alone, and opened for asynchronous use.
        let pipe = |h: HANDLE| if h.is_null() { None } else { unsafe { NamedPipeClient::from_raw_handle(h as RawHandle) }.ok() };
        Ok((process, Pipes { stdin: pipe(info.StdInput), stdout: pipe(info.StdOutput), stderr: pipe(info.StdError) }))
    }
}

pub type Line = String;

/// `ready`: some images carry a command line that is already quoted.
pub fn line(args: &[String], ready: bool) -> Line {
    if ready { args.join(" ") } else { super::command_line(args) }
}

pub struct Spec {
    pub command_line: Line,
    pub user: String,
    pub dir: String,
    pub env: Value,
    pub tty: bool,
    pub stdin: bool,
    /// Rows, columns.
    pub size: (u64, u64),
}

pub struct Pipes {
    pub stdin: Option<NamedPipeClient>,
    pub stdout: Option<NamedPipeClient>,
    pub stderr: Option<NamedPipeClient>,
}

pub struct Process {
    handle: HCS_PROCESS,
    pub id: u32,
}
// SAFETY: as for System.
unsafe impl Send for Process {}
unsafe impl Sync for Process {}
impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: closed once.
        unsafe { HcsCloseProcess(self.handle) };
    }
}

impl Process {
    /// Blocks until the process ends and returns its exit code.
    pub fn wait(&self) -> i64 {
        let mut doc = null_mut();
        // SAFETY: the handle is valid for as long as self is.
        unsafe { HcsWaitForProcessExit(self.handle, u32::MAX, &mut doc) };
        let v: Value = serde_json::from_str(&take_text(doc)).unwrap_or_default();
        v["ExitCode"].as_i64().or_else(|| self.exit_code()).unwrap_or(255)
    }

    fn exit_code(&self) -> Option<i64> {
        // SAFETY: the handle is valid; a null query asks for everything.
        operate("", 10, None, |op| unsafe { HcsGetProcessProperties(self.handle, op, null()) }).ok()?["ExitCode"].as_i64()
    }

    fn modify(&self, change: Value) -> Res<()> {
        let doc = wide(&change.to_string());
        // SAFETY: the document is NUL-terminated and outlives the call.
        operate("changing the process failed", 10, None, |op| unsafe { HcsModifyProcess(self.handle, op, doc.as_ptr()) }).map(drop)
    }

    pub fn resize(&self, rows: u64, columns: u64) -> Res<()> {
        self.modify(json!({ "Operation": "ConsoleSize", "ConsoleSize": { "Height": rows, "Width": columns } }))
    }

    pub fn close_stdin(&self) {
        let _ = self.modify(json!({ "Operation": "CloseHandle", "CloseHandle": { "Handle": "StdIn" } }));
    }

    /// Asks politely, the way Windows does at shutdown. Returns false if the process cannot be asked.
    pub fn ask_to_stop(&self, _signal: &str) -> bool {
        let doc = wide(r#"{"Signal":"CtrlShutdown"}"#);
        // SAFETY: the document is NUL-terminated and outlives the call.
        operate("", 10, None, |op| unsafe { HcsSignalProcess(self.handle, op, doc.as_ptr()) }).is_ok()
    }

    pub fn kill(&self) {
        // SAFETY: the handle is valid; null options are allowed.
        let _ = operate("", 10, None, |op| unsafe { HcsTerminateProcess(self.handle, op, null()) });
    }
}
