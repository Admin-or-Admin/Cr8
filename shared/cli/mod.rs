//! The command line: every command people know from Docker, answered by talking to the engine directly.
//! Nothing here starts a program that comes from Docker.
mod args;
mod backup;
pub mod build;
pub mod containers;
mod debug;
mod detect;
mod device;
mod format;
mod github;
mod images;
mod login;
mod options;
mod progress;
mod secrets;
mod snapshots;
mod system;
mod terminal;
mod upgrade;
pub mod compose;

pub use args::HELP;

use crate::{Res, http::*};
use serde_json::{Value, json};
use std::future::Future;

pub async fn main(args: &[String]) -> Res<u8> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let after = |n: usize| &args[n.min(args.len())..];
    // `cr8 container stop x` is `cr8 stop x`, and so on.
    match words[..] {
        ["compose", ..] => return compose::main(after(1)).await,
        ["container", "ls" | "list" | "ps", ..] => return containers::ps(after(2)).await,
        ["container", "prune", ..] => return containers::prune(after(2)).await,
        ["container", "inspect", ..] => return system::inspect(Some("container"), after(2)).await,
        ["image", "ls" | "list", ..] => return images::list(after(2)).await,
        ["image", "rm" | "remove", ..] => return images::rm(after(2)).await,
        ["image", "inspect", ..] => return system::inspect(Some("image"), after(2)).await,
        ["image", "prune", ..] => return images::prune(after(2)).await,
        ["image" | "builder" | "buildx", "build", ..] => return build::build(after(2)).await,
        ["builder" | "buildx", "prune", ..] => return system::cache_prune(after(2)).await,
        ["volume", ..] => return system::volume(after(1)).await,
        ["network", ..] => return system::network(after(1)).await,
        ["system", "df", ..] => return system::df(after(2)).await,
        ["system", "prune", ..] => return system::prune(after(2)).await,
        ["system", "info" | "events", ..] => {}
        ["system", ..] => return Err("cr8 system has: df, events, info, prune".into()),
        _ => {}
    }
    let args = if ["container", "image", "system"].contains(&words[0]) { after(1) } else { args };
    let (name, rest) = args.split_first().ok_or_else(|| format!("cr8 {} needs one more word. See: cr8 help", words[0]))?;
    match name.as_str() {
        "ps" => containers::ps(rest).await,
        "run" => containers::run(rest).await,
        "create" => containers::create(rest).await,
        "exec" => containers::exec(rest).await,
        "start" => containers::start(rest).await,
        "attach" => containers::attach(rest).await,
        "stop" => containers::stop("stop", rest).await,
        "restart" => containers::stop("restart", rest).await,
        "pause" => containers::simple("pause", rest).await,
        "unpause" => containers::simple("unpause", rest).await,
        "kill" => containers::kill(rest).await,
        "rm" => containers::rm(rest).await,
        "wait" => containers::wait(rest).await,
        "rename" => containers::rename(rest).await,
        "update" => containers::update(rest).await,
        "logs" => containers::logs(rest).await,
        "top" => containers::top(rest).await,
        "stats" => containers::stats(rest).await,
        "port" => containers::port(rest).await,
        "diff" => containers::diff(rest).await,
        "cp" => containers::cp(rest).await,
        "export" => containers::export(rest).await,
        "commit" => containers::commit(rest).await,
        "images" => images::list(rest).await,
        "build" => build::build(rest).await,
        "pull" => images::pull(rest).await,
        "push" => images::push(rest).await,
        "rmi" => images::rm(rest).await,
        "tag" => images::tag(rest).await,
        "save" => images::save(rest).await,
        "load" => images::load(rest).await,
        "import" => images::import(rest).await,
        "history" => images::history(rest).await,
        "inspect" => system::inspect(None, rest).await,
        "info" => system::info(rest).await,
        "version" | "--version" | "-v" => system::version(rest).await,
        "events" => system::events(rest).await,
        "github" => github::main(rest).await,
        "init" => detect::init(rest).await,
        "snapshot" | "snapshots" => snapshots::main(rest).await,
        "debug" => debug::debug(rest).await,
        "shell" => debug::shell(rest).await,
        "device" | "devices" => device::main(rest).await,
        "backup" | "backups" => backup::main(rest).await,
        "upgrade" | "upgrades" => upgrade::main(rest).await,
        "names" => system::names(rest).await,
        "login" => login::login(rest).await,
        "logout" => login::logout(rest).await,
        "swarm" | "service" | "stack" | "node" | "secret" | "config" => Err("Cr8 has no Swarm. For several containers together there is: cr8 compose up".into()),
        "context" | "plugin" | "manifest" | "search" | "trust" | "buildx" | "builder" => Err(format!("Cr8 does not have {name}. See: cr8 help").into()),
        _ => Err(format!("there is no command {name:?}. See: cr8 help").into()),
    }
}

// ---- what many commands need ----

pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Seconds as "2026-01-31 12:00:00 +0000 UTC".
pub fn date(seconds: i64) -> String {
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds.max(0) as u64);
    format!("{} +0000 UTC", humantime::format_rfc3339_seconds(t).to_string().replace('T', " ").trim_end_matches('Z'))
}

