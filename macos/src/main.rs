//! BetterDocker for macOS: works with the Docker engine that already runs there.
//! This folder has everything that is only for macOS. The files from `shared` are the same on every system.
#![recursion_limit = "256"] // for one large json!
#[path = "../../shared/app.rs"]
mod app;
#[path = "../../shared/cli.rs"]
mod cli;
#[path = "../../shared/http.rs"]
mod http;
#[path = "../../shared/insight.rs"]
mod insight;
#[path = "../../shared/mcp.rs"]
mod mcp;
#[path = "../../shared/service.rs"]
mod service;
#[path = "../../shared/socket.rs"]
mod socket;

mod backend;
mod platform;
mod tools;
mod volumes;

use app::*;
use std::process::ExitCode;

/// There is nothing to install on macOS.
mod install {
    const NOTHING: &str = "macOS needs no installation: start Docker Desktop, OrbStack or Colima, then run bd";

    pub async fn install(_: &[String]) -> crate::Res<()> {
        Err(NOTHING.into())
    }
    pub fn uninstall() -> crate::Res<()> {
        Err(NOTHING.into())
    }
}

fn main() -> ExitCode {
    app::main()
}

/// Every command that is Docker's and not ours. The most used ones are done here, which is faster than Docker's client.
async fn command(args: &[String]) -> Res<u8> {
    match cli::own(args).await {
        Some(code) => code,
        None => docker(docker_command(args)).await,
    }
}
