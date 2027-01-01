//! Cr8's own Linux engine. No virtual machine and no Docker code: images come straight from the registry,
//! and the Linux kernel itself isolates the processes.
//! `api.rs` answers in the Docker Engine format, so docker, compose and the window all work with it.
#![cfg_attr(test, allow(dead_code))] // unit tests do not use the real containers
mod api;
mod layer;
#[path = "../../../shared/log.rs"]
mod log;
mod net;
#[path = "../../../shared/registry.rs"]
mod registry;
mod run;
mod web;

mod allow;
mod build;
mod child;
pub mod devices;
mod images;
mod netlink;
mod push;
mod setup;
mod snapshots;
mod sys;
mod upgrade;

/// What only the system can do. Unit tests have a stand-in for it.
#[cfg(not(test))]
mod os {
    pub use super::{layer::{create_writable, mount, remove_tree, unmount}, run::{Process, System}};
}
#[cfg(test)]
#[path = "../../../shared/fake.rs"]
mod os;

pub use run::container_main;
pub use sys::{place_share, remove_share};
pub use web::fetch_main;

use crate::{Res, platform};
use hyper::{StatusCode, body::Bytes};
use log::Log;
use registry::{Ref, Registry, hex};
use os::{Process, System};
use run::Spec;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    sync::{OwnedMutexGuard, broadcast, mpsc, watch},
    task::{AbortHandle, spawn_blocking},
};

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as i64
}

fn stamp(nanos: i64) -> String {
    if nanos == 0 {
        return "0001-01-01T00:00:00Z".into();
    }
    humantime::format_rfc3339_nanos(std::time::UNIX_EPOCH + Duration::from_nanos(nanos as u64)).to_string()
}

/// An error with the HTTP status the docker tools expect for it.
#[derive(Debug)]
pub struct Fail(StatusCode, String);
type Api<T> = Result<T, Fail>;
impl From<crate::Error> for Fail {
    fn from(e: crate::Error) -> Self {
        Fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}
impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}
impl From<serde_json::Error> for Fail {
    fn from(e: serde_json::Error) -> Self {
        Fail(StatusCode::BAD_REQUEST, e.to_string())
    }
}
fn bad(e: impl ToString) -> Fail {
    Fail(StatusCode::BAD_REQUEST, e.to_string())
}
fn missing(e: impl ToString) -> Fail {
    Fail(StatusCode::NOT_FOUND, e.to_string())
}
fn conflict(e: impl ToString) -> Fail {
    Fail(StatusCode::CONFLICT, e.to_string())
}

/// A layer that one download works on, until this is dropped.
struct Claim<'a>(&'a Native, &'a String);
impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.0.arriving.lock().unwrap().remove(self.1);
        self.0.arrived.notify_all();
    }
}

/// Runs a slow system call without holding up everything else.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    let began = std::time::Instant::now();
    let done = spawn_blocking(f).await?;
    if began.elapsed() > Duration::from_secs(1) {
        crate::platform::on_request(); // or what long work needed would stay until the next request
    }
    done
}

fn save(path: &Path, v: &impl Serialize) -> Res<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(v)?)?;
    Ok(std::fs::rename(tmp, path)?)
}

#[derive(Serialize, Deserialize, Clone)]
struct Image {
    /// The digest of its configuration, as docker shows it.
    id: String,
    config: Value,
    /// Names of the layer folders, first layer first.
    layers: Vec<String>,
    size: u64,
    tags: Vec<String>,
    digests: Vec<String>,
    /// When a container last started or ended with it, or when it arrived. At most an hour behind.
    #[serde(default = "now")]
    used: i64,
}

/// What is remembered about a container across restarts.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct Meta {
    name: String,
    created: i64,
    image: String,
    image_id: String,
    layers: Vec<String>,
    config: Value,
    host: Value,
    mounts: Vec<Value>,
    /// Protocol, address on this computer, port there, port in the container.
    ports: Vec<(String, String, u16, u16)>,
    running: bool,
    paused: bool,
    started: i64,
    finished: i64,
    exit_code: i64,
    error: String,
    /// The system ended it because it used too much memory.
    starved: bool,
    restarts: u64,
    /// Stopped on purpose, so a restart policy leaves it alone.
    stopped: bool,
    health: Value,
    address: (String, String, String, u64),
    /// Linux: the networks it belongs to, with its addresses there while it runs.
    nets: Map<String, Value>,
    pid: u32,
    /// Its folders were changed, so new volumes get the image's files at the next start.
    fill: bool,
    /// What it was before its image was updated.
    before: Option<Box<upgrade::Before>>,
}

#[derive(Clone, Copy, Default)]
struct Life {
    exits: u64,
    exit_code: i64,
    removed: bool,
}

struct Run {
    system: Arc<System>,
    process: Arc<Process>,
    helpers: Vec<AbortHandle>,
}

struct Container {
    id: String,
    dir: PathBuf,
    /// Shared with whoever reads it. A change only copies it while someone still does.
    meta: Mutex<Arc<Meta>>,
    run: Mutex<Option<Run>>,
    log: Log,
    life: watch::Sender<Life>,
    /// Held from the start until everything of a run is cleaned up.
    busy: Arc<tokio::sync::Mutex<()>>,
    /// Input for the main process. An empty message closes it. Exists before the start, because attach comes first.
    stdin: Mutex<(mpsc::Sender<Bytes>, Option<mpsc::Receiver<Bytes>>)>,
    gone: AtomicBool,
}

