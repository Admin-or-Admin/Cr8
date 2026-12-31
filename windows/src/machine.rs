//! The small Linux machine that Cr8's own Linux engine lives in on Windows Home, which has no containers of its own.
//! It runs on the part of Windows that every edition has (VirtualMachinePlatform), without WSL.
use crate::{Res, http::*, install_dir, lines::*, settings, windows_engine::{Address, System, dns_servers, machine_address}};
use http_body_util::{BodyExt, Limited};
use hyper::{Method, Request, Response, StatusCode, body::Incoming, header};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    os::windows::io::FromRawSocket,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::{net::{TcpListener, TcpStream, UdpSocket, windows::named_pipe::ServerOptions}, sync::mpsc, task::AbortHandle};
use windows_sys::{Win32::{Foundation::*, Networking::WinSock::{AF_HYPERV, INVALID_SOCKET, SOCK_STREAM, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSASocketW, connect, setsockopt}, Storage::Vhd::*, System::{HostComputeSystem::HcsGrantVmAccess, IO::{CancelIoEx, OVERLAPPED}, Threading::CreateEventW}}, core::GUID};

const ID: &str = "c8c8c8c8-3a51-4b8e-9d0c-6b1f0e7a4d21";
const DISK: &str = "cr8.vhdx";
const LOG_PIPE: &str = r"\\.\pipe\cr8-machine";
/// Where the guest listens, see guest.rs.
const API: u32 = 1;
/// Where Windows offers its folders to the guest.
const FILES: u32 = 564;
/// The folder that tells the machine at its start which others there are.
const LIST: &str = "shares";

/// (tcp or udp, address, number)
type Port = (String, IpAddr, u16);

pub struct Machine {
    system: System,
    /// What Windows' sockets know the machine by.
    vm: GUID,
    ports: Mutex<HashMap<Port, AbortHandle>>,
    trim: mpsc::Sender<()>,
    shares: tokio::sync::Mutex<Shares>,
}

/// The folders of Windows that the machine can see, as it knows them.
struct Shares {
    seen: Vec<String>,
    /// How many names were given so far.
    names: usize,
    /// What containers wanted since it started.
    wanted: Vec<String>,
}

/// One folder for the machine, as Windows wants it described.
fn offer(name: &str, folder: &str) -> Value {
    json!({ "Name": name, "AccessName": name, "Path": outside(folder).unwrap_or_default(), "Port": FILES, "Flags": 4 }) // 4: keep Linux' rights and owners
}

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    std::os::windows::ffi::OsStrExt::encode_wide(s.as_ref()).chain([0]).collect()
}

fn log_file() -> PathBuf {
    install_dir().join("machine.log")
}

fn text(p: &Path) -> Res<&str> {
    p.to_str().ok_or_else(|| format!("{} is not valid text", p.display()).into())
}

/// Letters of the drives that are always there.
fn drives() -> Vec<char> {
    // SAFETY: no arguments, and a NUL-terminated string.
    let all = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    let fixed = |c: &char| unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(wide(format!("{c}:\\")).as_ptr()) } == 3;
    ('a'..='z').enumerate().filter(|(i, _)| all >> i & 1 == 1).map(|(_, c)| c).filter(fixed).collect()
}

/// A disk that only takes the space that is really used.
fn make_disk(path: &Path) -> Res<()> {
    let name = wide(path);
    // SAFETY: the name is NUL-terminated, the settings are plain data that live during the call, and the handle is closed once.
    let r = unsafe {
        let kind = VIRTUAL_STORAGE_TYPE { DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_VHDX, VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT };
        let mut p: CREATE_VIRTUAL_DISK_PARAMETERS = std::mem::zeroed();
        p.Version = CREATE_VIRTUAL_DISK_VERSION_2;
        (p.Anonymous.Version2.MaximumSize, p.Anonymous.Version2.BlockSizeInBytes, p.Anonymous.Version2.SectorSizeInBytes) = (256 << 30, 1 << 20, 512);
        p.Anonymous.Version2.PhysicalSectorSizeInBytes = 4096;
        let mut h = null_mut();
        let r = CreateVirtualDisk(&kind, name.as_ptr(), VIRTUAL_DISK_ACCESS_NONE, null_mut(), CREATE_VIRTUAL_DISK_FLAG_NONE, 0, &p, null(), &mut h);
        if r == 0 {
            CloseHandle(h);
        }
        r
    };
    if r == 0 { Ok(()) } else { Err(format!("{}: {}", path.display(), std::io::Error::from_raw_os_error(r as i32)).into()) }
}

