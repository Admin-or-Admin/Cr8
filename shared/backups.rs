//! Backups of volumes that make themselves: every so often, each volume becomes one .tar.gz in a folder of the user, such as
//! one on another drive, and the oldest go. A database is only paused for as long as its snapshot takes.
use crate::{Res, http::*, keep, service::{Engine, valid_volume}};
use http_body_util::{BodyExt, Limited, channel::Channel};
use hyper::{Method, Request, Response, StatusCode, body::Incoming};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Write, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Duration};

/// Shows that the folder is really there. Without it, an empty place where a drive belongs would fill up unnoticed.
const MARK: &str = ".cr8-backups";

/// The name of a snapshot that is only there for as long as a backup is written or read.
const PASSING: &str = "For a backup, goes by itself";

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
struct Plan {
    on: bool,
    folder: PathBuf,
    /// In hours.
    every: u64,
    /// How many of each volume stay.
    keep: usize,
    /// Volumes that are left out.
    skip: Vec<String>,
    /// When the last round began.
    last: i64,
    /// What became of each volume then.
    done: BTreeMap<String, Done>,
}
impl Default for Plan {
    fn default() -> Self {
        Plan { on: false, folder: PathBuf::new(), every: 24, keep: 7, skip: vec![], last: 0, done: BTreeMap::new() }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
struct Done {
    at: i64,
    size: u64,
    problem: String,
}

/// Which volume is being saved right now, and what is wrong with the folder.
static STATE: Mutex<(String, String)> = Mutex::new((String::new(), String::new()));
/// One round at a time, also when someone asks for one.
static ROUND: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// The plan is read, changed and written in one go.
static PLAN: Mutex<()> = Mutex::new(());

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn plan(engine: &Engine) -> Plan {
    keep::read(&engine.cfg, "backups")
}

fn change(engine: &Engine, f: impl FnOnce(&mut Plan)) -> Res<Plan> {
    let _one = PLAN.lock().unwrap();
    let mut p = plan(engine);
    f(&mut p);
    keep::write(&engine.cfg, "backups", &p)?;
    Ok(p)
}

/// When the next round begins. After a problem it does not wait a whole day.
fn next(p: &Plan) -> i64 {
    let hours = if p.done.values().any(|d| !d.problem.is_empty()) { p.every.min(1) } else { p.every };
    p.last + hours as i64 * 3600
}

/// Looks every minute whether it is time. A computer that slept or was off catches up that way.
pub fn resume(engine: &Arc<Engine>) {
    let engine = engine.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let p = plan(&engine);
            if p.on && now() >= next(&p) {
                let _ = round(&engine, None).await;
            }
        }
    });
}

pub async fn answer(engine: &Arc<Engine>, req: Request<Incoming>) -> Response<Body> {
    let path = req.uri().path().to_owned();
    let q = |k: &str| query(req.uri(), k);
    let result = match (req.method().as_str(), path.strip_prefix("/_cr8/backups").unwrap_or("")) {
        ("GET", "") => status(engine).await,
        ("POST", "") => set(engine, req).await,
        ("POST", "/run") => {
            // In a task of its own, so that closing the window does not stop it halfway.
            let (e, volume) = (engine.clone(), Some(q("volume")).filter(|v| !v.is_empty()));
            match tokio::spawn(async move { round(&e, volume).await }).await {
                Ok(Ok(())) => status(engine).await,
                Ok(Err(e)) => Err(e),
                Err(e) => Err(e.into()),
            }
        }
        ("GET", "/files") => files(&plan(engine).folder, &q("volume")).map(|l| json!(l.iter().map(|f| json!({ "File": f.0, "Size": f.1 })).collect::<Vec<_>>())),
        ("POST", "/restore") => {
            let (e, volume, file) = (engine.clone(), q("volume"), q("file"));
            tokio::spawn(async move { restore(&e, &volume, &file).await }).await.unwrap_or_else(|e| Err(e.into()))
        }
        _ => return fail(StatusCode::NOT_FOUND, "page not found"),
    };
    result.map_or_else(|e| fail(StatusCode::CONFLICT, e), |v| reply(&v))
}

