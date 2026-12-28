//! BetterDocker for Linux: runs Linux containers directly on the Linux kernel, no virtual machine.
//! This folder has everything that is only for Linux. The files from `shared` are the same on every system.
#![recursion_limit = "256"] // for one large json!
#[path = "../../shared/app.rs"]
mod app;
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
#[path = "../../shared/service.rs"]
mod service;
#[path = "../../shared/socket.rs"]
mod socket;

mod engine;
mod platform;
mod secrets;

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
    let builds = args[0] == "build" || args.len() > 1 && ["image", "builder"].contains(&args[0].as_str()) && args[1] == "build";
    // An engine that is not ours builds with BuildKit, which has its own way for secrets.
    if builds
        && load_config(&[]).attach.is_empty()
        && let (rest, Some(header)) = secrets::hand_over(args).await?
    {
        let mut command = docker_command(&rest);
        let more = std::env::var("DOCKER_CUSTOM_HEADERS").map(|h| format!("{h},{header}")).unwrap_or(header);
        command.env("DOCKER_CUSTOM_HEADERS", more);
        return docker(command).await;
    }
    docker(docker_command(args)).await
}
