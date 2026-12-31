//! `cr8 settings`: how much the Linux machine on Windows Home may use.
use crate::{Config, Res, engine::Native, http::*, install_dir, load_config, platform, service::Engine};
use serde_json::{Value, json};

const HELP: &str = "Change one with: cr8 settings NAME VALUE. Running containers stop for this.

  memory 4g   the most memory containers may use together
  cpus 4      processors containers may use
";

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
        "memory" => {
            let total = platform::memory_total();
            c.memory = crate::cli::bytes(value).filter(|n| (1 << 30..=total).contains(n)).ok_or(format!("memory is a size from 1g to the {:.1} GB of this PC, like 4g", total as f64 / (1u64 << 30) as f64))?;
        }
        "cpus" => c.cpus = value.parse().ok().filter(|n| (1..=all_cpus()).contains(n)).ok_or(format!("cpus is a number from 1 to {}", all_cpus()))?,
        _ => return Err(format!("there is no setting {name:?} on Windows\n\n{HELP}").into()),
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

/// The window asks for the same names on every system.
fn show(cfg: &Config) -> Value {
    json!({ "memory": memory(cfg), "macMemory": platform::memory_total(), "cpus": cpus(cfg), "macCpus": all_cpus() })
}

/// The machine reads the settings when it starts, so a change stops it, and the next request starts it again.
pub async fn handle(engine: &Engine, req: hyper::Request<hyper::body::Incoming>) -> Res<Value> {
    if req.method() == hyper::Method::POST {
        let body = http_body_util::BodyExt::collect(http_body_util::Limited::new(req.into_body(), 1 << 20)).await?.to_bytes();
        let wishes: Value = serde_json::from_slice(&body)?;
        let mut slot = engine.state.lock().await;
        let wishes = wishes.as_object().ok_or("settings are missing")?;
        update(|cfg| wishes.iter().try_for_each(|(name, value)| change(cfg, name, &value.as_str().map_or_else(|| value.to_string(), str::to_owned))))?;
        if let Some(Native::Linux(m)) = slot.take().as_deref() {
            m.stop().await;
        }
    }
    Ok(show(&load_config(&[])))
}

pub async fn cli(args: &[String]) -> Res<()> {
    if !platform::is_home() {
        return Err("there is nothing to set: Windows containers use this PC's memory and processors directly".into());
    }
    match args {
        [] => {}
        [name, value] => post("/_cr8/settings", json!({ name: value })).await?,
        _ => return Err(HELP.into()),
    }
    let s = get("/_cr8/settings").await?;
    let gb = |k: &str| s[k].as_f64().unwrap_or(0.0) / (1u64 << 30) as f64;
    println!("memory    {:.1} GB of {:.1} GB\ncpus      {} of {}", gb("memory"), gb("macMemory"), s["cpus"], s["macCpus"]);
    if args.is_empty() {
        println!("\n{HELP}");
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
        for (name, value) in [("memory", "100m"), ("memory", "9000g"), ("memory", "x"), ("cpus", "0"), ("cpus", "9999"), ("storage", "x")] {
            assert!(change(&mut c, name, value).is_err(), "{name} {value}");
        }
        assert_eq!((c.memory, c.cpus), (1 << 30, 1));
    }
}
