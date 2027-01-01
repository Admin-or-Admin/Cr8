//! The part of the Docker Engine API that docker, compose and the window need, answered by our own engine.
use super::*;
use crate::http::{Body, dec, empty, fail, full, query, reply};
use http_body_util::BodyExt;
use hyper::{Method, Request, Response, header};
use hyper_util::rt::TokioIo;

const VERSION: &str = "1.47";
pub const ROOM: usize = 32;
/// How messages about missing features start.
const ENGINE: &str = "Cr8's Linux engine";
const DRIVER: &str = "overlay2";

/// The same for files that are read on the way. An error breaks the connection off, so that nobody takes half of it for the whole.
struct Parts(mpsc::Receiver<Res<Bytes>>);
impl hyper::body::Body for Parts {
    type Data = Bytes;
    type Error = crate::Error;
    fn poll_frame(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, crate::Error>>> {
        self.0.poll_recv(cx).map(|b| b.map(|b| b.map(hyper::body::Frame::data)))
    }
}
pub fn parts() -> (mpsc::Sender<Res<Bytes>>, Body) {
    let (tx, rx) = mpsc::channel(4); // these pieces are large
    (tx, Parts(rx).boxed_unsync())
}

/// A response body fed from elsewhere. The sender notices when the reader is gone.
struct Feed(mpsc::Receiver<Bytes>);
impl hyper::body::Body for Feed {
    type Data = Bytes;
    type Error = crate::Error;
    fn poll_frame(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, crate::Error>>> {
        self.0.poll_recv(cx).map(|b| b.map(|b| Ok(hyper::body::Frame::data(b))))
    }
}
pub fn feed() -> (mpsc::Sender<Bytes>, Body) {
    let (tx, rx) = mpsc::channel(ROOM);
    (tx, Feed(rx).boxed_unsync())
}
pub fn streaming(kind: &str, body: Body) -> Response<Body> {
    Response::builder().header(header::CONTENT_TYPE, kind).body(body).unwrap()
}
fn raw_type(tty: bool) -> &'static str {
    if tty { "application/vnd.docker.raw-stream" } else { "application/vnd.docker.multiplexed-stream" }
}
fn code(c: StatusCode) -> Response<Body> {
    Response::builder().status(c).body(empty()).unwrap()
}
fn created(v: &Value) -> Response<Body> {
    let mut r = reply(v);
    *r.status_mut() = StatusCode::CREATED;
    r
}

/// Docker's framing, in front of the data: which stream, then the length.
pub fn head(stream: u8, len: usize) -> [u8; 8] {
    let [a, b, c, d] = (len as u32).to_be_bytes();
    [stream, 0, 0, 0, a, b, c, d]
}

pub async fn json_in(req: Request<Body>) -> Api<Value> {
    let (mut body, mut raw) = (req.into_body(), vec![]);
    while let Some(frame) = body.frame().await {
        raw.extend(frame.map_err(bad)?.into_data().unwrap_or_default());
        if raw.len() > 16 << 20 {
            return Err(bad("the request is too large"));
        }
    }
    if raw.is_empty() { Ok(Value::Null) } else { Ok(serde_json::from_slice(&raw)?) }
}

/// Both forms the tools send: {"label":["a"]} and {"label":{"a":true}}.
struct Filters(HashMap<String, Vec<String>>);
impl Filters {
    fn read(req: &Request<Body>) -> Api<Self> {
        let raw = query(req.uri(), "filters");
        let v: Value = if raw.is_empty() { Value::Null } else { serde_json::from_str(&raw)? };
        let list = |v: &Value| v.as_object().map_or_else(|| strings(v), |o| o.keys().cloned().collect());
        Ok(Filters(v.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), list(v))).collect()))
    }
    fn any(&self, key: &str, f: impl Fn(&str) -> bool) -> bool {
        self.0.get(key).is_none_or(|l| l.is_empty() || l.iter().any(|w| f(w)))
    }
    fn labels(&self, labels: &Value) -> bool {
        let has = |w: &String| match w.split_once('=') {
            Some((k, v)) => labels[k] == v,
            None => labels.get(w).is_some(),
        };
        self.0.get("label").is_none_or(|l| l.iter().all(has)) && !self.0.get("label!").is_some_and(|l| l.iter().any(has))
    }
    /// For deleting: a condition we do not know must not end up deleting more than was asked for.
    fn only(self, known: &[&str]) -> Api<Self> {
        match self.0.keys().find(|k| !["label", "label!"].contains(&k.as_str()) && !known.contains(&k.as_str())) {
            Some(k) => Err(bad(format!("invalid filter '{k}'"))),
            None => Ok(self),
        }
    }
    /// The moment from "until=24h", "until=1712345678" or "until=2026-01-31T00:00:00Z", in nanoseconds.
    fn until(&self) -> Api<i64> {
        let Some(t) = self.0.get("until").and_then(|l| l.first()) else { return Ok(i64::MAX) };
        let since = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_nanos() as i64);
        let found = humantime::parse_duration(t).ok().map(|d| now() - d.as_nanos() as i64).or_else(|| moment(t)).or_else(|| humantime::parse_rfc3339_weak(t).ok().and_then(since));
        found.ok_or_else(|| bad(format!("invalid time '{t}': write it like 24h")))
    }
}

pub fn is_on(req: &Request<Body>, key: &str) -> bool {
    matches!(query(req.uri(), key).as_str(), "1" | "true" | "True")
}

/// Filters for names find a part of them, and with ^ and $ they look at the beginning and the end.
fn name_fits(name: &str, wanted: &str) -> bool {
    let (w, begins) = wanted.strip_prefix('^').map_or((wanted, false), |w| (w, true));
    let (w, ends) = w.strip_suffix('$').map_or((w, false), |w| (w, true));
    let w = w.strip_prefix('/').unwrap_or(w);
    match (begins, ends) {
        (true, true) => name == w,
        (true, false) => name.starts_with(w),
        (false, true) => name.ends_with(w),
        (false, false) => name.contains(w),
    }
}

/// "1712345678.5" or "" as nanoseconds.
fn moment(s: &str) -> Option<i64> {
    s.parse::<f64>().ok().filter(|t| *t > 0.0).map(|t| (t * 1e9) as i64)
}

fn ago(nanos: i64) -> String {
    crate::http::ago(nanos / 1_000_000_000)
}

fn status(m: &Meta) -> (&'static str, String) {
    if m.running {
        let up = ago(now() - m.started);
        return match m.health["Status"].as_str() {
            _ if m.paused => ("paused", format!("Up {up} (Paused)")),
            Some("starting") => ("running", format!("Up {up} (health: starting)")),
            Some(h) => ("running", format!("Up {up} ({h})")),
            None => ("running", format!("Up {up}")),
        };
    }
    if m.finished == 0 { ("created", "Created".into()) } else { ("exited", format!("Exited ({}) {} ago", m.exit_code, ago(now() - m.finished))) }
}

fn network(m: &Meta) -> Value {
    match m.host["NetworkMode"].as_str().unwrap_or("") {
        mode @ ("host" | "none") => json!({ mode: { "NetworkID": mode, "IPAddress": "", "Gateway": "", "MacAddress": "", "Aliases": null } }),
        _ => m.nets.clone().into(),
    }
}

