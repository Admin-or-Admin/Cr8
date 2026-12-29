//! `cr8 snapshot`: the state of a volume, such as a database, to go back to later. The engine does the work.
use super::{args, format, terminal::{self, say}, *};
use crate::Res;
use hyper::Method;
use std::io::IsTerminal;

const USAGE: &str = "Usage: cr8 snapshot COMMAND

  save VOLUME [NAME]          keep how a volume is right now. A database that uses it is paused for that moment
  ls [VOLUME]                 the snapshots there are
  restore VOLUME [SNAPSHOT]   go back to one, or to the newest that you saved; -y does not ask. Containers that use the volume
                              stop and start again. How it is now is saved first, so this can be undone the same way
  rm VOLUME SNAPSHOT...       delete some

  Instead of a volume, name the container that uses it. SNAPSHOT is an id or a name.";

pub async fn main(args: &[String]) -> Res<u8> {
    let (name, rest) = args.split_first().map_or(("ls", args), |(n, r)| (n.as_str(), r));
    match name {
        "save" | "create" => {
            let a = args::read("snapshot save", rest, &[], true)?;
            let volume = volume(a.rest.first().ok_or("which volume? See: cr8 volume ls")?, &list().await?).await?;
            let s = json_body(call(Method::POST, &format!("/_cr8/snapshots?volume={}&name={}", enc(&volume), enc(&a.rest[1..].join(" "))), empty()).await?).await?;
            say(&format!("Saved {volume} as {}: {}, of which {} are new", text(&s["Id"]), size(number(&s["Size"])), size(number(&s["New"]))));
            Ok(0)
        }
        "ls" | "list" => {
            let a = args::read("snapshot ls", rest, &["q,quiet", ",format="], true)?;
            no_more(&a, 1)?;
            let mut all = list().await?;
            if let Some(n) = a.rest.first() {
                let v = volume(n, &all).await?;
                all.retain(|s| s["Volume"] == v.as_str());
            }
            for s in &mut all {
                s["When"] = json!(date(s["Created"].as_i64().unwrap_or(0) / 1_000_000_000).get(..16));
                s["Whole"] = json!(size(number(&s["Size"])));
                s["Added"] = json!(size(number(&s["New"])));
            }
            let out = if a.on("quiet") { all.iter().map(|s| format!("{}\n", text(&s["Id"]))).collect() } else { format::list(&all, &[("VOLUME", "Volume"), ("SNAPSHOT", "Id"), ("SAVED (UTC)", "When"), ("SIZE", "Whole"), ("NEW IN IT", "Added"), ("NAME", "Name")], a.get("format"))? };
            terminal::show(1, out.as_bytes());
            Ok(0)
        }
        "restore" => {
            let a = args::read("snapshot restore", rest, &["y,yes"], true)?;
            let all = list().await?;
            let volume = volume(a.rest.first().ok_or("which volume? See: cr8 snapshot ls")?, &all).await?;
            let wanted = a.rest[1..].join(" ");
            let s = pick(&all, &volume, &wanted)?;
            let title = format!("{}{}", date(s["Created"].as_i64().unwrap_or(0) / 1_000_000_000).get(..16).unwrap_or(""), Some(text(&s["Name"])).filter(|n| !n.is_empty()).map_or(String::new(), |n| format!(" ({n})")));
            if !a.on("yes") {
                if !std::io::stdin().is_terminal() {
                    return Err("say --yes to go back without being asked".into());
                }
                let users = get(&format!("/containers/json?filters={}", filters(&[format!("volume={volume}")])?)).await?;
                let users: Vec<String> = users.as_array().into_iter().flatten().map(|c| text(&c["Names"][0]).trim_start_matches('/').to_owned()).collect();
                let stops = if users.is_empty() { String::new() } else { format!(" {} will stop and start again.", users.join(", ")) };
                if !terminal::ask(&format!("This puts {volume} back to {title}.{stops} How it is now is saved first. Go on?")) {
                    return Ok(1);
                }
            }
            let r = json_body(call(Method::POST, &format!("/_cr8/snapshots/{}/{}/restore", enc(&volume), enc(&text(&s["Id"]))), empty()).await?).await?;
            say(&format!("{volume} is as it was on {title}{}", r["Before"]["Id"].as_str().map_or(String::new(), |id| format!(". To undo this: cr8 snapshot restore {volume} {id}"))));
            Ok(0)
        }
        "rm" | "remove" => {
            let a = args::read("snapshot rm", rest, &[], true)?;
            let all = list().await?;
            let volume = volume(a.rest.first().ok_or("which volume, and which snapshot? See: cr8 snapshot ls")?, &all).await?;
            if a.rest.len() < 2 {
                return Err("which snapshot? See: cr8 snapshot ls".into());
            }
            each(&a.rest[1..], |n| {
                let id = pick(&all, &volume, &n).map(|s| text(&s["Id"]));
                let volume = &volume;
                async move {
                    let id = id?;
                    call(Method::DELETE, &format!("/_cr8/snapshots/{}/{}", enc(volume), enc(&id)), empty()).await.map(|_| id)
                }
            }).await
        }
        _ => {
            say(USAGE);
            Ok(if ["help", "-h", "--help"].contains(&name) { 0 } else { 1 })
        }
    }
}

