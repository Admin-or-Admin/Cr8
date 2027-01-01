//! `cr8 compose watch`: looks at the files of a project every now and then, and brings what changed into the
//! containers. A new image is built while the old container still runs, so there is only a gap while they swap.
//! Looking at the files works the same everywhere. Messages about changes do not: they get lost with network drives,
//! virtual machines and editors that replace files.
use super::{body::image_name, file::{self, Project, Wish, duration, load}, page::Page, up::{self, *}};
use crate::{Res, cli::{args::{self, Args}, build::{self, Rules}, containers::{self, Exec}, images, terminal::{self, say}, *}, http::*, platform};
use hyper::Method;
use serde_json::{Value, json};
use std::{collections::{BTreeMap, HashMap}, fs::{File, Metadata, Permissions, TryLockError}, path::{Path, PathBuf}, sync::Arc, time::{Duration, Instant, SystemTime}};
use tokio::sync::mpsc;

type Tell = Option<mpsc::UnboundedSender<Value>>;

// ---- files ----

/// A file or folder to look at, without what does not count.
#[derive(Clone, PartialEq)]
struct Place {
    root: PathBuf,
    /// Where the rules begin, with the rules.
    ignore: Vec<(PathBuf, Rules)>,
    /// Only these count, if there are any.
    only: Option<Rules>,
}

#[derive(Clone, PartialEq)]
struct Seen(Option<SystemTime>, u64, Permissions);
type Files = BTreeMap<PathBuf, Seen>;

/// What editors leave next to a file while it is being changed, and what Git and Finder do for themselves.
fn noise(name: &str) -> bool {
    [".git", ".DS_Store", "4913"].contains(&name) || name.starts_with(".#") || [".swp", ".swx", ".swo", "~", ".tmp"].iter().any(|e| name.ends_with(e)) || name.contains(".tmp.")
}

impl Place {
    fn look(&self) -> Files {
        let mut out = Files::new();
        if let Ok(m) = self.root.metadata() {
            if m.is_dir() { self.folder(&self.root, &mut out) } else { self.add(&self.root, &m, &mut out) }
        }
        out
    }

    fn folder(&self, dir: &Path, out: &mut Files) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let (path, Ok(m)) = (e.path(), e.metadata()) else { continue };
            if noise(&e.file_name().to_string_lossy()) {
                continue;
            }
            let below = |r: &(PathBuf, Rules), f: &dyn Fn(&Rules, &str) -> bool| path.strip_prefix(&r.0).is_ok_and(|p| f(&r.1, &build::slashes(p)));
            if m.is_dir() {
                if !self.ignore.iter().any(|r| below(r, &|r, p| !r.enters(p))) {
                    self.folder(&path, out);
                }
            } else if !self.ignore.iter().any(|r| below(r, &|r, p| r.skips(p))) && self.only.as_ref().is_none_or(|o| below(&(self.root.clone(), o.clone()), &|r, p| r.skips(p))) {
                self.add(&path, &m, out);
            }
        }
    }

    fn add(&self, path: &Path, m: &Metadata, out: &mut Files) {
        out.insert(path.to_owned(), Seen(m.modified().ok(), m.len(), m.permissions()));
    }
}

/// All paths that are new, different or gone.
fn differences(old: &Files, new: &Files) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = new.iter().filter(|(p, s)| old.get(*p) != Some(s)).map(|f| f.0.clone()).collect();
    out.extend(old.keys().filter(|p| !new.contains_key(*p)).cloned());
    out
}

// ---- what to do ----

#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
enum Act {
    Sync,
    SyncExec,
    Restart,
    SyncRestart,
    Rebuild,
}

struct Rule {
    service: String,
    place: usize,
    act: Act,
    target: String,
    exec: Vec<String>,
}

#[derive(Default)]
struct Plan {
    places: Arc<Vec<Place>>,
    rules: Vec<Rule>,
    /// Place 0 is the first of these: the compose files and the variables they use.
    settings: usize,
}

