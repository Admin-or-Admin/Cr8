//! Stands between the browser and a published port, and adds one line to each web page: with it, the page reloads itself
//! when a service is new, and shows what went wrong when it could not be built. detour.rs leads visitors of the port here.
use crate::{Res, cli::containers::raw, http::*, service::serve_connection};
use hyper::{HeaderMap, Method, Request, Response, StatusCode, body::{Bytes, Frame, Incoming, SizeHint}, header};
use serde_json::{Value, json};
use std::{pin::Pin, sync::{Arc, Mutex}, task::{Context, Poll}, time::Duration};
use http_body_util::BodyExt;
use tokio::{io::{AsyncRead, AsyncReadExt, AsyncWrite}, net::{TcpListener, TcpStream}, sync::watch, task::JoinHandle};

const LINE: &str = "<script src=\"/_cr8/reload.js\"></script>";
const SCRIPT: &str = r#"(async () => {
  let version, state = 0, box, wait = 1000;
  for (;;) {
    try {
      const now = await (await fetch('/_cr8/changed?state=' + state)).json();
      wait = 1000;
      if (version !== undefined && now.version !== version) return location.reload();
      ({ version, state } = now);
      if (now.problem) {
        if (!box) {
          box = document.createElement('pre');
          box.style.cssText = 'position:fixed;left:16px;right:16px;bottom:16px;max-height:50vh;overflow:auto;margin:0;padding:14px 18px;white-space:pre-wrap;font:13px/1.5 ui-monospace,monospace;color:#fff;background:#8f1d1d;border-radius:8px;z-index:2147483647';
          document.documentElement.append(box);
        }
        box.textContent = now.problem;
      } else if (box) { box.remove(); box = undefined; }
    } catch { // hot reload was turned off, so ask less and less often
      await new Promise(r => setTimeout(r, wait));
      wait = Math.min(wait * 1.5, 30000);
    }
  }
})();"#;

#[derive(Clone)]
struct State {
    /// Another one means that there is something new to see.
    version: u64,
    /// Another one for every change here.
    state: u64,
    problem: String,
}

#[derive(Clone)]
pub struct Page {
    doors: Vec<Door>,
    tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
    state: Arc<watch::Sender<State>>,
}

#[derive(Clone, Copy)]
struct Door {
    /// What stands in the browser's address.
    seen: u16,
    port: u16,
    /// The port leads here, so the way to the container is another one.
    detour: bool,
}

impl Door {
    async fn dial(self) -> Res<Box<dyn Io>> {
        if self.detour {
            return Ok(Box::new(raw(&format!("/_cr8/page?port={}", self.port), Value::Null).await?));
        }
        Ok(Box::new(match TcpStream::connect(("127.0.0.1", self.port)).await {
            Ok(s) => s,
            Err(_) => TcpStream::connect(("::1", self.port)).await?,
        }))
    }
}

trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

impl Page {
    /// "3000" is seen at 3000 as always, and "8000:3000" at 8000. Only this computer can open it.
    pub async fn open(wanted: &[String]) -> Res<Page> {
        // The time, so that a page also notices when hot reload itself was started anew.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64;
        let mut page = Page { doors: vec![], tasks: Arc::default(), state: Arc::new(watch::channel(State { version: now, state: now, problem: String::new() }).0) };
        for w in wanted {
            let (chosen, port) = ports(w)?;
            let (listener, seen, detour) = match chosen {
                Some(at) => (listen(at).await.map_err(|e| format!("--page {at}:{port}: port {at} is used by another program ({e}). Choose another one, or only {port}"))?, at, false),
                None => {
                    let l = listen(0).await?;
                    let to = l.local_addr()?.port();
                    if let Ok(line) = detour(port, to).await {
                        page.keep(async move {
                            let mut line = Some(line);
                            loop {
                                if let Some(l) = &mut line {
                                    let _ = l.read(&mut [0]).await; // until the engine goes away, for example to start again
                                }
                                tokio::time::sleep(Duration::from_secs(1)).await;
                                line = detour(port, to).await.ok();
                            }
                        });
                        (l, port, true)
                    } else {
                        // Not a port of our own engine. Then it is shown next to it, wherever there is room.
                        let near = if port < 50000 { port + 10000 } else { port - 10000 };
                        let l = TcpListener::bind(("127.0.0.1", near)).await.unwrap_or(l);
                        let at = l.local_addr()?.port();
                        (l, at, false)
                    }
                }
            };
            let door = Door { seen, port, detour };
            page.doors.push(door);
            // Browsers try the second one first for "localhost".
            for listener in [Some(listener), if detour { None } else { TcpListener::bind(("::1", seen)).await.ok() }].into_iter().flatten() {
                let p = Page { tasks: Arc::default(), ..page.clone() };
                page.keep(async move {
                    loop {
                        let Ok((io, _)) = listener.accept().await else {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        };
                        let p = p.clone();
                        tokio::spawn(serve_connection(io, move |req| p.clone().answer(req, door)));
                    }
                });
            }
        }
        Ok(page)
    }

