//! `bd install` and `bd uninstall`.
use crate::{Config, Res, flag, install_dir, load_config, platform, tool_name};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

/// Address, SHA-256, and file name; an empty name means an archive to unpack, a path means one file out of an archive.
pub type Download = (&'static str, &'static str, &'static str);

pub async fn install(args: &[String]) -> Res<()> {
    // Installing again is also how people repair or update, so what they chose before stays.
    let saved = load_config(&[]);
    let data = std::path::absolute(flag(args, "--data").map_or(saved.data_root, PathBuf::from))?;
    // Our own engine unless asked otherwise, also when an earlier version had picked Docker's.
    let attach = flag(args, "--attach").unwrap_or("").to_owned();
    if cfg!(windows) && !attach.is_empty() {
        return Err("--attach only works on Linux".into());
    }
    if !attach.is_empty() && !Path::new(&attach).exists() {
        return Err(format!("no engine listens at {attach}").into());
    }
    let owner = flag(args, "--owner").map_or_else(platform::current_owner, Into::into);
    if !platform::is_admin() {
        return platform::elevate(&["install", "--data", data.to_str().ok_or("the data folder name is not valid text")?, "--attach", &attach, "--owner", &owner]);
    }
    let cfg = Config { data_root: data, owner, attach };
    platform::stop_service()?;
    let dir = install_dir();
    let tools = dir.join("engine");
    std::fs::create_dir_all(&tools)?;
    let me = std::env::current_exe()?;
    let to = dir.join(tool_name("bd"));
    if me != to {
        let _ = std::fs::remove_file(&to); // Linux cannot overwrite a program that is running
        std::fs::copy(&me, &to).map_err(|e| format!("{}: {e}", me.display()))?;
        let window = me.with_file_name("window");
        if window.exists() {
            let _ = std::fs::remove_dir_all(dir.join("window"));
            copy_dir(&window, &dir.join("window")).map_err(|e| format!("could not copy the window (is it open?): {e}"))?;
        } else {
            println!("The window was not built, so only the command line is installed. The README says how to build it.");
        }
    }
    if cfg!(target_os = "linux") {
        // Docker's engine, from before BetterDocker had its own.
        for old in ["dockerd", "docker-proxy", "docker-init", "docker-buildx", "containerd", "containerd-shim-runc-v2", "ctr", "runc"] {
            let _ = std::fs::remove_file(tools.join(old));
        }
    }
    for d in platform::DOWNLOADS {
        fetch(d, &tools).map_err(|e| format!("{}: {e}", d.0))?;
    }
    if !cfg.attach.is_empty() {
        println!("Using the engine at {}, with all its containers and images.", cfg.attach);
    } else if cfg!(target_os = "linux") && Path::new("/var/run/docker.sock").exists() {
        println!("Docker is also installed here. Its containers, images and volumes stay with Docker and do not show up in BetterDocker.\nTo work with those instead: bd install --attach /var/run/docker.sock");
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

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let (path, to) = { let e = entry?; (e.path(), to.join(e.file_name())) };
        if path.is_dir() { copy_dir(&path, &to)? } else { std::fs::copy(&path, &to).map(drop)? }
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
    if name.is_empty() || name.contains('/') {
        let ok = Command::new(platform::TAR).arg("-xf").arg(&tmp).arg("-C").arg(dir).arg("--strip-components=1").args((!name.is_empty()).then_some(name)).status()?.success();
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
