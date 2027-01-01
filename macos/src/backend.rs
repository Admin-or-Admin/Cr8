//! Our own engine, which lives in a small Linux machine because macOS has no containers of its own.
//! Or an engine that already runs does the work, when the user chose that.
use crate::{Config, Res, http::*, machine::{self, Machine}, platform, service::{Engine, path_parts}, settings, volumes};
use http_body_util::{BodyExt, Limited};
use hyper::{Method, Request, Response, StatusCode, Uri, body::Incoming, header};
use serde_json::{Value, json};
use std::{sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst}}, time::Duration};

pub const NO_ENGINE: &str = "no Docker engine is running. Start Docker Desktop, OrbStack or Colima, or use Cr8's own: cr8 settings engine own";

pub struct State {
    /// The other engine in use. It changes when the user stops one and starts another.
    found: std::sync::Mutex<String>,
    own: tokio::sync::Mutex<Own>,
    /// Why nobody can use the engine at the moment.
    busy: std::sync::Mutex<Option<&'static str>>,
}

pub fn state(cfg: &Config) -> State {
    State { found: if cfg.attach == "auto" { String::new() } else { cfg.attach.clone() }.into(), own: Own { cfg: cfg.clone(), machine: None }.into(), busy: Default::default() }
}

/// How many programs are connected, and whether one was since the last look.
static VISITORS: AtomicUsize = AtomicUsize::new(0);
static VISITS: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Own {
    cfg: Config,
    machine: Option<Arc<Machine>>,
}

/// A program that is connected to us keeps the machine awake.
pub async fn visit(talk: impl Future<Output = ()>) {
    VISITORS.fetch_add(1, SeqCst);
    VISITS.store(true, SeqCst);
    talk.await;
    VISITORS.fetch_sub(1, SeqCst);
}

/// macOS: our own engine lives in a small Linux machine. Or an engine that already runs does the work.
impl Engine {
    pub async fn running(&self) -> bool {
        let own = self.state.own.lock().await;
        if own.cfg.attach.is_empty() {
            return own.machine.as_ref().is_some_and(|m| m.running());
        }
        drop(own);
        self.ensure().await.is_ok()
    }

    pub async fn ensure(&self) -> Res<()> {
        self.call(Method::GET, "/_ping", Value::Null).await.map(drop)
    }

    /// Our own machine, started if needed. None: the user chose another engine.
    pub async fn machine(&self) -> Res<Option<Arc<Machine>>> {
        if let Some(what) = *self.state.busy.lock().unwrap() {
            return Err(what.into());
        }
        let mut own = self.state.own.lock().await;
        if !own.cfg.attach.is_empty() {
            return Ok(None);
        }
        if let Some(m) = own.machine.as_ref().filter(|m| m.running()) {
            return Ok(Some(m.clone()));
        }
        own.machine = None;
        let m = Machine::start(&own.cfg).await?;
        let disk = Some(own.cfg.data_root.join(machine::DISK));
        // From the next start on, folders whose containers are gone are not shared any more.
        let shared = m.used_folders(&machine::folders(&own.cfg)).await.map(Some).unwrap_or_else(|_| own.cfg.shared.clone());
        if own.cfg.made_at != disk || own.cfg.shared != shared {
            (own.cfg.made_at, own.cfg.shared) = (disk, shared);
            settings::save(&own.cfg)?;
        }
        own.machine = Some(m.clone());
        Ok(Some(m))
    }

    /// Hands a client's request to the engine.
    pub async fn ask(&self, req: Request<Body>) -> Res<Response<Body>> {
        forward(self.dial().await?, req).await
    }

