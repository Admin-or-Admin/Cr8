//! Hot reload shows a page at the port it always had. While it is on, visitors from this computer who come to that port
//! are led through it. When it ends, also by a crash, they go straight to the container again.
use crate::{Res, http::*};
use hyper::{Request, Response, StatusCode, body::Incoming, header};
use hyper_util::rt::TokioIo;
use std::{collections::{HashMap, HashSet}, net::{Ipv4Addr, Ipv6Addr, SocketAddr}, sync::{LazyLock, Mutex, atomic::{AtomicU64, Ordering::Relaxed}}};
use tokio::{io::{AsyncReadExt, copy_bidirectional}, net::{TcpSocket, TcpStream}};

/// Published port, to where hot reload listens, with a number for each time it was asked for.
static DETOURS: LazyLock<Mutex<HashMap<u16, (u16, u64)>>> = LazyLock::new(Mutex::default);
/// Connections that hot reload itself makes to the container, by the port they come from.
static THROUGH: LazyLock<Mutex<HashSet<u16>>> = LazyLock::new(Mutex::default);

/// Leads a visitor of a published port through hot reload, if that is on. Otherwise gives the visitor back.
pub async fn lead(mut visitor: TcpStream, from: SocketAddr, port: u16) -> Option<TcpStream> {
    let to = DETOURS.lock().unwrap().get(&port).map(|d| d.0);
    let Some(to) = to.filter(|_| from.ip().to_canonical().is_loopback() && !THROUGH.lock().unwrap().contains(&from.port())) else { return Some(visitor) };
    let Ok(mut page) = TcpStream::connect((Ipv4Addr::LOCALHOST, to)).await else { return Some(visitor) };
    let _ = (visitor.set_nodelay(true), page.set_nodelay(true));
    let _ = copy_bidirectional(&mut visitor, &mut page).await;
    None
}

/// `?port=8080&to=5000` makes a detour for as long as the connection stays open. Without `to`, the connection leads to
/// the published port itself, past the detour.
pub async fn answer(mut req: Request<Incoming>) -> Res<Response<Body>> {
    let port: u16 = query(req.uri(), "port").parse()?;
    let to = query(req.uri(), "to");
    if !req.headers().contains_key(header::UPGRADE) {
        return Err("this needs a connection that stays open".into());
    }
    let client = hyper::upgrade::on(&mut req);
    if to.is_empty() {
        let (mut container, pass) = through(port).await?;
        tokio::spawn(async move {
            let _pass = pass;
            if let Ok(c) = client.await {
                let _ = copy_bidirectional(&mut TokioIo::new(c), &mut container).await;
            }
        });
    } else {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let (to, number) = (to.parse()?, COUNT.fetch_add(1, Relaxed));
        DETOURS.lock().unwrap().insert(port, (to, number));
        tokio::spawn(async move {
            if let Ok(c) = client.await {
                let _ = TokioIo::new(c).read(&mut [0]).await; // nothing is ever sent, so this waits for the end
            }
            let mut all = DETOURS.lock().unwrap();
            if all.get(&port).is_some_and(|d| d.1 == number) {
                all.remove(&port);
            }
        });
    }
    Ok(Response::builder().status(StatusCode::SWITCHING_PROTOCOLS).header(header::CONNECTION, "Upgrade").header(header::UPGRADE, "tcp").body(empty())?)
}

struct Pass(u16);
impl Drop for Pass {
    fn drop(&mut self) {
        THROUGH.lock().unwrap().remove(&self.0);
    }
}

async fn through(port: u16) -> Res<(TcpStream, Pass)> {
    let connect = async |s: TcpSocket, me: SocketAddr, to: SocketAddr| {
        s.bind(me)?;
        let pass = Pass(s.local_addr()?.port());
        THROUGH.lock().unwrap().insert(pass.0); // before the other end can see it
        let io = s.connect(to).await?;
        let _ = io.set_nodelay(true);
        Res::Ok((io, pass))
    };
    match connect(TcpSocket::new_v4()?, (Ipv4Addr::LOCALHOST, 0).into(), (Ipv4Addr::LOCALHOST, port).into()).await {
        Ok(c) => Ok(c),
        Err(_) => connect(TcpSocket::new_v6()?, (Ipv6Addr::LOCALHOST, 0).into(), (Ipv6Addr::LOCALHOST, port).into()).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    #[test]
    fn visitors_are_led_through_the_page_and_back() {
        crate::runtime().block_on(async {
            let says = |word: &'static str| async move {
                let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = l.local_addr().unwrap().port();
                (port, async move {
                    while let Ok((io, from)) = l.accept().await {
                        // The container's port asks first, the page's does not.
                        let io = if word == "container" { lead(io, from, port).await } else { Some(io) };
                        if let Some(mut io) = io {
                            io.write_all(word.as_bytes()).await.unwrap();
                        }
                    }
                })
            };
            let ((port, container), (to, page)) = (says("container").await, says("page").await);
            tokio::spawn(container);
            let page = tokio::spawn(page);
            let read = async |mut io: TcpStream| {
                let mut s = String::new();
                io.read_to_string(&mut s).await.unwrap();
                s
            };
            let visit = async || read(TcpStream::connect(("127.0.0.1", port)).await.unwrap()).await;
            assert_eq!(visit().await, "container");
            DETOURS.lock().unwrap().insert(port, (to, 0));
            assert_eq!(visit().await, "page");
            let (io, _pass) = through(port).await.unwrap();
            assert_eq!(read(io).await, "container");
            page.abort();
            let _ = page.await;
            // Hot reload crashed. A program that another test starts right now can hold the page's port open for a moment longer.
            for _ in 0..100 {
                if visit().await == "container" {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("visitors do not come back to the container");
        });
    }
}
