//! Brings a project to what its file says: images, networks, volumes, and then containers in the right order.
use super::{body::*, file::{Project, Wish, external, is_on, load, uses_default}};
use crate::{Res, cli::{build::{self, Build}, containers::{self, read_logs}, images, progress::Layers, terminal, together, *}, http::*};
use hyper::Method;
use serde_json::{Value, json};
use std::{cell::RefCell, collections::{BTreeMap, HashMap}, path::Path, time::{Duration, Instant}};
use tokio::sync::{Semaphore, mpsc, watch};

#[derive(Clone, Copy, PartialEq)]
pub enum Again {
    Changed,
    Always,
    Never,
}

pub struct How {
    pub again: Again,
    pub start: bool,
    pub build: bool,
    pub no_build: bool,
    pub pull: Option<String>,
    pub scale: HashMap<String, usize>,
    pub timeout: Option<i64>,
    /// Unnamed volumes start empty instead of moving to the new container.
    pub fresh_volumes: bool,
    pub quiet: bool,
    /// Who wants to know about each container that runs.
    pub started: Option<mpsc::UnboundedSender<Value>>,
    /// The hot reload that asks, which may have been ended meanwhile.
    pub watch: Option<String>,
}

impl Default for How {
    fn default() -> How {
        How { again: Again::Changed, start: true, build: false, no_build: false, pull: None, scale: HashMap::new(), timeout: None, fresh_volumes: false, quiet: false, started: None, watch: None }
    }
}

/// What is shown on the way. Shared by everything that happens at the same time.
pub struct Shown(Option<RefCell<Layers>>);

impl Shown {
    pub fn new() -> Shown {
        Shown(Some(RefCell::new(Layers::new())))
    }
    pub fn plain() -> Shown {
        let s = Self::new();
        s.0.iter().for_each(|l| l.borrow_mut().still());
        s
    }
    pub fn silent() -> Shown {
        Shown(None)
    }
    pub fn set(&self, what: &str, state: &str) {
        self.0.iter().for_each(|l| l.borrow_mut().set(what, state));
    }
}

/// The containers of a project, those that stopped too. `once`: also the ones that `run` made.
pub async fn containers_of(project: &str, once: bool) -> Res<Vec<Value>> {
    let mut wanted = vec![format!("label={PROJECT}={project}")];
    if !once {
        wanted.push(format!("label={ONEOFF}=False"));
    }
    let mut all = get(&format!("/containers/json?all=1&filters={}", filters(&wanted)?)).await?.as_array().cloned().unwrap_or_default();
    all.sort_by_key(|c| (label(c, SERVICE), label(c, NUMBER).parse::<u32>().unwrap_or(0)));
    Ok(all)
}

pub fn label(c: &Value, name: &str) -> String {
    text(&c["Labels"][name])
}

pub fn name_of(c: &Value) -> String {
    text(&c["Names"][0]).trim_start_matches('/').to_owned()
}

fn labelled(p: &Project, kind: &str, key: &str, own: &Value) -> Value {
    let mut l = match own {
        Value::Object(o) => json!(o.iter().map(|(k, v)| (k.clone(), json!(text(v)))).collect::<serde_json::Map<_, _>>()),
        Value::Array(a) => containers::pairs(&a.iter().map(text).collect::<Vec<_>>()),
        _ => json!({}),
    };
    l[PROJECT] = json!(p.name);
    l[format!("com.docker.compose.{kind}")] = json!(key);
    l
}

/// Reads the project for commands that make containers, and finds out what this engine can do.
pub async fn ready(wish: &Wish) -> Res<Project> {
    let mut p = load(wish, true)?;
    p.only_nat = get("/info").await?["OperatingSystem"] == "Cr8 on Windows";
    Ok(p)
}

