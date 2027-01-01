//! Devices that Cr8 takes in and hands to containers: to several at once, while they run, and again after a device was unplugged.
//! A drive is mounted once, by Cr8, and every container sees that folder. For any other device, each container gets its device files.
use super::{sys::*, *};
use std::{collections::BTreeMap, os::{fd::{AsRawFd, FromRawFd, OwnedFd}, unix::fs::{FileTypeExt, MetadataExt, PermissionsExt}}};

/// One that was taken in. It stays on the list while it is unplugged.
#[derive(Serialize, Deserialize, Clone)]
struct Device {
    name: String,
    id: String,
    title: String,
    /// By name, so that a container which is made again, as Compose does, still has it.
    containers: Vec<String>,
}

/// One that is plugged in.
#[derive(Clone, Debug, Default)]
struct Found {
    id: String,
    title: String,
    kind: String,
    /// Path, major and minor number of each of its files.
    nodes: Vec<(String, u32, u32)>,
    /// Its partitions, or the whole drive if there are none.
    drives: Vec<String>,
    /// NVIDIA's own name for a card.
    uuid: String,
    /// What programs need besides: the path in the container, and the file here.
    files: Vec<(String, PathBuf)>,
}

impl Found {
    /// The file that programs are usually told to open.
    fn main_file(&self) -> Option<&(String, u32, u32)> {
        let first = |p: &str| self.nodes.iter().find(|n| n.0.starts_with(p));
        first("/dev/tty").or_else(|| first("/dev/video")).or_else(|| first("/dev/dri/render")).or_else(|| self.nodes.iter().find(|n| !n.0.starts_with("/dev/bus/"))).or(self.nodes.first())
    }

    fn give_files(&self, out: &mut Gifts) {
        out.extend(self.nodes.iter().map(|(path, major, minor)| (path.clone(), Gift::Node(*major, *minor))));
        out.extend(self.files.iter().map(|(to, from)| (to.clone(), Gift::File(from.clone()))));
    }

    fn usb_kind(&self) -> &'static str {
        if !self.drives.is_empty() {
            return "drive";
        }
        let kinds = [("/dev/tty", "serial port"), ("/dev/video", "camera"), ("/dev/snd/", "sound"), ("/dev/input/", "input"), ("/dev/hidraw", "input")];
        kinds.iter().find(|(p, _)| self.nodes.iter().any(|n| n.0.starts_with(p))).map_or("USB device", |k| k.1)
    }
}

/// Collects the files that the kernel made for a device: its own, and those of everything below it.
fn device_files(dir: &Path, f: &mut Found) {
    let text = std::fs::read_to_string(dir.join("uevent")).unwrap_or_default();
    let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('='));
    let number = |k: &str| field(k).and_then(|n| n.parse().ok());
    let mut below: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect();
    below.sort();
    if let (Some(major), Some(minor), Some(name)) = (number("MAJOR"), number("MINOR"), field("DEVNAME")) {
        let path = format!("/dev/{name}");
        match field("DEVTYPE") {
            Some("disk") if below.iter().any(|p| p.join("partition").exists()) => {}
            Some("disk" | "partition") => f.drives.push(path),
            _ => f.nodes.push((path, major, minor)),
        }
    }
    for d in below {
        device_files(&d, f);
    }
}

/// What a container gets to see at a path of its own.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub enum Gift {
    /// A device file: major and minor number.
    Node(u32, u32),
    /// A file or folder of this computer.
    Place(PathBuf),
    /// A file of this computer that containers may only read.
    File(PathBuf),
}
pub(super) type Gifts = BTreeMap<String, Gift>;

pub(super) struct Devices {
    list: Mutex<Vec<Device>>,
    /// What each running container has, by its id.
    given: Mutex<HashMap<String, Gifts>>,
    /// Serial ports of a Mac, while their line into this machine is open.
    lines: Mutex<HashMap<String, Serial>>,
    /// One change at a time.
    busy: Mutex<()>,
    watching: AtomicBool,
}

/// Every container gets a terminal of its own, and what the port says goes to all of them.
struct Serial {
    out: mpsc::Sender<Vec<u8>>,
    ends: HashMap<String, Arc<Terminal>>,
}
struct Terminal {
    ours: tokio::io::unix::AsyncFd<OwnedFd>,
    /// Kept open, so that ours does not hang up whenever a program closes its end.
    theirs: std::fs::File,
    path: PathBuf,
}