impl Container {
    fn new(id: String, dir: PathBuf, meta: Meta) -> Arc<Self> {
        let (tx, rx) = mpsc::channel(16);
        Arc::new(Container { log: Log::new(&dir), id, dir, meta: Mutex::new(Arc::new(meta)), run: Mutex::new(None), life: watch::Sender::default(), busy: Default::default(), stdin: Mutex::new((tx, Some(rx))), gone: AtomicBool::new(false) })
    }
    fn meta(&self) -> Arc<Meta> {
        self.meta.lock().unwrap().clone()
    }
    /// For what need not survive a restart of the engine.
    fn note(&self, f: impl FnOnce(&mut Meta)) {
        f(Arc::make_mut(&mut self.meta.lock().unwrap()));
    }
    fn change(&self, f: impl FnOnce(&mut Meta)) {
        let copy = {
            let mut m = self.meta.lock().unwrap();
            f(Arc::make_mut(&mut m));
            m.clone()
        };
        if !self.gone.load(SeqCst)
            && let Err(e) = save(&self.dir.join("container.json"), &copy)
        {
            eprintln!("saving container {}: {e}", copy.name);
        }
    }
    fn running(&self) -> bool {
        self.meta.lock().unwrap().running
    }
    /// Lets a start or an end that is under way finish. `busy` stays taken for as long as the container runs,
    /// so whoever stops or removes one that is just starting must not wait for that.
    async fn settled(&self) {
        while if self.running() { self.run.lock().unwrap().is_none() } else { self.busy.try_lock().is_err() } {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    /// Keeps a container that does not run from starting, until the answer is dropped. None: it runs.
    async fn at_rest(&self) -> Option<OwnedMutexGuard<()>> {
        loop {
            self.settled().await;
            if self.running() {
                return None;
            }
            if let Ok(busy) = self.busy.clone().try_lock_owned() {
                return Some(busy);
            }
        }
    }
    fn tty(&self) -> bool {
        self.meta.lock().unwrap().config["Tty"] == true
    }
    /// How long it gets to end by itself, in seconds.
    fn stop_time(&self) -> u64 {
        self.meta.lock().unwrap().config["StopTimeout"].as_u64().unwrap_or(10)
    }
    fn disk(&self) -> PathBuf {
        self.dir.join("disk")
    }
}

struct Exec {
    id: String,
    container: Arc<Container>,
    config: Value,
    state: Mutex<(bool, Option<i64>, u32)>,
    process: Mutex<Option<Arc<Process>>>,
}

pub struct Native {
    root: PathBuf,
    /// For files that are only needed while something is downloaded or sent.
    temp: PathBuf,
    containers: Mutex<Vec<Arc<Container>>>,
    images: Mutex<Vec<Arc<Image>>>,
    execs: Mutex<HashMap<String, Arc<Exec>>>,
    /// The latest events as text, which takes much less memory.
    past: Mutex<VecDeque<Box<[u8]>>>,
    events: broadcast::Sender<Arc<Value>>,
    /// Downloads share this. Whoever deletes layers, or makes some that nothing refers to yet, has it alone.
    pulling: tokio::sync::RwLock<()>,
    /// Layers that are being downloaded, so that two images with the same one do not both write it.
    arriving: Mutex<HashSet<String>>,
    arrived: Condvar,
    /// Set while the engine shuts down, so nothing is restarted.
    closing: AtomicBool,
    nets: net::Nets,
    devices: devices::Devices,
    cache: build::Cache,
    /// One snapshot at a time.
    snapping: tokio::sync::Mutex<()>,
}

fn new_id() -> Res<String> {
    Ok(format!("{}{}", platform::random_token()?, platform::random_token()?)[..64].to_owned())
}

impl Native {
    pub fn open(root: PathBuf, temp: Option<PathBuf>) -> Res<Arc<Self>> {
        if crate::guest::is_leaving() {
            return Err("the engine is stopping".into());
        }
        setup::prepare(&root)?;
        // Loading these first gives a readable error instead of a crash on the first call.
        for d in ["layers", "containers", "volumes", "downloads", "snapshots", "devices"] {
            std::fs::create_dir_all(root.join(d))?;
        }
        snapshots::tidy(&root);
        // A folder of our own in there, because what is left in it gets deleted.
        let temp = match temp {
            Some(t) => {
                let t = t.join("cr8-temp");
                std::fs::create_dir_all(&t).map_err(|e| format!("the folder for temporary files, {}: {e}", t.display()))?;
                std::fs::set_permissions(&t, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
                t
            }
            None => root.join("downloads"),
        };
        // What a crash in the middle of a download or build left behind.
        let work = std::fs::read_dir(root.join("layers/work")).into_iter().flatten();
        for f in std::fs::read_dir(root.join("downloads"))?.chain(std::fs::read_dir(&temp)?).chain(work).flatten() {
            let path = f.path();
            if path.is_dir() {
                layer::unmount(&path);
                layer::unmount(&path.join("disk"));
                let _ = layer::remove_tree(&path);
            } else {
                let _ = std::fs::remove_file(path);
            }
        }
        let read = |p: PathBuf| std::fs::read(p).ok();
        let images = match read(root.join("images.json")) {
            Some(b) => serde_json::from_slice(&b).map_err(|e| format!("images.json is damaged: {e}"))?,
            None => vec![],
        };
        let mut containers = Vec::new();
        for f in std::fs::read_dir(root.join("containers"))?.flatten() {
            let (dir, id) = (f.path(), f.file_name().to_string_lossy().into_owned());
            // Whatever a crash left behind is released before anything starts.
            layer::unmount(&dir.join("disk"));
            match read(dir.join("container.json")).and_then(|b| serde_json::from_slice::<Meta>(&b).ok()) {
                Some(mut meta) => {
                    if let Err(e) = upgrade::mend(&dir, &mut meta) {
                        eprintln!("an update of {} that was cut off: {e}", meta.name);
                    }
                    containers.push(Container::new(id, dir, meta));
                }
                None => {
                    let _ = layer::remove_tree(&dir.join("disk"));
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
        }
        containers.sort_by_key(|c| c.meta.lock().unwrap().created);
        let nets = net::Nets::open(&root)?;
        let n = Arc::new(Native { nets, devices: devices::Devices::open(&root), cache: build::Cache::open(&root), root, temp, containers: Mutex::new(containers), images: Mutex::new(images), execs: Default::default(), past: Default::default(), events: broadcast::channel(256).0, pulling: Default::default(), arriving: Default::default(), arrived: Default::default(), closing: AtomicBool::new(false), snapping: Default::default() });
        if n.root.join("images.json").exists() {
            n.forget_strays();
        }
        n.watch_devices();
        for c in n.list() {
            let was_running = c.running();
            if was_running {
                c.change(|m| (m.running, m.paused, m.finished, m.exit_code) = (false, false, now(), 255));
            }
            let m = c.meta();
            let again = match m.host["RestartPolicy"]["Name"].as_str() {
                Some("always") => true,
                Some("unless-stopped") => !m.stopped && m.started != 0,
                _ => false,
            };
            if again {
                let n = n.clone();
                tokio::spawn(async move {
                    if let Err(e) = n.start(&c).await {
                        eprintln!("starting {}: {}", m.name, e.1);
                    }
                });
            } else if was_running && m.host["AutoRemove"] == true {
                let n = n.clone();
                tokio::spawn(async move { drop(n.remove(&c, true).await) });
            }
        }
        Ok(n)
    }

    /// Stops every container before the engine ends. Those with a restart policy come back with it.
    pub async fn close(self: &Arc<Self>) {
        self.closing.store(true, SeqCst);
        let mut all = tokio::task::JoinSet::new();
        for c in self.list().into_iter().filter(|c| c.running()) {
            let n = self.clone();
            // As long as the container asks for, like a database that still has to write. systemd waits 90 seconds in all.
            all.spawn(async move { n.halt(&c, c.stop_time().min(60)).await });
        }
        while all.join_next().await.is_some() {}
        self.close_devices();
        self.nets.clear();
    }

    fn leave_networks(&self, id: &str) {
        self.nets.leave(id, None);
    }

    fn list(&self) -> Vec<Arc<Container>> {
        self.containers.lock().unwrap().clone()
    }

    /// Finds a container by name, id, or the unique start of an id.
    fn find(&self, key: &str) -> Api<Arc<Container>> {
        let (key, list) = (key.trim_start_matches('/'), self.list());
        if let Some(c) = list.iter().find(|c| c.id == key || c.meta.lock().unwrap().name == key) {
            return Ok(c.clone());
        }
        let mut hits = list.iter().filter(|c| !key.is_empty() && c.id.starts_with(key));
        match (hits.next(), hits.next()) {
            (Some(c), None) => Ok(c.clone()),
            (Some(_), Some(_)) => Err(bad(format!("several containers have ids that start with {key}"))),
            _ => Err(missing(format!("No such container: {key}"))),
        }
    }

    fn event(&self, kind: &str, action: &str, id: &str, attributes: Value) {
        let t = now();
        let mut e = json!({ "Type": kind, "Action": action, "Actor": { "ID": id, "Attributes": attributes }, "scope": "local", "time": t / 1_000_000_000, "timeNano": t });
        if kind == "container" {
            e["status"] = json!(action);
            e["id"] = json!(id);
            e["from"] = e["Actor"]["Attributes"]["image"].clone();
        }
        let text = e.to_string().into_bytes().into();
        let mut past = self.past.lock().unwrap();
        if past.len() >= 256 {
            past.pop_front();
        }
        past.push_back(text);
        let _ = self.events.send(Arc::new(e));
    }

    fn container_event(&self, c: &Container, action: &str, extra: Value) {
        let m = c.meta();
        let mut a = m.config["Labels"].as_object().cloned().unwrap_or_default();
        a.insert("image".into(), json!(m.image));
        a.insert("name".into(), json!(m.name));
        if let Value::Object(extra) = extra {
            a.extend(extra);
        }
        self.event("container", action, &c.id, a.into());
    }

    // ---- Images ----

    fn save_images(&self) -> Res<()> {
        save(&self.root.join("images.json"), &*self.images.lock().unwrap())
    }

    fn image(&self, key: &str) -> Api<Arc<Image>> {
        let images = self.images.lock().unwrap();
        let named = Ref::parse(key).ok().map(|r| r.full());
        let id = key.strip_prefix("sha256:").unwrap_or(key);
        let by_id = || images.iter().find(|i| id.len() >= 4 && i.id["sha256:".len()..].starts_with(id));
        let found = images.iter().find(|i| named.as_ref().is_some_and(|n| i.tags.contains(n) || i.digests.contains(n))).or_else(by_id);
        found.cloned().ok_or_else(|| missing(format!("No such image: {key}")))
    }

    /// Notes that an image is in use now. Written at most once an hour, because this happens with every start.
    fn touch_image(&self, id: &str) {
        let hour = 3600 * 1_000_000_000;
        let stale = self.images.lock().unwrap().iter_mut().find(|i| i.id == id && now() - i.used > hour).map(|i| Arc::make_mut(i).used = now()).is_some();
        if stale && let Err(e) = self.save_images() {
            eprintln!("saving the images: {e}");
        }
    }

    fn layer_dir(&self, chain: &str) -> PathBuf {
        self.root.join("layers").join(chain)
    }

    /// Nearest layer first, which is the order both systems want.
    fn layer_dirs(&self, layers: &[String]) -> Vec<PathBuf> {
        layers.iter().rev().map(|l| self.layer_dir(l)).collect()
    }

    /// Downloads an image. Everything reported to `say` is shown by the docker CLI and the window.
    async fn pull(self: &Arc<Self>, name: Ref, login: String, arch: Option<&'static str>, say: mpsc::Sender<Bytes>) -> Res<()> {
        let _shared = self.pulling.read().await;
        let n = self.clone();
        blocking(move || n.pull_now(&name, login, arch, &say)).await
    }

    fn pull_now(&self, name: &Ref, login: String, arch: Option<&'static str>, say: &mpsc::Sender<Bytes>) -> Res<()> {
        let tell = |v: Value| say.blocking_send(Bytes::from(format!("{v}\r\n"))).is_ok();
        tell(json!({ "status": format!("Pulling from {}", name.repo), "id": name.tag }));
        let mut reg = Registry::new(name, login);
        let (mut manifest, digest) = reg.manifest(&name.tag)?;
        let have = |chain: &String| self.root.join("layers").join(format!("{chain}.json")).exists();
        // One name can stand for images for several processors. Without a wish, ours is best, if there is one.
        let ours = manifest["manifests"].as_array().is_none_or(|l| l.iter().any(|m| m["platform"]["architecture"] == ARCH));
        let arch = arch.unwrap_or(if ours || !runs("amd64") { ARCH } else { "amd64" });
        let right = |i: &Image| manifest["manifests"].is_null() || i.config["architecture"] == arch;
        let same = |i: &&Arc<Image>| right(i) && i.digests.iter().any(|d| d.ends_with(&format!("@{digest}"))) && i.layers.iter().all(have);
        let known = self.images.lock().unwrap().iter().find(same).cloned();
        if let Some(i) = known {
            // The digest stands for everything below it, so there is nothing more to ask.
            return self.pulled(name, &digest, i, true, &tell);
        }
        if let Some(list) = manifest["manifests"].as_array() {
                let best = choose(list, arch)?;
            manifest = reg.manifest(&best)?.0;
        }
        let id = manifest["config"]["digest"].as_str().ok_or("this image has no configuration")?.to_owned();
        let config = reg.config(&id)?;
        if config["os"] != OS || !runs(config["architecture"].as_str().unwrap_or("")) {
            return Err(format!("{} is made for {} on {}, and this engine only runs images for {OS} on {ARCH}", name.full(), config["os"].as_str().unwrap_or("another system"), config["architecture"].as_str().unwrap_or("another processor")).into());
        }
        let layers = manifest["layers"].as_array().ok_or("this image has no layers")?.clone();
        let diffs: Vec<String> = config["rootfs"]["diff_ids"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(str::to_owned)).collect();
        if layers.is_empty() || layers.len() != diffs.len() || !diffs.iter().all(|d| is_checksum(d)) {
            return Err("the image's list of layers is not consistent".into());
        }
        let chains = chain_ids(&diffs);

        let short = |l: &Value| l["digest"].as_str().unwrap_or("").trim_start_matches("sha256:").get(..12).unwrap_or("").to_owned();
        let stop = AtomicBool::new(false);
        let complete = chains.iter().all(&have) && self.images.lock().unwrap().iter().any(|i| i.id == id);
        let download = |i: usize, f: &mut std::fs::File, more: &layer::Arriving| -> Res<()> {
            let (l, label) = (&layers[i], short(&layers[i]));
            let total = l["size"].as_u64().unwrap_or(0);
            let mut last = Instant::now();
            reg.clone().layer(l, f, |done| {
                more.came(done);
                if last.elapsed() < Duration::from_millis(100) && done != total {
                    return !stop.load(SeqCst);
                }
                last = Instant::now();
                tell(json!({ "status": "Downloading", "progressDetail": { "current": done, "total": total }, "progress": bar(done, total), "id": label })) && !stop.load(SeqCst)
            })?;
            tell(json!({ "status": "Download complete", "progressDetail": {}, "id": label }));
            Ok(())
        };
        let unpack = |i: usize, file: std::fs::File, more: &layer::Arriving| -> Res<u64> {
            let (label, dir) = (short(&layers[i]), self.layer_dir(&chains[i]));
            let total = layers[i]["size"].as_u64().unwrap_or(0);
            layer::remove_tree(&dir)?; // a half-finished one from an interrupted download
            let mut last = Instant::now();
            layer::import(file, Some(more), &dir, &self.layer_dirs(&chains[..i]), &diffs[i], |done| {
                // As long as it is downloading, that is what people want to see.
                if last.elapsed() < Duration::from_millis(100) || !more.over() {
                    return !stop.load(SeqCst);
                }
                last = Instant::now();
                tell(json!({ "status": "Extracting", "progressDetail": { "current": done, "total": total }, "progress": bar(done, total), "id": label })) && !stop.load(SeqCst)
            })
        };
        // A layer is unpacked while it is still arriving. It only counts once both are done and both checksums are right.
        let fetch = |i: usize| -> Res<()> {
            let (label, chain) = (short(&layers[i]), &chains[i]);
            let _mine = {
                let mut others = self.arriving.lock().unwrap();
                // Not too many at once either, for all images together.
                while others.contains(chain) || others.len() >= 8 {
                    if stop.load(SeqCst) || !tell(json!({ "status": "Waiting", "progressDetail": {}, "id": label })) {
                        return Err("cancelled".into());
                    }
                    others = self.arrived.wait_timeout(others, Duration::from_millis(500)).unwrap().0;
                }
                others.insert(chain.clone());
                Claim(self, chain)
            };
            if have(chain) {
                tell(json!({ "status": "Already exists", "progressDetail": {}, "id": label })); // came with another image meanwhile
                return Ok(());
            }
            let path = self.temp.join(chain);
            let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path)?;
            let (file, more) = (f.try_clone()?, layer::Arriving::default());
            let (came, size) = std::thread::scope(|s| {
                let unpacking = s.spawn(|| unpack(i, file, &more));
                let came = download(i, &mut f, &more);
                more.end(came.is_ok());
                (came, unpacking.join().unwrap_or_else(|_| Err("unpacking ended unexpectedly".into())))
            });
            let _ = std::fs::remove_file(path);
            let size = came.and(size).inspect_err(|_| drop(layer::remove_tree(&self.layer_dir(chain))))?;
            save(&self.root.join("layers").join(format!("{chain}.json")), &json!({ "size": size }))?;
            tell(json!({ "status": "Pull complete", "progressDetail": {}, "id": label }));
            Ok(())
        };
        let mut missing = vec![];
        for (i, chain) in chains.iter().enumerate() {
            if have(chain) {
                tell(json!({ "status": "Already exists", "progressDetail": {}, "id": short(&layers[i]) }));
            } else {
                missing.push(i);
            }
        }
        let (layers, next) = (&layers, AtomicUsize::new(0));
        let (tx, finished) = std::sync::mpsc::channel();
        let result = std::thread::scope(|scope| -> Res<()> {
            for _ in 0..missing.len().min(4) {
                let (next, missing, fetch, tx) = (&next, &missing, &fetch, tx.clone());
                scope.spawn(move || {
                    while let Some(&i) = missing.get(next.fetch_add(1, SeqCst)) {
                        let done = fetch(i); // layers do not depend on each other
                        if tx.send(done.map_err(|e| format!("layer {}: {e}", short(&layers[i])))).is_err() {
                            return;
                        }
                    }
                });
            }
            drop(tx);
            let work = || -> Res<()> {
                let mut left = missing.len();
                while let Ok(done) = finished.recv() {
                    done?;
                    left -= 1;
                }
                if left > 0 { Err("a download failed unexpectedly".into()) } else { Ok(()) }
            };
            let r = work();
            if r.is_err() {
                stop.store(true, SeqCst);
                next.store(usize::MAX / 2, SeqCst);
            }
            r
        });
        result?;

        let size = chains.iter().map(|c| self.layer_size(c)).sum();
        self.pulled(name, &digest, Arc::new(Image { id, config, layers: chains, size, tags: vec![], digests: vec![], used: now() }), complete, &tell)
    }

    /// Gives an image that is complete its name.
    fn pulled(&self, name: &Ref, digest: &str, image: Arc<Image>, complete: bool, tell: &dyn Fn(Value) -> bool) -> Res<()> {
        let by_digest = format!("{}@{digest}", name.name());
        {
            let mut images = self.images.lock().unwrap();
            let tag = (!name.tag.starts_with("sha256:")).then(|| name.full());
            for i in images.iter_mut() {
                Arc::make_mut(i).tags.retain(|t| Some(t) != tag.as_ref());
            }
            let at = images.iter().position(|i| i.id == image.id).unwrap_or(images.len());
            if at == images.len() {
                images.push(image);
            }
            let i = Arc::make_mut(&mut images[at]);
            i.tags.extend(tag);
            i.used = now();
            if !i.digests.contains(&by_digest) {
                i.digests.push(by_digest);
            }
        }
        self.save_images()?;
        self.event("image", "pull", &name.full(), json!({ "name": name.name() }));
        tell(json!({ "status": format!("Digest: {digest}") }));
        tell(json!({ "status": format!("Status: {} for {}", if complete { "Image is up to date" } else { "Downloaded newer image" }, name.full()) }));
        Ok(())
    }

    fn layer_size(&self, chain: &str) -> u64 {
        let raw = std::fs::read(self.root.join("layers").join(format!("{chain}.json"))).unwrap_or_default();
        serde_json::from_slice::<Value>(&raw).ok().and_then(|v| v["size"].as_u64()).unwrap_or(0)
    }

    /// Layers of images, and on Linux also those kept for the next build.
    fn layers_in_use(&self) -> HashSet<String> {
        #[allow(unused_mut)]
        let mut used: HashSet<String> = self.images.lock().unwrap().iter().flat_map(|i| i.layers.clone()).collect();
        used.extend(self.cached_layers());
        used
    }

    /// Deletes layers that belong to nothing: from a download that was cut off, or a deletion that was.
    fn forget_strays(&self) {
        let mut used = self.layers_in_use();
        for m in self.list().iter().map(|c| c.meta()) {
            used.extend(m.before.iter().flat_map(|b| &b.layers).chain(&m.layers).cloned());
        }
        for f in std::fs::read_dir(self.root.join("layers")).into_iter().flatten().flatten() {
            let (path, name) = (f.path(), f.file_name().to_string_lossy().into_owned());
            let chain = name.strip_suffix(".json").unwrap_or(&name);
            // Only what looks like one of ours: 64 hexadecimal digits.
            if chain.len() == 64 && chain.bytes().all(|b| b.is_ascii_hexdigit()) && !used.contains(chain) {
                let _ = if name == chain { layer::remove_tree(&path) } else { std::fs::remove_file(&path).map_err(Into::into) };
            }
        }
    }

    async fn remove_image(self: &Arc<Self>, key: &str, force: bool) -> Api<Vec<Value>> {
        let _one = self.pulling.write().await; // a download may be counting on these layers
        let image = self.image(key)?;
        let named = Ref::parse(key).ok().map(|r| r.full()).filter(|n| image.tags.contains(n) || image.digests.contains(n));
        let mut out = Vec::new();
        if let Some(n) = named.filter(|n| image.tags.iter().any(|t| t != n)) {
            // Other names still use it, so only this name goes.
            self.images.lock().unwrap().iter_mut().filter(|i| i.id == image.id).for_each(|i| Arc::make_mut(i).tags.retain(|t| *t != n));
            self.save_images()?;
            self.event("image", "untag", &image.id, json!({ "name": n }));
            return Ok(vec![json!({ "Untagged": n })]);
        }
        let short = &image.id["sha256:".len()..][..12];
        if let Some(c) = self.list().iter().find(|c| c.meta.lock().unwrap().needs(&image.id)) {
            if c.meta.lock().unwrap().image_id != image.id {
                return Err(conflict(format!("{} was updated and can go back to this image. When the update is good: cr8 upgrade --done {0}", c.meta().name)));
            }
            return Err(conflict(format!("conflict: unable to delete {key} (must be forced) - container {} is using its image {short}", &c.id[..12])));
        }
        if image.tags.len() > 1 && !force {
            return Err(conflict(format!("conflict: unable to delete {short} (must be forced) - image is referenced in multiple names")));
        }
        self.images.lock().unwrap().retain(|i| i.id != image.id);
        self.save_images()?;
        out.extend(image.tags.iter().chain(&image.digests).map(|t| json!({ "Untagged": t })));
        out.push(json!({ "Deleted": image.id }));
        let used = self.layers_in_use();
        for l in image.layers.iter().rev().filter(|l| !used.contains(*l)) {
            self.delete_layer(l).await?;
            out.push(json!({ "Deleted": format!("sha256:{l}") }));
        }
        self.event("image", "delete", &image.id, json!({ "name": image.tags.first() }));
        Ok(out)
    }

    async fn delete_layer(&self, l: &str) -> Res<()> {
        let (dir, note) = (self.layer_dir(l), self.root.join("layers").join(format!("{l}.json")));
        // The note goes first: without it a half-deleted layer is never used again.
        blocking(move || {
            std::fs::remove_file(note)?;
            layer::remove_tree(&dir)
        })
        .await
    }

    // ---- Volumes ----

    fn volume(&self, name: &str) -> Api<Value> {
        let dir = self.root.join("volumes").join(name);
        let raw = std::fs::read(dir.join("volume.json")).map_err(|_| missing(format!("get {name}: no such volume")))?;
        let v: Value = serde_json::from_slice(&raw)?;
        Ok(json!({ "Name": name, "Driver": "local", "Mountpoint": dir.join("_data"), "CreatedAt": v["CreatedAt"], "Labels": v["Labels"], "Options": null, "Scope": "local" }))
    }

    fn make_volume(&self, name: &str, labels: &Value) -> Api<Value> {
        if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) || !name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)) {
            return Err(bad(format!("{name:?} is not a valid volume name")));
        }
        if let Ok(v) = self.volume(name) {
            return Ok(v);
        }
        let dir = self.root.join("volumes").join(name);
        std::fs::create_dir_all(dir.join("_data"))?;
        save(&dir.join("volume.json"), &json!({ "CreatedAt": stamp(now()), "Labels": labels }))?;
        self.event("volume", "create", name, json!({ "driver": "local" }));
        self.volume(name)
    }

    fn volume_users(&self, name: &str) -> Vec<String> {
        self.list().iter().filter(|c| c.meta.lock().unwrap().mounts.iter().any(|m| m["Name"] == name)).map(|c| c.id.clone()).collect()
    }

    async fn remove_volume(&self, name: &str) -> Api<()> {
        self.volume(name)?;
        if let Some(user) = self.volume_users(name).first() {
            return Err(conflict(format!("remove {name}: volume is in use - [{user}]")));
        }
        // Out of the way first, so that nobody starts to use it. Deleting many files takes long, and others are waiting for this thread.
        let gone = self.root.join("downloads").join(new_id()?);
        std::fs::rename(self.root.join("volumes").join(name), &gone)?;
        self.event("volume", "destroy", name, json!({ "driver": "local" }));
        Ok(blocking(move || Ok(std::fs::remove_dir_all(gone)?)).await?)
    }

    // ---- Containers ----

    async fn create(self: &Arc<Self>, name: &str, body: Value) -> Api<Arc<Container>> {
        let key = body["Image"].as_str().unwrap_or("").to_owned();
        let image = self.image(&key)?;
        let config = merge(&body, &image.config["config"]);
        if arguments(&config).is_empty() {
            return Err(bad("no command specified"));
        }
        let mut host = body["HostConfig"].as_object().cloned().unwrap_or_default();
        host.entry("RestartPolicy").or_insert(json!({ "Name": "no", "MaximumRetryCount": 0 }));
        let host = Value::Object(host);
        let nets = {
            setup::check(&host)?;
            self.wanted_networks(&body)?
        };
        // One network, so the other names it was given are all there is to remember.
        let ports = if shares_network(&host) { vec![] } else { wanted_ports(&config, &host)? };

        let id = new_id()?;
        let name = name.trim_start_matches('/');
        let name = if name.is_empty() { self.free_name()? } else { name.to_owned() };
        self.check_name(&name)?;
        let mut mounts = self.make_mounts(&config, &host, &[])?;
        for from in strings(&host["VolumesFrom"]) {
            let (from, mode) = from.split_once(':').unwrap_or((&from, ""));
            for mut m in self.find(from)?.meta().mounts.clone() {
                if !mounts.iter().any(|o: &Value| o["Destination"] == m["Destination"]) {
                    m["RW"] = json!(m["RW"] == true && mode != "ro");
                    mounts.push(m);
                }
            }
        }
        let dir = self.root.join("containers").join(&id);
        std::fs::create_dir(&dir)?;
        let (disk, parents) = (dir.join("disk"), self.layer_dirs(&image.layers));
        if let Err(e) = blocking(move || os::create_writable(&disk, &parents)).await {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e.into());
        }
        let c = Container::new(id, dir, Meta { name: name.clone(), created: now(), image: key, image_id: image.id.clone(), layers: image.layers.clone(), config, host, mounts, ports, nets, ..Default::default() });
        {
            let mut all = self.containers.lock().unwrap();
            // Someone may have taken the name while the disk was made.
            if !all.iter().any(|o| o.meta.lock().unwrap().name == name) {
                all.push(c.clone());
            }
        }
        if !self.list().iter().any(|o| o.id == c.id) {
            let _ = os::remove_tree(&c.disk());
            let _ = std::fs::remove_dir_all(&c.dir);
            self.check_name(&name)?;
        }
        c.change(|_| {});
        self.touch_image(&c.meta().image_id);
        self.container_event(&c, "create", Value::Null);
        Ok(c)
    }

