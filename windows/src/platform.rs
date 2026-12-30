use crate::{Config, Res, http::Body, service::Engine};
use hyper::{Request, Response, body::Incoming};
use std::{
    ffi::OsStr,
    io,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    pin::Pin,
    process::Command,
    ptr::{null, null_mut},
    sync::Arc,
    task::{Context, Poll, ready},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, PipeMode, ServerOptions},
};
use windows_service::{
    define_windows_service,
    service::*,
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::Win32::{Foundation::*, Security::Authorization::*, Security::*, Storage::FileSystem::*, System::SystemInformation::*, System::Threading::*, UI::Shell::*, UI::WindowsAndMessaging::*};
use winreg::{RegKey, enums::*};

/// What `cr8 engine status` says when there is no engine.
pub fn stopped() -> &'static str {
    "stopped (starts on the next command)"
}
/// The window's program, inside the folder `window`.
pub const WINDOW: &str = "Cr8.exe";
pub const TAR: &str = r"C:\Windows\System32\tar.exe";
const SERVICE: &str = "Cr8";
const SHORTCUT: &str = r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Cr8.lnk";


pub fn default_sock() -> String {
    r"\\.\pipe\cr8".into()
}
pub fn default_install_dir() -> PathBuf {
    r"C:\Program Files\Cr8".into()
}
pub fn default_data() -> PathBuf {
    r"C:\ProgramData\Cr8".into()
}
pub use crate::windows_engine::layer::{file_inside, folder_inside};
pub fn hide_window(cmd: &mut tokio::process::Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}
fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// A named pipe whose sending side can be closed on its own, as `echo hi | cr8 run -i ...` needs.
/// Docker's convention for that on Windows is an empty message. Both ends must read in message mode:
/// a byte-mode read can merge the last data with the empty message, and the end is lost.
pub struct Pipe<T>(T);

impl<T: AsyncRead + Unpin> AsyncRead for Pipe<T> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Pipe<T> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(Pin::new(&mut self.0).poll_write(cx, &[]))?;
        Poll::Ready(Ok(()))
    }
}

pub async fn dial(path: &str) -> io::Result<Pipe<NamedPipeClient>> {
    loop {
        match ClientOptions::new().pipe_mode(PipeMode::Message).open(path) {
            // Every instance is taken for the moment between two accepts.
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => tokio::time::sleep(Duration::from_millis(5)).await,
            r => return r.map(Pipe),
        }
    }
}

pub struct Listener {
    path: String,
    descriptor: PSECURITY_DESCRIPTOR,
    next: NamedPipeServer,
}
// SAFETY: the descriptor is written once in bind() and only read afterwards.
unsafe impl Send for Listener {}

impl Listener {
    pub fn bind(path: &str, owner: &str) -> Res<Self> {
        if !owner.starts_with("S-1-") || !owner.bytes().all(|b| b.is_ascii_digit() || b == b'S' || b == b'-') {
            return Err(format!("{owner:?} is not a Windows user id").into());
        }
        // Only the system, admins and the user who installed Cr8 may connect.
        let sddl = wide(format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{owner})"));
        let mut descriptor = null_mut();
        // SAFETY: both pointers are valid for the call; the descriptor is kept for the life of the service.
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, null_mut()) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let next = Self::instance(path, descriptor, true).map_err(|e| format!("Cr8 is already running, or its pipe is taken: {e}"))?;
        Ok(Listener { path: path.into(), descriptor, next })
    }

    fn instance(path: &str, descriptor: PSECURITY_DESCRIPTOR, first: bool) -> io::Result<NamedPipeServer> {
        let mut attrs = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor, bInheritHandle: 0 };
        // SAFETY: attrs points to a valid SECURITY_ATTRIBUTES for the whole call.
        unsafe { ServerOptions::new().first_pipe_instance(first).pipe_mode(PipeMode::Message).in_buffer_size(65536).out_buffer_size(65536).create_with_security_attributes_raw(path, (&raw mut attrs).cast()) }
    }

    pub async fn accept(&mut self) -> io::Result<Pipe<NamedPipeServer>> {
        let connected = self.next.connect().await;
        let fresh = Self::instance(&self.path, self.descriptor, false)?;
        let pipe = std::mem::replace(&mut self.next, fresh);
        connected.map(|()| Pipe(pipe))
    }
}

define_windows_service!(ffi_service_main, service_main);

