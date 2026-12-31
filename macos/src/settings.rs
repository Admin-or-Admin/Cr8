//! `cr8 settings`: where Cr8 keeps things on a Mac, and how much it may use.
use crate::{Config, Res, http::*, install_dir, machine, service::Engine};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

pub const HELP: &str = "Change one with: cr8 settings NAME VALUE

  storage FOLDER        moves images, containers and volumes there, also to another drive
  storage --use FOLDER  uses what is already in that folder, and leaves the old folder as it is
  storage --new         starts with an empty disk after the old one was lost
  temp FOLDER           where downloads and builds keep temporary files; \"default\" keeps them with the rest
  memory 4g             the most memory containers may use together
  cpus 4                processors containers may use
  disk 200g             the most space containers may use; it only takes what is really in use
  folders /Users,...    folders of this Mac that containers may use. The Linux machine only sees those that one does use
  sleep 1               minutes without running containers and open windows after which the Linux machine stops, so that
                        it uses no memory. The next command starts it in under half a second. \"off\" keeps it on
  tidy 7                days after which unused leftovers of builds are deleted: the build cache, and images that
                        lost their name to a newer one. Never containers, volumes or images with a name. \"off\" keeps all
  engine own            Cr8's own engine; \"auto\" uses Docker Desktop, OrbStack or Colima, a path uses that socket
";

pub fn save(cfg: &Config) -> Res<()> {
    let (dir, file) = (install_dir(), install_dir().join("config.json"));
    std::fs::create_dir_all(&dir)?;
    let part = dir.join("config.json.part");
    std::fs::write(&part, serde_json::to_vec_pretty(cfg)?)?;
    Ok(std::fs::rename(part, file)?)
}

pub fn show(cfg: &Config) -> Value {
    let disk = cfg.data_root.join(machine::DISK);
    json!({
        "storage": cfg.data_root, "temp": cfg.temp_root, "memory": machine::memory(cfg), "cpus": machine::cpus(cfg), "disk": machine::disk_limit(cfg),
        "folders": machine::folders(cfg), "engine": if cfg.attach.is_empty() { "own" } else { &cfg.attach },
        "sleep": machine::sleep_after(cfg), "tidy": machine::tidy_days(cfg), "used": machine::taken(&disk), "free": machine::space(&cfg.data_root).map_or(0, |s| s.1), "macMemory": machine::memory_of_mac(),
        "macCpus": std::thread::available_parallelism().map_or(1, |n| n.get()),
    })
}

fn folder(v: &str) -> Res<PathBuf> {
    // The command line already made it complete, and a window always sends a whole path.
    Some(PathBuf::from(v)).filter(|p| p.is_absolute()).ok_or_else(|| format!("{v:?} is not a whole path, like /Volumes/Drive/Cr8").into())
}

fn size(v: &str, least: u64, name: &str) -> Res<u64> {
    let n = crate::cli::bytes(v).ok_or(format!("{name}: {v:?} is not a size like 4g"))?;
    if n < least { Err(format!("{name} needs at least {} MB", least >> 20).into()) } else { Ok(n) }
}

