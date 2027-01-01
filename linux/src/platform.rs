//! What Cr8 needs from Linux itself: sockets, the systemd service, installing, and facts about this computer.
use crate::{Config, Res, guest, http::Body, service::Engine, sock};
use hyper::{Request, Response, body::Incoming};
use std::{
    fs::File,
    os::{fd::{AsRawFd, FromRawFd}, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

pub use crate::socket::{Listener, dial};

/// What `cr8 engine status` says when there is no engine.
pub fn stopped() -> &'static str {
    "stopped (starts on the next command)"
}
/// The window's program, inside the folder `window`.
pub const WINDOW: &str = "Cr8";
pub const TAR: &str = "tar";
pub const CURL: &str = "curl";
const UNIT: &str = "/etc/systemd/system/cr8.service";
const LINK: &str = "/usr/local/bin/cr8";
/// Earlier versions put a link here.
const OLD_BUILDX: &str = "/usr/local/lib/docker/cli-plugins/docker-buildx";
const DESKTOP: &str = "/usr/local/share/applications/cr8.desktop";


pub fn default_sock() -> String {
    "/run/cr8.sock".into()
}
pub fn default_install_dir() -> PathBuf {
    "/opt/cr8".into()
}
pub fn default_data() -> PathBuf {
    "/var/lib/cr8".into()
}
pub fn hide_window(_: &mut tokio::process::Command) {}

/// Finds something in a folder that containers write to. We are root and they could put a link anywhere, at any time, so
/// each step starts from the folder before it and follows none. Nothing is opened yet: that alone can set off a device.
fn inside(dir: &Path, parts: &[String]) -> Res<File> {
    let mut at = File::options().read(true).custom_flags(libc::O_PATH | libc::O_DIRECTORY).open(dir)?;
    for part in parts {
        let name = std::ffi::CString::new(part.as_str())?;
        // SAFETY: the name is NUL-terminated and outlives the call; the new descriptor is ours alone.
        at = unsafe {
            let fd = libc::openat(at.as_raw_fd(), name.as_ptr(), libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC);
            if fd < 0 {
                return Err(format!("{}: {}", parts.join("/"), std::io::Error::last_os_error()).into());
            }
            File::from_raw_fd(fd)
        };
    }
    Ok(at)
}

fn opened(f: &File) -> PathBuf {
    format!("/proc/self/fd/{}", f.as_raw_fd()).into()
}

/// A folder inside another one, and the path to list it by, which is good for as long as the first is kept.
pub fn folder_inside(dir: &Path, parts: &[String]) -> Res<(File, PathBuf)> {
    let f = inside(dir, parts)?;
    if !f.metadata()?.is_dir() {
        return Err(format!("{} is not a folder", parts.join("/")).into());
    }
    let path = opened(&f);
    Ok((f, path))
}

pub fn file_inside(dir: &Path, parts: &[String]) -> Res<File> {
    let f = inside(dir, parts)?;
    if !f.metadata()?.is_file() {
        return Err(format!("{} is not a file", parts.join("/")).into());
    }
    Ok(File::open(opened(&f))?)
}

pub fn run_daemon(cfg: Config) -> Res<u8> {
    // Otherwise every thread gets a heap of its own, and each keeps some memory.
    #[cfg(target_env = "gnu")]
    // SAFETY: there are no other threads yet.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
    crate::runtime().block_on(async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let stop = async {
            tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        };
        crate::service::serve(cfg, stop).await?;
        Ok(0)
    })
}

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}
pub fn current_owner() -> String {
    std::env::var("SUDO_UID").or_else(|_| std::env::var("PKEXEC_UID")).unwrap_or_else(|_| uid().to_string())
}
pub fn is_admin() -> bool {
    uid() == 0
}

pub fn elevate(args: &[&str]) -> Res<()> {
    let me = std::env::current_exe()?;
    // pkexec refuses to run when SHELL is not listed in /etc/shells, and the installer does not need it.
    let run = |program: &str| Command::new(program).arg(&me).args(args).env_remove("SHELL").status();
    // pkexec also asks when there is no terminal. 127 means it could not ask, as on servers without polkit.
    let status = match run("pkexec") {
        Ok(s) if s.code() != Some(127) => s,
        _ => run("sudo")?,
    };
    if status.success() { Ok(()) } else { Err("not finished".into()) }
}

fn systemctl(args: &[&str]) -> Res<()> {
    if Command::new("systemctl").args(args).status()?.success() { Ok(()) } else { Err(format!("systemctl {} failed", args.join(" ")).into()) }
}

pub fn stop_service() -> Res<()> {
    if Path::new(UNIT).exists() { systemctl(&["stop", "cr8"]) } else { Ok(()) }
}

/// Returns whether `at` now leads to `target`; whatever another program put there stays.
fn link(target: &Path, at: &str) -> Res<bool> {
    if std::fs::symlink_metadata(at).is_ok() {
        return Ok(std::fs::read_link(at).is_ok_and(|t| t == target));
    }
    std::fs::create_dir_all(Path::new(at).parent().unwrap())?;
    std::os::unix::fs::symlink(target, at)?;
    Ok(true)
}

fn unlink(target: &Path, at: &str) -> Res<()> {
    if std::fs::read_link(at).is_ok_and(|t| t == target) { Ok(std::fs::remove_file(at)?) } else { Ok(()) }
}

