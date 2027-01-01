//! Small HTTP/1 helpers over named pipes and Unix sockets.
use crate::Res;
#[cfg(not(test))]
use crate::platform;
use http_body_util::{BodyExt, Empty, Full, combinators::UnsyncBoxBody};
use hyper::{Method, Request, Response, StatusCode, body::Bytes, body::Incoming, header, upgrade};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};

pub type Body = UnsyncBoxBody<Bytes, crate::Error>;

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Io for T {}

pub fn full(b: impl Into<Bytes>) -> Body {
    Full::new(b.into()).map_err(|e| match e {}).boxed_unsync()
}

pub fn empty() -> Body {
    Empty::new().map_err(|e| match e {}).boxed_unsync()
}

pub fn stream(b: Incoming) -> Body {
    b.map_err(Into::into).boxed_unsync()
}

pub fn reply(v: &Value) -> Response<Body> {
    respond(StatusCode::OK, v)
}

/// Errors use the engine's own format, so every client prints the message.
pub fn fail(code: StatusCode, e: impl ToString) -> Response<Body> {
    respond(code, &json!({ "message": e.to_string() }))
}

fn respond(code: StatusCode, v: &Value) -> Response<Body> {
    Response::builder().status(code).header(header::CONTENT_TYPE, "application/json").body(full(v.to_string())).unwrap()
}

/// Sends one request over a fresh connection.
pub async fn send(io: impl Io, req: Request<Body>) -> Res<Response<Incoming>> {
    let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await?;
    tokio::spawn(conn.with_upgrades());
    Ok(tx.send_request(req).await?)
}

/// Passes a request on, including connections of `exec` and the like that turn into raw streams.
pub async fn forward(io: impl Io, mut req: Request<Body>) -> Res<Response<Body>> {
    let client = upgrade::on(&mut req);
    let mut res = send(io, req).await?;
    if res.status() == StatusCode::SWITCHING_PROTOCOLS {
        let engine = upgrade::on(&mut res);
        tokio::spawn(async move {
            if let (Ok(a), Ok(b)) = tokio::join!(client, engine) {
                let (mut a, mut b) = (TokioIo::new(a), TokioIo::new(b));
                let _ = tokio::io::copy_bidirectional_with_sizes(&mut a, &mut b, 65536, 65536).await;
            }
        });
        return Ok(res.map(|_| empty()));
    }
    Ok(res.map(stream))
}

pub fn request(method: Method, path: &str, body: Body) -> Res<Request<Body>> {
    Ok(Request::builder().method(method).uri(path).header(header::HOST, "docker").header(header::CONTENT_TYPE, "application/json").body(body)?)
}

/// Turns an error status into the message the engine sent with it.
pub async fn checked(res: Response<Incoming>) -> Res<Response<Incoming>> {
    if res.status().as_u16() < 400 {
        return Ok(res);
    }
    let status = res.status();
    let body = res.into_body().collect().await?.to_bytes();
    let msg = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["message"].as_str().map(str::to_owned));
    Err(msg.unwrap_or_else(|| status.to_string()).into())
}

/// Connects to the Cr8 service. Unit tests get a stand-in, so they never talk to a real one.
#[cfg(not(test))]
pub async fn connect() -> std::io::Result<impl Io> {
    platform::dial(&crate::sock()).await
}
#[cfg(test)]
pub use fake::connect;

/// Calls the Cr8 service.
pub async fn call(method: Method, path: &str, body: Body) -> Res<Response<Incoming>> {
    call_with(method, path, body, &[]).await
}