fn plan(p: &Project, wish: &Wish, names: &[String]) -> Res<Plan> {
    let mut places: Vec<Place> = vec![];
    let alone = |root: PathBuf| Place { root, ignore: vec![], only: None };
    let mut files: Vec<PathBuf> = p.files.clone();
    files.push(p.dir.join(".env"));
    files.extend(wish.env_files.iter().map(|f| containers::whole_path(Path::new(f))).collect::<Res<Vec<_>>>()?);
    files.extend(names.iter().flat_map(|n| p.services[n]["env_file"].as_array().into_iter().flatten()).map(|f| PathBuf::from(text(&f["path"]))));
    files.dedup();
    places.extend(files.into_iter().map(alone));
    let settings = places.len();
    let mut rules = vec![];
    for n in names {
        let s = &p.services[n];
        let b = &s["build"];
        let mut ignore = vec![];
        let context = PathBuf::from(text(&b["context"]));
        if !b.is_null() {
            let dockerfile = b["dockerfile"].as_str().map_or_else(|| context.join("Dockerfile"), PathBuf::from);
            ignore.push((context.clone(), Rules::of(&context, &dockerfile)?));
            if b["dockerfile_inline"].is_null() && p.only_nat {
                continue; // nothing can be built there yet
            }
            if b["dockerfile_inline"].is_null() {
                // Also when it is not in the folder, or ignored there.
                rules.push((n, alone(dockerfile), Act::Rebuild, String::new(), vec![]));
            }
        }
        let asked = s["develop"]["watch"].as_array();
        if asked.is_none() && !b.is_null() {
            rules.push((n, Place { root: context, ignore: ignore.clone(), only: None }, Act::Rebuild, String::new(), vec![]));
        }
        for w in asked.into_iter().flatten() {
            let act = match w["action"].as_str().unwrap_or("") {
                "sync" => Act::Sync,
                "sync+exec" => Act::SyncExec,
                "restart" => Act::Restart,
                "sync+restart" => Act::SyncRestart,
                "rebuild" => Act::Rebuild,
                a => return Err(format!("service {n}: develop.watch: {a:?} is not one of sync, sync+exec, restart, sync+restart, rebuild").into()),
            };
            let (root, target) = (PathBuf::from(text(&w["path"])), text(&w["target"]));
            if target.is_empty() && ![Act::Rebuild, Act::Restart].contains(&act) {
                return Err(format!("service {n}: develop.watch: {} needs a target", root.display()).into());
            }
            if act == Act::Rebuild && b.is_null() {
                return Err(format!("service {n}: develop.watch: there is no build to do again").into());
            }
            let read = |v: &Value| (!v.is_null()).then(|| Rules::parse(&file::list(v).iter().map(text).collect::<Vec<_>>().join("\n")));
            let mut ignore = ignore.clone();
            ignore.extend(read(&w["ignore"]).map(|r| (root.clone(), r)));
            let exec = match &w["exec"]["command"] {
                Value::String(s) => file::split(s)?,
                v => file::list(v).iter().map(text).collect(),
            };
            rules.push((n, Place { root, ignore, only: read(&w["include"]) }, act, target, exec));
        }
    }
    if rules.is_empty() {
        return Err(if p.only_nat { "Cr8's Windows engine cannot build images yet, so only develop.watch with sync or restart works there" } else { "there is nothing to watch: no service is built from a folder here" }.into());
    }
    // Several services are often built from one folder, which is only looked at once.
    let rules = rules.into_iter().map(|(n, place, act, target, exec)| {
        let at = places.iter().skip(settings).position(|p| *p == place).map(|i| i + settings).unwrap_or_else(|| {
            places.push(place);
            places.len() - 1
        });
        Rule { service: n.clone(), place: at, act, target, exec }
    }).collect();
    Ok(Plan { places: Arc::new(places), rules, settings })
}

/// Looks at everything, and says how long that took.
async fn look(places: &Arc<Vec<Place>>) -> Res<(Vec<Files>, Duration)> {
    let places = places.clone();
    Ok(tokio::task::spawn_blocking(move || {
        let start = Instant::now();
        (places.iter().map(Place::look).collect(), start.elapsed())
    })
    .await?)
}

// ---- remembering, and working in the background ----

