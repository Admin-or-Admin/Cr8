//! BetterDocker's own engine. No virtual machine and no Docker code: images come straight from the registry,
//! and the system itself isolates the processes. Windows runs Windows containers, Linux runs Linux containers.
//! `api.rs` answers in the Docker Engine format, so docker, compose and the window all work with it.
//! What differs between the systems has the same names on both: `run`, `layer`, `net` and `web`.
mod api;
#[cfg_attr(target_os = "linux", path = "linux/layer.rs")]
mod layer;
mod log;
#[cfg_attr(target_os = "linux", path = "linux/net.rs")]
mod net;
mod registry;
#[cfg_attr(windows, path = "hcs.rs")]
#[cfg_attr(target_os = "linux", path = "linux/run.rs")]
mod run;
#[cfg_attr(target_os = "linux", path = "linux/web.rs")]
mod web;

#[cfg(target_os = "linux")]
#[path = "linux/build.rs"]
mod build;
#[cfg(target_os = "linux")]
#[path = "linux/child.rs"]
mod child;
#[cfg(target_os = "linux")]
#[path = "linux/images.rs"]
mod images;
#[cfg(target_os = "linux")]
#[path = "linux/netlink.rs"]
mod netlink;
#[cfg(target_os = "linux")]
#[path = "linux/setup.rs"]
mod setup;
#[cfg(target_os = "linux")]
#[path = "linux/sys.rs"]
mod sys;

#[cfg(windows)]
pub use net::remove_network;
#[cfg(target_os = "linux")]
pub use run::container_main;
#[cfg(target_os = "linux")]
pub use web::fetch_main;

use crate::{Res, platform};
use hyper::{StatusCode, body::Bytes};
use log::Log;
use registry::{Ref, Registry, hex};
use run::{Process, Spec, System};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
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

/// Runs a slow system call without holding up everything else.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    spawn_blocking(f).await?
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
    /// Where its file system is.
    #[cfg(windows)]
    volume: String,
}

