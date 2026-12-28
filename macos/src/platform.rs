//! What BetterDocker needs from macOS itself. No service is installed: `bd` starts its own service when it is needed.
use crate::{Config, Res, download::Download, http::Body, service::Engine, sock, tools};
use hyper::{Request, Response, body::Incoming};
use std::{path::{Path, PathBuf}, process::Command, sync::Arc};

pub use crate::{backend::visit, socket::{Listener, dial}};

/// What `bd engine status` says when there is no engine.
pub fn stopped() -> &'static str {
    if crate::load_config(&[]).attach.is_empty() { "stopped (starts on the next command)" } else { "stopped: start Docker Desktop, OrbStack or Colima" }
}
/// The window's program, inside the folder `window`.
pub const WINDOW: &str = "BetterDocker.app/Contents/MacOS/BetterDocker";

pub const TAR: &str = "tar";
pub const CURL: &str = "curl";

/// For those who do not have them yet.
pub const DOWNLOADS: &[Download] = &[
    ("https://download.docker.com/mac/static/stable/aarch64/docker-29.10.2.tgz", "d014808f55a299eb8f61c8c13c47fc673bf8092a92ff87c48b33dc975fe895f6", "docker/docker"),
    ("https://github.com/docker/compose/releases/download/v5.8.1/docker-compose-darwin-aarch64", "775ddf9cfad37b21a29dd83707481d3806c2a83ed2139bc5f19543857d341d81", "docker-compose"),
];

pub fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}
pub fn default_sock() -> String {
    format!("{}/.betterdocker.sock", home())
}
pub fn default_install_dir() -> PathBuf {
    Path::new(&home()).join("Library/Application Support/BetterDocker")
}
pub fn default_data() -> PathBuf {
    crate::install_dir() // also when BD_HOME chooses another folder
}
pub fn docker_host(sock: &str) -> String {
    format!("unix://{sock}")
}
pub fn hide_window(_: &mut tokio::process::Command) {}
pub fn on_request() {}

/// Starts the service as this user if it is not there yet. The service finds the engine itself.
pub async fn wake() -> Res<()> {
    if dial(&sock()).await.is_ok() {
        return Ok(());
    }
    allow_machine()?;
    let quiet = std::process::Stdio::null;
    std::fs::create_dir_all(crate::install_dir())?;
    let log = std::fs::File::create(crate::install_dir().join("service.log"))?;
    // A process group of its own, so closing the terminal does not end it.
    std::os::unix::process::CommandExt::process_group(&mut Command::new(std::env::current_exe()?), 0).arg("daemon").stdin(quiet()).stdout(quiet()).stderr(log).spawn()?;
    for _ in 0..50 {
        if dial(&sock()).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err("the BetterDocker service did not start".into())
}

pub fn finish_command(mut cmd: tokio::process::Command, args: &[String]) -> tokio::process::Command {
    let own = crate::load_config(&[]).attach.is_empty();
    // BuildKit is not part of our own engine, so there only Compose is of use, for those without `bd install`.
    if let Some((program, rest)) = tools::plugin_command(args)
        && (!own || args[0] == "compose" && !crate::install_dir().join("engine/docker-compose").exists())
    {
        cmd = tokio::process::Command::new(program);
        cmd.args(rest);
    }
    cmd.env("PATH", tools::path());
    if own {
        cmd.env("DOCKER_BUILDKIT", "0"); // our own engine builds images itself
    }
    cmd
}

pub fn run_daemon(cfg: Config) -> Res<u8> {
    crate::runtime().block_on(async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let stop = async {
            tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        };
        crate::service::serve(cfg, stop).await?;
        Ok(0)
    })
}

pub fn current_owner() -> String {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }.to_string()
}

pub fn port_blocked(port: u16) -> Option<String> {
    let out = Command::new("lsof").args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fc"]).output().ok()?;
    let who = String::from_utf8_lossy(&out.stdout).lines().find_map(|l| l.strip_prefix('c').map(str::to_owned))?;
    Some(format!("Port {port} is used by {who}."))
}

pub fn checks() -> Vec<String> {
    vec![]
}

pub fn make_executable(path: &Path) -> Res<()> {
    Ok(std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?)
}

/// macOS only lets programs run virtual machines that are signed with that right. Released ones are; one that was just
/// built here signs itself, for this Mac only.
pub fn allow_machine() -> Res<()> {
    if !crate::load_config(&[]).attach.is_empty() {
        return Ok(());
    }
    let me = std::env::current_exe()?;
    let has = std::process::Command::new("/usr/bin/codesign").args(["-d", "--entitlements", "-", "--xml"]).arg(&me).output()?;
    if String::from_utf8_lossy(&has.stdout).contains("com.apple.security.virtualization") {
        return Ok(());
    }
    let list = std::env::temp_dir().join(format!("bd-rights-{}.plist", std::process::id()));
    std::fs::write(&list, include_str!("entitlements.plist"))?;
    let signed = std::process::Command::new("/usr/bin/codesign").args(["--force", "--sign", "-", "--entitlements"]).arg(&list).arg(&me).output();
    let _ = std::fs::remove_file(list);
    let signed = signed?;
    if signed.status.success() { Ok(()) } else { Err(format!("{} could not be signed: {}", me.display(), String::from_utf8_lossy(&signed.stderr).trim()).into()) }
}

pub fn serving(engine: &Arc<Engine>) -> Res<()> {
    tokio::spawn(engine.clone().doze());
    Ok(())
}

pub async fn before(engine: &Arc<Engine>, req: Request<Incoming>) -> Result<Response<Body>, Box<Request<Incoming>>> {
    engine.before(req).await
}

/// Containers can take a while to stop. Whoever comes now should start a new service, not wait for this one to vanish.
pub fn closing() {
    let _ = std::fs::remove_file(sock());
}
