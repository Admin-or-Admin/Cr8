//! Serial ports of the Mac for containers: Arduinos, Zigbee sticks, USB to serial cables. macOS only lets programs with a permission
//! from Apple hand a whole USB device to a virtual machine. A serial port is a file like any other, so its data can travel over our own line.
use crate::{Res, http::*, machine::Machine, service::Engine};
use hyper::{Method, Request, Response, body::Incoming};
use serde_json::{Value, json};
use std::{collections::HashMap, fs::File, os::{fd::AsRawFd, unix::fs::{FileTypeExt, OpenOptionsExt}}, sync::{Arc, Weak}, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt, unix::AsyncFd}, sync::Notify, task::JoinHandle};

/// Somebody changed the list of devices.
static CHANGED: Notify = Notify::const_new();

/// The ports that belong to something plugged in. macOS has some of its own that lead nowhere.
fn ports() -> Vec<String> {
    let mut all: Vec<String> = std::fs::read_dir("/dev").into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("cu.") && !["cu.Bluetooth-Incoming-Port", "cu.debug-console", "cu.wlan-debug"].contains(&n.as_str())).map(|n| format!("/dev/{n}")).collect();
    all.sort();
    all
}

fn title(path: &str) -> &str {
    path.trim_start_matches("/dev/").trim_start_matches("cu.")
}

fn there(id: &str) -> bool {
    id.strip_prefix("serial:").is_some_and(|p| std::fs::metadata(p).is_ok_and(|m| m.file_type().is_char_device()))
}

/// The list is the engine's. What this Mac has is added here.
pub async fn handle(engine: &Engine, m: Arc<Machine>, mut req: Request<Incoming>, path: &str) -> Res<Response<Body>> {
    if req.method() == Method::GET {
        let mut v = m.call(Method::GET, "/_cr8/devices").await?;
        let mut taken = vec![];
        for d in v["Devices"].as_array_mut().into_iter().flatten() {
            let id = d["Id"].as_str().unwrap_or("").to_owned();
            if id.starts_with("serial:") {
                d["Here"] = json!(there(&id));
                taken.push(id);
            }
        }
        // Files of the small machine are not what anybody here has plugged in.
        v["Free"] = ports().into_iter().map(|p| json!({ "Id": format!("serial:{p}"), "Title": title(&p), "Kind": "serial port", "Files": [p] })).filter(|f| !taken.iter().any(|t| f["Id"] == **t)).collect();
        v["SerialOnly"] = json!(true);
        return Ok(reply(&v));
    }
    if req.method() == Method::POST && path == "/_cr8/devices" {
        let id = query(req.uri(), "id");
        let port = id.strip_prefix("serial:").unwrap_or(&id);
        if !port.starts_with("/dev/") || port.contains("..") || !there(&format!("serial:{port}")) {
            return Err(format!("there is no serial port {port}. On a Mac, containers can get serial ports, which start with /dev/cu. See: cr8 device").into());
        }
        let uri = format!("/_cr8/devices?id={}&name={}&title={}", enc(&format!("serial:{port}")), enc(&query(req.uri(), "name")), enc(title(port)));
        *req.uri_mut() = uri.parse()?;
    }
    let answer = engine.pass_machine(m, req, path).await;
    CHANGED.notify_one();
    answer
}

/// Keeps a line open for every port that is plugged in and that a container is connected to.
pub async fn follow(m: Weak<Machine>) {
    let mut lines: HashMap<String, JoinHandle<()>> = HashMap::new();
    let mut wanted: Vec<(String, String)> = vec![];
    let mut fresh = true;
    loop {
        let Some(now) = m.upgrade() else { break };
        if fresh {
            match now.call(Method::GET, "/_cr8/devices").await {
                Ok(v) => {
                    let used = |d: &&Value| d["Containers"].as_array().is_some_and(|c| !c.is_empty());
                    wanted = v["Devices"].as_array().into_iter().flatten().filter(used).filter_map(|d| Some((d["Name"].as_str()?.to_owned(), d["Id"].as_str()?.strip_prefix("serial:")?.to_owned()))).collect();
                    fresh = false;
                }
                Err(_) if !now.running() => break,
                Err(_) => {}
            }
        }
        lines.retain(|name, l| {
            let keep = !l.is_finished() && wanted.iter().any(|w| w.0 == *name);
            if !keep {
                l.abort();
            }
            keep
        });
        for (name, port) in &wanted {
            if !lines.contains_key(name) && there(&format!("serial:{port}")) {
                let (m, name, port) = (Arc::downgrade(&now), name.clone(), port.clone());
                lines.insert(name.clone(), tokio::spawn(async move {
                    if let Err(e) = line(m, &name, &port).await {
                        eprintln!("the serial port {port}: {e}");
                    }
                }));
            }
        }
        drop(now);
        // Without a port to wait for, nothing wakes up here. The other wait ends when the machine does.
        let pause = Duration::from_secs(if wanted.is_empty() { 60 } else { 2 });
        fresh |= tokio::time::timeout(pause, CHANGED.notified()).await.is_ok();
    }
    lines.into_values().for_each(|l| l.abort());
}