fn folder() -> Res<PathBuf> {
    let dir = std::env::home_dir().ok_or("this user has no home folder")?.join(".cr8").join("watch");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// What is known about a project's hot reload. `on` with another token means that someone else took over.
fn recall(project: &str) -> Value {
    folder().ok().and_then(|d| std::fs::read(d.join(format!("{project}.json"))).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn remember(project: &str, change: Value) -> Res<()> {
    let mut v = recall(project);
    for (k, x) in change.as_object().into_iter().flatten() {
        v[k] = x.clone();
    }
    let (file, new) = (folder()?.join(format!("{project}.json")), folder()?.join(format!("{project}.new")));
    std::fs::write(&new, v.to_string())?;
    Ok(std::fs::rename(new, file)?) // never half written, because others read it at any time
}

/// What the window and scripts get to know.
fn describe(project: &str) -> Value {
    let v = recall(project);
    let every = v["every"].as_str().and_then(|e| timer(e).ok()).unwrap_or(Duration::from_secs(1));
    json!({ "Project": project, "On": runs(project), "Busy": v["busy"] == true, "Every": every.as_secs_f64(), "Last": v["last"], "At": v["at"], "Error": v["error"], "Pages": v["pages"], "Page": v["page"], "Services": v["services"] })
}

fn everyone() -> Res<Vec<String>> {
    let mut all: Vec<String> = std::fs::read_dir(folder()?)?.flatten().filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".json")?.to_owned())).collect();
    all.sort();
    Ok(all)
}

fn lock(project: &str) -> Res<File> {
    Ok(File::options().create(true).truncate(false).write(true).open(folder()?.join(format!("{project}.lock")))?)
}

fn runs(project: &str) -> bool {
    // Without making the file: the window looks for changes in this folder, and asks this then.
    let held = || File::options().write(true).open(folder().ok()?.join(format!("{project}.lock"))).ok()?.try_lock().is_err().then_some(());
    held().is_some() && recall(project)["on"] == true
}

/// `stop` and `down` mean the whole project, also what works on it in the background.
pub async fn end(project: &str) {
    if runs(project) {
        let _ = remember(project, json!({ "on": false }));
        let _ = tokio::time::timeout(Duration::from_secs(10), alone(project)).await; // it may be replacing a container right now
    }
}

/// Only one program at a time may replace a project's containers, or both would try to make the same ones.
pub async fn alone(project: &str) -> Res<File> {
    if cfg!(test) {
        return Err("unit tests leave the home folder alone".into());
    }
    let f = File::options().create(true).truncate(false).write(true).open(folder()?.join(format!("{project}.busy")))?;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(30)).await,
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

/// Whether this hot reload is still the one that was asked for.
pub fn wanted(project: &str, token: &str) -> bool {
    let now = recall(project);
    now["on"] == true && now["token"] == token
}

fn token() -> String {
    format!("{:x}-{}", SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()), std::process::id())
}

/// "2" and "500ms" are both fine.
fn timer(s: &str) -> Res<Duration> {
    let d = match s.parse::<f64>() {
        Ok(n) if n.is_finite() && n >= 0.0 => Duration::from_secs_f64(n.min(86400.0)),
        _ => Duration::from_nanos(duration(s).map_err(|e| format!("--every: {e}"))?),
    };
    Ok(d.max(Duration::from_millis(100)))
}

fn nice(d: Duration) -> String {
    if d < Duration::from_secs(1) { format!("{} ms", d.as_millis()) } else { format!("{} s", (d.as_secs_f64() * 10.0).round() / 10.0) }
}

/// The timer that was typed, or else the one this project had before.
fn chosen(a: &Args, project: &str) -> Res<Duration> {
    let saved = recall(project);
    timer(a.get("every").or(saved["every"].as_str()).unwrap_or("1"))
}

// ---- the command ----