fn number(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

async fn list() -> Res<Vec<Value>> {
    match get("/_cr8/snapshots").await {
        Ok(v) => Ok(v.as_array().cloned().unwrap_or_default()),
        Err(_) if cfg!(windows) => Err("snapshots do not work on Windows yet. To save a volume: cr8 volume export NAME FILE.tar.gz".into()),
        Err(_) if get("/_cr8/status").await.is_ok_and(|s| s["Attached"] == true) => Err("only Cr8's own engine has snapshots. To save a volume of this one: cr8 volume export NAME FILE.tar.gz".into()),
        Err(e) => Err(e),
    }
}

/// A volume by its name, also a deleted one that has snapshots, or the volume of a container.
async fn volume(name: &str, snapshots: &[Value]) -> Res<String> {
    if snapshots.iter().any(|s| s["Volume"] == name) || get(&format!("/volumes/{}", enc(name))).await.is_ok() {
        return Ok(name.to_owned());
    }
    let c = get(&format!("/containers/{}/json", enc(name))).await.map_err(|_| format!("there is no volume and no container called {name}"))?;
    let all: Vec<String> = c["Mounts"].as_array().into_iter().flatten().filter(|m| m["Type"] == "volume").map(|m| text(&m["Name"])).collect();
    match &all[..] {
        [one] => Ok(one.clone()),
        [] => Err(format!("the container {name} has no volume").into()),
        _ => Err(format!("the container {name} has several volumes. Name one: {}", all.join(", ")).into()),
    }
}

/// By id, by name, or the newest that someone made on purpose. The list starts with the newest.
fn pick<'a>(all: &'a [Value], volume: &str, wanted: &str) -> Res<&'a Value> {
    let mut own = all.iter().filter(|s| s["Volume"] == volume);
    if wanted.is_empty() {
        return own.find(|s| s["Own"] != true).ok_or_else(|| format!("{volume} has no snapshot yet. Make one with: cr8 snapshot save {volume}").into());
    }
    let own: Vec<&Value> = own.collect();
    own.iter().find(|s| s["Id"] == wanted).or_else(|| own.iter().find(|s| s["Name"] == wanted)).copied().ok_or_else(|| format!("{volume} has no snapshot {wanted:?}. See: cr8 snapshot ls {volume}").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks() {
        let all = [json!({ "Volume": "a", "Id": "3", "Name": "Before going back", "Own": true }), json!({ "Volume": "b", "Id": "9" }), json!({ "Volume": "a", "Id": "2", "Name": "x" }), json!({ "Volume": "a", "Id": "1", "Name": "x" })];
        let id = |w: &str| pick(&all, "a", w).map(|s| text(&s["Id"])).unwrap_or_default();
        assert_eq!((id(""), id("1"), id("x"), id("Before going back"), id("9")), ("2".into(), "1".into(), "2".into(), "3".into(), String::new()));
    }
}
