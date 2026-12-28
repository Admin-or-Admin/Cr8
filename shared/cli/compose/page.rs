//! Passes a published port on under a second address, and adds one line to each web page: with it, the page reloads
//! itself when a service is new, and shows what went wrong when it could not be built.
use crate::{Res, http::*, service::serve_connection};
use hyper::{HeaderMap, Method, Request, Response, StatusCode, body::{Bytes, Frame, Incoming, SizeHint}, header};
use serde_json::json;
use std::{pin::Pin, sync::Arc, task::{Context, Poll}, time::Duration};
use http_body_util::BodyExt;
use tokio::{net::{TcpListener, TcpStream}, sync::watch};

const LINE: &str = "<script src=\"/_cr8/reload.js\"></script>";
const SCRIPT: &str = r#"(async () => {
  let version, state = 0, box;
  for (;;) {
    try {
      const now = await (await fetch('/_cr8/changed?state=' + state)).json();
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
    } catch { await new Promise(r => setTimeout(r, 1000)); }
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
    ports: Vec<(u16, u16)>,
    state: Arc<watch::Sender<State>>,
}

impl Page {
    /// "3000" is seen at 13000, and "8000:3000" at 8000. Only this computer can open it.
    pub async fn open(wanted: &[String]) -> Res<Page> {
        // The time, so that a page also notices when hot reload itself was started anew.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64;
        let page = Page { ports: wanted.iter().map(|w| ports(w)).collect::<Res<_>>()?, state: Arc::new(watch::channel(State { version: now, state: now, problem: String::new() }).0) };
        for &(at, port) in &page.ports {
            let first = TcpListener::bind(("127.0.0.1", at)).await.map_err(|e| format!("--page {at}:{port}: {e}. Choose another one, for example --page 8123:{port}"))?;
            // Browsers try this one first for "localhost".
            for listener in [Some(first), TcpListener::bind(("::1", at)).await.ok()].into_iter().flatten() {
                let page = page.clone();
                tokio::spawn(async move {
                    loop {
                        let Ok((io, _)) = listener.accept().await else {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        };
                        let page = page.clone();
                        tokio::spawn(serve_connection(io, move |req| page.clone().answer(req, at, port)));
                    }
                });
            }
        }
        Ok(page)
    }

    pub fn addresses(&self) -> Vec<String> {
        self.ports.iter().map(|p| format!("http://localhost:{}", p.0)).collect()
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
        for (_, port) in &self.ports {
            for _ in 0..150 {
                let asked = async { send(dial(*port).await?, Request::builder().method(Method::HEAD).uri("/").header(header::HOST, format!("localhost:{port}")).body(empty())?).await };
                if tokio::time::timeout(Duration::from_secs(5), asked).await.is_ok_and(|r| r.is_ok()) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        self.state.send_modify(|s| (s.version, s.state) = (s.version + 1, s.state + 1));
    }

    async fn answer(self, req: Request<Incoming>, at: u16, port: u16) -> Response<Body> {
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
        let (mine, its) = (format!("localhost:{at}"), format!("localhost:{port}"));
        swap(req.headers_mut(), &[header::HOST, header::ORIGIN, header::REFERER], &mine, &its);
        if page {
            // Packed pages could not be added to, and a page that is known already would come without the line.
            for h in [header::ACCEPT_ENCODING, header::IF_NONE_MATCH, header::IF_MODIFIED_SINCE] {
                req.headers_mut().remove(h);
            }
        }
        let head = req.method() == Method::HEAD;
        let mut res = match async { forward(dial(port).await?, req).await }.await {
            Ok(r) => r,
            Err(_) => return Response::builder().status(StatusCode::BAD_GATEWAY).header(header::CONTENT_TYPE, "text/html").body(full(format!("<p>Port {port} does not answer yet. This page reloads when it does.</p>{LINE}"))).unwrap(),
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

fn ports(s: &str) -> Res<(u16, u16)> {
    let wrong = || format!("--page {s}: write the port your page is published at, like 3000, or 8000:3000 to choose the new one too");
    let read = |p: &str| p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(wrong);
    match s.split_once(':') {
        Some((at, port)) => Ok((read(at)?, read(port)?)),
        None => {
            let port = read(s)?;
            Ok((if port < 50000 { port + 10000 } else { port - 10000 }, port))
        }
    }
}

async fn dial(port: u16) -> Res<TcpStream> {
    match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(s) => Ok(s),
        Err(_) => Ok(TcpStream::connect(("::1", port)).await?),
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
        assert_eq!((ports("3000").unwrap(), ports("8000:3000").unwrap(), ports("60000").unwrap()), ((13000, 3000), (8000, 3000), (50000, 60000)));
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