/// Works out the new settings. Moving the disk is part of it, so nothing else may use the disk meanwhile.
pub fn change(old: &Config, name: &str, value: &str) -> Res<Config> {
    let mut c = old.clone();
    match name {
        "storage" => {
            c.data_root = folder(value)?;
            if c.data_root != old.data_root {
                machine::move_disk(&old.data_root, &c.data_root)?;
                c.made_at = old.made_at.is_some().then(|| c.data_root.join(machine::DISK));
            }
        }
        "storage-use" => {
            c.data_root = folder(value)?;
            let disk = c.data_root.join(machine::DISK);
            if !disk.exists() {
                return Err(format!("there is no {} in {value}", machine::DISK).into());
            }
            c.made_at = Some(disk);
        }
        "storage-new" => {
            if old.data_root.join(machine::DISK).exists() {
                return Err("the disk is there, so there is nothing to replace".into());
            }
            c.made_at = None;
        }
        "temp" => {
            c.temp_root = if ["", "default"].contains(&value) { None } else { Some(folder(value)?) };
            c.temp_root.as_deref().map_or(Ok(()), machine::fit)?;
        }
        "memory" => {
            c.memory = size(value, 1 << 30, name)?;
            if c.memory > machine::memory_of_mac() {
                return Err(format!("this Mac has {} GB", machine::memory_of_mac() >> 30).into());
            }
        }
        "cpus" => {
            let most = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
            c.cpus = value.parse().ok().filter(|n| (1..=most).contains(n)).ok_or(format!("cpus is a number from 1 to {most}"))?;
        }
        "disk" => {
            c.disk = size(value, 10 << 30, name)?;
            let now = std::fs::metadata(old.data_root.join(machine::DISK)).map_or(0, |m| m.len());
            if c.disk < now {
                return Err(format!("the disk may already grow to {} GB. It cannot be limited to less later, but it only takes the space that is really in use", now >> 30).into());
            }
        }
        "sleep" => c.sleep = Some(if value == "off" { 0 } else { value.trim_end_matches('m').parse().map_err(|_| "sleep is a number of minutes, or off")? }),
        "tidy" => c.tidy = Some(if value == "off" { 0 } else { value.trim_end_matches('d').parse().map_err(|_| "tidy is a number of days, or off")? }),
        "folders" => {
            c.folders = value.split(',').map(str::trim).filter(|f| !f.is_empty()).map(str::to_owned).collect();
            if let Some(f) = c.folders.iter().find(|f| !f.starts_with('/') || *f == "/" || !std::path::Path::new(f).is_dir()) {
                return Err(format!("{f} is not a folder that can be shared").into());
            }
            c.folders = c.folders.iter().map(|f| machine::real_path(f)).collect();
        }
        "engine" => c.attach = if value == "own" { String::new() } else if value == "auto" || value.starts_with('/') { value.into() } else { return Err("engine is own, auto or the path of a socket".into()) },
        _ => return Err(format!("there is no setting {name:?}\n\n{HELP}").into()),
    }
    Ok(c)
}

pub async fn handle(engine: &Arc<Engine>, req: hyper::Request<hyper::body::Incoming>) -> Res<Value> {
    if req.method() == hyper::Method::POST {
        let body = http_body_util::BodyExt::collect(http_body_util::Limited::new(req.into_body(), 1 << 20)).await?.to_bytes();
        let v: Value = serde_json::from_slice(&body)?;
        for (name, value) in v.as_object().ok_or("settings are missing")? {
            let value = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
            engine.change(name, &value).await?;
        }
    }
    Ok(show(&engine.settings().await))
}

fn gb(v: &Value) -> String {
    let n = v.as_u64().unwrap_or(0) as f64 / (1u64 << 30) as f64;
    if n < 10.0 { format!("{n:.1} GB") } else { format!("{n:.0} GB") }
}

pub async fn cli(args: &[&str]) -> Res<()> {
    let whole = |p: &str| -> Res<String> { Ok(std::path::absolute(p)?.to_string_lossy().into_owned()) };
    let change = match args {
        [] => None,
        ["storage", "--use", f] => Some(("storage-use", whole(f)?)),
        ["storage", "--new"] => Some(("storage-new", String::new())),
        ["temp", "default"] => Some(("temp", "default".into())),
        [name @ ("storage" | "temp"), f] if !f.starts_with('-') => Some((*name, whole(f)?)),
        [name, value] => Some((*name, (*value).into())),
        _ => return Err(HELP.into()),
    };
    if let Some((name, value)) = &change {
        if *name == "storage" {
            println!("Moving everything to {value}. Containers stop meanwhile. This can take a while on another drive.");
        }
        post("/_cr8/settings", json!({ *name: value })).await?;
    }
    let s = get("/_cr8/settings").await?;
    let t = |k: &str| s[k].as_str().unwrap_or("").to_owned();
    println!("storage   {}   ({} used, {} free on that disk)", t("storage"), gb(&s["used"]), gb(&s["free"]));
    println!("temp      {}", if s["temp"].is_null() { "with the storage".into() } else { t("temp") });
    println!("memory    {} of {}", gb(&s["memory"]), gb(&s["macMemory"]));
    println!("cpus      {} of {}", s["cpus"], s["macCpus"]);
    println!("disk      grows up to {}", gb(&s["disk"]));
    println!("sleep     {}", if s["sleep"] == 0 { "off".into() } else { format!("after {} minute{} with nothing to do", s["sleep"], if s["sleep"] == 1 { "" } else { "s" }) });
    println!("tidy      {}", if s["tidy"] == 0 { "off".into() } else { format!("leftovers of builds go after {} days without use", s["tidy"]) });
    println!("folders   {}", s["folders"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", "));
    println!("engine    {}", t("engine"));
    if change.is_none() {
        println!("\n{HELP}");
    }
    Ok(())
}
