//! The background service: runs the engine or connects to one, and speeds up health checks.
//! What differs between the systems is in `backend`: where the engine is, and how to reach volumes.
use crate::{Config, Res, backend, backups, detour, http::*, insight, names, platform};
use http_body_util::{BodyExt, Limited};
use hyper::{Method, Request, Response, StatusCode, Uri, body::Incoming, header};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub struct Engine {
    pub cfg: Config,
    pub state: backend::State,
}

impl Engine {
    pub fn new(cfg: Config) -> Arc<Self> {
        Arc::new(Engine { state: backend::state(&cfg), cfg })
    }

    pub async fn call(&self, method: Method, path: &str, body: Value) -> Res<Response<Incoming>> {
        let body = if body.is_null() { empty() } else { full(body.to_string()) };
        checked(send(self.dial().await?, request(method, path, body)?).await?).await
    }

    pub async fn get(&self, path: &str) -> Res<Value> {
        json_body(self.call(Method::GET, path, Value::Null).await?).await
    }

    pub async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        let path = req.uri().path().to_owned();
        if path == "/_cr8/status" {
            return reply(&json!({ "EngineRunning": self.running().await, "DataRoot": self.cfg.data_root, "Attached": self.attached().await }));
        }
        if path == "/_cr8/page" {
            // Only our own engine serves its ports in this program.
            return if self.attached().await { fail(StatusCode::NOT_FOUND, "this engine opens its ports itself") } else { detour::answer(req).await.unwrap_or_else(|e| fail(StatusCode::BAD_REQUEST, e)) };
        }
        if path == "/_cr8/names" {
            // Not in the machine on a Mac or Windows Home, because browsers are out here.
            return names::answer(&self, req.method(), req.uri()).await.map_or_else(|e| fail(StatusCode::CONFLICT, e), |v| reply(&v));
        }
        if path.starts_with("/_cr8/backups") {
            // Here as well, because the folder they go to is on this computer.
            return backups::answer(&self, req).await;
        }
        // What only one system knows. It gives back what it leaves to us.
        let req = match platform::before(&self, req).await {
            Ok(answer) => return answer,
            Err(req) => *req,
        };
        let done = |r: Res<()>| match r {
            Ok(()) => reply(&json!("ok")),
            Err(e) => fail(StatusCode::CONFLICT, e),
        };
        match (req.method().as_str(), path.as_str()) {
            ("POST", "/_cr8/engine/start") => done(self.ensure().await),
            ("POST", "/_cr8/engine/stop") if self.attached().await => fail(StatusCode::CONFLICT, "this engine is managed by the system, not by Cr8"),
            ("POST", "/_cr8/engine/stop") => {
                self.stop().await;
                done(Ok(()))
            }
            ("POST", "/_cr8/volumes/rename") => done(self.volume_rename(req.uri()).await),
            ("POST", "/_cr8/networks/move") => {
                // In a task of its own, so that closing the window does not stop it halfway.
                let (name, subnet) = (query(req.uri(), "name"), query(req.uri(), "subnet"));
                done(tokio::spawn(async move { network_move(&name, &subnet).await }).await.unwrap_or_else(|e| Err(e.into())))
            }
            ("POST", "/_cr8/volumes/import") => done(self.volume_import(req).await),
            // For the window. These ask this same service for what they need.
            ("GET", "/_cr8/ready") => reply(&json!(insight::ready_times().await)),
            ("GET", "/_cr8/why") => insight::why(&query(req.uri(), "id")).await.map_or_else(|e| fail(StatusCode::CONFLICT, e), |r| reply(&json!(r))),
            ("GET", "/_cr8/junk") => insight::find_junk(true, true).await.map_or_else(|e| fail(StatusCode::BAD_GATEWAY, e), |j| reply(&json!(j))),
            ("POST", "/_cr8/junk") => remove_junk(req).await.unwrap_or_else(|e| fail(StatusCode::BAD_REQUEST, e)),
            ("GET", "/_cr8/volumes/export") => self.volume_export(req.uri()).await.unwrap_or_else(|e| fail(StatusCode::CONFLICT, e)),
            ("GET", "/_cr8/volumes/files") => self.volume_files(req.uri()).await.map_or_else(|e| fail(StatusCode::CONFLICT, e), |v| reply(&v)),
            ("GET", "/_cr8/volumes/file") => self.volume_file(req.uri()).await.unwrap_or_else(|e| fail(StatusCode::CONFLICT, e)),
            _ => self.pass(req, &path).await.unwrap_or_else(|e| fail(StatusCode::BAD_GATEWAY, e)),
        }
    }

    async fn pass(&self, req: Request<Incoming>, path: &str) -> Res<Response<Body>> {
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
        forward(self.dial().await?, Request::from_parts(head, body)).await
    }

    /// Returns the folder of a plain local volume.
    pub async fn local_volume(&self, name: &str, must_be_free: bool) -> Res<Value> {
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

    pub async fn create_volume(&self, name: &str, labels: &Value) -> Res<Value> {
        valid_volume(name)?;
        if self.get(&format!("/volumes/{name}")).await.is_ok() {
            return Err(format!("volume {name} already exists").into());
        }
        json_body(self.call(Method::POST, "/volumes/create", json!({ "Name": name, "Labels": labels })).await?).await
    }

    pub async fn remove_volume(&self, name: &str) -> Res<()> {
        self.call(Method::DELETE, &format!("/volumes/{name}"), Value::Null).await.map(drop)
    }

    async fn volume_rename(self: &Arc<Self>, uri: &Uri) -> Res<()> {
        let (from, to) = (query(uri, "from"), query(uri, "to"));
        let old = self.local_volume(&from, true).await?;
        let new = self.create_volume(&to, &old["Labels"]).await?;
        if let Err(e) = self.move_volume(&old, &new).await {
            let _ = self.remove_volume(&to).await;
            return Err(format!("nothing was changed: {e}").into());
        }
        // Not every engine has snapshots.
        let _ = self.call(Method::POST, &format!("/_cr8/snapshots/{}/rename?to={}", enc(&from), enc(&to)), Value::Null).await;
        self.remove_volume(&from).await.map_err(|e| format!("the data is now in {to}, but the volume {from} could not be removed: {e}").into())
    }
}