impl Devices {
    pub fn open(root: &Path) -> Devices {
        // Left mounted by a crash.
        for d in std::fs::read_dir(root.join("devices")).into_iter().flatten().flatten() {
            unmount(&d.path());
        }
        let list = std::fs::read(root.join("devices.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Devices { list: Mutex::new(list), given: Default::default(), lines: Default::default(), busy: Default::default(), watching: AtomicBool::new(false) }
    }
}

/// Every USB device that is plugged in, except hubs.
fn usb(sys: &Path) -> Vec<Found> {
    let mut all = vec![];
    for d in std::fs::read_dir(sys.join("bus/usb/devices")).into_iter().flatten().flatten() {
        let (port, dir) = (d.file_name().to_string_lossy().into_owned(), d.path());
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default().trim().to_owned();
        let (vendor, product) = (read("idVendor"), read("idProduct"));
        if vendor.is_empty() || port.contains(':') || read("bDeviceClass") == "09" {
            continue;
        }
        let title = [read("manufacturer"), read("product")].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
        let serial: String = read("serial").chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).collect();
        // Many cheap devices have no number of their own, and then the socket they are in tells them apart.
        let id = if serial.is_empty() { format!("usb:{vendor}:{product}@{port}") } else { format!("usb:{vendor}:{product}:{serial}") };
        let mut f = Found { id, title: if title.is_empty() { format!("USB device {vendor}:{product}") } else { title }, ..Default::default() };
        // Where the links lead, and from there only real folders.
        device_files(&dir.canonicalize().unwrap_or(dir), &mut f);
        f.kind = f.usb_kind().into();
        all.push(f);
    }
    all.sort_by(|a, b| a.title.cmp(&b.title));
    all
}

/// Graphics cards: AMD, Intel and others by what the kernel says about them, NVIDIA's also by what their own driver says.
fn gpus(root: &Path) -> Vec<Found> {
    let mut all: Vec<Found> = vec![];
    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default().trim().to_owned();
    let node = |path: String| {
        let m = std::fs::metadata(root.join(&path[1..])).ok().filter(|m| m.file_type().is_char_device())?;
        Some((path, libc::major(m.rdev()), libc::minor(m.rdev())))
    };
    for d in std::fs::read_dir(root.join("proc/driver/nvidia/gpus")).into_iter().flatten().flatten() {
        let about = read(d.path().join("information"));
        let field = |k: &str| about.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim().to_owned()).unwrap_or_default();
        let mut f = Found { id: format!("gpu:{}", d.file_name().to_string_lossy().to_lowercase()), title: field("Model:"), kind: "graphics".into(), ..Default::default() };
        f.nodes.extend(node(format!("/dev/nvidia{}", field("Device Minor:"))));
        f.nodes.extend(["nvidiactl", "nvidia-uvm", "nvidia-uvm-tools", "nvidia-modeset"].iter().filter_map(|n| node(format!("/dev/{n}"))));
        f.files = nvidia_files(root);
        f.uuid = field("GPU UUID:");
        all.push(f);
    }
    for d in std::fs::read_dir(root.join("sys/class/drm")).into_iter().flatten().flatten() {
        let name = d.file_name().to_string_lossy().into_owned();
        if !name.strip_prefix("card").is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())) {
            continue; // the sockets of a card are in there as well
        }
        let Ok(dir) = d.path().join("device").canonicalize() else { continue };
        let id = format!("gpu:{}", dir.file_name().unwrap_or_default().to_string_lossy().to_lowercase());
        let mut nodes: Vec<_> = std::fs::read_dir(dir.join("drm")).into_iter().flatten().flatten().filter_map(|e| {
            let text = read(e.path().join("dev"));
            let (major, minor) = text.split_once(':')?;
            Some((format!("/dev/dri/{}", e.file_name().to_string_lossy()), major.parse().ok()?, minor.parse().ok()?))
        }).collect();
        nodes.sort();
        let vendor = read(dir.join("vendor"));
        if vendor == "0x1002" {
            nodes.extend(node("/dev/kfd".into())); // for ROCm
        }
        if let Some(f) = all.iter_mut().find(|f| f.id == id) {
            f.nodes.extend(nodes);
            continue;
        }
        let maker = match vendor.as_str() { "0x1002" => "AMD graphics", "0x8086" => "Intel graphics", "0x10de" => "NVIDIA graphics", _ => "Graphics" };
        let model = pci_name(root, &vendor, &read(dir.join("device")));
        all.push(Found { id, title: if model.is_empty() { maker.into() } else { format!("{maker}: {model}") }, kind: "graphics".into(), nodes, ..Default::default() });
    }
    all.sort_by(|a, b| a.id.cmp(&b.id));
    all
}

/// The model by its numbers, if this computer has the usual list.
fn pci_name(root: &Path, vendor: &str, device: &str) -> String {
    let (vendor, device) = (vendor.trim_start_matches("0x"), device.trim_start_matches("0x"));
    let list = ["usr/share/hwdata/pci.ids", "usr/share/misc/pci.ids"].iter().find_map(|p| std::fs::read(root.join(p)).ok()).unwrap_or_default();
    let list = String::from_utf8_lossy(&list);
    let mut lines = list.lines().skip_while(|l| vendor.is_empty() || !l.starts_with(vendor)).skip(1).take_while(|l| l.starts_with(['\t', '#']));
    lines.find_map(|l| l.strip_prefix('\t')?.strip_prefix(device)?.strip_prefix("  ")).unwrap_or("").into()
}

/// NVIDIA's driver has a part that programs load, which must be exactly as old as the part in the kernel. So it comes from this computer.
fn nvidia_files(root: &Path) -> Vec<(String, PathBuf)> {
    const LIBRARIES: [&str; 9] = ["libcuda.so.1", "libcudadebugger.so.1", "libnvidia-ml.so.1", "libnvidia-ptxjitcompiler.so.1", "libnvidia-opencl.so.1", "libnvidia-encode.so.1", "libnvidia-opticalflow.so.1", "libnvcuvid.so.1", "libnvidia-nvvm.so.4"];
    let folders = [format!("usr/lib/{}-linux-gnu", std::env::consts::ARCH), format!("usr/lib/{}-linux-gnu/nvidia/current", std::env::consts::ARCH), "usr/lib64".into(), "run/opengl-driver/lib".into(), "usr/lib".into()];
    let mut out = vec![];
    if let Some(dir) = folders.iter().map(|f| root.join(f)).find(|d| d.join("libcuda.so.1").exists()) {
        out.extend(LIBRARIES.iter().filter_map(|l| Some((format!("{LIB}/{l}"), dir.join(l).canonicalize().ok()?))));
        // This one is asked for by its full version.
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("libnvidia-gpucomp.so.") && let Ok(p) = e.path().canonicalize() {
                out.push((format!("{LIB}/{name}"), p));
            }
        }
    }
    let smi = ["usr/bin/nvidia-smi", "run/current-system/sw/bin/nvidia-smi"].iter().find_map(|p| root.join(p).canonicalize().ok());
    out.extend(smi.map(|p| ("/usr/bin/nvidia-smi".into(), p)));
    out
}

/// Stands for the folder where programs in a container look for libraries, which differs between Linux systems.
const LIB: &str = "{lib}";

/// Runs inside the container's own root.
fn real_path(path: &str) -> PathBuf {
    let Some(rest) = path.strip_prefix(LIB) else { return path.into() };
    let folders = [format!("/usr/lib/{}-linux-gnu", std::env::consts::ARCH), "/usr/lib64".into(), "/usr/lib".into()];
    let dir = folders.iter().find(|d| Path::new(d).is_dir()).map_or("/usr/lib", String::as_str);
    format!("{dir}{rest}").into()
}