pub fn run_daemon(cfg: Config) -> Res<u8> {
    const NOT_STARTED_BY_WINDOWS: i32 = ERROR_FAILED_SERVICE_CONTROLLER_CONNECT as i32;
    match service_dispatcher::start(SERVICE, ffi_service_main) {
        Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(NOT_STARTED_BY_WINDOWS) => {
            crate::runtime().block_on(crate::service::serve(cfg, async { drop(tokio::signal::ctrl_c().await) }))?;
        }
        r => r?,
    }
    Ok(0)
}

fn service_main(_: Vec<std::ffi::OsString>) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = std::sync::Mutex::new(Some(tx));
    let Ok(handle) = service_control_handler::register(SERVICE, move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            tx.lock().unwrap().take().map(|t| t.send(()));
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    }) else {
        return;
    };
    let state = |current_state, code| {
        let _ = handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state,
            controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            exit_code: ServiceExitCode::ServiceSpecific(code),
            checkpoint: 0,
            wait_hint: Duration::from_secs(30),
            process_id: None,
        });
    };
    state(ServiceState::Running, 0);
    let result = crate::runtime().block_on(crate::service::serve(crate::load_config(&[]), async {
        let _ = rx.await;
        state(ServiceState::StopPending, 0);
    }));
    state(ServiceState::Stopped, result.is_err() as u32);
}

pub fn current_owner() -> String {
    let out = Command::new(r"C:\Windows\System32\whoami.exe").args(["/user", "/fo", "csv", "/nh"]).creation_flags(CREATE_NO_WINDOW).output();
    out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().rsplit('"').nth(1).map(str::to_owned)).unwrap_or_default()
}

pub fn is_admin() -> bool {
    // SAFETY: no arguments.
    unsafe { IsUserAnAdmin() != 0 }
}

/// Runs this program again behind the Windows admin prompt, in its own window.
pub fn elevate(args: &[&str]) -> Res<()> {
    if args.iter().any(|a| a.contains('"')) {
        return Err("quotes are not allowed here".into());
    }
    // A backslash before a closing quote would escape it, as in "D:\".
    let line = args.iter().map(|a| format!("\"{a}{}\"", if a.ends_with('\\') { "\\" } else { "" })).collect::<Vec<_>>().join(" ");
    let (verb, exe, line) = (wide("runas"), wide(std::env::current_exe()?), wide(line));
    // SAFETY: all strings are NUL-terminated and outlive the call.
    if unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), exe.as_ptr(), line.as_ptr(), null(), SW_SHOWNORMAL) } as usize <= 32 {
        return Err("admin rights are needed for this".into());
    }
    println!("Continuing in the new admin window.");
    Ok(())
}

pub fn stop_service() -> Res<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let Ok(s) = manager.open_service(SERVICE, ServiceAccess::STOP | ServiceAccess::QUERY_STATUS) else {
        return Ok(()); // not installed yet
    };
    let _ = s.stop();
    for _ in 0..80 {
        if s.query_status()?.current_state == ServiceState::Stopped {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err("the Cr8 service did not stop".into())
}

pub fn install(dir: &Path) -> Res<()> {
    let feature = if is_home() { "VirtualMachinePlatform" } else { "Containers" };
    println!("Turning on the Windows feature {feature}...");
    let dism = Command::new(r"C:\Windows\System32\dism.exe").args(["/online", "/enable-feature", &format!("/featurename:{feature}"), "/all", "/norestart", "/quiet"]).status()?;
    let restart = dism.code() == Some(3010);
    if !dism.success() && !restart {
        return Err(format!("could not turn on {feature} ({dism}). Details are in C:\\Windows\\Logs\\DISM\\dism.log").into());
    }
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;
    let access = ServiceAccess::START | ServiceAccess::CHANGE_CONFIG;
    let service = manager.open_service(SERVICE, access).or_else(|_| {
        let info = ServiceInfo {
            name: SERVICE.into(),
            display_name: SERVICE.into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: dir.join("cr8.exe"),
            launch_arguments: vec!["daemon".into()],
            dependencies: vec![],
            account_name: None,
            account_password: None,
        };
        manager.create_service(&info, access)
    })?;
    let retry = ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(2) };
    service.update_failure_actions(ServiceFailureActions { reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(3600)), reboot_msg: None, command: None, actions: Some(vec![retry]) })?;
    edit_path(dir, true)?;
    let script = "$l=(New-Object -ComObject WScript.Shell).CreateShortcut($env:CR8_LNK); $l.TargetPath=$env:CR8_EXE; $l.Save()";
    powershell(script).env("CR8_LNK", SHORTCUT).env("CR8_EXE", crate::window(dir)).status()?;
    if restart {
        println!("\nInstalled. Restart Windows once to finish turning on {feature}. Cr8 starts by itself after that.");
        return Ok(());
    }
    service.start::<&str>(&[])?;
    println!("\nInstalled and running.");
    Ok(())
}

