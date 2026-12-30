//! `cr8 install` and `cr8 uninstall`.
use crate::{Config, Res, flag, install_dir, load_config, me, platform, tool_name};
use std::path::{Path, PathBuf};

pub async fn install(args: &[String]) -> Res<()> {
    // Installing again is also how people repair or update, so what they chose before stays.
    let saved = load_config(&[]);
    let data = std::path::absolute(flag(args, "--data").map_or(saved.data_root, PathBuf::from))?;
    // --temp "" goes back to keeping them with everything else.
    let temp = match flag(args, "--temp") {
        Some("") => None,
        Some(t) => Some(std::path::absolute(t)?),
        None => saved.temp_root,
    };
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
        return platform::elevate(&["install", "--data", data.to_str().ok_or("the data folder name is not valid text")?, "--temp", temp.as_ref().map_or(Some(""), |t| t.to_str()).ok_or("the temp folder name is not valid text")?, "--attach", &attach, "--owner", &owner]);
    }
    #[allow(clippy::needless_update)] // only Windows has more, which an update keeps
    let cfg = Config { data_root: data, temp_root: temp, owner, attach, ..load_config(&[]) };
    platform::stop_service()?;
    let dir = install_dir();
    std::fs::create_dir_all(&dir)?;
    // Programs of Docker's, which earlier versions downloaded.
    let _ = std::fs::remove_dir_all(dir.join("engine"));
    let me = me()?;
    let to = dir.join(tool_name("cr8"));
    if me != to {
        // Windows holds the old program for a moment after its service has stopped.
        for i in 0.. {
            let _ = std::fs::remove_file(&to); // Linux cannot overwrite a program that is running
            match std::fs::copy(&me, &to) {
                Ok(_) => break,
                Err(_) if cfg!(windows) && i < 50 => std::thread::sleep(std::time::Duration::from_millis(200)),
                Err(e) => return Err(format!("{} to {}: {e}", me.display(), to.display()).into()),
            }
        }
        let machine = me.with_file_name("vm"); // only on Windows, for its Home edition
        if machine.exists() {
            let _ = std::fs::remove_dir_all(dir.join("vm"));
            copy_dir(&machine, &dir.join("vm")).map_err(|e| format!("could not copy the Linux machine: {e}"))?;
        }
        let window = me.with_file_name("window");
        if window.exists() {
            let _ = std::fs::remove_dir_all(dir.join("window"));
            copy_dir(&window, &dir.join("window")).map_err(|e| format!("could not copy the window (is it open?): {e}"))?;
        } else {
            println!("The window was not built, so only the command line is installed. The README says how to build it.");
        }
    }
    if !cfg.attach.is_empty() {
        println!("Using the engine at {}, with all its containers and images.", cfg.attach);
    } else if cfg!(target_os = "linux") && Path::new("/var/run/docker.sock").exists() {
        println!("Docker is also installed here. Its containers, images and volumes stay with Docker and do not show up in Cr8.\nTo work with those instead: cr8 install --attach /var/run/docker.sock");
    }
    std::fs::write(dir.join("config.json"), serde_json::to_vec_pretty(&cfg)?)?;
    platform::install(&dir)?;
    println!("\nOpen the window with: cr8\nConnect an AI tool with: claude mcp add cr8 -- cr8 mcp");
    Ok(())
}

pub async fn uninstall(_: &[String]) -> Res<()> {
    if !platform::is_admin() {
        return platform::elevate(&["uninstall"]);
    }
    let cfg = load_config(&[]);
    platform::uninstall(&install_dir())?;
    if cfg.attach.is_empty() {
        println!("Cr8 is removed. Your images and volumes are still in {}", cfg.data_root.display());
    } else {
        println!("Cr8 is removed. Your Docker engine was not touched.");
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