const NETWORK_ID: &str = "bd0c4e5d7a1b4f0e9c55be77e2d0c4e2bd0c4e5d7a1b4f0e9c55be77e2d0c4e2";

impl Native {
    pub fn handle<B: hyper::body::Body<Data = Bytes, Error: Into<crate::Error>> + Send + 'static>(self: Arc<Self>, req: Request<B>) -> std::pin::Pin<Box<dyn Future<Output = Response<Body>> + Send>> {
        Box::pin(self.answer(req.map(|b| b.map_err(Into::into).boxed_unsync())))
    }

    async fn answer(self: Arc<Self>, req: Request<Body>) -> Response<Body> {
        let mut r = self.route(req).await.unwrap_or_else(|Fail(status, text)| if status == StatusCode::NOT_MODIFIED { code(status) } else { fail(status, text) });
        let h = r.headers_mut();
        h.insert("Api-Version", VERSION.parse().unwrap());
        h.insert("Ostype", OS.parse().unwrap());
        h.insert("Builder-Version", "1".parse().unwrap());
        h.insert("Docker-Experimental", "false".parse().unwrap());
        r
    }

    async fn route(self: &Arc<Self>, req: Request<Body>) -> Api<Response<Body>> {
        let raw = req.uri().path().to_owned();
        let versioned = raw.strip_prefix("/v1.").and_then(|r| r.split_once('/')).filter(|(v, _)| v.bytes().all(|b| b.is_ascii_digit()));
        let path: Vec<String> = versioned.map_or(raw.trim_start_matches('/'), |(_, rest)| rest).split('/').map(dec).collect();
        let parts: Vec<&str> = path.iter().map(String::as_str).collect();
        let uri = req.uri().clone();
        let q = |k: &str| query(&uri, k);
        let get = req.method() == Method::GET || req.method() == Method::HEAD;
        match (req.method().as_str(), &parts[..]) {
            (_, ["_ping"]) => Ok(Response::new(if req.method() == Method::HEAD { empty() } else { full("OK") })),
            ("GET", ["version"]) => Ok(reply(&version())),
            ("GET", ["info"]) => Ok(reply(&self.info())),
            ("GET", ["events"]) => self.watch_events(&req),
            ("GET", ["system", "df"]) => {
                let n = self.clone();
                Ok(reply(&blocking(move || Ok(n.usage())).await?))
            }
            ("POST", ["auth"]) => {
                let v = json_in(req).await?;
                let (host, login) = (v["serveraddress"].as_str().unwrap_or("").to_owned(), login(&v)?);
                blocking(move || Registry::check_login(&host, login)).await.map_err(|e| Fail(StatusCode::UNAUTHORIZED, e.to_string()))?;
                Ok(reply(&json!({ "Status": "Login Succeeded", "IdentityToken": "" })))
            }

            ("GET", ["containers", "json"]) => {
                let f = Filters::read(&req)?;
                let all = is_on(&req, "all") || f.0.contains_key("status");
                let limit = q("limit").parse().unwrap_or(usize::MAX);
                let mut list = self.list();
                list.reverse();
                let list: Vec<Value> = list.iter().filter(|c| self.shown(c, all, &f)).take(limit).map(|c| summary(c)).collect();
                Ok(reply(&json!(list)))
            }
            ("POST", ["containers", "create"]) => {
                let (name, arch) = (q("name"), wanted_arch(&q("platform"))?);
                let body = json_in(req).await?;
                // Then docker downloads the right one and asks again.
                if let Some(arch) = arch
                    && let image = body["Image"].as_str().unwrap_or("")
                    && self.image(image)?.config["architecture"] != arch
                {
                    return Err(missing(format!("No such image: {image} for {OS}/{arch}")));
                }
                let c = self.create(&name, body).await?;
                Ok(created(&json!({ "Id": c.id, "Warnings": [] })))
            }
            ("POST", ["containers", "prune"]) => {
                let f = Filters::read(&req)?.only(&["until"])?;
                let (mut gone, mut freed, until) = (vec![], 0, f.until()?);
                for c in self.list().iter().filter(|c| !c.running() && c.meta().created < until && f.labels(&c.meta().config["Labels"])) {
                    let d = c.disk();
                    let size = blocking(move || Ok(layer::disk_size(&d))).await?;
                    if self.remove(c, false).await.is_ok() {
                        gone.push(c.id.clone());
                        freed += size;
                    }
                }
                Ok(reply(&json!({ "ContainersDeleted": gone, "SpaceReclaimed": freed })))
            }
            ("POST", ["_cr8", "containers", id, "edit"]) => {
                let c = self.find(id)?;
                self.edit(&c, &json_in(req).await?).await?;
                Ok(reply(&json!("ok")))
            }
            (_, ["containers", id, "archive"]) if ["GET", "HEAD", "PUT"].contains(&req.method().as_str()) => {
                let c = self.find(id)?;
                self.archive(req, c).await
            }
            (_, ["containers", id, rest @ ..]) => {
                let c = self.find(id)?;
                self.container(req, c, rest, get).await
            }

            ("POST", ["exec", id, rest @ ..]) => {
                let e = self.execs.lock().unwrap().get(*id).cloned().ok_or_else(|| missing(format!("No such exec instance: {id}")))?;
                match rest {
                    ["start"] => self.exec_start(req, e).await,
                    ["resize"] => {
                        let (h, w, p) = (q("h").parse().unwrap_or(0), q("w").parse().unwrap_or(0), e.process.lock().unwrap().clone());
                        resize(p, h, w).await
                    }
                    _ => Err(missing("page not found")),
                }
            }
            ("GET", ["exec", id, "json"]) => {
                let e = self.execs.lock().unwrap().get(*id).cloned().ok_or_else(|| missing(format!("No such exec instance: {id}")))?;
                let (running, exit, pid) = *e.state.lock().unwrap();
                let cmd = strings(&e.config["Cmd"]);
                Ok(reply(&json!({ "ID": e.id, "ContainerID": e.container.id, "Running": running, "ExitCode": exit, "Pid": pid, "OpenStdin": e.config["AttachStdin"] == true, "OpenStdout": true, "OpenStderr": true, "CanRemove": !running, "DetachKeys": "",
                    "ProcessConfig": { "tty": e.config["Tty"] == true, "entrypoint": cmd.first(), "arguments": cmd.get(1..), "privileged": false } })))
            }

            ("GET", ["images", "json"]) => {
                let f = Filters::read(&req)?;
                let images = self.images.lock().unwrap().clone();
                let named = |t: &str, w: &str| t == w || t.rsplit_once(':').is_some_and(|(name, _)| name == w);
                let hit = |i: &Image| f.any("reference", |w| i.tags.iter().any(|t| named(t, w))) && f.any("dangling", |w| (w == "true" || w == "1") == i.tags.is_empty()) && f.labels(&i.config["config"]["Labels"]);
                let shown = images.iter().filter(|i| hit(i)).map(|i| {
                    let mut v = self.image_summary(i, None);
                    // Someone who asks for a name wants only that name.
                    v["RepoTags"] = json!(i.tags.iter().filter(|t| f.any("reference", |w| named(t, w))).collect::<Vec<_>>());
                    v
                });
                Ok(reply(&json!(shown.collect::<Vec<_>>())))
            }
            ("POST", ["images", "create"]) => {
                let (name, tag) = (q("fromImage"), q("tag"));
                if name.is_empty() {
                    return self.import_files(req).await;
                }
                let arch = wanted_arch(&q("platform"))?;
                let full_name = if tag.is_empty() || name.contains('@') { name } else if tag.starts_with("sha256:") { format!("{name}@{tag}") } else { format!("{name}:{tag}") };
                let login = login_in(&req)?;
                let name = Ref::parse(&full_name).map_err(bad)?;
                let (tx, body) = feed();
                let n = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = n.pull(name, login, arch, tx.clone()).await {
                        let text = e.to_string();
                        let _ = tx.send(Bytes::from(format!("{}\r\n", json!({ "errorDetail": { "message": text }, "error": text })))).await;
                    }
                });
                Ok(streaming("application/json", body))
            }
            ("POST", ["images", "prune"]) => {
                let f = Filters::read(&req)?.only(&["dangling", "until"])?;
                let (everything, until) = (!f.any("dangling", |w| w == "true" || w == "1"), f.until()?);
                let before = self.layers_size();
                let mut out = vec![];
                let images = self.images.lock().unwrap().clone();
                for i in images {
                    let used = self.list().iter().any(|c| c.meta.lock().unwrap().needs(&i.id));
                    if !used && (everything || i.tags.is_empty()) && created_at(&i) * 1_000_000_000 < until && f.labels(&i.config["config"]["Labels"]) {
                        out.extend(self.remove_image(&i.id, true).await.unwrap_or_default());
                    }
                }
                Ok(reply(&json!({ "ImagesDeleted": out, "SpaceReclaimed": before.saturating_sub(self.layers_size()) })))
            }
            ("GET", ["images", "get"]) => self.save_archive(req.uri().query().unwrap_or("").split('&').filter_map(|kv| kv.strip_prefix("names=")).flat_map(|n| dec(n).split(',').map(str::to_owned).collect::<Vec<_>>()).collect()),
            ("GET", ["images", name @ .., "get"]) => self.save_archive(vec![name.join("/")]),
            ("POST", ["images", "load"]) => self.load(req).await,
            ("POST", ["images", name @ .., "push"]) => self.push(&name.join("/"), &q("tag"), login_in(&req)?),
            ("GET", ["_cr8", "traffic"]) => {
                let n = self.clone();
                Ok(reply(&json!(blocking(move || n.traffic()).await?)))
            }
            ("GET", ["_cr8", "devices"]) => {
                let n = self.clone();
                Ok(reply(&blocking(move || Ok(n.show_devices())).await?))
            }
            ("POST", ["_cr8", "devices"]) => Ok(created(&self.add_device(&q("id"), &q("name"), &q("title"))?)),
            ("DELETE", ["_cr8", "devices", name]) => self.remove_device(name).await.map(|()| reply(&json!("ok"))),
            ("POST", ["_cr8", "devices", name, "connect"]) => self.connect_device(name, &q("container"), true).await.map(|()| reply(&json!("ok"))),
            ("POST", ["_cr8", "devices", name, "disconnect"]) => self.connect_device(name, &q("container"), false).await.map(|()| reply(&json!("ok"))),
            ("GET", ["_cr8", "upgrades"]) => Ok(reply(&self.upgrades())),
            ("POST", ["_cr8", "upgrades", id]) => Ok(reply(&self.upgrade(&self.find(id)?).await?)),
            ("POST", ["_cr8", "upgrades", id, "undo"]) => self.downgrade(&self.find(id)?, q("data") != "0").await.map(|()| reply(&json!("ok"))),
            ("DELETE", ["_cr8", "upgrades", id]) => self.forget_before(&self.find(id)?).await.map(|()| reply(&json!("ok"))),
            ("GET", ["_cr8", "snapshots"]) => Ok(reply(&json!(self.snapshots()))),
            ("POST", ["_cr8", "snapshots"]) => Ok(created(&self.save_snapshot(&q("volume"), &q("name")).await?)),
            ("POST", ["_cr8", "snapshots", volume, "rename"]) => self.move_snapshots(volume, &q("to")).await.map(|()| reply(&json!("ok"))),
            ("POST", ["_cr8", "snapshots", volume, id, "restore"]) => Ok(reply(&self.restore_snapshot(volume, id).await?)),
            ("GET", ["_cr8", "snapshots", volume, id, "archive"]) => Ok(streaming("application/gzip", self.pack_snapshot(volume, id)?)),
            ("POST", ["_cr8", "snapshots", volume, "archive"]) => {
                let name = q("name");
                Ok(created(&self.unpack_snapshot(volume, &name, req).await?))
            }
            ("DELETE", ["_cr8", "snapshots", volume, id]) => self.remove_snapshot(volume, id).await.map(|()| reply(&json!("ok"))),
            ("POST", ["_cr8", "build-gift"]) => {
                let gift = serde_json::from_value(json_in(req).await?)?;
                Ok(reply(&json!({ "token": self.cache.accept(gift)? })))
            }
            ("POST", ["build"]) => self.build(req).await,
            ("POST", ["build", "prune"]) => {
                let f = Filters::read(&req)?;
                // The build command says "unused-for", the older ones say "until". Both mean the same here.
                let f = Filters(f.0.into_iter().map(|(k, v)| (if k == "unused-for" { "until".into() } else { k }, v)).collect()).only(&["until"])?;
                Ok(reply(&self.cache_prune(f.until()?).await?))
            }
            ("POST", ["commit"]) => Ok(created(&self.commit(req).await?)),
            ("GET", ["distribution", name @ .., "json"]) => {
                let (name, login) = (Ref::parse(&name.join("/"))?, login_in(&req)?);
                let digest = blocking(move || Registry::new(&name, login).manifest(&name.tag)).await?.1;
                Ok(reply(&json!({ "Descriptor": { "digest": digest } })))
            }
            ("GET", ["images", name @ .., "json"]) => {
                let i = self.image(&name.join("/"))?;
                Ok(reply(&image_details(&i)))
            }
            ("GET", ["images", name @ .., "history"]) => {
                let i = self.image(&name.join("/"))?;
                let mut sizes = i.layers.iter().map(|l| self.layer_size(l));
                let mut list: Vec<Value> = i.config["history"].as_array().into_iter().flatten().map(|h| json!({ "Id": "<missing>", "Created": h["created"].as_str().and_then(|t| humantime::parse_rfc3339(t).ok()).and_then(|t| Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs())), "CreatedBy": h["created_by"], "Comment": h["comment"].as_str().unwrap_or(""), "Tags": null, "Size": if h["empty_layer"] == true { 0 } else { sizes.next().unwrap_or(0) } })).collect();
                list.reverse();
                Ok(reply(&json!(list)))
            }
            ("POST", ["images", name @ .., "tag"]) => {
                let i = self.image(&name.join("/"))?;
                let tag = q("tag");
                let new = Ref::parse(&format!("{}:{}", q("repo"), crate::first(&tag, "latest"))).map_err(bad)?.full();
                for o in self.images.lock().unwrap().iter_mut() {
                    let o = Arc::make_mut(o);
                    o.tags.retain(|t| *t != new);
                    if o.id == i.id {
                        o.tags.push(new.clone());
                    }
                }
                self.save_images()?;
                self.event("image", "tag", &i.id, json!({ "name": new }));
                Ok(code(StatusCode::CREATED))
            }
            ("DELETE", ["images", name @ ..]) => {
                let force = is_on(&req, "force");
                Ok(reply(&json!(self.remove_image(&name.join("/"), force).await?)))
            }

            ("GET", ["volumes"]) => {
                let f = Filters::read(&req)?;
                let list: Vec<Value> = self.volumes().into_iter().filter(|v| f.any("name", |w| v["Name"].as_str().is_some_and(|n| n.contains(w))) && f.labels(&v["Labels"]) && f.any("dangling", |w| (w == "true" || w == "1") == self.volume_users(v["Name"].as_str().unwrap_or("")).is_empty())).collect();
                Ok(reply(&json!({ "Volumes": list, "Warnings": null })))
            }
            ("POST", ["volumes", "create"]) => {
                let v = json_in(req).await?;
                if v["Driver"].as_str().is_some_and(|d| !d.is_empty() && d != "local") || v["DriverOpts"].as_object().is_some_and(|o| !o.is_empty()) {
                    return Err(bad("only plain local volumes are supported"));
                }
                let name = v["Name"].as_str().unwrap_or("");
                let name = if name.is_empty() { new_id()? } else { name.to_owned() };
                Ok(created(&self.make_volume(&name, &v["Labels"])?))
            }
            ("POST", ["volumes", "prune"]) => {
                let f = Filters::read(&req)?.only(&["all"])?;
                let all = f.0.contains_key("all");
                let (mut gone, mut freed) = (vec![], 0);
                for v in self.volumes() {
                    // Without --all only unnamed volumes go, as docker does it.
                    let name = v["Name"].as_str().unwrap_or("");
                    if !all && v["Labels"].get("com.docker.volume.anonymous").is_none() || !f.labels(&v["Labels"]) {
                        continue;
                    }
                    if !self.volume_users(name).is_empty() {
                        continue;
                    }
                    let place = PathBuf::from(v["Mountpoint"].as_str().unwrap_or(""));
                    let size = blocking(move || Ok(folder_size(&place))).await?;
                    if self.remove_volume(name).await.is_ok() {
                        gone.push(name.to_owned());
                        freed += size;
                    }
                }
                Ok(reply(&json!({ "VolumesDeleted": gone, "SpaceReclaimed": freed })))
            }
            ("GET", ["volumes", name]) => Ok(reply(&self.volume(name)?)),
            ("DELETE", ["volumes", name]) => match self.remove_volume(name).await {
                Err(Fail(StatusCode::NOT_FOUND, _)) if is_on(&req, "force") => Ok(code(StatusCode::NO_CONTENT)),
                r => r.map(|()| code(StatusCode::NO_CONTENT)),
            },

            ("GET", ["networks"]) => {
                let f = Filters::read(&req)?;
                let text = |n: &Value, k: &str| n[k].as_str().unwrap_or("").to_owned();
                Ok(reply(&json!(self.network_list().into_iter().filter(|n| f.any("name", |w| name_fits(&text(n, "Name"), w)) && f.any("id", |w| text(n, "Id").starts_with(w)) && f.any("driver", |w| n["Driver"] == w) && f.labels(&n["Labels"])).collect::<Vec<_>>())))
            }
            ("POST", ["networks", "create"]) => Ok(created(&self.clone().network_create(&json_in(req).await?)?)),
            ("POST", ["networks", "prune"]) => {
                let f = Filters::read(&req)?.only(&["until"])?;
                let until = f.until()?;
                Ok(reply(&json!({ "NetworksDeleted": self.network_prune(|labels, created| created < until && f.labels(labels)) })))
            }
            ("GET", ["networks", name]) => Ok(reply(&self.network_named(name)?)),
            ("DELETE", ["networks", name]) => self.network_remove(name).map(|()| code(StatusCode::NO_CONTENT)),
            ("POST", ["networks", name, verb @ ("connect" | "disconnect")]) => {
                let v = json_in(req).await?;
                let (c, n, name, join) = (self.find(v["Container"].as_str().unwrap_or(""))?, self.clone(), name.to_string(), *verb == "connect");
                let _busy = c.at_rest().await;
                spawn_blocking(move || if join { n.network_connect(&name, &c, &v["EndpointConfig"]) } else { n.network_disconnect(&name, &c) }).await.map_err(|e| Fail::from(crate::Error::from(e)))??;
                Ok(code(StatusCode::OK))
            }
            ("POST", ["session" | "grpc"]) => Err(Fail(StatusCode::NOT_IMPLEMENTED, "BuildKit is not part of Cr8. Build with 'cr8 build', or set DOCKER_BUILDKIT=0".into())),
            _ => Err(missing(format!("{ENGINE} does not support this yet: {} /{}", req.method(), parts.join("/")))),
        }
    }

    async fn container(self: &Arc<Self>, req: Request<Body>, c: Arc<Container>, rest: &[&str], get: bool) -> Api<Response<Body>> {
        let uri = req.uri().clone();
        let q = |k: &str| query(&uri, k);
        let done = || Ok(code(StatusCode::NO_CONTENT));
        let not_running = || conflict(format!("container {} is not running", c.id));
        if get {
            return match rest {
                ["json"] => Ok(reply(&details(&c))),
                ["logs"] => self.logs(&req, c),
                ["stats"] => self.stats(req.uri(), c).await,
                ["export"] => Ok(streaming("application/x-tar", self.send_files(c, "/".into()))),
                ["changes"] => {
                    let (disk, parents) = (c.disk(), self.layer_dirs(&c.meta().layers));
                    let list = blocking(move || layer::changes(&disk, &parents)).await?;
                    Ok(reply(&json!(list.iter().map(|(kind, path)| json!({ "Kind": kind, "Path": format!("/{}", path.display()) })).collect::<Vec<_>>())))
                }
                ["top"] => {
                    let (system, options) = (c.run.lock().unwrap().as_ref().map(|r| r.system.clone()).ok_or_else(not_running)?, q("ps_args"));
                    Ok(reply(&blocking(move || setup::top(&system.processes(), &options)).await?))
                }
                _ => Err(Fail(StatusCode::NOT_IMPLEMENTED, format!("{ENGINE} does not support this yet"))),
            };
        }
        match (req.method().as_str(), rest) {
            ("POST", ["start"]) => {
                if !c.running() {
                    c.note(|m| m.restarts = 0); // or a policy with a limit would not try again
                }
                self.start(&c).await.and_then(|()| done())
            }
            ("DELETE", ["logs"]) => blocking(move || c.log.clear()).await.map_err(Into::into).and_then(|()| done()),
            ("POST", ["stop"]) => {
                let t = seconds(&q("t"), &c);
                self.stop(&c, t).await.and_then(|()| done())
            }
            ("POST", ["restart"]) => {
                let t = seconds(&q("t"), &c);
                self.restart(&c, t).await.and_then(|()| done())
            }
            ("POST", ["kill"]) => {
                self.send_signal(&c, &q("signal")).await?;
                done()
            }
            ("POST", [verb @ ("pause" | "unpause")]) => {
                let (on, system) = (*verb == "pause", c.run.lock().unwrap().as_ref().map(|r| r.system.clone()).ok_or_else(not_running)?);
                blocking(move || system.pause(on)).await?;
                c.change(|m| m.paused = on);
                self.container_event(&c, verb, Value::Null);
                done()
            }
            ("DELETE", []) => {
                self.remove(&c, is_on(&req, "force")).await?;
                if is_on(&req, "v") {
                    for m in &c.meta().mounts {
                        let name = m["Name"].as_str().unwrap_or("");
                        if self.volume(name).is_ok_and(|v| v["Labels"].get("com.docker.volume.anonymous").is_some()) {
                            let _ = self.remove_volume(name).await;
                        }
                    }
                }
                done()
            }
            ("POST", ["rename"]) => {
                let (name, old) = (q("name").trim_start_matches('/').to_owned(), c.meta().name.clone());
                self.check_name(&name)?;
                c.change(|m| m.name = name.clone());
                self.rename_in_devices(&old, &name);
                self.container_event(&c, "rename", json!({ "oldName": old }));
                done()
            }
            ("POST", ["update"]) => {
                self.update(&c, &json_in(req).await?)?;
                Ok(reply(&json!({ "Warnings": [] })))
            }
            ("POST", ["wait"]) => Ok(wait(&c, &q("condition"))),
            ("POST", ["resize"]) => {
                let (h, w) = (q("h").parse().unwrap_or(0), q("w").parse().unwrap_or(0));
                if h > 0 && w > 0 {
                    // Also remembered, because the CLI may ask before the process is up.
                    c.change(|m| m.host["ConsoleSize"] = json!([h, w]));
                }
                let p = c.run.lock().unwrap().as_ref().map(|r| r.process.clone());
                resize(p, h, w).await
            }
            ("POST", ["attach"]) => {
                let stdin = is_on(&req, "stdin").then(|| c.stdin.lock().unwrap().0.clone());
                let (tx, rx) = mpsc::channel(ROOM);
                tokio::spawn(follow(c.clone(), Wanted { stdout: is_on(&req, "stdout"), stderr: is_on(&req, "stderr"), follow: true, live: true, ..Default::default() }, tx));
                // Give the reader its place in the log before the caller starts the container.
                tokio::task::yield_now().await;
                // Leaving a container that others may still type into does not end its input.
                let ends = c.meta().config["StdinOnce"] == true;
                Ok(hijack(req, rx, stdin, ends, c.tty()))
            }
            ("POST", ["exec"]) => {
                let config = json_in(req).await?;
                if !c.running() {
                    return Err(not_running());
                }
                if strings(&config["Cmd"]).is_empty() {
                    return Err(bad("No exec command specified"));
                }
                if c.meta().paused {
                    return Err(conflict(format!("Container {} is paused, unpause the container before exec", c.meta().name)));
                }
                if config["Privileged"] == true {
                    return Err(bad("exec --privileged is not supported; give the container itself the rights it needs"));
                }
                let e = Arc::new(Exec { id: new_id()?, container: c.clone(), config, state: Default::default(), process: Mutex::new(None) });
                self.execs.lock().unwrap().insert(e.id.clone(), e.clone());
                Ok(created(&json!({ "Id": e.id })))
            }
            _ => Err(Fail(StatusCode::NOT_IMPLEMENTED, format!("{ENGINE} does not support this yet"))),
        }
    }

    async fn exec_start(self: &Arc<Self>, mut req: Request<Body>, e: Arc<Exec>) -> Api<Response<Body>> {
        let upgrade = hyper::upgrade::on(&mut req);
        let wants_upgrade = req.headers().contains_key(header::UPGRADE);
        let options = json_in(req).await?;
        let c = &e.container;
        let system = c.run.lock().unwrap().as_ref().map(|r| r.system.clone()).ok_or_else(|| conflict(format!("container {} is not running", c.id)))?;
        if e.process.lock().unwrap().is_some() {
            return Err(conflict("this exec was already started"));
        }
        let main = main_process(&c.meta().config, &options);
        let detached = options["Detach"] == true;
        let mut env = main.env.clone();
        for (k, v) in strings(&e.config["Env"]).iter().filter_map(|e| e.split_once('=')) {
            env[k] = json!(v);
        }
        let text = |k: &str, default: String| e.config[k].as_str().filter(|s| !s.is_empty()).map_or(default, str::to_owned);
        let tty = e.config["Tty"] == true;
        let spec = Spec { command_line: run::line(&strings(&e.config["Cmd"]), false), user: text("User", main.user), dir: text("WorkingDir", main.dir), env, tty, stdin: e.config["AttachStdin"] == true && !detached, size: main.size };
        let (process, pipes) = blocking(move || system.run(&spec)).await.map_err(bad)?;
        let process = Arc::new(process);
        *e.process.lock().unwrap() = Some(process.clone());
        *e.state.lock().unwrap() = (true, None, process.id);
        let shown = strings(&e.config["Cmd"]).join(" ");
        self.container_event(c, &format!("exec_start: {shown}"), json!({ "execID": e.id }));

        let (tx, rx) = mpsc::channel(ROOM);
        let mut output = tokio::task::JoinSet::new();
        for (n, p) in [(1, pipes.stdout), (2, pipes.stderr)] {
            if let Some(p) = p {
                let tx = tx.clone();
                output.spawn(read_all(p, (!tty).then_some(n), move |b| {
                    let tx = tx.clone();
                    async move { detached || tx.send(b).await.is_ok() }
                }));
            }
        }
        let (stdin, mut input) = mpsc::channel::<Bytes>(16);
        if let Some(mut pipe) = pipes.stdin {
            let p = process.clone();
            tokio::spawn(async move {
                while let Some(b) = input.recv().await {
                    if b.is_empty() || pipe.write_all(&b).await.is_err() {
                        break;
                    }
                }
                drop(pipe);
                let _ = spawn_blocking(move || p.close_stdin()).await;
            });
        }
        let (n, e2) = (self.clone(), e.clone());
        tokio::spawn(async move {
            let code = process.ended().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), async { while output.join_next().await.is_some() {} }).await;
            *e2.state.lock().unwrap() = (false, Some(code), 0);
            n.container_event(&e2.container, "exec_die", json!({ "execID": e2.id, "exitCode": code.to_string() }));
            drop(tx); // only now, so that the caller's connection stays open until the exit code is known
            // Kept for a while, because the CLI asks for the exit code afterwards.
            tokio::time::sleep(Duration::from_secs(300)).await;
            n.execs.lock().unwrap().remove(&e2.id);
        });
        if detached {
            return Ok(code(StatusCode::OK));
        }
        if !wants_upgrade {
            return Ok(streaming(raw_type(tty), Feed(rx).boxed_unsync()));
        }
        tokio::spawn(connect(upgrade, rx, Some(stdin), true));
        Ok(switched(tty))
    }

    fn shown(&self, c: &Container, all: bool, f: &Filters) -> bool {
        let m = c.meta();
        let state = status(&m).0;
        (all || m.running)
            && f.any("id", |w| c.id.starts_with(w))
            && f.any("name", |w| name_fits(&m.name, w))
            && f.any("status", |w| w == state)
            && f.any("health", |w| w == m.health["Status"].as_str().unwrap_or("none"))
            && f.any("volume", |w| m.mounts.iter().any(|v| v["Name"] == w || v["Destination"] == w))
            && f.any("ancestor", |w| m.image == w || self.image(w).is_ok_and(|i| i.id == m.image_id))
            && f.any("network", |w| m.nets.iter().any(|(k, n)| k == w || n["NetworkID"] == w) || m.host["NetworkMode"] == w)
            && f.any("exited", |w| !m.running && w == m.exit_code.to_string())
            && f.labels(&m.config["Labels"])
    }

    fn logs(&self, req: &Request<Body>, c: Arc<Container>) -> Api<Response<Body>> {
        let q = |k: &str| query(req.uri(), k);
        let want = Wanted { stdout: is_on(req, "stdout"), stderr: is_on(req, "stderr"), follow: is_on(req, "follow"), live: false, times: is_on(req, "timestamps"), tail: q("tail").parse().ok(), since: moment(&q("since")), until: moment(&q("until")) };
        if !want.stdout && !want.stderr {
            return Err(bad("Bad parameters: you must choose at least one stream"));
        }
        let (tx, rx) = mpsc::channel(2); // these pieces are large
        let tty = c.tty();
        tokio::spawn(follow(c, want, tx));
        Ok(streaming(raw_type(tty), Feed(rx).boxed_unsync()))
    }

    async fn stats(&self, uri: &hyper::Uri, c: Arc<Container>) -> Api<Response<Body>> {
        let stream = !matches!(query(uri, "stream").as_str(), "0" | "false" | "False");
        let cores = std::thread::available_parallelism()?.get();
        let read = {
            let c = c.clone();
            move || {
                let (c, system) = (c.clone(), c.run.lock().unwrap().as_ref().map(|r| r.system.clone()));
                async move {
                    let mut out = json!({ "id": c.id, "name": format!("/{}", c.meta().name), "read": "0001-01-01T00:00:00Z", "preread": "0001-01-01T00:00:00Z", "num_procs": cores, "cpu_stats": { "cpu_usage": { "total_usage": 0 } }, "precpu_stats": { "cpu_usage": { "total_usage": 0 } }, "memory_stats": {}, "storage_stats": {} });
                    if let Some(s) = system
                        && let Ok(Value::Object(v)) = blocking(move || s.statistics()).await
                    {
                        out["read"] = json!(stamp(now()));
                        out.as_object_mut().unwrap().extend(v);
                    }
                    out
                }
            }
        };
        let next = move |mut old: Value, mut new: Value| {
            new["preread"] = old["read"].take();
            new["precpu_stats"] = old["cpu_stats"].take();
            new
        };
        let mut old = read().await;
        if !stream {
            if c.running() && !matches!(query(uri, "one-shot").as_str(), "1" | "true" | "True") {
                tokio::time::sleep(Duration::from_millis(500)).await;
                old = next(old, read().await);
            }
            return Ok(reply(&old));
        }
        let (tx, body) = feed();
        tokio::spawn(async move {
            while tx.send(Bytes::from(format!("{old}\n"))).await.is_ok() {
                tokio::time::sleep(Duration::from_secs(1)).await;
                old = next(old, read().await);
            }
        });
        Ok(streaming("application/json", body))
    }

    fn watch_events(&self, req: &Request<Body>) -> Api<Response<Body>> {
        let f = Filters::read(req)?;
        let (since, until) = (query(req.uri(), "since"), moment(&query(req.uri(), "until")));
        let hit = move |e: &Value| {
            let a = &e["Actor"]["Attributes"];
            let action = e["Action"].as_str().unwrap_or("");
            f.any("type", |w| e["Type"] == w) && f.any("event", |w| action == w || action.split(':').next() == Some(w)) && f.any("container", |w| e["Type"] == "container" && (a["name"] == w || e["Actor"]["ID"].as_str().is_some_and(|i| i.starts_with(w)))) && f.any("image", |w| a["image"] == w) && f.labels(a)
        };
        let (tx, body) = feed();
        // Subscribe before reading the past, under the same lock, so nothing falls in between.
        let (past, mut live) = {
            let p = self.past.lock().unwrap();
            (if since.is_empty() { vec![] } else { p.iter().cloned().collect::<Vec<_>>() }, self.events.subscribe())
        };
        tokio::spawn(async move {
            let line = |e: &Value| Bytes::from(format!("{e}\n"));
            let time = |e: &Value| e["timeNano"].as_i64().unwrap_or(0);
            if !since.is_empty() {
                let since = moment(&since).unwrap_or(0);
                for e in past.iter().filter_map(|e| serde_json::from_slice(e).ok()).filter(|e| time(e) >= since && until.is_none_or(|u| time(e) <= u) && hit(e)) {
                    if tx.send(line(&e)).await.is_err() {
                        return;
                    }
                }
            }
            let end = until.map(|u| Duration::from_nanos((u - now()).max(0) as u64));
            if end.is_some_and(|d| d.is_zero()) {
                return;
            }
            let over = async {
                match end {
                    // A question about the past that ends within a moment needs no waiting.
                    Some(d) if d <= Duration::from_millis(1500) && !since.is_empty() => {}
                    Some(d) => tokio::time::sleep(d).await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(over);
            loop {
                tokio::select! {
                    biased;
                    () = &mut over => return,
                    () = tx.closed() => return,
                    r = live.recv() => match r {
                        Ok(e) if hit(&e) => if tx.send(line(&e)).await.is_err() { return },
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(_) => return,
                    },
                }
            }
        });
        Ok(streaming("application/json", body))
    }

    fn volumes(&self) -> Vec<Value> {
        let dirs = std::fs::read_dir(self.root.join("volumes")).into_iter().flatten().flatten();
        dirs.filter_map(|d| self.volume(&d.file_name().to_string_lossy()).ok()).collect()
    }

    fn layers_size(&self) -> u64 {
        self.layers_in_use().iter().map(|l| self.layer_size(l)).sum()
    }

    /// `uses`: how many images have each layer, if it matters what they share.
    fn image_summary(&self, i: &Image, uses: Option<&HashMap<&str, usize>>) -> Value {
        let common: i64 = uses.map_or(-1, |u| i.layers.iter().filter(|l| u[l.as_str()] > 1).map(|l| self.layer_size(l) as i64).sum());
        let users = if uses.is_some() { self.list().iter().filter(|c| c.meta.lock().unwrap().needs(&i.id)).count() as i64 } else { -1 };
        json!({ "Id": i.id, "ParentId": "", "RepoTags": i.tags, "RepoDigests": i.digests, "Created": created_at(i), "Size": i.size, "VirtualSize": i.size, "SharedSize": common, "Containers": users, "Labels": i.config["config"]["Labels"], "LastUsed": i.used / 1_000_000_000 })
    }

    fn usage(&self) -> Value {
        let images = self.images.lock().unwrap().clone();
        let mut uses = HashMap::new();
        for l in images.iter().flat_map(|i| &i.layers) {
            *uses.entry(l.as_str()).or_insert(0) += 1;
        }
        let volumes: Vec<Value> = self.volumes().into_iter().map(|mut v| {
            let users = self.volume_users(v["Name"].as_str().unwrap_or("")).len();
            v["UsageData"] = json!({ "RefCount": users, "Size": folder_size(Path::new(v["Mountpoint"].as_str().unwrap_or(""))) });
            v
        }).collect();
        let containers: Vec<Value> = self.list().iter().map(|c| {
            let mut v = summary(c);
            v["SizeRw"] = json!(disk_size(c));
            let m = c.meta();
            v["LastUsed"] = json!(m.finished.max(m.created) / 1_000_000_000);
            v
        }).collect();
        let cache = self.cache_list();
        json!({ "LayersSize": self.layers_size(), "Images": images.iter().map(|i| self.image_summary(i, Some(&uses))).collect::<Vec<_>>(), "Containers": containers, "Volumes": volumes, "BuildCache": cache })
    }

    fn info(&self) -> Value {
        let list = self.list();
        let count = |s: &str| list.iter().filter(|c| status(&c.meta()).0 == s).count();
        let (running, paused) = (count("running"), count("paused"));
        json!({ "ID": NETWORK_ID, "Containers": list.len(), "ContainersRunning": running, "ContainersPaused": paused, "ContainersStopped": list.len() - running - paused, "Images": self.images.lock().unwrap().len(),
            "Driver": DRIVER, "DriverStatus": [["Cr8", env!("CARGO_PKG_VERSION")]], "Plugins": { "Volume": ["local"], "Network": ["bridge"], "Authorization": null, "Log": ["json-file"] }, "NCPU": std::thread::available_parallelism().map_or(1, |n| n.get()), "MemTotal": platform::memory_total(),
            "DockerRootDir": self.root, "Name": platform::computer_name(), "ServerVersion": env!("CARGO_PKG_VERSION"), "SystemTime": stamp(now()), "OSType": OS, "Architecture": std::env::consts::ARCH, "OperatingSystem": "Cr8 on Linux", "KernelVersion": platform::kernel_version(), "OSVersion": platform::kernel_version(),
            "Isolation": "", "CgroupDriver": "cgroupfs", "CgroupVersion": "2", "MemoryLimit": true, "SwapLimit": true, "CpuCfsPeriod": true, "CpuCfsQuota": true, "CPUShares": true, "CPUSet": true, "PidsLimit": true, "IPv4Forwarding": true, "InitBinary": "cr8", "LoggingDriver": "json-file", "IndexServerAddress": "https://index.docker.io/v1/", "Swarm": { "LocalNodeState": "inactive" }, "LiveRestoreEnabled": false, "Warnings": null, "Labels": [], "SecurityOptions": [], "RegistryConfig": { "IndexConfigs": {}, "InsecureRegistryCIDRs": ["127.0.0.0/8"], "Mirrors": [] } })
    }
}

fn version() -> Value {
    json!({ "Version": env!("CARGO_PKG_VERSION"), "ApiVersion": VERSION, "MinAPIVersion": "1.24", "Os": OS, "Arch": ARCH, "KernelVersion": platform::kernel_version(), "GitCommit": "", "GoVersion": "none (Rust)", "BuildTime": "", "Platform": { "Name": "Cr8" },
        "Components": [{ "Name": "Engine", "Version": env!("CARGO_PKG_VERSION"), "Details": { "ApiVersion": VERSION, "MinAPIVersion": "1.24", "Os": OS, "Arch": ARCH, "GitCommit": "", "GoVersion": "none (Rust)" } }] })
}

fn login_in(req: &Request<Body>) -> Api<String> {
    match req.headers().get("X-Registry-Auth").and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty()) {
        Some(v) => login(&serde_json::from_slice(&registry::base64_decode(v)?).unwrap_or_default()),
        None => Ok(String::new()),
    }
}

