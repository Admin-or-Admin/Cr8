//! Cr8 for Windows: runs Windows containers directly on the Windows kernel, no virtual machine.
//! Windows Home cannot do that, so there it runs Linux containers in a small Linux machine, with the engine from `linux`.
//! This folder has everything that is only for Windows. The files from `shared` are the same on every system.
#![recursion_limit = "256"] // for one large json!
#[path = "../../shared/app.rs"]
mod app;
#[path = "../../shared/backend.rs"]
mod backend;
#[path = "../../shared/cli/mod.rs"]
mod cli;
#[path = "../../shared/detour.rs"]
mod detour;
#[path = "../../shared/http.rs"]
mod http;
#[path = "../../shared/insight.rs"]
mod insight;
#[path = "../../shared/install.rs"]
mod install;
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

#[path = "native.rs"]
mod engine;
mod machine;
mod platform;
mod settings;
mod storage;
#[path = "engine/mod.rs"]
mod windows_engine;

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

/// Every command that is not about Cr8 itself.
async fn command(args: &[String]) -> Res<u8> {
    if args[0] == "settings" {
        return settings::cli(&args[1..]).await.map(|()| 0);
    }
    cli::main(args).await
}
