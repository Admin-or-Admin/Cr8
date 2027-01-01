//! `cr8 backup`: backups of volumes that make themselves. The service does the work, also while nobody is looking.
use super::{args, format, terminal::{self, say}, *};
use crate::Res;
use hyper::Method;
use std::io::IsTerminal;

const USAGE: &str = "Usage: cr8 backup [COMMAND]

  cr8 backup                      what is set, and the last backup of every volume
  on FOLDER [OPTIONS]             save every volume with a name to this folder from now on, which may be on another drive
        --every 1d                how often: 6h, 1d, 7d. One day without this
        --keep 7                  how many of each volume stay. The oldest go once there is a new one
        --skip VOLUME             leave this one out; can be given several times
  off                             stop doing so. The backups there are stay
  now [VOLUME]                    make one right away
  ls VOLUME                       the backups of a volume
  restore VOLUME [FILE]           put one back, or the newest; -y does not ask. Containers that use the volume stop and start
                                  again. How it is now is kept as a snapshot, so this can be undone

  A backup is a plain .tar.gz. While one is made, a database is only paused for a moment.";

pub async fn main(args: &[String]) -> Res<u8> {
    let (name, rest) = args.split_first().map_or(("status", args), |(n, r)| (n.as_str(), r));
    match name {
        "status" => status(&get("/_cr8/backups").await?),
        "on" => {
            let a = args::read("backup on", rest, &[",every=", ",keep=", ",skip="], true)?;
            no_more(&a, 1)?;
            let mut wish = json!({ "On": true });
            if let Some(f) = a.rest.first() {
                wish["Folder"] = json!(std::path::absolute(f)?);
            }
            if let Some(e) = a.get("every") {
                let time = humantime::parse_duration(e).map_err(|_| format!("{e:?} is not a time like 6h or 1d"))?;
                wish["Every"] = json!(time.as_secs() / 3600);
            }
            if let Some(k) = a.get("keep") {
                wish["Keep"] = json!(k.parse::<u64>().map_err(|_| format!("{k:?} is not a number"))?);
            }
            let skip = a.all("skip");
            if !skip.is_empty() {
                wish["Skip"] = json!(skip);
            }
            let v = json_body(call(Method::POST, "/_cr8/backups", full(wish.to_string())).await?).await?;
            say(&format!("Every volume with a name is saved to {} {}, and the newest {} stay. The first round begins within a minute.", text(&v["Folder"]), often(&v), v["Keep"]));
            Ok(0)
        }
        "off" => {
            call(Method::POST, "/_cr8/backups", full(json!({ "On": false }).to_string())).await?;
            say("No more backups are made. Those there are stay.");
            Ok(0)
        }
        "now" => {
            let a = args::read("backup now", rest, &[], true)?;
            no_more(&a, 1)?;
            let v = json_body(call(Method::POST, &format!("/_cr8/backups/run?volume={}", enc(a.rest.first().map_or("", String::as_str))), empty()).await?).await?;
            status(&v)
        }
        "ls" | "list" => {
            let a = args::read("backup ls", rest, &["q,quiet"], true)?;
            let [volume] = &a.rest[..] else { return Err("which volume? See: cr8 backup".into()) };
            let mut all = get(&format!("/_cr8/backups/files?volume={}", enc(volume))).await?.as_array().cloned().unwrap_or_default();
            for f in &mut all {
                f["Whole"] = json!(size(f["Size"].as_f64().unwrap_or(0.0)));
            }
            let out = if a.on("quiet") { all.iter().map(|f| format!("{}\n", text(&f["File"]))).collect() } else { format::list(&all, &[("BACKUP", "File"), ("SIZE", "Whole")], None)? };
            terminal::show(1, out.as_bytes());
            Ok(0)
        }
        "restore" => {
            let a = args::read("backup restore", rest, &["y,yes"], true)?;
            let volume = a.rest.first().ok_or("which volume? See: cr8 backup")?;
            let file = a.rest[1..].join(" "); // the names have spaces
            let have = get(&format!("/_cr8/backups/files?volume={}", enc(volume))).await?;
            let file = if file.is_empty() { text(&have[0]["File"]) } else { file };
            if file.is_empty() {
                return Err(format!("there is no backup of {volume}").into());
            }
            if !a.on("yes") {
                if !std::io::stdin().is_terminal() {
                    return Err("say --yes to put it back without being asked".into());
                }
                if !terminal::ask(&format!("This puts {volume} back to {file}. Containers that use it stop and start again, and how it is now is kept as a snapshot. Go on?")) {
                    return Ok(1);
                }
            }
            let r = json_body(call(Method::POST, &format!("/_cr8/backups/restore?volume={}&file={}", enc(volume), enc(&file)), empty()).await?).await?;
            say(&format!("{volume} is as it was in {}{}", text(&r["File"]), r["Before"]["Id"].as_str().map_or(String::new(), |id| format!(". To undo this: cr8 snapshot restore {volume} {id}"))));
            Ok(0)
        }
        _ => {
            say(USAGE);
            Ok(if ["help", "-h", "--help"].contains(&name) { 0 } else { 1 })
        }
    }
}

fn often(v: &Value) -> String {
    match v["Every"].as_u64().unwrap_or(24) {
        1 => "every hour".into(),
        24 => "every day".into(),
        168 => "every week".into(),
        h if h % 24 == 0 => format!("every {} days", h / 24),
        h => format!("every {h} hours"),
    }
}

fn status(v: &Value) -> Res<u8> {
    let when = |s: &Value| date(s.as_i64().unwrap_or(0)).get(..16).unwrap_or("").to_owned();
    if v["On"] == true {
        say(&format!("Backups go to {} {}. Next: {} UTC. The newest {} of each stay.", text(&v["Folder"]), often(v), when(&v["Next"]), v["Keep"]));
    } else {
        say("No backups are made by themselves. Start with: cr8 backup on FOLDER");
    }
    let problem = text(&v["Problem"]);
    if !problem.is_empty() {
        say(&problem);
    }
    let rows: Vec<Value> = v["Volumes"].as_array().into_iter().flatten().map(|b| {
        let at = b["At"].as_i64().unwrap_or(0);
        json!({ "Name": b["Name"], "Last": if at == 0 { "never".into() } else { when(&b["At"]) }, "Count": b["Count"], "Size": size(b["Size"].as_f64().unwrap_or(0.0)), "Note": if b["Skip"] == true { "left out".into() } else { text(&b["Problem"]) } })
    }).collect();
    if !rows.is_empty() {
        say("");
        terminal::show(1, format::list(&rows, &[("VOLUME", "Name"), ("LAST (UTC)", "Last"), ("BACKUPS", "Count"), ("SIZE", "Size"), ("", "Note")], None)?.as_bytes());
    }
    Ok(!problem.is_empty() as u8)
}