    fn keep(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.tasks.lock().unwrap().push(tokio::spawn(task));
    }

    /// Gives the ports back, so that whoever comes next can have them.
    pub async fn close(&self) {
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        for t in tasks {
            t.abort();
            let _ = t.await;
        }
    }

    pub fn addresses(&self) -> Vec<String> {
        self.doors.iter().map(|d| format!("http://localhost:{}", d.seen)).collect()
    }

    pub fn problem(&self, text: &str) {
        self.state.send_if_modified(|s| {
            let new = s.problem != text;
            if new {
                (s.problem, s.state) = (text.into(), s.state + 1);
            }
            new
        });
    }

    /// Tells the pages, once whatever is behind them answers again.
    pub async fn renew(&self) {
        for door in &self.doors {
            for _ in 0..150 {
                let asked = async { send(door.dial().await?, Request::builder().method(Method::HEAD).uri("/").header(header::HOST, format!("localhost:{}", door.port)).body(empty())?).await };
                if tokio::time::timeout(Duration::from_secs(5), asked).await.is_ok_and(|r| r.is_ok()) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        self.state.send_modify(|s| (s.version, s.state) = (s.version + 1, s.state + 1));
    }

    async fn answer(self, req: Request<Incoming>, door: Door) -> Response<Body> {
        match req.uri().path() {
            "/_cr8/reload.js" => return Response::builder().header(header::CONTENT_TYPE, "text/javascript").header(header::CACHE_CONTROL, "no-store").body(full(SCRIPT)).unwrap(),
            "/_cr8/changed" => {
                let known = query(req.uri(), "state").parse().unwrap_or(0);
                let mut state = self.state.subscribe();
                let _ = tokio::time::timeout(Duration::from_secs(25), state.wait_for(|s| s.state != known)).await;
                let s = self.state.borrow().clone();
                return reply(&json!({ "version": s.version, "state": s.state, "problem": s.problem }));
            }
            _ => {}
        }
        let page = req.headers().get(header::ACCEPT).and_then(|a| a.to_str().ok()).is_some_and(|a| a.contains("text/html"));
        let mut req = req.map(stream);
        let (mine, its) = (format!("localhost:{}", door.seen), format!("localhost:{}", door.port));
        swap(req.headers_mut(), &[header::HOST, header::ORIGIN, header::REFERER], &mine, &its);
        if page {
            // Packed pages could not be added to, and a page that is known already would come without the line.
            for h in [header::ACCEPT_ENCODING, header::IF_NONE_MATCH, header::IF_MODIFIED_SINCE] {
                req.headers_mut().remove(h);
            }
        }
        let head = req.method() == Method::HEAD;
        let mut res = match async { forward(door.dial().await?, req).await }.await {
            Ok(r) => r,
            Err(_) => return Response::builder().status(StatusCode::BAD_GATEWAY).header(header::CONTENT_TYPE, "text/html").body(full(format!("<p>Port {} does not answer yet. This page reloads when it does.</p>{LINE}", door.port))).unwrap(),
        };
        swap(res.headers_mut(), &[header::LOCATION, header::ACCESS_CONTROL_ALLOW_ORIGIN], &its, &mine);
        let html = res.headers().get(header::CONTENT_TYPE).and_then(|t| t.to_str().ok()).is_some_and(|t| t.starts_with("text/html"));
        if !page || !html || head || res.headers().contains_key(header::CONTENT_ENCODING) || res.status() == StatusCode::NO_CONTENT || res.status() == StatusCode::NOT_MODIFIED {
            return res;
        }
        res.headers_mut().remove(header::CONTENT_LENGTH);
        res.map(|b| Longer(b, Some(LINE.into())).boxed_unsync())
    }
}

/// Whoever had it before may just be leaving.
async fn listen(at: u16) -> std::io::Result<TcpListener> {
    for _ in 0..20 {
        if let Ok(l) = TcpListener::bind(("127.0.0.1", at)).await {
            return Ok(l);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    TcpListener::bind(("127.0.0.1", at)).await
}

/// Leads visitors of a published port to this one, for as long as the connection is open.
async fn detour(port: u16, to: u16) -> Res<crate::cli::containers::Raw> {
    let all = get("/containers/json").await?;
    if !all.as_array().into_iter().flatten().flat_map(|c| c["Ports"].as_array().into_iter().flatten()).any(|p| p["PublicPort"] == port && p["Type"] == "tcp") {
        return Err("no container has this port".into());
    }
    raw(&format!("/_cr8/page?port={port}&to={to}"), Value::Null).await
}

/// The address to show it at, if one was chosen, and the published port.
fn ports(s: &str) -> Res<(Option<u16>, u16)> {
    let wrong = || format!("--page {s}: write the port your page is published at, like 3000, or 8000:3000 to choose the new one too");
    let read = |p: &str| p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(wrong);
    match s.split_once(':') {
        Some((at, port)) => Ok((Some(read(at)?), read(port)?)),
        None => Ok((None, read(s)?)),
    }
}

fn swap(headers: &mut HeaderMap, names: &[header::HeaderName], from: &str, to: &str) {
    for n in names {
        if let Some(new) = headers.get(n).and_then(|v| v.to_str().ok()).filter(|v| v.contains(from)).and_then(|v| v.replacen(from, to, 1).parse().ok()) {
            headers.insert(n, new);
        }
    }
}

/// A body with something added at its end.
struct Longer(Body, Option<Bytes>);

impl hyper::body::Body for Longer {
    type Data = Bytes;
    type Error = crate::Error;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, crate::Error>>> {
        match Pin::new(&mut self.0).poll_frame(cx) {
            Poll::Ready(None) => Poll::Ready(self.1.take().map(|b| Ok(Frame::data(b)))),
            p => p,
        }
    }
    fn is_end_stream(&self) -> bool {
        self.1.is_none() && self.0.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_texts() {
        assert_eq!((ports("3000").unwrap(), ports("8000:3000").unwrap(), ports("60000").unwrap()), ((None, 3000), (Some(8000), 3000), (None, 60000)));
        assert!(ports("web").is_err() && ports("0").is_err() && ports("1:2:3").is_err());
    }

    #[test]
    fn pages_get_the_line() {
        crate::runtime().block_on(async {
            let behind = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = behind.local_addr().unwrap().port();
            tokio::spawn(async move {
                while let Ok((io, _)) = behind.accept().await {
                    tokio::spawn(serve_connection(io, move |req| async move {
                        assert_eq!(req.headers()[header::HOST], format!("localhost:{port}"));
                        let kind = if req.uri().path() == "/data" { "application/json" } else { "text/html; charset=utf-8" };
                        Response::builder().header(header::CONTENT_TYPE, kind).body(full("<p>hi</p>")).unwrap()
                    }));
                }
            });
            let at = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let page = Page::open(&[format!("{at}:{port}")]).await.unwrap();
            let ask = |path: &'static str| async move {
                let req = Request::builder().uri(path).header(header::HOST, format!("localhost:{at}")).header(header::ACCEPT, "text/html").body(empty()).unwrap();
                String::from_utf8(send(TcpStream::connect(("127.0.0.1", at)).await.unwrap(), req).await.unwrap().into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
            };
            assert_eq!((ask("/").await, ask("/data").await), (format!("<p>hi</p>{LINE}"), "<p>hi</p>".to_owned()));
            let state = |s: String| serde_json::from_str::<serde_json::Value>(&s).unwrap();
            let before = state(ask("/_cr8/changed").await);
            page.problem("broken");
            let after = state(ask("/_cr8/changed").await);
            assert_eq!((&after["version"], &after["problem"]), (&before["version"], &json!("broken")));
            page.renew().await;
            assert_ne!(state(ask("/_cr8/changed").await)["version"], before["version"]);
        });
    }
}
