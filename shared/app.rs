//! The `cr8` command: reads the command line and does what it says. Each system's own `main.rs` starts it.
use crate::{http::{self, call, enc, get, post}, insight, install, mcp, platform};
use http_body_util::BodyExt;
use hyper::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io::Write, path::PathBuf, process::ExitCode, time::Instant};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Res<T> = Result<T, Error>;

/// Written by `cr8 install` next to the program, where only admins can change it.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Config {
    /// Where images, containers and volumes live.
    pub data_root: PathBuf,
    /// Where downloads and uploads are kept while they are worked on. Nothing: with everything else.
    #[serde(default)]
    pub temp_root: Option<PathBuf>,
    /// Windows SID or Linux uid allowed to use Cr8 without admin rights.
    pub owner: String,
    /// Linux and macOS: use this already running engine instead of our own. On macOS "auto" looks for one.
    pub attach: String,
    /// What the Linux machine on a Mac may use, in bytes. 0: we choose.
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub memory: u64,
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub cpus: u32,
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub disk: u64,
    /// The Mac's folders that containers may use.
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub folders: Vec<String>,
    /// The machine stops after this many minutes without anything to do. 0: never.
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub sleep: Option<u32>,
    /// Leftovers of builds go by themselves when nothing used them for this many days. 0: never.
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub tidy: Option<u32>,
    /// The disk that was made or chosen, so that a lost one is noticed.
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub made_at: Option<PathBuf>,
}

const USAGE: &str = "Cr8

  cr8                     open the window
  cr8 ps, cr8 run, ...    every docker command works, including cr8 compose up
  cr8 why CONTAINER       show where its startup time goes
  cr8 clean               preview what can be deleted, then ask (--volumes, --all-images, --yes);
                          --unused-for 30d takes only what nothing used for that long
  cr8 volume rename A B   rename a volume
  cr8 volume export A FILE.tar.gz
  cr8 volume import A FILE.tar.gz
  cr8 doctor [PORT]       find problems, or what is blocking a port
  cr8 engine status|start|stop
  cr8 settings            macOS: where things are kept, and how much may be used
  cr8 mcp                 MCP server for AI tools, e.g. claude mcp add cr8 -- cr8 mcp
  cr8 install [--data DIR] [--attach SOCKET]
                          --attach uses a Docker engine that already runs instead of our own (Linux)
  cr8 uninstall           on macOS, --data also deletes all images, containers and volumes
";

pub fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        args.push("ui".into());
    }
    let result = if args[0] == "daemon" { platform::run_daemon(load_config(&args[1..])) } else { runtime().block_on(run(&args)) };
    let code = result.unwrap_or_else(|e| {
        eprintln!("cr8: {e}");
        1
    });
    ExitCode::from(code)
}

pub fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio")
}

async fn run(args: &[String]) -> Res<u8> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if !["help", "-h", "--help", "install", "uninstall"].contains(&words[0]) {
        platform::wake().await?;
    }
    match words[..] {
        ["help" | "-h" | "--help"] => print!("{USAGE}"),
        ["ui"] => open_window().await?,
        ["mcp"] => mcp::serve().await?,
        ["install", ..] => install::install(&args[1..]).await?,
        ["uninstall", ..] => install::uninstall(&args[1..]).await?,
        ["doctor"] => doctor().await?,
        ["doctor", port] => println!("{}", port_report(port).await?),
        ["clean", ref flags @ ..] => insight::clean_cli(flags).await?,
        ["why", id] => print!("{}", insight::why(id).await?.text()),
        ["engine", "start" | "stop"] => post(&format!("/_cr8/engine/{}", words[1]), Value::Null).await?,
        ["engine"] | ["engine", "status"] => {
            println!("{}", if get("/_cr8/status").await?["EngineRunning"] == true { "running" } else { platform::stopped() });
        }
        ["volume", "rename", from, to] => post(&format!("/_cr8/volumes/rename?from={}&to={}", enc(from), enc(to)), Value::Null).await?,
        ["volume", "export", name, file] => volume_export(name, file).await?,
        ["volume", "import", name, file] => volume_import(name, file).await?,
        _ => return crate::command(args).await,
    }
    Ok(0)
}