pub fn uninstall(dir: &Path) -> Res<()> {
    stop_service()?;
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    if let Ok(s) = manager.open_service(SERVICE, ServiceAccess::DELETE) {
        s.delete()?;
    }
    if system_library_exists("computenetwork.dll") {
        crate::windows_engine::remove_network();
    }
    let _ = std::fs::remove_file(SHORTCUT);
    edit_path(dir, false)?;
    let _ = std::fs::remove_dir_all(dir.join("engine"));
    let _ = std::fs::remove_dir_all(dir.join("window"));
    let _ = std::fs::remove_dir_all(dir.join("vm"));
    let _ = std::fs::remove_file(dir.join("machine.log"));
    // A program cannot delete itself while it runs, so Windows removes what is left at the next restart.
    for p in [dir.join("config.json"), dir.join("Cr8.exe"), dir.join("cr8.exe"), dir.to_path_buf()] {
        if std::fs::remove_file(&p).is_err() {
            // SAFETY: the path is NUL-terminated; a null target means delete at restart.
            unsafe { MoveFileExW(wide(&p).as_ptr(), null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
        }
    }
    Ok(())
}

fn edit_path(dir: &Path, add: bool) -> Res<()> {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment", KEY_READ | KEY_WRITE)?;
    let dir = dir.to_str().ok_or("bad install folder")?;
    let old: String = key.get_value("Path")?; // winreg leaves %SystemRoot% and friends as they are
    let mut parts: Vec<_> = old.split(';').filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(dir)).collect();
    if add {
        parts.push(dir);
    }
    let bytes: Vec<u8> = wide(parts.join(";")).iter().flat_map(|c| c.to_le_bytes()).collect();
    key.set_raw_value("Path", &winreg::RegValue { bytes, vtype: REG_EXPAND_SZ })?;
    // SAFETY: the string outlives the call, which waits at most two seconds.
    unsafe { SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, wide("Environment").as_ptr() as isize, SMTO_ABORTIFHUNG, 2000, null_mut()) };
    Ok(())
}


fn powershell(script: &str) -> Command {
    let mut c = Command::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
    c.args(["-NoProfile", "-Command", script]).creation_flags(CREATE_NO_WINDOW);
    c
}

/// Whether a file that only comes with a Windows feature is there.
pub fn system_library_exists(name: &str) -> bool {
    Path::new(r"C:\Windows\System32").join(name).exists()
}

/// Windows Home, which does not allow containers of its own.
pub fn is_home() -> bool {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    key.and_then(|k| k.get_value::<String, _>("EditionID")).is_ok_and(|e| e.starts_with("Core"))
}

pub fn build_number() -> u32 {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    key.and_then(|k| k.get_value::<String, _>("CurrentBuild")).ok().and_then(|b| b.parse().ok()).unwrap_or(0)
}

pub fn kernel_version() -> String {
    format!("10.0.{}", build_number())
}

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

pub fn memory_total() -> u64 {
    // SAFETY: the struct is plain data and knows its own size.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        GlobalMemoryStatusEx(&mut m);
        m.ullTotalPhys
    }
}

