//! Runs containers with the kernel's own tools: namespaces keep them apart, control groups limit and count them.
use super::{allow, child, devices::Gifts, sys::*};
use crate::Res;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, Interest, unix::AsyncFd},
    net::unix::pipe,
};

/// One program to run, already checked by the engine.
#[derive(Serialize, Deserialize)]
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
pub type Line = Vec<String>;

pub fn line(args: &[String], _escaped: bool) -> Line {
    args.to_vec()
}

/// What every process of a container may do.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Sandbox {
    /// Capabilities as a bit mask.
    pub rights: u64,
    pub privileged: bool,
    pub filter: bool,
    pub no_new_rights: bool,
    pub limits: Vec<(u32, u64, u64)>,
    pub oom: Option<i64>,
    pub groups: Vec<String>,
}

/// How a container is set up before its program starts.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Setup {
    pub root: PathBuf,
    /// The namespaces to create, as clone flags.
    pub namespaces: i32,
    pub network: Option<RawFd>,
    /// A process of another container, to be among its processes.
    pub processes: Option<RawFd>,
    pub hostname: String,
    pub mounts: Vec<Mount>,
    pub devices: Vec<DeviceFile>,
    /// More that may be opened, as `--device-cgroup-rule` has it.
    pub device_rules: Vec<String>,
    /// What Cr8 hands out itself, by the path in the container.
    pub gifts: std::collections::BTreeMap<String, super::devices::Gift>,
    pub shm: u64,
    pub settings: Vec<(String, String)>,
    pub read_only: bool,
    pub init: bool,
}

/// A device file or a folder of them.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct DeviceFile {
    pub source: String,
    pub target: String,
    /// See allow.rs.
    pub access: u32,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Mount {
    /// Nothing means a folder in memory.
    pub source: Option<PathBuf>,
    pub target: String,
    pub read_only: bool,
    pub devices: bool,
    pub propagation: u64,
    pub options: String,
    /// Users and groups that change places: the container's own, and the owner of the folder.
    pub owners: Option<((u32, u32), (u32, u32))>,
}

/// What the engine hands to the small process that becomes the container.
#[derive(Serialize, Deserialize)]
pub struct Job {
    pub cgroup: PathBuf,
    pub sandbox: Sandbox,
    pub process: Spec,
    pub setup: Option<Setup>,
    /// A process whose namespaces to join.
    pub join: Option<RawFd>,
}

/// Everything `System::start` needs.
pub struct Plan {
    pub sandbox: Sandbox,
    pub setup: Setup,
    /// Kept open for as long as the container runs. None: this computer's own network.
    pub network: Option<Arc<OwnedFd>>,
    pub processes: Option<Arc<OwnedFd>>,
    /// Control group files and what to write to them.
    pub limits: Vec<(&'static str, String)>,
}

/// Our part of the control group tree.
fn groups() -> Res<&'static PathBuf> {
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    if let Some(b) = BASE.get() {
        return Ok(b);
    }
    let top = Path::new("/sys/fs/cgroup");
    let own = std::fs::read_to_string("/proc/self/cgroup")?;
    let own = own.lines().find_map(|l| l.strip_prefix("0::")).filter(|_| top.join("cgroup.controllers").exists());
    let base = top.join(own.ok_or("this Linux uses the old control groups. Cr8 needs version 2, the default since about 2021")?.trim_start_matches('/'));
    // A group that hands out limits may not hold processes itself, so the service moves into a group next to the containers.
    let (service, containers) = (base.join("service"), base.join("containers"));
    for d in [&service, &containers] {
        at(std::fs::create_dir_all(d), format_args!("{} (containers need root)", d.display()))?;
    }
    at(std::fs::write(service.join("cgroup.procs"), std::process::id().to_string()), "moving the service to its own control group")?;
    // Inside the machine on a Mac: files that the engine downloads and unpacks may only fill this much memory. macOS never
    // takes back what Linux has used once, so a large image would otherwise cost its size in memory until the machine stops.
    if crate::guest::is_guest()
        && let Err(e) = std::fs::write(base.join("cgroup.subtree_control"), "+memory").and_then(|()| std::fs::write(service.join("memory.high"), "384M"))
    {
        eprintln!("the engine's file cache has no limit: {e}");
    }
    for d in [&base, &containers] {
        for c in std::fs::read_to_string(d.join("cgroup.controllers"))?.split_whitespace() {
            if let Err(e) = std::fs::write(d.join("cgroup.subtree_control"), format!("+{c}")) {
                eprintln!("limits of type {c} are not available: {e}");
            }
        }
    }
    Ok(BASE.get_or_init(|| containers))
}