pub async fn watch(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose watch", args, &["d,detach", ",every=", ",page=", ",no-up", ",stop", ",status", ",all", ",now", ",format=", ",quiet", ",prune", "t,timeout=", ",token="], true)?;
    if a.on("status") && a.on("all") {
        let all = everyone()?;
        if a.get("format") == Some("json") {
            say(&Value::from(all.iter().map(|p| describe(p)).collect::<Vec<_>>()).to_string());
        } else {
            all.iter().filter(|p| runs(p)).for_each(|p| say(p));
        }
        return Ok(0);
    }
    if a.on("now") {
        let p = load(wish, false)?;
        if !runs(&p.name) {
            return Err("hot reload is not on. Turn it on with: cr8 compose watch -d".into());
        }
        remember(&p.name, json!({ "now": token() }))?;
        say("It builds now, in the background. How it went: cr8 compose watch --status");
        return Ok(0);
    }
    if a.on("stop") || a.on("status") {
        let p = load(wish, false)?;
        let on = runs(&p.name);
        let v = recall(&p.name);
        let every = nice(chosen(&a, &p.name)?);
        if a.on("stop") {
            remember(&p.name, json!({ "on": false }))?;
            say(if on { "Hot reload is off. The containers keep running." } else { "Hot reload was not on." });
        } else if a.get("format") == Some("json") {
            say(&describe(&p.name).to_string());
        } else if on {
            say(&format!("On, looks for changes every {every}.\nLast: {}", v["last"].as_str().unwrap_or("nothing changed yet")));
            v["pages"].as_array().into_iter().flatten().for_each(|p| say(&format!("Open: {}", text(p))));
            if let Some(e) = v["error"].as_str().filter(|e| !e.is_empty()) {
                say(&format!("Problem: {e}\nMore in {}", folder()?.join(format!("{}.log", p.name)).display()));
            }
        } else {
            say("Off. Turn it on with: cr8 compose watch -d");
        }
        return Ok(0);
    }
    let mut p = up::ready(wish).await?;
    let names = p.choose(&a.rest, true)?;
    let every = chosen(&a, &p.name)?;
    plan(&p, wish, &names)?; // mistakes come first, not after a long build
    if !a.on("no-up") {
        let mut up = vec!["-d".to_owned(), "--build".into()];
        up.extend(a.rest.clone());
        Box::pin(super::up(wish, &up)).await?;
    }
    if a.on("detach") {
        return detach(wish, &a, &p.name, every).await;
    }
    let token = a.get("token").map_or_else(token, str::to_owned);
    if a.get("token").is_none() {
        remember(&p.name, json!({ "token": token, "on": true }))?;
    }
    let how = Reload { every, pages: a.all("page"), names: a.rest.clone(), timeout: a.number("timeout")?.unwrap_or(2), token, started: None };
    tokio::select! {
        r = reload(wish, how) => r.map(|()| 0),
        () = terminal::interrupted() => {
            remember(&p.name, json!({ "on": false }))?;
            say("Hot reload is off. The containers keep running.");
            Ok(0)
        }
    }
}