/// Makes the networks and volumes that these services need.
pub async fn ground(p: &Project, names: &[String], show: &Shown) -> Res<()> {
    let used = |f: &dyn Fn(&Value) -> bool| names.iter().any(|n| f(&p.services[n]));
    let have: Vec<Value> = get("/networks").await?.as_array().cloned().unwrap_or_default();
    let mut networks = p.networks.clone();
    networks.entry("default".into()).or_insert(json!({}));
    for (key, v) in networks.iter().filter(|_| !p.only_nat) {
        if !used(&|s| if key == "default" { uses_default(s) } else { s["network_mode"].is_null() && s["networks"].get(key).is_some() }) {
            continue;
        }
        let name = p.real_name(key, v);
        if have.iter().any(|h| h["Name"] == name) {
            continue;
        }
        if external(v) {
            return Err(format!("the network {name} does not exist. Make it with: cr8 network create {name}").into());
        }
        let options = v["driver_opts"].as_object().map(|o| json!(o.iter().map(|(k, v)| (k.clone(), json!(text(v)))).collect::<serde_json::Map<_, _>>())).unwrap_or(json!({}));
        let pools: Vec<Value> = v["ipam"]["config"].as_array().into_iter().flatten().map(|c| {
            let mut out = json!({});
            for (from, to) in [("subnet", "Subnet"), ("gateway", "Gateway"), ("ip_range", "IPRange")] {
                if let Some(x) = c[from].as_str() {
                    out[to] = json!(x);
                }
            }
            out
        }).collect();
        let body = json!({ "Name": name, "Driver": v["driver"].as_str().unwrap_or("bridge"), "Internal": is_on(&v["internal"]), "Attachable": is_on(&v["attachable"]), "EnableIPv6": is_on(&v["enable_ipv6"]), "Options": options, "IPAM": { "Driver": "default", "Config": pools }, "Labels": labelled(p, "network", key, &v["labels"]) });
        post("/networks/create", body).await?;
        show.set(&format!("Network {name}"), "Created");
    }
    for (key, v) in &p.volumes {
        if !used(&|s| s["volumes"].as_array().is_some_and(|l| l.iter().any(|m| m["type"] == "volume" && m["source"] == *key))) {
            continue;
        }
        let name = p.real_name(key, v);
        if get(&format!("/volumes/{}", enc(&name))).await.is_ok() {
            continue;
        }
        if external(v) {
            return Err(format!("the volume {name} does not exist. Make it with: cr8 volume create {name}").into());
        }
        let options = v["driver_opts"].as_object().map(|o| json!(o.iter().map(|(k, v)| (k.clone(), json!(text(v)))).collect::<serde_json::Map<_, _>>())).unwrap_or(json!({}));
        post("/volumes/create", json!({ "Name": name, "Driver": v["driver"].as_str().unwrap_or("local"), "DriverOpts": options, "Labels": labelled(p, "volume", key, &v["labels"]) })).await?;
        show.set(&format!("Volume {name}"), "Created");
    }
    Ok(())
}

pub async fn image_id(name: &str) -> Option<String> {
    get(&format!("/images/{}/json", images::path(name))).await.ok().map(|i| text(&i["Id"]))
}

/// Gets every image these services need, by building or downloading.
pub async fn fetch(p: &Project, names: &[String], how: &How, show: &Shown) -> Res<()> {
    let (mut builds, mut pulls) = (vec![], BTreeMap::new());
    for n in names {
        let s = &p.services[n];
        let image = image_name(p, n, s);
        let here = image_id(&image).await.is_some();
        let policy = how.pull.as_deref().or(s["pull_policy"].as_str()).unwrap_or("missing");
        if !s["build"].is_null() && (how.build || policy == "build" || !here) {
            if how.no_build && !here {
                return Err(format!("the image {image} of {n} is not built yet").into());
            }
            if !how.no_build {
                builds.push(n.clone());
                continue;
            }
        }
        if s["build"].is_null() && (policy == "always" || !here) {
            if policy == "never" {
                return Err(format!("the image {image} of {n} is not here, and may not be downloaded").into());
            }
            pulls.insert(image, text(&s["platform"]));
        }
    }
    pull(pulls, show, how.quiet).await?;
    build_all(p, &builds, false, false, how.quiet, None).await.map(drop)
}

/// Downloads images, a few at a time.
pub async fn pull(list: BTreeMap<String, String>, show: &Shown, quiet: bool) -> Res<()> {
    let room = Semaphore::new(4);
    let tasks = list.iter().map(|(image, platform)| {
        let room = &room;
        async move {
            let _place = room.acquire().await?;
            let title = format!("Image {image}");
            let (mut parts, mut last): (HashMap<String, (f64, f64)>, _) = (HashMap::new(), Instant::now());
            if !quiet {
                show.set(&title, "Pulling");
            }
            images::pull_with(image, platform, |v| {
                let all = v["progressDetail"]["total"].as_f64().unwrap_or(0.0);
                if v["status"] == "Downloading" && all > 0.0 {
                    parts.insert(text(&v["id"]), (v["progressDetail"]["current"].as_f64().unwrap_or(0.0), all));
                    if !quiet && last.elapsed() > Duration::from_millis(200) {
                        last = Instant::now();
                        let (now, all) = parts.values().fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
                        show.0.iter().for_each(|l| l.borrow_mut().passing(&title, &format!("Pulling {} of {}", size(now), size(all))));
                    }
                }
            })
            .await
            .map_err(|e| format!("{image}: {e}"))?;
            if !quiet {
                show.set(&title, "Pulled");
            }
            Res::Ok(())
        }
    });
    first_problem(together(tasks).await)
}