/// "user:password" in base64, from what the docker CLI sends.
pub fn login(v: &Value) -> Api<String> {
    let (user, password) = (v["username"].as_str().unwrap_or(""), v["password"].as_str().unwrap_or(""));
    if v["identitytoken"].as_str().is_some_and(|t| !t.is_empty()) {
        return Err(bad("sign in with a user name and an access token: cr8 login -u NAME"));
    }
    Ok(if user.is_empty() { String::new() } else { registry::base64_encode(format!("{user}:{password}").as_bytes()) })
}

pub(super) fn seconds(t: &str, c: &Container) -> u64 {
    t.parse::<i64>().ok().map(|t| if t < 0 { 86_400 } else { t as u64 }).unwrap_or_else(|| c.stop_time())
}

fn disk_size(c: &Container) -> u64 {
    layer::disk_size(&c.disk())
}

pub fn folder_size(dir: &Path) -> u64 {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.filter_map(|e| Some((e.path(), e.metadata().ok()?))).map(|(p, m)| if m.is_dir() { folder_size(&p) } else { m.len() }).sum()
}

fn port_list(m: &Meta) -> Vec<Value> {
    let mut out: Vec<Value> = m.ports.iter().filter(|p| m.running || p.2 != 0).map(|(proto, ip, host, inside)| json!({ "IP": crate::first(ip, "0.0.0.0"), "PrivatePort": inside, "PublicPort": host, "Type": proto })).collect();
    if !m.running {
        return vec![];
    }
    for k in m.config["ExposedPorts"].as_object().into_iter().flatten().map(|(k, _)| k) {
        let (port, proto) = k.split_once('/').unwrap_or((k, "tcp"));
        let port: u16 = port.parse().unwrap_or(0);
        if !m.ports.iter().any(|p| p.3 == port && p.0 == proto) {
            out.push(json!({ "PrivatePort": port, "Type": proto }));
        }
    }
    out
}

