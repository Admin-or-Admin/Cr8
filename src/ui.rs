//! The window: a page served by this short-lived process, which ends with the window, so a closed window costs nothing.
use crate::{Res, engine::serve_connection, http::*, insight, platform, sock};
use http_body_util::{BodyExt, Limited, channel::Channel};
use hyper::{Method, Request, Response, StatusCode, body::Incoming, header};
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

const PAGE: &str = include_str!("../ui/index.html");
const CSP: &str = "default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

struct Window {
    host: String,
    token: String,
    open: AtomicUsize,
}

pub async fn open() -> Res<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let host = listener.local_addr()?.to_string();
    let w = Arc::new(Window { host, token: platform::random_token()?, open: AtomicUsize::new(0) });
    let url = format!("http://{}/?t={}", w.host, w.token);
    if std::env::var_os("BD_NO_BROWSER").is_some() {
        println!("{url}");
    } else {
        platform::open_url(&url)?;
    }
    let w2 = w.clone();
    let accept = async move {
        loop {
            if let Ok((io, _)) = listener.accept().await {
                let w = w2.clone();
                tokio::spawn(serve_connection(io, move |req| w.clone().handle(req)));
            }
        }
    };
    let closed = async {
        let mut quiet = 0;
        while quiet < 15 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            quiet = if w.open.load(SeqCst) > 0 { 0 } else { quiet + 1 };
        }
    };
    tokio::select! { () = accept => {}, () = closed => {} }
    Ok(())
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

impl Window {
    /// This port controls the engine, so other websites and other users must not get through.
    fn blocked<B>(&self, req: &Request<B>) -> Option<&'static str> {
        let head = |k| req.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
        let origin = head(header::ORIGIN);
        let cookie = head(header::COOKIE).split("; ").find_map(|c| c.strip_prefix("bd=")).unwrap_or("");
        if head(header::HOST) != self.host {
            Some("wrong host")
        } else if !origin.is_empty() && origin != format!("http://{}", self.host) {
            Some("wrong origin")
        } else if !same(cookie, &self.token) {
            Some("Open this window with: bd")
        } else {
            None
        }
    }

    async fn handle(self: Arc<Self>, mut req: Request<Incoming>) -> Response<Body> {
        let path = req.uri().path().to_owned();
        if path == "/" && req.headers().get(header::HOST).is_some_and(|h| h == self.host.as_str()) && same(&query(req.uri(), "t"), &self.token) {
            let cookie = format!("bd={}; Path=/; HttpOnly; SameSite=Strict", self.token);
            return Response::builder().status(StatusCode::SEE_OTHER).header(header::LOCATION, "/").header(header::SET_COOKIE, cookie).body(empty()).unwrap();
        }
        if let Some(reason) = self.blocked(&req) {
            return fail(StatusCode::FORBIDDEN, reason);
        }
        if path == "/" {
            return Response::builder().header(header::CONTENT_TYPE, "text/html; charset=utf-8").header(header::CONTENT_SECURITY_POLICY, CSP).body(full(PAGE)).unwrap();
        }
        if path == "/bd/alive" {
            return self.alive();
        }
        let result = async {
            if path.starts_with("/docker/") {
                let target = req.uri().path_and_query().unwrap().as_str()["/docker".len()..].parse()?;
                *req.uri_mut() = target;
                req.headers_mut().remove(header::COOKIE);
                return forward(platform::dial(&sock()).await.map_err(|e| format!("The BetterDocker service does not answer: {e}"))?, req.map(stream), ()).await;
            }
            let id = path.rsplit('/').next().unwrap_or("");
            Ok(match (req.method(), path.trim_end_matches(id)) {
                (&Method::GET, "/bd/why/") => reply(&serde_json::to_value(insight::why(id).await?)?),
                (&Method::POST, "/bd/shell/") => {
                    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err("bad container id".into());
                    }
                    platform::open_shell(id)?;
                    reply(&json!("ok"))
                }
                (&Method::GET, "/bd/") if id == "ready" => reply(&json!(insight::ready_times().await)),
                (&Method::GET, "/bd/") if id == "junk" => reply(&serde_json::to_value(insight::find_junk(true, true).await?)?),
                (&Method::POST, "/bd/") if id == "junk" => {
                    let items: Vec<insight::Junk> = serde_json::from_slice(&Limited::new(req.into_body(), 4 << 20).collect().await?.to_bytes())?;
                    let (freed, problems) = insight::remove_junk(&items).await;
                    reply(&json!({ "freed": freed, "problems": problems }))
                }
                _ => fail(StatusCode::NOT_FOUND, "not found"),
            })
        };
        result.await.unwrap_or_else(|e: crate::Error| fail(StatusCode::BAD_GATEWAY, e))
    }

    /// The page keeps this request open; when it ends, the window is gone.
    fn alive(self: Arc<Self>) -> Response<Body> {
        let (mut tx, body) = Channel::<_, crate::Error>::new(1);
        self.open.fetch_add(1, SeqCst);
        tokio::spawn(async move {
            while tx.send_data("\n".into()).await.is_ok() {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            self.open.fetch_sub(1, SeqCst);
        });
        Response::new(body.boxed_unsync())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_page_gets_through() {
        let w = Window { host: "127.0.0.1:5".into(), token: "secret".into(), open: AtomicUsize::new(0) };
        let ask = |host: &str, origin: &str, cookie: &str| {
            let mut r = Request::builder().header("host", host).header("cookie", cookie);
            if !origin.is_empty() {
                r = r.header("origin", origin);
            }
            w.blocked(&r.body(()).unwrap())
        };
        assert_eq!(ask("127.0.0.1:5", "", "a=b; bd=secret"), None);
        assert_eq!(ask("127.0.0.1:5", "http://127.0.0.1:5", "bd=secret"), None);
        assert!(ask("evil.com", "", "bd=secret").is_some()); // DNS rebinding
        assert!(ask("127.0.0.1:5", "http://evil.com", "bd=secret").is_some());
        assert!(ask("127.0.0.1:5", "", "bd=guess").is_some() && ask("127.0.0.1:5", "", "").is_some());
    }
}