fn first_problem(all: Vec<Res<()>>) -> Res<()> {
    let problems: Vec<String> = all.into_iter().filter_map(Result::err).map(|e| e.to_string()).collect();
    if problems.is_empty() { Ok(()) } else { Err(problems.join("\ncr8: ").into()) }
}

/// Builds the images of these services, a few at a time. Each line says whose it is. `slot`: see `Build`.
pub async fn build_all(p: &Project, names: &[String], fresh: bool, pull: bool, quiet: bool, slot: Option<&str>) -> Res<()> {
    let room = Semaphore::new(4);
    let wide = names.iter().map(String::len).max().unwrap_or(0);
    let tasks = names.iter().map(|n| {
        let room = &room;
        async move {
            let _place = room.acquire().await?;
            let s = &p.services[n];
            let b = &s["build"];
            let words = |k: &str| b[k].as_array().into_iter().flatten().map(text).collect::<Vec<_>>();
            let mut args = json!({});
            for (k, v) in b["args"].as_object().into_iter().flatten() {
                if let Some(v) = v.as_str().map(str::to_owned).or_else(|| p.env.get(k)) {
                    args[k] = json!(v);
                }
            }
            let mut tags = vec![image_name(p, n, s)];
            tags.extend(words("tags"));
            // A secret is named here and defined at the end of the file.
            let mut secrets = vec![];
            for x in b["secrets"].as_array().into_iter().flatten() {
                let key = text(if x.is_object() { &x["source"] } else { x });
                let from = p.secrets.get(&key).ok_or_else(|| format!("service {n} uses {key}, which is not under secrets:"))?;
                let id = x["target"].as_str().unwrap_or(&key).to_owned();
                secrets.push(match (from["file"].as_str(), from["environment"].as_str()) {
                    (Some(f), _) => format!("id={id},src={f}"),
                    (_, Some(e)) => format!("id={id},env={e}"),
                    _ => return Err(format!("secret {key} needs a file or an environment").into()),
                });
            }
            let labels = match &b["labels"] {
                Value::Object(o) => json!(o.iter().map(|(k, v)| (k.clone(), json!(text(v)))).collect::<serde_json::Map<_, _>>()),
                _ => json!({}),
            };
            let wish = Build {
                context: text(&b["context"]), file: text(&b["dockerfile"]), inline: b["dockerfile_inline"].as_str().map(str::to_owned), tags, args, labels, target: text(&b["target"]), network: text(&b["network"]), platform: text(&s["platform"]),
                hosts: words("extra_hosts"), memory: 0, shm: b["shm_size"].as_str().map(|v| containers::need_bytes("shm_size", v)).transpose()?.unwrap_or(0), fresh: fresh || is_on(&b["no_cache"]), pull: pull || is_on(&b["pull"]), secrets, ssh: words("ssh"), slot: slot.map_or(String::new(), |s| format!("{s}/{}/{n}", p.name)),
            };
            let (mut line, mut all) = (String::new(), String::new());
            let result = build::go(wish, |s| {
                line += s;
                while let Some(end) = line.find('\n') {
                    let l: String = line.drain(..=end).collect();
                    if quiet {
                        all += &l;
                    } else if !l.trim().is_empty() {
                        eprint!("{n:<wide$} | {l}");
                    }
                }
            })
            .await;
            if result.is_err() {
                eprint!("{all}{line}");
            }
            result.map(drop).map_err(|e| format!("service {n}: {e}").into())
        }
    });
    first_problem(together(tasks).await)
}

// ---- containers ----

/// Stops and deletes a container.
pub async fn remove(c: &Value, timeout: Option<i64>, volumes: bool, show: &Shown) -> Res<()> {
    let (id, title) = (text(&c["Id"]), format!("Container {}", name_of(c)));
    if c["State"] == "running" || c["State"] == "paused" {
        show.set(&title, "Stopping");
        // One that was started with --rm deletes itself.
        ignore_gone(post(&format!("/containers/{id}/stop{}", timeout.map_or(String::new(), |t| format!("?t={t}"))), Value::Null).await)?;
    }
    ignore_gone(call(Method::DELETE, &format!("/containers/{id}?force=1&v={}", volumes as u8), empty()).await.map(drop))?;
    show.set(&title, "Removed");
    Ok(())
}

fn ignore_gone(r: Res<()>) -> Res<()> {
    match r {
        Err(e) if e.to_string().contains("No such container") || e.to_string().contains("304") => Ok(()),
        r => r,
    }
}