pub async fn call_with(method: Method, path: &str, body: Body, headers: &[(&'static str, String)]) -> Res<Response<Incoming>> {
    let io = connect().await.map_err(|e| format!("Cr8 is not running. Run: cr8 doctor ({e})"))?;
    let mut req = request(method, path, body)?;
    for (name, value) in headers {
        req.headers_mut().insert(*name, value.parse()?);
    }
    // When a file could not be read halfway, that is what went wrong, and not the connection.
    let res = send(io, req).await.map_err(|e| e.source().filter(|_| e.is::<hyper::Error>()).map(ToString::to_string).map_or(e, Into::into))?;
    checked(res).await
}

pub async fn get(path: &str) -> Res<Value> {
    json_body(call(Method::GET, path, empty()).await?).await
}

pub async fn post(path: &str, body: Value) -> Res<()> {
    call(Method::POST, path, if body.is_null() { empty() } else { full(body.to_string()) }).await?.into_body().collect().await?;
    Ok(())
}

pub async fn json_body(res: Response<Incoming>) -> Res<Value> {
    Ok(serde_json::from_slice(&res.into_body().collect().await?.to_bytes())?)
}

/// Percent-encodes one URL component.
pub fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { out.push(b as char) } else { out += &format!("%{b:02X}") }
    }
    out
}

/// Reads one value from a query string.
pub fn query(req_uri: &hyper::Uri, key: &str) -> String {
    let raw = req_uri.query().unwrap_or("").split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key)).map_or("", |(_, v)| v);
    dec(&raw.replace('+', " "))
}

/// Undoes percent-encoding.
pub fn dec(raw: &str) -> String {
    let (mut out, mut it) = (Vec::new(), raw.bytes());
    while let Some(b) = it.next() {
        if b == b'%' {
            let hex = [it.next().unwrap_or(0), it.next().unwrap_or(0)];
            out.push(std::str::from_utf8(&hex).ok().and_then(|h| u8::from_str_radix(h, 16).ok()).unwrap_or(b'?'));
        } else {
            out.push(b);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A time in the words Docker uses.
pub fn ago(seconds: i64) -> String {
    let s = seconds.max(0);
    match s {
        0 => "Less than a second".into(),
        1 => "1 second".into(),
        2..60 => format!("{s} seconds"),
        60..120 => "About a minute".into(),
        120..3600 => format!("{} minutes", s / 60),
        3600..7200 => "About an hour".into(),
        7200..172_800 => format!("{} hours", s / 3600),
        172_800..1_209_600 => format!("{} days", s / 86_400),
        1_209_600..5_184_000 => format!("{} weeks", s / 604_800),
        _ => format!("{} months", s / 2_592_000),
    }
}

pub fn base64_decode(s: &str) -> Res<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(s.len() * 3 / 4), 0u32, 0);
    for b in s.trim_end().trim_end_matches('=').bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err("bad base64".into()),
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

pub fn base64_encode(b: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// The service in unit tests of the command line: a function that gets method, path and body, and says what to answer.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::{cell::RefCell, sync::Arc};

    type Answer = Arc<dyn Fn(&str, &str, Value) -> Res<Value> + Send + Sync>;
    thread_local!(static ANSWER: RefCell<Option<Answer>> = const { RefCell::new(None) });

    /// For this test only, because each runs in a thread of its own.
    pub fn serve(answer: impl Fn(&str, &str, Value) -> Res<Value> + Send + Sync + 'static) {
        ANSWER.set(Some(Arc::new(answer)));
    }

    pub async fn connect() -> std::io::Result<impl Io> {
        let answer = ANSWER.with_borrow(Clone::clone).ok_or(std::io::Error::other("this test has no service"))?;
        let (here, there) = tokio::io::duplex(1 << 16);
        tokio::spawn(crate::service::serve_connection(there, move |req| {
            let answer = answer.clone();
            async move {
                let (method, path) = (req.method().to_string(), req.uri().to_string());
                let body = req.into_body().collect().await.unwrap().to_bytes();
                match answer(&method, &path, serde_json::from_slice(&body).unwrap_or_default()) {
                    Ok(v) => reply(&v),
                    Err(e) => fail(StatusCode::NOT_FOUND, e),
                }
            }
        }));
        Ok(here)
    }
}