    pub async fn dial(&self) -> Res<Box<dyn Io>> {
        if let Some(m) = self.machine().await? {
            return Ok(Box::new(m.dial().await?));
        }
        let known = self.state.found.lock().unwrap().clone();
        if !known.is_empty()
            && let Ok(io) = platform::dial(&known).await
        {
            return Ok(Box::new(io));
        }
        let engine = find_engine().await.ok_or(NO_ENGINE)?;
        let io = platform::dial(&engine).await?;
        *self.state.found.lock().unwrap() = engine;
        Ok(Box::new(io))
    }

    /// Stops the machine while nobody needs it: no container runs, and no program is connected.
    pub async fn doze(self: Arc<Self>) {
        let mut idle = std::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let mut own = self.state.own.lock().await; // whoever comes meanwhile waits, and then starts it again
            let minutes = machine::sleep_after(&own.cfg);
            let Some(m) = own.machine.clone().filter(|m| m.running() && minutes > 0) else {
                idle = std::time::Instant::now();
                continue;
            };
            let busy = VISITS.swap(false, SeqCst) || VISITORS.load(SeqCst) > 0 || m.call(Method::GET, "/containers/json").await.map_or(true, |l| l != json!([]));
            if busy {
                idle = std::time::Instant::now();
            } else if idle.elapsed() >= Duration::from_secs(u64::from(minutes) * 60) {
                own.machine = None;
                m.stop().await;
            }
        }
    }

    pub async fn stop(&self) {
        let machine = self.state.own.lock().await.machine.take();
        if let Some(m) = machine {
            m.stop().await;
        }
    }

    pub async fn settings(&self) -> Config {
        self.state.own.lock().await.cfg.clone()
    }

    /// Changes one setting. The machine stops for it and starts again with the next command.
    pub async fn change(self: &Arc<Self>, name: &str, value: &str) -> Res<()> {
        // In a task of its own, so that closing the window or pressing Ctrl+C does not stop a move halfway.
        let (e, name, value) = (self.clone(), name.to_owned(), value.to_owned());
        tokio::spawn(async move {
            let mut own = e.state.own.lock().await;
            let old = own.cfg.clone();
            let moves = name == "storage";
            // What cannot work is refused before anything stops for it.
            if moves {
                machine::can_move(&old.data_root, std::path::Path::new(&value))?;
            } else {
                settings::change(&old, &name, &value)?;
            }
            *e.state.busy.lock().unwrap() = Some(if moves { "Cr8 is moving its storage. Please wait" } else { "Cr8 is changing its settings. Please wait" });
            if let Some(m) = own.machine.take() {
                m.stop().await;
            }
            let from = old.data_root.clone();
            let new = tokio::task::spawn_blocking(move || settings::change(&old, &name, &value)).await;
            *e.state.busy.lock().unwrap() = None;
            let new = new??;
            settings::save(&new)?;
            *e.state.found.lock().unwrap() = if new.attach == "auto" { String::new() } else { new.attach.clone() };
            let moved = moves && new.data_root != from;
            own.cfg = new;
            drop(own);
            e.ensure().await?;
            // Only now, when the engine runs from the new place, may the old copy go.
            if moved {
                machine::forget_disk(&from);
            }
            Ok(())
        })
        .await?
    }

    /// Lets the machine see what a container needs, now and when it starts the next time.
    async fn share(&self, m: &Machine, wanted: Vec<String>) -> Res<()> {
        if wanted.is_empty() {
            return Ok(());
        }
        m.share(&wanted).await?;
        let mut own = self.state.own.lock().await;
        let old = own.cfg.shared.clone().unwrap_or_default();
        let all = machine::outermost(old.iter().cloned().chain(wanted).collect());
        if all != old {
            own.cfg.shared = Some(all);
            settings::save(&own.cfg)?;
        }
        Ok(())
    }

    /// What our own machine needs to know or do around a request. The rest passes through unchanged.
    pub async fn pass_machine(&self, m: Arc<Machine>, req: Request<Incoming>, path: &str) -> Res<Response<Body>> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && !p.starts_with("v1.")).collect();
        let method = req.method().clone();
        let starts = method == Method::POST && matches!(parts[..], ["containers", _, "start" | "restart"] | ["_cr8", "containers", _, "edit"] | ["_cr8", "snapshots", _, _, "restore"] | ["_cr8", "upgrades", ..] | ["_cr8", "networks", "move"]);
        let deletes = method == Method::DELETE || parts.last() == Some(&"prune") || path == "/_cr8/junk" && method == Method::POST;
        if let (true, ["containers", id, _]) = (starts, &parts[..]) {
            let c = m.call(Method::GET, &format!("/containers/{id}/json")).await?;
            let ready = async {
                m.ports_free(&c).await?;
                self.share(&m, machine::bound(&c, &machine::folders(&self.settings().await))).await
            };
            if let Err(e) = ready.await {
                // As when a start fails: one that was made with --rm does not stay.
                if c["HostConfig"]["AutoRemove"] == true && c["State"]["Status"] == "created" {
                    let _ = m.call(Method::DELETE, &format!("/containers/{id}")).await;
                }
                return Err(e);
            }
        }
        if starts {
            m.room();
        }
        let (mut head, body) = req.into_parts();
        let edits = matches!(parts[..], ["_cr8", "containers", _, "edit"]);
        let body = if method == Method::POST && (edits || parts == ["containers", "create"]) {
            let raw = Limited::new(body, 16 << 20).collect().await?.to_bytes();
            let raw = match serde_json::from_slice::<Value>(&raw) {
                Ok(mut v) => {
                    let allowed = machine::folders(&self.settings().await);
                    let needs = if edits {
                        let mut new = json!({ "HostConfig": { "Binds": v["Binds"].take() } });
                        let needs = machine::translate(&mut new, &allowed)?;
                        v["Binds"] = new["HostConfig"]["Binds"].take();
                        needs
                    } else {
                        machine::translate(&mut v, &allowed)?
                    };
                    self.share(&m, needs).await?;
                    v.to_string().into()
                }
                Err(_) => raw,
            };
            head.headers.remove(header::TRANSFER_ENCODING);
            head.headers.insert(header::CONTENT_LENGTH, raw.len().into());
            full(raw)
        } else {
            stream(body)
        };
        let answer = forward(m.dial().await?, Request::from_parts(head, body)).await?;
        if starts {
            m.publish().await?; // so that a port answers as soon as the command returns
        }
        if deletes {
            m.deleted();
        }
        Ok(answer)
    }

    /// Whether the engine is not our own.
    pub async fn attached(&self) -> bool {
        !self.state.own.lock().await.cfg.attach.is_empty()
    }

    /// Answers what our own machine or its settings are asked. Gives back what is about the engine itself or for another engine.
    pub async fn before(self: &Arc<Self>, req: Request<Incoming>) -> Result<Response<Body>, Box<Request<Incoming>>> {
        let path = req.uri().path().to_owned();
        if path == "/_cr8/quit" && req.method() == Method::POST {
            // SAFETY: plain call; the service ends as when the system asks it to.
            unsafe { libc::raise(libc::SIGTERM) };
            return Ok(reply(&json!("ok")));
        }
        if path == "/_cr8/settings" {
            return Ok(settings::handle(self, req).await.map_or_else(|e| fail(StatusCode::CONFLICT, e), |v| reply(&v)));
        }
        if path.starts_with("/_cr8/engine/") {
            return Err(req.into());
        }
        // The service in the machine knows the rest as well, and is next to the data.
        match self.machine().await {
            Ok(Some(m)) if path.starts_with("/_cr8/devices") => Ok(crate::serial::handle(self, m, req, &path).await.unwrap_or_else(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))),
            Ok(Some(m)) => Ok(self.pass_machine(m, req, &path).await.unwrap_or_else(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))),
            Ok(None) => Err(req.into()),
            Err(e) => Ok(fail(StatusCode::BAD_GATEWAY, e)),
        }
    }

    /// The data is inside the engine's virtual machine, so it is copied.
    pub async fn move_volume(self: &Arc<Self>, old: &Value, new: &Value) -> Res<()> {
        let name = |v: &Value| v["Name"].as_str().unwrap_or("").to_owned();
        volumes::copy_volume(self, &name(old), &name(new)).await
    }

    pub async fn volume_export(self: &Arc<Self>, uri: &Uri) -> Res<Response<Body>> {
        let name = query(uri, "name");
        self.local_volume(&name, false).await?;
        Ok(Response::new(volumes::export_volume(self, &name).await?))
    }

    pub async fn volume_files(self: &Arc<Self>, uri: &Uri) -> Res<Value> {
        let name = query(uri, "name");
        self.local_volume(&name, false).await?;
        volumes::list_files(self, &name, &path_parts(&query(uri, "path"))?).await
    }

    pub async fn volume_file(self: &Arc<Self>, uri: &Uri) -> Res<Response<Body>> {
        let name = query(uri, "name");
        self.local_volume(&name, false).await?;
        let most = query(uri, "limit").parse().unwrap_or(u64::MAX);
        Ok(Response::new(volumes::read_file(self, &name, &path_parts(&query(uri, "path"))?, most).await?))
    }

    pub async fn volume_import(self: &Arc<Self>, req: Request<Incoming>) -> Res<()> {
        let name = query(req.uri(), "name");
        self.create_volume(&name, &Value::Null).await?;
        if let Err(e) = volumes::import_volume(self, &name, req.into_body()).await {
            let _ = self.remove_volume(&name).await;
            return Err(format!("import failed and the new volume was removed: {e}").into());
        }
        Ok(())
    }
}