fn summary(c: &Container) -> Value {
    let m = c.meta();
    let (state, text) = status(&m);
    json!({ "Id": c.id, "Names": [format!("/{}", m.name)], "Image": m.image, "ImageID": m.image_id, "Command": command_line(&arguments(&m.config)), "Created": m.created / 1_000_000_000, "Ports": port_list(&m), "Labels": m.config["Labels"].as_object().cloned().unwrap_or_default(), "State": state, "Status": text,
        "HostConfig": { "NetworkMode": m.host["NetworkMode"].as_str().filter(|n| !n.is_empty()).unwrap_or("default") }, "NetworkSettings": { "Networks": network(&m) }, "Mounts": m.mounts })
}

fn details(c: &Container) -> Value {
    let m = c.meta();
    let args = arguments(&m.config);
    let mut state = json!({ "Status": status(&m).0, "Running": m.running, "Paused": m.paused, "Restarting": false, "OOMKilled": m.starved, "Dead": false, "Pid": m.pid, "ExitCode": m.exit_code, "Error": m.error, "StartedAt": stamp(m.started), "FinishedAt": stamp(m.finished) });
    if !m.health.is_null() {
        state["Health"] = m.health.clone();
    }
    let mut ports = Map::new();
    if m.running {
        for k in m.config["ExposedPorts"].as_object().into_iter().flatten().map(|(k, _)| k) {
            ports.insert(k.clone(), Value::Null);
        }
        for (proto, ip, host, inside) in &m.ports {
            let list = ports.entry(format!("{inside}/{proto}")).or_insert(json!([]));
            if list.is_null() {
                *list = json!([]);
            }
            list.as_array_mut().unwrap().push(json!({ "HostIp": crate::first(ip, "0.0.0.0"), "HostPort": host.to_string() }));
        }
    }
    let networks = network(&m);
    // The old single fields only ever described the default network.
    let main = &networks["bridge"];
    let mut config = m.config.clone();
    if config["Hostname"].as_str().unwrap_or("").is_empty() {
        config["Hostname"] = json!(c.id[..12]);
    }
    json!({ "Id": c.id, "Created": stamp(m.created), "Path": args.first(), "Args": args.get(1..), "State": state, "Image": m.image_id, "Name": format!("/{}", m.name), "RestartCount": m.restarts, "Driver": DRIVER, "Platform": OS, "LogPath": "", "MountLabel": "", "ProcessLabel": "", "ExecIDs": null,
        "HostConfig": m.host, "GraphDriver": { "Name": DRIVER, "Data": { "dir": c.disk() } }, "Mounts": m.mounts, "Config": config,
        "NetworkSettings": { "Ports": ports, "IPAddress": main["IPAddress"], "Gateway": main["Gateway"], "MacAddress": main["MacAddress"], "Networks": networks } })
}

