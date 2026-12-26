//! The background service: wakes the engine on demand, puts it to sleep when idle, speeds up health checks.
#[cfg(unix)]
use crate::{first, install_dir, tool_name};
use crate::{Config, Res, http::*, platform};
use http_body_util::{BodyExt, Limited, channel::Channel};
use hyper::{Method, Request, Response, StatusCode, Uri, body::Incoming, header};
use serde_json::{Value, json};
#[cfg(unix)]
use std::path::PathBuf;
use std::{
    process::Stdio,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Mutex,
};

#[cfg(unix)]
use tokio::process::Child;

pub struct Engine {
    pub cfg: Config,
    #[cfg(unix)]
    child: Mutex<Option<Child>>,
    #[cfg(windows)]
    native: Mutex<Option<Arc<crate::native::Native>>>,
    inflight: AtomicUsize,
    last_use: StdMutex<Instant>,
}

/// Counts a request until its last byte is through.
struct InUse(Arc<Engine>);
impl Drop for InUse {
    fn drop(&mut self) {
        *self.0.last_use.lock().unwrap() = Instant::now();
        self.0.inflight.fetch_sub(1, SeqCst);
    }
}

#[cfg(unix)]
fn alive(child: &mut Option<Child>) -> bool {
    child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
}

/// Linux: Docker's engine runs as a separate program that we start and stop.
#[cfg(unix)]
impl Engine {
    fn socket(&self) -> String {
        first(&self.cfg.attach, &platform::engine_socket()).to_owned()
    }

    fn log_path(&self) -> PathBuf {
        self.cfg.data_root.join("engine.log")
    }

    async fn running(&self) -> bool {
        !self.cfg.attach.is_empty() || alive(&mut *self.child.lock().await)
    }

    async fn dial(&self) -> Res<Box<dyn Io>> {
        self.ensure().await?;
        Ok(Box::new(platform::dial(&self.socket()).await?))
    }

    /// Starts the engine if it is asleep and waits until it answers.
    pub async fn ensure(&self) -> Res<()> {
        if !self.cfg.attach.is_empty() {
            return Ok(());
        }
        let mut child = self.child.lock().await;
        if alive(&mut child) {
            return Ok(());
        }
        std::fs::create_dir_all(&self.cfg.data_root)?;
        let log = std::fs::File::create(self.log_path())?;
        let bin = install_dir().join("engine");
        let mut path = vec![bin.clone()];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
        let mut cmd = Command::new(bin.join(tool_name("dockerd")));
        cmd.args(platform::engine_args(&self.cfg)).env("PATH", std::env::join_paths(path)?).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
        platform::hide_window(&mut cmd);
        let t0 = Instant::now();
        *child = Some(cmd.spawn().map_err(|e| format!("the engine could not start: {e}"))?);
        while t0.elapsed() < Duration::from_secs(60) {
            tokio::time::sleep(Duration::from_millis(25)).await;
            if !alive(&mut child) {
                return Err(format!("the engine stopped while starting. Last log lines:\n{}", self.log_tail()).into());
            }
            if ping(&self.socket()).await {
                eprintln!("engine ready in {:?}", t0.elapsed());
                return Ok(());
            }
        }
        child.as_mut().unwrap().kill().await?;
        Err(format!("the engine did not answer within 60 seconds. Last log lines:\n{}", self.log_tail()).into())
    }

    fn log_tail(&self) -> String {
        let text = String::from_utf8_lossy(&std::fs::read(self.log_path()).unwrap_or_default()).into_owned();
        let lines: Vec<_> = text.trim().lines().collect();
        lines[lines.len().saturating_sub(6)..].join("\n")
    }

    pub async fn stop(&self) {
        let mut child = self.child.lock().await;
        if !alive(&mut child) {
            return;
        }
        let c = child.as_mut().unwrap();
        platform::interrupt(c.id().unwrap());
        if tokio::time::timeout(Duration::from_secs(20), c.wait()).await.is_err() {
            let _ = c.kill().await;
        }
        *child = None;
        eprintln!("engine stopped");
    }
}