/// Puts small files into a container that does not run yet.
async fn put_files(id: &str, files: &[Extra]) -> Res<()> {
    if files.is_empty() {
        return Ok(());
    }
    let mut tar = build::archive(vec![]);
    for f in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(f.data.len() as u64);
        h.set_mode(f.mode);
        h.set_uid(f.owner.0);
        h.set_gid(f.owner.1);
        h.set_mtime(now().max(0) as u64);
        tar.append_data(&mut h, Path::new(f.path.trim_start_matches('/')), &f.data[..])?;
    }
    call_with(Method::PUT, &format!("/containers/{id}/archive?path=/"), full(tar.into_inner()?), &[("Content-Type", "application/x-tar".into())]).await.map(drop)
}

/// The first running container of each service that this one shares something with.
async fn others(p: &Project, s: &Value) -> Res<HashMap<String, String>> {
    let shares = ["network_mode", "pid", "ipc"].iter().any(|k| s[*k].as_str().is_some_and(|v| v.starts_with("service:"))) || !s["volumes_from"].is_null();
    if !shares {
        return Ok(HashMap::new());
    }
    Ok(containers_of(&p.name, false).await?.iter().rev().map(|c| (label(c, SERVICE), text(&c["Id"]))).collect())
}

async fn make_one(p: &Project, name: &str, s: &Value, number: usize, (mut body, files, hash): (Value, &[Extra], &str), image: &str, title: &str) -> Res<String> {
    body["Labels"][NUMBER] = json!(number.to_string());
    body["Labels"][HASH] = json!(hash);
    body["Labels"][IMAGE] = json!(image);
    let id = containers::make(&body, title, &text(&s["platform"]), "missing", false).await.map_err(|e| format!("service {name}: {e}"))?;
    if let Err(e) = put_files(&id, files).await {
        let _ = call(Method::DELETE, &format!("/containers/{id}?force=1&v=1"), empty()).await;
        return Err(format!("{}: service {name}: {e}", p.name).into());
    }
    Ok(id)
}

/// A container that is not one of the service's own, for `run`.
pub async fn make_extra(body: &Value, files: &[Extra], name: &str, platform: &str) -> Res<String> {
    let id = containers::make(body, name, platform, "missing", false).await?;
    put_files(&id, files).await.map(|()| id)
}

/// Makes a service's containers what they should be, and starts them.
async fn settle(p: &Project, name: &str, how: &How, again: Again, show: &Shown) -> Res<bool> {
    let s = &p.services[name];
    let count = how.scale.get(name).copied().or_else(|| s["scale"].as_str().or(s["deploy"]["replicas"].as_str()).and_then(|n| n.parse().ok())).unwrap_or(1);
    let own_name = s["container_name"].as_str();
    if own_name.is_some() && count > 1 {
        return Err(format!("service {name} has a container_name, so there can only be one of it").into());
    }
    let have: Vec<Value> = containers_of(&p.name, false).await?.into_iter().filter(|c| label(c, SERVICE) == name).collect();
    let image = image_name(p, name, s);
    let image = image_id(&image).await.ok_or_else(|| format!("service {name}: the image {image} is not here"))?;
    let (body, files) = make(p, name, s, &others(p, s).await?).map_err(|e| format!("service {name}: {e}"))?;
    let hash = hash(&body, &files, &image);
    let (body, files, hash, image) = (&body, &files, &hash, &image);
    let numbers: Vec<usize> = have.iter().map(|c| label(c, NUMBER).parse().unwrap_or(0)).collect();
    let mut free = (1..).filter(|n| !numbers.contains(n));
    let mut work: Vec<(Option<&Value>, usize)> = have.iter().zip(&numbers).take(count).map(|(c, n)| (Some(c), *n)).collect();
    while work.len() < count {
        work.push((None, free.next().unwrap()));
    }
    first_problem(together(have.iter().skip(count).map(|c| remove(c, how.timeout, true, show))).await)?;
    let changed = RefCell::new(false);
    let tasks = work.into_iter().map(|(old, number)| {
        let changed = &changed;
        async move {
            let title = own_name.map_or_else(|| format!("{}-{name}-{number}", p.name), str::to_owned);
            let shown = format!("Container {title}");
            let same = old.is_some_and(|o| again == Again::Never || again == Again::Changed && label(o, HASH) == *hash);
            let id = match old {
                Some(o) if same => text(&o["Id"]),
                None => {
                    let id = make_one(p, name, s, number, (body.clone(), files, hash), image, &title).await?;
                    show.set(&shown, "Created");
                    *changed.borrow_mut() = true;
                    id
                }
                Some(o) => {
                    *changed.borrow_mut() = true;
                    show.set(&shown, "Recreating");
                    replace(p, name, o, number, (body.clone(), files, hash), image, &title, how).await.inspect(|_| show.set(&shown, "Recreated"))?
                }
            };
            if !how.start {
                return Ok(());
            }
            let running = same && old.is_some_and(|o| o["State"] == "running");
            if running {
                show.set(&shown, "Running");
            } else {
                post(&format!("/containers/{id}/start"), Value::Null).await.map_err(|e| format!("service {name}: {e}"))?;
                show.set(&shown, "Started");
            }
            if let Some(tell) = &how.started {
                let _ = tell.send(json!({ "Id": id, "Name": title, "Service": name, "Old": running }));
            }
            Ok(())
        }
    });
    first_problem(together(tasks).await)?;
    Ok(changed.into_inner())
}

