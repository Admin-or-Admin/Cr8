//! The small Linux machine that Cr8's own engine lives in on a Mac, because Linux containers need a Linux kernel.
//! Everything it keeps is in one file, in the folder the user chose. What gets deleted inside is given back to the Mac.
use crate::{Config, Res, http::*, install_dir, lines::*};
use hyper::Method;
use serde_json::Value;
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_int, c_uint, c_void},
    net::{IpAddr, SocketAddr},
    os::{fd::{AsRawFd, FromRawFd, OwnedFd}, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering::SeqCst}},
    time::{Duration, Instant},
};
use tokio::{
    net::{TcpListener, UdpSocket, UnixStream},
    sync::{mpsc, oneshot},
    task::AbortHandle,
};

type Done = extern "C" fn(*mut c_void, c_int, *const c_char);
unsafe extern "C" {
    fn cr8_vm_start(kernel: *const c_char, initrd: *const c_char, root: *const c_char, data: *const c_char, temp: *const c_char, log: *const c_char, cpus: c_uint, memory: u64, folders: *const *const c_char, names: *const *const c_char, count: usize, slots: c_uint, done: Done, context: *mut c_void) -> *mut c_void;
    fn cr8_vm_connect(vm: *mut c_void, port: u32, done: Done, context: *mut c_void);
    fn cr8_vm_share(vm: *mut c_void, tag: *const c_char, folder: *const c_char);
    fn cr8_vm_running(vm: *mut c_void) -> c_int;
    fn cr8_vm_memory(vm: *mut c_void, bytes: u64);
    fn cr8_vm_free(vm: *mut c_void);
    fn cr8_watch(folders: *const *const c_char, count: usize, each: extern "C" fn(*mut c_void, *const c_char), context: *mut c_void) -> *mut c_void;
    fn cr8_watch_free(watch: *mut c_void);
}

type Answer = Result<c_int, String>;

extern "C" fn answered(context: *mut c_void, fd: c_int, error: *const c_char) {
    // SAFETY: `context` is the box from `asking`, which the other side hands back exactly once; the text lives during this call.
    let (tx, error) = unsafe { (Box::from_raw(context.cast::<oneshot::Sender<Answer>>()), (!error.is_null()).then(|| CStr::from_ptr(error).to_string_lossy().into_owned())) };
    if let Err(Ok(fd)) = tx.send(error.map_or(Ok(fd), Err))
        && fd >= 0
    {
        // SAFETY: nobody waits for this connection any more, so it is ours to close.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    }
}

fn asking() -> (*mut c_void, oneshot::Receiver<Answer>) {
    let (tx, rx) = oneshot::channel::<Answer>();
    (Box::into_raw(Box::new(tx)).cast(), rx)
}

struct Vm(*mut c_void);
// SAFETY: vm.m does everything on the machine's own queue.
unsafe impl Send for Vm {}
unsafe impl Sync for Vm {}
impl Drop for Vm {
    fn drop(&mut self) {
        // SAFETY: made by cr8_vm_start and freed only here.
        unsafe { cr8_vm_free(self.0) }
    }
}

/// Watches folders of the Mac.
struct Watch {
    handle: *mut c_void,
    folders: Vec<String>,
    /// Where the changed paths go. Freed after the watching has ended.
    to: *mut mpsc::UnboundedSender<String>,
}
// SAFETY: the handle is only used to end it, and the sender may be used from any thread.
unsafe impl Send for Watch {}

extern "C" fn file_changed(to: *mut c_void, path: *const c_char) {
    // SAFETY: `to` lives until the watching has ended; the path lives during this call.
    let (to, path) = unsafe { (&*to.cast::<mpsc::UnboundedSender<String>>(), CStr::from_ptr(path)) };
    let _ = to.send(path.to_string_lossy().into_owned());
}

impl Watch {
    fn new(folders: Vec<String>, to: mpsc::UnboundedSender<String>) -> Option<Watch> {
        let texts = folders.iter().map(|f| CString::new(f.as_str())).collect::<Result<Vec<_>, _>>().ok().filter(|t| !t.is_empty())?;
        let list: Vec<_> = texts.iter().map(|t| t.as_ptr()).collect();
        let to = Box::into_raw(Box::new(to));
        // SAFETY: the texts are copied during the call; `to` is freed only after cr8_watch_free.
        let handle = unsafe { cr8_watch(list.as_ptr(), list.len(), file_changed, to.cast()) };
        let w = Watch { handle, folders, to };
        (!handle.is_null()).then_some(w)
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: both were made in `new`, and no call is under way after the first line.
        unsafe {
            if !self.handle.is_null() {
                cr8_watch_free(self.handle);
            }
            drop(Box::from_raw(self.to));
        }
    }
}

pub const DISK: &str = "cr8.img";
const TEMP: &str = "cr8-temp.img";
/// Where the guest listens, see guest.rs.
const API: u32 = 1;

/// (tcp or udp, address, number)
type Port = (String, IpAddr, u16);

/// How many folders can be added while the machine runs, before the first of them is let go again.
/// The framework takes no more than 28 devices of all kinds, and the machine has 10 others.
const SLOTS: usize = 16;

/// A folder of the Mac that the machine can see.
struct Share {
    path: String,
    /// Which folder it was then. One that was deleted and made again is another one.
    id: Option<(u64, u64)>,
    /// None: it was there when the machine started.
    slot: Option<usize>,
    wanted: Instant,
}

impl Share {
    fn new(path: &str, slot: Option<usize>) -> Share {
        Share { path: path.into(), id: folder_id(path), slot, wanted: Instant::now() }
    }

    fn has(&self, path: &str) -> bool {
        Path::new(path).starts_with(&self.path) && self.id == folder_id(&self.path)
    }
}

fn folder_id(path: &str) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().filter(|m| m.is_dir()).map(|m| (m.dev(), m.ino()))
}