    /// Turns the folders and volumes that are wanted into real ones. `old`: what the container had before.
    fn make_mounts(&self, config: &Value, host: &Value, old: &[Value]) -> Api<Vec<Value>> {
        let mut mounts = Vec::new();
        for spec in wanted_mounts(config, host)? {
            // A volume without a name can only be told apart by its place, and its data must stay.
            let same = |m: &&Value| m["Destination"] == spec.target && spec.source.is_none() && m["Type"] == "volume";
            if let Some(m) = old.iter().find(same) {
                mounts.push(m.clone());
                continue;
            }
            mounts.push(match spec {
                Mount { source: None, target, .. } => {
                    let v = self.make_volume(&new_id()?, &json!({ "com.docker.volume.anonymous": "" }))?;
                    json!({ "Type": "volume", "Name": v["Name"], "Source": v["Mountpoint"], "Destination": target, "Driver": "local", "Mode": "", "RW": true, "Propagation": "" })
                }
                Mount { source: Some(s), target, read_only, mode, create, propagation } if s.contains(['\\', '/', ':']) => {
                    if create && Path::new(&s).is_absolute() && !Path::new(&s).exists() {
                        setup::make_folder(Path::new(&s))?;
                    }
                    if !Path::new(&s).is_absolute() || !Path::new(&s).exists() {
                        return Err(bad(format!("invalid mount config for type \"bind\": bind source path does not exist: {s}")));
                    }
                    json!({ "Type": "bind", "Source": s, "Destination": target, "Mode": mode, "RW": !read_only, "Propagation": propagation })
                }
                Mount { source: Some(s), target, read_only, mode, .. } => {
                    let v = self.make_volume(&s, &Value::Null)?;
                    json!({ "Type": "volume", "Name": s, "Source": v["Mountpoint"], "Destination": target, "Driver": "local", "Mode": mode, "RW": !read_only, "Propagation": "" })
                }
            });
        }
        Ok(mounts)
    }