/// The cards that `--gpus` or a compose file asks for.
fn wanted_gpus(requests: &Value) -> Res<Vec<Found>> {
    let mut out: Vec<Found> = vec![];
    for r in requests.as_array().into_iter().flatten() {
        let nvidia = r["Driver"] == "nvidia";
        let all: Vec<Found> = gpus(Path::new("/")).into_iter().filter(|g| !nvidia || !g.files.is_empty() || !g.uuid.is_empty()).collect();
        pick(&all, r, &mut out)?;
    }
    Ok(out)
}

fn pick(all: &[Found], r: &Value, out: &mut Vec<Found>) -> Res<()> {
    let mut add = |g: &Found| if !out.iter().any(|o| o.id == g.id) { out.push(g.clone()) };
    let ids: Vec<&str> = r["DeviceIDs"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    for id in &ids {
        let g = all.iter().enumerate().find(|(i, g)| i.to_string() == **id || g.uuid == **id || g.id == format!("gpu:{id}") || g.id == **id);
        add(g.ok_or(format!("there is no graphics card {id}. See: cr8 device"))?.1);
    }
    if ids.is_empty() {
        let count = r["Count"].as_i64().unwrap_or(-1);
        if all.is_empty() {
            return Err(if crate::guest::is_guest() { "containers cannot use the graphics card of this computer: the small Linux machine they run in has none" } else { "this computer has no graphics card that containers can use" }.into());
        }
        if count > all.len() as i64 {
            return Err(format!("{count} graphics cards are wanted, but there {}", if all.len() == 1 { "is one".into() } else { format!("are {}", all.len()) }).into());
        }
        all.iter().take(if count < 0 { all.len() } else { count as usize }).for_each(add);
    }
    Ok(())
}

/// Says no before anything is made, when a container asks for a card that is not there.
pub(super) fn check_gpus(host: &Value) -> Res<()> {
    wanted_gpus(&host["DeviceRequests"]).map(drop)
}

/// Any device file by its path, for what is not USB.
fn by_path(path: &str) -> Option<Found> {
    let m = std::fs::metadata(path).ok()?;
    let (kind, block) = (m.file_type(), m.file_type().is_block_device());
    if !kind.is_char_device() && !block {
        return None;
    }
    let mut f = Found { id: format!("file:{path}"), title: path.into(), kind: if block { "drive" } else { "device" }.into(), ..Default::default() };
    if block { f.drives.push(path.into()) } else { f.nodes.push((path.into(), libc::major(m.rdev()), libc::minor(m.rdev()))) }
    Some(f)
}

fn find_device(id: &str) -> Option<Found> {
    match id.split_once(':')? {
        ("usb", _) => usb(Path::new("/sys")).into_iter().find(|f| f.id == id),
        ("gpu", _) => gpus(Path::new("/")).into_iter().find(|f| f.id == id),
        ("file", path) => by_path(path),
        _ => None,
    }
}

/// "Arduino Uno (R3)" becomes "arduino-uno-r3".
fn plain_name(title: &str) -> String {
    let words: String = title.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' }).collect();
    let name = words.split_whitespace().take(4).collect::<Vec<_>>().join("-");
    if name.is_empty() { "device".into() } else { name.chars().take(40).collect() }
}

fn good_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 40 && n.starts_with(|c: char| c.is_ascii_alphanumeric()) && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// Where a drive is mounted already, if it is.
fn mounted_at(drive: &str, mounts: &str) -> Option<PathBuf> {
    mounts.lines().filter_map(|l| l.split_once(' ')).find(|(from, _)| *from == drive).and_then(|(_, rest)| rest.split(' ').next()).map(|p| p.replace("\\040", " ").into())
}

impl Native {
    fn save_devices(&self) -> Res<()> {
        save(&self.root.join("devices.json"), &*self.devices.list.lock().unwrap())
    }

    /// What was taken in, and what else there is to take in.
    pub(super) fn show_devices(&self) -> Value {
        let list = self.devices.list.lock().unwrap().clone();
        let here: Vec<Found> = usb(Path::new("/sys")).into_iter().chain(gpus(Path::new("/"))).collect();
        let open: Vec<String> = self.devices.lines.lock().unwrap().keys().cloned().collect();
        let containers = self.list();
        let about = |f: &Found| json!({ "Id": f.id, "Title": f.title, "Kind": f.kind, "Files": f.nodes.iter().map(|n| &n.0).chain(&f.drives).collect::<Vec<_>>() });
        let taken: Vec<Value> = list.iter().map(|d| {
            let found = here.iter().find(|f| f.id == d.id).cloned().or_else(|| find_device(&d.id));
            let mut v = found.as_ref().map(about).unwrap_or(json!({ "Id": d.id, "Kind": if d.id.starts_with("serial:") { "serial port" } else { "" } }));
            (v["Name"], v["Title"], v["Here"]) = (json!(d.name), json!(d.title), json!(found.is_some() || open.contains(&d.name)));
            v["Containers"] = d.containers.iter().map(|n| {
                let c = containers.iter().find(|c| c.meta.lock().unwrap().name == *n);
                let paths = c.and_then(|c| self.devices.given.lock().unwrap().get(&c.id).cloned()).filter(|_| c.is_some_and(|c| c.running())).unwrap_or_default();
                let own = found.as_ref().map(|f| f.nodes.iter().map(|n| n.0.clone()).collect::<Vec<_>>()).unwrap_or_default();
                let mine = |p: &&String| p.ends_with(&format!("/{}", d.name)) || p.contains(&format!("/{}-", d.name)) || own.contains(p);
                json!({ "Name": n, "Exists": c.is_some(), "Running": c.is_some_and(|c| c.running()), "Paths": paths.keys().filter(mine).collect::<Vec<_>>() })
            }).collect();
            v
        }).collect();
        let free: Vec<Value> = here.iter().filter(|f| !list.iter().any(|d| d.id == f.id)).map(about).collect();
        json!({ "Devices": taken, "Free": free })
    }

    /// Takes a device in, under a name to call it by.
    pub(super) fn add_device(self: &Arc<Self>, id: &str, name: &str, title: &str) -> Api<Value> {
        let id = if id.starts_with("/dev/") { format!("file:{id}") } else { id.to_owned() };
        if let Some(path) = id.strip_prefix("file:")
            && (!path.starts_with("/dev/") || path.contains("..") || path.starts_with("/dev/pts") || ["/dev/mem", "/dev/kmem", "/dev/port"].contains(&path))
        {
            return Err(bad(format!("{path} is not a device that containers can share")));
        }
        let title = match find_device(&id) {
            Some(f) => f.title,
            None if id.starts_with("serial:") && !title.is_empty() => title.to_owned(),
            None => return Err(missing(format!("there is no device {id}. See: cr8 device"))),
        };
        let mut list = self.devices.list.lock().unwrap();
        if let Some(d) = list.iter().find(|d| d.id == id) {
            return if name.is_empty() || d.name == name { Ok(json!({ "Name": d.name })) } else { Err(conflict(format!("Cr8 has this device already, as {}", d.name))) };
        }
        let name = if name.is_empty() {
            let base = plain_name(&title);
            (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|n| !list.iter().any(|d| d.name == *n)).unwrap_or(base)
        } else {
            name.to_owned()
        };
        if !good_name(&name) {
            return Err(bad(format!("{name:?} cannot be a device's name. Use letters, numbers, dots and dashes")));
        }
        if list.iter().any(|d| d.name == name) {
            return Err(conflict(format!("another device is called {name}")));
        }
        list.push(Device { name: name.clone(), id, title, containers: vec![] });
        drop(list);
        self.save_devices()?;
        self.watch_devices();
        Ok(json!({ "Name": name }))
    }

    fn change_device<T>(&self, name: &str, f: impl FnOnce(&mut Device) -> T) -> Api<T> {
        let mut list = self.devices.list.lock().unwrap();
        let d = list.iter_mut().find(|d| d.name == name || d.id == name || d.id.strip_prefix("file:") == Some(name)).ok_or_else(|| missing(format!("Cr8 has no device {name}. See: cr8 device")))?;
        let out = f(d);
        drop(list);
        self.save_devices()?;
        Ok(out)
    }

    /// Connects a device to a container, or takes it away again. A running container notices at once.
    pub(super) async fn connect_device(self: &Arc<Self>, device: &str, container: &str, on: bool) -> Api<()> {
        // One that is gone can still be on the list, by its name.
        let name = match self.find(container) {
            Ok(c) => c.meta().name.clone(),
            Err(_) if !on => container.to_owned(),
            Err(e) => return Err(e),
        };
        let (had, called) = self.change_device(device, |d| {
            let had = d.containers.contains(&name);
            d.containers.retain(|c| *c != name);
            if on {
                d.containers.push(name.clone());
            }
            (had, d.name.clone())
        })?;
        if !on && !had {
            return Err(conflict(format!("{name} does not have {device}")));
        }
        let n = self.clone();
        let problems = blocking(move || Ok(n.sync_devices())).await?;
        match problems.into_iter().find(|p| p.0 == name && (p.1.is_empty() || p.1 == called)) {
            Some((.., e)) if on => {
                self.change_device(device, |d| if !had { d.containers.retain(|c| *c != name) })?;
                Err(conflict(e))
            }
            Some((.., e)) => {
                self.change_device(device, |d| d.containers.push(name.clone()))?;
                Err(conflict(format!("{name} keeps {called}: {e}")))
            }
            _ => Ok(()),
        }
    }

    /// Takes a device from every container and lets go of it. A drive can be unplugged after that.
    pub(super) async fn remove_device(self: &Arc<Self>, name: &str) -> Api<()> {
        let (name, had) = self.change_device(name, |d| (d.name.clone(), std::mem::take(&mut d.containers)))?;
        let n = self.clone();
        blocking(move || {
            let kept: Vec<_> = n.sync_devices().into_iter().filter(|p| had.contains(&p.0) && (p.1.is_empty() || p.1 == name)).collect();
            if let Some((c, _, e)) = kept.first() {
                let _ = n.change_device(&name, |d| d.containers = kept.iter().map(|k| k.0.clone()).collect());
                return Err(format!("{name} is still in use. {c}: {e}").into());
            }
            for dir in n.drive_folders(&name) {
                if let Ok(p) = text(&dir) {
                    // SAFETY: the path is NUL-terminated. Not detached: whoever unplugs the drive next must be able to rely on it.
                    at(ok(unsafe { libc::umount2(p.as_ptr(), libc::UMOUNT_NOFOLLOW) }), format_args!("{name} is still in use"))?;
                }
                let _ = std::fs::remove_dir(&dir);
            }
            n.devices.list.lock().unwrap().retain(|d| d.name != name);
            n.save_devices()
        }).await?;
        Ok(())
    }

    pub(super) fn rename_in_devices(&self, old: &str, new: &str) {
        let mut hit = false;
        for c in self.devices.list.lock().unwrap().iter_mut().flat_map(|d| &mut d.containers).filter(|c| *c == old) {
            *c = new.to_owned();
            hit = true;
        }
        if hit {
            let _ = self.save_devices();
        }
    }

    /// The folders where a drive of this name is mounted by us.
    fn drive_folders(&self, name: &str) -> Vec<PathBuf> {
        let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
        let base = self.root.join("devices");
        let ours = |p: &PathBuf| p.parent() == Some(&base) && p.file_name().and_then(|f| f.to_str()).is_some_and(|f| f == name || f.strip_prefix(name).is_some_and(|r| r.strip_prefix('-').is_some_and(|n| n.parse::<u32>().is_ok())));
        mounts.lines().filter_map(|l| l.split(' ').nth(1)).map(|p| PathBuf::from(p.replace("\\040", " "))).filter(ours).collect()
    }

    /// Mounts what is on a drive, once for all containers. One the desktop already mounted is used where it is.
    fn open_drive(&self, name: &str, drives: &[String]) -> Res<Vec<(String, PathBuf)>> {
        let mounts = std::fs::read_to_string("/proc/self/mounts")?;
        let (mut out, mut problem) = (vec![], String::from("there are no files on it"));
        for d in drives {
            let folder = if out.is_empty() { name.to_owned() } else { format!("{name}-{}", out.len() + 1) };
            let dir = self.root.join("devices").join(&folder);
            let at = match mounted_at(d, &mounts) {
                Some(p) if p == dir || ["/media", "/run/media", "/mnt"].iter().any(|m| p.starts_with(m) && p != Path::new(m)) => p,
                Some(p) => return Err(format!("{d} belongs to this computer itself: it is mounted at {}", p.display()).into()),
                None => {
                    std::fs::create_dir_all(&dir)?;
                    let made = std::process::Command::new("mount").args(["-o", "nosuid,nodev", d]).arg(&dir).output()?;
                    if !made.status.success() {
                        problem = String::from_utf8_lossy(&made.stderr).trim().to_owned();
                        let _ = std::fs::remove_dir(&dir);
                        continue; // a partition without files, as many drives have
                    }
                    dir
                }
            };
            out.push((format!("/media/{folder}"), at));
        }
        if out.is_empty() { Err(format!("{name} cannot be opened: {problem}").into()) } else { Ok(out) }
    }

    /// Everything a container of this name gets now, and what went wrong with it.
    pub(super) fn gifts(&self, container: &str, host: &Value) -> (Gifts, Vec<(String, String)>) {
        let (mut out, mut problems) = (Gifts::new(), vec![]);
        let list = self.devices.list.lock().unwrap().clone();
        for d in list.iter().filter(|d| d.containers.iter().any(|c| c == container)) {
            if d.id.starts_with("serial:") {
                if let Some(s) = self.devices.lines.lock().unwrap().get_mut(&d.name) {
                    match s.end_for(container) {
                        Ok(path) => drop(out.insert(format!("/dev/cr8/{}", d.name), Gift::Place(path))),
                        Err(e) => problems.push((d.name.clone(), e.to_string())),
                    }
                }
                continue;
            }
            let Some(f) = find_device(&d.id) else { continue }; // comes when it is plugged in
            f.give_files(&mut out);
            // The same file under a name that stays, whatever number the device gets next time.
            if let Some((_, major, minor)) = f.main_file() {
                out.insert(format!("/dev/cr8/{}", d.name), Gift::Node(*major, *minor));
            }
            if !f.drives.is_empty() {
                match self.open_drive(&d.name, &f.drives) {
                    Ok(places) => out.extend(places.into_iter().map(|(to, from)| (to, Gift::Place(from)))),
                    Err(e) => problems.push((d.name.clone(), e.to_string())),
                }
            }
        }
        match wanted_gpus(&host["DeviceRequests"]) {
            Ok(all) => all.iter().for_each(|g| g.give_files(&mut out)),
            Err(e) => problems.push(("--gpus".into(), e.to_string())),
        }
        (out, problems)
    }

    /// What a container starts with, so that its program finds the devices from its first moment on.
    pub(super) fn first_gifts(&self, c: &Container, name: &str) -> Gifts {
        let _one = self.devices.busy.lock().unwrap();
        let (gifts, problems) = self.gifts(name, &c.meta().host);
        for (_, p) in problems {
            eprintln!("{name}: {p}");
        }
        self.devices.given.lock().unwrap().insert(c.id.clone(), gifts.clone());
        gifts
    }

    /// What was connected or plugged in while the container was starting.
    pub(super) fn catch_up(self: &Arc<Self>, c: &Container) {
        if self.devices.given.lock().unwrap().get(&c.id).is_some_and(|g| !g.is_empty()) || self.devices.list.lock().unwrap().iter().any(|d| d.containers.contains(&c.meta().name)) {
            let n = self.clone();
            spawn_blocking(move || n.sync_devices());
        }
    }

    /// Brings every running container in line with what it should have. Returns what did not work: container, device if it was one, reason.
    pub(super) fn sync_devices(&self) -> Vec<(String, String, String)> {
        let _one = self.devices.busy.lock().unwrap();
        let mut problems = vec![];
        for c in self.list() {
            let name = c.meta().name.clone();
            let Some(system) = c.run.lock().unwrap().as_ref().map(|r| r.system.clone()) else { continue };
            let Ok(main) = system.main() else { continue };
            let have = self.devices.given.lock().unwrap().get(&c.id).cloned().unwrap_or_default();
            let (want, wrong) = self.gifts(&name, &c.meta().host);
            problems.extend(wrong.into_iter().map(|(d, p)| (name.clone(), d, p)));
            if have == want {
                continue;
            }
            // Before the files are there, a program could find them and not get in.
            match system.allow(&want).and_then(|()| hand_over(main, &have, &want).inspect_err(|_| drop(system.allow(&have)))) {
                Ok(()) => drop(self.devices.given.lock().unwrap().insert(c.id.clone(), want)),
                Err(e) => problems.push((name, String::new(), e.to_string())),
            }
        }
        // A drive that was pulled out leaves an empty shell behind.
        for d in self.devices.list.lock().unwrap().iter().filter(|d| !d.id.starts_with("serial:") && find_device(&d.id).is_none()) {
            for dir in self.drive_folders(&d.name) {
                unmount(&dir);
                let _ = std::fs::remove_dir(dir);
            }
        }
        problems
    }

    /// Looks every other second whether something was plugged in or pulled out. Only as long as containers wait for devices.
    pub(super) fn watch_devices(self: &Arc<Self>) {
        if self.devices.list.lock().unwrap().is_empty() || self.devices.watching.swap(true, SeqCst) {
            return;
        }
        let n = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut before = String::new();
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let Some(n) = n.upgrade().filter(|n| !n.closing.load(SeqCst)) else { return };
                let list = n.devices.list.lock().unwrap().clone();
                if list.is_empty() {
                    n.devices.watching.store(false, SeqCst);
                    return;
                }
                if list.iter().all(|d| d.containers.is_empty()) {
                    continue;
                }
                let now = spawn_blocking(move || {
                    let here: Vec<_> = list.iter().map(|d| find_device(&d.id)).collect();
                    format!("{here:?}")
                }).await.unwrap_or_default();
                if now != before {
                    before = now;
                    for (c, _, e) in spawn_blocking(move || n.sync_devices()).await.unwrap_or_default() {
                        eprintln!("{c}: {e}");
                    }
                }
            }
        });
    }

    /// Every container has ended, so nothing uses the drives any more.
    pub(super) fn close_devices(&self) {
        let names: Vec<String> = self.devices.list.lock().unwrap().iter().map(|d| d.name.clone()).collect();
        for dir in names.iter().flat_map(|n| self.drive_folders(n)) {
            unmount(&dir);
        }
    }

    /// The line to a serial port of the Mac. It stays open for as long as the port is there.
    /// What the port says arrives as it is. The other way, each piece begins with what it is, D for data or S for a speed, and its length.
    pub async fn serial_line(self: &Arc<Self>, name: &str, io: impl AsyncRead + tokio::io::AsyncWrite + Send + 'static) -> Res<()> {
        if !self.devices.list.lock().unwrap().iter().any(|d| d.name == name && d.id.starts_with("serial:")) {
            return Err(format!("no serial port {name}").into());
        }
        let (out, mut rx) = mpsc::channel::<Vec<u8>>(64);
        self.devices.lines.lock().unwrap().insert(name.to_owned(), Serial { out, ends: HashMap::new() });
        let sync = || {
            let n = self.clone();
            async move { spawn_blocking(move || n.sync_devices()).await }
        };
        for (c, _, e) in sync().await? {
            eprintln!("{c}: {e}");
        }
        let (mut from, mut to) = tokio::io::split(io);
        let inward = async {
            let mut buf = vec![0; 4096];
            loop {
                let n = from.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let ends: Vec<_> = self.devices.lines.lock().unwrap().get(name).map(|s| s.ends.values().cloned().collect()).unwrap_or_default();
                for e in ends {
                    e.say(&buf[..n]).await;
                }
            }
        };
        let outward = async {
            while let Some(piece) = rx.recv().await {
                if to.write_all(&piece).await.is_err() {
                    return;
                }
            }
        };
        tokio::select! { () = inward => {}, () = outward => {} }
        self.devices.lines.lock().unwrap().remove(name);
        sync().await?;
        Ok(())
    }
}