/// Windows: our own engine lives inside this service. It is small enough to stay awake.
#[cfg(windows)]
impl Engine {
    async fn running(&self) -> bool {
        !self.cfg.attach.is_empty() || self.native.lock().await.is_some()
    }

    async fn native(&self) -> Res<Arc<crate::native::Native>> {
        let mut slot = self.native.lock().await;
        if slot.is_none() {
            *slot = Some(crate::native::Native::open(self.cfg.data_root.clone())?);
        }
        Ok(slot.clone().unwrap())
    }

    pub async fn ensure(&self) -> Res<()> {
        if self.cfg.attach.is_empty() { self.native().await.map(drop) } else { Ok(()) }
    }

    async fn dial(&self) -> Res<Box<dyn Io>> {
        if !self.cfg.attach.is_empty() {
            return Ok(Box::new(platform::dial(&self.cfg.attach).await?));
        }
        let native = self.native().await?;
        let (ours, theirs) = tokio::io::duplex(256 << 10);
        tokio::spawn(serve_connection(theirs, move |req| native.clone().handle(req)));
        Ok(Box::new(ours))
    }

    pub async fn stop(&self) {
        let running = self.native.lock().await.take();
        if let Some(n) = running {
            n.close().await;
        }
    }
}

impl Engine {
    pub fn new(cfg: Config) -> Arc<Self> {
        Arc::new(Engine { cfg, #[cfg(unix)] child: Mutex::new(None), #[cfg(windows)] native: Mutex::new(None), inflight: AtomicUsize::new(0), last_use: StdMutex::new(Instant::now()) })
    }

    /// Puts the engine to sleep when nothing runs and nobody is using it.
    async fn idle_loop(self: Arc<Self>) {
        let limit = Duration::from_secs(self.cfg.idle_minutes * 60);
        if cfg!(windows) || limit.is_zero() || !self.cfg.attach.is_empty() {
            return;
        }
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let unused = || self.inflight.load(SeqCst) == 0 && self.last_use.lock().unwrap().elapsed() >= limit;
            if !unused() || !self.running().await {
                continue;
            }
            let Ok(info) = self.get("/info").await else { continue };
            let busy = info["ContainersRunning"].as_u64() != Some(0) || info["ContainersPaused"].as_u64() != Some(0) || info["Swarm"]["LocalNodeState"] == "active";
            if !busy && unused() {
                self.stop().await;
            }
        }
    }

    async fn call(&self, method: Method, path: &str, body: Value) -> Res<Response<Incoming>> {
        let body = if body.is_null() { empty() } else { full(body.to_string()) };
        checked(send(self.dial().await?, request(method, path, body)?).await?).await
    }

    async fn get(&self, path: &str) -> Res<Value> {
        json_body(self.call(Method::GET, path, Value::Null).await?).await
    }

    pub async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        let path = req.uri().path().to_owned();
        if path == "/_bd/status" {
            // Looking at the status must not keep the engine awake.
            return reply(&json!({ "EngineRunning": self.running().await, "DataRoot": self.cfg.data_root, "Attached": self.cfg.attach, "IdleMinutes": self.cfg.idle_minutes }));
        }
        self.inflight.fetch_add(1, SeqCst);
        let guard = InUse(self.clone());
        let done = |r: Res<()>| match r {
            Ok(()) => reply(&json!("ok")),
            Err(e) => fail(StatusCode::CONFLICT, e),
        };
        match (req.method().as_str(), path.as_str()) {
            ("POST", "/_bd/engine/start") => done(self.ensure().await),
            ("POST", "/_bd/engine/stop") if !self.cfg.attach.is_empty() => fail(StatusCode::CONFLICT, "this engine is managed by the system, not by BetterDocker"),
            ("POST", "/_bd/engine/stop") => {
                self.stop().await;
                done(Ok(()))
            }
            ("POST", "/_bd/volumes/rename") => done(self.volume_rename(req.uri()).await),
            ("POST", "/_bd/volumes/import") => done(self.volume_import(req).await),
            ("GET", "/_bd/volumes/export") => self.volume_export(req.uri(), guard).await.unwrap_or_else(|e| fail(StatusCode::CONFLICT, e)),
            _ => self.pass(req, &path, guard).await.unwrap_or_else(|e| fail(StatusCode::BAD_GATEWAY, e)),
        }
    }

