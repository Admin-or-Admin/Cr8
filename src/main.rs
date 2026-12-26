//! BetterDocker: a small Docker Desktop replacement.
//! Windows images on Windows, Linux containers on Linux, no virtual machine.
mod engine;
mod http;
mod insight;
mod install;
mod mcp;
#[cfg(windows)]
mod native;
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(unix, path = "linux.rs")]
mod platform;
mod ui;

use http::{call, enc, get, post};
use http_body_util::BodyExt;
use hyper::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io::Write, path::PathBuf, process::ExitCode, time::Instant};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Res<T> = Result<T, Error>;

/// Written by `bd install` next to the program, where only admins can change it.
#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    /// Where images, containers and volumes live.
    pub data_root: PathBuf,
    /// Windows SID or Linux uid allowed to use BetterDocker without admin rights.
    pub owner: String,
    /// Linux: use this already running engine instead of our own.
    pub attach: String,
    /// Stop the engine after this long with nothing running; 0 = never.
    pub idle_minutes: u64,
}

const USAGE: &str = "BetterDocker

  bd                      open the window
  bd ps, bd run, ...      every docker command works, including bd compose up
  bd why CONTAINER        show where its startup time goes
  bd clean                preview what can be deleted, then ask (--volumes, --all-images, --yes)
  bd volume rename A B    rename a volume, instantly
  bd volume export A FILE.tar.gz
  bd volume import A FILE.tar.gz
  bd doctor [PORT]        find problems, or what is blocking a port
  bd engine status|start|stop
  bd mcp                  MCP server for AI tools, e.g. claude mcp add betterdocker -- bd mcp
  bd install [--data DIR] [--idle MINUTES]
  bd uninstall
";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        args.push("ui".into());
    }
    let admin_window = cfg!(windows) && platform::is_admin() && ["install", "uninstall"].contains(&args[0].as_str());
    let result = if args[0] == "daemon" { platform::run_daemon(load_config(&args[1..])) } else { runtime().block_on(run(&args)) };
    let code = result.unwrap_or_else(|e| {
        eprintln!("bd: {e}");
        1
    });
    if admin_window {
        print!("\nPress Enter to close.");
        let _ = std::io::stdout().flush();
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    ExitCode::from(code)
}

pub fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio")
}

async fn run(args: &[String]) -> Res<u8> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words[..] {
        ["help" | "-h" | "--help"] => print!("{USAGE}"),
        ["ui"] => ui::open().await?,
        ["mcp"] => mcp::serve().await?,
        ["install", ..] => install::install(&args[1..]).await?,
        ["uninstall"] => install::uninstall()?,
        ["doctor"] => doctor().await?,
        ["doctor", port] => println!("{}", port_report(port)?),
        ["clean", ref flags @ ..] => insight::clean_cli(flags).await?,
        ["why", id] => print!("{}", insight::why(id).await?.text()),
        ["engine", "start" | "stop"] => post(&format!("/_bd/engine/{}", words[1]), Value::Null).await?,
        ["engine"] | ["engine", "status"] => {
            println!("{}", if get("/_bd/status").await?["EngineRunning"] == true { "running" } else { "asleep (wakes on the next command)" });
        }
        ["volume", "rename", from, to] => post(&format!("/_bd/volumes/rename?from={}&to={}", enc(from), enc(to)), Value::Null).await?,
        ["volume", "export", name, file] => volume_export(name, file).await?,
        ["volume", "import", name, file] => volume_import(name, file).await?,
        _ => return docker(args).await,
    }
    Ok(0)
}