    /// Changes a container's ports, folders, variables and labels, which Docker cannot. It keeps its id, name and
    /// everything saved inside. If it does not start any more, it gets its old settings back.
    async fn edit(self: &Arc<Self>, c: &Arc<Container>, v: &Value) -> Api<()> {
        c.settled().await;
        let old = c.meta();
        if old.host["AutoRemove"] == true && old.running {
            return Err(conflict("this container was started with --rm: changing it means stopping it, and then it would be deleted"));
        }
        let (mut config, mut host) = (old.config.clone(), old.host.clone());
        if v["Env"].is_array() {
            let image = self.image(&old.image_id).map(|i| i.config["config"]["Env"].clone()).unwrap_or_default();
            config["Env"] = merge(&json!({ "Env": v["Env"] }), &json!({ "Env": image }))["Env"].clone();
        }
        for (k, value) in v["Labels"].as_object().into_iter().flatten() {
            config["Labels"][k] = value.clone();
        }
        if v["RestartPolicy"].is_object() {
            host["RestartPolicy"] = v["RestartPolicy"].clone();
        }
        if let Some(ports) = v["PortBindings"].as_object() {
            host["PortBindings"] = v["PortBindings"].clone();
            host["PublishAllPorts"] = json!(false);
            for k in ports.keys() {
                config["ExposedPorts"][k] = json!({});
            }
        }
        if v["Binds"].is_array() {
            host["Binds"] = v["Binds"].clone();
            host["VolumesFrom"] = Value::Null; // these are in the list as well
            host["Mounts"] = json!(host["Mounts"].as_array().into_iter().flatten().filter(|m| m["Type"] == "tmpfs").collect::<Vec<_>>());
        }
        // Everything that can be wrong is found before the container is touched.
        let ports = if shares_network(&host) { vec![] } else { wanted_ports(&config, &host)? };
        let mounts = if v["Binds"].is_array() { self.make_mounts(&config, &host, &old.mounts)? } else { old.mounts.clone() };
        if old.running {
            c.change(|m| m.stopped = true);
            self.halt(c, c.stop_time()).await;
        }
        {
            let _busy = c.at_rest().await.ok_or_else(|| conflict("the container started meanwhile. Nothing was changed"))?;
            c.change(|m| (m.config, m.host, m.ports, m.mounts, m.fill) = (config, host, ports, mounts, true));
        }
        if old.running
            && let Err(Fail(status, e)) = self.start(c).await
            && status != StatusCode::NOT_MODIFIED
        {
            c.change(|m| (m.config, m.host, m.ports, m.mounts) = (old.config.clone(), old.host.clone(), old.ports.clone(), old.mounts.clone()));
            let back = self.start(c).await.map_or_else(|e| format!(", and it does not start with its old settings either: {}", e.1), |()| ". It runs with its old settings again".into());
            return Err(conflict(format!("not changed: {e}{back}")));
        }
        self.container_event(c, "update", Value::Null);
        Ok(())
    }

