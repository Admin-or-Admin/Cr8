//! `cr8 settings`: where Cr8 keeps things, and how much the Linux machine on Windows Home may use.
use crate::{Config, Res, engine::MOVED, http::*, install_dir, load_config, platform, service::Engine, storage};
use serde_json::{Map, Value, json};
use std::{path::PathBuf, sync::{Arc, atomic::Ordering::SeqCst}, time::Duration};

const HELP: &str = "Change one with: cr8 settings NAME VALUE. Running containers stop for this.

  storage FOLDER   moves images, containers and volumes there, also to another drive
  temp FOLDER      where downloads and builds keep temporary files; \"default\" keeps them with the rest
";
const HELP_HOME: &str = "  memory 4g        the most memory containers may use together
  cpus 4           processors containers may use
";

fn help() -> String {
    format!("{HELP}{}", if platform::is_home() { HELP_HOME } else { "" })
}

/// The command line already made it complete, and a window always sends a whole path.
fn folder(v: &str) -> Res<PathBuf> {
    let p = PathBuf::from(v);
    if !p.is_absolute() {
        return Err(format!("{v:?} is not a whole path, like D:\\Cr8").into());
    }
    Ok(std::path::absolute(p)?.components().collect())
}

pub fn memory(cfg: &Config) -> u64 {
    if cfg.memory > 0 { cfg.memory } else { (platform::memory_total() / 4).clamp(2 << 30, 8 << 30) }
}

fn all_cpus() -> u32 {
    std::thread::available_parallelism().map_or(2, |n| n.get() as u32)
}

pub fn cpus(cfg: &Config) -> u32 {
    if cfg.cpus > 0 { cfg.cpus.min(all_cpus()) } else { all_cpus() }
}

fn change(c: &mut Config, name: &str, value: &str) -> Res<()> {
    match name {
        "storage" => c.data_root = folder(value)?,
        "temp" => c.temp_root = if ["", "default"].contains(&value) { None } else { Some(folder(value)?) },
        "memory" => {
            let total = platform::memory_total();
            c.memory = crate::cli::bytes(value).filter(|n| (1 << 30..=total).contains(n)).ok_or(format!("memory is a size from 1g to the {:.1} GB of this PC, like 4g", total as f64 / (1u64 << 30) as f64))?;
        }
        "cpus" => c.cpus = value.parse().ok().filter(|n| (1..=all_cpus()).contains(n)).ok_or(format!("cpus is a number from 1 to {}", all_cpus()))?,
        _ => return Err(format!("there is no setting {name:?} on Windows\n\n{}", help()).into()),
    }
    Ok(())
}

/// Changes the saved settings, one change at a time.
pub fn update(f: impl FnOnce(&mut Config) -> Res<()>) -> Res<()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap();
    let mut cfg = load_config(&[]);
    f(&mut cfg)?;
    let part = install_dir().join("config.json.part");
    std::fs::write(&part, serde_json::to_vec_pretty(&cfg)?)?;
    Ok(std::fs::rename(part, install_dir().join("config.json"))?)
}

/// The window asks for the same names on every system. Memory and processors are only there where they can be set.
fn show(cfg: &Config) -> Value {
    let mut v = json!({ "storage": cfg.data_root, "temp": cfg.temp_root, "used": storage::used(&cfg.data_root), "free": storage::free(&cfg.data_root) });
    if platform::is_home() {
        (v["memory"], v["macMemory"], v["cpus"], v["macCpus"]) = (json!(memory(cfg)), json!(platform::memory_total()), json!(cpus(cfg)), json!(all_cpus()));
    }
    v
}