fn open(path: &str) -> Res<File> {
    let f = File::options().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(path)?;
    // SAFETY: plain calls on a descriptor we own, with a live struct.
    unsafe {
        if libc::ioctl(f.as_raw_fd(), libc::TIOCEXCL as libc::c_ulong) < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(f.as_raw_fd(), &mut t) < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        libc::cfmakeraw(&mut t);
        t.c_cflag |= libc::CLOCAL | libc::CREAD;
        if libc::tcsetattr(f.as_raw_fd(), libc::TCSANOW, &t) < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(f)
}

/// Any speed, also those that have no name.
fn set_speed(f: &File, speed: u32) {
    // SAFETY: as above. The number is IOSSIOSPEED, which wants a speed_t.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(f.as_raw_fd(), &mut t) == 0 {
            libc::cfsetspeed(&mut t, speed.into());
            if libc::tcsetattr(f.as_raw_fd(), libc::TCSANOW, &t) < 0 {
                let wanted: libc::speed_t = speed.into();
                libc::ioctl(f.as_raw_fd(), 0x8008_5402 as libc::c_ulong, &wanted);
            }
        }
    }
}

fn count(n: isize) -> std::io::Result<usize> {
    if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(n as usize) }
}

async fn line(m: Weak<Machine>, name: &str, path: &str) -> Res<()> {
    let port = open(path)?;
    let Some(now) = m.upgrade() else { return Ok(()) };
    let mut io = now.connect(crate::lines::PORTS).await?;
    drop(now);
    io.write_all(format!("serial {name}\n").as_bytes()).await?;
    let (from, to) = io.into_split();
    carry(port, from, to).await
}

/// From here, data goes as it is. What comes begins with what it is, D for data or S for a speed, and its length.
async fn carry(port: File, mut from: impl tokio::io::AsyncRead + Unpin, mut to: impl tokio::io::AsyncWrite + Unpin) -> Res<()> {
    // SAFETY: the descriptor is owned by what we hand over, so it stays the same one until that is dropped.
    let port = unsafe { AsyncFd::register(port) }?;
    let outward = async {
        let mut buf = vec![0u8; 4096];
        loop {
            let mut ready = port.readable().await?;
            // SAFETY: the buffer is valid for its whole length.
            match ready.try_io(|f| count(unsafe { libc::read(f.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) })) {
                Ok(Ok(0)) => return Res::Ok(()), // unplugged
                Ok(Ok(n)) => to.write_all(&buf[..n]).await?,
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => {}
            }
        }
    };
    let inward = async {
        loop {
            let kind = from.read_u8().await?;
            let mut data = vec![0; from.read_u16().await? as usize];
            from.read_exact(&mut data).await?;
            if let (b'S', &[a, b, c, d]) = (kind, &data[..]) {
                set_speed(port.get_ref(), u32::from_be_bytes([a, b, c, d]));
                continue;
            }
            let mut rest = &data[..];
            while !rest.is_empty() {
                let mut ready = port.writable().await?;
                // SAFETY: the data is valid for its whole length.
                if let Ok(n) = ready.try_io(|f| count(unsafe { libc::write(f.as_raw_fd(), rest.as_ptr().cast(), rest.len()) })) {
                    rest = &rest[n?..];
                }
            }
        }
        #[allow(unreachable_code)]
        Res::Ok(())
    };
    tokio::select! { r = outward => r, r = inward => r }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[tokio::test]
    async fn carries_a_serial_port() {
        let (mut far, mut near) = (0, 0);
        // SAFETY: two live locals; the rest may be null. Both descriptors are then ours alone.
        let (mut far, path) = unsafe {
            assert_eq!(libc::openpty(&mut far, &mut near, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), 0);
            let path = std::ffi::CStr::from_ptr(libc::ttyname(near)).to_str().unwrap().to_owned();
            (<File as std::os::fd::FromRawFd>::from_raw_fd(far), path)
        };
        let port = open(&path).unwrap();
        let look = port.try_clone().unwrap();
        let (ours, theirs) = tokio::io::duplex(4096);
        let (from, to) = tokio::io::split(theirs);
        let task = tokio::spawn(async move { carry(port, from, to).await.map_err(|e| e.to_string()) });
        let (mut back, mut into) = tokio::io::split(ours);
        into.write_all(b"S\0\x04\0\x01\xc2\0D\0\x05hello").await.unwrap(); // 115200
        let mut got = [0u8; 5];
        let (mut far, got) = tokio::task::spawn_blocking(move || { far.read_exact(&mut got).unwrap(); (far, got) }).await.unwrap();
        assert_eq!(&got, b"hello");
        // SAFETY: a live struct.
        let speed = unsafe { let mut t: libc::termios = std::mem::zeroed(); libc::tcgetattr(look.as_raw_fd(), &mut t); libc::cfgetospeed(&t) };
        assert_eq!(speed, 115_200);
        far.write_all(b"a\nb\x03").unwrap(); // nothing is translated or taken as a key
        let mut got = [0u8; 4];
        back.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"a\nb\x03");
        task.abort();
    }
}