/// Starts this program once more, on its own.
pub async fn detach(wish: &Wish, a: &Args, project: &str, every: Duration) -> Res<u8> {
    let (token, log) = (token(), folder()?.join(format!("{project}.log")));
    remember(project, json!({ "token": token, "on": true, "ready": "", "error": "", "last": null }))?;
    let mut c = tokio::process::Command::new(crate::me()?);
    c.arg("compose").arg("-p").arg(project);
    for (option, all) in [("-f", &wish.files), ("--env-file", &wish.env_files), ("--profile", &wish.profiles)] {
        for v in all {
            c.arg(option).arg(v);
        }
    }
    if let Some(d) = &wish.dir {
        c.arg("--project-directory").arg(d);
    }
    c.args(["watch", "--no-up", "--token", &token, "--every", &format!("{}ms", every.as_millis())]);
    for p in a.all("page") {
        c.arg("--page").arg(p);
    }
    if let Some(t) = a.get("timeout") {
        c.args(["--timeout", t]);
    }
    c.args(&a.rest).stdin(std::process::Stdio::null()).stdout(File::create(&log)?).stderr(File::options().append(true).open(&log)?);
    platform::hide_window(&mut c);
    #[cfg(unix)]
    c.process_group(0); // closing the terminal does not end it
    let mut child = c.spawn()?;
    // An older one may still be busy with a build, and is let finish.
    loop {
        if recall(project)["ready"] == token {
            break;
        }
        if child.try_wait()?.is_some() {
            let said = std::fs::read_to_string(&log).unwrap_or_default();
            return Err(said.trim().trim_start_matches("cr8: ").to_owned().into());
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    say(&format!("Hot reload is on, in the background. It looks for changes every {}.", nice(every)));
    recall(project)["pages"].as_array().into_iter().flatten().for_each(|p| say(&format!("Open {}: that page also reloads itself.", text(p))));
    say("Another timer: cr8 compose watch -d --every 5s    How it goes: --status    End it: --stop");
    Ok(0)
}

pub struct Reload {
    pub every: Duration,
    pub pages: Vec<String>,
    pub names: Vec<String>,
    pub timeout: i64,
    pub token: String,
    pub started: Tell,
}

/// For `up --watch`, which has its own way to end.
pub async fn beside_up(wish: &Wish, a: &Args, project: &str, started: Tell) -> Res<()> {
    let how = Reload { every: chosen(a, project)?, pages: a.all("page"), names: a.rest.clone(), timeout: 2, token: token(), started };
    remember(project, json!({ "token": how.token, "on": true }))?;
    reload(wish, how).await
}

pub fn chosen_timer(a: &Args, project: &str) -> Res<Duration> {
    chosen(a, project)
}

async fn reload(wish: &Wish, how: Reload) -> Res<()> {
    let mut p = up::ready(wish).await?;
    let project = p.name.clone();
    // One at a time. Whoever was there before sees the new token, and leaves.
    let held = lock(&project)?;
    let held = tokio::task::spawn_blocking(move || held.lock().map(|()| held)).await??;
    let page = Page::open(&how.pages).await?;
    let mut names = p.choose(&how.names, true)?;
    let mut plan_now = plan(&p, wish, &names)?;
    let (mut seen, mut took) = look(&plan_now.places).await?;
    remember(&project, json!({ "ready": how.token, "every": how.every.as_secs_f64().to_string(), "pages": page.addresses(), "page": how.pages, "services": how.names, "error": "", "busy": false }))?;
    let mut asked = recall(&project)["now"].clone();
    say(&format!("Watching {} files of {}, every {}.", seen.iter().map(Files::len).sum::<usize>(), plan_now.rules.iter().map(|r| r.service.as_str()).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", "), nice(how.every)));
    page.addresses().iter().for_each(|a| say(&format!("Open {a}: that page also reloads itself.")));
    // What was saved between the last build and now. Usually nothing, and then this takes a moment only.
    let mut work: BTreeMap<String, Act> = plan_now.rules.iter().filter(|r| r.act == Act::Rebuild).map(|r| (r.service.clone(), Act::Rebuild)).collect();
    let (mut changed, mut first, mut checked) = (vec![Vec::new(); seen.len()], true, Instant::now());
    let mut waiting: Option<std::pin::Pin<Box<dyn Future<Output = ()>>>> = None;
    loop {
        if !work.is_empty() {
            waiting = None;
            let start = Instant::now();
            remember(&project, json!({ "busy": !first }))?;
            let (done, problems) = apply(&p, &plan_now, &work, &changed, &how, first).await;
            let last = format!("{} {} in {}", done.join(", "), if done.len() == 1 { "is new" } else { "are new" }, nice(start.elapsed()));
            if !done.is_empty() {
                say(&last);
                remember(&project, json!({ "last": last, "at": SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs() }))?;
            }
            let problem = problems.join("\n");
            if !problem.is_empty() {
                eprintln!("cr8: {problem}\nThe old version keeps running. It is tried again after the next change.");
            }
            page.problem(&problem);
            remember(&project, json!({ "error": problem, "busy": false }))?;
            if !done.is_empty() {
                // Whether it really runs is found out on the side, so that the next change does not have to wait.
                let (page, project, done) = (page.clone(), project.clone(), done.clone());
                waiting = Some(Box::pin(async move {
                    for n in &done {
                        if let Err(e) = wait_for(&project, n, "ready", None).await {
                            let e = e.to_string();
                            eprintln!("cr8: {e}");
                            page.problem(&e);
                            let _ = remember(&project, json!({ "error": e }));
                            return;
                        }
                    }
                    page.renew().await;
                }));
            }
            work.clear();
        }
        first = false;
        let mut again = false;

        // A very large folder is looked at less often, so that this never takes more than a few percent of a processor.
        let until = Instant::now() + how.every.max(took * 20);
        while Instant::now() < until {
            tokio::select! {
                () = tokio::time::sleep(until.saturating_duration_since(Instant::now()).min(Duration::from_secs(1))) => {}
                () = async { waiting.as_mut().unwrap().await }, if waiting.is_some() => waiting = None,
            }
            if !wanted(&project, &how.token) {
                page.close().await; // before someone else may start
                drop(held);
                return Ok(());
            }
            let now = recall(&project)["now"].clone();
            if now != asked {
                asked = now;
                again = true;
                break;
            }
            if checked.elapsed() > Duration::from_secs(20) {
                checked = Instant::now();
                // Asked in this order, because looking for containers would start an engine that was stopped.
                let up = get("/_cr8/status").await.is_ok_and(|s| s["EngineRunning"] == true);
                if !up || containers_of(&project, false).await.is_ok_and(|c| c.is_empty()) {
                    say("The project is gone, so there is nothing left to do.");
                    return remember(&project, json!({ "on": false }));
                }
            }
        }

        let (mut new, t) = look(&plan_now.places).await?;
        took = t;
        if again {
            say("Building because it was asked for");
            work = plan_now.rules.iter().filter(|r| r.act == Act::Rebuild).map(|r| (r.service.clone(), Act::Rebuild)).collect();
        }
        if new == seen {
            continue;
        }
        // Many files are often written one after the other. Wait until that is over.
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(40).max(took)).await;
            let again = look(&plan_now.places).await?.0;
            if std::mem::replace(&mut new, again) == new {
                break;
            }
        }
        changed = seen.iter().zip(&new).map(|(a, b)| differences(a, b)).collect();
        let all: Vec<&PathBuf> = changed.iter().flatten().collect();
        let Some(one) = all.first() else {
            seen = new;
            continue;
        };
        say(&format!("{}{} changed", one.strip_prefix(&p.dir).unwrap_or(one).display(), if all.len() > 1 { format!(" and {} more", all.len() - 1) } else { String::new() }));
        seen = new;

        if changed[..plan_now.settings].iter().any(|c| !c.is_empty()) {
            match renew(wish, &how).await {
                Ok((q, n)) => {
                    match plan(&q, wish, &n) {
                        Ok(new) => {
                            (p, names, plan_now) = (q, n, new);
                            (seen, took) = look(&plan_now.places).await?;
                            changed = vec![Vec::new(); seen.len()];
                            work = plan_now.rules.iter().filter(|r| r.act == Act::Rebuild).map(|r| (r.service.clone(), Act::Rebuild)).collect();
                            page.problem("");
                            page.renew().await;
                            say(&format!("{} services are as the file says", names.len()));
                        }
                        Err(e) => page.problem(&e.to_string()),
                    }
                }
                Err(e) => {
                    let e = e.to_string();
                    eprintln!("cr8: {e}");
                    page.problem(&e);
                    remember(&project, json!({ "error": e }))?;
                }
            }
            continue;
        }
        for r in plan_now.rules.iter().filter(|r| !changed[r.place].is_empty()) {
            let act = work.entry(r.service.clone()).or_insert(r.act);
            if r.act > *act {
                *act = r.act;
            }
        }
    }
}