async fn ping(socket: &str) -> bool {
    let probe = async {
        let res = send(platform::dial(socket).await?, request(Method::GET, "/_ping", empty())?).await?;
        Res::Ok(res.status() == StatusCode::OK)
    };
    matches!(tokio::time::timeout(Duration::from_secs(5), probe).await, Ok(Ok(true)))
}

/// Every place an engine may listen, the most likely first. Colima can run several machines, each with a folder.
fn sockets(home: &str, chosen: Option<String>, mut machines: Vec<String>) -> Vec<String> {
    machines.sort();
    let mut all: Vec<String> = chosen.and_then(|h| h.strip_prefix("unix://").map(str::to_owned)).into_iter().collect();
    all.extend([".docker/run/docker.sock", ".orbstack/run/docker.sock", ".colima/default/docker.sock"].map(|p| format!("{home}/{p}")));
    all.extend(machines.iter().map(|m| format!("{home}/.colima/{m}/docker.sock")));
    all.extend([format!("{home}/.rd/docker.sock"), "/var/run/docker.sock".into()]);
    let mut seen = std::collections::HashSet::new();
    all.retain(|s| seen.insert(s.clone()));
    all
}

async fn find_engine() -> Option<String> {
    let ours = crate::sock();
    let machines = std::fs::read_dir(format!("{}/.colima", platform::home())).into_iter().flatten().filter_map(|d| d.ok()?.file_name().into_string().ok()).collect();
    for socket in sockets(&platform::home(), std::env::var("DOCKER_HOST").ok(), machines) {
        if socket != ours && ping(&socket).await {
            return Some(socket);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_every_colima_machine() {
        let machines = || vec!["work".to_owned(), "default".to_owned()];
        let found = sockets("/h", Some("unix:///mine.sock".into()), machines());
        assert_eq!(found[0], "/mine.sock");
        assert_eq!(found.iter().filter(|s| s.contains("/default/")).count(), 1);
        assert!(found.contains(&"/h/.colima/work/docker.sock".to_owned()));
        assert!(!sockets("/h", Some("tcp://1.2.3.4:2375".into()), machines()).iter().any(|s| s.contains("1.2.3.4")));
    }
}
