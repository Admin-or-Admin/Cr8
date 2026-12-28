//! Linux, and the little that macOS needs: there BetterDocker only connects to an engine that already runs.
use crate::{Config, Res, install::Download, sock};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};
use tokio::net::{UnixListener, UnixStream};

pub const TAR: &str = "tar";
pub const CURL: &str = "curl";
const UNIT: &str = "/etc/systemd/system/betterdocker.service";
const LINK: &str = "/usr/local/bin/bd";
/// Earlier versions put a link here.
const OLD_BUILDX: &str = "/usr/local/lib/docker/cli-plugins/docker-buildx";
const DESKTOP: &str = "/usr/local/share/applications/betterdocker.desktop";

/// Only the command line tools; the engine is our own.
pub const DOWNLOADS: &[Download] = &[
    ("https://download.docker.com/linux/static/stable/x86_64/docker-29.10.2.tgz", "6813af07af22b513006ef8c5a06ce9de8e19342274fdd300999ebd11ef5501d9", "docker/docker"),
    ("https://github.com/docker/compose/releases/download/v5.8.1/docker-compose-linux-x86_64", "cf2713394ca63900da5d00e0be12045634cea93a504e1ab2f2ae24eed7f2d359", "docker-compose"),
];

pub fn default_sock() -> String {
    if cfg!(target_os = "macos") { format!("{}/.betterdocker.sock", std::env::var("HOME").unwrap_or_default()) } else { "/run/betterdocker.sock".into() }
}
pub fn default_install_dir() -> PathBuf {
    "/opt/betterdocker".into()
}
pub fn default_data() -> PathBuf {
    "/var/lib/betterdocker".into()
}
pub fn docker_host(sock: &str) -> String {
    format!("unix://{sock}")
}
pub fn hide_window(_: &mut tokio::process::Command) {}

pub async fn dial(path: &str) -> std::io::Result<UnixStream> {
    UnixStream::connect(path).await
}

pub struct Listener(UnixListener);

impl Listener {
    pub fn bind(path: &str, owner: &str) -> Res<Self> {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err("BetterDocker is already running".into());
        }
        let _ = std::fs::remove_file(path);
        // SAFETY: umask only changes this process's default file mode; no other thread creates files yet.
        let old = unsafe { libc::umask(0o177) };
        let listener = UnixListener::bind(path);
        unsafe { libc::umask(old) };
        let listener = listener?;
        std::os::unix::fs::chown(path, Some(owner.parse()?), None)?;
        Ok(Listener(listener))
    }

    pub async fn accept(&mut self) -> std::io::Result<UnixStream> {
        Ok(self.0.accept().await?.0)
    }
}

/// Starts the service as this user if it is not there yet, connected to the engine this Mac has.
#[cfg(target_os = "macos")]
pub async fn wake() -> Res<()> {
    if dial(&sock()).await.is_ok() {
        return Ok(());
    }
    let home = std::env::var("HOME")?;
    let chosen = std::env::var("DOCKER_HOST").ok().and_then(|h| h.strip_prefix("unix://").map(str::to_owned));
    let usual = [".docker/run/docker.sock", ".orbstack/run/docker.sock", ".colima/default/docker.sock", ".rd/docker.sock"].map(|p| format!("{home}/{p}"));
    for engine in chosen.into_iter().chain(usual).chain(["/var/run/docker.sock".into()]) {
        if !crate::engine::ping(&engine).await {
            continue;
        }
        let quiet = std::process::Stdio::null;
        // A process group of its own, so closing the terminal does not end it.
        std::os::unix::process::CommandExt::process_group(&mut Command::new(std::env::current_exe()?), 0).args(["daemon", "--attach", &engine]).stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn()?;
        for _ in 0..50 {
            if dial(&sock()).await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        return Err("the BetterDocker service did not start".into());
    }
    Err("no Docker engine is running. Start Docker Desktop, OrbStack or Colima first".into())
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
        crate::engine::serve(cfg, stop).await?;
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
    if Path::new(UNIT).exists() { systemctl(&["stop", "betterdocker"]) } else { Ok(()) }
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
    let bd = dir.join("bd");
    std::fs::write(
        UNIT,
        format!(
            "[Unit]\nDescription=BetterDocker\nAfter=network-online.target docker.service\nWants=network-online.target\n\n\
             [Service]\nExecStart={} daemon\nRestart=on-failure\nKillMode=mixed\nDelegate=yes\nTasksMax=infinity\nLimitNOFILE=1048576\n\n\
             [Install]\nWantedBy=multi-user.target\n",
            bd.display()
        ),
    )?;
    if !link(&bd, LINK)? {
        println!("{LINK} belongs to another program, so it was left alone. Use {}", bd.display());
    }
    unlink(&dir.join("engine/docker-buildx"), OLD_BUILDX)?;
    std::fs::create_dir_all(Path::new(DESKTOP).parent().unwrap())?;
    std::fs::write(DESKTOP, format!("[Desktop Entry]\nType=Application\nName=BetterDocker\nExec={}\nCategories=Development;\n", crate::window(dir).display()))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "betterdocker"])?;
    systemctl(&["restart", "betterdocker"])?;
    // systemd does not wait for the socket, but whoever types `bd` next expects an answer.
    for _ in 0..50 {
        if std::os::unix::net::UnixStream::connect(sock()).is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err("the service did not start. See: journalctl -u betterdocker".into())
}

pub fn uninstall(dir: &Path) -> Res<()> {
    if Path::new(UNIT).exists() {
        systemctl(&["disable", "--now", "betterdocker"])?;
        std::fs::remove_file(UNIT)?;
        systemctl(&["daemon-reload"])?;
    }
    unlink(&dir.join("bd"), LINK)?;
    unlink(&dir.join("engine/docker-buildx"), OLD_BUILDX)?;
    let _ = std::fs::remove_file(DESKTOP);
    Ok(std::fs::remove_dir_all(dir)?)
}

pub fn make_executable(path: &Path) -> Res<()> {
    Ok(std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?)
}

pub fn port_blocked(port: u16) -> Option<String> {
    if cfg!(target_os = "macos") {
        let out = Command::new("lsof").args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fc"]).output().ok()?;
        let who = String::from_utf8_lossy(&out.stdout).lines().find_map(|l| l.strip_prefix('c').map(str::to_owned))?;
        return Some(format!("Port {port} is used by {who}."));
    }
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
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => vec!["You may not use this BetterDocker. Run bd install as yourself, without sudo.".into()],
        _ => vec![],
    }
}

#[cfg(target_os = "linux")]
pub fn random_token() -> Res<String> {
    let mut b = [0u8; 24];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut b)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(target_os = "linux")]
pub fn memory_total() -> u64 {
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    text.split_whitespace().nth(1).and_then(|kb| kb.parse::<u64>().ok()).unwrap_or(0) * 1024
}

#[cfg(target_os = "linux")]
fn kernel_fact(name: &str) -> String {
    std::fs::read_to_string(format!("/proc/sys/kernel/{name}")).unwrap_or_default().trim().to_owned()
}

#[cfg(target_os = "linux")]
pub fn kernel_version() -> String {
    kernel_fact("osrelease")
}

#[cfg(target_os = "linux")]
pub fn computer_name() -> String {
    kernel_fact("hostname")
}
