//! Cr8 for Linux: runs Linux containers directly on the Linux kernel, no virtual machine.
//! This folder has everything that is only for Linux. The files from `shared` are the same on every system.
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
        // The Linux machine on Windows uses this for the drives there.
        "__share" => guest::share(&args[1..]).map_or_else(|e| { eprintln!("{e}"); ExitCode::FAILURE }, |()| ExitCode::SUCCESS),
        "__fetch" => ExitCode::from(engine::fetch_main()),
        _ => app::main(),
    }
}

/// Every command that is not about Cr8 itself.
async fn command(args: &[String]) -> Res<u8> {
    cli::main(args).await
}
