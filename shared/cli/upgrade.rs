//! `cr8 upgrade`: which containers have a newer image waiting, changing over to it, and going back.
use super::{args, containers, images, login, terminal::{self, say}, *};
use crate::Res;
use hyper::Method;
use std::{collections::HashMap, io::IsTerminal, time::{Duration, Instant}};

const USAGE: &str = "Usage: cr8 upgrade [OPTIONS] [CONTAINER...]

  cr8 upgrade                 asks the registries which containers have a newer image. Changes nothing
  cr8 upgrade NAME...         downloads the newer image and puts it under the container, which keeps its settings, volumes and
                              networks. If it does not run well with it, everything goes back to how it was
  cr8 upgrade --all           the same for all containers that have one
  cr8 upgrade --undo NAME     back to the image, files and volumes from before the update; -y does not ask.
                              With --keep-data the volumes stay as they are now
  cr8 upgrade --done NAME     the update is good: deletes what was kept to go back

  A name like postgres:17 stands for the newest 17. Cr8 looks for a newer image of that same name, not for postgres:18.";

pub async fn main(args: &[String]) -> Res<u8> {
    let a = args::read("upgrade", args, &["a,all", "y,yes", "h,help", ",undo", ",keep-data", ",done", ",json"], true)?;
    if a.on("help") {
        say(USAGE);
        return Ok(0);
    }
    if a.on("undo") || a.on("done") {
        if a.rest.is_empty() {
            return Err("which container? See: cr8 upgrade".into());
        }
        for n in &a.rest {
            if a.on("undo") { undo(n, a.on("keep-data"), a.on("yes")).await? } else { done(n).await? }
        }
        return Ok(0);
    }
    let all = list().await?;
    if !a.rest.is_empty() {
        for n in &a.rest {
            update(find(&all, n)?).await?;
        }
        return Ok(0);
    }
    let all = check(all).await;
    if a.on("json") {
        say(&json!(all).to_string());
        return Ok(0);
    }
    let newer: Vec<&Value> = all.iter().filter(|c| c["State"] == "newer").collect();
    if !a.on("all") {
        let rows: Vec<Value> = all.iter().map(|c| json!({ "Name": c["Name"], "Image": short(&text(&c["Image"])), "What": words(c) })).collect();
        terminal::show(1, format::list(&rows, &[("CONTAINER", "Name"), ("IMAGE", "Image"), ("", "What")], None)?.as_bytes());
        if !newer.is_empty() {
            say(&format!("\nUpdate one with: cr8 upgrade {}", text(&newer[0]["Name"])));
        }
        return Ok(0);
    }
    let mut failed = 0;
    for c in &newer {
        if let Err(e) = update(c).await {
            eprintln!("cr8: {}: {e}", text(&c["Name"]));
            failed += 1;
        }
    }
    if newer.is_empty() {
        say("Everything is up to date");
    }
    Ok((failed > 0) as u8)
}

async fn list() -> Res<Vec<Value>> {
    match get("/_cr8/upgrades").await {
        Ok(v) => Ok(v.as_array().cloned().unwrap_or_default()),
        Err(_) if cfg!(windows) => Err("updating containers in place does not work on Windows yet. For a compose project: cr8 compose pull, then cr8 compose up -d".into()),
        Err(_) if get("/_cr8/status").await.is_ok_and(|s| s["Attached"] == true) => Err("only Cr8's own engine can update containers in place".into()),
        Err(e) => Err(e),
    }
}

fn find<'a>(all: &'a [Value], name: &str) -> Res<&'a Value> {
    let by_id = |c: &&Value| name.len() >= 4 && text(&c["Id"]).starts_with(name);
    all.iter().find(|c| c["Name"] == name).or_else(|| all.iter().find(by_id)).ok_or_else(|| format!("there is no container called {name}").into())
}

fn words(c: &Value) -> String {
    let now = match text(&c["State"]).as_str() {
        "newer" => "has a newer image".to_owned(),
        "newest" => "up to date".into(),
        "pinned" => "always the same image, because of its checksum".into(),
        "own" => "made here, not from a registry".into(),
        _ => format!("cannot tell: {}", text(&c["Problem"])),
    };
    match c["Before"]["At"].as_i64() {
        Some(at) => format!("{now}; updated {}, can go back", date(at).get(..10).unwrap_or("")),
        None => now,
    }
}

/// Adds to every container whether its image's name stands for something else by now. Every image is asked for once.
async fn check(mut all: Vec<Value>) -> Vec<Value> {
    let ask = |c: &Value| c["Now"]["Digests"].as_array().is_some_and(|d| !d.is_empty()) && !text(&c["Image"]).contains("sha256:");
    let names: std::collections::BTreeSet<String> = all.iter().filter(|c| ask(c)).map(|c| text(&c["Image"])).collect();
    let answers: HashMap<String, Result<String, String>> = together(names.into_iter().map(|n| async move {
        let digest = tokio::time::timeout(Duration::from_secs(30), digest(&n)).await.unwrap_or_else(|_| Err("the registry does not answer".into()));
        (n, digest.map_err(|e| e.to_string()))
    })).await.into_iter().collect();
    for c in &mut all {
        let image = text(&c["Image"]);
        let (state, problem) = match answers.get(&image) {
            None if image.contains("sha256:") => ("pinned", ""),
            None => ("own", ""),
            Some(Err(e)) => ("unknown", e.as_str()),
            Some(Ok(d)) => (if c["Now"]["Digests"].as_array().into_iter().flatten().any(|o| text(o).ends_with(&format!("@{d}"))) { "newest" } else { "newer" }, ""),
        };
        (c["State"], c["Problem"]) = (json!(state), json!(problem));
    }
    all
}