pub fn load_config(flags: &[String]) -> Config {
    let saved = std::fs::read(install_dir().join("config.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let mut cfg = saved.unwrap_or_else(|| Config { data_root: platform::default_data(), owner: platform::current_owner(), attach: String::new(), idle_minutes: 5 });
    if let Some(v) = flag(flags, "--data") {
        cfg.data_root = v.into();
    }
    if let Some(v) = flag(flags, "--attach") {
        cfg.attach = v.into();
    }
    if let Some(v) = flag(flags, "--idle").and_then(|v| v.parse().ok()) {
        cfg.idle_minutes = v;
    }
    cfg
}

pub fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

pub fn first<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a.is_empty() { b } else { a }
}

pub fn install_dir() -> PathBuf {
    std::env::var_os("BD_HOME").map_or_else(platform::default_install_dir, PathBuf::from)
}

pub fn sock() -> String {
    std::env::var("BD_SOCKET").unwrap_or_else(|_| platform::DEFAULT_SOCK.into())
}

pub fn tool_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Builds the standard docker command for everything we do not handle ourselves, pointed at BetterDocker.
pub fn docker_command(args: &[String]) -> tokio::process::Command {
    let ours = |name: &str| Some(install_dir().join("engine").join(tool_name(name))).filter(|p| p.exists());
    let sub = args.first().map_or("", String::as_str);
    let mut cmd = match sub {
        "compose" if ours("docker-compose").is_some() => {
            let mut c = tokio::process::Command::new(ours("docker-compose").unwrap());
            c.args(&args[1..]);
            c
        }
        "build" | "buildx" if ours("docker-buildx").is_some() => {
            let mut c = tokio::process::Command::new(ours("docker-buildx").unwrap());
            c.args(if sub == "buildx" { &args[1..] } else { args });
            c
        }
        _ => {
            let mut c = tokio::process::Command::new(ours("docker").unwrap_or_else(|| "docker".into()));
            c.args(args);
            c
        }
    };
    cmd.env("DOCKER_HOST", platform::docker_host(&sock())).env_remove("DOCKER_CONTEXT");
    if cfg!(windows) {
        cmd.env("DOCKER_BUILDKIT", "0"); // Windows images are built by the engine itself
    }
    cmd
}

async fn docker(args: &[String]) -> Res<u8> {
    let mut child = docker_command(args).spawn().map_err(|e| format!("the docker command line tool could not start: {e}. Run: bd install"))?;
    loop {
        tokio::select! {
            status = child.wait() => return Ok(status?.code().unwrap_or(1) as u8),
            _ = tokio::signal::ctrl_c() => {} // Ctrl+C belongs to the docker command
        }
    }
}

async fn volume_export(name: &str, file: &str) -> Res<()> {
    let mut body = call(Method::GET, &format!("/_bd/volumes/export?name={}", enc(name)), http::empty()).await?.into_body();
    let mut out = std::fs::File::create_new(file).map_err(|e| format!("{file}: {e}"))?;
    let copy = async {
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame?.into_data() {
                out.write_all(&data)?;
            }
        }
        Res::Ok(out.sync_all()?)
    };
    if let Err(e) = copy.await {
        drop(out);
        let _ = std::fs::remove_file(file); // never leave half a backup behind
        return Err(format!("export failed: {e}").into());
    }
    Ok(())
}

async fn volume_import(name: &str, file: &str) -> Res<()> {
    let mut f = tokio::fs::File::open(file).await.map_err(|e| format!("{file}: {e}"))?;
    let (mut tx, body) = http_body_util::channel::Channel::<_, Error>::new(4);
    tokio::spawn(async move {
        loop {
            let mut buf = Vec::with_capacity(65536);
            match tokio::io::AsyncReadExt::read_buf(&mut f, &mut buf).await {
                Ok(0) => return,
                Ok(_) if tx.send_data(buf.into()).await.is_ok() => {}
                _ => return tx.abort("could not read the file".into()),
            }
        }
    });
    call(Method::POST, &format!("/_bd/volumes/import?name={}", enc(name)), body.boxed_unsync()).await.map(drop)
}

async fn doctor() -> Res<()> {
    let mut problems = platform::checks();
    match get("/_bd/status").await {
        Err(_) => problems.push("The BetterDocker service does not answer. Install or repair it with: bd install".into()),
        Ok(_) => {
            let t0 = Instant::now();
            match get("/version").await {
                Ok(v) => println!("Engine {} for {} containers answered in {:.0?}.", v["Version"].as_str().unwrap_or("?"), v["Os"].as_str().unwrap_or("?"), t0.elapsed()),
                Err(e) => problems.push(e.to_string()),
            }
        }
    }
    if problems.is_empty() {
        println!("No problems found.");
        return Ok(());
    }
    Err(problems.join("\nbd: ").into())
}

pub fn port_report(port: &str) -> Res<String> {
    let n: u16 = port.parse().ok().filter(|n| *n > 0).ok_or(format!("{port:?} is not a port number"))?;
    Ok(platform::port_blocked(n).unwrap_or_else(|| format!("Port {n} is free.")))
}