/// The compose file changed: everything becomes what it says now.
async fn renew(wish: &Wish, how: &Reload) -> Res<(Project, Vec<String>)> {
    let mut p = up::ready(wish).await?;
    let names = p.choose(&how.names, true)?;
    let (h, show) = (How { timeout: Some(how.timeout), quiet: true, started: how.started.clone(), watch: Some(how.token.clone()), ..Default::default() }, Shown::silent());
    up::fetch(&p, &names, &h, &show).await?;
    ground(&p, &names, &show).await?;
    settle_all(&p, &names, &names, &h, &show).await?;
    Ok((p, names))
}

/// Does what each service needs. Returns those that are new now, and what went wrong.
async fn apply(p: &Project, plan: &Plan, work: &BTreeMap<String, Act>, changed: &[Vec<PathBuf>], how: &Reload, first: bool) -> (Vec<String>, Vec<String>) {
    let tasks = work.iter().map(|(n, act)| async move {
        let done = match act {
            Act::Rebuild => rebuild(p, n, how, first).await,
            _ => bring(p, plan, n, *act, changed, how).await,
        };
        (n, done)
    });
    let (mut done, mut problems) = (vec![], vec![]);
    for (n, r) in together(tasks).await {
        match r {
            Ok(true) => done.push(n.clone()),
            Ok(false) => {}
            Err(e) => problems.push(e.to_string()),
        }
    }
    (done, problems)
}