/// Checks that this computer can run containers, and ends whatever a crash left running.
pub fn prepare() -> Res<()> {
    rootless(); // remembers the answer, which it could not read from inside another root folder
    for d in std::fs::read_dir(groups()?)?.flatten().filter(|d| d.path().is_dir()) {
        end_group(&d.path());
    }
    program().map(drop)
}

fn end_group(dir: &Path) {
    let _ = std::fs::write(dir.join("cgroup.kill"), "1");
    // The kernel needs a moment to take the processes apart, usually far less than a millisecond.
    let (begin, mut wait) = (std::time::Instant::now(), Duration::from_micros(100));
    while begin.elapsed() < Duration::from_secs(1) {
        remove_groups(dir);
        if !dir.exists() {
            return;
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_millis(5));
    }
}

fn remove_groups(dir: &Path) {
    for d in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|d| d.path().is_dir()) {
        remove_groups(&d.path());
    }
    let _ = std::fs::remove_dir(dir);
}

/// This program behind a read-only mount of its own. Containers are started from it, so they can never change the
/// real file, and it needs no memory for a second copy.
fn program() -> Res<&'static OwnedFd> {
    static COPY: OnceLock<OwnedFd> = OnceLock::new();
    if let Some(c) = COPY.get() {
        return Ok(c);
    }
    let mounted = tree(Path::new("/proc/self/exe")).and_then(|t| restrict(t.as_raw_fd(), "", READ_ONLY, 0, false).map(|()| t));
    let copy = mounted.or_else(|_| sealed("cr8", &std::fs::read("/proc/self/exe")?))?;
    Ok(COPY.get_or_init(|| copy))
}

/// A running container.
pub struct System {
    group: PathBuf,
    plan: Plan,
    /// The process everything else in the container belongs to.
    main: OnceLock<Arc<OwnedFd>>,
}

impl System {
    pub fn start(id: &str, plan: Plan) -> Res<System> {
        let group = groups()?.join(id);
        end_group(&group);
        std::fs::create_dir(&group)?;
        let s = System { group, plan, main: OnceLock::new() };
        s.limit(&s.plan.limits).and_then(|()| s.allow(&s.plan.setup.gifts)).inspect_err(|_| s.end())?;
        Ok(s)
    }

    /// Decides which devices can be opened in here: its own, and these.
    pub fn allow(&self, gifts: &Gifts) -> Res<()> {
        // Without full root the kernel takes no such list, and then nobody in here can make device files either.
        if self.plan.sandbox.privileged || rootless() { Ok(()) } else { allow::apply(&self.group, &self.plan.setup, gifts) }
    }

    pub fn limit(&self, limits: &[(&str, String)]) -> Res<()> {
        for (file, value) in limits {
            match std::fs::write(self.group.join(file), value) {
                // Some kernels do not count swap; then there is nothing to limit.
                Err(e) if *file == "memory.swap.max" => eprintln!("swap limit: {e}"),
                r => at(r, format_args!("setting the limit {file} to {value}"))?,
            }
        }
        Ok(())
    }

    /// Ends every process inside.
    pub fn end(&self) {
        end_group(&self.group);
    }

    pub fn pause(&self, on: bool) -> Res<()> {
        at(std::fs::write(self.group.join("cgroup.freeze"), if on { "1" } else { "0" }), "pausing")
    }

