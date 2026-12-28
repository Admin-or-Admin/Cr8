//! What BetterDocker needs from macOS itself. Nothing is installed: `bd` starts its own service when it is needed.
use crate::{Config, Res, sock, tools};
use std::{path::PathBuf, process::Command};

pub use crate::socket::{Listener, dial};

/// What `bd engine status` says when there is no engine.
pub const STOPPED: &str = "stopped: start Docker Desktop, OrbStack or Colima";
/// The window's program, inside the folder `window`.
pub const WINDOW: &str = "BetterDocker.app/Contents/MacOS/BetterDocker";

pub fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}
pub fn default_sock() -> String {
    format!("{}/.betterdocker.sock", home())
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
pub fn on_request() {}

/// Starts the service as this user if it is not there yet. The service finds the engine itself.
pub async fn wake() -> Res<()> {
    if dial(&sock()).await.is_ok() {
        return Ok(());
    }
    let quiet = std::process::Stdio::null;
    // A process group of its own, so closing the terminal does not end it.
    std::os::unix::process::CommandExt::process_group(&mut Command::new(std::env::current_exe()?), 0).arg("daemon").stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn()?;
    for _ in 0..50 {
        if dial(&sock()).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err("the BetterDocker service did not start".into())
}

pub fn finish_command(mut cmd: tokio::process::Command, args: &[String]) -> tokio::process::Command {
    if let Some((program, rest)) = tools::plugin_command(args) {
        cmd = tokio::process::Command::new(program);
        cmd.args(rest);
    }
    cmd.env("PATH", tools::path());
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
