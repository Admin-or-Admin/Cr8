//! BetterDocker for Linux: runs Linux containers directly on the Linux kernel, no virtual machine.
//! This folder has everything that is only for Linux. The files from `shared` are the same on every system.
#![recursion_limit = "256"] // for one large json!
#[path = "../../shared/app.rs"]
mod app;
#[path = "../../shared/download.rs"]
mod download;
#[path = "../../shared/backend.rs"]
mod backend;
#[path = "../../shared/cli.rs"]
mod cli;
#[path = "../../shared/http.rs"]
mod http;
#[path = "../../shared/insight.rs"]
mod insight;
#[path = "../../shared/install.rs"]
mod install;
#[path = "../../shared/mcp.rs"]
mod mcp;
#[path = "../../shared/secrets.rs"]
mod secrets;
#[path = "../../shared/service.rs"]
mod service;
#[path = "../../shared/socket.rs"]
mod socket;

mod engine;
mod guest;
mod platform;

use app::*;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map_or("", String::as_str) {
        // The engine starts this same program for these two.
        "__container" => ExitCode::from(engine::container_main(&args[1..])),
        "__fetch" => ExitCode::from(engine::fetch_main()),
        _ => app::main(),
    }
}

/// Every command that is Docker's and not ours. The most used ones are done here, which is faster than Docker's client.
async fn command(args: &[String]) -> Res<u8> {
    if let Some(code) = cli::own(args).await {
        return code;
    }
    docker(secrets::docker_command(args).await?).await
}