/// Puts a new container in the place of an old one. If that fails, the old one comes back.
#[allow(clippy::too_many_arguments)]
async fn replace(p: &Project, name: &str, old: &Value, number: usize, (mut body, files, hash): (Value, &[Extra], &str), image: &str, title: &str, how: &How) -> Res<String> {
    let id = text(&old["Id"]);
    let s = &p.services[name];
    if !how.fresh_volumes {
        // Data in volumes without a name moves along.
        let details = get(&format!("/containers/{id}/json")).await?;
        let taken: Vec<String> = body["HostConfig"]["Binds"].as_array().into_iter().flatten().filter_map(|b| containers::volume_parts(&text(b)).get(1).cloned()).chain(body["HostConfig"]["Mounts"].as_array().into_iter().flatten().map(|m| text(&m["Target"]))).collect();
        for m in details["Mounts"].as_array().into_iter().flatten().filter(|m| m["Type"] == "volume") {
            let (volume, target) = (text(&m["Name"]), text(&m["Destination"]));
            let nameless = get(&format!("/volumes/{}", enc(&volume))).await.is_ok_and(|v| v["Labels"].get("com.docker.volume.anonymous").is_some());
            if nameless && !taken.contains(&target) {
                if let Some(v) = body["Volumes"].as_object_mut() {
                    v.remove(&target);
                }
                containers::push(&mut body["HostConfig"]["Binds"], json!(format!("{volume}:{target}")));
            }
        }
    }
    let running = old["State"] == "running" || old["State"] == "paused";
    if running {
        ignore_gone(post(&format!("/containers/{id}/stop{}", how.timeout.map_or(String::new(), |t| format!("?t={t}"))), Value::Null).await)?;
    }
    let before = name_of(old);
    post(&format!("/containers/{id}/rename?name={}", enc(&format!("{}_{before}", &id[..12]))), Value::Null).await?;
    match make_one(p, name, s, number, (body, files, hash), image, title).await {
        Ok(new) => {
            // Without v: the volumes belong to the new one now.
            ignore_gone(call(Method::DELETE, &format!("/containers/{id}?force=1&v={}", how.fresh_volumes as u8), empty()).await.map(drop))?;
            Ok(new)
        }
        Err(e) => {
            let _ = post(&format!("/containers/{id}/rename?name={}", enc(&before)), Value::Null).await;
            if running {
                let _ = post(&format!("/containers/{id}/start"), Value::Null).await;
            }
            Err(e)
        }
    }
}

