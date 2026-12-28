//! Small HTTP/1 helpers over named pipes and Unix sockets.
use crate::{Res, platform};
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

/// Errors use the engine's own format, so the docker CLI prints the message.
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

/// Passes a request on, including `docker exec` style connections that turn into raw streams.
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

/// Calls the BetterDocker service.
pub async fn call(method: Method, path: &str, body: Body) -> Res<Response<Incoming>> {
    let io = platform::dial(&crate::sock()).await.map_err(|e| format!("BetterDocker is not running. Run: bd doctor ({e})"))?;
    checked(send(io, request(method, path, body)?).await?).await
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
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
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