struct Container {
    id: String,
    dir: PathBuf,
    meta: Mutex<Meta>,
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
        Arc::new(Container { log: Log::new(&dir), id, dir, meta: Mutex::new(meta), run: Mutex::new(None), life: watch::Sender::default(), busy: Default::default(), stdin: Mutex::new((tx, Some(rx))), gone: AtomicBool::new(false) })
    }
    fn meta(&self) -> Meta {
        self.meta.lock().unwrap().clone()
    }
    fn change(&self, f: impl FnOnce(&mut Meta)) {
        let copy = {
            let mut m = self.meta.lock().unwrap();
            f(&mut m);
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
    containers: Mutex<Vec<Arc<Container>>>,
    images: Mutex<Vec<Image>>,
    execs: Mutex<HashMap<String, Arc<Exec>>>,
    past: Mutex<VecDeque<Value>>,
    events: broadcast::Sender<Value>,
    pulling: tokio::sync::Mutex<()>,
    /// Set while the engine shuts down, so nothing is restarted.
    closing: AtomicBool,
    #[cfg(target_os = "linux")]
    nets: net::Nets,
    #[cfg(target_os = "linux")]
    cache: build::Cache,
}

fn new_id() -> Res<String> {
    Ok(format!("{}{}", platform::random_token()?, platform::random_token()?)[..64].to_owned())
}

impl Native {
    pub fn open(root: PathBuf) -> Res<Arc<Self>> {
        #[cfg(target_os = "linux")]
        setup::prepare(&root)?;
        // Loading these first gives a readable error instead of a crash on the first call.
        #[cfg(windows)]
        for dll in ["vmcompute.dll", "computecore.dll", "computenetwork.dll"] {
            if !platform::system_library_exists(dll) {
                return Err("Windows' container support is off. Run bd install, then restart Windows.".into());
            }
        }
        #[cfg(windows)]
        layer::enable_privileges()?;
        for d in ["layers", "containers", "volumes", "downloads"] {
            std::fs::create_dir_all(root.join(d))?;
        }
        for f in std::fs::read_dir(root.join("downloads"))?.flatten() {
            let _ = std::fs::remove_file(f.path());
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
            #[cfg(windows)]
            net::disconnect(&id);
            match read(dir.join("container.json")).and_then(|b| serde_json::from_slice::<Meta>(&b).ok()) {
                Some(meta) => containers.push(Container::new(id, dir, meta)),
                None => {
                    let _ = layer::remove_tree(&dir.join("disk"));
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
        }
        containers.sort_by_key(|c| c.meta.lock().unwrap().created);
        #[cfg(target_os = "linux")]
        let nets = net::Nets::open(&root)?;
        let n = Arc::new(Native { #[cfg(target_os = "linux")] nets, #[cfg(target_os = "linux")] cache: build::Cache::open(&root), root, containers: Mutex::new(containers), images: Mutex::new(images), execs: Default::default(), past: Default::default(), events: broadcast::channel(256).0, pulling: Default::default(), closing: AtomicBool::new(false) });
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
            all.spawn(async move { n.halt(&c, 10).await });
        }
        while all.join_next().await.is_some() {}
        #[cfg(target_os = "linux")]
        self.nets.clear();
    }

    #[cfg(windows)]
    fn leave_networks(&self, id: &str) {
        net::disconnect(id);
    }

    /// The hosts lines for a container: itself and all that run, those of its own compose project first.
    #[cfg(windows)]
    fn names_for(&self, c: &Container) -> String {
        let project = |m: &Meta| m.config["Labels"]["com.docker.compose.project"].clone();
        let (mine, mut seen, mut out) = (project(&c.meta()), HashSet::new(), String::new());
        let mut all: Vec<_> = self.list().iter().filter(|o| o.running() || o.id == c.id).map(|o| (o.id.clone(), o.meta())).filter(|(_, m)| !m.address.0.is_empty()).collect();
        all.sort_by_key(|(_, m)| project(m) != mine);
        for (id, m) in all {
            let aliases = m.nets.get("nat").map(|n| strings(&n["Aliases"])).unwrap_or_default();
            for name in [m.name, id[..12].to_owned()].into_iter().chain(aliases) {
                // shortcut: several copies of a service do not take turns, the first one gets it all; that needs a name server.
                if !name.contains(|c: char| c.is_whitespace() || c == '#') && seen.insert(name.to_lowercase()) {
                    out += &format!("{}\t{name}\n", m.address.0);
                }
            }
        }
        out
    }

    /// Tells every running container who else runs now.
    #[cfg(windows)]
    fn share_names(&self) {
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap();
        for c in self.list() {
            let names = self.names_for(&c);
            // Locked while writing, so that the disk is not taken away meanwhile.
            let run = c.run.lock().unwrap();
            if let Some(r) = run.as_ref()
                && c.meta().host["NetworkMode"] != "none"
                && let Err(e) = layer::write_names(&r.volume, &names)
            {
                eprintln!("names for {}: {e}", c.meta().name);
            }
        }
    }

    #[cfg(target_os = "linux")]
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
        let mut past = self.past.lock().unwrap();
        if past.len() >= 1024 {
            past.pop_front();
        }
        past.push_back(e.clone());
        let _ = self.events.send(e);
    }

    fn container_event(&self, c: &Container, action: &str, extra: Value) {
        let m = c.meta();
        let mut a = m.config["Labels"].as_object().cloned().unwrap_or_default();
        a.insert("image".into(), json!(m.image));
        a.insert("name".into(), json!(m.name));
        a.extend(extra.as_object().cloned().unwrap_or_default());
        self.event("container", action, &c.id, a.into());
    }

    // ---- Images ----

    fn save_images(&self) -> Res<()> {
        save(&self.root.join("images.json"), &*self.images.lock().unwrap())
    }

    fn image(&self, key: &str) -> Api<Image> {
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
        let stale = self.images.lock().unwrap().iter_mut().find(|i| i.id == id && now() - i.used > hour).map(|i| i.used = now()).is_some();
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
    async fn pull(self: &Arc<Self>, name: Ref, login: String, say: mpsc::Sender<Bytes>) -> Res<()> {
        let _one = self.pulling.lock().await;
        let n = self.clone();
        blocking(move || n.pull_now(&name, login, &say)).await
    }

    fn pull_now(&self, name: &Ref, login: String, say: &mpsc::Sender<Bytes>) -> Res<()> {
        let tell = |v: Value| say.blocking_send(Bytes::from(format!("{v}\r\n"))).is_ok();
        tell(json!({ "status": format!("Pulling from {}", name.repo), "id": name.tag }));
        let mut reg = Registry::new(name, login);
        let (mut manifest, digest) = reg.manifest(&name.tag)?;
        let have = |chain: &String| self.root.join("layers").join(format!("{chain}.json")).exists();
        let same = |i: &&Image| i.digests.iter().any(|d| d.ends_with(&format!("@{digest}"))) && i.layers.iter().all(have);
        let known = self.images.lock().unwrap().iter().find(same).cloned();
        if let Some(i) = known {
            // The digest stands for everything below it, so there is nothing more to ask.
            return self.pulled(name, &digest, i, true, &tell);
        }
        if let Some(list) = manifest["manifests"].as_array() {
            #[cfg(windows)]
            let best = choose(list, platform::build_number())?;
            #[cfg(target_os = "linux")]
            let best = choose(list, ARCH)?;
            manifest = reg.manifest(&best)?.0;
        }
        let id = manifest["config"]["digest"].as_str().ok_or("this image has no configuration")?.to_owned();
        let config = reg.config(&id)?;
        if config["os"] != OS || cfg!(target_os = "linux") && config["architecture"] != ARCH {
            return Err(format!("{} is made for {} on {}, and this engine only runs images for {OS} on {ARCH}", name.full(), config["os"].as_str().unwrap_or("another system"), config["architecture"].as_str().unwrap_or("another processor")).into());
        }
        let layers = manifest["layers"].as_array().ok_or("this image has no layers")?.clone();
        let diffs: Vec<String> = config["rootfs"]["diff_ids"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(str::to_owned)).collect();
        // These become folder names, so nothing but a real checksum may pass.
        let checksum = |d: &String| d.strip_prefix("sha256:").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        if layers.is_empty() || layers.len() != diffs.len() || !diffs.iter().all(checksum) {
            return Err("the image's list of layers is not consistent".into());
        }
        let chains = chain_ids(&diffs);

        let short = |l: &Value| l["digest"].as_str().unwrap_or("").trim_start_matches("sha256:").get(..12).unwrap_or("").to_owned();
        let stop = AtomicBool::new(false);
        let complete = chains.iter().all(|c| have(c)) && self.images.lock().unwrap().iter().any(|i| i.id == id);
        let download = |i: usize| -> Res<std::fs::File> {
            let (l, label) = (&layers[i], short(&layers[i]));
            let total = l["size"].as_u64().unwrap_or(0);
            let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(self.root.join("downloads").join(&chains[i]))?;
            let mut last = Instant::now();
            reg.clone().layer(l, &mut f, |done| {
                if last.elapsed() < Duration::from_millis(100) && done != total {
                    return !stop.load(SeqCst);
                }
                last = Instant::now();
                tell(json!({ "status": "Downloading", "progressDetail": { "current": done, "total": total }, "progress": bar(done, total), "id": label })) && !stop.load(SeqCst)
            })?;
            tell(json!({ "status": "Download complete", "progressDetail": {}, "id": label }));
            Ok(f)
        };
        let unpack = |i: usize, file: std::fs::File| -> Res<()> {
            let (label, dir) = (short(&layers[i]), self.layer_dir(&chains[i]));
            let total = file.metadata()?.len();
            layer::remove_tree(&dir)?; // a half-finished one from an interrupted download
            let mut last = Instant::now();
            let size = layer::import(file, &dir, &self.layer_dirs(&chains[..i]), &diffs[i], |done| {
                if last.elapsed() < Duration::from_millis(100) {
                    return !stop.load(SeqCst);
                }
                last = Instant::now();
                tell(json!({ "status": "Extracting", "progressDetail": { "current": done, "total": total }, "progress": bar(done, total), "id": label })) && !stop.load(SeqCst)
            });
            let _ = std::fs::remove_file(self.root.join("downloads").join(&chains[i]));
            if size.is_err() {
                let _ = layer::remove_tree(&dir);
            }
            save(&self.root.join("layers").join(format!("{}.json", chains[i])), &json!({ "size": size? }))?;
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
                let (next, missing, download, unpack, tx) = (&next, &missing, &download, &unpack, tx.clone());
                scope.spawn(move || {
                    while let Some(&i) = missing.get(next.fetch_add(1, SeqCst)) {
                        // Linux layers do not depend on each other, so each is unpacked as soon as it is here.
                        let file = download(i).and_then(|f| if cfg!(windows) { Ok(Some(f)) } else { unpack(i, f).map(|()| None) });
                        if tx.send((i, file.map_err(|e| format!("layer {}: {e}", short(&layers[i]))))).is_err() {
                            return;
                        }
                    }
                });
            }
            drop(tx);
            let work = || -> Res<()> {
                let (mut order, mut waiting) = (missing.iter().peekable(), HashMap::new());
                while let Ok((i, file)) = finished.recv() {
                    waiting.insert(i, file?);
                    while let Some(file) = order.peek().and_then(|i| waiting.remove(i)) {
                        let i = *order.next().unwrap();
                        file.map_or(Ok(()), |f| unpack(i, f))?;
                    }
                }
                if order.peek().is_some() { Err("a download failed unexpectedly".into()) } else { Ok(()) }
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
        self.pulled(name, &digest, Image { id, config, layers: chains, size, tags: vec![], digests: vec![], used: now() }, complete, &tell)
    }

    /// Gives an image that is complete its name.
    fn pulled(&self, name: &Ref, digest: &str, image: Image, complete: bool, tell: &dyn Fn(Value) -> bool) -> Res<()> {
        let by_digest = format!("{}@{digest}", name.name());
        {
            let mut images = self.images.lock().unwrap();
            let tag = (!name.tag.starts_with("sha256:")).then(|| name.full());
            for i in images.iter_mut() {
                i.tags.retain(|t| Some(t) != tag.as_ref());
            }
            let at = images.iter().position(|i| i.id == image.id).unwrap_or(images.len());
            if at == images.len() {
                images.push(image);
            }
            let i = &mut images[at];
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
        #[cfg(target_os = "linux")]
        used.extend(self.cached_layers());
        used
    }

    async fn remove_image(self: &Arc<Self>, key: &str, force: bool) -> Api<Vec<Value>> {
        let _one = self.pulling.lock().await; // a download may be counting on these layers
        let image = self.image(key)?;
        let named = Ref::parse(key).ok().map(|r| r.full()).filter(|n| image.tags.contains(n) || image.digests.contains(n));
        let mut out = Vec::new();
        if let Some(n) = named.filter(|n| image.tags.iter().any(|t| t != n)) {
            // Other names still use it, so only this name goes.
            self.images.lock().unwrap().iter_mut().filter(|i| i.id == image.id).for_each(|i| i.tags.retain(|t| *t != n));
            self.save_images()?;
            self.event("image", "untag", &image.id, json!({ "name": n }));
            return Ok(vec![json!({ "Untagged": n })]);
        }
        let short = &image.id["sha256:".len()..][..12];
        if let Some(c) = self.list().iter().find(|c| c.meta.lock().unwrap().image_id == image.id) {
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

    fn remove_volume(&self, name: &str) -> Api<()> {
        self.volume(name)?;
        if let Some(user) = self.volume_users(name).first() {
            return Err(conflict(format!("remove {name}: volume is in use - [{user}]")));
        }
        std::fs::remove_dir_all(self.root.join("volumes").join(name))?;
        self.event("volume", "destroy", name, json!({ "driver": "local" }));
        Ok(())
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
        #[cfg(windows)]
        host.insert("Isolation".into(), json!("process"));
        let host = Value::Object(host);
        #[cfg(target_os = "linux")]
        let nets = {
            setup::check(&host)?;
            self.wanted_networks(&body)?
        };
        // One network, so the other names it was given are all there is to remember.
        #[cfg(windows)]
        let nets: Map<String, Value> = body["NetworkingConfig"]["EndpointsConfig"].as_object().into_iter().flatten().take(1).map(|(_, end)| ("nat".into(), json!({ "Aliases": end["Aliases"] }))).collect();
        #[cfg(windows)]
        if body["HostConfig"]["Isolation"] == "hyperv" {
            return Err(bad("BetterDocker does not use virtual machines, so --isolation=hyperv is not available"));
        }
        #[cfg(windows)]
        match host["NetworkMode"].as_str().unwrap_or("") {
            "" | "default" | "nat" | "bridge" | "none" => {}
            other => return Err(missing(format!("network {other} not found. BetterDocker's Windows engine has one network, nat"))),
        }
        let ports = if shares_network(&host) { vec![] } else { wanted_ports(&config, &host)? };

        let id = new_id()?;
        let name = name.trim_start_matches('/');
        let name = if name.is_empty() { self.free_name()? } else { name.to_owned() };
        self.check_name(&name)?;
        let mut mounts = self.make_mounts(&config, &host, &[])?;
        for from in strings(&host["VolumesFrom"]) {
            let (from, mode) = from.split_once(':').unwrap_or((&from, ""));
            for mut m in self.find(from)?.meta().mounts {
                if !mounts.iter().any(|o: &Value| o["Destination"] == m["Destination"]) {
                    m["RW"] = json!(m["RW"] == true && mode != "ro");
                    mounts.push(m);
                }
            }
        }
        let dir = self.root.join("containers").join(&id);
        std::fs::create_dir(&dir)?;
        let (disk, parents) = (dir.join("disk"), self.layer_dirs(&image.layers));
        if let Err(e) = blocking(move || layer::create_writable(&disk, &parents)).await {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e.into());
        }
        let c = Container::new(id, dir, Meta { name: name.clone(), created: now(), image: key, image_id: image.id, layers: image.layers, config, host, mounts, ports, nets, ..Default::default() });
        {
            let mut all = self.containers.lock().unwrap();
            // Someone may have taken the name while the disk was made.
            if !all.iter().any(|o| o.meta.lock().unwrap().name == name) {
                all.push(c.clone());
            }
        }
        if !self.list().iter().any(|o| o.id == c.id) {
            let _ = layer::remove_tree(&c.disk());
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
                        #[cfg(target_os = "linux")]
                        setup::make_folder(Path::new(&s))?;
                        #[cfg(windows)]
                        std::fs::create_dir_all(&s)?;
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
            let _busy = c.busy.lock().await;
            c.change(|m| (m.config, m.host, m.ports, m.mounts, m.fill) = (config, host, ports, mounts, true));
        }
        if old.running
            && let Err(Fail(status, e)) = self.start(c).await
            && status != StatusCode::NOT_MODIFIED
        {
            c.change(|m| (m.config, m.host, m.ports, m.mounts) = (old.config, old.host, old.ports, old.mounts));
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
        if c.running() {
            return Err(Fail(StatusCode::NOT_MODIFIED, String::new()));
        }
        let busy = c.busy.clone().lock_owned().await;
        if c.gone.load(SeqCst) {
            return Err(missing(format!("No such container: {}", c.id)));
        }
        if c.running() {
            return Err(Fail(StatusCode::NOT_MODIFIED, String::new()));
        }
        let r = self.launch(c, busy).await;
        #[cfg(windows)]
        let r = r.map_err(|e| if platform::restart_needed() { "Windows needs one restart to finish turning on its Containers feature. After that this will work.".into() } else { e });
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
        #[cfg(target_os = "linux")]
        let mut packets = Vec::new();
        for (proto, ip, host, _) in &mut m.ports {
            if proto == "tcp" {
                // Without an address, Linux listens for both kinds of addresses, unless it has no IPv6.
                let both = if cfg!(target_os = "linux") && ip.is_empty() { tokio::net::TcpListener::bind(("::", *host)).await.ok() } else { None };
                let l = match both {
                    Some(l) => l,
                    None => tokio::net::TcpListener::bind((crate::first(ip, "0.0.0.0"), *host)).await.map_err(|e| {
                        let who = platform::port_blocked(*host).unwrap_or_else(|| e.to_string());
                        format!("Bind for {}:{host} failed: port is already allocated. {who}", crate::first(ip, "0.0.0.0"))
                    })?,
                };
                *host = l.local_addr()?.port();
                listeners.push(l);
            }
            #[cfg(target_os = "linux")]
            if proto == "udp" {
                let s = tokio::net::UdpSocket::bind((crate::first(ip, "0.0.0.0"), *host)).await.map_err(|e| format!("Bind for {}:{host}/udp failed: port is already allocated. {e}", crate::first(ip, "0.0.0.0")))?;
                *host = s.local_addr()?.port();
                packets.push(s);
            }
        }
        let (disk, parents, id) = (c.disk(), self.layer_dirs(&m.layers), c.id.clone());
        #[cfg(windows)]
        let network = m.host["NetworkMode"] != "none";
        #[cfg(windows)]
        let udp: Vec<_> = m.ports.iter().filter(|p| p.0 == "udp").cloned().collect();
        // The disk and the network do not depend on each other, so they are prepared side by side.
        let (volume, address) = tokio::join!(
            blocking({
                let disk = disk.clone();
                move || layer::mount(&disk, &parents)
            }),
            blocking({
                #[cfg(windows)]
                {
                    let id = id.clone();
                    move || if network { net::connect(&id, &udp).map(Some) } else { Ok(None) }
                }
                #[cfg(target_os = "linux")]
                {
                    let (n, c, m) = (self.clone(), c.clone(), m.clone());
                    move || n.join(&c, &m)
                }
            })
        );
        let undo = {
            let (n, disk, id) = (self.clone(), disk.clone(), id.clone());
            move || {
                layer::unmount(&disk);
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
        #[cfg(target_os = "linux")]
        let volumes = if m.started == 0 || m.fill { m.mounts.clone() } else { vec![] };
        #[cfg(windows)]
        let (names, place) = {
            c.meta.lock().unwrap().address = address.as_ref().map(|a| (a.ip.clone(), a.gateway.clone(), a.mac.clone(), a.prefix)).unwrap_or_default();
            (network.then(|| self.names_for(c)), volume.clone())
        };
        let started = blocking(move || {
            #[cfg(target_os = "linux")]
            setup::fill_volumes(&volumes, Path::new(&volume))?;
            #[cfg(windows)]
            if let Some(names) = names
                && let Err(e) = layer::write_names(&place, &names)
            {
                eprintln!("names for {place}: {e}"); // it runs without them
            }
            let system = System::start(&id, doc?)?;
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
        #[cfg(target_os = "linux")]
        if let Some(a) = &mut address {
            helpers.extend(self.answer_names(c, a)?);
            for (s, port) in packets.into_iter().zip(m.ports.iter().filter(|p| p.0 == "udp").map(|p| p.3)) {
                helpers.push(tokio::spawn(net::forward_udp(self.clone(), s, a.ip.clone(), port, a.answers)).abort_handle());
            }
        }
        if let Some(a) = &address {
            for (l, port) in listeners.into_iter().zip(m.ports.iter().filter(|p| p.0 == "tcp").map(|p| p.3)) {
                helpers.push(tokio::spawn(forward_port(l, {
                    #[cfg(windows)]
                    let to = (a.ip.clone(), port);
                    #[cfg(target_os = "linux")]
                    let to = net::Goal::new(self, a, port);
                    to
                })).abort_handle());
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
                tokio::spawn(read_all(p, move |b| {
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
            #[cfg(target_os = "linux")]
            n.nets.extend(address.map(|a| a.nets).unwrap_or_default());
            n.health = Value::Null;
        });
        *c.run.lock().unwrap() = Some(Run { system: system.clone(), process: process.clone(), helpers, #[cfg(windows)] volume });
        #[cfg(windows)]
        {
            let n = self.clone();
            let _ = spawn_blocking(move || n.share_names()).await;
        }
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
        let code = spawn_blocking(move || process.wait()).await.unwrap_or(255);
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
        #[cfg(windows)]
        let starved = false;
        #[cfg(target_os = "linux")]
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
        #[cfg(windows)]
        let n = self.clone();
        let _ = spawn_blocking(move || {
            system.end();
            drop(system);
            undo();
            #[cfg(windows)]
            n.share_names();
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

    #[cfg(windows)]
    fn system_config(&self, c: &Container, m: &Meta, volume: &str, network: Option<&net::Address>) -> Res<Value> {
        let layers = self.layer_dirs(&m.layers).iter().map(|l| Ok(json!({ "Id": layer::layer_id(l)?, "Path": l }))).collect::<Res<Vec<_>>>()?;
        let mut doc = json!({
            "GuestOs": { "HostName": m.config["Hostname"].as_str().filter(|h| !h.is_empty()).unwrap_or(&c.id[..12]) },
            "Storage": { "Layers": layers, "Path": format!("{}\\", volume.trim_end_matches('\\')) },
            "MappedDirectories": m.mounts.iter().map(|v| json!({ "HostPath": v["Source"], "ContainerPath": v["Destination"], "ReadOnly": v["RW"] == false })).collect::<Vec<_>>(),
        });
        if network.is_some() {
            doc["Networking"] = json!({ "AllowUnqualifiedDnsQuery": true, "Namespace": net::namespace(&c.id) });
        }
        if let Some(b) = m.host["Memory"].as_u64().filter(|b| *b > 0) {
            doc["Memory"] = json!({ "SizeInMB": b.div_ceil(1 << 20) });
        }
        let cores = std::thread::available_parallelism()?.get() as f64;
        if let Some(n) = m.host["NanoCpus"].as_f64().filter(|n| *n > 0.0) {
            doc["Processor"] = json!({ "Maximum": ((n / 1e9 / cores * 10_000.0) as u64).clamp(1, 10_000) });
        } else if let Some(n) = m.host["CpuCount"].as_u64().filter(|n| *n > 0) {
            doc["Processor"] = json!({ "Count": n });
        }
        Ok(json!({ "Owner": "BetterDocker", "SchemaVersion": { "Major": 2, "Minor": 1 }, "ShouldTerminateOnLastHandleClosed": true, "Container": doc }))
    }

    async fn stop(self: &Arc<Self>, c: &Arc<Container>, seconds: u64) -> Api<()> {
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
            if cfg!(target_os = "linux") && m.paused && seconds > 0 {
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
            layer::remove_tree(&disk)?;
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
        let begin = Instant::now();
        let (mut failures, mut healthy, mut history) = (0u64, false, VecDeque::new());
        c.change(|m| m.health = json!({ "Status": "starting", "FailingStreak": 0, "Log": [] }));
        loop {
            let starting = !healthy && begin.elapsed() < grace;
            tokio::time::sleep(if starting { first.min(interval) } else { interval }).await;
            let meta = c.meta();
            if meta.paused {
                continue;
            }
            let start = now();
            let (code, text) = self.probe(&system, &meta.config, &command, timeout).await;
            history.push_back(json!({ "Start": stamp(start), "End": stamp(now()), "ExitCode": code, "Output": text }));
            if history.len() > 5 {
                history.pop_front();
            }
            let old = meta.health["Status"].as_str().unwrap_or("").to_owned();
            if code == 0 {
                (failures, healthy) = (0, true);
            } else if healthy || begin.elapsed() >= grace {
                failures += 1;
            }
            let status = if code == 0 { "healthy" } else if failures >= retries { "unhealthy" } else { old.as_str() };
            c.change(|m| m.health = json!({ "Status": status, "FailingStreak": failures, "Log": history }));
            if status != old {
                self.container_event(&c, &format!("health_status: {status}"), Value::Null);
                if status == "unhealthy" && wants_restart(&meta) {
                    // On its own, because this task ends together with the container.
                    tokio::spawn(self.clone().restart_unhealthy(c.clone()));
                }
            }
        }
    }

    async fn probe(&self, system: &Arc<System>, config: &Value, command: &run::Line, timeout: Duration) -> (i64, String) {
        let spec = Spec { command_line: command.clone(), tty: false, stdin: false, ..main_process(config, &Value::Null) };
        let s = system.clone();
        let (process, pipes) = match blocking(move || s.run(&spec)).await {
            Ok(p) => p,
            Err(e) => return (-1, e.to_string()),
        };
        let (process, text) = (Arc::new(process), Arc::new(Mutex::new(Vec::new())));
        for p in [pipes.stdout, pipes.stderr].into_iter().flatten() {
            let text = text.clone();
            tokio::spawn(read_all(p, move |b| {
                let mut t = text.lock().unwrap();
                if t.len() < 4096 {
                    t.extend_from_slice(&b);
                }
                std::future::ready(true)
            }));
        }
        let p = process.clone();
        match tokio::time::timeout(timeout, spawn_blocking(move || p.wait())).await {
            Ok(code) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                (code.unwrap_or(-1), String::from_utf8_lossy(&text.lock().unwrap()).into_owned())
            }
            Err(_) => {
                let _ = spawn_blocking(move || process.kill()).await;
                (-1, format!("Health check exceeded timeout ({timeout:?})"))
            }
        }
    }
}

/// Reads a pipe to its end. `take` returns false to stop early.
async fn read_all<F: Future<Output = bool>>(mut pipe: impl AsyncRead + Unpin, mut take: impl FnMut(Bytes) -> F) {
    loop {
        let mut buf = Vec::with_capacity(32 << 10);
        match pipe.read_buf(&mut buf).await {
            Ok(n) if n > 0 => {
                if !take(buf.into()).await {
                    return;
                }
            }
            _ => return,
        }
    }
}

/// Listens on this computer and passes connections to the container. Done here and not by the system's address
/// translation: on Windows that cannot keep a port private to this computer, on Linux it goes around the firewall.
async fn forward_port(listener: tokio::net::TcpListener, #[cfg(windows)] to: (String, u16), #[cfg(target_os = "linux")] to: net::Goal) {
    let mut open = tokio::task::JoinSet::new(); // dropped with this task, which ends the connections
    loop {
        tokio::select! {
            r = listener.accept() => match r {
                #[cfg(windows)]
                Ok((mut a, _)) => {
                    let to = to.clone();
                    open.spawn(async move {
                        if let Ok(mut b) = tokio::net::TcpStream::connect((to.0.as_str(), to.1)).await {
                            let _ = (a.set_nodelay(true), b.set_nodelay(true));
                            let _ = tokio::io::copy_bidirectional_with_sizes(&mut a, &mut b, 65536, 65536).await;
                        }
                    });
                }
                #[cfg(target_os = "linux")]
                Ok((a, visitor)) => drop(open.spawn(to.clone().serve(a, visitor))),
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

#[cfg(windows)]
const OS: &str = "windows";
#[cfg(target_os = "linux")]
const OS: &str = "linux";
const ARCH: &str = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };

/// Picks the image for this kind of processor.
#[cfg(target_os = "linux")]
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

/// Picks the image that fits this Windows: containers share its kernel, so newer images do not run,
/// and images older than Windows Server 2022 are not compatible with later versions.
#[cfg(windows)]
fn choose(list: &[Value], build: u32) -> Res<String> {
    let fits = |m: &&Value| m["platform"]["os"] == "windows" && m["platform"]["architecture"] == "amd64";
    let of = |m: &Value| m["platform"]["os.version"].as_str().and_then(|v| v.split('.').nth(2)?.parse::<u32>().ok()).unwrap_or(0);
    if !list.iter().any(|m| fits(&m)) {
        return Err("this image is made for Linux only. BetterDocker on Windows runs Windows images; run this one on a Linux computer".into());
    }
    let best = list.iter().filter(fits).filter(|m| of(m) == 0 || of(m) == build || (20348..=build).contains(&of(m))).max_by_key(|m| of(m));
    let digest = best.and_then(|m| m["digest"].as_str());
    Ok(digest.ok_or(format!("none of this image's versions fit this Windows (build {build})"))?.to_owned())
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
        if cfg!(windows) { k.to_uppercase() } else { k.to_owned() }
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
    [strings(&config["Entrypoint"]), strings(&config["Cmd"])].concat()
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
        dir: slashes(config["WorkingDir"].as_str().filter(|d| !d.is_empty()).unwrap_or(if cfg!(windows) { "C:\\" } else { "/" })),
        env: env.into(),
        tty: config["Tty"] == true,
        stdin: config["OpenStdin"] == true,
        size: (size(0, 30), size(1, 120)),
    }
}

/// `--label betterdocker.restart-unhealthy=true`, or the label the well-known autoheal container looks for.
fn wants_restart(m: &Meta) -> bool {
    ["betterdocker.restart-unhealthy", "autoheal"].iter().any(|l| m.config["Labels"][l] == "true") && m.host["AutoRemove"] != true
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
            shell = if cfg!(windows) { vec!["cmd", "/S", "/C"] } else { vec!["/bin/sh", "-c"] }.into_iter().map(String::from).collect();
        }
        shell.push(test[1..].join(" "));
        return run::line(&shell, true);
    }
    run::line(&test[1..], false)
}

/// Paths inside a container the way its system writes them.
fn slashes(path: &str) -> String {
    if cfg!(windows) { path.replace('/', "\\") } else { path.to_owned() }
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
            if cfg!(windows) && proto == "udp" && outside == 0 {
                return Err(bad("a UDP port needs a fixed number on this computer, like 5353:53/udp"));
            }
            if cfg!(windows) && proto == "udp" && ip.parse::<std::net::IpAddr>().is_ok_and(|a| !a.is_unspecified()) {
                return Err(bad("UDP ports cannot be limited to one address yet. Write 0.0.0.0:PORT:PORT/udp to open it to the network"));
            }
            out.push((proto.clone(), ip.to_owned(), outside, inside));
        }
    }
    if host["PublishAllPorts"] == true {
        for k in config["ExposedPorts"].as_object().into_iter().flatten().map(|(k, _)| k) {
            let (proto, inside) = split(k)?;
            if (proto == "tcp" || cfg!(target_os = "linux")) && !out.iter().any(|p| p.3 == inside && p.0 == proto) {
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

/// Reads "C:\site:C:\app:ro" and friends, where a colon can also belong to a drive.
fn bind(spec: &str) -> Api<Mount> {
    let mut parts: Vec<String> = Vec::new();
    for p in spec.split(':') {
        match parts.last_mut() {
            Some(last) if cfg!(windows) && last.len() == 1 && last.as_bytes()[0].is_ascii_alphabetic() && p.starts_with(['\\', '/']) => *last = format!("{last}:{p}"),
            _ => parts.push(p.into()),
        }
    }
    let mode = parts.get(2).cloned().unwrap_or_default();
    let read_only = mode.split(',').any(|o| o == "ro");
    let propagation = mode.split(',').find(|o| ["shared", "slave", "private"].iter().any(|p| o.ends_with(p))).unwrap_or("").to_owned();
    match &parts[..] {
        [source, target] | [source, target, _] if !source.is_empty() && !target.is_empty() => Ok(Mount { source: Some(source.clone()), target: slashes(target), read_only, mode, create: cfg!(target_os = "linux"), propagation }),
        _ => Err(bad(format!("invalid volume specification: '{spec}'"))),
    }
}

fn wanted_mounts(config: &Value, host: &Value) -> Api<Vec<Mount>> {
    let mut out: Vec<Mount> = strings(&host["Binds"]).iter().map(|b| bind(b)).collect::<Api<_>>()?;
    for m in host["Mounts"].as_array().into_iter().flatten() {
        let (kind, source) = (m["Type"].as_str().unwrap_or(""), m["Source"].as_str().unwrap_or(""));
        if cfg!(target_os = "linux") && kind == "tmpfs" {
            continue; // has no source, so it is set up at the start
        }
        if kind != "bind" && kind != "volume" || m["VolumeOptions"]["Subpath"].as_str().is_some_and(|s| !s.is_empty()) {
            return Err(bad(format!("mounts of type {kind} are not supported")));
        }
        let source = if kind == "bind" { std::path::absolute(source)?.to_string_lossy().into_owned() } else { source.to_owned() };
        out.push(Mount { source: Some(source).filter(|s| !s.is_empty()), target: slashes(m["Target"].as_str().unwrap_or("")), read_only: m["ReadOnly"] == true, mode: if m["VolumeOptions"]["NoCopy"] == true { "nocopy".into() } else { String::new() }, create: m["BindOptions"]["CreateMountpoint"] == true, propagation: m["BindOptions"]["Propagation"].as_str().unwrap_or("").into() });
    }
    for t in config["Volumes"].as_object().into_iter().flatten().map(|(k, _)| slashes(k)) {
        if !out.iter().any(|m| if cfg!(windows) { m.target.eq_ignore_ascii_case(&t) } else { m.target.trim_end_matches('/') == t.trim_end_matches('/') }) {
            out.push(Mount { target: t, ..Default::default() });
        }
    }
    if let Some(m) = out.iter().find(|m| !Path::new(&m.target).is_absolute()) {
        return Err(bad(format!("invalid mount path: '{}' must be absolute, like {}", m.target, slashes(if cfg!(windows) { "C:/data" } else { "/data" }))));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn docker_rules_for_defaults() {
        let image = json!({ "Entrypoint": ["app"], "Cmd": ["--default"], "Env": ["PATH=x", "A=1"], "Labels": { "a": "1" }, "WorkingDir": "C:\\app" });
        let args = |body: Value| arguments(&merge(&body, &image)).join(" ");
        assert_eq!(args(json!({})), "app --default");
        assert_eq!(args(json!({ "Cmd": ["x"] })), "app x");
        assert_eq!(args(json!({ "Entrypoint": ["other"] })), "other");
        let c = merge(&json!({ "Env": ["a=2"], "Labels": { "b": "2" } }), &image);
        assert_eq!(c["Env"], json!(["a=2", "PATH=x"]));
        assert_eq!((&c["Labels"]["a"], &c["Labels"]["b"], &c["WorkingDir"]), (&json!("1"), &json!("2"), &json!("C:\\app")));
    }

    #[test]
    fn quoting() {
        assert_eq!(command_line(&["cmd", "/C", r"type C:\hello.txt"].map(String::from)), r#"cmd /C "type C:\hello.txt""#);
        assert_eq!(quote(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote(r"C:\my dir\"), r#""C:\my dir\\""#);
        assert_eq!(quote(""), r#""""#);
    }

    #[test]
    #[cfg(target_os = "linux")]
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
    #[cfg(windows)]
    fn volumes() {
        let m = |s: &str| bind(s).map(|m| format!("{} > {} {}", m.source.unwrap(), m.target, m.read_only)).unwrap_or("bad".into());
        assert_eq!(m(r"C:\site:C:\app"), r"C:\site > C:\app false");
        assert_eq!(m(r"C:\site:C:\app:ro"), r"C:\site > C:\app true");
        assert_eq!(m(r"data:C:/data"), r"data > C:\data false");
        assert_eq!(m("data"), "bad");
        assert!(wanted_mounts(&Value::Null, &json!({ "Binds": ["data:data"] })).is_err());
    }

    #[test]
    #[cfg(windows)]
    fn picks_a_version_that_runs_here() {
        let m = |os: &str, v: &str, d: &str| json!({ "digest": d, "platform": { "os": os, "architecture": "amd64", "os.version": v } });
        let list = [m("linux", "", "l"), m("windows", "10.0.17763.1", "2019"), m("windows", "10.0.20348.1", "2022"), m("windows", "10.0.26100.1", "2025")];
        assert_eq!(choose(&list, 26300).unwrap(), "2025");
        assert_eq!(choose(&list, 22631).unwrap(), "2022");
        assert_eq!(choose(&list, 17763).unwrap(), "2019");
        assert!(choose(&list[..2], 26300).is_err() && choose(&list[..1], 26300).unwrap_err().to_string().contains("Linux"));
    }

    #[test]
    fn shared_layers_get_the_same_name() {
        // The second value is the well-known formula: sha256("sha256:<below> sha256:<this>").
        let c = chain_ids(&["sha256:aa".into(), "sha256:bb".into()]);
        assert_eq!(c[0], "aa");
        assert_eq!(c[1], hex(&Sha256::digest("sha256:aa sha256:bb")));
    }
}