/// Waits until a service is what another one needs it to be.
pub async fn wait_for(project: &str, service: &str, condition: &str, show: Option<&Shown>) -> Res<()> {
    if condition == "service_started" {
        return Ok(());
    }
    for c in containers_of(project, false).await?.iter().filter(|c| label(c, SERVICE) == service) {
        let (path, name) = (format!("/containers/{}/json", text(&c["Id"])), name_of(c));
        let (mut pause, mut waited, since) = (50, false, Instant::now());
        loop {
            let d = get(&path).await?;
            let s = &d["State"];
            // One with a restart policy gets some time to come back.
            let comes_back = !["", "no"].contains(&d["HostConfig"]["RestartPolicy"]["Name"].as_str().unwrap_or("")) && since.elapsed() < Duration::from_secs(30) && s["ExitCode"] != 0;
            let ended = s["Running"] != true && s["Restarting"] != true && !comes_back && seconds(&s["FinishedAt"]) > 0;
            let why = match (s["OOMKilled"] == true, cfg!(target_os = "macos") || cfg!(windows)) {
                (true, true) => "because its memory was full. Give the containers more with, for example: cr8 settings memory 6g".into(),
                (true, _) => "because its memory was full".into(),
                _ => format!("with code {}. See: cr8 logs {name}", s["ExitCode"]),
            };
            if condition == "service_completed_successfully" {
                if ended && s["ExitCode"] == 0 {
                    break;
                }
                if ended {
                    return Err(format!("{name} ended {why}").into());
                }
            } else {
                match s["Health"]["Status"].as_str() {
                    Some("healthy") => break,
                    Some("unhealthy") => return Err(format!("{name} is unhealthy. See: cr8 logs {name}").into()),
                    None if condition == "service_healthy" && s["Running"] == true => return Err(format!("{name} has no healthcheck, so nobody can tell when it is healthy").into()),
                    None if s["Running"] == true => break,
                    _ if ended => return Err(format!("{name} ended before it was ready, {why}").into()),
                    _ => {}
                }
            }
            if let Some(s) = show.filter(|_| !std::mem::replace(&mut waited, true)) {
                s.set(&format!("Container {name}"), "Waiting");
            }
            tokio::time::sleep(Duration::from_millis(pause)).await;
            pause = (pause + 25).min(250);
        }
        if let Some(s) = show.filter(|_| waited) {
            s.set(&format!("Container {name}"), if condition == "service_completed_successfully" { "Exited" } else { "Healthy" });
        }
    }
    Ok(())
}

/// Settles services, each as soon as those it needs are ready. `named`: only these are made again when asked to.
pub async fn settle_all(p: &Project, names: &[String], named: &[String], how: &How, show: &Shown) -> Res<()> {
    let _alone = super::watch::alone(&p.name).await; // without a home folder it works as well
    if how.watch.as_ref().is_some_and(|t| !super::watch::wanted(&p.name, t)) {
        return Ok(());
    }
    let done: HashMap<&String, watch::Sender<Option<Result<bool, ()>>>> = names.iter().map(|n| (n, watch::channel(None).0)).collect();
    let done = &done;
    let tasks = names.iter().map(|n| async move {
        let work = async {
            let mut newer = false;
            for (need, need_how) in p.needs(&p.services[n]) {
                let Some(d) = done.get(&need) else { continue };
                let mut d = d.subscribe();
                let state = *d.wait_for(Option::is_some).await?;
                let ready = match state {
                    Some(Ok(changed)) => {
                        newer |= changed && need_how["restart"] == true;
                        if how.start { wait_for(&p.name, &need, need_how["condition"].as_str().unwrap_or(""), Some(show)).await.map_err(|e| e.to_string()) } else { Ok(()) }
                    }
                    _ => Err(String::new()), // its own error is already on the list
                };
                match ready {
                    Err(e) if need_how["required"] == false => eprintln!("cr8: {n} starts without {need}: {e}"),
                    Err(e) if e.is_empty() => return Ok(None),
                    Err(e) => return Err(format!("service {n} did not start: {e}").into()),
                    Ok(()) => {}
                }
            }
            let again = match how.again {
                Again::Always if !named.contains(n) => Again::Changed,
                a => a,
            };
            let changed = settle(p, n, how, again, show).await?;
            if newer && !changed && how.start {
                for c in containers_of(&p.name, false).await?.iter().filter(|c| label(c, SERVICE) == *n) {
                    post(&format!("/containers/{}/restart", text(&c["Id"])), Value::Null).await?;
                    show.set(&format!("Container {}", name_of(c)), "Restarted");
                }
            }
            Res::Ok(Some(changed))
        };
        let result = work.await;
        done[n].send_replace(Some(match &result {
            Ok(Some(changed)) => Ok(*changed),
            _ => Err(()),
        }));
        result.map(drop)
    });
    first_problem(together(tasks).await)
}

/// Containers in groups: nothing in a group needs anything in a later one.
pub fn levels(all: Vec<Value>) -> Vec<Vec<Value>> {
    let mut left = all;
    let mut out = vec![];
    while !left.is_empty() {
        let waiting: Vec<String> = left.iter().map(|c| label(c, SERVICE)).collect();
        let (ready, rest): (Vec<Value>, Vec<Value>) = left.into_iter().partition(|c| label(c, NEEDS).split(',').filter_map(|n| n.split(':').next()).all(|n| n == label(c, SERVICE) || !waiting.iter().any(|w| w == n)));
        if ready.is_empty() {
            out.push(rest);
            break;
        }
        out.push(ready);
        left = rest;
    }
    out
}

