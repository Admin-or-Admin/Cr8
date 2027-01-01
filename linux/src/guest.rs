//! The service inside the small Linux machine that Cr8 runs on a Mac.
//! The Mac reaches it over vsock, a direct line between the two that no network, firewall or VPN can get in the way of.
use crate::{Res, http::*, service::{Engine, serve_connection}};
use http_body_util::BodyExt;
use hyper::{Request, Response, StatusCode, body::Incoming};
use serde_json::json;
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf, unix::AsyncFd},
    net::{TcpStream, UdpSocket},
};

/// A vsock connection. Tokio's own sockets stop reading after a read that did not fill the buffer until more arrives,
/// but on Hyper-V such a read says nothing: the rest can be there already. This one goes on until Linux says it is empty.
struct Line(AsyncFd<OwnedFd>);

impl Line {
    fn new(fd: OwnedFd) -> std::io::Result<Line> {
        // SAFETY: plain call on a descriptor we own.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the descriptor is owned by what we hand over, so it stays the same one until that is dropped.
        Ok(Line(unsafe { AsyncFd::register(fd) }?))
    }
}

fn result(n: isize) -> std::io::Result<usize> {
    if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(n as usize) }
}

impl AsyncRead for Line {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        loop {
            let mut ready = ready!(self.0.poll_read_ready(cx))?;
            let to = buf.initialize_unfilled();
            // SAFETY: the buffer is valid for its whole length.
            if let Ok(r) = ready.try_io(|fd| result(unsafe { libc::recv(fd.as_raw_fd(), to.as_mut_ptr().cast(), to.len(), 0) })) {
                return Poll::Ready(r.map(|n| buf.advance(n)));
            }
        }
    }
}

impl AsyncWrite for Line {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        loop {
            let mut ready = ready!(self.0.poll_write_ready(cx))?;
            // SAFETY: the data is valid for its whole length.
            if let Ok(r) = ready.try_io(|fd| result(unsafe { libc::send(fd.as_raw_fd(), data.as_ptr().cast(), data.len(), libc::MSG_NOSIGNAL) })) {
                return Poll::Ready(r);
            }
        }
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        // SAFETY: plain call on a descriptor we own.
        Poll::Ready(result(unsafe { libc::shutdown(self.0.as_raw_fd(), libc::SHUT_WR) } as isize).map(drop))
    }
}

/// The Docker API, and connections to published ports.
pub const API: u32 = 1;
pub const PORTS: u32 = 2;

/// The machine is being switched off. A request that still comes in must not start the engine again: its containers would run for a
/// moment and then be cut off.
static LEAVING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn is_leaving() -> bool {
    LEAVING.load(std::sync::atomic::Ordering::SeqCst)
}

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

/// Mounts a folder of Windows, which offers them over the same kind of line, on port 564.
pub fn share(args: &[String]) -> Res<()> {
    let [name, to] = args else { return Err("name a share and a folder".into()) };
    let c = |s: &str| std::ffi::CString::new(s);
    // SAFETY: the address is a live local of the size that is passed, the texts are NUL-terminated, and the descriptor is ours alone.
    unsafe {
        let fd = libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let mut address: libc::sockaddr_vm = std::mem::zeroed();
        (address.svm_family, address.svm_port, address.svm_cid) = (libc::AF_VSOCK as _, 564, libc::VMADDR_CID_HOST);
        if libc::connect(fd.as_raw_fd(), (&raw const address).cast(), size_of_val(&address) as _) < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let options = c(&format!("trans=fd,rfdno={0},wfdno={0},version=9p2000.L,msize=262144,cache=mmap,aname={name}", fd.as_raw_fd()))?;
        if libc::mount(c(name)?.as_ptr(), c(to)?.as_ptr(), c"9p".as_ptr(), libc::MS_NOATIME, options.as_ptr().cast()) < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn listen(engine: &Arc<Engine>) -> Res<()> {
    let (api, ports) = (accept(API)?, accept(PORTS)?);
    let e = engine.clone();
    tokio::spawn(each(api, move |io| {
        let e = e.clone();
        serve_connection(io, move |req| e.clone().handle(req))
    }));
    let e = engine.clone();
    tokio::spawn(each(ports, move |io| {
        let e = e.clone();
        async move {
            if let Err(e) = connect(&e, io).await {
                eprintln!("a line from outside: {e}");
            }
        }
    }));
    Ok(())
}

async fn each<F: Future<Output = ()> + Send + 'static>(mut from: tokio::sync::mpsc::Receiver<OwnedFd>, f: impl Fn(Line) -> F) {
    while let Some(fd) = from.recv().await {
        if let Ok(io) = Line::new(fd) {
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
            // SAFETY: the address is a live local and its real size is passed; the new descriptor is ours alone.
            let (fd, from) = unsafe {
                let mut from: libc::sockaddr_vm = std::mem::zeroed();
                let mut size = size_of_val(&from) as libc::socklen_t;
                (libc::accept4(socket.as_raw_fd(), (&raw mut from).cast(), &mut size, libc::SOCK_CLOEXEC), from.svm_cid)
            };
            if fd < 0 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                continue;
            }
            // SAFETY: as above.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            // Only the Mac or Windows may ask here, never something in this machine: whoever does controls the engine.
            if from == libc::VMADDR_CID_HOST && tx.blocking_send(fd).is_err() {
                return;
            }
        }
    });
    Ok(rx)
}