/// Gives a network another range of addresses, which Docker cannot. It is made again under the same name, with the same
/// containers in it. Those that run are stopped for that, because their ports lead to an address. Empty: any free range.
async fn network_move(name: &str, subnet: &str) -> Res<()> {
    let old = get(&format!("/networks/{}", enc(name))).await?;
    let name = old["Name"].as_str().unwrap_or(name).to_owned();
    if ["bridge", "host", "none", "nat"].contains(&name.as_str()) {
        return Err(format!("{name} is there by default and cannot be changed. Put the containers into a network of their own").into());
    }
    let list = get(&format!("/containers/json?all=1&filters={}", enc(&json!({ "network": [name] }).to_string()))).await?;
    let mut members = vec![];
    for id in list.as_array().into_iter().flatten().filter_map(|c| c["Id"].as_str()) {
        let c = get(&format!("/containers/{id}/json")).await?;
        let end = &c["NetworkSettings"]["Networks"][&name];
        let called = c["Name"].as_str().unwrap_or("").trim_start_matches('/').to_owned();
        if end.is_null() {
            continue; // the filter of some engines also finds names that only begin like this one
        }
        if let Some(ip) = end["IPAMConfig"]["IPv4Address"].as_str().filter(|ip| !ip.is_empty()) {
            return Err(format!("{called} has the fixed address {ip} there. Disconnect it first, and connect it again after the change").into());
        }
        let running = c["State"]["Running"] == true;
        if running && c["HostConfig"]["AutoRemove"] == true {
            return Err(format!("{called} was started with --rm, so it would be deleted when it stops for this. Stop it first").into());
        }
        members.push((id.to_owned(), called, json!({ "Aliases": end["Aliases"] }), running));
    }
    let body = |name: &str, config: Value| json!({ "Name": name, "Driver": old["Driver"], "Internal": old["Internal"], "Attachable": old["Attachable"], "EnableIPv6": old["EnableIPv6"], "Options": old["Options"], "Labels": old["Labels"], "IPAM": { "Driver": "default", "Config": config } });
    let wanted = if subnet.is_empty() { json!([]) } else { json!([{ "Subnet": subnet }]) };
    // Whatever is wrong with the range shows here, before anything is touched.
    let trial = format!("{name}-new-range");
    post("/networks/create", body(&trial, wanted)).await?;
    let found = get(&format!("/networks/{}", enc(&trial))).await;
    call(Method::DELETE, &format!("/networks/{}", enc(&trial)), empty()).await?;
    let new = json!([{ "Subnet": found?["IPAM"]["Config"][0]["Subnet"] }]);

    let mut problems = vec![];
    let stops: Vec<_> = members.iter().filter(|m| m.3).map(|m| (m.1.clone(), format!("/containers/{}/stop", m.0))).map(|(called, path)| tokio::spawn(async move { post(&path, Value::Null).await.map_err(|e| format!("{called}: {e}")) })).collect();
    for s in stops {
        if let Err(e) = s.await? {
            problems.push(e);
        }
    }
    let swap = async {
        if !problems.is_empty() {
            return Err(problems.join("\n").into());
        }
        let mut left = vec![];
        let remove = async {
            for m in &members {
                post(&format!("/networks/{}/disconnect", enc(&name)), json!({ "Container": m.0, "Force": true })).await?;
                left.push(m);
            }
            call(Method::DELETE, &format!("/networks/{}", enc(&name)), empty()).await.map(drop)
        };
        let mut result = remove.await;
        if result.is_ok() {
            result = post("/networks/create", body(&name, new)).await;
            if result.is_err() {
                post("/networks/create", body(&name, old["IPAM"]["Config"].clone())).await?;
            }
        }
        // Also when it failed, because they were in it before.
        for m in left {
            if let Err(e) = post(&format!("/networks/{}/connect", enc(&name)), json!({ "Container": m.0, "EndpointConfig": m.2 })).await {
                result = Err(format!("{}: {e}", m.1).into());
            }
        }
        result
    };
    let result: Res<()> = swap.await;
    let mut problems: Vec<String> = result.err().map(|e| e.to_string()).into_iter().collect();
    // The oldest first: a project makes its containers in the order they need each other.
    for m in members.iter().rev().filter(|m| m.3) {
        if let Err(e) = post(&format!("/containers/{}/start", m.0), Value::Null).await {
            problems.push(format!("{} does not start again: {e}", m.1));
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(problems.join("\n").into()) }
}

async fn remove_junk(req: Request<Incoming>) -> Res<Response<Body>> {
    let items: Vec<insight::Junk> = serde_json::from_slice(&Limited::new(req.into_body(), 4 << 20).collect().await?.to_bytes())?;
    let (freed, problems) = insight::remove_junk(&items).await;
    Ok(reply(&json!({ "freed": freed, "problems": problems })))
}

pub fn valid_volume(name: &str) -> Res<()> {
    let ok = name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
    if ok { Ok(()) } else { Err(format!("{name:?} is not a valid volume name").into()) }
}

/// No more files of one folder than this are listed.
pub const MOST_FILES: usize = 10_000;

/// Takes a path in a volume apart. What is left cannot lead out of it, except through links, which the caller must not follow.
pub fn path_parts(path: &str) -> Res<Vec<String>> {
    let parts: Vec<String> = path.split('/').filter(|p| !p.is_empty()).map(str::to_owned).collect();
    let bad = |p: &String| p == "." || p == ".." || p.contains('\0') || cfg!(windows) && p.contains(['\\', ':']);
    if parts.iter().any(bad) { Err(format!("{path:?} is not a path in a volume").into()) } else { Ok(parts) }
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
    platform::serving(&engine)?;
    names::resume(&engine);
    backups::resume(&engine);
    // Containers with a restart policy must come back after a reboot.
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
                    tokio::spawn(platform::visit(serve_connection(io, move |req| {
                        platform::on_request();
                        e.clone().handle(req)
                    })));
                }
                Err(err) => {
                    eprintln!("accept: {err}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    };
    tokio::select! { () = accept => {}, () = stop => {} }
    platform::closing();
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
        assert_eq!(path_parts("/a//b c/").unwrap(), ["a", "b c"]);
        assert!(path_parts("").unwrap().is_empty());
        for bad in ["..", "a/../b", "./a", "a\0b"] {
            assert!(path_parts(bad).is_err(), "{bad}");
        }
        assert_eq!(path_parts(r"C:\Windows").is_err(), cfg!(windows));
        let nasty = "a b&c=d/ü%";
        assert_eq!(query(&format!("/x?name={}&z=1", enc(nasty)).parse().unwrap(), "name"), nasty);
    }

    /// The whole path a docker command takes: client, our socket, proxy, engine, and back.
    #[test]
    fn proxy_end_to_end() {
        #[cfg(unix)]
        if !crate::app::alone() {
            return;
        }
        crate::runtime().block_on(async {
            let base = std::env::temp_dir().join(format!("cr8-test-{}", std::process::id()));
            let path = |n: &str| if cfg!(windows) { format!(r"\\.\pipe\cr8-test-{}-{n}", std::process::id()) } else { format!("{}-{n}", base.display()) };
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
            let engine = Engine::new(Config { data_root: base.clone(), owner: owner.clone(), attach: path("engine"), ..Default::default() });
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
            io.shutdown().await.unwrap(); // like `echo hi | cr8 run -i ...`
            let mut out = String::new();
            tokio::time::timeout(Duration::from_secs(10), io.read_to_string(&mut out)).await.expect("the end of input was lost").unwrap();
            assert_eq!(out, "got 300000");
            for n in ["engine", "front"] {
                let _ = std::fs::remove_file(path(n)); // Unix sockets stay behind; pipes do not
            }
        });
    }
}