/// Works through containers, each as soon as those that need it are done. In a circle, nobody waits for those on the same level.
pub async fn from_the_end<'a, F: Future<Output = Res<()>>>(all: &'a [Vec<Value>], f: impl Fn(&'a Value) -> F) -> Res<()> {
    let all: Vec<(usize, &Value, tokio::sync::watch::Sender<bool>)> = all.iter().enumerate().flat_map(|(n, l)| l.iter().map(move |c| (n, c, tokio::sync::watch::channel(false).0))).collect();
    let (everyone, f) = (&all, &f);
    first_problem(together(everyone.iter().map(|(level, c, done)| async move {
        let name = label(c, SERVICE);
        for (_, _, other) in everyone.iter().filter(|o| o.0 > *level && label(o.1, NEEDS).split(',').any(|n| n.split(':').next() == Some(&name))) {
            let _ = other.subscribe().wait_for(|d| *d).await;
        }
        let result = f(c).await;
        done.send_replace(true);
        result
    })).await)
}

// ---- output ----

const COLORS: [&str; 6] = ["36", "33", "32", "35", "34", "96"];

#[derive(Clone)]
pub struct Look {
    pub color: bool,
    pub prefix: bool,
    pub wide: usize,
}

/// "web-1  | " in the service's own color.
pub fn prefix(look: &Look, name: &str, number: usize) -> String {
    match (look.prefix, look.color) {
        (false, _) => String::new(),
        (_, false) => format!("{name:<0$}  | ", look.wide),
        _ => format!("\x1b[{}m{name:<2$}  | \x1b[0m{1}", COLORS[number % COLORS.len()], "", look.wide),
    }
}

/// Shows a container's output line by line, each with its name in front.
pub async fn show_logs(id: &str, query: &str, prefix: &str) -> Res<()> {
    let mut have: [Vec<u8>; 3] = Default::default();
    let mut write = |stream: u8, data: &[u8]| {
        let line = &mut have[(stream as usize).min(2)];
        line.extend_from_slice(data);
        let mut out = vec![];
        while let Some(end) = line.iter().position(|b| *b == b'\n') {
            out.extend_from_slice(prefix.as_bytes());
            out.extend(line.drain(..=end));
        }
        if !out.is_empty() {
            terminal::show(stream, &out);
        }
    };
    let result = read_logs(id, query, &mut write).await;
    // The last line may have no end of its own.
    for n in [1, 2] {
        if !have[n].is_empty() {
            terminal::show(n as u8, &[prefix.as_bytes(), &have[n], b"\n"].concat());
        }
    }
    result
}

