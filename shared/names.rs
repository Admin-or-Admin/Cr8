//! Containers by name in the browser: http://web.shop.localhost leads to the service `web` of the project `shop`, without a
//! published port. Browsers know by themselves that everything below "localhost" is this computer, so nothing is set up for it.
use crate::{Res, http::*, keep, platform, service::{Engine, serve_connection}};
use hyper::{Method, Request, Response, StatusCode, Uri, body::Incoming, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr}, sync::{Arc, Mutex}, time::Duration};
use tokio::{net::{TcpListener, TcpSocket}, task::AbortHandle};

/// Off until someone wants it: it takes port 80, and it opens ports to the browser that nobody published.
#[derive(Serialize, Deserialize, Default, Clone)]
struct Wish {
    on: bool,
    port: u16,
}

#[derive(Default)]
struct State {
    task: Option<AbortHandle>,
    /// The port that is open, and otherwise why it is not.
    port: Option<u16>,
    problem: String,
}
static STATE: Mutex<State> = Mutex::new(State { task: None, port: None, problem: String::new() });

/// What uses this port, if that is us.
pub fn blocked(port: u16) -> Option<String> {
    (STATE.lock().unwrap().port == Some(port)).then(|| says(port))
}

pub fn says(port: u16) -> String {
    format!("Port {port} is used by Cr8 itself, for names like web.shop.localhost. Choose another with: cr8 names on --port 8000, or turn them off: cr8 names off.")
}

/// Turns names on again if they were on before.
pub fn resume(engine: &Arc<Engine>) {
    let wish: Wish = keep::read(&engine.cfg, "names");
    if wish.on {
        serve(engine, wish.port);
    }
}

