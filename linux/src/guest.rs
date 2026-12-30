//! The service inside the small Linux machine that Cr8 runs on a Mac.
//! The Mac reaches it over vsock, a direct line between the two that no network, firewall or VPN can get in the way of.
use crate::{Res, http::*, service::{Engine, serve_connection}};
use http_body_util::BodyExt;
use hyper::{Request, Response, StatusCode, body::Incoming};
use serde_json::json;
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket, UnixStream},
};

/// The Docker API, and connections to published ports.
pub const API: u32 = 1;
pub const PORTS: u32 = 2;

pub fn is_guest() -> bool {
    std::env::var_os("CR8_GUEST").is_some()
}

/// The machine gets its address while the engine already starts. What needs the network waits here, which it does only once.
pub fn network_ready() {
    static READY: std::sync::Once = std::sync::Once::new();
    if is_guest() {
        READY.call_once(|| {
            let begin = std::time::Instant::now();
            while !std::path::Path::new("/run/network").exists() && begin.elapsed().as_secs() < 25 {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        });
    }
}

pub fn listen(engine: &Arc<Engine>) -> Res<()> {
    let (api, ports) = (accept(API)?, accept(PORTS)?);
    let e = engine.clone();
    tokio::spawn(each(api, move |io| {
        let e = e.clone();
        serve_connection(io, move |req| e.clone().handle(req))
    }));
    tokio::spawn(each(ports, |io| async move {
        if let Err(e) = connect(io).await {
            eprintln!("a published port: {e}");
        }
    }));
    Ok(())
}

async fn each<F: Future<Output = ()> + Send + 'static>(mut from: tokio::sync::mpsc::Receiver<OwnedFd>, f: impl Fn(UnixStream) -> F) {
    while let Some(fd) = from.recv().await {
        // Reading and writing a vsock connection works like any other stream socket.
        let io = std::os::unix::net::UnixStream::from(fd);
        if io.set_nonblocking(true).is_ok()
            && let Ok(io) = UnixStream::from_std(io)
        {
            tokio::spawn(f(io));
        }
    }
}

fn accept(port: u32) -> Res<tokio::sync::mpsc::Receiver<OwnedFd>> {
    // SAFETY: plain calls; the address is a live local of the size that is passed, and new descriptors are ours alone.
    let socket = unsafe {
        let fd = libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let mut address: libc::sockaddr_vm = std::mem::zeroed();
        (address.svm_family, address.svm_port, address.svm_cid) = (libc::AF_VSOCK as _, port, libc::VMADDR_CID_ANY);
        if libc::bind(fd.as_raw_fd(), (&raw const address).cast(), size_of_val(&address) as _) < 0 || libc::listen(fd.as_raw_fd(), 128) < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        fd
    };
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    std::thread::spawn(move || {
        loop {
            // SAFETY: a null address is allowed; the new descriptor is ours alone.
            let fd = unsafe { libc::accept4(socket.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC) };
            if fd < 0 {
                std::thread::sleep(std::time::Duration::from_millis(50));
            } else if tx.blocking_send(unsafe { OwnedFd::from_raw_fd(fd) }).is_err() {
                return;
            }
        }
    });
    Ok(rx)
}

/// The Mac sends one line, "tcp 8080" or "udp 8080", and gets that port's connection.
async fn connect(mut io: UnixStream) -> Res<()> {
    let mut line = vec![];
    loop {
        match io.read_u8().await? {
            b'\n' => break,
            b if line.len() < 32 => line.push(b),
            _ => return Err("not a port".into()),
        }
    }
    let line = String::from_utf8(line)?;
    let (kind, port) = line.split_once(' ').ok_or("not a port")?;
    let port: u16 = port.parse()?;
    if kind == "tcp" {
        let mut to = TcpStream::connect(("127.0.0.1", port)).await?;
        to.set_nodelay(true)?;
        let _ = tokio::io::copy_bidirectional_with_sizes(&mut io, &mut to, 65536, 65536).await;
        return Ok(());
    }
    // Each datagram travels behind its length.
    let udp = UdpSocket::bind("127.0.0.1:0").await?;
    udp.connect(("127.0.0.1", port)).await?;
    let (mut from, mut to) = io.split();
    let inward = async {
        loop {
            let mut data = vec![0; from.read_u16().await? as usize];
            from.read_exact(&mut data).await?;
            let _ = udp.send(&data).await;
        }
        #[allow(unreachable_code)]
        Res::Ok(())
    };
    let outward = async {
        let mut data = vec![0; 65536];
        loop {
            // An error here only says that nobody listened to the last one.
            if let Ok(n) = udp.recv(&mut data[2..]).await {
                let size = (n as u16).to_be_bytes();
                data[..2].copy_from_slice(&size);
                to.write_all(&data[..n + 2]).await?;
            }
        }
        #[allow(unreachable_code)]
        Res::Ok(())
    };
    tokio::select! { _ = inward => {}, _ = outward => {} }
    Ok(())
}