/// Follows a container through its restarts, and says once when it has ended for good.
pub async fn follow(c: Value, look: Look, number: usize, times: bool, ended: mpsc::UnboundedSender<(String, i64)>) {
    let (id, service) = (text(&c["Id"]), text(&c["Service"]));
    let front = prefix(&look, &text(&c["Short"]), number);
    let path = format!("/containers/{id}/json");
    let mut old = c["Old"] == true;
    let mut code = 0;
    while let Ok(d) = get(&path).await {
        let started = text(&d["State"]["StartedAt"]);
        // One that ran before only shows what is new.
        let from = if std::mem::take(&mut old) { "tail=0".into() } else { format!("since={}", containers::moment(&started).unwrap_or_default()) };
        let _ = show_logs(&id, &format!("follow=1&timestamps={}&{from}", times as u8), &front).await;
        let Ok(d) = get(&path).await else { break };
        if d["State"]["Running"] == true {
            continue;
        }
        code = d["State"]["ExitCode"].as_i64().unwrap_or(0);
        eprintln!("{} exited with code {code}", text(&c["Short"]));
        let policy = d["HostConfig"]["RestartPolicy"]["Name"].as_str().unwrap_or("");
        let mut back = false;
        if ["always", "unless-stopped"].contains(&policy) || policy == "on-failure" && code != 0 {
            for _ in 0..50 {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let Ok(d) = get(&path).await else { break };
                back = text(&d["State"]["StartedAt"]) != started;
                if back {
                    break;
                }
            }
        }
        if !back {
            break;
        }
    }
    let _ = ended.send((service, code));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// An engine that only remembers its containers. db is healthy as soon as it runs, and job fails.
    fn engine() -> Arc<Mutex<Vec<String>>> {
        let done = Arc::new(Mutex::new(vec![]));
        let (told, all) = (done.clone(), Mutex::new(Vec::<Value>::new()));
        fake::serve(move |method, path, body| {
            let mut all = all.lock().unwrap();
            let parts: Vec<&str> = path.split('?').next().unwrap().trim_matches('/').split('/').collect();
            let tell = |what: &str, c: &Value| told.lock().unwrap().push(format!("{what} {}", label(c, SERVICE)));
            let known = |id: &str, all: &[Value]| all.iter().position(|c| c["Id"] == id).ok_or(crate::Error::from("No such container"));
            Ok(match (method, &parts[..]) {
                ("POST", ["containers", "create"]) => {
                    let id = format!("{:012}", all.len() + 1);
                    let name = path.split("name=").nth(1).unwrap().split('&').next().unwrap();
                    all.push(json!({ "Id": id, "Names": [format!("/{name}")], "Labels": body["Labels"], "State": "created" }));
                    tell("create", all.last().unwrap());
                    json!({ "Id": id })
                }
                ("POST", ["containers", id, what]) => {
                    let n = known(id, &all)?;
                    tell(what, &all[n]);
                    if *what == "start" {
                        all[n]["State"] = json!(if label(&all[n], SERVICE) == "job" { "exited" } else { "running" });
                    }
                    Value::Null
                }
                ("DELETE", ["containers", id]) => {
                    let n = known(id, &all)?;
                    tell("delete", &all.remove(n));
                    Value::Null
                }
                (_, ["containers", "json"]) => json!(*all),
                (_, ["containers", id, "json"]) => {
                    let runs = all[known(id, &all)?]["State"] == "running";
                    json!({ "Mounts": [], "State": { "Running": runs, "ExitCode": 1, "FinishedAt": if runs { "" } else { "2026-01-01T00:00:00Z" }, "Health": { "Status": if runs { "healthy" } else { "" } } } })
                }
                (_, ["images", ..]) => json!({ "Id": "sha256:1" }),
                _ => json!([]),
            })
        });
        done
    }

    fn up(text: &str) -> Res<()> {
        let dir = std::env::temp_dir().join(format!("cr8-up-{}-{:?}", std::process::id(), std::thread::current().id()).replace(['(', ')'], ""));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("compose.yaml"), text)?;
        let p = load(&Wish { dir: Some(dir.to_string_lossy().into_owned()), name: Some("p".into()), ..Default::default() }, true);
        std::fs::remove_dir_all(dir)?;
        let mut p = p?;
        let names = p.choose(&[], true)?;
        crate::runtime().block_on(settle_all(&p, &names, &[], &How::default(), &Shown::silent()))
    }

    #[test]
    fn only_what_changed_is_new() {
        let done = engine();
        let file = |web: &str| format!("services:\n  web: {{image: web, environment: {{A: '{web}'}}, depends_on: {{db: {{condition: service_healthy}}}}}}\n  db: {{image: db}}\n");
        let steps = |web: &str| {
            up(&file(web)).unwrap();
            std::mem::take(&mut *done.lock().unwrap()).join(", ")
        };
        assert_eq!(steps("1"), "create db, start db, create web, start web");
        assert_eq!(steps("1"), "");
        assert_eq!(steps("2"), "stop web, rename web, create web, delete web, start web");
    }

    #[test]
    fn nothing_starts_after_a_failure() {
        let done = engine();
        let e = up("services:\n  web: {image: web, depends_on: {job: {condition: service_completed_successfully}}}\n  job: {image: job}\n").unwrap_err().to_string();
        assert!(e.contains("web did not start") && e.contains("job-1 ended with code 1"), "{e}");
        assert_eq!(done.lock().unwrap().join(", "), "create job, start job");
    }

    #[test]
    fn the_end_waits_only_for_those_that_need_it() {
        let c = |name: &str, needs: &str| json!({ "Labels": { SERVICE: name, NEEDS: needs } });
        let all = levels(vec![c("db", ""), c("lone", ""), c("slow", "lone"), c("web", "db:service_started:false"), c("x", "y"), c("y", "x")]);
        let order = Mutex::new(vec![]);
        crate::runtime().block_on(from_the_end(&all, |c| {
            let order = &order;
            async move {
                let name = label(c, SERVICE);
                if name == "slow" {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                order.lock().unwrap().push(name);
                Ok(())
            }
        })).unwrap();
        let order = order.into_inner().unwrap();
        let at = |n: &str| order.iter().position(|o| o == n).unwrap();
        assert!(order.len() == 6 && at("web") < at("db") && at("db") < at("slow") && at("slow") < at("lone"), "{order:?}");
    }

    #[test]
    fn scaling() {
        let done = engine();
        up("services: {web: {image: web, scale: 3}}").unwrap();
        assert_eq!(done.lock().unwrap().iter().filter(|d| *d == "create web").count(), 3);
        done.lock().unwrap().clear();
        up("services: {web: {image: web, scale: 1}}").unwrap();
        assert_eq!(done.lock().unwrap().iter().filter(|d| *d == "delete web").count(), 2);
    }
}