pub fn random_token() -> Res<String> {
    #[link(name = "bcryptprimitives", kind = "raw-dylib")]
    unsafe extern "system" {
        fn ProcessPrng(data: *mut u8, len: usize) -> i32;
    }
    let mut b = [0u8; 24];
    // SAFETY: the buffer is valid for its whole length. ProcessPrng is documented to always succeed.
    unsafe { ProcessPrng(b.as_mut_ptr(), b.len()) };
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn port_blocked(port: u16) -> Option<String> {
    let out = Command::new(r"C:\Windows\System32\netsh.exe").args(["int", "ipv4", "show", "excludedportrange", "protocol=tcp"]).creation_flags(CREATE_NO_WINDOW).output().ok()?;
    if let Some((a, b)) = reserved_range(&String::from_utf8_lossy(&out.stdout), port) {
        return Some(format!("Windows has reserved ports {a}-{b}, so programs cannot use {port}. Pick another port, or restart Windows: these ranges often move."));
    }
    let script = format!("Get-NetTCPConnection -State Listen -LocalPort {port} -ErrorAction SilentlyContinue | Select-Object -First 1 | ForEach-Object {{ \"$((Get-Process -Id $_.OwningProcess).Name) (process $($_.OwningProcess))\" }}");
    let who = String::from_utf8_lossy(&powershell(&script).output().ok()?.stdout).trim().to_owned();
    if who.is_empty() { None } else { Some(format!("Port {port} is used by {who}.")) }
}

fn reserved_range(netsh: &str, port: u16) -> Option<(u16, u16)> {
    netsh.lines().find_map(|l| {
        let mut n = l.split_whitespace().map_while(|w| w.parse().ok());
        let range = (n.next()?, n.next()?);
        (range.0..=range.1).contains(&port).then_some(range)
    })
}

/// The feature is on, but Windows puts its files in place only at the next restart.
pub fn restart_needed() -> bool {
    !system_library_exists(if is_home() { "vmcompute.dll" } else { r"containers\wsc.def" }) && RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending").is_ok()
}

pub fn checks() -> Vec<String> {
    // InstallState 1 means enabled.
    let feature = if is_home() { "VirtualMachinePlatform" } else { "Containers" };
    let out = powershell(&format!("(Get-CimInstance Win32_OptionalFeature -Filter \"Name='{feature}'\").InstallState")).output();
    match out {
        Ok(o) if String::from_utf8_lossy(&o.stdout).trim() == "1" => if restart_needed() { vec![format!("Restart Windows once to finish turning on its feature {feature}.")] } else { vec![] },
        _ => vec![format!("Windows' feature {feature} is off. Run cr8 install, then restart Windows.")],
    }
}

pub async fn wake() -> Res<()> {
    Ok(()) // Windows starts the service
}


pub fn on_request() {}

pub fn serving(engine: &Arc<Engine>) -> Res<()> {
    if is_home() {
        tokio::spawn(crate::engine::doze(engine.clone()));
    }
    Ok(())
}
/// The service in the machine is next to the data, so on Windows Home it answers all but what starts and stops it.
pub async fn before(engine: &Arc<Engine>, req: Request<Incoming>) -> Result<Response<Body>, Box<Request<Incoming>>> {
    if !is_home() || !engine.cfg.attach.is_empty() || req.uri().path().starts_with("/_cr8/engine/") {
        return Err(req.into());
    }
    if req.uri().path() == "/_cr8/settings" {
        return Ok(crate::settings::handle(engine, req).await.map_or_else(|e| crate::http::fail(hyper::StatusCode::CONFLICT, e), |v| crate::http::reply(&v)));
    }
    Ok(match crate::engine::machine(engine).await {
        Ok(m) => m.handle(req).await,
        Err(e) => crate::http::fail(hyper::StatusCode::BAD_GATEWAY, e),
    })
}
/// On Windows Home the machine makes the connection, because its networks are not those of Windows.
pub async fn reach(engine: &Arc<Engine>, ip: &str, port: u16) -> Res<Box<dyn crate::http::Io>> {
    if is_home() && engine.cfg.attach.is_empty() {
        return Ok(Box::new(crate::lines::reach(&*crate::engine::machine(engine).await?, ip, port).await?));
    }
    Ok(Box::new(tokio::net::TcpStream::connect((ip, port)).await?))
}
pub use crate::engine::visit;
pub fn closing() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_ports() {
        let text = "Start Port    End Port\n----------    --------\n      5357        5357\n     50000       50059     *\n";
        assert_eq!(reserved_range(text, 50010), Some((50000, 50059)));
        assert_eq!(reserved_range(text, 5432), None);
    }

    #[test]
    fn owner_is_a_sid() {
        assert!(current_owner().starts_with("S-1-"), "{}", current_owner());
    }

    /// Closing one direction must reach the other side and leave the way back open.
    #[test]
    fn half_close() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        crate::runtime().block_on(async {
            for size in [2usize, 300_000] {
                let path = format!(r"\\.\pipe\cr8-half-{}-{size}", std::process::id());
                let mut l = Listener::bind(&path, &current_owner()).unwrap();
                let (server, client) = tokio::join!(l.accept(), dial(&path));
                let (mut server, mut client) = (server.unwrap(), client.unwrap());
                let there = async {
                    client.write_all(&vec![1; size]).await.unwrap();
                    client.shutdown().await.unwrap();
                };
                let mut got = Vec::new();
                let r = tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(there, server.read_to_end(&mut got)) }).await;
                assert!(r.is_ok(), "client to server, {size}: end lost after {} bytes", got.len());
                server.write_all(b"ok").await.unwrap();
                server.shutdown().await.unwrap();
                let mut back = Vec::new();
                let r = tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut back)).await;
                assert!(r.is_ok() && back == b"ok" && got.len() == size, "server to client, {size}: {back:?}");
            }
        });
    }
}