impl Serial {
    /// This container's terminal, which is made when it asks for the first time.
    fn end_for(&mut self, container: &str) -> Res<PathBuf> {
        if let Some(e) = self.ends.get(container) {
            return Ok(e.path.clone());
        }
        let t = Arc::new(Terminal::open()?);
        let path = t.path.clone();
        self.ends.insert(container.to_owned(), t.clone());
        let out = self.out.clone();
        // Ends when nobody but this task has the terminal any more.
        tokio::runtime::Handle::current().spawn(async move {
            let (mut buf, mut speed) = (vec![0u8; 4096], 0);
            while Arc::strong_count(&t) > 1 && !out.is_closed() {
                let n = tokio::time::timeout(Duration::from_millis(200), t.read(&mut buf)).await;
                let now = t.speed();
                if now != speed && now != 0 {
                    speed = now;
                    let _ = out.send([&b"S\0\x04"[..], &now.to_be_bytes()].concat()).await;
                }
                if let Ok(Ok(n @ 1..)) = n
                    && out.send([&b"D"[..], &(n as u16).to_be_bytes(), &buf[..n]].concat()).await.is_err()
                {
                    return;
                }
            }
        });
        Ok(path)
    }
}

impl Terminal {
    fn open() -> Res<Terminal> {
        // SAFETY: plain calls; the descriptor is ours alone, every pointer is to a live local, and the name buffer has the size passed.
        unsafe {
            let ours = OwnedFd::from_raw_fd(at(ok(libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NONBLOCK)), "opening a terminal")?);
            let (mut number, unlock) = (0i32, 0i32);
            at(ok(libc::ioctl(ours.as_raw_fd(), libc::TIOCSPTLCK, &unlock)), "opening a terminal")?;
            at(ok(libc::ioctl(ours.as_raw_fd(), libc::TIOCGPTN, &mut number)), "opening a terminal")?;
            let path = PathBuf::from(format!("/dev/pts/{number}"));
            let theirs = at(std::os::unix::fs::OpenOptionsExt::custom_flags(std::fs::File::options().read(true).write(true), libc::O_NOCTTY).open(&path), path.display())?;
            // A serial port hands on what it gets: no echo, no lines, no translated ends of lines.
            let mut t: libc::termios = std::mem::zeroed();
            at(ok(libc::tcgetattr(theirs.as_raw_fd(), &mut t)), "setting up a terminal")?;
            libc::cfmakeraw(&mut t);
            libc::cfsetspeed(&mut t, libc::B9600);
            at(ok(libc::tcsetattr(theirs.as_raw_fd(), libc::TCSANOW, &t)), "setting up a terminal")?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
            Ok(Terminal { ours: tokio::io::unix::AsyncFd::register(ours)?, theirs, path })
        }
    }

    async fn read(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let mut ready = self.ours.readable().await?;
            // SAFETY: the buffer is valid for its whole length.
            if let Ok(r) = ready.try_io(|fd| ok(unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } as libc::c_long)) {
                return r.map(|n| n as usize);
            }
        }
    }

    /// What does not fit is lost, as with a real port that nobody reads.
    async fn say(&self, mut data: &[u8]) {
        while !data.is_empty() {
            // SAFETY: the data is valid for its whole length.
            match ok(unsafe { libc::write(self.ours.as_raw_fd(), data.as_ptr().cast(), data.len()) } as libc::c_long) {
                Ok(n @ 1..) => data = &data[n as usize..],
                _ => return,
            }
        }
    }

    /// The speed that the program in the container set, in bits per second.
    fn speed(&self) -> u32 {
        // SAFETY: the struct is live and of the size this call wants.
        let t = unsafe {
            let mut t: libc::termios2 = std::mem::zeroed();
            if libc::ioctl(self.theirs.as_raw_fd(), libc::TCGETS2, &mut t) < 0 {
                return 0;
            }
            t
        };
        t.c_ospeed
    }
}