/// Gives the space that the machine no longer uses back to Windows. It may only be called while the machine is off,
/// and ends early when `wanted` says that somebody needs the disk.
pub fn shrink(root: &Path, wanted: impl Fn() -> bool) -> Res<()> {
    let path = root.join(DISK);
    let name = wide(&path);
    let error = |r: u32| -> Res<()> { Err(format!("{}: {}", path.display(), std::io::Error::from_raw_os_error(r as i32)).into()) };
    // SAFETY: all pointers are to live locals, which stay until the work has ended; both handles are closed once.
    unsafe {
        let kind = VIRTUAL_STORAGE_TYPE { DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_VHDX, VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT };
        let mut disk = null_mut();
        let begin = Instant::now();
        // Windows lets go of the disk a moment after the machine has ended.
        loop {
            let r = OpenVirtualDisk(&kind, name.as_ptr(), VIRTUAL_DISK_ACCESS_METAOPS, OPEN_VIRTUAL_DISK_FLAG_NONE, null(), &mut disk);
            if r == 0 {
                break;
            }
            if r != ERROR_SHARING_VIOLATION || begin.elapsed() > Duration::from_secs(5) || wanted() {
                return error(r);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut work: OVERLAPPED = std::mem::zeroed();
        work.hEvent = CreateEventW(null(), 1, 0, null());
        let mut r = CompactVirtualDisk(disk, COMPACT_VIRTUAL_DISK_FLAG_NONE, null(), &work);
        let mut stopping = false;
        while r == ERROR_IO_PENDING {
            if !stopping && wanted() {
                stopping = true;
                CancelIoEx(disk, &work);
            }
            std::thread::sleep(Duration::from_millis(20));
            let mut p: VIRTUAL_DISK_PROGRESS = std::mem::zeroed();
            r = match GetVirtualDiskOperationProgress(disk, &work, &mut p) {
                0 => p.OperationStatus,
                e => e,
            };
        }
        CloseHandle(work.hEvent);
        CloseHandle(disk);
        if r == 0 || stopping { Ok(()) } else { error(r) }
    }
}

pub fn disk_size(root: &Path) -> u64 {
    std::fs::metadata(root.join(DISK)).map_or(0, |m| m.len())
}

/// The machine runs as a user of its own, which may only open what it is given.
fn allow(path: &Path) -> Res<()> {
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let hr = unsafe { HcsGrantVmAccess(wide(ID).as_ptr(), wide(path).as_ptr()) };
    if hr < 0 { Err(format!("{}: {}", path.display(), std::io::Error::from_raw_os_error(hr)).into()) } else { Ok(()) }
}

/// What the machine prints goes to a file.
fn keep_log() -> Res<()> {
    let mut pipe = ServerOptions::new().access_outbound(true).create(LOG_PIPE)?;
    let mut file = tokio::fs::File::from_std(std::fs::File::create(log_file())?);
    tokio::spawn(async move {
        if pipe.connect().await.is_ok() {
            let _ = tokio::io::copy(&mut pipe, &mut file).await;
        }
    });
    Ok(())
}

fn connect_now(vm: GUID, port: u32, wait: u32) -> std::io::Result<TcpStream> {
    #[repr(C)]
    struct Address(u16, u16, GUID, GUID);
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| drop(std::net::UdpSocket::bind("127.0.0.1:0"))); // turns Windows' sockets on
    // How Windows writes a Linux port number.
    let to = Address(AF_HYPERV, 0, vm, GUID::from_u128(u128::from(port) << 96 | 0xfacb_11e6_bd58_6400_6a79_86d3));
    // SAFETY: the address is a live local of the size that is passed, and the new socket is ours alone.
    unsafe {
        let s = WSASocketW(AF_HYPERV.into(), SOCK_STREAM, 1, null(), 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
        if s == INVALID_SOCKET {
            return Err(std::io::Error::last_os_error());
        }
        // It behaves like any other stream socket.
        let io = std::net::TcpStream::from_raw_socket(s as _);
        // HVSOCKET_CONNECT_TIMEOUT, in milliseconds. Windows otherwise waits half a minute for a machine that is still starting.
        setsockopt(s, 1, 1, (&raw const wait).cast(), 4);
        if connect(s, (&raw const to).cast(), size_of::<Address>() as i32) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        io.set_nonblocking(true)?;
        TcpStream::from_std(io)
    }
}

impl Machine {
    /// Starts the machine. It is not ready yet when this returns; whoever connects waits for that.
    pub fn start(root: &Path) -> Res<Arc<Machine>> {
        let files = crate::me()?.parent().ok_or("bad program path")?.join("vm");
        let (kernel, initrd, system) = (files.join("kernel"), files.join("initrd"), files.join("root.vhd"));
        if ![&kernel, &initrd, &system].iter().all(|f| f.exists()) {
            return Err(format!("Cr8's Linux machine is missing from {}", files.display()).into());
        }
        crate::platform::protect_data(root)?;
        let data = root.join(DISK);
        let new = !data.exists();
        if new {
            make_disk(&data)?;
        }
        for f in [&kernel, &initrd, &system, &data] {
            allow(f)?;
        }
        keep_log()?;
        let (adapter, Address { ip, gateway, mac, prefix }) = machine_address()?;
        let cfg = crate::load_config(&[]); // read at every start, because the settings may have changed
        // Only what containers use, and the list of that. Cr8 had no such list once, and shared whole drives; that is still so one
        // more time, for the containers from then.
        let folders: Vec<String> = match &cfg.shared {
            Some(list) => outermost(list.clone()).into_iter().filter(|f| outside(f).is_some_and(|f| Path::new(&f).is_dir())).collect(),
            None if new => vec![],
            None => drives().iter().map(|d| format!("/mnt/{d}")).collect(),
        };
        let list = install_dir().join(LIST);
        std::fs::create_dir_all(&list)?;
        std::fs::write(list.join("list"), folders.iter().enumerate().map(|(i, f)| format!("s{i} {f}\n")).collect::<String>())?;
        let mut shares: Vec<Value> = folders.iter().enumerate().map(|(i, f)| offer(&format!("s{i}"), f)).collect();
        shares.push(json!({ "Name": LIST, "AccessName": LIST, "Path": text(&list)?, "Port": FILES, "Flags": 5 })); // and 1: only to read
        // As on a Mac, see vm.m. The first ones skip looking for hardware that is not there.
        let line = format!("8250_core.nr_uarts=1 8250_core.skip_txen_test=1 console=ttyS0,115200 pci=off quiet loglevel=4 panic=-1 init_on_alloc=0 rcupdate.rcu_expedited=1 rcutree.jiffies_till_first_fqs=0 rcutree.jiffies_till_next_fqs=1 cr8.net={ip}/{prefix},{gateway} cr8.dns={} cr8.shares={LIST}", dns_servers().join(","));
        let ours = "D:P(A;;FA;;;SY)(A;;FA;;;BA)"; // only this service and admins may connect
        let disk = |p: &Path, fixed: bool| -> Res<Value> { Ok(json!({ "Type": "VirtualDisk", "Path": text(p)?, "ReadOnly": fixed })) };
        let system = System::start(ID, json!({
            "Owner": "Cr8", "SchemaVersion": { "Major": 2, "Minor": 2 }, "ShouldTerminateOnLastHandleClosed": true,
            "VirtualMachine": {
                "StopOnReset": true,
                "Chipset": { "UseUtc": true, "LinuxKernelDirect": { "KernelFilePath": text(&kernel)?, "InitRdPath": text(&initrd)?, "KernelCmdLine": line } },
                "ComputeTopology": {
                    // It only takes what it uses, and what Linux frees goes back to Windows.
                    "Memory": { "SizeInMB": settings::memory(&cfg) >> 20, "AllowOvercommit": true, "EnableDeferredCommit": true, "EnableColdDiscardHint": true },
                    "Processor": { "Count": settings::cpus(&cfg) },
                },
                "Devices": {
                    "Scsi": { "0": { "Attachments": { "0": disk(&system, true)?, "1": disk(&data, false)? } } },
                    "NetworkAdapters": { "net": { "EndpointId": adapter, "MacAddress": mac.replace(':', "-") } },
                    "HvSocket": { "HvSocketConfig": { "DefaultBindSecurityDescriptor": ours, "DefaultConnectSecurityDescriptor": ours } },
                    "Plan9": { "Shares": shares },
                    "ComPorts": { "0": { "NamedPipe": LOG_PIPE } },
                },
            },
        }))
        .map_err(|e| format!("the Linux machine could not start: {e}"))?;
        let vm = system.state()?["RuntimeId"].as_str().unwrap_or(ID).replace('-', "");
        let (trim, trims) = mpsc::channel(1);
        let m = Arc::new(Machine { system, vm: GUID::from_u128(u128::from_str_radix(&vm, 16)?), ports: Default::default(), trim, shares: Shares { names: folders.len(), seen: folders, wanted: vec![] }.into() });
        tokio::spawn(follow(Arc::downgrade(&m)));
        tokio::spawn(give_back(Arc::downgrade(&m), trims));
        tokio::spawn(keep(Arc::downgrade(&m)));
        // From the next start on, folders whose containers are gone are not shared any more.
        let now = m.clone();
        tokio::spawn(async move {
            if let Ok(list) = now.call(Method::GET, "/containers/json?all=1").await {
                let shares = now.shares.lock().await; // so that nothing is added meanwhile
                let used = list.as_array().into_iter().flatten().flat_map(bound).chain(shares.wanted.iter().cloned()).collect();
                if let Err(e) = settings::update(|c| { c.shared = Some(outermost(used)); Ok(()) }) {
                    eprintln!("the list of shared folders could not be saved: {e}");
                }
            }
        });
        Ok(m)
    }

    /// Lets the machine see these folders too, now and when it starts the next time.
    async fn share(&self, wanted: Vec<String>) -> Res<()> {
        if wanted.is_empty() {
            return Ok(());
        }
        let mut shares = self.shares.lock().await;
        let there = |f: &&String| outside(f).is_some_and(|f| Path::new(&f).is_dir()); // what is missing is for the engine to complain about
        shares.wanted.extend(wanted.iter().cloned());
        for folder in wanted.iter().filter(there) {
            if shares.seen.iter().any(|s| within(folder, s)) {
                continue;
            }
            let name = format!("s{}", shares.names);
            shares.names += 1;
            self.system.modify(json!({ "ResourcePath": "VirtualMachine/Devices/Plan9/Shares", "RequestType": "Add", "Settings": offer(&name, folder) })).map_err(|e| format!("{folder} cannot be shared with the Linux machine: {e}"))?;
            let body = json!({ "tag": name, "path": folder, "windows": true }).to_string();
            checked(send(self.dial().await?, request(Method::POST, "/_vm/share", full(body))?).await?).await?;
            shares.seen.push(folder.clone());
        }
        settings::update(|c| {
            c.shared = Some(outermost(c.shared.take().unwrap_or_default().into_iter().chain(wanted).collect()));
            Ok(())
        })
    }

    pub fn running(&self) -> bool {
        self.system.state().is_ok_and(|s| s["State"] != "Stopped")
    }

    pub async fn connect(&self, port: u32) -> Res<TcpStream> {
        self.connect_within(port, 10_000).await
    }

    async fn connect_within(&self, port: u32, wait: u32) -> Res<TcpStream> {
        let vm = self.vm;
        Ok(tokio::task::spawn_blocking(move || connect_now(vm, port, wait)).await??)
    }

    /// Waits while the machine is still starting.
    pub async fn dial(&self) -> Res<TcpStream> {
        let begin = Instant::now();
        loop {
            match self.connect_within(API, 200).await {
                Ok(io) => return Ok(io),
                Err(e) => {
                    let log = std::fs::read(log_file()).unwrap_or_default();
                    if let Some(why) = String::from_utf8_lossy(&log).lines().find_map(|l| l.split_once("cr8: FAILED ").map(|(_, w)| w.trim().to_owned())) {
                        return Err(format!("the Linux machine could not start: {why}. More in {}", log_file().display()).into());
                    }
                    if begin.elapsed() > Duration::from_secs(60) || !self.running() {
                        return Err(format!("the Linux machine does not answer ({e}). See {}", log_file().display()).into());
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub async fn call(&self, method: Method, path: &str) -> Res<Value> {
        let res = checked(send(self.dial().await?, request(method, path, empty())?).await?).await?;
        Ok(serde_json::from_slice(&res.into_body().collect().await?.to_bytes()).unwrap_or_default())
    }

    pub async fn stop(&self) {
        self.ports.lock().unwrap().drain().for_each(|(_, task)| task.abort());
        // Containers get their ten seconds to end, then the disk is written out.
        let _ = tokio::time::timeout(Duration::from_secs(30), self.call(Method::POST, "/_vm/off")).await;
        for _ in 0..100 {
            if !self.running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.system.end();
    }

    /// Opens the ports of running containers on Windows and closes those that are no longer needed.
    pub async fn publish(self: &Arc<Self>) -> Res<()> {
        let list = self.call(Method::GET, "/containers/json").await?;
        let mut want: Vec<Port> = vec![];
        for p in list.as_array().into_iter().flatten().flat_map(|c| c["Ports"].as_array().into_iter().flatten()) {
            if let (Some(port), Ok(ip)) = (p["PublicPort"].as_u64(), p["IP"].as_str().unwrap_or("").parse()) {
                let kind = p["Type"].as_str().unwrap_or("tcp");
                want.push((kind.into(), ip, port as u16));
                // "localhost" means IPv6 first, so a port for everyone is there as well, unless another program has it.
                if ip == IpAddr::from([0, 0, 0, 0]) {
                    want.push((kind.into(), IpAddr::from([0u16; 8]), port as u16));
                }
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

    /// Says which wanted port another program has, before a container starts that needs it.
    async fn ports_free(&self, c: &Value) -> Res<()> {
        for b in c["HostConfig"]["PortBindings"].as_object().into_iter().flatten().filter(|(k, _)| !k.ends_with("/udp")).flat_map(|(_, v)| v.as_array().into_iter().flatten()) {
            let Ok(port) = b["HostPort"].as_str().unwrap_or("").parse::<u16>() else { continue };
            if port == 0 || self.ports.lock().unwrap().keys().any(|p| p.2 == port) {
                continue;
            }
            let ip = b["HostIp"].as_str().and_then(|i| i.parse().ok()).unwrap_or(IpAddr::from([0, 0, 0, 0]));
            if let Err(e) = std::net::TcpListener::bind((ip, port)) {
                let who = crate::names::blocked(port).or_else(|| crate::platform::port_blocked(port)).unwrap_or(format!("Port {port} cannot be used: {e}."));
                return Err(format!("{who} Stop that program, or publish another port").into());
            }
        }
        Ok(())
    }

    /// What the machine needs to know or do around a request. The rest passes through unchanged.
    pub async fn pass(self: &Arc<Self>, req: Request<Incoming>) -> Res<Response<Body>> {
        let path = req.uri().path().to_owned();
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && !p.starts_with("v1.")).collect();
        let method = req.method().clone();
        let starts = method == Method::POST && matches!(parts[..], ["containers", _, "start" | "restart"] | ["_cr8", "containers", _, "edit"] | ["_cr8", "snapshots", _, _, "restore"]);
        let deletes = method == Method::DELETE || parts.last() == Some(&"prune") || path == "/_cr8/junk" && method == Method::POST;
        if let (true, ["containers", id, _]) = (starts, &parts[..]) {
            let c = self.call(Method::GET, &format!("/containers/{id}/json")).await?;
            let ready = async {
                self.ports_free(&c).await?;
                self.share(bound(&c)).await
            };
            if let Err(e) = ready.await {
                // As when a start fails: one that was made with --rm does not stay.
                if c["HostConfig"]["AutoRemove"] == true && c["State"]["Status"] == "created" {
                    let _ = self.call(Method::DELETE, &format!("/containers/{id}")).await;
                }
                return Err(e);
            }
        }
        let (mut head, body) = req.into_parts();
        let edits = matches!(parts[..], ["_cr8", "containers", _, "edit"]);
        let body = if method == Method::POST && (edits || parts == ["containers", "create"]) {
            let raw = Limited::new(body, 16 << 20).collect().await?.to_bytes();
            let raw = match serde_json::from_slice::<Value>(&raw) {
                Ok(mut v) => {
                    let needs = if edits {
                        let mut new = json!({ "HostConfig": { "Binds": v["Binds"].take() } });
                        let needs = translate(&mut new)?;
                        v["Binds"] = new["HostConfig"]["Binds"].take();
                        needs
                    } else {
                        translate(&mut v)?
                    };
                    self.share(needs).await?;
                    v.to_string().into()
                }
                Err(_) => raw,
            };
            head.headers.remove(header::TRANSFER_ENCODING);
            head.headers.insert(header::CONTENT_LENGTH, raw.len().into());
            full(raw)
        } else {
            stream(body)
        };
        let answer = forward(self.dial().await?, Request::from_parts(head, body)).await?;
        if starts {
            self.publish().await?; // so that a port answers as soon as the command returns
        }
        if deletes {
            let _ = self.trim.try_send(());
        }
        Ok(answer)
    }

    pub async fn handle(self: &Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        self.pass(req).await.unwrap_or_else(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))
    }
}

fn open(m: Weak<Machine>, (kind, ip, port): &Port) -> Res<AbortHandle> {
    let at = SocketAddr::new(*ip, *port);
    if kind == "udp" {
        let s = std::net::UdpSocket::bind(at)?;
        s.set_nonblocking(true)?;
        return Ok(tokio::spawn(serve_udp(m, Arc::new(UdpSocket::from_std(s)?), *port)).abort_handle());
    }
    let l = std::net::TcpListener::bind(at)?;
    l.set_nonblocking(true)?;
    Ok(tokio::spawn(serve_tcp(m, TcpListener::from_std(l)?, *port)).abort_handle())
}

/// Keeps the machine's clock right while Windows sleeps and wakes, and its DNS servers when the network changes.
async fn keep(m: Weak<Machine>) {
    loop {
        let Some(now) = m.upgrade() else { return };
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        let _ = tokio::time::timeout(Duration::from_secs(60), now.call(Method::POST, &format!("/_vm/clock?now={time}&dns={}", dns_servers().join(",")))).await;
        drop(now);
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

/// C:\Users\me is /mnt/c/Users/me in the machine.
fn inside(path: &str) -> Res<String> {
    let path = path.trim_start_matches(r"\\?\").replace('/', r"\");
    let b = path.as_bytes();
    if b.len() < 2 || b[1] != b':' || !b[0].is_ascii_alphabetic() {
        return Ok(path.replace('\\', "/"));
    }
    // The engine's own socket: inside the machine, that is the engine there. The command line makes it C:\var\run\docker.sock.
    if path[2..].eq_ignore_ascii_case(r"\var\run\docker.sock") {
        return Ok("/run/cr8.sock".into());
    }
    let letter = b[0].to_ascii_lowercase() as char;
    if !drives().contains(&letter) {
        return Err(format!("{path} is not on a drive that containers may use").into());
    }
    // Without any ".." in it.
    let whole = std::path::absolute(format!("{}\\", path.trim_end_matches('\\')))?;
    Ok(format!("/mnt/{letter}{}", text(&whole)?[2..].replace('\\', "/").trim_end_matches('/')))
}

/// And the way back. None: it is not a folder of Windows.
fn outside(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/mnt/")?;
    let (letter, rest) = rest.split_once('/').unwrap_or((rest, ""));
    (letter.len() == 1).then(|| format!("{}:\\{}", letter.to_ascii_uppercase(), rest.replace('/', r"\")))
}

/// The folder to share for something that a container uses, as the machine knows it: itself, or for a file the one it is in.
fn folder_of(path: &str) -> Option<String> {
    let there = outside(path)?;
    if Path::new(&there).is_file() { path.rsplit_once('/').map(|(up, _)| up.to_owned()) } else { Some(path.to_owned()) }
}

/// The folders of Windows in a container's description.
fn bound(c: &Value) -> Vec<String> {
    c["Mounts"].as_array().into_iter().flatten().filter(|m| m["Type"] == "bind").filter_map(|m| folder_of(m["Source"].as_str()?)).collect()
}

/// Leaves out what is inside of another one.
fn outermost(mut all: Vec<String>) -> Vec<String> {
    all.sort_by_key(|f| f.split('/').count());
    let mut out: Vec<String> = vec![];
    for f in all {
        if !out.iter().any(|o| within(&f, o)) {
            out.push(f);
        }
    }
    out
}

fn within(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Changes what a new container asks for into what the machine can give, or says why it cannot. Returns the folders it needs for that.
fn translate(body: &mut Value) -> Res<Vec<String>> {
    let (mut needs, mut make) = (vec![], vec![]);
    for b in body["HostConfig"]["Binds"].as_array_mut().into_iter().flatten() {
        let Some(t) = b.as_str().map(str::to_owned) else { continue };
        // The colon after a drive's letter does not end the path.
        let from = if t.as_bytes().get(1) == Some(&b':') { 2 } else { 0 };
        if let Some(end) = t[from..].find(':').map(|i| i + from).filter(|_| from == 2 || t.starts_with('/')) {
            let there = inside(&t[..end])?;
            *b = format!("{there}{}", &t[end..]).into();
            make.push(there.clone()); // as Docker does with a folder that is missing
            needs.push(there);
        }
    }
    for m in body["HostConfig"]["Mounts"].as_array_mut().into_iter().flatten().filter(|m| m["Type"] == "bind") {
        if let Some(from) = m["Source"].as_str() {
            let there = inside(from)?;
            if m["BindOptions"]["CreateMountpoint"] == true {
                make.push(there.clone());
            }
            needs.push(there.clone());
            m["Source"] = there.into();
        }
    }
    for b in body["HostConfig"]["PortBindings"].as_object().into_iter().flatten().flat_map(|(_, v)| v.as_array().into_iter().flatten()) {
        if let Ok(ip) = b["HostIp"].as_str().unwrap_or("").parse::<IpAddr>()
            && !ip.is_unspecified() && !ip.is_loopback()
        {
            return Err(format!("ports can be published to every address or to 127.0.0.1, but not to {ip} yet").into());
        }
    }
    for f in make.iter().filter_map(|f| outside(f)).filter(|f| !Path::new(f).exists()) {
        std::fs::create_dir_all(&f).map_err(|e| format!("{f}: {e}"))?;
    }
    Ok(needs.iter().filter_map(|f| folder_of(f)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_of_windows() {
        let temp = std::env::temp_dir().join(format!("cr8-paths-{}", std::process::id())); // is made, as Docker does
        let base = inside(temp.to_str().unwrap()).unwrap();
        let mut b = json!({ "HostConfig": { "Binds": [format!("{}:/a:ro", temp.display()), "data:/b", r"C:\var\run\docker.sock:/var/run/docker.sock"], "Mounts": [{ "Type": "bind", "Source": r"C:\" }, { "Type": "volume", "Source": "v" }] } });
        assert_eq!(translate(&mut b).unwrap(), [base.as_str(), "/mnt/c"]);
        assert_eq!(b["HostConfig"]["Binds"], json!([format!("{base}:/a:ro"), "data:/b", "/run/cr8.sock:/var/run/docker.sock"]));
        assert_eq!(b["HostConfig"]["Mounts"], json!([{ "Type": "bind", "Source": "/mnt/c" }, { "Type": "volume", "Source": "v" }]));
        assert!(translate(&mut json!({ "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "10.0.0.1" }] } } })).is_err());
        assert!(temp.is_dir());
        std::fs::remove_dir(&temp).unwrap();
        assert_eq!((inside(r"C:\Users\..\x y\").unwrap().as_str(), inside("c:/a").unwrap().as_str()), ("/mnt/c/x y", "/mnt/c/a"));
        assert_eq!((outside("/mnt/c/x y"), outside("/mnt/c"), outside("/run/cr8.sock")), (Some(r"C:\x y".into()), Some(r"C:\".into()), None));
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(outermost(list(&["/mnt/c/a/b", "/mnt/c/a", "/mnt/c/ab"])), list(&["/mnt/c/a", "/mnt/c/ab"]));
    }
}