    async fn pass(&self, req: Request<Incoming>, path: &str, guard: InUse) -> Res<Response<Body>> {
        let (mut head, body) = req.into_parts();
        let body = if head.method == Method::POST && is_create(path) {
            let raw = Limited::new(body, 16 << 20).collect().await?.to_bytes();
            let raw = match serde_json::from_slice::<Value>(&raw) {
                Ok(mut v) => {
                    let image = v["Image"].as_str().unwrap_or("").to_owned();
                    let inherited = self.get(&format!("/images/{image}/json")).await.map(|i| i["Config"]["Healthcheck"].clone()).unwrap_or_default();
                    if fast_health(&mut v, &inherited) { v.to_string().into() } else { raw }
                }
                Err(_) => raw,
            };
            head.headers.remove(header::TRANSFER_ENCODING);
            head.headers.insert(header::CONTENT_LENGTH, raw.len().into());
            full(raw)
        } else {
            stream(body)
        };
        forward(self.dial().await?, Request::from_parts(head, body), guard).await
    }

    /// Returns the folder of a plain local volume.
    async fn local_volume(&self, name: &str, must_be_free: bool) -> Res<Value> {
        valid_volume(name)?;
        let v = self.get(&format!("/volumes/{name}")).await?;
        if v["Driver"] != "local" || v["Options"].as_object().is_some_and(|o| !o.is_empty()) {
            return Err(format!("volume {name} uses a custom driver or mount options, which is not supported here").into());
        }
        let filter = enc(&json!({ "volume": [name] }).to_string());
        let users = self.get(&format!("/containers/json?all=1&filters={filter}")).await?;
        match users[0]["Names"][0].as_str() {
            Some(user) if must_be_free => Err(format!("volume {name} is used by container {}; remove that container first", user.trim_start_matches('/')).into()),
            _ => Ok(v),
        }
    }

    async fn create_volume(&self, name: &str, labels: &Value) -> Res<Value> {
        valid_volume(name)?;
        if self.get(&format!("/volumes/{name}")).await.is_ok() {
            return Err(format!("volume {name} already exists").into());
        }
        json_body(self.call(Method::POST, "/volumes/create", json!({ "Name": name, "Labels": labels })).await?).await
    }

    async fn remove_volume(&self, name: &str) -> Res<()> {
        self.call(Method::DELETE, &format!("/volumes/{name}"), Value::Null).await.map(drop)
    }

    /// Moves the data folder, so renaming is instant and never copies.
    async fn volume_rename(&self, uri: &Uri) -> Res<()> {
        let (from, to) = (query(uri, "from"), query(uri, "to"));
        let old = self.local_volume(&from, true).await?;
        let new = self.create_volume(&to, &old["Labels"]).await?;
        let (src, dst) = (mountpoint(&old)?, mountpoint(&new)?);
        // remove_dir only succeeds while the folder is empty.
        if let Err(e) = std::fs::remove_dir(&dst).and_then(|()| std::fs::rename(&src, &dst)) {
            let _ = std::fs::create_dir(&dst);
            let _ = self.remove_volume(&to).await;
            return Err(format!("nothing was changed: {e}").into());
        }
        self.remove_volume(&from).await.map_err(|e| format!("the data is now in {to}, but the empty volume {from} could not be removed: {e}").into())
    }