/// Changes the files of a running container.
fn hand_over(main: &OwnedFd, have: &Gifts, want: &Gifts) -> Res<()> {
    let mounts = std::fs::read_to_string("/proc/self/mounts")?;
    // A drive that is still plugged in is not pulled away from under a program.
    let there = |g: &Gift| matches!(g, Gift::Place(from) if mounts.lines().any(|l| l.split(' ').nth(1).is_some_and(|at| Path::new(&at.replace("\\040", " ")) == from) && l.split(' ').next().is_some_and(|d| d.starts_with("/dev/") && Path::new(d).exists())));
    let gone: Vec<_> = have.iter().filter(|(p, g)| want.get(*p) != Some(g)).map(|(p, g)| (p, g, there(g))).collect();
    // Opened out here, where they can be seen.
    let mut new = vec![];
    for (path, g) in want.iter().filter(|(p, g)| have.get(*p) != Some(g)) {
        new.push((path, g, open_gift(path, g)?));
    }
    inside(Root::Process(main), || {
        for (path, ..) in gone.iter().filter(|g| g.2) {
            let p = text(path)?;
            // SAFETY: the path is NUL-terminated and outlives the call.
            match ok(unsafe { libc::umount2(p.as_ptr(), libc::UMOUNT_NOFOLLOW) }) {
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => return Err(format!("a program in it still uses {path}").into()),
                _ => {}
            }
        }
        for (path, g, _) in gone {
            let path = &real_path(path);
            unmount(path); // only device files made by hand are no mounts
            if let Gift::Place(_) = g {
                let _ = std::fs::remove_dir(path);
            }
            let _ = std::fs::remove_file(path);
        }
        for (path, g, tree) in &new {
            give(path, g, tree.as_ref()).map_err(|e| format!("{path}: {e}"))?;
        }
        Ok(())
    })
}