    fn check_name(&self, name: &str) -> Api<()> {
        let ok = name.len() > 1 && name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
        if !ok {
            return Err(bad(format!("Invalid container name ({name}), only [a-zA-Z0-9][a-zA-Z0-9_.-] are allowed")));
        }
        match self.list().iter().find(|c| c.meta.lock().unwrap().name == name) {
            Some(c) => Err(conflict(format!("Conflict. The container name \"/{name}\" is already in use by container \"{}\". You have to remove (or rename) that container to be able to reuse that name.", c.id))),
            None => Ok(()),
        }
    }

    fn free_name(&self) -> Res<String> {
        const FIRST: [&str; 16] = ["amber", "brave", "calm", "clever", "eager", "gentle", "golden", "happy", "kind", "lucky", "mellow", "nimble", "quiet", "rapid", "sunny", "witty"];
        const SECOND: [&str; 16] = ["badger", "beaver", "crane", "dolphin", "falcon", "fox", "heron", "lynx", "marten", "otter", "owl", "panda", "raven", "seal", "whale", "wren"];
        let id = new_id()?;
        let n = |i: usize| usize::from_str_radix(&id[i..i + 1], 16).unwrap_or(0);
        Ok(format!("{}_{}_{}", FIRST[n(0)], SECOND[n(1)], &id[2..5]))
    }

    async fn start(self: &Arc<Self>, c: &Arc<Container>) -> Api<()> {
        let Some(busy) = c.at_rest().await else { return Err(Fail(StatusCode::NOT_MODIFIED, String::new())) };
        if c.gone.load(SeqCst) {
            return Err(missing(format!("No such container: {}", c.id)));
        }
        let r = self.launch(c, busy).await;
        if let Err(e) = &r {
            c.change(|m| (m.running, m.error, m.exit_code, m.finished) = (false, e.to_string(), start_failure(&e.to_string()), now()));
            if c.meta().host["AutoRemove"] == true {
                // docker run --rm waits for this, also when the start failed.
                let _ = self.remove(c, false).await;
            }
        }
        Ok(r?)
    }

    async fn launch(self: &Arc<Self>, c: &Arc<Container>, busy: OwnedMutexGuard<()>) -> Res<()> {
        let t0 = Instant::now();
        let mut m = c.meta();
        let mut listeners = Vec::new();
        let mut packets = Vec::new();
        for (proto, ip, host, _) in &mut Arc::make_mut(&mut m).ports {
            if proto == "tcp" {
                // Without an address, Linux listens for both kinds of addresses, unless it has no IPv6.
                let both = if ip.is_empty() { tokio::net::TcpListener::bind(("::", *host)).await.ok() } else { None };
                let l = match both {
                    Some(l) => l,
                    None => tokio::net::TcpListener::bind((crate::first(ip, "0.0.0.0"), *host)).await.map_err(|e| {
                        let who = crate::names::blocked(*host).or_else(|| platform::port_blocked(*host)).unwrap_or_else(|| e.to_string());
                        format!("Bind for {}:{host} failed: port is already allocated. {who}", crate::first(ip, "0.0.0.0"))
                    })?,
                };
                *host = l.local_addr()?.port();
                listeners.push(l);
            }
            if proto == "udp" {
                let s = tokio::net::UdpSocket::bind((crate::first(ip, "0.0.0.0"), *host)).await.map_err(|e| format!("Bind for {}:{host}/udp failed: port is already allocated. {e}", crate::first(ip, "0.0.0.0")))?;
                *host = s.local_addr()?.port();
                packets.push(s);
            }
        }
        let (disk, parents, id, brief) = (c.disk(), self.layer_dirs(&m.layers), c.id.clone(), m.host["AutoRemove"] == true);
        // The disk and the network do not depend on each other, so they are prepared side by side.
        let (volume, address) = tokio::join!(
            blocking({
                let disk = disk.clone();
                move || os::mount(&disk, &parents, brief)
            }),
            blocking({
                {
                    let (n, c, m) = (self.clone(), c.clone(), m.clone());
                    move || n.join(&c, &m)
                }
            })
        );
        let undo = {
            let (n, disk, id) = (self.clone(), disk.clone(), id.clone());
            move || {
                os::unmount(&disk);
                n.leave_networks(&id);
            }
        };
        let ready = match (volume, address) {
            (Ok(v), Ok(a)) => (v, a),
            (Err(e), _) | (_, Err(e)) => {
                let _ = spawn_blocking(undo).await;
                return Err(e);
            }
        };
        #[allow(unused_mut)]
        let (volume, mut address) = ready;
        let prepared = t0.elapsed();
        let spec = main_process(&m.config, &m.host);
        let doc = self.system_config(c, &m, &volume, address.as_ref());
        let volumes = if m.started == 0 || m.fill { m.mounts.clone() } else { vec![] };
        let (n, c2, name) = (self.clone(), c.clone(), m.name.clone());
        let started = blocking(move || {
            setup::fill_volumes(&volumes, Path::new(&volume))?;
            let mut doc = doc?;
            doc.setup.gifts = n.first_gifts(&c2, &name);
            let system = System::start(&id, doc)?;
            let up = t0.elapsed();
            match system.run(&spec) {
                Ok((process, pipes)) => Ok((system, process, pipes, up)),
                Err(e) => {
                    system.end();
                    Err(e)
                }
            }
        })
        .await;
        let (system, process, pipes, up) = match started {
            Ok(s) => s,
            Err(e) => {
                let _ = spawn_blocking(undo).await;
                return Err(e);
            }
        };
        eprintln!("{}: disk and network {prepared:.0?}, isolation {:.0?}, process {:.0?}", m.name, up - prepared, t0.elapsed() - up);

        let (system, process) = (Arc::new(system), Arc::new(process));
        let mut helpers = Vec::new();
        if let Some(a) = &mut address {
            helpers.extend(self.answer_names(c, a)?);
            for (s, port) in packets.into_iter().zip(m.ports.iter().filter(|p| p.0 == "udp").map(|p| p.3)) {
                helpers.push(tokio::spawn(net::forward_udp(self.clone(), s, a.ip.clone(), port, a.answers)).abort_handle());
            }
        }
        if let Some(a) = &address {
            for (l, port) in listeners.into_iter().zip(m.ports.iter().filter(|p| p.0 == "tcp").map(|p| p.3)) {
                helpers.push(tokio::spawn(forward_port(l, net::Goal::new(self, a, port))).abort_handle());
            }
        }
        // Input: the queue was made before the start, and the next run needs a new one.
        let mut input = {
            let mut s = c.stdin.lock().unwrap();
            let rx = s.1.take();
            let (tx, next) = mpsc::channel(16);
            if rx.is_none() {
                s.0 = tx;
            }
            rx.unwrap_or(next)
        };
        if let Some(mut pipe) = pipes.stdin {
            let p = process.clone();
            helpers.push(
                tokio::spawn(async move {
                    while let Some(b) = input.recv().await {
                        if b.is_empty() || pipe.write_all(&b).await.is_err() {
                            break;
                        }
                    }
                    let _ = pipe.flush().await;
                    drop(pipe);
                    let _ = spawn_blocking(move || p.close_stdin()).await;
                })
                .abort_handle(),
            );
        }
        let output: Vec<_> = [(1, pipes.stdout), (2, pipes.stderr)]
            .into_iter()
            .filter_map(|(n, p)| Some((n, p?)))
            .map(|(n, p)| {
                let c = c.clone();
                tokio::spawn(read_all(p, None, move |b| {
                    let c = c.clone();
                    async move { c.log.write(n, &b).map_err(|e| eprintln!("writing a log: {e}")).is_ok() }
                }))
            })
            .collect();
        c.change(|n| {
            (n.running, n.paused, n.started, n.finished, n.exit_code, n.stopped) = (true, false, now(), 0, 0, false);
            n.error.clear();
            n.pid = process.id;
            n.ports = m.ports.clone();
            (n.starved, n.fill) = (false, false);
            n.nets.extend(address.map(|a| a.nets).unwrap_or_default());
            n.health = Value::Null;
        });
        *c.run.lock().unwrap() = Some(Run { system: system.clone(), process: process.clone(), helpers });
        self.catch_up(c);
        self.touch_image(&m.image_id);
        self.container_event(c, "start", Value::Null);
        if has_health(&m.config) {
            let h = tokio::spawn(self.clone().watch_health(c.clone(), system.clone(), m.config["Healthcheck"].clone())).abort_handle();
            if let Some(r) = c.run.lock().unwrap().as_mut() {
                r.helpers.push(h);
            }
        }
        tokio::spawn(self.clone().supervise(c.clone(), system, process, output, busy, undo));
        Ok(())
    }

