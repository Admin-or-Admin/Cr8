use crate::{Config, Res, install::Download, sock};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};
use tokio::net::{UnixListener, UnixStream};

pub const DEFAULT_SOCK: &str = "/run/betterdocker.sock";
pub const SYSTEM_ENGINE: Option<&str> = Some("/var/run/docker.sock");
pub const TAR: &str = "tar";
pub const CURL: &str = "curl";
const UNIT: &str = "/etc/systemd/system/betterdocker.service";
const LINK: &str = "/usr/local/bin/bd";
const DESKTOP: &str = "/usr/local/share/applications/betterdocker.desktop";

pub const DOWNLOADS: &[Download] = &[
    ("https://download.docker.com/linux/static/stable/x86_64/docker-29.10.2.tgz", "6813af07af22b513006ef8c5a06ce9de8e19342274fdd300999ebd11ef5501d9", ""),
    ("https://github.com/docker/compose/releases/download/v5.8.1/docker-compose-linux-x86_64", "cf2713394ca63900da5d00e0be12045634cea93a504e1ab2f2ae24eed7f2d359", "docker-compose"),
    ("https://github.com/docker/buildx/releases/download/v0.39.1/buildx-v0.39.1.linux-amd64", "903090816da68f8bc1a2ff5346dd163a5adacfce4548d003c75df42cd47a9bf4", "docker-buildx"),
];

pub fn default_install_dir() -> PathBuf {
    "/opt/betterdocker".into()
}
pub fn default_data() -> PathBuf {
    "/var/lib/betterdocker".into()
}
pub fn engine_socket() -> String {
    std::env::var("BD_ENGINE_SOCKET").unwrap_or_else(|_| "/run/betterdocker/engine.sock".into())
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

pub fn engine_args(cfg: &Config) -> Vec<String> {
    let socket = engine_socket();
    let run = Path::new(&socket).parent().unwrap().display().to_string();
    let _ = std::fs::create_dir_all(&run);
    let mut args = vec![format!("--host=unix://{socket}"), format!("--data-root={}", cfg.data_root.display()), format!("--exec-root={run}/exec"), format!("--pidfile={run}/engine.pid")];
    args.extend(["--log-opt=max-size=10m", "--log-opt=max-file=3", "--max-concurrent-downloads=10"].map(String::from));
    args
}

pub fn interrupt(pid: u32) {
    // SAFETY: the pid belongs to our own child, which has not been waited for yet.
    unsafe { libc::kill(pid as i32, libc::SIGTERM) };
}

pub fn run_daemon(cfg: Config) -> Res<u8> {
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
    std::env::var("SUDO_UID").unwrap_or_else(|_| uid().to_string())
}
pub fn is_admin() -> bool {
    uid() == 0
}

pub fn elevate(args: &[&str]) -> Res<()> {
    if Command::new("sudo").arg(std::env::current_exe()?).args(args).status()?.success() { Ok(()) } else { Err("not finished".into()) }
}

fn systemctl(args: &[&str]) -> Res<()> {
    if Command::new("systemctl").args(args).status()?.success() { Ok(()) } else { Err(format!("systemctl {} failed", args.join(" ")).into()) }
}

pub fn stop_service() -> Res<()> {
    if Path::new(UNIT).exists() { systemctl(&["stop", "betterdocker"]) } else { Ok(()) }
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
    match std::fs::read_link(LINK) {
        Ok(target) if target == bd => {}
        _ if std::fs::symlink_metadata(LINK).is_err() => std::os::unix::fs::symlink(&bd, LINK)?,
        _ => println!("{LINK} belongs to another program, so it was left alone. Use {}", bd.display()),
    }
    std::fs::create_dir_all(Path::new(DESKTOP).parent().unwrap())?;
    std::fs::write(DESKTOP, format!("[Desktop Entry]\nType=Application\nName=BetterDocker\nExec={} ui\nCategories=Development;\n", bd.display()))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "betterdocker"])?;
    systemctl(&["restart", "betterdocker"])
}

pub fn uninstall(dir: &Path) -> Res<()> {
    if Path::new(UNIT).exists() {
        systemctl(&["disable", "--now", "betterdocker"])?;
        std::fs::remove_file(UNIT)?;
        systemctl(&["daemon-reload"])?;
    }
    if std::fs::read_link(LINK).is_ok_and(|t| t == dir.join("bd")) {
        std::fs::remove_file(LINK)?;
    }
    let _ = std::fs::remove_file(DESKTOP);
    Ok(std::fs::remove_dir_all(dir)?)
}

pub fn make_executable(path: &Path) -> Res<()> {
    Ok(std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?)
}

pub fn random_token() -> Res<String> {
    use std::io::Read;
    let mut b = [0u8; 24];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

fn spawn_first(options: &[&[&str]], extra: &[&str]) -> Res<()> {
    let found = options.iter().any(|o| Command::new(o[0]).args(&o[1..]).args(extra).spawn().is_ok());
    if found { Ok(()) } else { Err(format!("none of these programs is installed: {}", options.iter().map(|o| o[0]).collect::<Vec<_>>().join(", ")).into()) }
}

pub fn open_url(url: &str) -> Res<()> {
    let app = format!("--app={url}");
    spawn_first(&[&["google-chrome-stable"], &["google-chrome"], &["chromium"], &["brave"], &["microsoft-edge-stable"]], &[&app]).or_else(|_| spawn_first(&[&["xdg-open"]], &[url]))
}

pub fn open_shell(id: &str) -> Res<()> {
    let me = std::env::current_exe()?;
    let me = me.to_str().ok_or("bad program path")?;
    spawn_first(&[&["konsole", "-e"], &["gnome-terminal", "--"], &["alacritty", "-e"], &["kitty"], &["xterm", "-e"]], &[me, "exec", "-it", id, "sh"])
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
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => vec!["You may not use this BetterDocker. Run bd install as yourself, without sudo.".into()],
        _ => vec![],
    }
}