/// What has to be opened while this computer's own files are still visible. Without full root, nobody may make device files,
/// so the one of this computer is used.
pub(super) fn open_gift(path: &str, g: &Gift) -> Res<Option<OwnedFd>> {
    Ok(match g {
        Gift::Place(from) => Some(tree(from)?),
        Gift::File(from) => {
            let t = tree(from)?;
            restrict(t.as_raw_fd(), "", READ_ONLY | NO_DEVICES, libc::MS_PRIVATE, false)?;
            Some(t)
        }
        Gift::Node(major, minor) if rootless() => own_file(path, *major, *minor).map(|p| tree(&p)).transpose()?,
        Gift::Node(..) => None,
    })
}

/// This computer's own file for a device. In the container it can have another name, such as /dev/cr8/NAME.
fn own_file(path: &str, major: u32, minor: u32) -> Option<PathBuf> {
    let named = std::fs::read_to_string(format!("/sys/dev/char/{major}:{minor}/uevent")).ok();
    let named = named.as_deref().and_then(|u| u.lines().find_map(|l| l.strip_prefix("DEVNAME="))).map(|n| Path::new("/dev").join(n));
    let same = |p: &PathBuf| std::fs::metadata(p).is_ok_and(|m| m.file_type().is_char_device() && (libc::major(m.rdev()), libc::minor(m.rdev())) == (major, minor));
    [Some(path.into()), named].into_iter().flatten().find(same)
}