/// Takes only what was sent; the rest stays as it was.
async fn set(engine: &Arc<Engine>, req: Request<Incoming>) -> Res<Value> {
    let v: Value = serde_json::from_slice(&Limited::new(req.into_body(), 1 << 20).collect().await?.to_bytes())?;
    let old = plan(engine);
    let on = v["On"].as_bool().unwrap_or(old.on);
    let folder = v["Folder"].as_str().map_or(old.folder.clone(), PathBuf::from);
    let every = v["Every"].as_u64().unwrap_or(old.every);
    let keep = v["Keep"].as_u64().unwrap_or(old.keep as u64) as usize;
    if every == 0 || every > 24 * 366 {
        return Err("a backup can be made every hour at most, and every year at least".into());
    }
    if keep == 0 || keep > 10_000 {
        return Err("at least one backup of each volume has to stay".into());
    }
    if on {
        if !folder.is_absolute() {
            return Err("choose a folder for the backups, with its whole path".into());
        }
        if !folder.is_dir() {
            return Err(format!("{} is not there. If it is on another drive, connect it first", folder.display()).into());
        }
        let inside = [engine.cfg.data_root.canonicalize().ok(), folder.canonicalize().ok()];
        if let [Some(data), Some(to)] = &inside
            && to.starts_with(data)
        {
            return Err("this folder is part of where Cr8 keeps the volumes themselves. What damages one would damage the other".into());
        }
        // Whatever forbids writing there is said now, not in the middle of the night.
        std::fs::write(folder.join(MARK), "Cr8 puts backups of volumes here. Without this file it does not, because the drive may be missing.\n").map_err(|e| format!("{}: {e}", folder.display()))?;
        hand_over(engine, &folder.join(MARK));
    }
    change(engine, |p| {
        if on && (!p.on || p.folder != folder) {
            p.last = 0; // the first round begins within a minute
        }
        (p.on, p.folder, p.every, p.keep) = (on, folder, every, keep);
        if let Some(s) = v["Skip"].as_array() {
            p.skip = s.iter().filter_map(|n| n.as_str().map(str::to_owned)).collect();
        }
    })?;
    if !on {
        STATE.lock().unwrap().1.clear();
    }
    status(engine).await
}

/// Volumes that have a name. The others belong to one container and mostly hold what an image brought along.
async fn volumes() -> Res<Vec<String>> {
    let v = get("/volumes").await?;
    let named = |v: &&Value| v["Labels"]["com.docker.volume.anonymous"].is_null() && v["Name"].as_str().is_some_and(|n| n.len() != 64 || !n.bytes().all(|b| b.is_ascii_hexdigit()));
    let mut all: Vec<String> = v["Volumes"].as_array().into_iter().flatten().filter(named).filter_map(|v| v["Name"].as_str().map(str::to_owned)).collect();
    all.sort();
    Ok(all)
}

async fn status(engine: &Arc<Engine>) -> Res<Value> {
    let p = plan(engine);
    let (busy, problem) = STATE.lock().unwrap().clone();
    let mut names = if engine.running().await { volumes().await? } else { vec![] };
    // Also those that are gone, as long as there are backups of them.
    let old = std::fs::read_dir(&p.folder).into_iter().flatten().flatten().filter_map(|d| d.file_name().into_string().ok());
    for n in old.chain(p.done.keys().cloned()) {
        if !names.contains(&n) && files(&p.folder, &n).is_ok_and(|f| !f.is_empty()) {
            names.push(n);
        }
    }
    let list: Vec<Value> = names.iter().map(|n| {
        let (d, have) = (p.done.get(n).cloned().unwrap_or_default(), files(&p.folder, n).unwrap_or_default());
        json!({ "Name": n, "Skip": p.skip.contains(n), "At": d.at, "Problem": d.problem, "Count": have.len(), "Size": have.iter().map(|f| f.1).sum::<u64>(), "Newest": have.first().map(|f| &f.0) })
    }).collect();
    Ok(json!({ "On": p.on, "Folder": p.folder, "Every": p.every, "Keep": p.keep, "Last": p.last, "Next": if p.on { next(&p).max(now()) } else { 0 }, "Busy": busy, "Problem": problem, "Volumes": list }))
}

/// "2026-12-30 14.05.09 UTC". Without a colon, because Windows forbids those in names.
fn stamp(seconds: i64) -> String {
    let t = humantime::format_rfc3339_seconds(std::time::UNIX_EPOCH + Duration::from_secs(seconds.max(0) as u64)).to_string();
    format!("{} UTC", t.trim_end_matches('Z').replace('T', " ").replace(':', "."))
}

/// Whether this is the name of a backup of this volume, exactly as we write them. Nothing else is ever deleted.
fn is_ours(file: &str, volume: &str) -> bool {
    let when = file.strip_prefix(volume).and_then(|f| f.strip_prefix(' ')).and_then(|f| f.strip_suffix(".tar.gz")).unwrap_or("");
    when.len() == 23 && when.bytes().zip("0000-00-00 00.00.00 UTC".bytes()).all(|(c, like)| if like == b'0' { c.is_ascii_digit() } else { c == like })
}