    /// Returns once every process stands still, which the kernel only says afterwards.
    pub fn pause_and_wait(&self) -> Res<()> {
        self.pause(true)?;
        for _ in 0..5000 {
            if self.read("cgroup.events").lines().any(|l| l == "frozen 1") {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.pause(false)?;
        Err("the container could not be paused".into())
    }

    pub fn network(&self) -> Option<Arc<OwnedFd>> {
        self.plan.network.clone()
    }

    pub fn main(&self) -> Res<&Arc<OwnedFd>> {
        self.main.get().ok_or("the container is still starting".into())
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.group.join(file)).unwrap_or_default()
    }

    /// Whether the kernel ended something in here because the memory limit was reached.
    pub fn out_of_memory(&self) -> bool {
        self.read("memory.events").lines().any(|l| l.strip_prefix("oom_kill ").is_some_and(|n| n != "0"))
    }

    pub fn processes(&self) -> Vec<String> {
        fn collect(dir: &Path, out: &mut Vec<String>) {
            out.extend(std::fs::read_to_string(dir.join("cgroup.procs")).unwrap_or_default().lines().map(str::to_owned));
            for d in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|d| d.path().is_dir()) {
                collect(&d.path(), out);
            }
        }
        let mut out = vec![];
        collect(&self.group, &mut out);
        out
    }

    /// In the form Docker uses for Linux containers.
    pub fn statistics(&self) -> Res<Value> {
        let table = |file: &str| Value::Object(self.read(file).lines().filter_map(|l| l.split_once(' ')).map(|(k, v)| (k.into(), json!(v.parse::<u64>().unwrap_or(0)))).collect());
        let number = |file: &str| self.read(file).trim().parse::<u64>().ok();
        let (cpu, memory) = (table("cpu.stat"), table("memory.stat"));
        let time = |k: &str| cpu[k].as_u64().unwrap_or(0) * 1000;
        // All processors together: the first line of /proc/stat, in hundredths of a second.
        let stat = std::fs::read_to_string("/proc/stat")?;
        let total: u64 = stat.lines().next().unwrap_or("").split_whitespace().skip(1).take(8).filter_map(|n| n.parse::<u64>().ok()).sum();
        let mut io = vec![];
        for l in self.read("io.stat").lines() {
            let mut words = l.split(' ');
            let Some((major, minor)) = words.next().and_then(|d| d.split_once(':')) else { continue };
            for (op, key) in [("read", "rbytes"), ("write", "wbytes")] {
                let n = l.split(' ').find_map(|w| w.strip_prefix(key)?.strip_prefix('=')?.parse::<u64>().ok()).unwrap_or(0);
                io.push(json!({ "major": major.parse::<u64>().unwrap_or(0), "minor": minor.parse::<u64>().unwrap_or(0), "op": op, "value": n }));
            }
        }
        let mut networks = serde_json::Map::new();
        if self.plan.network.is_some()
            && let Some(pid) = self.processes().first()
        {
            for l in std::fs::read_to_string(format!("/proc/{pid}/net/dev")).unwrap_or_default().lines().skip(2) {
                let Some((name, rest)) = l.split_once(':') else { continue };
                let n: Vec<u64> = rest.split_whitespace().filter_map(|n| n.parse().ok()).collect();
                if name.trim() != "lo" && n.len() >= 12 {
                    networks.insert(name.trim().into(), json!({ "rx_bytes": n[0], "rx_packets": n[1], "rx_errors": n[2], "rx_dropped": n[3], "tx_bytes": n[8], "tx_packets": n[9], "tx_errors": n[10], "tx_dropped": n[11] }));
                }
            }
        }
        let limit = number("memory.max").unwrap_or_else(crate::platform::memory_total);
        Ok(json!({
            "cpu_stats": { "cpu_usage": { "total_usage": time("usage_usec"), "usage_in_kernelmode": time("system_usec"), "usage_in_usermode": time("user_usec") }, "system_cpu_usage": total * 10_000_000, "online_cpus": std::thread::available_parallelism()?.get(),
                "throttling_data": { "periods": cpu["nr_periods"], "throttled_periods": cpu["nr_throttled"], "throttled_time": time("throttled_usec") } },
            "memory_stats": { "usage": number("memory.current").unwrap_or(0), "stats": memory, "limit": limit },
            "pids_stats": { "current": number("pids.current").unwrap_or(0) }, "blkio_stats": { "io_service_bytes_recursive": io }, "networks": networks,
        }))
    }