pub fn install(dir: &Path) -> Res<()> {
    let cr8 = dir.join("cr8");
    std::fs::write(
        UNIT,
        format!(
            "[Unit]\nDescription=Cr8\nAfter=network-online.target docker.service\nWants=network-online.target\n\n\
             [Service]\nExecStart={} daemon\nRestart=on-failure\nKillMode=mixed\nDelegate=yes\nTasksMax=infinity\nLimitNOFILE=1048576\n\n\
             [Install]\nWantedBy=multi-user.target\n",
            cr8.display()
        ),
    )?;
    if !link(&cr8, LINK)? {
        println!("{LINK} belongs to another program, so it was left alone. Use {}", cr8.display());
    }
    unlink(&dir.join("engine/docker-buildx"), OLD_BUILDX)?;
    std::fs::create_dir_all(Path::new(DESKTOP).parent().unwrap())?;
    std::fs::write(DESKTOP, format!("[Desktop Entry]\nType=Application\nName=Cr8\nExec={}\nIcon={}\nCategories=Development;\n", crate::window(dir).display(), dir.join("window/cr8.png").display()))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "cr8"])?;
    systemctl(&["restart", "cr8"])?;
    // systemd does not wait for the socket, but whoever types `cr8` next expects an answer.
    for _ in 0..50 {
        if std::os::unix::net::UnixStream::connect(sock()).is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err("the service did not start. See: journalctl -u cr8".into())
}

pub fn uninstall(dir: &Path) -> Res<()> {
    if Path::new(UNIT).exists() {
        systemctl(&["disable", "--now", "cr8"])?;
        std::fs::remove_file(UNIT)?;
        systemctl(&["daemon-reload"])?;
    }
    unlink(&dir.join("cr8"), LINK)?;
    unlink(&dir.join("engine/docker-buildx"), OLD_BUILDX)?;
    let _ = std::fs::remove_file(DESKTOP);
    Ok(std::fs::remove_dir_all(dir)?)
}


pub fn port_blocked(port: u16) -> Option<String> {
    let out = Command::new("ss").args(["-Hltnp", &format!("sport = :{port}")]).output().ok()?;
    let line = String::from_utf8_lossy(&out.stdout).into_owned();
    if line.trim().is_empty() {
        return None;
    }
    let who = line.split("((\"").nth(1).and_then(|s| s.split('"').next()).unwrap_or("a program of another user (run with sudo to see which)");
    Some(format!("Port {port} is used by {who}."))
}

pub fn checks() -> Vec<String> {
    match std::fs::metadata(sock()) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => vec!["You may not use this Cr8. Run cr8 install as yourself, without sudo.".into()],
        _ => vec![],
    }
}

pub fn random_token() -> Res<String> {
    let mut b = [0u8; 24];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut b)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn memory_total() -> u64 {
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    text.split_whitespace().nth(1).and_then(|kb| kb.parse::<u64>().ok()).unwrap_or(0) * 1024
}

fn kernel_fact(name: &str) -> String {
    std::fs::read_to_string(format!("/proc/sys/kernel/{name}")).unwrap_or_default().trim().to_owned()
}

pub fn kernel_version() -> String {
    kernel_fact("osrelease")
}

pub fn computer_name() -> String {
    kernel_fact("hostname")
}

pub async fn wake() -> Res<()> {
    Ok(()) // systemd starts the service
}


pub fn on_request() {
    #[cfg(target_env = "gnu")]
    give_back_memory();
}

/// The C library keeps the memory that a busy moment needed. This returns it once the threads of that moment are gone.
#[cfg(target_env = "gnu")]
fn give_back_memory() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    static PLANNED: AtomicBool = AtomicBool::new(false);
    static USED: AtomicBool = AtomicBool::new(false);
    USED.store(true, SeqCst);
    if !PLANNED.swap(true, SeqCst) {
        tokio::spawn(async {
            // Once more after the last request, or what that one needed would stay until the next.
            while USED.swap(false, SeqCst) {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await; // tokio ends unused threads after 2
                // SAFETY: may be called at any time, by any thread.
                unsafe { libc::malloc_trim(0) };
            }
            PLANNED.store(false, SeqCst);
        });
    }
}

/// The service is about to answer. Inside the machine on a Mac, the Mac asks through a line of its own.
pub fn serving(engine: &Arc<Engine>) -> Res<()> {
    if guest::is_guest() { guest::listen(engine) } else { Ok(()) }
}

pub async fn before(engine: &Arc<Engine>, req: Request<Incoming>) -> Result<Response<Body>, Box<Request<Incoming>>> {
    if guest::is_guest() && req.uri().path().starts_with("/_vm/") { Ok(guest::handle(engine, req).await) } else { Err(req.into()) }
}

/// Containers are in networks of this computer.
pub async fn reach(_: &Arc<Engine>, ip: &str, port: u16) -> Res<Box<dyn crate::http::Io>> {
    Ok(Box::new(tokio::net::TcpStream::connect((ip, port)).await?))
}

pub async fn visit(talk: impl Future<Output = ()>) {
    talk.await;
}
pub fn closing() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_no_links_out_of_a_volume() {
        let dir = std::env::temp_dir().join(format!("cr8-inside-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("d/sub")).unwrap();
        std::fs::write(dir.join("d/sub/f"), "hi").unwrap();
        std::os::unix::fs::symlink("/etc", dir.join("d/out")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", dir.join("d/file")).unwrap();
        let at = |p: &str| p.split('/').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(std::io::read_to_string(file_inside(&dir, &at("d/sub/f")).unwrap()).unwrap(), "hi");
        let (_open, path) = folder_inside(&dir, &at("d/sub")).unwrap();
        assert_eq!(std::fs::read_dir(path).unwrap().count(), 1);
        assert!(folder_inside(&dir, &at("d/out")).is_err() && file_inside(&dir, &at("d/file")).is_err() && file_inside(&dir, &at("d/out/passwd")).is_err());
        assert!(file_inside(&dir, &at("d/sub")).is_err() && folder_inside(&dir, &at("d/sub/f")).is_err() && file_inside(&dir, &at("d/none")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