pub struct Machine {
    vm: Vm,
    shares: tokio::sync::Mutex<Vec<Share>>,
    temp: Option<PathBuf>,
    ports: Mutex<HashMap<Port, AbortHandle>>,
    trim: mpsc::Sender<()>,
    watch: Mutex<Option<Watch>>,
    files: mpsc::UnboundedSender<String>,
    /// Keeps a second service from using the same disk.
    lock: Mutex<Option<std::fs::File>>,
    /// The most memory it may use, and whether it just got all of it.
    full: u64,
    roomy: AtomicBool,
}

fn log_file() -> PathBuf {
    install_dir().join("machine.log")
}

pub fn memory_of_mac() -> u64 {
    let (mut n, mut size) = (0u64, 8);
    // SAFETY: the name is NUL-terminated, and the size is that of the number behind it.
    unsafe { libc::sysctlbyname(c"hw.memsize".as_ptr(), (&raw mut n).cast(), &mut size, std::ptr::null_mut(), 0) };
    n
}

/// A quarter of the Mac's memory, between 2 and 8 GB. The machine only takes what it uses.
pub fn memory(cfg: &Config) -> u64 {
    if cfg.memory > 0 { cfg.memory } else { (memory_of_mac() / 4).clamp(2 << 30, 8 << 30) }
}
pub fn cpus(cfg: &Config) -> u32 {
    if cfg.cpus > 0 { cfg.cpus } else { std::thread::available_parallelism().map_or(2, |n| n.get() as u32) }
}
pub fn disk_limit(cfg: &Config) -> u64 {
    if cfg.disk > 0 { cfg.disk } else { 256 << 30 }
}
pub fn folders(cfg: &Config) -> Vec<String> {
    if cfg.folders.is_empty() { ["/Users", "/Volumes", "/private"].map(str::to_owned).into() } else { cfg.folders.clone() }
}

/// The kind of disk a folder is on, and the bytes free there.
pub fn space(dir: &Path) -> Res<(String, u64)> {
    let path = CString::new(dir.as_os_str().as_encoded_bytes())?;
    // SAFETY: the path is NUL-terminated, and the result is a live local that the call fills in.
    unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        if libc::statfs(path.as_ptr(), &mut s) != 0 {
            return Err(format!("{}: {}", dir.display(), std::io::Error::last_os_error()).into());
        }
        Ok((CStr::from_ptr(s.f_fstypename.as_ptr()).to_string_lossy().into_owned(), s.f_bavail * s.f_bsize as u64))
    }
}