    async fn volume_export(&self, uri: &Uri, guard: InUse) -> Res<Response<Body>> {
        let dir = mountpoint(&self.local_volume(&query(uri, "name"), false).await?)?;
        let mut cmd = Command::new(platform::TAR);
        cmd.args(["-czf", "-", "-C"]).arg(dir).arg(".").stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        platform::hide_window(&mut cmd);
        let mut tar = cmd.spawn()?;
        let mut out = tar.stdout.take().unwrap();
        let (mut tx, body) = Channel::<_, crate::Error>::new(4);
        tokio::spawn(async move {
            let _guard = guard;
            loop {
                let mut buf = Vec::with_capacity(65536);
                match out.read_buf(&mut buf).await {
                    Ok(0) => break,
                    Ok(_) if tx.send_data(buf.into()).await.is_ok() => {}
                    _ => return tx.abort("export interrupted".into()),
                }
            }
            // An aborted body reaches the client as an error, never as a short but valid-looking file.
            if !tar.wait().await.is_ok_and(|s| s.success()) {
                tx.abort("tar failed".into());
            }
        });
        Ok(Response::new(body.boxed_unsync()))
    }

    async fn volume_import(&self, req: Request<Incoming>) -> Res<()> {
        let name = query(req.uri(), "name");
        let v = self.create_volume(&name, &Value::Null).await?;
        let unpack = async {
            let mut cmd = Command::new(platform::TAR);
            cmd.args(["-xzf", "-", "-C"]).arg(mountpoint(&v)?).stdin(Stdio::piped()).stderr(Stdio::piped());
            platform::hide_window(&mut cmd);
            let mut tar = cmd.spawn()?;
            let mut stdin = tar.stdin.take().unwrap();
            let mut body = req.into_body();
            while let Some(frame) = body.frame().await {
                if let Ok(data) = frame?.into_data()
                    && stdin.write_all(&data).await.is_err()
                {
                    break; // tar gave up; its own message below says why
                }
            }
            drop(stdin);
            let out = tar.wait_with_output().await?;
            if out.status.success() { Ok(()) } else { Err(crate::Error::from(String::from_utf8_lossy(&out.stderr).trim().to_owned())) }
        };
        if let Err(e) = unpack.await {
            let _ = self.remove_volume(&name).await;
            return Err(format!("import failed and the new volume was removed: {e}").into());
        }
        Ok(())
    }
}

fn mountpoint(v: &Value) -> Res<String> {
    Ok(v["Mountpoint"].as_str().filter(|m| !m.is_empty()).ok_or("the engine did not say where the volume is")?.to_owned())
}

fn valid_volume(name: &str) -> Res<()> {
    let ok = name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
    if ok { Ok(()) } else { Err(format!("{name:?} is not a valid volume name").into()) }
}

#[cfg_attr(windows, allow(dead_code))]
pub async fn ping(socket: &str) -> bool {
    let probe = async {
        let res = send(platform::dial(socket).await?, request(Method::GET, "/_ping", empty())?).await?;
        Res::Ok(res.status() == StatusCode::OK)
    };
    matches!(tokio::time::timeout(Duration::from_secs(5), probe).await, Ok(Ok(true)))
}

/// Container creation, for API versions that know StartInterval (1.44 and later).
fn is_create(path: &str) -> bool {
    match path.strip_suffix("/containers/create") {
        Some("") => true,
        Some(v) => v.strip_prefix("/v1.").and_then(|m| m.parse::<u32>().ok()).is_some_and(|m| m >= 44),
        None => false,
    }
}

/// Makes Docker probe a new container every second until it is healthy.
/// By default the first probe only runs after a full interval (30 s), and everything that depends on
/// the container waits for it. The extra probes happen inside a start period, so their failures never
/// count, and settings the user chose are kept. Returns whether anything changed.
fn fast_health(req: &mut Value, inherited: &Value) -> bool {
    const SECOND: i64 = 1_000_000_000;
    let mut h = req["Healthcheck"].as_object().cloned().unwrap_or_default();
    let has_test = |h: &serde_json::Map<String, Value>| h.get("Test").and_then(Value::as_array).is_some_and(|t| !t.is_empty());
    let num = |h: &serde_json::Map<String, Value>, k: &str| h.get(k).and_then(Value::as_i64).unwrap_or(0);
    if !has_test(&h) {
        for (k, v) in inherited.as_object().into_iter().flatten() {
            if k == "Test" || num(&h, k) == 0 {
                h.insert(k.clone(), v.clone());
            }
        }
    }
    let interval = match num(&h, "Interval") {
        0 => 30 * SECOND,
        n => n,
    };
    if !has_test(&h) || h["Test"][0] == "NONE" || num(&h, "StartInterval") != 0 || interval <= SECOND {
        return false;
    }
    h.insert("StartInterval".into(), SECOND.into());
    if num(&h, "StartPeriod") == 0 {
        h.insert("StartPeriod".into(), interval.into());
    }
    req["Healthcheck"] = h.into();
    true
}