/// When the image was built, in seconds.
fn created_at(i: &Image) -> i64 {
    i.config["created"].as_str().and_then(|t| humantime::parse_rfc3339(t).ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_secs() as i64)
}

fn image_details(i: &Image) -> Value {
    json!({ "Id": i.id, "RepoTags": i.tags, "RepoDigests": i.digests, "Parent": "", "Comment": "", "Created": i.config["created"], "Author": "", "Config": i.config["config"], "Architecture": i.config["architecture"], "Os": i.config["os"], "OsVersion": i.config["os.version"], "Size": i.size, "VirtualSize": i.size,
        "GraphDriver": { "Name": DRIVER, "Data": {} }, "RootFS": { "Type": "layers", "Layers": i.config["rootfs"]["diff_ids"] }, "Metadata": { "LastTagTime": "0001-01-01T00:00:00Z" } })
}

async fn resize(p: Option<Arc<Process>>, h: u64, w: u64) -> Api<Response<Body>> {
    if let Some(p) = p.filter(|_| h > 0 && w > 0) {
        let _ = spawn_blocking(move || p.resize(h, w)).await;
    }
    Ok(code(StatusCode::OK))
}

/// Answers at once with the headers, which the CLI waits for, and with the exit code when there is one.
fn wait(c: &Arc<Container>, condition: &str) -> Response<Body> {
    let mut life = c.life.subscribe();
    let (exits, idle, condition) = (life.borrow().exits, !c.running(), condition.to_owned());
    let c = c.clone();
    let (tx, body) = feed();
    tokio::spawn(async move {
        let answer = |code: i64| Bytes::from(json!({ "StatusCode": code }).to_string());
        if idle && (condition.is_empty() || condition == "not-running") {
            let _ = tx.send(answer(c.meta().exit_code)).await;
            return;
        }
        let end = life.wait_for(|l| l.removed || condition != "removed" && l.exits > exits);
        let code = tokio::select! {
            l = end => l.map_or(0, |l| l.exit_code),
            () = tx.closed() => return,
        };
        let _ = tx.send(answer(code)).await;
    });
    streaming("application/json", body)
}

