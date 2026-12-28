//! BetterDocker for Windows: runs Windows containers directly on the Windows kernel, no virtual machine.
//! This folder has everything that is only for Windows. The files from `shared` are the same on every system.
#![recursion_limit = "256"] // for one large json!
#[path = "../../shared/app.rs"]
mod app;
#[path = "../../shared/download.rs"]
mod download;
#[path = "../../shared/backend.rs"]
mod backend;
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

mod engine;
mod platform;

use app::*;
use std::process::ExitCode;

fn main() -> ExitCode {
    let code = app::main();
    // The admin prompt opens a window of its own, which would close before anyone can read it.
    if platform::is_admin() && std::env::args().nth(1).is_some_and(|a| ["install", "uninstall"].contains(&a.as_str())) {
        println!("\nPress Enter to close.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    code
}

/// Every command that is Docker's and not ours.
async fn command(args: &[String]) -> Res<u8> {
    docker(docker_command(args)).await
}
