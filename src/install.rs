//! `bd install` and `bd uninstall`.
use crate::{Config, Res, engine, flag, install_dir, load_config, platform, tool_name};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

/// Address, SHA-256, and file name; an empty name means an archive to unpack.
pub type Download = (&'static str, &'static str, &'static str);

pub async fn install(args: &[String]) -> Res<()> {
    // Installing again is also how people repair or update, so what they chose before stays.
    let saved = load_config(&[]);
    let data = std::path::absolute(flag(args, "--data").map_or(saved.data_root, PathBuf::from))?;
    let idle = flag(args, "--idle").map_or(saved.idle_minutes.to_string(), Into::into);
    let owner = flag(args, "--owner").map_or_else(platform::current_owner, Into::into);
    let idle_minutes = idle.parse().map_err(|_| "--idle needs a number of minutes")?;
    if !platform::is_admin() {
        return platform::elevate(&["install", "--data", data.to_str().ok_or("the data folder name is not valid text")?, "--idle", &idle, "--owner", &owner]);
    }
    // Two engines on one Linux computer fight over the same firewall rules, so use the one that is there.
    let attach = match platform::SYSTEM_ENGINE {
        Some(s) if engine::ping(s).await => s.into(),
        _ => String::new(),
    };
    let cfg = Config { data_root: data, owner, attach, idle_minutes };
    platform::stop_service()?;
    let dir = install_dir();
    let tools = dir.join("engine");
    std::fs::create_dir_all(&tools)?;
    let me = std::env::current_exe()?;
    for name in ["bd", "BetterDocker"].map(tool_name) {
        let (from, to) = (me.with_file_name(&name), dir.join(&name));
        if from != to {
            let _ = std::fs::remove_file(&to); // Linux cannot overwrite a program that is running
            std::fs::copy(&from, &to).map_err(|e| format!("{}: {e}", from.display()))?;
        }
    }
    for d in platform::DOWNLOADS {
        fetch(d, &tools).map_err(|e| format!("{}: {e}", d.0))?;
    }
    if !cfg.attach.is_empty() {
        println!("Using the Docker engine already running on this computer, with all its containers and images.");
    }
    std::fs::write(dir.join("config.json"), serde_json::to_vec_pretty(&cfg)?)?;
    platform::install(&dir)?;
    println!("\nOpen the window with: bd\nConnect an AI tool with: claude mcp add betterdocker -- bd mcp");
    Ok(())
}

pub fn uninstall() -> Res<()> {
    if !platform::is_admin() {
        return platform::elevate(&["uninstall"]);
    }
    let cfg = load_config(&[]);
    platform::uninstall(&install_dir())?;
    if cfg.attach.is_empty() {
        println!("BetterDocker is removed. Your images and volumes are still in {}", cfg.data_root.display());
    } else {
        println!("BetterDocker is removed. Your Docker engine was not touched.");
    }
    Ok(())
}

fn fetch((url, sha256, name): &Download, dir: &Path) -> Res<()> {
    println!("Downloading {}", url.rsplit('/').next().unwrap());
    let tmp = dir.join("download.tmp");
    // curl ships with Windows and nearly every Linux, so BetterDocker needs no TLS library of its own.
    let ok = Command::new(platform::CURL).args(["-fL", "--proto-redir", "=https", "--progress-bar", "-o"]).arg(&tmp).arg(url).status()?.success();
    if !ok {
        return Err("download failed".into());
    }
    let got = hash(&tmp)?;
    if got != *sha256 {
        std::fs::remove_file(&tmp)?;
        return Err(format!("checksum is {got}, expected {sha256}; the file was deleted").into());
    }
    if name.is_empty() {
        let ok = Command::new(platform::TAR).arg("-xf").arg(&tmp).arg("-C").arg(dir).arg("--strip-components=1").status()?.success();
        std::fs::remove_file(&tmp)?;
        return if ok { Ok(()) } else { Err("could not unpack it".into()) };
    }
    std::fs::rename(&tmp, dir.join(name))?;
    platform::make_executable(&dir.join(name))
}

fn hash(path: &Path) -> Res<String> {
    let (mut f, mut h, mut buf) = (std::fs::File::open(path)?, Sha256::new(), vec![0; 1 << 20]);
    loop {
        match f.read(&mut buf)? {
            0 => return Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect()),
            n => h.update(&buf[..n]),
        }
    }
}