pub async fn answer(engine: &Arc<Engine>, method: &Method, uri: &Uri) -> Res<Value> {
    if method == Method::POST {
        let old: Wish = keep::read(&engine.cfg, "names");
        let port = match query(uri, "port").as_str() {
            "" if old.port > 0 => old.port,
            "" => 80,
            p => p.parse().ok().filter(|p| *p > 0).ok_or(format!("{p:?} is not a port number"))?,
        };
        let on = query(uri, "on") == "1";
        if on && STATE.lock().unwrap().port != Some(port) {
            // Whatever is in the way is said now, and nothing is saved that cannot work.
            if let Err(e) = open(port) {
                return Err(taken(engine, port, &e).await.into());
            }
        }
        keep::write(&engine.cfg, "names", &Wish { on, port })?;
        if on {
            serve(engine, port);
            for _ in 0..100 {
                if STATE.lock().unwrap().port == Some(port) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } else {
            close();
        }
    }
    let wish: Wish = keep::read(&engine.cfg, "names");
    let problem = STATE.lock().unwrap().problem.clone();
    let port = if wish.port > 0 { wish.port } else { 80 };
    let list = if engine.running().await { containers(engine).await? } else { vec![] };
    let list: Vec<Value> = list.iter().map(|c| json!({ "Id": c.id, "Container": c.container, "Names": c.names, "Port": c.port, "Url": link(&c.names[0], port) })).collect();
    Ok(json!({ "On": wish.on, "Port": port, "Problem": problem, "Containers": list }))
}

fn link(name: &str, port: u16) -> String {
    if port == 80 { format!("http://{name}") } else { format!("http://{name}:{port}") }
}

async fn taken(engine: &Arc<Engine>, port: u16, e: &std::io::Error) -> String {
    // The program that holds a container's port is this one, so that would say nothing.
    if let Ok(list) = engine.get("/containers/json").await
        && let Some(c) = list.as_array().into_iter().flatten().find(|c| c["Ports"].as_array().is_some_and(|p| p.iter().any(|p| p["PublicPort"] == port && p["Type"] == "tcp")))
    {
        return format!("Port {port} is used by the container {}. Choose another one, for example: cr8 names on --port 8000", c["Names"][0].as_str().unwrap_or("?").trim_start_matches('/'));
    }
    let who = platform::port_blocked(port).unwrap_or_else(|| format!("Port {port} cannot be used: {e}."));
    format!("{who} Choose another one, for example: cr8 names on --port 8000")
}

fn close() {
    let mut s = STATE.lock().unwrap();
    if let Some(t) = s.task.take() {
        t.abort();
    }
    (s.port, s.problem) = (None, String::new());
}

/// Both kinds of localhost. IPv6 may be turned off, but without IPv4 it is of no use.
fn open(port: u16) -> std::io::Result<Vec<TcpListener>> {
    let one = |ip: IpAddr| -> std::io::Result<TcpListener> {
        let s = if ip.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
        if !cfg!(windows) {
            s.set_reuseaddr(true)?; // there it would mean sharing the port with others
        }
        s.bind(SocketAddr::new(ip, port))?;
        s.listen(1024)
    };
    match one(Ipv4Addr::LOCALHOST.into()) {
        // A Mac gives low ports only to root, unless they are for every address. Whoever is not from this computer is sent away
        // below. The one for IPv6 takes IPv4 as well.
        Err(e) if cfg!(target_os = "macos") && e.kind() == std::io::ErrorKind::PermissionDenied => Ok(vec![one(Ipv6Addr::UNSPECIFIED.into()).or_else(|_| one(Ipv4Addr::UNSPECIFIED.into()))?]),
        first => Ok([first?].into_iter().chain(one(Ipv6Addr::LOCALHOST.into())).collect()),
    }
}

fn serve(engine: &Arc<Engine>, port: u16) {
    close();
    let e = engine.clone();
    let work = async move {
        // Something else may have the port right now, and give it back later.
        let all = loop {
            match open(port) {
                Ok(all) => break all,
                Err(err) => {
                    let why = taken(&e, port, &err).await;
                    STATE.lock().unwrap().problem = why;
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
        };
        {
            let mut s = STATE.lock().unwrap();
            (s.port, s.problem) = (Some(port), String::new());
        }
        let mut doors = tokio::task::JoinSet::new();
        for l in all {
            let e = e.clone();
            doors.spawn(async move {
                loop {
                    let Ok((io, from)) = l.accept().await else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    if !from.ip().to_canonical().is_loopback() {
                        continue; // closes it
                    }
                    let _ = io.set_nodelay(true);
                    let e = e.clone();
                    tokio::spawn(serve_connection(io, move |req| visit(e.clone(), req, port)));
                }
            });
        }
        while doors.join_next().await.is_some() {}
    };
    let mut s = STATE.lock().unwrap();
    s.task = Some(tokio::spawn(work).abort_handle());
}

/// A container that a name leads to.
#[derive(Debug, PartialEq)]
struct Place {
    id: String,
    container: String,
    /// The best one first.
    names: Vec<String>,
    ip: String,
    /// In the container. Nothing: we cannot know.
    port: Option<u16>,
    /// The same at this computer, if it was published.
    here: Option<u16>,
}

async fn containers(engine: &Engine) -> Res<Vec<Place>> {
    let list = engine.get("/containers/json").await?;
    let mut all: Vec<Place> = list.as_array().into_iter().flatten().filter_map(place).collect();
    all.sort_by(|a, b| a.names[0].cmp(&b.names[0]));
    Ok(all)
}

/// A name as it can be in an address: "My_App" is my-app.
fn tidy(s: &str) -> String {
    s.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' }).collect::<String>().trim_matches(['-', '.']).to_owned()
}

/// What web programs usually listen on, the most likely first.
const USUAL: [u16; 16] = [80, 8080, 3000, 8000, 5000, 5173, 4200, 4000, 8888, 8081, 9000, 3001, 8501, 7860, 9090, 1313];

fn place(c: &Value) -> Option<Place> {
    let label = |k: &str| c["Labels"][k].as_str().unwrap_or("");
    let container = c["Names"][0].as_str()?.trim_start_matches('/').to_owned();
    let mut names: Vec<String> = label("cr8.name").split(',').map(|n| tidy(n.trim().trim_end_matches(".localhost"))).collect();
    let (project, service) = (label("com.docker.compose.project"), label("com.docker.compose.service"));
    if !project.is_empty() && !service.is_empty() {
        names.push(format!("{}.{}", tidy(service), tidy(project)));
    }
    names.push(tidy(&container));
    names.retain(|n| !n.is_empty());
    let mut seen = std::collections::HashSet::new();
    names.retain(|n| seen.insert(n.clone()));
    if names.is_empty() {
        return None;
    }
    let ports: Vec<(u16, Option<u16>)> = c["Ports"].as_array().into_iter().flatten().filter(|p| p["Type"] == "tcp").filter_map(|p| Some((p["PrivatePort"].as_u64()? as u16, p["PublicPort"].as_u64().map(|p| p as u16)))).collect();
    let wanted = label("cr8.port").parse().ok();
    let port = wanted.or_else(|| USUAL.into_iter().find(|u| ports.iter().any(|p| p.0 == *u))).or_else(|| ports.iter().map(|p| p.0).min());
    let here = ports.iter().filter(|p| Some(p.0) == port).find_map(|p| p.1);
    let nets = &c["NetworkSettings"]["Networks"];
    let ip = nets.as_object().into_iter().flatten().find_map(|(_, n)| n["IPAddress"].as_str().filter(|ip| !ip.is_empty()));
    let ip = ip.map_or_else(|| if nets["host"].is_object() { "127.0.0.1".into() } else { String::new() }, str::to_owned);
    Some(Place { id: c["Id"].as_str()?.to_owned(), container, names: names.into_iter().map(|n| n + ".localhost").collect(), ip, port, here })
}

/// Also finds en.web.shop.localhost, for programs that tell their customers apart by such names.
fn find<'a>(all: &'a [Place], host: &str) -> Option<&'a Place> {
    let mut host = host;
    loop {
        // The first name is the one that was chosen for it, so it wins over a container that happens to be called like that.
        if let Some(p) = all.iter().filter_map(|p| Some((p.names.iter().position(|n| n == host)?, p))).min_by_key(|(at, _)| *at) {
            return Some(p.1);
        }
        host = host.split_once('.')?.1;
    }
}

/// The name without its port, in lower case.
fn host_of(host: &str) -> String {
    let host = if host.starts_with('[') { host } else { host.rsplit_once(':').map_or(host, |(h, _)| h) };
    host.trim_end_matches('.').to_lowercase()
}

/// Other websites may link here, but not call programs in containers behind the user's back.
fn from_elsewhere(req: &Request<Incoming>) -> bool {
    let is = |k: &str| req.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    let origin = is("origin").split_once("://").map_or("", |(_, h)| h);
    let ours = host_of(origin);
    is("sec-fetch-site") == "cross-site" && !(ours == "localhost" || ours.ends_with(".localhost") || is("sec-fetch-mode") == "navigate" && req.method() == Method::GET)
}

async fn visit(engine: Arc<Engine>, req: Request<Incoming>, own: u16) -> Response<Body> {
    let host = host_of(req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or(""));
    if host != "localhost" && !host.ends_with(".localhost") {
        return page(StatusCode::MISDIRECTED_REQUEST, "Cr8", "Only names that end with .localhost lead to containers.", &[], own);
    }
    if from_elsewhere(&req) {
        return page(StatusCode::FORBIDDEN, "Not from another website", "Cr8 does not let other websites call programs in your containers.", &[], own);
    }
    // Asking a machine that sleeps would wake it, only to hear that nothing runs.
    let all = if engine.running().await { containers(&engine).await } else { Ok(vec![]) };
    let all = match all {
        Ok(all) => all,
        Err(e) => return page(StatusCode::BAD_GATEWAY, "The engine does not answer", &e.to_string(), &[], own),
    };
    let Some(to) = find(&all, &host) else {
        let (title, text) = if host == "localhost" { ("Your containers", "") } else { ("Nothing here", "No running container has this name.") };
        return page(if host == "localhost" { StatusCode::OK } else { StatusCode::NOT_FOUND }, title, text, &all, own);
    };
    let Some(port) = to.port else {
        return page(StatusCode::BAD_GATEWAY, &to.container, "Cr8 cannot tell which port this container listens on. Give it the label cr8.port, for example --label cr8.port=3000.", &[], own);
    };
    match pass(&engine, to, port, req, &host).await {
        Ok(r) => r,
        Err(e) => page(StatusCode::BAD_GATEWAY, &to.container, &format!("Nothing answers at port {port} in this container: {e}. Its program may still be starting, listen only on 127.0.0.1, or use another port; that can be set with the label cr8.port."), &[], own),
    }
}

async fn pass(engine: &Arc<Engine>, to: &Place, port: u16, req: Request<Incoming>, host: &str) -> Res<Response<Body>> {
    let connect = async {
        if to.ip.is_empty() || engine.attached().await {
            // Another engine's containers may be in a machine we cannot look into. Their published ports always work.
            if let Some(here) = to.here {
                return Ok(Box::new(tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, here)).await?) as Box<dyn Io>);
            }
        }
        if to.ip.is_empty() {
            return Err("it has no network".into());
        }
        platform::reach(engine, &to.ip, port).await
    };
    let io = tokio::time::timeout(Duration::from_secs(5), connect).await.map_err(|_| "it takes too long")??;
    let (mut head, body) = req.into_parts();
    let whole = head.headers.get(header::HOST).cloned();
    let h = &mut head.headers;
    // Each request has a connection of its own to the container.
    if !h.contains_key(header::UPGRADE) {
        h.remove(header::CONNECTION);
    }
    h.insert("x-forwarded-for", "127.0.0.1".parse()?);
    h.insert("x-forwarded-proto", "http".parse()?);
    h.insert("x-forwarded-host", whole.map_or_else(|| host.parse(), Ok)?);
    head.version = hyper::Version::HTTP_11;
    let mut r = forward(io, Request::from_parts(head, stream(body))).await?;
    *r.version_mut() = hyper::Version::HTTP_11;
    if r.status() != StatusCode::SWITCHING_PROTOCOLS {
        r.headers_mut().remove(header::CONNECTION);
    }
    Ok(r)
}