    /// The first call starts the container itself, later ones run something next to it.
    pub fn run(&self, spec: &Spec) -> Res<(Process, Pipes)> {
        let main = self.main.get().cloned();
        let mut setup = main.is_none().then(|| self.plan.setup.clone());
        let mut keep: Vec<RawFd> = main.iter().map(|m| m.as_raw_fd()).collect();
        if let (Some(s), Some(net)) = (&mut setup, &self.plan.network) {
            s.network = Some(net.as_raw_fd());
            keep.push(net.as_raw_fd());
        }
        if let (Some(s), Some(p)) = (&mut setup, &self.plan.processes) {
            s.processes = Some(p.as_raw_fd());
            keep.push(p.as_raw_fd());
        }
        let copy = Spec { command_line: spec.command_line.clone(), user: spec.user.clone(), dir: spec.dir.clone(), env: spec.env.clone(), ..*spec };
        let job = Job { cgroup: self.group.clone(), sandbox: self.plan.sandbox.clone(), process: copy, setup, join: main.as_ref().map(|m| m.as_raw_fd()) };
        let job = sealed("job", &serde_json::to_vec(&job)?)?;
        let (ours, theirs) = channel()?;
        keep.extend([job.as_raw_fd(), theirs.as_raw_fd()]);

        let mut cmd = Command::new(format!("/proc/self/fd/{}", program()?.as_raw_fd()));
        cmd.arg("__container").arg(job.as_raw_fd().to_string()).arg(theirs.as_raw_fd().to_string()).env_clear();
        let pipe = |wanted: bool| if wanted { Stdio::piped() } else { Stdio::null() };
        cmd.stdin(pipe(spec.stdin && !spec.tty)).stdout(pipe(!spec.tty)).stderr(pipe(!spec.tty));
        // SAFETY: fcntl is allowed between fork and exec; it only affects the new process's own copies.
        unsafe {
            cmd.pre_exec(move || keep.iter().try_for_each(|fd| ok(libc::fcntl(*fd, libc::F_SETFD, 0)).map(drop)));
        }
        let mut helper = at(cmd.spawn(), "starting the container's process")?;
        drop(theirs);
        let (mut pid, mut terminal, mut problem) = (0, None, None);
        let end = std::time::Instant::now() + PATIENCE;
        loop {
            let (data, file) = match receive(&ours, end.saturating_duration_since(std::time::Instant::now())) {
                Ok(m) => m,
                Err(e) => {
                    problem = Some(if e.kind() == std::io::ErrorKind::TimedOut { format!("the container's process did not start within {} seconds", PATIENCE.as_secs()) } else { e.to_string() });
                    let _ = helper.kill();
                    if pid != 0 {
                        // SAFETY: plain call; it is our own child, and nobody has collected it yet.
                        unsafe { libc::kill(pid, libc::SIGKILL) };
                    }
                    break;
                }
            };
            match data.split_first() {
                None => break, // the connection closed: the program runs, or everything ended
                Some((b'p', n)) if pid == 0 => pid = std::str::from_utf8(n).ok().and_then(|n| n.parse().ok()).filter(|n| *n > 1).ok_or("the container's process gave no number")?,
                Some((b't', _)) if terminal.is_none() => terminal = file.map(File::from),
                Some((b'e', e)) => problem = Some(String::from_utf8_lossy(e).into_owned()),
                Some(_) => {} // each is said once
            }
        }
        let stdin = helper.stdin.take(); // waiting would close it
        let _ = helper.wait();
        if pid == 0 || problem.is_some() {
            if pid != 0 {
                reap(pid);
            }
            return Err(problem.unwrap_or("the container's process ended before it started".into()).into());
        }
        let fd = Arc::new(pidfd(pid)?);
        if self.main.get().is_none() {
            let _ = self.main.set(fd.clone());
        }
        let pipes = match &terminal {
            Some(t) => {
                // SAFETY: plain call on a descriptor we own.
                ok(unsafe { libc::fcntl(t.as_raw_fd(), libc::F_SETFL, libc::O_RDWR | libc::O_NONBLOCK) })?;
                Pipes { stdin: if spec.stdin { Some(Box::new(pipe::Sender::from_file_unchecked(t.try_clone()?)?)) } else { None }, stdout: Some(Box::new(pipe::Receiver::from_file_unchecked(t.try_clone()?)?)), stderr: None }
            }
            None => {
                let read = |f: OwnedFd| pipe::Receiver::from_owned_fd(f).map(|p| Box::new(p) as Reader);
                Pipes {
                    stdin: stdin.map(|f| pipe::Sender::from_owned_fd(f.into()).map(|p| Box::new(p) as Writer)).transpose()?,
                    stdout: helper.stdout.take().map(|f| read(f.into())).transpose()?,
                    stderr: helper.stderr.take().map(|f| read(f.into())).transpose()?,
                }
            }
        };
        Ok((Process { id: pid as u32, fd, terminal }, pipes))
    }
}