    /// Waits for the main process, records the end, cleans up, and applies the restart policy.
    /// Boxed, because a restart from in here leads back here.
    fn supervise(self: Arc<Self>, c: Arc<Container>, system: Arc<System>, process: Arc<Process>, output: Vec<tokio::task::JoinHandle<()>>, busy: OwnedMutexGuard<()>, undo: impl FnOnce() + Send + 'static) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
        let code = process.ended().await;
        // The last output is usually already here. A child process can hold the pipe open, so do not wait forever.
        let drained = async {
            for o in output {
                let _ = o.await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), drained).await;
        if let Some(run) = c.run.lock().unwrap().take() {
            run.helpers.iter().for_each(AbortHandle::abort);
        }
        {
            let (tx, rx) = mpsc::channel(16);
            *c.stdin.lock().unwrap() = (tx, Some(rx));
        }
        let starved = system.out_of_memory();
        c.change(|m| {
            (m.running, m.paused, m.finished, m.exit_code, m.pid, m.starved) = (false, false, now(), code, 0, starved);
            for end in m.nets.values_mut() {
                (end["IPAddress"], end["Gateway"], end["IPPrefixLen"]) = (json!(""), json!(""), json!(0));
            }
        });
        self.touch_image(&c.meta().image_id);
        self.container_event(&c, "die", json!({ "exitCode": code.to_string() }));
        // Tell everyone who waits right away; the cleanup below is not their concern.
        c.life.send_modify(|l| (l.exits, l.exit_code) = (l.exits + 1, code));
        let _ = spawn_blocking(move || {
            system.end();
            drop(system);
            undo();
        })
        .await;
        drop(busy);

        let m = c.meta();
        if m.host["AutoRemove"] == true {
            let _ = self.remove(&c, false).await;
            return;
        }
        let max = m.host["RestartPolicy"]["MaximumRetryCount"].as_u64().unwrap_or(0);
        let again = match m.host["RestartPolicy"]["Name"].as_str() {
            Some("always" | "unless-stopped") => true,
            Some("on-failure") => code != 0 && (max == 0 || m.restarts < max),
            _ => false,
        };
        if !again || m.stopped || self.closing.load(SeqCst) {
            return;
        }
        // A container that ran for a while starts over with short waits.
        let quick = m.finished - m.started < 10_000_000_000;
        let tries = if quick { m.restarts } else { 0 };
        tokio::time::sleep(Duration::from_millis(100 << tries.min(9))).await;
        if c.running() || c.meta().stopped || c.gone.load(SeqCst) || self.closing.load(SeqCst) {
            return;
        }
        c.change(|m| m.restarts = tries + 1);
        if let Err(e) = self.start(&c).await {
            eprintln!("restarting {}: {}", m.name, e.1);
        }
        })
    }

    async fn stop(self: &Arc<Self>, c: &Arc<Container>, seconds: u64) -> Api<()> {
        c.change(|m| m.stopped = true); // also ends the wait before a restart
        c.settled().await;
        c.change(|m| m.stopped = true);
        if !c.running() {
            return Err(Fail(StatusCode::NOT_MODIFIED, String::new()));
        }
        self.halt(c, seconds).await;
        self.container_event(c, "stop", Value::Null);
        Ok(())
    }

    /// Ends a container: politely first, then for good. Returns once it is cleaned up.
    async fn halt(&self, c: &Arc<Container>, seconds: u64) {
        let Some((system, process)) = c.run.lock().unwrap().as_ref().map(|r| (r.system.clone(), r.process.clone())) else { return };
        let mut life = c.life.subscribe();
        let before = life.borrow().exits;
        if c.running() {
            let m = c.meta();
            if m.paused && seconds > 0 {
                let _ = system.pause(false); // a frozen process cannot react
            }
            let signal = m.config["StopSignal"].as_str().unwrap_or("").to_owned();
            let asked = seconds > 0 && spawn_blocking(move || process.ask_to_stop(&signal)).await.unwrap_or(false);
            let ended = asked && tokio::time::timeout(Duration::from_secs(seconds), life.wait_for(|l| l.exits > before)).await.is_ok();
            if !ended {
                let _ = spawn_blocking(move || system.end()).await;
                let _ = tokio::time::timeout(Duration::from_secs(30), life.wait_for(|l| l.exits > before)).await;
            }
        }
        drop(c.busy.lock().await);
    }

    async fn restart(self: &Arc<Self>, c: &Arc<Container>, seconds: u64) -> Api<()> {
        self.halt(c, seconds).await;
        match self.start(c).await {
            // A restart policy may have been faster.
            Ok(()) | Err(Fail(StatusCode::NOT_MODIFIED, _)) => {}
            Err(e) => return Err(e),
        }
        self.container_event(c, "restart", Value::Null);
        Ok(())
    }

    /// For a container that hangs: its program still runs, so no restart policy would ever notice.
    /// Boxed, because the start in here watches the container's health again.
    fn restart_unhealthy(self: Arc<Self>, c: Arc<Container>) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
        eprintln!("{} is unhealthy and is restarted", c.meta().name);
        self.halt(&c, c.stop_time()).await;
        // Someone may have stopped it in the meantime, and that counts.
        if c.meta().stopped || c.gone.load(SeqCst) || self.closing.load(SeqCst) {
            return;
        }
        c.change(|m| m.restarts += 1);
        if let Err(Fail(status, e)) = self.restart(&c, 0).await
            && status != StatusCode::NOT_FOUND
        {
            eprintln!("restarting {}: {e}", c.meta().name);
        }
        })
    }

    async fn remove(self: &Arc<Self>, c: &Arc<Container>, force: bool) -> Api<()> {
        c.settled().await;
        if c.running() {
            if !force {
                return Err(conflict(format!("cannot remove container \"{}\": container is running: stop the container before removing or force remove", c.meta().name)));
            }
            c.change(|m| m.stopped = true);
            self.halt(c, 0).await;
        }
        let _busy = c.busy.lock().await;
        if c.gone.swap(true, SeqCst) {
            return Ok(());
        }
        let (disk, dir) = (c.disk(), c.dir.clone());
        // Deleted first on disk, so a crash halfway cannot bring back half a container.
        let result = blocking(move || {
            std::fs::remove_file(dir.join("container.json"))?;
            os::remove_tree(&disk)?;
            std::fs::remove_dir_all(dir).map_err(Into::into)
        })
        .await;
        self.containers.lock().unwrap().retain(|o| o.id != c.id);
        self.execs.lock().unwrap().retain(|_, e| e.container.id != c.id);
        self.container_event(c, "destroy", Value::Null);
        c.life.send_modify(|l| l.removed = true);
        Ok(result?)
    }

    async fn watch_health(self: Arc<Self>, c: Arc<Container>, system: Arc<System>, h: Value) {
        let nanos = |k: &str, default: u64| Duration::from_nanos(h[k].as_u64().filter(|n| *n > 0).unwrap_or(default));
        const SECOND: u64 = 1_000_000_000;
        let (interval, timeout) = (nanos("Interval", 30 * SECOND), nanos("Timeout", 30 * SECOND));
        let (grace, first) = (nanos("StartPeriod", 0), nanos("StartInterval", 5 * SECOND));
        let retries = h["Retries"].as_u64().filter(|n| *n > 0).unwrap_or(3);
        let command = health_command(&h, &c.meta().config);
        // Until it is healthy for the first time, others may wait for it. So it is asked often, however long it takes, but
        // that does not make it unhealthy any earlier: then a failure only counts once per interval.
        let (mut pause, mut counted) = (Duration::from_millis(100), Instant::now() + grace);
        let (mut failures, mut healthy, mut history) = (0u64, false, VecDeque::new());
        c.note(|m| m.health = json!({ "Status": "starting", "FailingStreak": 0, "Log": [] }));
        loop {
            let starting = !healthy && failures < retries;
            tokio::time::sleep(if starting { pause.min(interval) } else { interval }).await;
            let meta = c.meta();
            if meta.paused {
                continue;
            }
            let start = now();
            let asked = Instant::now();
            // On its own: this task ends together with the container, but the process must be collected.
            let (code, text) = tokio::spawn(probe(system.clone(), meta.clone(), command.clone(), timeout)).await.unwrap_or((-1, String::new()));
            pause = (asked.elapsed() * 4).max(Duration::from_millis(100)).min(first); // a check that is much work gets more rest
            history.push_back(json!({ "Start": stamp(start), "End": stamp(now()), "ExitCode": code, "Output": text }));
            if history.len() > 5 {
                history.pop_front();
            }
            let old = meta.health["Status"].as_str().unwrap_or("").to_owned();
            if code == 0 {
                (failures, healthy) = (0, true);
            } else if !starting || counted.elapsed() >= interval {
                failures += 1;
                counted = Instant::now();
            }
            let status = if code == 0 { "healthy" } else if failures >= retries { "unhealthy" } else { old.as_str() };
            c.note(|m| m.health = json!({ "Status": status, "FailingStreak": failures, "Log": history }));
            if status != old {
                self.container_event(&c, &format!("health_status: {status}"), Value::Null);
                if status == "unhealthy" && wants_restart(&meta) {
                    // On its own, because this task ends together with the container.
                    tokio::spawn(self.clone().restart_unhealthy(c.clone()));
                }
            }
        }
    }

}