/// The seconds in a time like "2026-01-31T12:00:00.5Z".
pub fn seconds(v: &Value) -> i64 {
    v.as_str().and_then(|t| humantime::parse_rfc3339_weak(t).ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

/// An id, short unless the whole of it is wanted.
pub fn id(v: &Value, whole: bool) -> String {
    let s = text(v);
    if whole { s } else { s.trim_start_matches("sha256:").chars().take(12).collect() }
}

/// An image that is only known by its id does not need all of it.
pub fn short(image: &str) -> String {
    if image.starts_with("sha256:") { id(&json!(image), false) } else { image.to_owned() }
}

fn unit(mut n: f64, step: f64, units: [&str; 5], digits: i32) -> String {
    let mut i = 0;
    while n >= step && i < 4 {
        n /= step;
        i += 1;
    }
    let before = if n >= 1.0 { n.log10().floor() as i32 + 1 } else { 1 };
    let s = format!("{n:.*}", (digits - before).max(0) as usize);
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { &s };
    format!("{s}{}", units[i])
}

/// 1234567 as "1.23MB".
pub fn size(n: f64) -> String {
    unit(n + 0.0, 1000.0, ["B", "kB", "MB", "GB", "TB"], 3) // the sum of nothing is -0
}

/// 1048576 as "1MiB".
pub fn binary(n: f64) -> String {
    unit(n + 0.0, 1024.0, ["B", "KiB", "MiB", "GiB", "TiB"], 4)
}

/// "64m", "1.5g" and friends in bytes.
pub fn bytes(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase();
    let at = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
    let unit = s[at..].trim().trim_end_matches('b').trim_end_matches('i');
    let unit = ["", "k", "m", "g", "t"].iter().position(|u| *u == unit)?;
    s[..at].parse::<f64>().ok().map(|n| (n * (1u64 << (10 * unit)) as f64) as u64)
}

pub fn labels(v: &Value) -> String {
    v.as_object().into_iter().flatten().map(|(k, v)| format!("{k}={}", text(v))).collect::<Vec<_>>().join(",")
}

/// "a=b" filters for a request.
pub fn filters(list: &[String]) -> Res<String> {
    let mut out = json!({});
    for f in list {
        let (k, v) = f.split_once('=').ok_or_else(|| format!("filter {f:?}: write it like name=web"))?;
        // label!=x has its ! before the =
        containers::push(&mut out[k.trim()], json!(v.trim()));
    }
    Ok(enc(&out.to_string()))
}

/// Works through a list of names at the same time and prints each answer in order. One that fails does not keep the others.
async fn each<F: Future<Output = Res<String>>>(names: &[String], f: impl Fn(String) -> F) -> Res<u8> {
    if names.is_empty() {
        return Err("name at least one".into());
    }
    let mut code = 0;
    for r in together(names.iter().cloned().map(f)).await {
        match r {
            Ok(s) => terminal::say(&s),
            Err(e) => {
                eprintln!("cr8: {e}");
                code = 1;
            }
        }
    }
    Ok(code)
}

/// Runs all of these at once, on this one thread. The answers keep the order.
pub async fn together<F: Future>(list: impl IntoIterator<Item = F>) -> Vec<F::Output> {
    let mut all: Vec<_> = list.into_iter().map(|f| (Box::pin(f), None)).collect();
    std::future::poll_fn(|cx| {
        let mut waits = false;
        for (f, out) in &mut all {
            if out.is_none() {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => *out = Some(v),
                    std::task::Poll::Pending => waits = true,
                }
            }
        }
        if waits { std::task::Poll::Pending } else { std::task::Poll::Ready(()) }
    })
    .await;
    all.into_iter().filter_map(|a| a.1).collect()
}

fn no_more(a: &args::Args, n: usize) -> Res<()> {
    a.rest.get(n).map_or(Ok(()), |w| Err(format!("{w:?} is one word too many").into()))
}

/// Saves an answer to a file, or passes it on to the next program.
async fn save_to(res: hyper::Response<hyper::body::Incoming>, file: Option<&str>) -> Res<u8> {
    use std::io::{IsTerminal, Write};
    if file.is_none() && std::io::stdout().is_terminal() {
        return Err("this would fill your terminal with unreadable data. Name a file with -o, or pass it on to another program".into());
    }
    let mut out = file.map(|f| std::fs::File::create(f).map_err(|e| format!("{f}: {e}"))).transpose()?;
    let mut body = res.into_body();
    while let Some(frame) = http_body_util::BodyExt::frame(&mut body).await {
        if let Ok(data) = frame?.into_data() {
            match &mut out {
                Some(f) => f.write_all(&data)?,
                None => terminal::show(1, &data),
            }
        }
    }
    Ok(0)
}

fn deleted(what: &str, list: &Value, freed: &Value) {
    let list: Vec<String> = list.as_array().into_iter().flatten().map(text).collect();
    if !list.is_empty() {
        terminal::say(&format!("Deleted {what}:\n{}\n", list.join("\n")));
    }
    if !freed.is_null() {
        terminal::say(&format!("Total reclaimed space: {}", size(freed.as_f64().unwrap_or(0.0))));
    }
}

fn default_platform() -> String {
    std::env::var("DOCKER_DEFAULT_PLATFORM").unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!([size(-0.0), size(999.0), size(1_234_567.0), size(775e6), size(10e9)], ["0B", "999B", "1.23MB", "775MB", "10GB"]);
        assert_eq!([binary(1048576.0), binary(97.5 * 1048576.0), binary(3.824 * 1073741824.0)], ["1MiB", "97.5MiB", "3.824GiB"]);
        assert_eq!(date(0), "1970-01-01 00:00:00 +0000 UTC");
    }
}