#[derive(Default)]
pub struct Wanted {
    pub stdout: bool,
    pub stderr: bool,
    pub follow: bool,
    /// Only what comes from now on, and wait for the start if it is not running yet.
    pub live: bool,
    pub times: bool,
    pub tail: Option<usize>,
    pub since: Option<i64>,
    pub until: Option<i64>,
}

pub async fn follow(c: Arc<Container>, want: Wanted, tx: mpsc::Sender<Bytes>) {
    let (tty, mut life, mut changed) = (c.tty(), c.life.subscribe(), c.log.changed.subscribe());
    let exits = life.borrow().exits;
    let waits = want.follow && (want.live || c.running());
    let mut reader = match want.tail {
        Some(n) if !want.live => c.log.last(n),
        _ => c.log.reader(want.live),
    };
    let mut fresh = [true; 3];
    let mut show = |r: &log::Record, out: &mut Vec<u8>| {
        let n = (r.stream as usize).min(2);
        let starts_line = std::mem::replace(&mut fresh[n], r.data.ends_with(b"\n"));
        if !(if r.stream == 2 { want.stderr } else { want.stdout }) || want.since.is_some_and(|t| r.time < t) || want.until.is_some_and(|t| r.time > t) {
            return;
        }
        let time = if want.times && starts_line { format!("{} ", stamp(r.time)) } else { String::new() };
        if !tty {
            out.extend(head(r.stream, time.len() + r.data.len()));
        }
        out.extend(time.as_bytes());
        out.extend(&r.data);
    };
    let mut first = true;
    loop {
        changed.mark_unchanged();
        let over = !waits || life.borrow().exits > exits;
        loop {
            let batch = match want.tail.filter(|_| first) {
                Some(n) => reader.tail(n),
                None => reader.next(),
            };
            if batch.is_empty() {
                break;
            }
            first = false;
            // Joined, so a busy log is not sent line by line.
            let mut out = Vec::with_capacity(batch.iter().map(|r| r.data.len() + 8).sum());
            batch.iter().for_each(|r| show(r, &mut out));
            if !out.is_empty() && tx.send(out.into()).await.is_err() {
                return;
            }
        }
        first = false;
        if over {
            return;
        }
        tokio::select! {
            _ = changed.changed() => {}
            r = life.wait_for(|l| l.exits > exits || l.removed) => if r.is_err() { return },
            () = tx.closed() => return,
        }
    }
}