pub fn load_config(flags: &[String]) -> Config {
    let saved = std::fs::read(install_dir().join("config.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let mut cfg = saved.unwrap_or_else(|| Config { data_root: platform::default_data(), owner: platform::current_owner(), ..Default::default() });
    if let Some(v) = flag(flags, "--data") {
        cfg.data_root = v.into();
    }
    if let Some(v) = flag(flags, "--temp") {
        cfg.temp_root = Some(v.into());
    }
    if let Some(v) = flag(flags, "--attach") {
        cfg.attach = v.into();
    }
    cfg
}

pub fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

#[allow(dead_code)] // not needed on macOS
pub fn first<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a.is_empty() { b } else { a }
}

pub fn install_dir() -> PathBuf {
    std::env::var_os("CR8_HOME").map_or_else(platform::default_install_dir, PathBuf::from)
}

/// The window is a Qt program in a folder of its own, because on Windows Qt's libraries sit next to it.
pub fn window(dir: &std::path::Path) -> PathBuf {
    dir.join("window").join(platform::WINDOW)
}

/// Where this program really is, also when it was started through a link. What belongs to it is next to it.
pub fn me() -> Res<PathBuf> {
    let me = std::env::current_exe()?;
    Ok(if cfg!(windows) { me } else { me.canonicalize()? })
}

async fn open_window() -> Res<()> {
    let program = window(me()?.parent().ok_or("bad program path")?);
    let status = tokio::process::Command::new(&program).status().await.map_err(|e| format!("the window could not open: {}: {e}", program.display()))?;
    // 127: Linux could not find a library the program needs.
    if status.code() == Some(127) { Err("the window needs Qt 6.8 or newer (qt6-base)".into()) } else { Ok(()) }
}

pub fn sock() -> String {
    std::env::var("CR8_SOCKET").unwrap_or_else(|_| platform::default_sock())
}

pub fn tool_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Builds the standard docker command for everything we do not handle ourselves, pointed at Cr8.
pub fn docker_command(args: &[String]) -> tokio::process::Command {
    let ours = |name: &str| Some(install_dir().join("engine").join(tool_name(name))).filter(|p| p.exists());
    let mut cmd = match args.first().map_or("", String::as_str) {
        "compose" if ours("docker-compose").is_some() => {
            let mut c = tokio::process::Command::new(ours("docker-compose").unwrap());
            c.args(&args[1..]);
            c
        }
        _ => {
            let mut c = tokio::process::Command::new(ours("docker").unwrap_or_else(|| "docker".into()));
            c.args(args);
            c
        }
    };
    cmd = platform::finish_command(cmd, args);
    cmd.env("DOCKER_HOST", platform::docker_host(&sock())).env_remove("DOCKER_CONTEXT");
    cmd
}

/// Runs a docker command for the user and waits for it.
pub async fn docker(mut command: tokio::process::Command) -> Res<u8> {
    let mut child = command.spawn().map_err(|e| format!("the docker command line tool could not start: {e}. Run: cr8 install"))?;
    loop {
        tokio::select! {
            status = child.wait() => return Ok(status?.code().unwrap_or(1) as u8),
            _ = tokio::signal::ctrl_c() => {} // Ctrl+C belongs to the docker command
        }
    }
}

async fn volume_export(name: &str, file: &str) -> Res<()> {
    let mut body = call(Method::GET, &format!("/_cr8/volumes/export?name={}", enc(name)), http::empty()).await?.into_body();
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
    call(Method::POST, &format!("/_cr8/volumes/import?name={}", enc(name)), body.boxed_unsync()).await.map(drop)
}

async fn doctor() -> Res<()> {
    let mut problems = platform::checks();
    match get("/_cr8/status").await {
        Err(_) => problems.push("The Cr8 service does not answer. Install or repair it with: cr8 install".into()),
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

pub async fn port_report(port: &str) -> Res<String> {
    let n: u16 = port.parse().ok().filter(|n| *n > 0).ok_or(format!("{port:?} is not a port number"))?;
    // The program that holds a container's port is the engine or its virtual machine, which tells nobody anything.
    if let Ok(list) = get("/containers/json").await
        && let Some(c) = list.as_array().into_iter().flatten().find(|c| c["Ports"].as_array().is_some_and(|p| p.iter().any(|p| p["PublicPort"] == n && p["Type"] == "tcp")))
    {
        return Ok(format!("Port {n} is used by the container {}.", c["Names"][0].as_str().unwrap_or("?").trim_start_matches('/')));
    }
    Ok(platform::port_blocked(n).unwrap_or_else(|| format!("Port {n} is free.")))
}