/// The backups of a volume with their sizes, the newest first.
fn files(folder: &Path, volume: &str) -> Res<Vec<(String, u64)>> {
    valid_volume(volume)?;
    let mut all: Vec<(String, u64)> = std::fs::read_dir(folder.join(volume)).into_iter().flatten().flatten()
        .filter(|f| f.file_type().is_ok_and(|t| t.is_file())).filter_map(|f| Some((f.file_name().into_string().ok()?, f.metadata().ok()?.len()))).filter(|f| is_ours(&f.0, volume)).collect();
    all.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(all)
}

/// Saves all volumes, or one.
async fn round(engine: &Arc<Engine>, only: Option<String>) -> Res<()> {
    let _one = ROUND.lock().await;
    let p = plan(engine);
    if p.folder.as_os_str().is_empty() {
        return Err("say first where the backups go: cr8 backup on FOLDER".into());
    }
    if !p.folder.join(MARK).is_file() {
        let e = format!("The folder {} is not there. If it is on another drive, connect it", p.folder.display());
        STATE.lock().unwrap().1 = e.clone();
        return Err(e.into());
    }
    STATE.lock().unwrap().1.clear();
    let began = now();
    let list = match &only {
        Some(v) => vec![v.clone()],
        None => volumes().await?.into_iter().filter(|v| !p.skip.contains(v)).collect(),
    };
    // Left behind when the service ended in the middle of the last one.
    for s in get("/_cr8/snapshots").await.unwrap_or_default().as_array().into_iter().flatten().filter(|s| s["Name"] == PASSING) {
        let _ = call(Method::DELETE, &format!("/_cr8/snapshots/{}/{}", enc(s["Volume"].as_str().unwrap_or("")), enc(s["Id"].as_str().unwrap_or(""))), empty()).await;
    }
    let mut problems = vec![];
    for v in &list {
        STATE.lock().unwrap().0 = v.clone();
        let result = save(engine, &p, v).await;
        STATE.lock().unwrap().0.clear();
        let done = match &result {
            Ok(size) => Done { at: now(), size: *size, problem: String::new() },
            Err(e) => Done { problem: e.to_string(), ..p.done.get(v).cloned().unwrap_or_default() },
        };
        change(engine, |p| drop(p.done.insert(v.clone(), done)))?;
        if let Err(e) = result {
            problems.push(format!("{v}: {e}"));
        }
    }
    if only.is_none() {
        change(engine, |p| {
            p.last = began;
            p.done.retain(|v, d| d.problem.is_empty() || list.contains(v)); // a volume that is gone has no problem any more
        })?;
    }
    if problems.is_empty() { Ok(()) } else { Err(problems.join("\n").into()) }
}

async fn save(engine: &Arc<Engine>, p: &Plan, volume: &str) -> Res<u64> {
    valid_volume(volume)?;
    let dir = p.folder.join(volume);
    if !dir.is_dir() {
        std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        hand_over(engine, &dir);
    }
    let (part, file) = (dir.join(".unfinished"), dir.join(format!("{volume} {}.tar.gz", stamp(now()))));
    let _ = std::fs::remove_file(&part);
    let result = async {
        // The engine of ours keeps a snapshot for the time that writing takes, so the containers go on.
        match post_json(&format!("/_cr8/snapshots?volume={}&name={}", enc(volume), enc(PASSING))).await {
            Ok(s) => {
                let id = format!("/_cr8/snapshots/{}/{}", enc(volume), enc(s["Id"].as_str().unwrap_or("")));
                let done = fetch(&format!("{id}/archive"), &part).await;
                let _ = call(Method::DELETE, &id, empty()).await;
                done
            }
            Err(_) if get("/_cr8/snapshots").await.is_err() => paused(volume, &part).await,
            Err(e) => Err(e),
        }
    }.await;
    let size = match result {
        Ok(size) => size,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };
    hand_over(engine, &part);
    std::fs::rename(&part, &file).map_err(|e| format!("{}: {e}", file.display()))?;
    // Only now, with a new one there for sure.
    for (old, _) in files(&p.folder, volume)?.into_iter().skip(p.keep) {
        let _ = std::fs::remove_file(dir.join(old));
    }
    Ok(size)
}

async fn post_json(path: &str) -> Res<Value> {
    json_body(call(Method::POST, path, empty()).await?).await
}

/// For engines without snapshots: whoever writes to the volume waits until the backup is written.
async fn paused(volume: &str, to: &Path) -> Res<u64> {
    let list = get(&format!("/containers/json?filters={}", enc(&json!({ "volume": [volume], "status": ["running"] }).to_string()))).await?;
    let mut held = vec![];
    for id in list.as_array().into_iter().flatten().filter_map(|c| c["Id"].as_str()) {
        if post(&format!("/containers/{id}/pause"), Value::Null).await.is_ok() {
            held.push(id.to_owned());
        }
    }
    let done = fetch(&format!("/_cr8/volumes/export?name={}", enc(volume)), to).await;
    for id in held {
        let _ = post(&format!("/containers/{id}/unpause"), Value::Null).await;
    }
    done
}