/// How long a container's process may take until its program runs. A slow network drive among its folders can need a while.
const PATIENCE: Duration = Duration::from_secs(120);

pub type Reader = Box<dyn AsyncRead + Send + Unpin>;
pub type Writer = Box<dyn AsyncWrite + Send + Unpin>;

pub struct Pipes {
    pub stdin: Option<Writer>,
    pub stdout: Option<Reader>,
    pub stderr: Option<Reader>,
}

pub struct Process {
    pub id: u32,
    fd: Arc<OwnedFd>,
    terminal: Option<File>,
}

pub fn exit_code(status: i32) -> i64 {
    (if libc::WIFSIGNALED(status) { 128 + libc::WTERMSIG(status) } else { libc::WEXITSTATUS(status) }) as i64
}

fn reap(pid: i32) -> i64 {
    let mut status = 0;
    loop {
        // SAFETY: the pid is our own child, which only this call collects.
        match ok(unsafe { libc::waitpid(pid, &mut status, 0) }) {
            Ok(_) => return exit_code(status),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return 255,
        }
    }
}

impl Process {
    /// Waits until the process ends and returns its exit code. To be called once, and to its end, or the kernel keeps a trace of it.
    pub async fn ended(&self) -> i64 {
        // The kernel says so through this file. A waiting thread for each container would take memory, and there is a limit to them.
        // SAFETY: the shared descriptor stays open and the same for as long as it is in here.
        if let Ok(f) = unsafe { AsyncFd::register_with_interest(self.fd.clone(), Interest::READABLE) } {
            let _ = f.readable().await;
        }
        let id = self.id as i32;
        tokio::task::spawn_blocking(move || reap(id)).await.unwrap_or(255)
    }

    pub fn resize(&self, rows: u64, columns: u64) -> Res<()> {
        let size = libc::winsize { ws_row: rows as u16, ws_col: columns as u16, ws_xpixel: 0, ws_ypixel: 0 };
        if let Some(t) = &self.terminal {
            // SAFETY: the struct is live and of the type this request wants.
            ok(unsafe { libc::ioctl(t.as_raw_fd(), libc::TIOCSWINSZ, &size) })?;
        }
        Ok(())
    }

    /// Nothing more to do here: dropping the pipe already closed it.
    pub fn close_stdin(&self) {}

    pub fn signal(&self, n: i32) -> bool {
        signal(&self.fd, n).is_ok()
    }

    pub fn ask_to_stop(&self, signal: &str) -> bool {
        self.signal(signal_number(signal).unwrap_or(libc::SIGTERM))
    }

    pub fn kill(&self) {
        self.signal(libc::SIGKILL);
    }
}

