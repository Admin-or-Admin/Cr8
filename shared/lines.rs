//! Lines into the small Linux machine that macOS and Windows Home run the engine in: published ports, and what follows its events.
use crate::{http::*, machine::Machine};
use hyper::Method;
use std::{collections::HashMap, net::SocketAddr, sync::{Arc, Weak}, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
    sync::mpsc,
};

/// Where the guest listens for connections to published ports, see guest.rs.
pub const PORTS: u32 = 2;

/// A connection to a container's own address, which only the machine knows the way to.
pub async fn reach(m: &Machine, ip: &str, port: u16) -> crate::Res<impl Io + use<>> {
    let mut io = m.connect(PORTS).await?;
    io.write_all(format!("at {ip} {port}\n").as_bytes()).await?;
    Ok(io)
}

pub async fn serve_tcp(m: Weak<Machine>, l: TcpListener, port: u16) {
    let mut open = tokio::task::JoinSet::new();
    loop {
        while open.try_join_next().is_some() {}
        let Ok((visitor, from)) = l.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let Some(m) = m.upgrade() else { return };
        open.spawn(async move {
            let Some(mut visitor) = crate::detour::lead(visitor, from, port).await else { return };
            let _ = visitor.set_nodelay(true);
            let Ok(mut io) = m.connect(PORTS).await else { return };
            drop(m);
            if io.write_all(format!("tcp {port}\n").as_bytes()).await.is_ok() {
                let _ = tokio::io::copy_bidirectional_with_sizes(&mut visitor, &mut io, 65536, 65536).await;
            }
        });
    }
}

/// Every visitor gets a line of its own into the machine, so that answers find their way back. A silent one ends after a minute.
pub async fn serve_udp(m: Weak<Machine>, socket: Arc<UdpSocket>, port: u16) {
    let mut visitors: HashMap<SocketAddr, mpsc::Sender<Vec<u8>>> = HashMap::new();
    let mut lines = tokio::task::JoinSet::new();
    let mut data = vec![0; 2 + 65536];
    loop {
        // Each datagram travels behind its length.
        let Ok((n, from)) = socket.recv_from(&mut data[2..]).await else { continue };
        data[..2].copy_from_slice(&(n as u16).to_be_bytes());
        if lines.try_join_next().is_some() {
            while lines.try_join_next().is_some() {}
            visitors.retain(|_, tx| !tx.is_closed());
        }
        let tx = visitors.entry(from).or_insert_with(|| {
            let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
            let (m, socket) = (m.clone(), socket.clone());
            lines.spawn(async move {
                let Some(m) = m.upgrade() else { return };
                let Ok(mut io) = m.connect(PORTS).await else { return };
                drop(m);
                if io.write_all(format!("udp {port}\n").as_bytes()).await.is_err() {
                    return;
                }
                let (mut back, mut into) = io.into_split();
                let answers = async {
                    let mut d = vec![];
                    while let Ok(n) = back.read_u16().await {
                        d.resize(n as usize, 0);
                        if back.read_exact(&mut d).await.is_err() {
                            break;
                        }
                        let _ = socket.send_to(&d, from).await;
                    }
                };
                let questions = async {
                    while let Ok(Some(d)) = tokio::time::timeout(Duration::from_secs(60), rx.recv()).await {
                        if into.write_all(&d).await.is_err() {
                            break;
                        }
                    }
                };
                tokio::select! { () = answers => {}, () = questions => {} }
            });
            tx
        });
        let _ = tx.try_send(data[..n + 2].to_vec());
    }
}

/// Ports change when containers do.
pub async fn follow(m: Weak<Machine>) {
    loop {
        let Some(now) = m.upgrade() else { return };
        let events = async { checked(send(now.dial().await?, request(Method::GET, &format!("/events?filters={}", enc(r#"{"type":["container"]}"#)), empty())?).await?).await };
        let events = tokio::time::timeout(Duration::from_secs(5), events).await;
        drop(now);
        if let Ok(Ok(events)) = events {
            let mut body = events.into_body();
            while let Some(Ok(_)) = http_body_util::BodyExt::frame(&mut body).await {
                let Some(m) = m.upgrade() else { return };
                let _ = tokio::time::timeout(Duration::from_secs(5), m.publish()).await;
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

pub async fn give_back(m: Weak<Machine>, mut wanted: mpsc::Receiver<()>) {
    // Once an hour as well, for what containers delete themselves.
    while !matches!(tokio::time::timeout(Duration::from_secs(3600), wanted.recv()).await, Ok(None)) {
        tokio::time::sleep(Duration::from_secs(5)).await; // often more follows
        while wanted.try_recv().is_ok() {}
        let Some(m) = m.upgrade() else { return };
        if let Err(e) = m.call(Method::POST, "/_vm/trim").await {
            eprintln!("giving space back: {e}");
        }
    }
}