/// Puts one of them at its place. Runs inside the container's own root.
pub(super) fn give(path: &str, g: &Gift, tree: Option<&OwnedFd>) -> Res<()> {
    let path = &real_path(path);
    match (g, tree) {
        (Gift::Node(major, minor), None) => {
            if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_char_device() && (libc::major(m.rdev()), libc::minor(m.rdev())) == (*major, *minor)) {
                return Ok(()); // a privileged container has them all
            }
            if let Some(up) = path.parent() {
                std::fs::create_dir_all(up)?;
            }
            let _ = std::fs::remove_file(path);
            let p = text(path)?;
            // SAFETY: the path is NUL-terminated and outlives the call.
            ok(unsafe { libc::mknod(p.as_ptr(), libc::S_IFCHR | 0o666, libc::makedev(*major, *minor)) })?;
            // Its program may not be root, and only containers that were given the device have this file.
            Ok(std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?)
        }
        (_, Some(tree)) => {
            place_on(tree, &child::open_spot(path, child::is_folder(tree)?, false)?, path)
        }
        (Gift::Place(_) | Gift::File(_), None) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_file_of_a_device() {
        for path in ["/dev/full", "/dev/cr8/other", "/dev/null"] {
            assert_eq!(own_file(path, 1, 7), Some("/dev/full".into()), "{path}");
        }
        assert_eq!(own_file("/dev/full", 1, 4095), None);
    }

    #[test]
    fn finds_usb_devices() {
        let sys = std::env::temp_dir().join(format!("cr8-usb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sys);
        let put = |path: &str, text: &str| {
            let p = sys.join("devices/pci/usb1").join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        put("1-1/idVendor", "2341\n"); put("1-1/idProduct", "0043\n"); put("1-1/manufacturer", "Arduino\n"); put("1-1/product", "Uno\n"); put("1-1/serial", "A1 B2\n");
        put("1-1/uevent", "MAJOR=189\nMINOR=4\nDEVNAME=bus/usb/001/005\nDEVTYPE=usb_device\n");
        put("1-1/1-1:1.0/tty/ttyACM0/uevent", "MAJOR=166\nMINOR=0\nDEVNAME=ttyACM0\n");
        put("1-2/idVendor", "0781\n"); put("1-2/idProduct", "5567\n"); put("1-2/uevent", "MAJOR=189\nMINOR=5\nDEVNAME=bus/usb/001/006\n");
        put("1-2/1-2:1.0/host0/block/sda/uevent", "MAJOR=8\nMINOR=0\nDEVNAME=sda\nDEVTYPE=disk\n"); put("1-2/1-2:1.0/host0/block/sda/sda1/uevent", "MAJOR=8\nMINOR=1\nDEVNAME=sda1\nDEVTYPE=partition\n"); put("1-2/1-2:1.0/host0/block/sda/sda1/partition", "1\n");
        put("1-3/idVendor", "05e3\n"); put("1-3/idProduct", "0608\n"); put("1-3/bDeviceClass", "09\n");
        std::fs::create_dir_all(sys.join("bus/usb/devices")).unwrap();
        for d in ["1-1", "1-2", "1-3"] {
            std::os::unix::fs::symlink(sys.join("devices/pci/usb1").join(d), sys.join("bus/usb/devices").join(d)).unwrap();
        }
        let all = usb(&sys);
        std::fs::remove_dir_all(&sys).unwrap();
        assert_eq!(all.iter().map(|f| (f.id.as_str(), f.title.as_str(), f.kind.as_str())).collect::<Vec<_>>(), [("usb:2341:0043:A1B2", "Arduino Uno", "serial port"), ("usb:0781:5567@1-2", "USB device 0781:5567", "drive")]);
        assert_eq!(all[0].nodes, [("/dev/bus/usb/001/005".to_owned(), 189, 4), ("/dev/ttyACM0".to_owned(), 166, 0)]);
        assert_eq!((all[0].main_file().unwrap().0.as_str(), &all[1].drives), ("/dev/ttyACM0", &vec!["/dev/sda1".to_owned()]));
    }

    #[test]
    fn finds_graphics_cards() {
        let root = std::env::temp_dir().join(format!("cr8-gpu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let put = |path: &str, text: &str| {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), text).unwrap();
        };
        for (pci, vendor, device, n) in [("0000:03:00.0", "0x1002", "0x744c", 0), ("0000:01:00.0", "0x10de", "0x2684", 1)] {
            put(&format!("pci/{pci}/vendor"), vendor);
            put(&format!("pci/{pci}/device"), device);
            put(&format!("pci/{pci}/drm/card{n}/dev"), &format!("226:{n}\n"));
            put(&format!("pci/{pci}/drm/renderD{}/dev", 128 + n), &format!("226:{}\n", 128 + n));
            std::fs::create_dir_all(root.join(format!("sys/class/drm/card{n}-DP-1"))).unwrap();
            std::fs::create_dir_all(root.join(format!("sys/class/drm/card{n}"))).unwrap();
            std::os::unix::fs::symlink(root.join("pci").join(pci), root.join(format!("sys/class/drm/card{n}/device"))).unwrap();
        }
        put("usr/share/hwdata/pci.ids", "# list\n0e11  Compaq\n\t744c  Not this one\n1002  AMD\n\t744b  Other\n\t744c  Navi 31 [Radeon RX 7900 XTX]\n\t\t1002 0e3b  Sub\n");
        put("proc/driver/nvidia/gpus/0000:01:00.0/information", "Model: \t\t NVIDIA GeForce RTX 4090\nGPU UUID: \t GPU-abc\nDevice Minor: \t 0\n");
        put("usr/lib64/libcuda.so.570.1", "x");
        std::os::unix::fs::symlink("libcuda.so.570.1", root.join("usr/lib64/libcuda.so.1")).unwrap();
        put("usr/lib64/libnvidia-gpucomp.so.570.1", "x");
        let all = gpus(&root);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(all.iter().map(|g| (g.id.as_str(), g.title.as_str())).collect::<Vec<_>>(), [("gpu:0000:01:00.0", "NVIDIA GeForce RTX 4090"), ("gpu:0000:03:00.0", "AMD graphics: Navi 31 [Radeon RX 7900 XTX]")]);
        assert_eq!(all[1].nodes, [("/dev/dri/card0".to_owned(), 226, 0), ("/dev/dri/renderD128".to_owned(), 226, 128)]);
        assert_eq!((all[1].main_file().unwrap().2, all[0].nodes.len()), (128, 2));
        assert_eq!(all[0].files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["{lib}/libcuda.so.1", "{lib}/libnvidia-gpucomp.so.570.1"]);
        let ask = |r: Value| { let mut out = vec![]; pick(&all, &r, &mut out).map(|()| out.iter().map(|g| g.id[4..].to_owned()).collect::<Vec<_>>()) };
        assert_eq!(ask(json!({ "Count": -1 })).unwrap().len(), 2);
        assert_eq!(ask(json!({ "Count": 1 })).unwrap(), ["0000:01:00.0"]);
        assert_eq!(ask(json!({ "Count": 0, "DeviceIDs": ["1", "GPU-abc"] })).unwrap(), ["0000:03:00.0", "0000:01:00.0"]);
        assert!(ask(json!({ "Count": 3 })).is_err() && ask(json!({ "DeviceIDs": ["7"] })).is_err());
    }

    #[test]
    fn names() {
        assert_eq!((plain_name("Arduino Uno (R3)"), plain_name("///")), ("arduino-uno-r3".into(), "device".into()));
        assert!(good_name("a-1") && !good_name("../a") && !good_name("-a") && !good_name("a b"));
        assert_eq!(mounted_at("/dev/sdb1", "/dev/sda1 / ext4 rw 0 0\n/dev/sdb1 /run/media/me/MY\\040DISK vfat rw 0 0\n"), Some("/run/media/me/MY DISK".into()));
    }
}