const SIGNALS: [&str; 31] = ["HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "BUS", "FPE", "KILL", "USR1", "SEGV", "USR2", "PIPE", "ALRM", "TERM", "STKFLT", "CHLD", "CONT", "STOP", "TSTP", "TTIN", "TTOU", "URG", "XCPU", "XFSZ", "VTALRM", "PROF", "WINCH", "IO", "PWR", "SYS"];

/// "SIGTERM", "term", "15" or "RTMIN+3".
pub fn signal_number(name: &str) -> Option<i32> {
    let name = name.to_uppercase();
    let name = name.strip_prefix("SIG").unwrap_or(&name);
    if let Some(n) = name.strip_prefix("RTMIN") {
        return if n.is_empty() { Some(34) } else { n.strip_prefix('+')?.parse::<i32>().ok().map(|n| 34 + n).filter(|n| *n <= 64) };
    }
    name.parse().ok().filter(|n| (1..=64).contains(n)).or_else(|| SIGNALS.iter().position(|s| *s == name).map(|i| i as i32 + 1))
}

const RIGHTS: [&str; 41] = [
    "CHOWN", "DAC_OVERRIDE", "DAC_READ_SEARCH", "FOWNER", "FSETID", "KILL", "SETGID", "SETUID", "SETPCAP", "LINUX_IMMUTABLE", "NET_BIND_SERVICE", "NET_BROADCAST", "NET_ADMIN", "NET_RAW", "IPC_LOCK", "IPC_OWNER", "SYS_MODULE", "SYS_RAWIO", "SYS_CHROOT", "SYS_PTRACE", "SYS_PACCT",
    "SYS_ADMIN", "SYS_BOOT", "SYS_NICE", "SYS_RESOURCE", "SYS_TIME", "SYS_TTY_CONFIG", "MKNOD", "LEASE", "AUDIT_WRITE", "AUDIT_CONTROL", "SETFCAP", "MAC_OVERRIDE", "MAC_ADMIN", "SYSLOG", "WAKE_ALARM", "BLOCK_SUSPEND", "AUDIT_READ", "PERFMON", "BPF", "CHECKPOINT_RESTORE",
];
/// Docker's usual set, without MKNOD: device files would open this computer's disks to a container.
const USUAL: [&str; 13] = ["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "KILL", "SETGID", "SETUID", "SETPCAP", "NET_BIND_SERVICE", "NET_RAW", "SYS_CHROOT", "AUDIT_WRITE", "SETFCAP"];
const EVERY: u64 = (1 << RIGHTS.len()) - 1;

fn rights(add: &[String], drop: &[String]) -> Res<u64> {
    let mask = |names: &[String]| -> Res<u64> {
        names.iter().try_fold(0, |all, n| {
            let name = n.to_uppercase();
            let name = name.strip_prefix("CAP_").unwrap_or(&name);
            let bit = RIGHTS.iter().position(|r| *r == name).map(|i| 1 << i);
            Ok(all | if name == "ALL" { EVERY } else { bit.ok_or(format!("unknown capability {n}"))? })
        })
    };
    let (add, drop) = (mask(add)?, mask(drop)?);
    let usual = mask(&USUAL.map(String::from))?;
    // Dropping everything and adding a few back is the common way to be strict.
    Ok(if drop == EVERY { add } else { (usual | add) & !drop })
}

/// What a container may do, from the settings it was created with.
pub fn sandbox(host: &Value) -> Res<Sandbox> {
    let privileged = host["Privileged"] == true;
    let list = |k: &str| super::strings(&host[k]);
    let mut s = Sandbox { rights: if privileged { EVERY } else { rights(&list("CapAdd"), &list("CapDrop"))? }, privileged, filter: !privileged, oom: host["OomScoreAdj"].as_i64().filter(|n| *n != 0), groups: list("GroupAdd"), ..Default::default() };
    for o in list("SecurityOpt") {
        match o.replace('=', ":").as_str() {
            "no-new-privileges" | "no-new-privileges:true" => s.no_new_rights = true,
            "seccomp:unconfined" => s.filter = false,
            o if o.starts_with("seccomp:") => return Err("Cr8's Linux engine cannot use your own seccomp profile yet; only seccomp=unconfined".into()),
            _ => {} // AppArmor and SELinux names: this engine does not use them
        }
    }
    const LIMITS: [&str; 16] = ["cpu", "fsize", "data", "stack", "core", "rss", "nproc", "nofile", "memlock", "as", "locks", "sigpending", "msgqueue", "nice", "rtprio", "rttime"];
    for u in host["Ulimits"].as_array().into_iter().flatten() {
        let name = u["Name"].as_str().unwrap_or("");
        let kind = LIMITS.iter().position(|l| *l == name).ok_or(format!("unknown ulimit {name}"))?;
        let n = |k: &str| u[k].as_i64().map_or(u64::MAX, |n| n as u64); // -1 means no limit
        s.limits.push((kind as u32, n("Soft"), n("Hard")));
    }
    Ok(s)
}

/// How many processes and threads a container may have when nothing else was asked for. -1 stands for no limit.
const PROCESSES: u32 = 8192;

/// Memory, processor and process limits as control group settings.
pub fn limits(host: &Value) -> Vec<(&'static str, String)> {
    let n = |k: &str| host[k].as_i64().unwrap_or(0);
    let mut out = vec![];
    if n("Memory") > 0 {
        out.push(("memory.max", n("Memory").to_string()));
        // Docker counts memory and swap together, and allows as much swap as memory unless told otherwise.
        out.push(("memory.swap.max", match n("MemorySwap") {
            -1 => "max".into(),
            0 => n("Memory").to_string(),
            both => (both - n("Memory")).max(0).to_string(),
        }));
    }
    if n("MemoryReservation") > 0 {
        out.push(("memory.low", n("MemoryReservation").to_string()));
    }
    if n("NanoCpus") > 0 {
        out.push(("cpu.max", format!("{} 100000", (n("NanoCpus") / 10_000).max(1000))));
    } else if n("CpuQuota") > 0 {
        out.push(("cpu.max", format!("{} {}", n("CpuQuota"), if n("CpuPeriod") > 0 { n("CpuPeriod") } else { 100_000 })));
    }
    if n("CpuShares") > 0 {
        out.push(("cpu.weight", (1 + (n("CpuShares").clamp(2, 262_144) - 2) * 9999 / 262_142).to_string()));
    }
    for (key, file) in [("CpusetCpus", "cpuset.cpus"), ("CpusetMems", "cpuset.mems")] {
        if let Some(v) = host[key].as_str().filter(|v| !v.is_empty()) {
            out.push((file, v.into()));
        }
    }
    // Without a limit, one program that starts itself again and again would stop the whole computer.
    out.push(("pids.max", match n("PidsLimit") {
        0 => PROCESSES.to_string(),
        n if n < 0 => "max".into(),
        n => n.to_string(),
    }));
    out
}

/// The entry point of the small process, see child.rs.
pub fn container_main(args: &[String]) -> u8 {
    child::main(args)
}

/// Runs a host program with this text as its input, inside another network if given.
pub fn tool(program: &str, args: &[&str], input: &str, network: Option<&OwnedFd>) -> Res<()> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(sealed("input", input.as_bytes())?).stdout(Stdio::null()).stderr(Stdio::piped());
    if let Some(net) = network.map(|n| n.as_raw_fd()) {
        // SAFETY: setns is a plain system call, allowed between fork and exec.
        unsafe { cmd.pre_exec(move || setns(net, libc::CLONE_NEWNET)) };
    }
    let mut child = cmd.spawn().map_err(|e| format!("{program} could not start ({e}). Cr8 needs the programs ip and iptables"))?;
    let mut text = String::new();
    let _ = child.stderr.take().unwrap().read_to_string(&mut text);
    if child.wait()?.success() { Ok(()) } else { Err(format!("{program}: {}", text.trim()).into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rights_and_signals() {
        let r = |add: &[&str], drop: &[&str]| rights(&add.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &drop.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(r(&[], &[]).unwrap(), 0xa00425fb & !(1 << 27)); // Docker's documented default, without MKNOD
        assert_eq!(r(&["NET_BIND_SERVICE"], &["ALL"]).unwrap(), 1 << 10);
        assert_eq!(r(&["cap_net_admin"], &[]).unwrap() >> 12 & 1, 1);
        assert_eq!(r(&["ALL"], &["SYS_ADMIN"]).unwrap() >> 21 & 1, 0);
        assert!(r(&["NONSENSE"], &[]).is_err());
        assert_eq!(["SIGTERM", "int", "9", "RTMIN+3", "0", "NOPE"].map(signal_number), [Some(15), Some(2), Some(9), Some(37), None, None]);
    }

    #[test]
    fn limits_follow_docker() {
        let l = |v: Value| limits(&v).into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ");
        assert_eq!(l(json!({})), "pids.max=8192");
        assert_eq!(l(json!({ "Memory": 100, "MemorySwap": 0 })), "memory.max=100 memory.swap.max=100 pids.max=8192");
        assert_eq!(l(json!({ "Memory": 100, "MemorySwap": 100 })), "memory.max=100 memory.swap.max=0 pids.max=8192");
        assert_eq!(l(json!({ "Memory": 100, "MemorySwap": -1 })), "memory.max=100 memory.swap.max=max pids.max=8192");
        assert_eq!(l(json!({ "NanoCpus": 1_500_000_000i64, "PidsLimit": 5 })), "cpu.max=150000 100000 pids.max=5");
        assert_eq!(l(json!({ "CpuShares": 1024, "PidsLimit": -1 })), "cpu.weight=39 pids.max=max");
    }
}