async fn mine(p: &Project, n: &str) -> Res<Vec<Value>> {
    Ok(containers_of(&p.name, false).await?.into_iter().filter(|c| label(c, super::body::SERVICE) == n).collect())
}

async fn rebuild(p: &Project, n: &String, how: &Reload, first: bool) -> Res<bool> {
    if mine(p, n).await?.is_empty() {
        return Ok(false); // not part of what runs, so not worth a build
    }
    let image = image_name(p, n, &p.services[n]);
    let old = image_id(&image).await;
    let one = std::slice::from_ref(n);
    build_all(p, one, false, false, true, Some("watch")).await?;
    let new = image_id(&image).await;
    let have = {
        // While someone else replaces a container, the old and the new one would both count.
        let _alone = alone(&p.name).await?;
        mine(p, n).await?
    };
    let runs = have.iter().all(|c| c["State"] == "running");
    if have.is_empty() || new == old && (first || runs) && have.iter().all(|c| new.as_deref() == c["ImageID"].as_str()) {
        return Ok(false);
    }
    let h = How { timeout: Some(how.timeout), quiet: true, scale: HashMap::from([(n.clone(), have.len())]), started: how.started.clone(), watch: Some(how.token.clone()), ..Default::default() };
    settle_all(p, one, one, &h, &Shown::silent()).await?;
    // The version before would only take space. If something else uses it, it stays.
    for id in old.into_iter().chain(have.iter().map(|c| text(&c["ImageID"]))).filter(|o| Some(o) != new.as_ref()) {
        if get(&format!("/images/{}/json", images::path(&id))).await.is_ok_and(|i| i["RepoTags"].as_array().is_none_or(Vec::is_empty)) {
            let _ = call(Method::DELETE, &format!("/images/{}", images::path(&id)), empty()).await;
        }
    }
    Ok(true)
}