/// Runs a container's health check once. Returns its exit code and what it said.
async fn probe(system: Arc<System>, meta: Arc<Meta>, command: run::Line, timeout: Duration) -> (i64, String) {
    let spec = Spec { command_line: command, tty: false, stdin: false, ..main_process(&meta.config, &Value::Null) };
    let (process, pipes) = match blocking(move || system.run(&spec)).await {
        Ok(p) => p,
        Err(e) => return (-1, e.to_string()),
    };
    let text = Arc::new(Mutex::new(Vec::new()));
    for p in [pipes.stdout, pipes.stderr].into_iter().flatten() {
        let text = text.clone();
        tokio::spawn(read_all(p, None, move |b| {
            let mut t = text.lock().unwrap();
            let room = 4096 - t.len();
            t.extend_from_slice(&b[..b.len().min(room)]);
            std::future::ready(true)
        }));
    }
    let end = process.ended();
    tokio::pin!(end);
    match tokio::time::timeout(timeout, &mut end).await {
        Ok(code) => {
            tokio::time::sleep(Duration::from_millis(20)).await;
            (code, String::from_utf8_lossy(&text.lock().unwrap()).into_owned())
        }
        Err(_) => {
            process.kill();
            let _ = tokio::time::timeout(Duration::from_secs(30), end).await;
            (-1, format!("Health check exceeded timeout ({timeout:?})"))
        }
    }
}

/// Lends out one large buffer, for whoever needs it only until the next wait. One for each connection would add up.
fn with_buffer<T>(f: impl FnOnce(&mut [u8]) -> T) -> T {
    thread_local!(static BUFFER: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; 64 << 10]));
    BUFFER.with_borrow_mut(|b| f(b))
}

/// Reads a pipe to its end. `stream`: put Docker's framing in front of every piece. `take` returns false to stop early.
async fn read_all<F: Future<Output = bool>>(mut pipe: impl AsyncRead + Unpin, stream: Option<u8>, mut take: impl FnMut(Bytes) -> F) {
    use std::{pin::Pin, task::Poll};
    loop {
        let piece = std::future::poll_fn(|cx| with_buffer(|b| {
            let mut buf = tokio::io::ReadBuf::new(b);
            Pin::new(&mut pipe).poll_read(cx, &mut buf).map(|r| match r {
                Ok(()) if !buf.filled().is_empty() => Some(Bytes::from([stream.map(|s| api::head(s, buf.filled().len())).as_ref().map_or(&[][..], |h| h), buf.filled()].concat())),
                _ => None,
            })
        }) as Poll<Option<Bytes>>).await;
        let Some(piece) = piece else { return };
        if !take(piece).await {
            return;
        }
    }
}

/// Listens on this computer and passes connections to the container. Done here and not by the system's address
/// translation: that goes around the firewall.
async fn forward_port(listener: tokio::net::TcpListener, to: net::Goal) {
    let port = listener.local_addr().map_or(0, |a| a.port());
    let mut open = tokio::task::JoinSet::new(); // dropped with this task, which ends the connections
    loop {
        tokio::select! {
            r = listener.accept() => match r {
                Ok((a, visitor)) => {
                    let to = to.clone();
                    open.spawn(async move {
                        if let Some(a) = crate::detour::lead(a, visitor, port).await {
                            to.serve(a, visitor).await;
                        }
                    });
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            Some(_) = open.join_next() => {}
        }
    }
}

fn bar(done: u64, total: u64) -> String {
    let filled = (done.min(total) * 50).checked_div(total).unwrap_or(0) as usize;
    format!("[{}>{}] {:.1}MB/{:.1}MB", "=".repeat(filled), " ".repeat(50 - filled), done as f64 / 1e6, total as f64 / 1e6)
}

/// These become folder names, so nothing but a real checksum may pass.
fn is_checksum(d: &str) -> bool {
    d.strip_prefix("sha256:").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The names layer folders get: each one depends on everything below it, so equal layers are stored once.
fn chain_ids(diffs: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in diffs {
        out.push(match out.last() {
            None => d.trim_start_matches("sha256:").to_owned(),
            Some(below) => hex(&Sha256::digest(format!("sha256:{below} {d}"))),
        });
    }
    out
}

const OS: &str = "linux";
const ARCH: &str = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };

/// Whether programs for this processor run here. On a Mac, Apple's Rosetta translates those for Intel.
fn runs(arch: &str) -> bool {
    arch == ARCH || arch == "amd64" && Path::new("/run/rosetta").exists()
}

/// Reads "linux/amd64" and friends, as in --platform. None: whatever fits.
fn wanted_arch(platform: &str) -> Api<Option<&'static str>> {
    let mut parts = platform.split('/');
    let (os, arch) = match (parts.next().unwrap_or(""), parts.next()) {
        ("", _) => return Ok(None),
        (os, None) if os == OS => return Ok(None),
        (arch, None) => (OS, arch),
        (os, Some(arch)) => (os, arch),
    };
    let arch = match arch {
        "amd64" | "x86_64" | "x86-64" => "amd64",
        "arm64" | "aarch64" => "arm64",
        _ => "",
    };
    if os == OS && runs(arch) { Ok(Some(arch)) } else { Err(bad(format!("this engine runs images for {OS}/{ARCH} only, not {platform}"))) }
}

#[cfg(test)]
const ANY: &str = "amd64";

/// Picks the image for this kind of processor.
fn choose(list: &[Value], arch: &str) -> Res<String> {
    let best = list.iter().find(|m| m["platform"]["os"] == OS && m["platform"]["architecture"] == arch);
    let offered = || list.iter().filter_map(|m| Some(format!("{}/{}", m["platform"]["os"].as_str()?, m["platform"]["architecture"].as_str()?))).filter(|p| !p.contains("unknown")).collect::<Vec<_>>().join(", ");
    Ok(best.and_then(|m| m["digest"].as_str()).ok_or_else(|| format!("no matching manifest for {OS}/{arch}: this image is only made for {}", offered()))?.to_owned())
}

/// The exit code docker reports for a container that could not start.
fn start_failure(e: &str) -> i64 {
    match e {
        _ if e.contains("not found in $PATH") || e.contains("no such file or directory") => 127,
        _ if e.contains("permission denied") => 126,
        _ => 128,
    }
}

/// Combines what the user asked for with the image's defaults, following Docker's rules.
fn merge(body: &Value, image: &Value) -> Value {
    let mut c: Map<String, Value> = body.as_object().cloned().unwrap_or_default();
    c.remove("HostConfig");
    c.remove("NetworkingConfig");
    let empty = |v: Option<&Value>| match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        Some(Value::Object(o)) => o.is_empty(),
        _ => false,
    };
    // Choosing an entrypoint also drops the image's default arguments.
    if empty(c.get("Entrypoint")) {
        if empty(c.get("Cmd")) {
            c.insert("Cmd".into(), image["Cmd"].clone());
            c.insert("ArgsEscaped".into(), image["ArgsEscaped"].clone());
        }
        c.insert("Entrypoint".into(), image["Entrypoint"].clone());
    }
    for k in ["WorkingDir", "User", "Shell", "StopSignal", "StopTimeout"] {
        if empty(c.get(k)) {
            c.insert(k.into(), image[k].clone());
        }
    }
    let mut health = image["Healthcheck"].as_object().cloned().unwrap_or_default();
    for (k, v) in c.get("Healthcheck").and_then(Value::as_object).into_iter().flatten() {
        if !empty(Some(v)) && *v != 0 {
            health.insert(k.clone(), v.clone());
        }
    }
    c.insert("Healthcheck".into(), if health.is_empty() { Value::Null } else { health.into() });
    let key = |e: &Value| {
        let k = e.as_str().unwrap_or("").split('=').next().unwrap_or("");
        k.to_owned()
    };
    let mut env = c.get("Env").and_then(Value::as_array).cloned().unwrap_or_default();
    let set: HashSet<String> = env.iter().map(key).collect();
    env.extend(image["Env"].as_array().into_iter().flatten().filter(|e| !set.contains(&key(e))).cloned());
    c.insert("Env".into(), env.into());
    for k in ["Labels", "ExposedPorts", "Volumes"] {
        let mut all = image[k].as_object().cloned().unwrap_or_default();
        all.extend(c.get(k).and_then(Value::as_object).cloned().unwrap_or_default());
        c.insert(k.into(), all.into());
    }
    c.into()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn arguments(config: &Value) -> Vec<String> {
    // --entrypoint "" arrives as one empty word, and means: none, not even the image's.
    let first = strings(&config["Entrypoint"]);
    [if first == [""] { vec![] } else { first }, strings(&config["Cmd"])].concat()
}

/// Quotes one argument so that Windows programs read it back unchanged.
fn quote(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.into();
    }
    let (mut out, mut slashes) = (String::from("\""), 0);
    for ch in a.chars() {
        match ch {
            '\\' => slashes += 1,
            '"' => {
                out += &"\\".repeat(slashes + 1);
                slashes = 0;
            }
            _ => slashes = 0,
        }
        out.push(ch);
    }
    out + &"\\".repeat(slashes) + "\""
}