fn page(code: StatusCode, title: &str, text: &str, all: &[Place], own: u16) -> Response<Body> {
    let safe = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let list: String = all.iter().map(|p| {
        let url = safe(&link(&p.names[0], own));
        format!("<li><a href=\"{url}\">{url}</a> <span>{}</span></li>", safe(&p.port.map_or("no known port".into(), |n| format!("{} at port {n}", p.container))))
    }).collect();
    let html = format!("<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>{0}</title><style>:root{{color-scheme:light dark}}body{{font:16px/1.5 system-ui,sans-serif;max-width:40rem;margin:12vh auto;padding:0 1.5rem}}h1{{font-size:1.5rem}}li{{margin:.4rem 0}}span{{opacity:.6}}</style><h1>{0}</h1><p>{1}</p><ul>{list}</ul>", safe(title), safe(text));
    Response::builder().status(code).header(header::CONTENT_TYPE, "text/html; charset=utf-8").header(header::CACHE_CONTROL, "no-store").body(full(html)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, labels: Value, ports: Value) -> Value {
        json!({ "Id": name, "Names": [format!("/{name}")], "Labels": labels, "Ports": ports, "NetworkSettings": { "Networks": { "n": { "IPAddress": "10.0.0.2" } } } })
    }

    #[test]
    fn names_and_ports() {
        let list = [
            c("shop-web-1", json!({ "com.docker.compose.project": "shop", "com.docker.compose.service": "web" }), json!([{ "PrivatePort": 9229, "Type": "tcp" }, { "PrivatePort": 3000, "PublicPort": 3001, "Type": "tcp" }])),
            c("My_App", json!({ "cr8.port": "1234", "cr8.name": "app.localhost, docs" }), json!([])),
            c("db", json!({}), json!([{ "PrivatePort": 5432, "Type": "tcp" }, { "PrivatePort": 53, "Type": "udp" }])),
            c("docs", json!({}), json!([])),
        ];
        let all: Vec<Place> = list.iter().filter_map(place).collect();
        assert_eq!(all[0].names, ["web.shop.localhost", "shop-web-1.localhost"]);
        assert_eq!((all[0].port, all[0].here), (Some(3000), Some(3001)));
        assert_eq!((all[1].names.join(" "), all[1].port), ("app.localhost docs.localhost my-app.localhost".into(), Some(1234)));
        assert_eq!((all[2].port, all[3].port), (Some(5432), None));
        let to = |h: &str| find(&all, &host_of(h)).map(|p| p.container.as_str());
        assert_eq!(to("WEB.shop.localhost:8000"), Some("shop-web-1"));
        assert_eq!(to("en.web.shop.localhost."), Some("shop-web-1"));
        assert_eq!(to("docs.localhost"), Some("docs"), "its own name comes before one that another one also has");
        assert_eq!((to("localhost"), to("shop.localhost"), to("web.localhost")), (None, None, None));
        assert_eq!(host_of("[::1]:80"), "[::1]:80");
    }
}