/// Makes sure a folder can hold the machine's files.
pub fn fit(dir: &Path) -> Res<()> {
    // A drive that is not connected must not become a folder on the Mac's own disk.
    let mut parts = dir.components().skip(1);
    if parts.next().is_some_and(|p| p.as_os_str() == "Volumes")
        && let Some(drive) = parts.next()
    {
        let drive = Path::new("/Volumes").join(drive);
        if !drive.exists() {
            return Err(format!("the drive {} is not connected", drive.display()).into());
        }
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let kind = space(dir)?.0;
    if kind != "apfs" && kind != "hfs" {
        return Err(format!("{} is on a disk with the format {kind}, which cannot hold files that grow and shrink. Use a disk with the format APFS", dir.display()).into());
    }
    Ok(())
}

/// Makes a file of this size that takes no space yet, or makes an existing one larger. It never makes one smaller.
fn grow(path: &Path, size: u64) -> Res<()> {
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if f.metadata()?.len() < size {
        f.set_len(size)?;
    }
    Ok(())
}

impl Machine {
    pub async fn start(cfg: &Config) -> Res<Arc<Machine>> {
        let me = crate::me()?;
        let files = me.parent().ok_or("bad program path")?.join("vm");
        let (kernel, initrd, root) = (files.join("kernel"), files.join("initrd"), files.join("root"));
        if ![&kernel, &initrd, &root].iter().all(|f| f.exists()) {
            return Err(format!("Cr8's Linux machine is missing from {}. Build it with vm/build.sh", files.display()).into());
        }
        fit(&cfg.data_root)?;
        let data = cfg.data_root.join(DISK);
        // An empty disk in place of a lost one would look as if everything had been deleted.
        if cfg.made_at.as_ref() == Some(&data) && !data.exists() {
            return Err(format!("{} is gone. Put it back, or start with an empty one: cr8 settings storage --new", data.display()).into());
        }
        let new = !data.exists();
        grow(&data, disk_limit(cfg))?;
        // Not on the disk itself, because macOS locks that one too.
        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(cfg.data_root.join("cr8.lock"))?;
        // One that is just stopping gets the time to finish.
        let begin = Instant::now();
        // SAFETY: plain call on a descriptor we own.
        while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            if begin.elapsed() > Duration::from_secs(30) {
                return Err(format!("another Cr8 already uses {}", data.display()).into());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let temp = match &cfg.temp_root {
            Some(dir) => {
                fit(dir)?;
                let file = dir.join(TEMP);
                let _ = std::fs::remove_file(&file);
                grow(&file, disk_limit(cfg))?;
                Some(file)
            }
            None => None,
        };
        std::fs::create_dir_all(install_dir())?;
        std::fs::write(log_file(), "")?;
        let c = |p: &Path| CString::new(p.as_os_str().as_encoded_bytes());
        let (kernel, initrd, root, data, log) = (c(&kernel)?, c(&initrd)?, c(&root)?, c(&data)?, c(&log_file())?);
        let extra = temp.as_deref().map(c).transpose()?;
        let shares: Vec<Share> = at_start(cfg, new).iter().filter(|f| Path::new(f).is_dir()).map(|f| Share::new(f, None)).collect();
        let texts = shares.iter().map(|s| CString::new(s.path.as_str())).collect::<Result<Vec<_>, _>>()?;
        // A share cannot have a slash in its name; the machine turns this back into the path.
        let names = shares.iter().map(|s| CString::new(s.path.replace('%', "%25").replace('/', "%2F"))).collect::<Result<Vec<_>, _>>()?;
        let (rx, vm) = {
            let (paths, names): (Vec<_>, Vec<_>) = (texts.iter().map(|t| t.as_ptr()).collect(), names.iter().map(|t| t.as_ptr()).collect());
            let (context, rx) = asking();
            // SAFETY: all texts and lists outlive the call, which copies them; `context` goes to `answered` once.
            let vm = unsafe { cr8_vm_start(kernel.as_ptr(), initrd.as_ptr(), root.as_ptr(), data.as_ptr(), extra.as_ref().map_or(std::ptr::null(), |t| t.as_ptr()), log.as_ptr(), cpus(cfg), memory(cfg), paths.as_ptr(), names.as_ptr(), paths.len(), SLOTS as c_uint, answered, context) };
            (rx, (!vm.is_null()).then(|| Vm(vm)))
        };
        rx.await?.map_err(|e| format!("the Linux machine could not start: {e}"))?;
        let (trim, trims) = mpsc::channel(1);
        let (files, changes) = mpsc::unbounded_channel();
        let m = Arc::new(Machine { vm: vm.ok_or("the Linux machine could not start")?, shares: shares.into(), temp, ports: Default::default(), trim, watch: Default::default(), files, lock: Some(lock).into(), full: memory(cfg), roomy: Default::default() });
        let begin = Instant::now();
        while !matches!(tokio::time::timeout(Duration::from_secs(2), m.call(Method::GET, "/_ping")).await, Ok(Ok(_))) {
            let log = std::fs::read(log_file()).unwrap_or_default();
            if let Some(why) = String::from_utf8_lossy(&log).lines().find_map(|l| l.split_once("cr8: FAILED ").map(|(_, w)| w.trim().to_owned())) {
                return Err(format!("the Linux machine could not start: {why}. More in {}", log_file().display()).into());
            }
            if begin.elapsed() > Duration::from_secs(60) || !m.running() {
                return Err(format!("the Linux machine does not answer. See {}", log_file().display()).into());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        m.tick().await?;
        m.publish().await?;
        tokio::spawn(keep(Arc::downgrade(&m), m.full));
        tokio::spawn(follow(Arc::downgrade(&m)));
        tokio::spawn(crate::serial::follow(Arc::downgrade(&m)));
        tokio::spawn(give_back(Arc::downgrade(&m), trims));
        tokio::spawn(tell_changes(Arc::downgrade(&m), changes));
        if tidy_days(cfg) > 0 {
            tokio::spawn(tidy(Arc::downgrade(&m), tidy_days(cfg)));
        }
        Ok(m)
    }

    /// Lets the machine see these folders too, at the same place as on the Mac.
    pub async fn share(&self, wanted: &[String]) -> Res<()> {
        let mut shares = self.shares.lock().await;
        for path in wanted.iter().filter(|p| Path::new(p).is_dir()) { // what is missing is for the engine to complain about
            if let Some(s) = shares.iter_mut().find(|s| s.has(path)) {
                s.wanted = Instant::now();
                continue;
            }
            let slot = match (0..SLOTS).find(|n| !shares.iter().any(|s| s.slot == Some(*n))) {
                Some(n) => n,
                None => self.free_slot(&mut shares).await?,
            };
            let (tag, folder) = (format!("mac{slot}"), CString::new(path.as_str())?);
            // SAFETY: the machine lives as long as `self`, and the call copies both texts.
            unsafe { cr8_vm_share(self.vm.0, CString::new(tag.as_str())?.as_ptr(), folder.as_ptr()) };
            shares.push(Share::new(path, Some(slot)));
            self.tell("/_vm/share", &serde_json::json!({ "tag": tag, "path": path })).await.inspect_err(|_| drop(shares.pop()))?;
        }
        Ok(())
    }

    /// Lets go of a folder that no running container uses.
    async fn free_slot(&self, shares: &mut Vec<Share>) -> Res<usize> {
        for _ in 0..10 {
            // One that was only made counts as well, because it is about to start.
            let list = self.call(Method::GET, "/containers/json?all=1").await?;
            let used: Vec<String> = list.as_array().into_iter().flatten().filter(|c| c["State"] != "exited" && c["State"] != "dead").flat_map(|c| bound(c, &[])).collect();
            // One that is just being made is not on the list yet.
            let free = |s: &Share| s.wanted.elapsed() > Duration::from_secs(1) && !used.iter().any(|u| Path::new(u).starts_with(&s.path));
            for i in (0..shares.len()).filter(|i| shares[*i].slot.is_some() && free(&shares[*i])).collect::<Vec<_>>() {
                let slot = shares[i].slot.unwrap();
                if self.tell("/_vm/unshare", &serde_json::json!({ "tag": format!("mac{slot}") })).await.is_ok() {
                    shares.remove(i);
                    return Ok(slot);
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(format!("containers already use {SLOTS} folders that were added since the Linux machine started. Restart it, then there is room for all of them: cr8 engine stop").into())
    }

    async fn tell(&self, path: &str, what: &Value) -> Res<()> {
        checked(send(self.dial().await?, request(Method::POST, path, full(what.to_string()))?).await?).await.map(drop)
    }

    /// The folders that containers use, also those that do not run.
    pub async fn used_folders(&self, allowed: &[String]) -> Res<Vec<String>> {
        let list = self.call(Method::GET, "/containers/json?all=1").await?;
        Ok(outermost(list.as_array().into_iter().flatten().flat_map(|c| bound(c, allowed)).collect()))
    }

    pub fn running(&self) -> bool {
        // SAFETY: the machine lives as long as `self`.
        unsafe { cr8_vm_running(self.vm.0) != 0 }
    }

    pub async fn connect(&self, port: u32) -> Res<UnixStream> {
        let rx = {
            let (context, rx) = asking();
            // SAFETY: as above.
            unsafe { cr8_vm_connect(self.vm.0, port, answered, context) };
            rx
        };
        let fd = rx.await??;
        // SAFETY: a new socket that is ours alone. It behaves like any other stream socket.
        let io = std::os::unix::net::UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) });
        io.set_nonblocking(true)?;
        Ok(UnixStream::from_std(io)?)
    }

    pub async fn dial(&self) -> Res<UnixStream> {
        self.connect(API).await
    }

    pub async fn call(&self, method: Method, path: &str) -> Res<Value> {
        let res = checked(send(self.dial().await?, request(method, path, empty())?).await?).await?;
        let body = http_body_util::BodyExt::collect(res.into_body()).await?.to_bytes();
        Ok(serde_json::from_slice(&body).unwrap_or_default())
    }

    /// Gives the machine all its memory back at once, because something is about to need it.
    pub fn room(&self) {
        self.roomy.store(true, SeqCst);
        // SAFETY: the machine lives as long as `self`.
        unsafe { cr8_vm_memory(self.vm.0, self.full) };
    }

    /// Sets the machine's clock and returns how much of its memory is in use, and how much it had to read from the disk again so far.
    async fn tick(&self) -> Res<(u64, u64)> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs_f64();
        let m = self.call(Method::POST, &format!("/_vm/clock?now={now}")).await?;
        let n = |k: &str| m[k].as_u64().unwrap_or(0);
        Ok((n("total").saturating_sub(n("available")), n("reread")))
    }

    /// Something was deleted, so its space can go back to the Mac soon.
    pub fn deleted(&self) {
        let _ = self.trim.try_send(());
    }

    pub async fn stop(&self) {
        self.ports.lock().unwrap().drain().for_each(|(_, task)| task.abort());
        *self.watch.lock().unwrap() = None;
        // Containers get their ten seconds to end, then the disk is written out.
        let _ = tokio::time::timeout(Duration::from_secs(30), self.call(Method::POST, "/_vm/off")).await;
        for _ in 0..100 {
            if !self.running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Some(t) = &self.temp {
            let _ = std::fs::remove_file(t);
        }
        *self.lock.lock().unwrap() = None;
    }

    /// Opens the ports of running containers on the Mac and closes those that are no longer needed.
    pub async fn publish(self: &Arc<Self>) -> Res<()> {
        let list = self.call(Method::GET, "/containers/json").await?;
        let mut want: Vec<Port> = vec![];
        for p in list.as_array().into_iter().flatten().flat_map(|c| c["Ports"].as_array().into_iter().flatten()) {
            if let (Some(port), Ok(ip)) = (p["PublicPort"].as_u64(), p["IP"].as_str().unwrap_or("").parse()) {
                let kind = p["Type"].as_str().unwrap_or("tcp");
                want.push((kind.into(), ip, port as u16));
                // "localhost" on a Mac means IPv6 first, so a port for everyone is there as well, unless another program has it.
                if ip == IpAddr::from([0, 0, 0, 0]) {
                    want.push((kind.into(), IpAddr::from([0u16; 8]), port as u16));
                }
            }
        }
        let mut folders: Vec<String> = list.as_array().into_iter().flatten().flat_map(|c| c["Mounts"].as_array().into_iter().flatten()).filter(|m| m["Type"] == "bind").filter_map(|m| m["Source"].as_str()).filter(|s| Path::new(s).exists()).map(str::to_owned).collect();
        folders.sort();
        folders.dedup();
        {
            let mut watch = self.watch.lock().unwrap();
            if watch.as_ref().map_or(&[][..], |w| &w.folders) != folders {
                *watch = None;
                *watch = Watch::new(folders, self.files.clone());
            }
        }
        let mut have = self.ports.lock().unwrap();
        have.retain(|p, task| want.contains(p) || { task.abort(); false });
        for p in want {
            if have.contains_key(&p) {
                continue;
            }
            match open(Arc::downgrade(self), &p) {
                Ok(task) => drop(have.insert(p, task)),
                Err(e) => eprintln!("port {} of {}: {e}", p.2, p.1),
            }
        }
        Ok(())
    }

    /// Says which wanted port another program on the Mac has, before a container starts that needs it.
    pub async fn ports_free(&self, c: &Value) -> Res<()> {
        for b in c["HostConfig"]["PortBindings"].as_object().into_iter().flatten().filter(|(k, _)| !k.ends_with("/udp")).flat_map(|(_, v)| v.as_array().into_iter().flatten()) {
            let Ok(port) = b["HostPort"].as_str().unwrap_or("").parse::<u16>() else { continue };
            let ours = self.ports.lock().unwrap().keys().any(|p| p.2 == port);
            if port == 0 || ours {
                continue;
            }
            let ip = b["HostIp"].as_str().and_then(|i| i.parse().ok()).unwrap_or(IpAddr::from([0, 0, 0, 0]));
            // macOS lets two programs share a port when their addresses differ, and then the wrong one may answer.
            let taken = tokio::time::timeout(Duration::from_millis(300), tokio::net::TcpStream::connect(("127.0.0.1", port))).await.is_ok_and(|c| c.is_ok());
            if taken || listener(SocketAddr::new(ip, port)).is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) {
                let who = crate::names::blocked(port).or_else(|| crate::platform::port_blocked(port)).unwrap_or(format!("Port {port} is used by another program."));
                return Err(format!("{who} Stop that program, or publish another port").into());
            }
        }
        Ok(())
    }
}

/// A listener for one address only: without this, one for IPv6 would also take the IPv4 port.
fn listener(at: SocketAddr) -> std::io::Result<TcpListener> {
    let s = if at.is_ipv4() { tokio::net::TcpSocket::new_v4()? } else { tokio::net::TcpSocket::new_v6()? };
    only_v6(&s, at)?;
    s.set_reuseaddr(true)?;
    s.bind(at)?;
    s.listen(1024)
}

fn only_v6(s: &impl AsRawFd, at: SocketAddr) -> std::io::Result<()> {
    let on: c_int = 1;
    // SAFETY: the value is a live local of the size that is passed.
    if at.is_ipv6() && unsafe { libc::setsockopt(s.as_raw_fd(), libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, (&raw const on).cast(), 4) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn open(m: Weak<Machine>, (kind, ip, port): &Port) -> Res<AbortHandle> {
    let (at, port) = (SocketAddr::new(*ip, *port), *port);
    if kind == "udp" {
        // SAFETY: the new descriptor is ours alone.
        let s = unsafe { OwnedFd::from_raw_fd(libc::socket(if at.is_ipv4() { libc::AF_INET } else { libc::AF_INET6 }, libc::SOCK_DGRAM, 0)) };
        only_v6(&s, at)?;
        let s = bind_udp(s, at)?;
        return Ok(tokio::spawn(serve_udp(m, Arc::new(s), port)).abort_handle());
    }
    let l = listener(at)?;
    Ok(tokio::spawn(serve_tcp(m, l, port)).abort_handle())
}

fn bind_udp(s: OwnedFd, at: SocketAddr) -> std::io::Result<UdpSocket> {
    // SAFETY: the address is a live local of the kind and size that is passed.
    let r = unsafe {
        match at {
            SocketAddr::V4(a) => {
                let mut n: libc::sockaddr_in = std::mem::zeroed();
                (n.sin_family, n.sin_port, n.sin_addr.s_addr) = (libc::AF_INET as _, a.port().to_be(), u32::from(*a.ip()).to_be());
                libc::bind(s.as_raw_fd(), (&raw const n).cast(), size_of_val(&n) as _)
            }
            SocketAddr::V6(a) => {
                let mut n: libc::sockaddr_in6 = std::mem::zeroed();
                (n.sin6_family, n.sin6_port, n.sin6_addr.s6_addr) = (libc::AF_INET6 as _, a.port().to_be(), a.ip().octets());
                libc::bind(s.as_raw_fd(), (&raw const n).cast(), size_of_val(&n) as _)
            }
        }
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let s = std::net::UdpSocket::from(s);
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s)
}

/// Keeps the clock right, and takes back memory that containers no longer use.
async fn keep(m: Weak<Machine>, full: u64) {
    let (mut target, mut calm, mut before) = (full, 0, 0);
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let Some(m) = m.upgrade() else { return };
        let Ok(Ok((outside, reread))) = tokio::time::timeout(Duration::from_secs(5), m.tick()).await else { continue };
        // What the balloon holds counts as used in there.
        let used = outside.saturating_sub(full - target);
        // Some room to grow until we look again. Linux also takes memory back by itself before a program runs out.
        let wanted = (used + (used / 4).max(512 << 20)).min(full);
        // Too little memory shows as files that are read again right after they were dropped. That costs far more than the memory.
        let starved = reread.saturating_sub(std::mem::replace(&mut before, reread)) > 32 << 20;
        if m.roomy.swap(false, SeqCst) || starved {
            (target, calm) = (full, -24); // two minutes
            // SAFETY: the machine lives as long as `m`.
            unsafe { cr8_vm_memory(m.vm.0, full) };
            continue;
        }
        calm = if wanted + (128 << 20) < target { calm + 1 } else { 0 };
        if wanted > target || calm >= 6 {
            (target, calm) = (wanted, 0);
            // SAFETY: the machine lives as long as `m`.
            unsafe { cr8_vm_memory(m.vm.0, target) };
        }
    }
}

/// Linux does not notice when a file in a shared folder changes on the Mac, so programs that reload by themselves would not.
async fn tell_changes(m: Weak<Machine>, mut changes: mpsc::UnboundedReceiver<String>) {
    // Telling Linux also counts as a change here, but one that leaves the time of the last change as it was.
    let mut known: HashMap<String, Option<(i64, i64, u64)>> = HashMap::new();
    while let Some(first) = changes.recv().await {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut list = std::collections::BTreeSet::from([first]);
        while let Ok(next) = changes.try_recv() {
            list.insert(next);
        }
        let mut tell = std::collections::BTreeSet::new();
        for path in list {
            let state = std::fs::symlink_metadata(&path).ok().map(|m| (m.mtime(), m.mtime_nsec(), m.len()));
            let before = known.insert(path.clone(), state);
            if before == Some(state) {
                continue;
            }
            // New and deleted files are a change of their folder.
            if (state.is_none() || before.is_none_or(|b| b.is_none()))
                && let Some(up) = Path::new(&path).parent()
            {
                tell.insert(up.to_string_lossy().into_owned());
            }
            if state.is_some() {
                tell.insert(path);
            }
        }
        if known.len() > 100_000 {
            known.clear();
        }
        if tell.is_empty() {
            continue;
        }
        let Some(m) = m.upgrade() else { return };
        let body = serde_json::json!(tell).to_string();
        let sent = async { checked(send(m.dial().await?, request(Method::POST, "/_vm/touched", full(body))?).await?).await };
        let _ = tokio::time::timeout(Duration::from_secs(10), sent).await;
    }
}

/// Deletes what builds leave behind once nothing used it for some days: their cache, and images that lost their name
/// to a newer one. Both can be made or downloaded again. Containers, volumes and images with a name are never touched.
async fn tidy(m: Weak<Machine>, days: u32) {
    let mut wait = Duration::from_secs(60);
    loop {
        tokio::time::sleep(wait).await;
        wait = Duration::from_secs(3600);
        let Some(m) = m.upgrade() else { return };
        let filter = enc(&serde_json::json!({ "until": [format!("{days}d")] }).to_string());
        // Fails while a build is running. Then the next hour is early enough.
        let _ = m.call(Method::POST, &format!("/build/prune?filters={filter}")).await;
        let Ok(df) = m.call(Method::GET, "/system/df").await else { continue };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        for id in forgotten(&df["Images"], now - i64::from(days) * 86_400) {
            let _ = m.call(Method::DELETE, &format!("/images/{id}")).await;
        }
        m.deleted();
    }
}

/// Images without a name or container that nothing used since then. One without a known date stays.
fn forgotten(images: &serde_json::Value, since: i64) -> Vec<String> {
    let named = |i: &serde_json::Value| i["RepoTags"].as_array().is_some_and(|t| t.iter().any(|t| t != "<none>:<none>"));
    let old = |i: &serde_json::Value| i["LastUsed"].as_i64().is_some_and(|t| t > 0 && t < since);
    images.as_array().into_iter().flatten().filter(|i| i["Containers"] == 0 && !named(i) && old(i)).filter_map(|i| i["Id"].as_str().map(str::to_owned)).collect()
}

/// After how many minutes without containers and visitors the machine stops. 0: never.
pub fn sleep_after(cfg: &Config) -> u32 {
    cfg.sleep.unwrap_or(1)
}

pub fn tidy_days(cfg: &Config) -> u32 {
    cfg.tidy.unwrap_or(7)
}

/// The bytes a file really takes on the disk.
pub fn taken(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.blocks() * 512)
}

/// Whether the disk can move there, asked before anything stops for it.
pub fn can_move(from: &Path, to: &Path) -> Res<()> {
    fit(to)?;
    let (old, new) = (from.join(DISK), to.join(DISK));
    if from != to && new.exists() {
        return Err(format!("{} already exists. Choose another folder, or use what is in there: cr8 settings storage --use {}", new.display(), to.display()).into());
    }
    let (need, free) = (taken(&old), space(to)?.1);
    if old.exists() && !same_disk(from, to)? && need + (1 << 30) > free {
        return Err(format!("{} has {} GB free, and this needs {} GB", to.display(), free >> 30, (need >> 30) + 1).into());
    }
    Ok(())
}

fn same_disk(a: &Path, b: &Path) -> Res<bool> {
    Ok(std::fs::metadata(a)?.dev() == std::fs::metadata(b)?.dev())
}

/// Moves the disk to another folder. To another drive that is a copy, which is complete and checked before it gets its name.
/// The original then still exists, for `forget_disk`. Only this one file is ever touched, in either folder.
pub fn move_disk(from: &Path, to: &Path) -> Res<()> {
    can_move(from, to)?;
    let (old, new) = (from.join(DISK), to.join(DISK));
    if !old.exists() {
        return Ok(());
    }
    if same_disk(from, to)? {
        return Ok(std::fs::rename(old, new)?);
    }
    let part = to.join(format!("{DISK}.part"));
    let work = || -> Res<()> {
        copy_sparse(&old, &part)?;
        Ok(std::fs::rename(&part, &new)?)
    };
    if let Err(e) = work() {
        let _ = std::fs::remove_file(&part);
        return Err(format!("nothing was changed: {e}").into());
    }
    Ok(())
}

/// Waits until no service uses the disk in this folder any more.
pub async fn unused(dir: &Path) -> Res<()> {
    let Ok(lock) = std::fs::File::open(dir.join("cr8.lock")) else { return Ok(()) };
    let begin = Instant::now();
    // SAFETY: plain call on a descriptor we own.
    while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        if begin.elapsed() > Duration::from_secs(40) {
            return Err("Cr8 does not stop, so nothing was deleted".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

/// Removes the disk for temporary files, which a crash can leave behind.
pub fn forget_temp(cfg: &Config) {
    if let Some(dir) = &cfg.temp_root {
        let _ = std::fs::remove_file(dir.join(TEMP));
    }
}

/// Removes our files from a folder that the disk has moved out of, and the folder if nothing else is in it.
pub fn forget_disk(from: &Path) {
    for f in [DISK, "cr8.lock"] {
        let _ = std::fs::remove_file(from.join(f));
    }
    let _ = std::fs::remove_dir(from);
}

/// Copies only the parts with data, then reads both again and compares.
fn copy_sparse(from: &Path, to: &Path) -> Res<()> {
    use std::os::unix::fs::FileExt;
    let (a, b) = (std::fs::File::open(from)?, std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(to)?);
    let size = a.metadata()?.len();
    b.set_len(size)?;
    let each = |f: &mut dyn FnMut(&[u8], u64) -> Res<()>| -> Res<()> {
        let (mut at, mut buf) = (0i64, vec![0; 4 << 20]);
        loop {
            // SAFETY: plain calls on a descriptor we own.
            let start = unsafe { libc::lseek(a.as_raw_fd(), at, libc::SEEK_DATA) };
            if start < 0 {
                let e = std::io::Error::last_os_error();
                return if e.raw_os_error() == Some(libc::ENXIO) { Ok(()) } else { Err(e.into()) }; // no more data
            }
            let end = unsafe { libc::lseek(a.as_raw_fd(), start, libc::SEEK_HOLE) };
            if end < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            at = start;
            while at < end {
                let n = buf.len().min((end - at) as usize);
                a.read_exact_at(&mut buf[..n], at as u64)?;
                f(&buf[..n], at as u64)?;
                at += n as i64;
            }
        }
    };
    each(&mut |data, at| Ok(b.write_all_at(data, at)?))?;
    b.sync_all()?;
    let mut copy = vec![0; 4 << 20];
    each(&mut |data, at| {
        b.read_exact_at(&mut copy[..data.len()], at)?;
        if copy[..data.len()] == *data { Ok(()) } else { Err("the copy is not the same as the original".into()) }
    })
}

/// Paths as the machine knows them, which has the real folders and not the Mac's short names for them.
pub fn real_path(path: &str) -> String {
    // The engine's own socket: inside the machine, that is the engine there.
    if path.ends_with("/docker.sock") || path.ends_with("/.cr8.sock") {
        return "/run/cr8.sock".into();
    }
    // The nearest folder that exists, because the engine makes the rest.
    let p = Path::new(path);
    for up in p.ancestors() {
        if let Ok(real) = std::fs::canonicalize(up) {
            let rest = p.strip_prefix(up).unwrap();
            return if rest.as_os_str().is_empty() { real } else { real.join(rest) }.to_string_lossy().into_owned();
        }
    }
    path.to_owned()
}

/// The folder to share for something that a container uses: itself, or for a file the one it is in. For what is inside a compose
/// project it is the project, if containers may use all of it, because it often has more small folders than can be added one by one.
fn folder_of(path: &str, labels: &Value, allowed: &[String]) -> Option<String> {
    let p = Path::new(path);
    if path == "/run/cr8.sock" || !p.is_absolute() {
        return None;
    }
    let project = labels["com.docker.compose.project.working_dir"].as_str().map(real_path).filter(|d| p.starts_with(d) && allowed.iter().any(|a| Path::new(d).starts_with(a)));
    if let Some(d) = project.filter(|d| !Path::new(&crate::platform::home()).starts_with(d)) {
        return Some(d);
    }
    // What is not there now may be a drive that comes back.
    Some(if p.is_dir() || !p.exists() { p } else { p.parent()? }.to_string_lossy().into_owned())
}

/// The Mac's folders in a container's description.
pub fn bound(c: &Value, allowed: &[String]) -> Vec<String> {
    let labels = if c["Labels"].is_object() { &c["Labels"] } else { &c["Config"]["Labels"] };
    c["Mounts"].as_array().into_iter().flatten().filter(|m| m["Type"] == "bind").filter_map(|m| folder_of(m["Source"].as_str()?, labels, allowed)).collect()
}

/// Leaves out what is inside of another one.
pub fn outermost(mut all: Vec<String>) -> Vec<String> {
    all.sort_by_key(|f| Path::new(f).components().count());
    let mut out: Vec<String> = vec![];
    for f in all {
        if !out.iter().any(|o| Path::new(&f).starts_with(o)) {
            out.push(f);
        }
    }
    out
}

/// What the machine sees from its first moment on, because containers may start by themselves: only what they use.
/// Before Cr8 kept a list of that, it was every folder that may be used at all. That is still so once, for the containers from then.
fn at_start(cfg: &Config, new: bool) -> Vec<String> {
    let allowed = folders(cfg);
    match &cfg.shared {
        Some(list) => outermost(list.iter().filter(|f| allowed.iter().any(|a| Path::new(f).starts_with(a))).cloned().collect()),
        None if new => vec![],
        None => allowed,
    }
}

/// Changes what a new container asks for into what the machine can give, or says why it cannot. Returns the folders it needs for that.
pub fn translate(body: &mut Value, shared: &[String]) -> Res<Vec<String>> {
    let (mut needs, mut make) = (vec![], vec![]);
    let fix = |path: &str| -> Res<String> {
        let real = real_path(path);
        if Path::new(&real).components().any(|c| c == std::path::Component::ParentDir) {
            return Err(format!("{path} leads through a folder that does not exist").into());
        }
        if real != "/run/cr8.sock" && !shared.iter().any(|s| Path::new(&real).starts_with(s)) {
            return Err(format!("{path} is not in a folder that containers may use. Those are {}. Add one with: cr8 settings folders {},{real}", shared.join(", "), shared.join(",")).into());
        }
        Ok(real)
    };
    for b in body["HostConfig"]["Binds"].as_array_mut().into_iter().flatten() {
        if let Some((from, rest)) = b.as_str().and_then(|b| b.split_once(':')).filter(|(from, _)| from.starts_with('/')) {
            let real = fix(from)?;
            needs.push(real.clone());
            make.push(real.clone()); // as Docker does with a folder that is missing
            *b = format!("{real}:{rest}").into();
        }
    }
    for m in body["HostConfig"]["Mounts"].as_array_mut().into_iter().flatten().filter(|m| m["Type"] == "bind") {
        if let Some(from) = m["Source"].as_str() {
            let real = fix(from)?;
            needs.push(real.clone());
            if m["BindOptions"]["CreateMountpoint"] == true {
                make.push(real.clone());
            }
            m["Source"] = real.into();
        }
    }
    for b in body["HostConfig"]["PortBindings"].as_object().into_iter().flatten().flat_map(|(_, v)| v.as_array().into_iter().flatten()) {
        if let Ok(ip) = b["HostIp"].as_str().unwrap_or("").parse::<IpAddr>()
            && !ip.is_unspecified() && !ip.is_loopback()
        {
            return Err(format!("ports can be published to every address or to 127.0.0.1, but not to {ip} yet").into());
        }
    }
    for f in make.iter().filter(|f| *f != "/run/cr8.sock" && !Path::new(f).exists()) {
        std::fs::create_dir_all(f).map_err(|e| format!("{f}: {e}"))?;
    }
    Ok(needs.iter().filter_map(|f| folder_of(f, &body["Labels"], shared)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requests_fit_the_machine() {
        let shared = ["/Users".to_owned(), "/private".to_owned()];
        let base = std::path::PathBuf::from(format!("/tmp/cr8-translate-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("file"), "").unwrap();
        let (tmp, real) = (base.display().to_string(), format!("/private{}", base.display()));
        let mut b = json!({ "HostConfig": { "Binds": [format!("{tmp}/x/y:/a:ro"), format!("{tmp}/file:/f"), "data:/b", "/var/run/docker.sock:/var/run/docker.sock"], "Mounts": [{ "Type": "bind", "Source": "/tmp" }, { "Type": "volume", "Source": "v" }] } });
        // Only what it uses is shared, a missing folder is made, and for a file it is the folder around it.
        assert_eq!(translate(&mut b, &shared).unwrap(), [format!("{real}/x/y"), real.clone(), "/private/tmp".into()]);
        assert!(base.join("x/y").is_dir());
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(b["HostConfig"]["Binds"], json!([format!("{real}/x/y:/a:ro"), format!("{real}/file:/f"), "data:/b", "/run/cr8.sock:/var/run/docker.sock"]));
        assert_eq!((&b["HostConfig"]["Mounts"][0]["Source"], &b["HostConfig"]["Mounts"][1]["Source"]), (&json!("/private/tmp"), &json!("v")));
        assert!(translate(&mut json!({ "HostConfig": { "Binds": ["/opt/x:/x"] } }), &shared).is_err());
        assert!(translate(&mut json!({ "HostConfig": { "Binds": ["/Users/not-there/../../opt/x:/x"] } }), &shared).is_err());
        assert!(translate(&mut json!({ "HostConfig": { "Binds": ["/Users2/x:/x"] } }), &shared).is_err());
        assert!(translate(&mut json!({ "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "192.168.1.2" }] } } }), &shared).is_err());
    }

    #[test]
    fn only_used_folders_are_shared() {
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut cfg = Config::default();
        assert_eq!(at_start(&cfg, true), list(&[]));
        assert_eq!(at_start(&cfg, false), list(&["/Users", "/Volumes", "/private"]));
        cfg.shared = Some(list(&["/Users/a/p/sub", "/Users/a/p", "/Users/a/p2", "/opt/x"]));
        assert_eq!(at_start(&cfg, false), list(&["/Users/a/p", "/Users/a/p2"]));
        // A compose project counts as one folder, but the home folder and what is around it never do.
        let (home, mut allowed) = (crate::platform::home(), list(&["/Users"]));
        let of = |dir: &str| folder_of(&format!("{home}/p/x"), &json!({ "com.docker.compose.project.working_dir": dir }), &allowed).unwrap();
        assert_eq!([of(&format!("{home}/p")), of(&home), of("/Users"), of("/")], [format!("{home}/p"), format!("{home}/p/x"), format!("{home}/p/x"), format!("{home}/p/x")]);
        allowed = vec![format!("{home}/p/x")];
        assert_eq!(folder_of(&format!("{home}/p/x"), &json!({ "com.docker.compose.project.working_dir": format!("{home}/p") }), &allowed).unwrap(), format!("{home}/p/x"));
        cfg.folders = list(&["/Users/a/p2"]);
        assert_eq!(at_start(&cfg, false), list(&["/Users/a/p2"]));
        assert_eq!(bound(&json!({ "Mounts": [{ "Type": "bind", "Source": "/run/cr8.sock" }, { "Type": "volume", "Source": "/data/x" }, { "Type": "bind", "Source": "/Users" }, { "Type": "bind", "Source": "/etc/hosts" }] }), &[]), list(&["/Users", "/etc"]));
    }

    #[test]
    fn only_forgotten_images_go() {
        let i = |id: &str, tags: serde_json::Value, containers: i64, used: serde_json::Value| serde_json::json!({ "Id": id, "RepoTags": tags, "Containers": containers, "LastUsed": used });
        let none = || serde_json::json!([]);
        let all = serde_json::json!([i("old", none(), 0, 5.into()), i("old2", serde_json::json!(["<none>:<none>"]), 0, 5.into()), i("named", serde_json::json!(["a:1"]), 0, 5.into()), i("used", none(), 1, 5.into()), i("new", none(), 0, 50.into()), i("unknown", none(), 0, 0.into()), i("missing", none(), 0, serde_json::Value::Null)]);
        assert_eq!(forgotten(&all, 10), ["old", "old2"]);
    }

    #[test]
    fn moving_the_disk() {
        use std::os::unix::fs::FileExt;
        let base = std::env::temp_dir().join(format!("cr8-move-{}", std::process::id()));
        let mkdir = |n: &str| std::process::Command::new("mkdir").arg("-pm755").arg(base.join(n)).status().unwrap(); // another test changes the umask
        for d in ["", "a", "b"] {
            mkdir(d);
        }
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::write(b.join("precious"), "keep").unwrap();
        let f = std::fs::File::create(a.join(DISK)).unwrap();
        f.set_len(1 << 30).unwrap();
        f.write_all_at(b"start", 0).unwrap();
        f.write_all_at(b"middle", 500 << 20).unwrap();
        copy_sparse(&a.join(DISK), &base.join("copy")).unwrap();
        let copy = std::fs::File::open(base.join("copy")).unwrap();
        let mut got = [0; 6];
        copy.read_exact_at(&mut got, 500 << 20).unwrap();
        assert!(&got == b"middle" && copy.metadata().unwrap().len() == 1 << 30 && taken(&base.join("copy")) < 100 << 20);
        move_disk(&a, &b).unwrap();
        assert!(b.join(DISK).exists() && !a.join(DISK).exists() && b.join("precious").exists());
        std::fs::write(a.join(DISK), "other").unwrap();
        assert!(move_disk(&a, &b).is_err() && a.join(DISK).exists());
        assert!(fit(Path::new("/Volumes/no-such-drive/x")).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }
}