fn command_line(args: &[String]) -> String {
    args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
}

fn main_process(config: &Value, host: &Value) -> Spec {
    let args = arguments(config);
    let env: Map<String, Value> = strings(&config["Env"]).iter().filter_map(|e| e.split_once('=')).map(|(k, v)| (k.to_owned(), json!(v))).collect();
    let size = |i: usize, default| host["ConsoleSize"][i].as_u64().filter(|n| *n > 0).unwrap_or(default);
    Spec {
        command_line: run::line(&args, config["ArgsEscaped"] == true),
        user: config["User"].as_str().unwrap_or("").into(),
        dir: slashes(config["WorkingDir"].as_str().filter(|d| !d.is_empty()).unwrap_or("/")),
        env: env.into(),
        tty: config["Tty"] == true,
        stdin: config["OpenStdin"] == true,
        size: (size(0, 30), size(1, 120)),
    }
}

/// `--label cr8.restart-unhealthy=true`, or the label the well-known autoheal container looks for.
fn wants_restart(m: &Meta) -> bool {
    ["cr8.restart-unhealthy", "autoheal"].iter().any(|l| m.config["Labels"][l] == "true") && m.host["AutoRemove"] != true
}

/// Without a network of its own there is nothing to publish.
fn shares_network(host: &Value) -> bool {
    host["NetworkMode"].as_str().is_some_and(|m| m == "host" || m == "none" || m.starts_with("container:"))
}

fn has_health(config: &Value) -> bool {
    config["Healthcheck"]["Test"][0].as_str().is_some_and(|t| t != "NONE")
}

fn health_command(h: &Value, config: &Value) -> run::Line {
    let test = strings(&h["Test"]);
    if test[0] == "CMD-SHELL" {
        let mut shell = strings(&config["Shell"]);
        if shell.is_empty() {
            shell = vec!["/bin/sh", "-c"].into_iter().map(String::from).collect();
        }
        shell.push(test[1..].join(" "));
        return run::line(&shell, true);
    }
    run::line(&test[1..], false)
}

/// Paths inside a container the way its system writes them.
fn slashes(path: &str) -> String {
    path.to_owned()
}

fn wanted_ports(config: &Value, host: &Value) -> Api<Vec<(String, String, u16, u16)>> {
    let mut out = Vec::new();
    let split = |k: &str| -> Api<(String, u16)> {
        let (port, proto) = k.split_once('/').unwrap_or((k, "tcp"));
        if proto != "tcp" && proto != "udp" {
            return Err(bad(format!("the port type {proto} is not supported")));
        }
        Ok((proto.into(), port.parse().map_err(|_| bad(format!("invalid port {k}")))?))
    };
    for (k, list) in host["PortBindings"].as_object().into_iter().flatten() {
        let (proto, inside) = split(k)?;
        for b in list.as_array().into_iter().flatten() {
            let ip = b["HostIp"].as_str().unwrap_or("");
            if !ip.is_empty() && ip.parse::<std::net::IpAddr>().is_err() {
                return Err(bad(format!("invalid address {ip}")));
            }
            let outside = match b["HostPort"].as_str().unwrap_or("") {
                "" => 0,
                p => p.parse().map_err(|_| bad(format!("invalid port {p}")))?,
            };
            out.push((proto.clone(), ip.to_owned(), outside, inside));
        }
    }
    if host["PublishAllPorts"] == true {
        for k in config["ExposedPorts"].as_object().into_iter().flatten().map(|(k, _)| k) {
            let (proto, inside) = split(k)?;
            if !out.iter().any(|p| p.3 == inside && p.0 == proto) {
                out.push((proto, String::new(), 0, inside));
            }
        }
    }
    Ok(out)
}

#[derive(Debug, PartialEq, Default)]
struct Mount {
    /// A folder, a volume name, or none for a new unnamed volume.
    source: Option<String>,
    target: String,
    read_only: bool,
    /// The options as they were written.
    mode: String,
    /// Make the folder on this computer if it is missing, which docker only does for the short form.
    create: bool,
    propagation: String,
}

/// Reads "/site:/app:ro" and friends.
fn bind(spec: &str) -> Api<Mount> {
    let parts: Vec<String> = spec.split(':').map(String::from).collect();
    let mode = parts.get(2).cloned().unwrap_or_default();
    let read_only = mode.split(',').any(|o| o == "ro");
    let propagation = mode.split(',').find(|o| ["shared", "slave", "private"].iter().any(|p| o.ends_with(p))).unwrap_or("").to_owned();
    match &parts[..] {
        [source, target] | [source, target, _] if !source.is_empty() && !target.is_empty() => Ok(Mount { source: Some(source.clone()), target: slashes(target), read_only, mode, create: true, propagation }),
        _ => Err(bad(format!("invalid volume specification: '{spec}'"))),
    }
}

fn wanted_mounts(config: &Value, host: &Value) -> Api<Vec<Mount>> {
    let mut out: Vec<Mount> = strings(&host["Binds"]).iter().map(|b| bind(b)).collect::<Api<_>>()?;
    for m in host["Mounts"].as_array().into_iter().flatten() {
        let (kind, source) = (m["Type"].as_str().unwrap_or(""), m["Source"].as_str().unwrap_or(""));
        if kind == "tmpfs" {
            continue; // has no source, so it is set up at the start
        }
        if kind != "bind" && kind != "volume" || m["VolumeOptions"]["Subpath"].as_str().is_some_and(|s| !s.is_empty()) {
            return Err(bad(format!("mounts of type {kind} are not supported")));
        }
        let source = if kind == "bind" { std::path::absolute(source)?.to_string_lossy().into_owned() } else { source.to_owned() };
        out.push(Mount { source: Some(source).filter(|s| !s.is_empty()), target: slashes(m["Target"].as_str().unwrap_or("")), read_only: m["ReadOnly"] == true, mode: if m["VolumeOptions"]["NoCopy"] == true { "nocopy".into() } else { String::new() }, create: m["BindOptions"]["CreateMountpoint"] == true, propagation: m["BindOptions"]["Propagation"].as_str().unwrap_or("").into() });
    }
    for t in config["Volumes"].as_object().into_iter().flatten().map(|(k, _)| slashes(k)) {
        if !out.iter().any(|m| m.target.trim_end_matches('/') == t.trim_end_matches('/')) {
            out.push(Mount { target: t, ..Default::default() });
        }
    }
    if let Some(m) = out.iter().find(|m| !Path::new(&m.target).is_absolute()) {
        return Err(bad(format!("invalid mount path: '{}' must be absolute, like {}", m.target, slashes("/data"))));
    }
    Ok(out)
}

#[cfg(test)]
#[path = "../../../shared/engine_tests.rs"]
mod engine_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(command_line(&["cmd", "/C", r"type C:\hello.txt"].map(String::from)), r#"cmd /C "type C:\hello.txt""#);
        assert_eq!(quote(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote(r"C:\my dir\"), r#""C:\my dir\\""#);
        assert_eq!(quote(""), r#""""#);
    }

    #[test]
    fn linux_rules() {
        let image = json!({ "Env": ["PATH=x", "A=1"], "StopSignal": "SIGQUIT", "Healthcheck": { "Test": ["CMD-SHELL", "test -f /a b"] } });
        let c = merge(&json!({ "Cmd": ["x"], "Env": ["a=2", "PATH=y"] }), &image);
        assert_eq!((&c["Env"], &c["StopSignal"]), (&json!(["a=2", "PATH=y", "A=1"]), &json!("SIGQUIT")));
        assert_eq!(health_command(&c["Healthcheck"], &c), ["/bin/sh", "-c", "test -f /a b"]);
        let m = |s: &str| bind(s).map(|m| format!("{} > {} {} {}", m.source.unwrap(), m.target, m.read_only, m.propagation)).unwrap_or("bad".into());
        assert_eq!(m("/site:/app"), "/site > /app false ");
        assert_eq!(m("a:/x/y:ro,rslave"), "a > /x/y true rslave");
        assert_eq!(m("a"), "bad");
        assert!(wanted_mounts(&Value::Null, &json!({ "Binds": ["a:b"] })).is_err());
        let list = [("windows", "amd64", "w"), ("linux", "arm64", "a"), ("unknown", "unknown", "u"), ("linux", "amd64", "x")].map(|(os, arch, d)| json!({ "digest": d, "platform": { "os": os, "architecture": arch } }));
        assert_eq!(choose(&list, "amd64").unwrap(), "x");
        assert_eq!(choose(&list[..3], "amd64").unwrap_err().to_string(), "no matching manifest for linux/amd64: this image is only made for windows/amd64, linux/arm64");
    }

    #[test]
    fn shared_layers_get_the_same_name() {
        // The second value is the well-known formula: sha256("sha256:<below> sha256:<this>").
        let c = chain_ids(&["sha256:aa".into(), "sha256:bb".into()]);
        assert_eq!(c[0], "aa");
        assert_eq!(c[1], hex(&Sha256::digest("sha256:aa sha256:bb")));
    }
}