/// Runs the service until `stop` resolves.
pub async fn serve(cfg: Config, stop: impl Future<Output = ()>) -> Res<()> {
    let engine = Engine::new(cfg);
    let mut listener = platform::Listener::bind(&crate::sock(), &engine.cfg.owner)?;
    tokio::spawn(engine.clone().idle_loop());
    // Containers with a restart policy must come back after a reboot; idle_loop stops the engine if there are none.
    let e = engine.clone();
    tokio::spawn(async move {
        if let Err(err) = e.ensure().await {
            eprintln!("{err}");
        }
    });
    let accept = async {
        loop {
            match listener.accept().await {
                Ok(io) => {
                    let e = engine.clone();
                    tokio::spawn(serve_connection(io, move |req| e.clone().handle(req)));
                }
                Err(err) => {
                    eprintln!("accept: {err}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    };
    tokio::select! { () = accept => {}, () = stop => {} }
    engine.stop().await;
    Ok(())
}

pub async fn serve_connection<F, Fut>(io: impl Io, handler: F)
where
    F: Fn(Request<Incoming>) -> Fut + Send + 'static,
    Fut: Future<Output = Response<Body>> + Send + 'static,
{
    let service = hyper::service::service_fn(move |req| {
        let answer = handler(req);
        async move { Ok::<_, std::convert::Infallible>(answer.await) }
    });
    let _ = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(io), service).with_upgrades().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_health_only_helps() {
        let s = 1_000_000_000i64;
        let img = json!({ "Test": ["CMD", "ok"], "Interval": 20 * s, "Retries": 7 });
        let none = Value::Null;
        // (request, image health check, expected StartPeriod and StartInterval, or None for "left alone")
        let cases = [
            (json!({}), &none, None),
            (json!({ "Healthcheck": { "Test": ["CMD", "x"] } }), &none, Some((30 * s, s))),
            (json!({}), &img, Some((20 * s, s))),
            (json!({ "Healthcheck": null }), &img, Some((20 * s, s))),
            (json!({ "Healthcheck": { "Test": ["CMD", "x"], "StartPeriod": 5 * s } }), &none, Some((5 * s, s))),
            (json!({ "Healthcheck": { "Test": ["CMD", "x"], "StartInterval": 2 * s } }), &none, None),
            (json!({ "Healthcheck": { "Test": ["NONE"] } }), &img, None),
            (json!({ "Healthcheck": { "Test": ["CMD", "x"], "Interval": s } }), &none, None),
            (json!({ "Healthcheck": { "Interval": 9 * s } }), &img, Some((9 * s, s))),
        ];
        for (mut req, image, want) in cases {
            let before = req.clone();
            let changed = fast_health(&mut req, image);
            assert_eq!(changed, want.is_some(), "{before}");
            match want {
                Some((period, every)) => {
                    assert_eq!(req["Healthcheck"]["StartPeriod"], period, "{before}");
                    assert_eq!(req["Healthcheck"]["StartInterval"], every, "{before}");
                }
                None => assert_eq!(req["Healthcheck"], before["Healthcheck"], "{before}"),
            }
        }
    }

    #[test]
    fn paths_and_names() {
        assert!(is_create("/containers/create") && is_create("/v1.57/containers/create"));
        assert!(!is_create("/v1.43/containers/create") && !is_create("/v1.57/containers/x/start"));
        assert!(valid_volume("pg_data-1.2").is_ok());
        for bad in ["", "../etc", "a/b", ".x", "a b"] {
            assert!(valid_volume(bad).is_err(), "{bad}");
        }
        let nasty = "a b&c=d/ü%";
        assert_eq!(query(&format!("/x?name={}&z=1", enc(nasty)).parse().unwrap(), "name"), nasty);
    }

    /// The whole path a docker command takes: client, our socket, proxy, engine, and back.
    #[test]
    fn proxy_end_to_end() {
        crate::runtime().block_on(async {
            let base = std::env::temp_dir().join(format!("bd-test-{}", std::process::id()));
            let path = |n: &str| if cfg!(windows) { format!(r"\\.\pipe\bd-test-{}-{n}", std::process::id()) } else { format!("{}-{n}", base.display()) };
            let owner = platform::current_owner();
            // A stand-in engine: echoes created containers, and answers an upgraded stream only after its input ends.
            let mut fake = platform::Listener::bind(&path("engine"), &owner).unwrap();
            tokio::spawn(async move {
                loop {
                    let io = fake.accept().await.unwrap();
                    tokio::spawn(serve_connection(io, |mut req: Request<Incoming>| async move {
                        if req.uri().path().ends_with("/create") {
                            return Response::new(stream(req.into_body()));
                        }
                        if req.uri().path().starts_with("/images/") {
                            return reply(&json!({ "Config": { "Healthcheck": { "Test": ["CMD", "ok"] } } }));
                        }
                        let up = hyper::upgrade::on(&mut req);
                        tokio::spawn(async move {
                            let mut io = hyper_util::rt::TokioIo::new(up.await.unwrap());
                            let mut input = Vec::new();
                            io.read_to_end(&mut input).await.unwrap();
                            io.write_all(format!("got {}", input.len()).as_bytes()).await.unwrap();
                            io.shutdown().await.unwrap();
                        });
                        Response::builder().status(101).header("connection", "upgrade").header("upgrade", "tcp").body(empty()).unwrap()
                    }));
                }
            });
            let engine = Engine::new(Config { data_root: base.clone(), owner: owner.clone(), attach: path("engine"), idle_minutes: 0 });
            let mut front = platform::Listener::bind(&path("front"), &owner).unwrap();
            assert!(platform::Listener::bind(&path("front"), &owner).is_err(), "two services must not share a socket");
            let e = engine.clone();
            tokio::spawn(async move {
                loop {
                    let (io, e) = (front.accept().await.unwrap(), e.clone());
                    tokio::spawn(serve_connection(io, move |r| e.clone().handle(r)));
                }
            });

            let ask = async |req| send(platform::dial(&path("front")).await.unwrap(), req).await.unwrap();
            let made = json_body(ask(request(Method::POST, "/v1.57/containers/create", full(r#"{"Image":"a"}"#)).unwrap()).await).await.unwrap();
            assert_eq!(made["Healthcheck"]["StartInterval"], 1_000_000_000);

            let mut req = request(Method::POST, "/exec/x/start", empty()).unwrap();
            req.headers_mut().insert("connection", "Upgrade".parse().unwrap());
            req.headers_mut().insert("upgrade", "tcp".parse().unwrap());
            let mut res = ask(req).await;
            assert_eq!(res.status(), 101);
            let mut io = hyper_util::rt::TokioIo::new(hyper::upgrade::on(&mut res).await.unwrap());
            io.write_all(&vec![b'x'; 300_000]).await.unwrap();
            io.shutdown().await.unwrap(); // like `echo hi | bd run -i ...`
            let mut out = String::new();
            tokio::time::timeout(Duration::from_secs(10), io.read_to_string(&mut out)).await.expect("the end of input was lost").unwrap();
            assert_eq!(out, "got 300000");
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(engine.inflight.load(SeqCst), 0, "a finished request must not keep the engine awake");
            for n in ["engine", "front"] {
                let _ = std::fs::remove_file(path(n)); // Unix sockets stay behind; pipes do not
            }
        });
    }
}