/// The Mac sends one line, "tcp 8080" or "udp 8080", and gets that port's connection. "at 10.210.0.2 80" leads to a container, and
/// "serial NAME" is the line of a serial port of the Mac.
async fn connect(engine: &Arc<Engine>, mut io: Line) -> Res<()> {
    let mut line = vec![];
    loop {
        match io.read_u8().await? {
            b'\n' => break,
            b if line.len() < 64 => line.push(b),
            _ => return Err("not a port".into()),
        }
    }
    let line = String::from_utf8(line)?;
    let (kind, port) = line.split_once(' ').ok_or("not a port")?;
    if kind == "serial" {
        return engine.native().await?.serial_line(port, io).await;
    }
    let (ip, port) = if kind == "at" { port.split_once(' ').ok_or("not an address")? } else { ("127.0.0.1", port) };
    let port: u16 = port.parse()?;
    if kind == "tcp" || kind == "at" {
        let mut to = TcpStream::connect((ip, port)).await?;
        to.set_nodelay(true)?;
        let _ = tokio::io::copy_bidirectional_with_sizes(&mut io, &mut to, 65536, 65536).await;
        return Ok(());
    }
    // Each datagram travels behind its length.
    let udp = UdpSocket::bind("127.0.0.1:0").await?;
    udp.connect(("127.0.0.1", port)).await?;
    let (mut from, mut to) = tokio::io::split(io);
    let inward = async {
        let mut data = vec![];
        loop {
            data.resize(from.read_u16().await? as usize, 0);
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
            // The DNS servers of Windows change with its network.
            let dns = query(req.uri(), "dns");
            if !dns.is_empty() {
                let text = dns.split(',').fold("options timeout:1 attempts:5\n".to_owned(), |t, d| t + "nameserver " + d + "\n");
                if std::fs::read_to_string("/etc/resolv.conf").is_ok_and(|old| old != text) {
                    let _ = std::fs::write("/etc/resolv.conf", text);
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
        // One more folder of the Mac or of Windows, which offers it since a moment ago, or one less.
        "/_vm/share" | "/_vm/unshare" => {
            let Ok(body) = req.into_body().collect().await else { return fail(StatusCode::BAD_REQUEST, "no folder") };
            let v: serde_json::Value = serde_json::from_slice(&body.to_bytes()).unwrap_or_default();
            let done = tokio::task::spawn_blocking(move || {
                let (tag, to) = (v["tag"].as_str().ok_or("no name")?, v["path"].as_str());
                match to {
                    None => crate::engine::remove_share(tag),
                    Some(to) if v["windows"] == true => {
                        std::fs::create_dir_all(to)?;
                        share(&[tag.into(), to.into()])
                    }
                    Some(to) => crate::engine::place_share(tag, to),
                }
            });
            match done.await.unwrap_or_else(|e| Err(e.into())) {
                Ok(()) => reply(&json!("ok")),
                Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
            }
        }
        "/_vm/off" => {
            LEAVING.store(true, std::sync::atomic::Ordering::SeqCst);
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
