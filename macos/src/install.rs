//! `cr8 install` and `cr8 uninstall`. There is no service to set up on macOS: `cr8` starts its own when it is needed.
use crate::{Res, download::fetch, flag, install_dir, load_config, machine, me, platform, settings};

pub async fn install(args: &[String]) -> Res<()> {
    tools()?;
    link()?;
    for (name, flag_name) in [("storage", "--data"), ("temp", "--temp")] {
        if let Some(v) = flag(args, flag_name) {
            platform::wake().await?;
            settings::cli(&[name, v]).await?;
        }
    }
    Ok(())
}

/// Where Homebrew and other programs put their commands. The first one that this user may write to gets ours.
const COMMANDS: [&str; 2] = ["/opt/homebrew/bin/cr8", "/usr/local/bin/cr8"];

/// Makes `cr8` work in every terminal. Whatever another program put there stays.
fn link() -> Res<()> {
    let program = me()?;
    for at in COMMANDS {
        if std::fs::read_link(at).is_ok_and(|to| to.ends_with("cr8")) {
            let _ = std::fs::remove_file(at); // ours, perhaps of an older version somewhere else
        }
        if std::os::unix::fs::symlink(&program, at).is_ok() {
            println!("The command cr8 now works in every terminal, through {at}.");
            return Ok(());
        }
    }
    println!("To use the command cr8 in every terminal: sudo ln -s '{}' {}", program.display(), COMMANDS[1]);
    Ok(())
}

/// Only the command line tools, for those who do not have them.
fn tools() -> Res<()> {
    let tools = install_dir().join("engine");
    std::fs::create_dir_all(&tools)?;
    for d in platform::DOWNLOADS {
        fetch(d, &tools).map_err(|e| format!("{}: {e}", d.0))?;
    }
    println!("\nOpen the window with: cr8\nChoose where things are kept with: cr8 settings");
    Ok(())
}

/// Ends the service and removes what Cr8 put on this Mac. Images and volumes only when asked for.
pub async fn uninstall(args: &[String]) -> Res<()> {
    let data = args.iter().any(|a| a == "--data");
    let (cfg, dir) = (load_config(&[]), install_dir());
    let disk = cfg.data_root.join(machine::DISK);
    let gb = |n: u64| format!("{:.1} GB", n as f64 / 1e9);
    println!("This stops all containers and deletes:\n  {}  (settings, logs and command line programs)", dir.display());
    match (disk.exists(), data) {
        (true, true) => println!("  {}  (ALL images, containers and volumes, {})", disk.display(), gb(machine::taken(&disk))),
        (true, false) => println!("\nThis stays, unless you add --data:\n  {}  (all images, containers and volumes, {})", disk.display(), gb(machine::taken(&disk))),
        _ => {}
    }
    print!("\n{} ", if data && disk.exists() { "Volumes cannot be brought back. Type delete to go on:" } else { "Go on? [y/N]" });
    std::io::Write::flush(&mut std::io::stdout())?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    let answer = answer.trim().to_lowercase();
    if !(answer == "delete" || !(data && disk.exists()) && ["y", "yes"].contains(&answer.as_str())) {
        println!("Nothing was deleted.");
        return Ok(());
    }
    if platform::dial(&crate::sock()).await.is_ok() {
        crate::http::post("/_cr8/quit", serde_json::Value::Null).await?;
    }
    machine::unused(&cfg.data_root).await?;
    machine::forget_temp(&cfg);
    if data {
        machine::forget_disk(&cfg.data_root);
    }
    let program = me()?;
    for at in COMMANDS {
        if std::fs::read_link(at).is_ok_and(|to| to == program) {
            let _ = std::fs::remove_file(at);
        }
    }
    // Only what is ours, by name: the disk is in the same folder unless another one was chosen.
    let _ = std::fs::remove_dir_all(dir.join("engine"));
    for f in ["config.json", "config.json.part", "service.log", "machine.log"] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    let _ = std::fs::remove_file(cfg.data_root.join("cr8.lock"));
    let _ = std::fs::remove_dir(&dir);
    println!("Done. The program itself is {}: delete it like any other file.", program.display());
    if !data && disk.exists() {
        println!("To use what is left with a new Cr8: cr8 settings storage --use '{}'", cfg.data_root.display());
    }
    Ok(())
}
