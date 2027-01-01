//! What Cr8 needs from macOS itself. No service is installed: `cr8` starts its own service when it is needed.
use crate::{Config, Res, http::Body, service::Engine, sock};
use hyper::{Request, Response, body::Incoming};
use std::{path::{Path, PathBuf}, process::Command, sync::Arc};

pub use crate::{backend::visit, socket::{Listener, dial}};

/// What `cr8 engine status` says when there is no engine.
pub fn stopped() -> &'static str {
    if crate::load_config(&[]).attach.is_empty() { "stopped (starts on the next command)" } else { "stopped: start Docker Desktop, OrbStack or Colima" }
}
/// The window's program, inside the folder `window`.
pub const WINDOW: &str = "Cr8.app/Contents/MacOS/Cr8";


pub fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}
pub fn default_sock() -> String {
    format!("{}/.cr8.sock", home())
}
pub fn default_install_dir() -> PathBuf {
    Path::new(&home()).join("Library/Application Support/Cr8")
}
pub fn default_data() -> PathBuf {
    crate::install_dir() // also when CR8_HOME chooses another folder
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
    std::os::unix::process::CommandExt::process_group(&mut Command::new(crate::me()?), 0).arg("daemon").stdin(quiet()).stdout(quiet()).stderr(log).spawn()?;
    for _ in 0..1000 {
        if dial(&sock()).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    Err("the Cr8 service did not start".into())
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


/// macOS only lets programs run virtual machines that are signed with that right. Released ones are; one that was just
/// built here signs itself, for this Mac only.
pub fn allow_machine() -> Res<()> {
    if !crate::load_config(&[]).attach.is_empty() {
        return Ok(());
    }
    let me = crate::me()?;
    let has = std::process::Command::new("/usr/bin/codesign").args(["-d", "--entitlements", "-", "--xml"]).arg(&me).output()?;
    if String::from_utf8_lossy(&has.stdout).contains("com.apple.security.virtualization") {
        return Ok(());
    }
    let list = std::env::temp_dir().join(format!("cr8-rights-{}.plist", std::process::id()));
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

/// The machine makes the connection, because its networks are not the Mac's.
pub async fn reach(engine: &Arc<Engine>, ip: &str, port: u16) -> Res<Box<dyn crate::http::Io>> {
    let m = engine.machine().await?.ok_or("Cr8 only reaches the published ports of another engine")?;
    Ok(Box::new(crate::lines::reach(&m, ip, port).await?))
}

/// Containers can take a while to stop. Whoever comes now should start a new service, not wait for this one to vanish.
pub fn closing() {
    let _ = std::fs::remove_file(sock());
}
