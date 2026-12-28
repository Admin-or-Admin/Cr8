//! BetterDocker for macOS: runs Linux containers in a small Linux machine of its own, with the engine from the folder `linux`.
//! This folder has everything that is only for macOS. The files from `shared` are the same on every system.
#![recursion_limit = "256"] // for one large json!
#[path = "../../shared/app.rs"]
mod app;
#[path = "../../shared/download.rs"]
mod download;
#[path = "../../shared/cli.rs"]
mod cli;
#[path = "../../shared/http.rs"]
mod http;
#[path = "../../shared/insight.rs"]
mod insight;
#[path = "../../shared/mcp.rs"]
mod mcp;
#[path = "../../shared/secrets.rs"]
mod secrets;
#[path = "../../shared/service.rs"]
mod service;
#[path = "../../shared/socket.rs"]
mod socket;

mod backend;
mod install;
mod machine;
mod platform;
mod settings;
mod tools;
mod volumes;

use app::*;
use std::process::ExitCode;

fn main() -> ExitCode {
    app::main()
}

/// Every command that is Docker's and not ours. The most used ones are done here, which is faster than Docker's client.
async fn command(args: &[String]) -> Res<u8> {
    if args[0] == "settings" {
        return settings::cli(&args[1..].iter().map(String::as_str).collect::<Vec<_>>()).await.map(|()| 0);
    }
    match cli::own(args).await {
        Some(code) => code,
        None => docker(secrets::docker_command(args).await?).await,
    }
}