/// What the registry has under this name now. Nothing is downloaded for that.
async fn digest(image: &str) -> Res<String> {
    let headers: Vec<_> = login::header(image).await.into_iter().collect();
    let name = image.split('/').map(enc).collect::<Vec<_>>().join("/");
    let v = json_body(call_with(Method::GET, &format!("/distribution/{name}/json"), empty(), &headers).await?).await?;
    Ok(text(&v["Descriptor"]["digest"]))
}

async fn update(c: &Value) -> Res<()> {
    let (id, name, image) = (text(&c["Id"]), text(&c["Name"]), text(&c["Image"]));
    if image.contains("sha256:") {
        return Err(format!("{name} asks for one exact image by its checksum, so there is nothing newer").into());
    }
    // One that was built here has nowhere to come from: whatever has the name now is the newest.
    if c["Now"]["Digests"].as_array().is_some_and(|d| !d.is_empty()) {
        images::pull_one(&image, &text(&c["Now"]["Platform"]), false).await?;
    }
    let r = json_body(call(Method::POST, &format!("/_cr8/upgrades/{id}"), empty()).await?).await?;
    if r["Changed"] != true {
        say(&format!("{name} already has the newest {image}"));
        return Ok(());
    }
    if c["Running"] == true
        && let Err(e) = settle(&id).await
    {
        let last = containers::last_lines(&id, 15).await;
        undo_now(&id, true).await.map_err(|b| format!("{name} does not run well with the new image: {e}. Going back failed too: {b}"))?;
        return Err(format!("{name} does not run well with the new image: {e}. It has its old image and volumes again.\n{last}").trim_end().to_owned().into());
    }
    say(&format!("{name} has the newest {image}. To go back: cr8 upgrade --undo {name}"));
    let folders: Vec<String> = c["Folders"].as_array().into_iter().flatten().map(text).collect();
    if !folders.is_empty() {
        say(&format!("Folders of your computer are not part of that: {}", folders.join(", ")));
    }
    Ok(())
}

/// Waits until the container has shown that it runs: healthy if it can tell, otherwise without ending for some seconds.
async fn settle(id: &str) -> Res<()> {
    let begin = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let c = get(&format!("/containers/{id}/json")).await?;
        let s = &c["State"];
        if s["Running"] != true && s["ExitCode"] == 0 && c["RestartCount"] == 0 {
            return Ok(()); // a task that is done
        }
        if s["Running"] != true || c["RestartCount"].as_i64().unwrap_or(0) > 0 {
            return Err(format!("it ended with code {}", s["ExitCode"]).into());
        }
        match s["Health"]["Status"].as_str() {
            Some("healthy") => return Ok(()),
            Some("unhealthy") => return Err("its health check fails".into()),
            Some("starting") if begin.elapsed() > Duration::from_secs(180) => {
                eprintln!("cr8: its health check has no result after 3 minutes. Look at it with: cr8 logs {}", text(&c["Name"]).trim_start_matches('/'));
                return Ok(());
            }
            Some("starting") => {}
            _ if begin.elapsed() > Duration::from_secs(5) => return Ok(()),
            _ => {}
        }
    }
}

async fn undo_now(id: &str, data: bool) -> Res<()> {
    call(Method::POST, &format!("/_cr8/upgrades/{id}/undo?data={}", data as u8), empty()).await.map(drop)
}

async fn undo(name: &str, keep: bool, yes: bool) -> Res<()> {
    let all = list().await?;
    let c = find(&all, name)?;
    let name = text(&c["Name"]);
    let Some(at) = c["Before"]["At"].as_i64() else { return Err(format!("{name} has no earlier image to go back to").into()) };
    let volumes: Vec<String> = c["Before"]["Volumes"].as_array().into_iter().flatten().map(text).collect();
    if !yes {
        if !std::io::stdin().is_terminal() {
            return Err("say --yes to go back without being asked".into());
        }
        let data = if volumes.is_empty() || keep { String::new() } else { format!(" The volumes {} go back too. How they are now is saved as a snapshot first.", volumes.join(", ")) };
        if !terminal::ask(&format!("This puts {name} back to how it was before the update of {}. What it saved inside itself since then is lost.{data} Go on?", date(at).get(..16).unwrap_or(""))) {
            return Err("nothing was changed".into());
        }
    }
    undo_now(&text(&c["Id"]), !keep).await?;
    say(&format!("{name} has its old image again"));
    Ok(())
}

async fn done(name: &str) -> Res<()> {
    let all = list().await?;
    let c = find(&all, name)?;
    call(Method::DELETE, &format!("/_cr8/upgrades/{}", text(&c["Id"])), empty()).await?;
    say(&format!("{} stays as it is now. Its snapshots are still there: cr8 snapshot ls", text(&c["Name"])));
    Ok(())
}