/// Changes what is wished for. The engine stops for it. Returns the old folder if a copy is left there.
async fn apply(engine: &Engine, wishes: Map<String, Value>) -> Res<Option<PathBuf>> {
    let old = load_config(&[]);
    let mut new = old.clone();
    for (name, value) in &wishes {
        if ["memory", "cpus"].contains(&name.as_str()) && !platform::is_home() {
            return Err(format!("there is no {name} to set: Windows containers use this PC's memory and processors directly").into());
        }
        change(&mut new, name, &value.as_str().map_or_else(|| value.to_string(), str::to_owned))?;
    }
    let moves = !storage::same(&old.data_root, &new.data_root);
    if !moves {
        new.data_root = old.data_root.clone();
    }
    let folders = moves || new.temp_root != old.temp_root;
    if folders && (!storage::same(&engine.cfg.data_root, &old.data_root) || engine.cfg.temp_root != old.temp_root) {
        return Err("this service was started with folders of its own, so they cannot be changed here".into());
    }
    // What cannot work is refused before anything stops for it.
    let (from, to, temp) = (old.data_root.clone(), new.data_root.clone(), new.temp_root.clone().filter(|_| new.temp_root != old.temp_root));
    tokio::task::spawn_blocking(move || {
        if let Some(t) = temp {
            storage::fit(&t)?;
            std::fs::create_dir_all(&t)?;
            platform::protect_temp(&t.join("cr8-temp"))?;
        }
        if moves { storage::can_move(&from, &to) } else { Ok(()) }
    })
    .await??;
    let mut slot = engine.state.lock().await; // whoever comes meanwhile waits
    if let Some(n) = slot.take() {
        n.close().await;
    }
    let (from, to) = (old.data_root.clone(), new.data_root.clone());
    let work = move || -> Res<bool> {
        let copied = moves && storage::move_data(&from, &to)?;
        // The list of shared folders may have changed since.
        let saved = update(|c| {
            *c = Config { shared: c.shared.take(), ..new };
            Ok(())
        });
        if let Err(e) = saved {
            if moves && !copied {
                std::fs::rename(&to, &from).map_err(|again| format!("{e}. Everything is in {} now and could not be moved back: {again}", to.display()))?;
            }
            return Err(format!("the settings could not be saved: {e}").into());
        }
        Ok(copied)
    };
    let done = tokio::task::spawn_blocking(work).await?;
    if done.is_ok() && folders {
        MOVED.store(true, SeqCst);
        tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(300)).await; // for the answer to arrive
            platform::serve_again()
        });
    }
    drop(slot);
    if done.is_err() {
        let _ = engine.ensure().await; // containers with a restart policy come back
    }
    Ok(done?.then_some(old.data_root))
}

/// The machine reads memory and processors when it starts, so the next request starts it with them. New folders need the service to start again.
pub async fn handle(engine: &Arc<Engine>, req: hyper::Request<hyper::body::Incoming>) -> Res<Value> {
    let mut left = None;
    if req.method() == hyper::Method::POST {
        let body = http_body_util::BodyExt::collect(http_body_util::Limited::new(req.into_body(), 1 << 20)).await?.to_bytes();
        let Value::Object(wishes) = serde_json::from_slice(&body)? else { return Err("settings are missing".into()) };
        // In a task of its own, so that closing the window or pressing Ctrl+C does not stop a move halfway.
        let e = engine.clone();
        left = tokio::spawn(async move { apply(&e, wishes).await }).await??;
    }
    let mut v = tokio::task::spawn_blocking(|| show(&load_config(&[]))).await?;
    v["left"] = json!(left);
    Ok(v)
}

pub async fn cli(args: &[String]) -> Res<()> {
    let whole = |p: &str| -> Res<String> { Ok(std::path::absolute(p)?.to_string_lossy().into_owned()) };
    let s = match args {
        [] => get("/_cr8/settings").await?,
        [name, value] => {
            let value = if name == "storage" || name == "temp" && value != "default" { whole(value)? } else { value.clone() };
            if name == "storage" {
                println!("Moving everything to {value}. Containers stop meanwhile. This can take a while on another drive.");
            }
            json_body(call(hyper::Method::POST, "/_cr8/settings", full(json!({ name: value }).to_string())).await?).await?
        }
        _ => return Err(help().into()),
    };
    let gb = |k: &str| s[k].as_f64().unwrap_or(0.0) / (1u64 << 30) as f64;
    println!("storage   {}   ({:.1} GB used, {:.0} GB free on that drive)", s["storage"].as_str().unwrap_or(""), gb("used"), gb("free"));
    println!("temp      {}", s["temp"].as_str().unwrap_or("with the storage"));
    if !s["memory"].is_null() {
        println!("memory    {:.1} GB of {:.1} GB\ncpus      {} of {}", gb("memory"), gb("macMemory"), s["cpus"], s["macCpus"]);
    }
    if let Some(old) = s["left"].as_str() {
        println!("\nThe old copy is still in {old}. Delete it when everything works in the new place.");
    }
    if args.is_empty() {
        println!("\n{}", help());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits() {
        let mut c = Config::default();
        assert!(memory(&c) >= 2 << 30 && cpus(&c) == all_cpus());
        change(&mut c, "memory", "1g").unwrap();
        change(&mut c, "cpus", "1").unwrap();
        assert_eq!((memory(&c), cpus(&c)), (1 << 30, 1));
        for (name, value) in [("memory", "100m"), ("memory", "9000g"), ("memory", "x"), ("cpus", "0"), ("cpus", "9999"), ("storage", "x"), ("temp", "x"), ("disk", "9g")] {
            assert!(change(&mut c, name, value).is_err(), "{name} {value}");
        }
        assert_eq!((c.memory, c.cpus), (1 << 30, 1));
        change(&mut c, "storage", r"D:/Data/Cr8/").unwrap();
        change(&mut c, "temp", r"D:\temp").unwrap();
        assert_eq!((c.data_root.to_str(), c.temp_root.as_deref()), (Some(r"D:\Data\Cr8"), Some(std::path::Path::new(r"D:\temp"))));
        change(&mut c, "temp", "default").unwrap();
        assert!(c.temp_root.is_none());
    }
}