/// Copies changed files into the containers, and restarts or tells them if asked to.
async fn bring(p: &Project, plan: &Plan, n: &str, act: Act, changed: &[Vec<PathBuf>], how: &Reload) -> Res<bool> {
    let have: Vec<Value> = mine(p, n).await?.into_iter().filter(|c| c["State"] == "running" || act >= Act::Restart).collect();
    let (mut files, mut gone, mut commands) = (vec![], vec![], vec![]);
    for r in plan.rules.iter().filter(|r| r.service == n && !changed[r.place].is_empty()) {
        if r.act == Act::SyncExec && !r.exec.is_empty() {
            commands.push(&r.exec);
        }
        if r.target.is_empty() || [Act::Restart, Act::Rebuild].contains(&r.act) {
            continue;
        }
        let root = &plan.places[r.place].root;
        for f in &changed[r.place] {
            let below = f.strip_prefix(root).map(build::slashes).unwrap_or_default();
            let to = if below.is_empty() { r.target.clone() } else { format!("{}/{below}", r.target.trim_end_matches('/')) };
            if f.symlink_metadata().is_ok() { files.push((f.clone(), to)) } else { gone.push(to) }
        }
    }
    let results = together(have.iter().map(|c| async {
        let id = text(&c["Id"]);
        if !files.is_empty() {
            let mut tar = build::archive(vec![]);
            for (from, to) in &files {
                // Without the drive, like C:, which archives do not know.
                let to = if p.only_nat { to.split_once(':').map_or(to.as_str(), |t| t.1).replace('\\', "/") } else { to.clone() };
                build::add(&mut tar, from, Path::new(to.trim_start_matches('/')), false, &|_, _| true)?;
            }
            let tar = tar.into_inner()?;
            if p.only_nat {
                // The Windows engine cannot copy into containers yet, but Windows brings this program.
                let folders: std::collections::BTreeSet<String> = files.iter().filter_map(|(_, to)| Some(to.replace('/', "\\").rsplit_once('\\')?.0.to_owned())).collect();
                for f in &folders {
                    let _ = containers::feed(&id, &["cmd", "/c", "mkdir", f], "ContainerAdministrator", &[]).await; // most are there already
                }
                containers::feed(&id, &["tar", "-xf", "-", "-C", "C:\\"], "ContainerAdministrator", &tar).await?;
            } else {
                call_with(Method::PUT, &format!("/containers/{id}/archive?path=/"), full(tar), &[("Content-Type", "application/x-tar".into())]).await?;
            }
        }
        let quiet = |user: &str| Exec { tty: false, stdin: false, detach: true, privileged: false, env: vec![], dir: String::new(), user: user.into() };
        if !gone.is_empty() && c["State"] == "running" {
            let (start, user): (&[&str], _) = if p.only_nat { (&["cmd", "/c", "del", "/f", "/q"], "ContainerAdministrator") } else { (&["rm", "-rf", "--"], "0") };
            let all = gone.iter().map(|g| if p.only_nat { g.replace('/', "\\") } else { g.clone() });
            containers::exec_in(&id, &start.iter().map(|s| (*s).to_owned()).chain(all).collect::<Vec<_>>(), quiet(user)).await?;
        }
        if act >= Act::Restart {
            post(&format!("/containers/{id}/restart?t={}", how.timeout), Value::Null).await?;
            if let Some(tell) = &how.started {
                let _ = tell.send(json!({ "Id": id, "Name": name_of(c), "Service": n, "Old": false }));
            }
        }
        for command in &commands {
            containers::exec_in(&id, command, quiet("")).await?;
        }
        Res::Ok(())
    }))
    .await;
    for r in results {
        r.map_err(|e| format!("service {n}: {e}"))?;
    }
    Ok(!have.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_counts_as_a_change() {
        let dir = std::env::temp_dir().join(format!("cr8-watch-{}", std::process::id()));
        for d in ["src", "node_modules/x", ".git"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let put = |f: &str, s: &str| std::fs::write(dir.join(f), s).unwrap();
        for f in ["src/a.py", "src/b.log", "node_modules/x/y", ".git/HEAD"] {
            put(f, "1");
        }
        let place = Place { root: dir.clone(), ignore: vec![(dir.clone(), Rules::parse("node_modules\n**/*.log"))], only: None };
        let before = place.look();
        assert_eq!(before.keys().collect::<Vec<_>>(), [&dir.join("src/a.py")]);
        for f in ["src/b.log", "node_modules/x/y", ".git/HEAD", "src/.a.py.swp", "src/a.py~"] {
            put(f, "22");
        }
        assert!(place.look() == before);
        put("src/a.py", "22");
        put("src/c.py", "1");
        assert_eq!(differences(&before, &place.look()), [dir.join("src/a.py"), dir.join("src/c.py")]);
        std::fs::remove_file(dir.join("src/a.py")).unwrap();
        assert_eq!(differences(&before, &place.look()), [dir.join("src/c.py"), dir.join("src/a.py")]);
        assert_eq!(Place { only: Some(Rules::parse("**/c.py")), ..place }.look().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn timers() {
        assert_eq!(["2", "0.5", "1m30s", "0", "10ms"].map(|s| timer(s).unwrap().as_millis()), [2000, 500, 90_000, 100, 100]);
        assert!(timer("soon").is_err() && timer("-1").is_err());
        assert_eq!([nice(Duration::from_millis(250)), nice(Duration::from_millis(1240))], ["250 ms", "1.2 s"]);
    }
}
