//! Cr8 for macOS: runs Linux containers in a small Linux machine of its own, with the engine from the folder `linux`.
//! This folder has everything that is only for macOS. The files from `shared` are the same on every system.
#![recursion_limit = "256"] // for one large json!
#[path = "../../shared/app.rs"]
mod app;
#[path = "../../shared/cli/mod.rs"]
mod cli;
#[path = "../../shared/detour.rs"]
mod detour;
#[path = "../../shared/http.rs"]
mod http;
#[path = "../../shared/insight.rs"]
mod insight;
#[path = "../../shared/lines.rs"]
mod lines;
#[path = "../../shared/backups.rs"]
mod backups;
#[path = "../../shared/keep.rs"]
mod keep;
#[path = "../../shared/mcp.rs"]
mod mcp;
#[path = "../../shared/names.rs"]
mod names;
#[path = "../../shared/service.rs"]
mod service;
#[path = "../../shared/socket.rs"]
mod socket;

mod backend;
mod install;
mod machine;
mod platform;
mod serial;
mod settings;
mod volumes;

use app::*;
use std::process::ExitCode;

fn main() -> ExitCode {
    app::main()
}

/// Every command that is not about Cr8 itself.
async fn command(args: &[String]) -> Res<u8> {
    if args[0] == "settings" {
        return settings::cli(&args[1..].iter().map(String::as_str).collect::<Vec<_>>()).await.map(|()| 0);
    }
    cli::main(args).await
}