/// What only the Mac asks.
pub async fn handle(engine: &Arc<Engine>, req: Request<Incoming>) -> Response<Body> {
    let path = req.uri().path().to_owned();
    match path.as_str() {
        // The machine's clock stands still while the Mac sleeps.
        "/_vm/clock" => {
            if let Ok(now) = query(req.uri(), "now").parse::<f64>() {
                let here = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
                if (now - here).abs() > 0.5 {
                    let t = libc::timespec { tv_sec: now as _, tv_nsec: (now.fract() * 1e9) as _ };
                    // SAFETY: the time is a live local.
                    unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &t) };
                }
            }
            let _ = req.into_body().collect().await;
            let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
            let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.split_whitespace().nth(1)?.parse::<u64>().ok()).unwrap_or(0) * 1024;
            // Files that are in use count as used, or programs would have to read themselves from the disk again and again.
            let available = field("MemAvailable").saturating_sub(field("Active(file)"));
            let reread = std::fs::read_to_string("/proc/vmstat").unwrap_or_default().lines().find_map(|l| l.strip_prefix("workingset_refault_file ")?.parse::<u64>().ok()).unwrap_or(0);
            reply(&json!({ "total": field("MemTotal"), "available": available, "reread": reread * 4096 }))
        }
        // Gives deleted data back to the Mac.
        "/_vm/trim" => match {
            trim().await
        } {
            Ok(o) if o.status.success() => reply(&json!(String::from_utf8_lossy(&o.stdout).trim())),
            Ok(o) => fail(StatusCode::INTERNAL_SERVER_ERROR, String::from_utf8_lossy(&o.stderr).trim()),
            Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        },
        // Files changed on the Mac. Nobody in here would notice, so we do to them what makes Linux say "modified":
        // set the time of the last change to what it already is.
        "/_vm/touched" => {
            let Ok(body) = req.into_body().collect().await else { return fail(StatusCode::BAD_REQUEST, "no list") };
            let list: Vec<String> = serde_json::from_slice(&body.to_bytes()).unwrap_or_default();
            let _ = tokio::task::spawn_blocking(move || {
                for path in list {
                    use std::os::unix::fs::MetadataExt;
                    let (Ok(m), Ok(p)) = (std::fs::symlink_metadata(&path), std::ffi::CString::new(path)) else { continue };
                    let times = [libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT }, libc::timespec { tv_sec: m.mtime() as _, tv_nsec: m.mtime_nsec() as _ }];
                    // SAFETY: the path is NUL-terminated and there are two times, as the call wants.
                    unsafe { libc::utimensat(libc::AT_FDCWD, p.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
                }
            })
            .await;
            reply(&json!("ok"))
        }
        "/_vm/off" => {
            engine.stop().await;
            // What was deleted a moment ago gives its space back before the machine is gone.
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), trim()).await;
            // SAFETY: plain call.
            unsafe { libc::sync() };
            match std::process::Command::new("poweroff").spawn() {
                Ok(_) => reply(&json!("ok")),
                Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
            }
        }
        _ => fail(StatusCode::NOT_FOUND, "no such request"),
    }
}

/// Tells the Mac which parts of the disks are empty, so their files shrink. /temp is only a disk if one was chosen.
async fn trim() -> std::io::Result<std::process::Output> {
    let run = |dir| async move { tokio::process::Command::new("fstrim").args(["-v", dir]).output().await };
    // Images are in a compressed file system of their own, inside the big one, so it goes first. What was deleted there
    // is only free after it was written down twice.
    let sync = || tokio::task::spawn_blocking(|| (0..2).for_each(|_| unsafe { libc::sync() })); // SAFETY: plain call.
    let _ = sync().await;
    let _ = run("/data/engine/layers").await;
    let _ = run("/temp").await;
    let _ = sync().await;
    run("/data").await
}