/// Writes an answer to a new file, and makes sure that it is on the disk. An answer that breaks off is an error.
async fn fetch(path: &str, to: &Path) -> Res<u64> {
    let mut body = call(Method::GET, path, empty()).await?.into_body();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600); // passwords of databases are in there
    let mut out = options.open(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let mut size = 0;
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.map_err(|e| format!("the backup was interrupted: {e}"))?.into_data() {
            size += data.len() as u64;
            out.write_all(&data).map_err(|e| format!("{}: {e}", to.display()))?;
        }
    }
    tokio::task::spawn_blocking(move || out.sync_all()).await?.map_err(|e| format!("{}: {e}", to.display()))?;
    Ok(size)
}

/// On Linux the service is root, but the backups are the user's.
#[allow(unused_variables)]
fn hand_over(engine: &Engine, path: &Path) {
    #[cfg(target_os = "linux")]
    if let Ok(uid) = engine.cfg.owner.parse() {
        let _ = std::os::unix::fs::lchown(path, Some(uid), None);
    }
}

/// Puts a backup in place of what the volume has now. That becomes a snapshot first.
async fn restore(engine: &Arc<Engine>, volume: &str, file: &str) -> Res<Value> {
    let folder = plan(engine).folder;
    let have = files(&folder, volume)?;
    let file = match file {
        "" => have.first().map(|f| f.0.clone()).ok_or_else(|| format!("there is no backup of {volume} in {}", folder.display()))?,
        f => have.iter().find(|h| h.0 == f).map(|h| h.0.clone()).ok_or_else(|| format!("there is no backup called {f}. See: cr8 backup ls {volume}"))?,
    };
    if get("/_cr8/snapshots").await.is_err() {
        return Err(format!("only Cr8's own engine can do this on its own. With this one, delete the volume and then use: cr8 volume import {volume} \"{}\"", folder.join(volume).join(&file).display()).into());
    }
    let mut from = tokio::fs::File::open(folder.join(volume).join(&file)).await?;
    let (mut tx, body) = Channel::<_, crate::Error>::new(4);
    tokio::spawn(async move {
        loop {
            let mut buf = Vec::with_capacity(1 << 16);
            match tokio::io::AsyncReadExt::read_buf(&mut from, &mut buf).await {
                Ok(0) => return,
                Ok(_) if tx.send_data(buf.into()).await.is_ok() => {}
                _ => return tx.abort("could not read the backup".into()),
            }
        }
    });
    let s = json_body(call(Method::POST, &format!("/_cr8/snapshots/{}/archive?name={}", enc(volume), enc(PASSING)), body.boxed_unsync()).await?).await?;
    let id = format!("/_cr8/snapshots/{}/{}", enc(volume), enc(s["Id"].as_str().unwrap_or("")));
    let done = post_json(&format!("{id}/restore")).await;
    let _ = call(Method::DELETE, &id, empty()).await;
    Ok(json!({ "File": file, "Before": done?["Before"] }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_files() {
        let name = format!("db {}.tar.gz", stamp(1_798_639_509));
        assert_eq!(name, "db 2026-12-30 14.05.09 UTC.tar.gz");
        assert!(is_ours(&name, "db") && !is_ours(&name, "d") && !is_ours("db 2026-12-30 14.05.09 UTC (my copy).tar.gz", "db"));
        assert!(!is_ours("db.tar.gz", "db") && !is_ours("db important 14.05.09 UTC.tar.gz", "db") && !is_ours(&format!("x{name}"), "db"));
        let dir = std::env::temp_dir().join(format!("cr8-backups-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("db")).unwrap();
        for f in ["db 2026-01-02 00.00.00 UTC.tar.gz", "db 2026-01-10 00.00.00 UTC.tar.gz", "db 2025-12-31 00.00.00 UTC.tar.gz", "notes.txt", ".unfinished"] {
            std::fs::write(dir.join("db").join(f), "x").unwrap();
        }
        assert_eq!(files(&dir, "db").unwrap().iter().map(|f| &f.0[3..13]).collect::<Vec<_>>(), ["2026-01-10", "2026-01-02", "2025-12-31"]);
        assert!(files(&dir, "../db").is_err() && files(&dir, "none").unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn when_the_next_one_is_due() {
        let mut p = Plan { last: 1000, ..Default::default() };
        assert_eq!(next(&p), 1000 + 24 * 3600);
        p.done.insert("a".into(), Done { problem: "disk full".into(), ..Default::default() });
        assert_eq!(next(&p), 1000 + 3600);
    }
}