fn switched(tty: bool) -> Response<Body> {
    Response::builder().status(StatusCode::SWITCHING_PROTOCOLS).header(header::CONNECTION, "Upgrade").header(header::UPGRADE, "tcp").header(header::CONTENT_TYPE, raw_type(tty)).body(empty()).unwrap()
}

fn hijack(mut req: Request<Body>, output: mpsc::Receiver<Bytes>, stdin: Option<mpsc::Sender<Bytes>>, ends: bool, tty: bool) -> Response<Body> {
    if !req.headers().contains_key(header::UPGRADE) {
        return streaming(raw_type(tty), Feed(output).boxed_unsync());
    }
    tokio::spawn(connect(hyper::upgrade::on(&mut req), output, stdin, ends));
    switched(tty)
}

/// Joins a raw connection with a process: its output one way, input the other.
async fn connect(upgrade: hyper::upgrade::OnUpgrade, mut output: mpsc::Receiver<Bytes>, stdin: Option<mpsc::Sender<Bytes>>, ends: bool) {
    let Ok(io) = upgrade.await else { return };
    let (mut from, mut to) = tokio::io::split(TokioIo::new(io));
    let input = async {
        loop {
            let mut buf = Vec::with_capacity(16 << 10);
            let n = from.read_buf(&mut buf).await.unwrap_or(0);
            let Some(stdin) = &stdin else {
                if n == 0 { break } else { continue }
            };
            if n == 0 && !ends {
                break;
            }
            if stdin.send(buf.into()).await.is_err() || n == 0 {
                break; // the empty message passed on the end of the input
            }
        }
        std::future::pending::<()>().await;
    };
    let output = async {
        while let Some(b) = output.recv().await {
            if to.write_all(&b).await.is_err() || to.flush().await.is_err() {
                return;
            }
        }
        let _ = to.shutdown().await;
    };
    tokio::select! { () = input => {}, () = output => {} }
}

#[cfg(test)]
mod tests {
    #[test]
    fn filters_for_names() {
        let fits = |wanted| super::name_fits("web-1", wanted);
        assert!(["web", "^web", "1$", "^web-1$", "^/web-1$", "/web", ""].iter().all(|w| fits(w)));
        assert!(!["^1", "web$", "^web$", "db"].iter().any(|w| fits(w)));
    }
}
