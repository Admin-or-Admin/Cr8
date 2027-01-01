//! Container networks: one bridge per network, address translation for the way out, and names for containers.
use super::{
    Api, Container, Fail, Meta, Native, bad, conflict, missing, netlink::{self, Netlink}, new_id, now, run::tool, save, stamp, strings, sys::{at, ok, setns}, with_buffer,
};
use crate::Res;
use hyper::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    task::Poll,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, Interest, ReadBuf},
    net::{TcpListener, TcpStream, UdpSocket, tcp::ReadHalf},
};

const CHAIN: &str = "CR8";
/// What containers want from this computer itself, and not from someone behind it.
const TO_US: &str = "CR8-IN";
/// One bit that nobody else is known to use, and a routing table of our own.
const MARK: &str = "0x2000000/0x2000000";
const TABLE: &str = "2375";
/// The address Docker uses for names as well, so nobody is surprised by it.
const NAMES: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 11);
pub const DEFAULT: &str = "bridge";

#[derive(Serialize, Deserialize, Clone)]
pub struct Net {
    pub id: String,
    pub name: String,
    first: Ipv4Addr,
    prefix: u8,
    pub gateway: Ipv4Addr,
    internal: bool,
    labels: Value,
    options: Value,
    created: i64,
}

impl Net {
    /// The name of its bridge on this computer. Linux allows 15 characters.
    fn bridge(&self) -> String {
        format!("cr8-{}", &self.id[..11])
    }
    fn subnet(&self) -> String {
        format!("{}/{}", self.first, self.prefix)
    }
    fn contains(&self, ip: Ipv4Addr) -> bool {
        overlap((self.first, self.prefix), (ip, 32))
    }
}

fn overlap(a: (Ipv4Addr, u8), b: (Ipv4Addr, u8)) -> bool {
    let shift = 32 - a.1.min(b.1) as u32;
    let top = |ip: Ipv4Addr| u32::from(ip).checked_shr(shift).unwrap_or(0);
    top(a.0) == top(b.0)
}

fn range(s: &str) -> Option<(Ipv4Addr, u8)> {
    let (ip, prefix) = s.split_once('/').unwrap_or((s, "32"));
    let prefix = prefix.parse().ok().filter(|p| *p <= 32)?;
    let mask = u32::MAX.checked_shl(32 - prefix as u32).unwrap_or(0);
    Some((Ipv4Addr::from(u32::from(ip.parse::<Ipv4Addr>().ok()?) & mask), prefix))
}

/// The ranges in what `ip route` says. A VPN that takes all traffic adds 0.0.0.0/1 and 128.0.0.0/1. Those are ways out like
/// the default route, and no network of their own: counted as one, they would leave no address for any container.
fn routed(text: &str) -> Vec<(Ipv4Addr, u8)> {
    text.lines().filter_map(|l| l.split_whitespace().find(|w| w.contains('.') && !w.starts_with("127.")).and_then(range)).filter(|r| r.1 >= 8).collect()
}

pub struct Nets {
    file: PathBuf,
    pub list: Mutex<Vec<Net>>,
    /// (network id, address) to container id.
    leases: Mutex<HashMap<(String, Ipv4Addr), String>>,
    /// Networks whose bridge exists.
    up: Mutex<HashSet<String>>,
    /// Whether answers to a visitor's own address find their way back to us, see `real_visitors`.
    real: AtomicBool,
}

/// The network side of a container that is being started.
pub struct Address {
    /// Where published ports lead to. Empty without a network.
    pub ip: String,
    pub space: Arc<OwnedFd>,
    pub nets: Map<String, Value>,
    /// Whether answers to anyone come back through this computer, because the container has a way out here.
    pub answers: bool,
    names: Option<Names>,
}
type Names = (std::net::UdpSocket, std::net::TcpListener);

impl Nets {
    /// No networks, and nothing on this computer is touched.
    #[cfg(test)]
    pub fn none() -> Nets {
        Nets { file: PathBuf::new(), list: Default::default(), leases: Default::default(), up: Default::default(), real: Default::default() }
    }

    pub fn open(root: &Path) -> Res<Nets> {
        let file = root.join("networks.json");
        let list = match std::fs::read(&file) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("networks.json is damaged: {e}"))?,
            Err(_) => vec![],
        };
        let n = Nets { file, list: Mutex::new(list), leases: Default::default(), up: Default::default(), real: Default::default() };
        // A machine on a Mac that has just started has nothing to remove. It does after a crash of the engine alone.
        let first = crate::guest::is_guest() && std::fs::OpenOptions::new().write(true).create_new(true).open("/run/cr8-started").is_ok();
        if !first {
            n.clear();
        }
        if n.named(DEFAULT).is_none() {
            n.make(&json!({ "Name": DEFAULT })).map_err(|e| e.1)?;
        }
        Ok(n)
    }

    /// Removes our bridges and firewall rules, also those a crash left behind.
    pub fn clear(&self) {
        self.up.lock().unwrap().clear();
        let bridges = std::process::Command::new("ip").args(["-br", "link", "show", "type", "bridge"]).output();
        for link in bridges.iter().flat_map(|o| std::str::from_utf8(&o.stdout).unwrap_or("").lines()).filter_map(|l| l.split_whitespace().next()) {
            if link.len() == 15 && link.starts_with("cr8-") {
                let _ = tool("ip", &["link", "del", link], "", None);
            }
        }
        while tool("ip", &["rule", "del", "fwmark", MARK, "lookup", TABLE], "", None).is_ok() {}
        let _ = tool("ip", &["route", "flush", "table", TABLE], "", None);
        self.real.store(false, Relaxed);
        for (table, hook, chain) in [("filter", "FORWARD", CHAIN), ("filter", "INPUT", TO_US), ("nat", "POSTROUTING", CHAIN), ("mangle", "PREROUTING", CHAIN)] {
            for args in [&["-D", hook, "-j", chain][..], &["-F", chain], &["-X", chain]] {
                let _ = tool("iptables", &[&["-w", "-t", table], args].concat(), "", None);
            }
        }
    }

    fn named(&self, key: &str) -> Option<Net> {
        let list = self.list.lock().unwrap();
        list.iter().find(|n| n.name == key || n.id == key).or_else(|| list.iter().find(|n| key.len() >= 4 && n.id.starts_with(key))).cloned()
    }

    pub fn find(&self, key: &str) -> Api<Net> {
        let key = if ["", "default", "nat"].contains(&key) { DEFAULT } else { key };
        self.named(key).ok_or_else(|| missing(format!("network {key} not found")))
    }

    fn make(&self, body: &Value) -> Api<Net> {
        let name = body["Name"].as_str().unwrap_or("");
        if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) || !name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)) || ["host", "none", "default"].contains(&name) {
            return Err(bad(format!("{name:?} is not a valid network name")));
        }
        if self.list.lock().unwrap().iter().any(|n| n.name == name) {
            return Err(conflict(format!("network with name {name} already exists")));
        }
        if let Some(d) = body["Driver"].as_str().filter(|d| !["", "default", "bridge"].contains(d)) {
            return Err(bad(format!("networks of type {d} are not supported yet, only bridge")));
        }
        if body["EnableIPv6"] == true {
            return Err(bad("IPv6 networks are not supported yet"));
        }
        let taken = self.taken();
        let clash = |r: (Ipv4Addr, u8)| taken.iter().any(|t| overlap(*t, r));
        let ipam = &body["IPAM"]["Config"][0];
        let (first, prefix) = match ipam["Subnet"].as_str().filter(|s| !s.is_empty()) {
            Some(s) => {
                let r = range(s).filter(|r| (8..=30).contains(&r.1)).ok_or_else(|| bad(format!("invalid subnet {s}: it needs the form 10.5.0.0/16")))?;
                if clash(r) {
                    return Err(Fail(StatusCode::FORBIDDEN, format!("the subnet {s} overlaps with another network of this computer")));
                }
                r
            }
            None => {
                let choices = (0..=255).map(|n| [10, 210, n]).chain((0..=255).map(|n| [172, 31, n])).chain((0..=255).map(|n| [192, 168, n]));
                choices.map(|[a, b, c]| (Ipv4Addr::new(a, b, c, 0), 24)).find(|r| !clash(*r)).ok_or_else(|| conflict("every private address range is in use already"))?
            }
        };
        let gateway = match ipam["Gateway"].as_str().filter(|g| !g.is_empty()) {
            Some(g) => g.parse().ok().filter(|g| overlap((first, prefix), (*g, 32))).ok_or_else(|| bad(format!("the gateway {g} is not inside the subnet")))?,
            None => Ipv4Addr::from(u32::from(first) + 1),
        };
        let or_empty = |v: &Value| if v.is_object() { v.clone() } else { json!({}) };
        let net = Net { id: new_id()?, name: name.into(), first, prefix, gateway, internal: body["Internal"] == true, labels: or_empty(&body["Labels"]), options: or_empty(&body["Options"]), created: now() };
        self.list.lock().unwrap().push(net.clone());
        self.store()?;
        Ok(net)
    }

    fn store(&self) -> Res<()> {
        save(&self.file, &*self.list.lock().unwrap())
    }

    /// Address ranges this computer already uses, for itself, its VPN or other container tools.
    fn taken(&self) -> Vec<(Ipv4Addr, u8)> {
        let out = std::process::Command::new("ip").args(["-4", "route", "show", "table", "all"]).output();
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        routed(&text).into_iter().chain(self.list.lock().unwrap().iter().map(|n| (n.first, n.prefix))).collect()
    }

    fn remove(&self, net: &Net) -> Res<()> {
        self.list.lock().unwrap().retain(|n| n.id != net.id);
        self.store()?;
        if self.up.lock().unwrap().remove(&net.id) {
            let _ = tool("ip", &["link", "del", &net.bridge()], "", None);
            self.rules()?;
        }
        Ok(())
    }

    /// Creates the network's bridge when its first container starts.
    fn raise(&self, net: &Net) -> Res<()> {
        let mut up = self.up.lock().unwrap();
        if up.contains(&net.id) {
            return Ok(());
        }
        let b = net.bridge();
        let link = Netlink::open()?;
        let _ = link.delete(&b);
        let [w, x, y, z] = net.gateway.octets();
        at(link.bridge(&b, [2, 0xbd, w, x, y, z]), "creating the network's bridge")?;
        // Linux gives every bridge an IPv6 address by itself. Published ports listen there too, and our rules are only for IPv4.
        let six = format!("/proc/sys/net/ipv6/conf/{b}/disable_ipv6");
        if net.internal && Path::new(&six).exists() {
            at(std::fs::write(six, "1"), "closing the internal network")?;
        }
        at(link.address(netlink::index(&b)?, net.gateway, net.prefix), "giving the bridge its address")?;
        up.insert(net.id.clone());
        drop(up);
        self.rules()
    }

    /// Writes all firewall rules at once: containers of one network see each other and the outside, networks do not see each other.
    /// From an internal network nothing gets out, and also not to this computer, where the published ports of all others are.
    fn rules(&self) -> Res<()> {
        let up = self.up.lock().unwrap(); // held until the end, so that two changes do not mix
        let nets: Vec<Net> = self.list.lock().unwrap().iter().filter(|n| up.contains(&n.id)).cloned().collect();
        let mut t = format!("*filter\n:{CHAIN} - [0:0]\n:{TO_US} - [0:0]\n");
        for b in nets.iter().map(Net::bridge) {
            t += &format!("-A {CHAIN} -i {b} -o {b} -j ACCEPT\n");
        }
        t += &format!("-A {CHAIN} -i cr8-+ -o cr8-+ -j DROP\n");
        for b in nets.iter().filter(|n| n.internal).map(Net::bridge) {
            t += &format!("-A {CHAIN} -i {b} -j DROP\n-A {CHAIN} -o {b} -j DROP\n");
            // Answers may pass: the container's own published ports are called from here.
            t += &format!("-A {TO_US} -i {b} -m conntrack ! --ctstate RELATED,ESTABLISHED -j DROP\n");
        }
        t += &format!("-A {CHAIN} -i cr8-+ -j ACCEPT\n-A {CHAIN} -o cr8-+ -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT\n-A {CHAIN} -o cr8-+ -j DROP\nCOMMIT\n");
        t += &format!("*nat\n:{CHAIN} - [0:0]\n");
        for n in nets.iter().filter(|n| !n.internal) {
            t += &format!("-A {CHAIN} -s {} ! -o {} -j MASQUERADE\n", n.subnet(), n.bridge());
        }
        t += "COMMIT\n";
        tool("iptables-restore", &["-w", "--noflush"], &t, None)?;
        let hook = |table, hook, chain| match tool("iptables", &["-w", "-t", table, "-C", hook, "-j", chain], "", None) {
            Ok(()) => Ok(()),
            Err(_) => tool("iptables", &["-w", "-t", table, "-I", hook, "-j", chain], "", None),
        };
        hook("filter", "FORWARD", CHAIN)?;
        hook("filter", "INPUT", TO_US)?;
        hook("nat", "POSTROUTING", CHAIN)?;
        if !self.real.load(Relaxed) {
            match self.real_visitors().and_then(|()| hook("mangle", "PREROUTING", CHAIN)) {
                Ok(()) => self.real.store(true, Relaxed),
                Err(e) => eprintln!("containers see the gateway's address instead of their visitors': {e}"),
            }
        }
        let forward = "/proc/sys/net/ipv4/ip_forward";
        if std::fs::read_to_string(forward)?.trim() == "0" {
            // Containers need forwarding. The policy keeps this computer from becoming a router for everyone else.
            tool("iptables", &["-w", "-P", "FORWARD", "DROP"], "", None)?;
            std::fs::write(forward, "1")?;
        }
        Ok(())
    }

    /// A published port is served by us, but the container should see who is really calling. So we call it with the
    /// visitor's address, and these rules keep its answers here instead of sending them out to the visitor.
    fn real_visitors(&self) -> Res<()> {
        let line = |p: &str| format!("-A {CHAIN} -i cr8-+ -p {p} -m socket --transparent -j MARK --set-xmark {MARK}\n");
        tool("iptables-restore", &["-w", "--noflush"], &format!("*mangle\n:{CHAIN} - [0:0]\n{}{}COMMIT\n", line("tcp"), line("udp")), None)?;
        tool("ip", &["route", "replace", "local", "0.0.0.0/0", "dev", "lo", "table", TABLE], "", None)?;
        tool("ip", &["rule", "add", "fwmark", MARK, "lookup", TABLE], "", None)
    }

    /// The address to show a container for this visitor. None: ours, because an answer to theirs would not pass here.
    fn shown(&self, visitor: SocketAddr) -> Option<Ipv4Addr> {
        let IpAddr::V4(ip) = visitor.ip().to_canonical() else { return None };
        let near = ip.is_loopback() || ip.is_unspecified() || self.list.lock().unwrap().iter().any(|n| n.contains(ip));
        (!near && self.real.load(Relaxed)).then_some(ip)
    }

    fn lease(&self, net: &Net, container: &str, wanted: Option<Ipv4Addr>) -> Res<Ipv4Addr> {
        let mut leases = self.leases.lock().unwrap();
        let free = |ip: &Ipv4Addr| *ip != net.gateway && leases.get(&(net.id.clone(), *ip)).is_none_or(|c| c == container);
        let ip = match wanted {
            Some(ip) if !net.contains(ip) => return Err(format!("the address {ip} is not inside the network {}", net.name).into()),
            Some(ip) => Some(ip).filter(free).ok_or(format!("the address {ip} is already in use"))?,
            None => {
                let last = u32::from(net.first) | (u32::MAX >> net.prefix);
                (u32::from(net.first) + 1..last).map(Ipv4Addr::from).find(free).ok_or(format!("the network {} has no free address", net.name))?
            }
        };
        leases.insert((net.id.clone(), ip), container.into());
        Ok(ip)
    }

    /// Our end of a container's cable to a network.
    fn cable(net: &Net, container: &str) -> String {
        format!("c8v{}{}", &container[..6], &net.id[..6])
    }

    /// Plugs a container into a network and returns its endpoint in Docker's form.
    /// `inside` leads into the container's own network, where this is card number `n`.
    #[allow(clippy::too_many_arguments)]
    fn plug(&self, net: &Net, container: &str, space: &OwnedFd, inside: &Netlink, n: usize, wanted: &Value, way_out: bool) -> Res<Value> {
        self.raise(net)?;
        let fixed = wanted["IPAMConfig"]["IPv4Address"].as_str().filter(|s| !s.is_empty()).map(str::parse).transpose()?;
        let ip = self.lease(net, container, fixed)?;
        let [a, b, c, d] = ip.octets();
        // Made from the address, so other containers never remember a wrong one.
        let own = [2, 0x42, a, b, c, d];
        let mac = wanted["MacAddress"].as_str().and_then(netlink::mac).unwrap_or(own);
        let (link, cable, name) = (Netlink::open()?, Self::cable(net, container), format!("eth{n}"));
        let _ = link.delete(&cable);
        at(link.cable(&cable, &net.bridge(), space.as_raw_fd(), &name, mac), "connecting the container to its network")?;
        let number = in_space(space, || Ok(netlink::index(&name)?))?;
        at(inside.address(number, ip, net.prefix), "giving the container its address")?;
        at(inside.up(number), "switching on the container's network")?;
        if way_out && !net.internal {
            at(inside.way_out(net.gateway), "giving the container its way out")?;
        }
        let mac = mac.map(|b| format!("{b:02x}")).join(":");
        let mut end = wanted.as_object().cloned().unwrap_or_default();
        for (k, v) in [("NetworkID", json!(net.id)), ("IPAddress", json!(ip)), ("IPPrefixLen", json!(net.prefix)), ("Gateway", json!(if net.internal { String::new() } else { net.gateway.to_string() })), ("MacAddress", json!(mac)), ("Interface", json!(name))] {
            end.insert(k.into(), v);
        }
        Ok(end.into())
    }

    /// Gives back a container's addresses. Its cables would vanish with it, but only after a while.
    pub fn leave(&self, container: &str, only: Option<&Net>) {
        let mut mine = vec![];
        let mine_too = |k: &(String, Ipv4Addr), c: &String| c == container && only.is_none_or(|n| n.id == k.0);
        self.leases.lock().unwrap().iter().filter(|(k, c)| mine_too(k, c)).for_each(|(k, _)| mine.push(k.clone()));
        let nets = self.list.lock().unwrap().clone();
        for n in nets.iter().filter(|n| mine.iter().any(|m| m.0 == n.id)) {
            let _ = Netlink::open().and_then(|l| l.delete(&Self::cable(n, container)));
        }
        self.leases.lock().unwrap().retain(|k, _| !mine.contains(k));
    }
}

/// The first number no network card of this thread's network has yet.
fn free_card() -> usize {
    (0..).find(|n| netlink::index(&format!("eth{n}")).is_err()).unwrap_or(0)
}

/// Runs something inside another network. Only the thread made here goes there.
pub fn in_space<T: Send>(space: &OwnedFd, f: impl FnOnce() -> Res<T> + Send) -> Res<T> {
    std::thread::scope(|s| {
        s.spawn(|| {
            setns(space.as_raw_fd(), libc::CLONE_NEWNET)?;
            f()
        })
        .join()
    })
    .map_err(|_| "a worker ended unexpectedly")?
}

/// A new, empty network. It exists for as long as this file is open or a process is in it.
fn new_space(names: bool) -> Res<(OwnedFd, Netlink, Option<Names>)> {
    std::thread::spawn(move || {
        // SAFETY: plain call; it only moves this thread, which ends right away.
        ok(unsafe { libc::unshare(libc::CLONE_NEWNET) })?;
        let space = OwnedFd::from(std::fs::File::open("/proc/thread-self/ns/net")?);
        let link = Netlink::open()?;
        link.up(1)?;
        let names = if names { Some(name_sockets(&space)?) } else { None };
        Ok((space, link, names))
    })
    .join()
    .map_err(|_| "a worker ended unexpectedly")?
}

/// This computer's own DNS servers and search domains, read fresh because laptops move between networks.
fn resolvers() -> (Vec<IpAddr>, String) {
    let text = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    let words = |key: &str| text.lines().filter_map(|l| l.trim().strip_prefix(key)?.strip_prefix([' ', '\t'])).map(|r| r.trim().to_owned()).collect::<Vec<_>>();
    let mut servers: Vec<IpAddr> = words("nameserver").iter().filter_map(|s| s.parse().ok()).collect();
    if servers.is_empty() {
        servers.push([1, 1, 1, 1].into());
    }
    (servers, words("search").pop().or_else(|| words("domain").pop()).unwrap_or_default())
}

/// Who may be asked about names that are not containers. We ask in place of the container, so one without a way out must not
/// get answers from outside: what it asks for could carry its data there. It only gets servers in its own networks.
fn servers(nets: &[Net], own: Vec<IpAddr>, ours: impl FnOnce() -> Vec<IpAddr>) -> Vec<IpAddr> {
    if nets.iter().any(|n| !n.internal) {
        return if own.is_empty() { ours() } else { own };
    }
    own.into_iter().filter(|s| matches!(s, IpAddr::V4(ip) if nets.iter().any(|n| n.contains(*ip) && n.gateway != *ip))).collect()
}

impl Native {
    /// Prepares a container's network. None: it uses this computer's own.
    pub(super) fn join(&self, c: &Container, m: &Meta) -> Res<Option<Address>> {
        let mode = m.host["NetworkMode"].as_str().unwrap_or("");
        if mode != "none" {
            crate::guest::network_ready();
        }
        if mode == "host" {
            return Ok(None);
        }
        if let Some(other) = mode.strip_prefix("container:") {
            let other = self.find(other).map_err(|e| e.1)?;
            let space = other.run.lock().unwrap().as_ref().map(|r| r.system.network());
            let space = space.ok_or(format!("cannot join the network of container {}: it is not running", other.meta().name))?;
            return Ok(space.map(|space| Address { ip: String::new(), space, nets: Map::new(), answers: false, names: None }));
        }
        let (space, link, names) = new_space(!m.nets.is_empty())?;
        let space = Arc::new(space);
        let (mut nets, mut ip) = (Map::new(), String::new());
        for (n, (name, wanted)) in m.nets.iter().enumerate() {
            let net = self.nets.find(name).map_err(|e| e.1)?;
            let end = self.nets.plug(&net, &c.id, &space, &link, n, wanted, nets.values().all(|e: &Value| e["Gateway"] == ""))?;
            if ip.is_empty() || !net.internal && nets.values().all(|e: &Value| e["Gateway"] == "") {
                ip = end["IPAddress"].as_str().unwrap_or("").into();
            }
            nets.insert(net.name, end);
        }
        let answers = nets.values().any(|e: &Value| e["Gateway"] != "");
        Ok(Some(Address { ip, space, nets, answers, names }))
    }

    /// The three small files about names that every container gets.
    pub(super) fn name_files(&self, c: &Container, m: &Meta, address: Option<&Address>, hostname: &str) -> Res<Vec<(PathBuf, &'static str)>> {
        const PLACES: [(&str, &str); 3] = [("hosts", "/etc/hosts"), ("hostname", "/etc/hostname"), ("resolv.conf", "/etc/resolv.conf")];
        if let Some(other) = m.host["NetworkMode"].as_str().and_then(|n| n.strip_prefix("container:")) {
            let dir = self.find(other).map_err(|e| e.1)?.dir.clone();
            return Ok(PLACES.map(|(file, to)| (dir.join(file), to)).into());
        }
        let mut hosts = String::from("127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\nff02::1\tip6-allnodes\nff02::2\tip6-allrouters\n");
        // How a container reaches this computer. Empty: it cannot.
        let gateway = address.map_or("127.0.0.1", |a| a.nets.values().filter_map(|e| e["Gateway"].as_str()).find(|g| !g.is_empty()).unwrap_or(""));
        // Inside the machine on a Mac, "this computer" means the Mac.
        let mac = if crate::guest::is_guest() { std::fs::read_to_string("/run/mac-address").unwrap_or_default().trim().to_owned() } else { String::new() };
        let mut extra = strings(&m.host["ExtraHosts"]);
        if !extra.iter().any(|h| h.starts_with("host.docker.internal")) {
            extra.push("host.docker.internal:host-gateway".into());
        }
        for h in extra {
            if let Some((name, ip)) = h.split_once([':', '=']) {
                let ip = if ip == "host-gateway" { crate::first(if gateway.is_empty() { "" } else { &mac }, gateway) } else { ip.trim_matches(['[', ']']) };
                if !ip.is_empty() {
                    hosts += &format!("{ip}\t{name}\n");
                }
            }
        }
        match address {
            Some(a) => a.nets.values().filter_map(|e| e["IPAddress"].as_str()).for_each(|ip| hosts += &format!("{ip}\t{hostname}\n")),
            None => hosts += &format!("127.0.1.1\t{hostname}\n"),
        }
        let search = strings(&m.host["DnsSearch"]).join(" ");
        let options = strings(&m.host["DnsOptions"]).join(" ");
        let resolv = match address {
            Some(a) if a.names.is_some() => {
                let line = |key: &str, v: &str| if v.is_empty() { String::new() } else { format!("{key} {v}\n") };
                format!("nameserver {NAMES}\n{}{}", line("search", crate::first(&search, &resolvers().1)), line("options", crate::first(&options, "ndots:0")))
            }
            _ => std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default(),
        };
        let mut out = vec![];
        for ((file, to), text) in PLACES.into_iter().zip([hosts, format!("{hostname}\n"), resolv]) {
            let path = c.dir.join(file);
            std::fs::write(&path, text)?;
            out.push((path, to));
        }
        Ok(out)
    }

    /// Answers the container's questions about names until the task is ended.
    pub(super) fn answer_names(self: &Arc<Self>, c: &Arc<Container>, address: &mut Address) -> Res<Vec<tokio::task::AbortHandle>> {
        let Some((udp, tcp)) = address.names.take() else { return Ok(vec![]) };
        let (udp, tcp) = (Arc::new(UdpSocket::from_std(udp)?), TcpListener::from_std(tcp)?);
        let (n, id) = (self.clone(), c.clone());
        let packets = tokio::spawn(async move {
            let (mut open, mut buf) = (tokio::task::JoinSet::new(), [0; 1500]); // a question is never longer
            loop {
                tokio::select! {
                    r = udp.recv_from(&mut buf) => {
                        let Ok((len, from)) = r else { continue };
                        let (n, c, udp, question) = (n.clone(), id.clone(), udp.clone(), buf[..len].to_vec());
                        // A container that asks endlessly only slows itself down.
                        while open.len() >= 256 {
                            open.join_next().await;
                        }
                        open.spawn(async move {
                            if let Some(a) = n.resolve(&c, question, false).await {
                                let _ = udp.send_to(&a, from).await;
                            }
                        });
                    }
                    Some(_) = open.join_next() => {}
                }
            }
        });
        let (n, c) = (self.clone(), c.clone());
        let streams = tokio::spawn(async move {
            let mut open = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    r = tcp.accept() => {
                        let Ok((mut s, _)) = r else { tokio::time::sleep(Duration::from_millis(100)).await; continue };
                        let (n, c) = (n.clone(), c.clone());
                        open.spawn(tokio::time::timeout(Duration::from_secs(30), async move {
                            while let Ok(len) = s.read_u16().await {
                                let mut q = vec![0; len as usize];
                                if s.read_exact(&mut q).await.is_err() { return }
                                let Some(a) = n.resolve(&c, q, true).await else { return };
                                if s.write_all(&[&(a.len() as u16).to_be_bytes()[..], &a].concat()).await.is_err() { return }
                            }
                        }));
                    }
                    Some(_) = open.join_next() => {}
                }
            }
        });
        Ok(vec![packets.abort_handle(), streams.abort_handle()])
    }

    async fn resolve(&self, c: &Container, question: Vec<u8>, stream: bool) -> Option<Vec<u8>> {
        let (name, kind, end) = question_of(&question)?;
        if let Some(found) = self.addresses(c, &name) {
            return Some(answer(&question[..end], if kind == 1 { &found } else { &[] }));
        }
        let m = c.meta();
        let own = strings(&m.host["Dns"]).iter().filter_map(|s| s.parse().ok()).collect();
        let nets: Vec<Net> = m.nets.keys().filter_map(|n| self.nets.find(n).ok()).collect();
        for s in servers(&nets, own, || resolvers().0) {
            if let Ok(Some(a)) = tokio::time::timeout(Duration::from_secs(4), ask_both(SocketAddr::new(s, 53), &question, stream)).await {
                // More than fits into a packet for sure: "ask again over TCP".
                if !stream && a.len() > 512 && a.len() > room(&question, end) {
                    let mut short = answer(&question[..end], &[]);
                    short[2] |= 2;
                    return Some(short);
                }
                return Some(a);
            }
        }
        // "Server failure", so that programs do not have to wait for their own time limit.
        let mut a = answer(&question[..end], &[]);
        a[3] |= 2;
        Some(a)
    }

    /// Containers with this name on a network they share with `c`. The default network has no names, as with Docker.
    fn addresses(&self, c: &Container, name: &str) -> Option<Vec<Ipv4Addr>> {
        let mine: HashSet<String> = c.meta().nets.keys().filter(|n| *n != DEFAULT).cloned().collect();
        let mut out = vec![];
        for o in self.list().iter().filter(|o| o.running()) {
            let m = o.meta();
            for (net, end) in m.nets.iter().filter(|(n, _)| mine.contains(*n)) {
                let plain = name.strip_suffix(&format!(".{}", net.to_lowercase())).unwrap_or(name);
                let is = |n: &str| n.eq_ignore_ascii_case(plain);
                if (is(&m.name) || is(&o.id[..12]) || strings(&end["Aliases"]).iter().any(|a| is(a)))
                    && let Some(ip) = end["IPAddress"].as_str().and_then(|i| i.parse().ok())
                {
                    out.push(ip);
                }
            }
        }
        // Several copies of a service take turns.
        let turn = now() as usize / 1000 % out.len().max(1);
        out.rotate_left(turn);
        Some(out).filter(|o| !o.is_empty())
    }

    // ---- The API's side ----

    /// Which networks a new container joins: the main one first, then any others named with it.
    pub(super) fn wanted_networks(&self, body: &Value) -> Api<Map<String, Value>> {
        let mode = body["HostConfig"]["NetworkMode"].as_str().unwrap_or("");
        let mut out = Map::new();
        if let Some(other) = mode.strip_prefix("container:") {
            self.find(other)?;
        }
        if mode == "host" || mode == "none" || mode.starts_with("container:") {
            return Ok(out);
        }
        let asked = body["NetworkingConfig"]["EndpointsConfig"].as_object();
        let main = self.nets.find(mode)?;
        out.insert(main.name.clone(), Value::Null);
        for (key, v) in asked.into_iter().flatten() {
            out.insert(self.nets.find(key)?.name, v.clone());
        }
        for (name, end) in &mut out {
            *end = endpoint(&self.nets.find(name)?, end);
        }
        Ok(out)
    }

    pub(super) fn network_users(&self, name: &str) -> Vec<(String, Arc<Meta>)> {
        self.list().iter().map(|c| (c.id.clone(), c.meta())).filter(|(_, m)| m.nets.contains_key(name)).collect()
    }

    pub(super) fn network_list(&self) -> Vec<Value> {
        let nets = self.nets.list.lock().unwrap().clone();
        nets.iter().map(|n| self.network_details(n)).chain([special("host"), special("none")]).collect()
    }

    pub(super) fn network_named(&self, key: &str) -> Api<Value> {
        if key == "host" || key == "none" { Ok(special(key)) } else { Ok(self.network_details(&self.nets.find(key)?)) }
    }

    fn network_details(&self, n: &Net) -> Value {
        let members: Map<String, Value> = self.network_users(&n.name).into_iter().filter(|(_, m)| m.running).map(|(id, m)| (id, json!({ "Name": m.name, "EndpointID": "", "MacAddress": m.nets[&n.name]["MacAddress"], "IPv4Address": format!("{}/{}", m.nets[&n.name]["IPAddress"].as_str().unwrap_or(""), n.prefix), "IPv6Address": "" }))).collect();
        json!({ "Name": n.name, "Id": n.id, "Driver": "bridge", "Scope": "local", "Created": stamp(n.created), "EnableIPv4": true, "EnableIPv6": false, "Internal": n.internal, "Attachable": false, "Ingress": false, "IPAM": { "Driver": "default", "Options": {}, "Config": [{ "Subnet": n.subnet(), "Gateway": n.gateway }] }, "Containers": members, "Options": n.options, "Labels": n.labels })
    }

    pub(super) fn network_create(&self, body: &Value) -> Api<Value> {
        let net = self.nets.make(body)?;
        self.event("network", "create", &net.id, json!({ "name": net.name, "type": "bridge" }));
        Ok(json!({ "Id": net.id, "Warning": "" }))
    }

    pub(super) fn network_remove(&self, key: &str) -> Api<()> {
        let net = self.nets.find(key)?;
        if net.name == DEFAULT {
            return Err(Fail(StatusCode::FORBIDDEN, format!("{DEFAULT} is a pre-defined network and cannot be removed")));
        }
        // Stopped containers may keep a network's name, running ones are in the way.
        if let Some((_, m)) = self.network_users(&net.name).iter().find(|(_, m)| m.running) {
            return Err(Fail(StatusCode::FORBIDDEN, format!("error while removing network: network {} has active endpoints (name:\"{}\")", net.name, m.name)));
        }
        self.nets.remove(&net)?;
        self.event("network", "destroy", &net.id, json!({ "name": net.name, "type": "bridge" }));
        Ok(())
    }

    /// Removes networks no container uses.
    pub(super) fn network_prune(&self, wanted: impl Fn(&Value, i64) -> bool) -> Vec<String> {
        let nets = self.nets.list.lock().unwrap().clone();
        nets.iter().filter(|n| n.name != DEFAULT && wanted(&n.labels, n.created) && self.network_users(&n.name).is_empty() && self.network_remove(&n.id).is_ok()).map(|n| n.name.clone()).collect()
    }

    pub(super) fn network_connect(&self, key: &str, c: &Container, wanted: &Value) -> Api<()> {
        let (net, m) = (self.nets.find(key)?, c.meta());
        if m.nets.contains_key(&net.name) {
            return Err(Fail(StatusCode::FORBIDDEN, format!("endpoint with name {} already exists in network {}", m.name, net.name)));
        }
        let mode = m.host["NetworkMode"].as_str().unwrap_or("");
        if mode == "host" || mode.starts_with("container:") {
            return Err(bad(format!("container {} shares another network, so it cannot join one", m.name)));
        }
        let mut end = endpoint(&net, wanted);
        let space = c.run.lock().unwrap().as_ref().and_then(|r| r.system.network());
        if let Some(space) = space {
            let first = m.nets.values().all(|e| e["Gateway"].as_str().unwrap_or("").is_empty());
            end = self.nets.plug(&net, &c.id, &space, &netlink::open_in(&space)?, in_space(&space, || Ok(free_card()))?, &end, first)?;
        }
        c.change(|m| drop(m.nets.insert(net.name.clone(), end)));
        self.event("network", "connect", &net.id, json!({ "name": net.name, "container": c.id, "type": "bridge" }));
        Ok(())
    }

    /// The TCP connections between containers: who opened it, its address, to whom, the port there, and the bytes sent and received.
    pub(super) fn traffic(&self) -> Res<Vec<Value>> {
        let owners: HashMap<Ipv4Addr, String> = self.nets.leases.lock().unwrap().iter().map(|((_, ip), c)| (*ip, c.clone())).collect();
        let mut out = vec![];
        for id in owners.values().collect::<HashSet<_>>() {
            let Some(space) = self.find(id).ok().and_then(|c| c.run.lock().unwrap().as_ref().and_then(|r| r.system.network())) else { continue };
            let all = in_space(&space, || Ok(netlink::tcp()?))?;
            let served: HashSet<u16> = all.iter().filter(|t| t.listens).map(|t| t.here.1).collect();
            for t in all.iter().filter(|t| !t.listens) {
                // Some stop listening once someone is there. The end that opened it has one of the high ports Linux gives out.
                let serves = served.contains(&t.here.1) || t.here.1 < 32768 && t.there.1 >= 32768;
                // Both ends know an open connection, so the one that opened it tells. Only the end that closed it remembers it.
                if serves && t.bytes.is_some() {
                    continue;
                }
                let (from, to) = if serves { (t.there, t.here) } else { (t.here, t.there) };
                if let (Some(a), Some(b)) = (owners.get(&from.0), owners.get(&to.0))
                    && a != b
                {
                    let (sent, received) = t.bytes.unwrap_or_default();
                    out.push(json!([a, format!("{}:{}", from.0, from.1), b, to.1, sent, received]));
                }
            }
        }
        Ok(out)
    }

    pub(super) fn network_disconnect(&self, key: &str, c: &Container) -> Api<()> {
        let net = self.nets.find(key)?;
        if !c.meta().nets.contains_key(&net.name) {
            return Err(Fail(StatusCode::FORBIDDEN, format!("container {} is not connected to network {}", c.meta().name, net.name)));
        }
        self.nets.leave(&c.id, Some(&net));
        c.change(|m| drop(m.nets.remove(&net.name)));
        self.event("network", "disconnect", &net.id, json!({ "name": net.name, "container": c.id, "type": "bridge" }));
        Ok(())
    }
}

/// An endpoint before the container runs: what was asked for, and no addresses yet.
pub fn endpoint(net: &Net, wanted: &Value) -> Value {
    json!({ "NetworkID": net.id, "Aliases": wanted["Aliases"], "IPAMConfig": wanted["IPAMConfig"], "Links": null, "DriverOpts": null, "EndpointID": "", "IPAddress": "", "IPPrefixLen": 0, "Gateway": "", "MacAddress": wanted["MacAddress"].as_str().unwrap_or("") })
}

fn special(name: &str) -> Value {
    json!({ "Name": name, "Id": name, "Driver": if name == "none" { "null" } else { name }, "Scope": "local", "Created": stamp(0), "EnableIPv6": false, "Internal": false, "Attachable": false, "Ingress": false, "IPAM": { "Driver": "default", "Options": null, "Config": [] }, "Containers": {}, "Options": {}, "Labels": {} })
}

/// Sockets in this thread's network, the container's. They sit on free ports, so a container can run a DNS server itself.
fn name_sockets(space: &OwnedFd) -> Res<Names> {
    let (udp, tcp) = (std::net::UdpSocket::bind((NAMES, 0))?, std::net::TcpListener::bind((NAMES, 0))?);
    udp.set_nonblocking(true)?;
    tcp.set_nonblocking(true)?;
    if netlink::redirect_names(NAMES, udp.local_addr()?.port(), tcp.local_addr()?.port()).is_ok() {
        return Ok((udp, tcp));
    }
    // A kernel without the newer firewall.
    let line = |proto: &str, port: u16| format!("-A OUTPUT -d {NAMES}/32 -p {proto} --dport 53 -j DNAT --to-destination {NAMES}:{port}\n");
    let rules = format!("*nat\n{}{}COMMIT\n", line("udp", udp.local_addr()?.port()), line("tcp", tcp.local_addr()?.port()));
    tool("iptables-restore", &["-w"], &rules, Some(space))?;
    Ok((udp, tcp))
}

/// Asks over TCP as well when no packet comes back quickly. Packets get lost, and the Mac's side does not answer any for
/// about two seconds after our machine has started, while TCP works from the first moment.
async fn ask_both(server: SocketAddr, question: &[u8], stream: bool) -> Option<Vec<u8>> {
    if stream {
        return ask(server, question, true).await.ok();
    }
    let packet = ask(server, question, false);
    let second = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        ask(server, question, true).await
    };
    tokio::pin!(packet, second);
    tokio::select! {
        r = &mut packet => match r { Ok(a) => Some(a), Err(_) => second.await.ok() },
        r = &mut second => match r { Ok(a) => Some(a), Err(_) => packet.await.ok() },
    }
}

/// The largest answer whoever asked can take in one packet: what the extension says that most programs add.
fn room(question: &[u8], end: usize) -> usize {
    match question.get(end..end + 5) {
        Some([0, 0, 41, a, b]) => u16::from_be_bytes([*a, *b]) as usize,
        _ => 512,
    }
}

/// The addresses of a server on the internet, for our own downloads from inside the machine on a Mac. Empty: unknown.
/// They need this right after the start, when only TCP is answered.
pub fn look_up(name: &str) -> Vec<Ipv4Addr> {
    static KNOWN: Mutex<Vec<(String, Vec<Ipv4Addr>, std::time::Instant)>> = Mutex::new(vec![]);
    if let Some(k) = KNOWN.lock().unwrap().iter().find(|k| k.0 == name && k.2.elapsed() < Duration::from_secs(60)) {
        return k.1.clone();
    }
    let ask = |server: IpAddr| -> std::io::Result<Vec<u8>> {
        use std::io::{Read, Write};
        let wait = Duration::from_secs(2);
        let mut s = std::net::TcpStream::connect_timeout(&SocketAddr::new(server, 53), wait)?;
        s.set_read_timeout(Some(wait))?;
        let mut q = vec![0xc8, 0x08, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for part in name.split('.').filter(|p| !p.is_empty() && p.len() < 64) {
            q.push(part.len() as u8);
            q.extend(part.as_bytes());
        }
        q.extend([0, 0, 1, 0, 1]);
        s.write_all(&[&(q.len() as u16).to_be_bytes()[..], &q].concat())?;
        let mut len = [0; 2];
        s.read_exact(&mut len)?;
        let mut a = vec![0; u16::from_be_bytes(len) as usize];
        s.read_exact(&mut a)?;
        Ok(a)
    };
    let found = resolvers().0.into_iter().find_map(|s| Some(addresses_in(&ask(s).ok()?)).filter(|a| !a.is_empty())).unwrap_or_default();
    if !found.is_empty() {
        let mut known = KNOWN.lock().unwrap();
        known.retain(|k| k.0 != name && k.2.elapsed() < Duration::from_secs(60));
        known.push((name.into(), found.clone(), std::time::Instant::now()));
    }
    found
}

/// Every IPv4 address in an answer.
fn addresses_in(a: &[u8]) -> Vec<Ipv4Addr> {
    /// Where the name that starts here ends.
    fn skip(a: &[u8], mut i: usize) -> Option<usize> {
        loop {
            match *a.get(i)? as usize {
                0 => return Some(i + 1),
                n if n >= 0xc0 => return Some(i + 2), // the rest is somewhere else
                n => i += n + 1,
            }
        }
    }
    let mut out = vec![];
    let mut read = || -> Option<()> {
        let number = |i: usize| Some(u16::from_be_bytes([*a.get(i)?, *a.get(i + 1)?]) as usize);
        let mut i = 12;
        for _ in 0..number(4)? {
            i = skip(a, i)? + 4;
        }
        for _ in 0..number(6)? {
            i = skip(a, i)?;
            let (kind, len) = (number(i)?, number(i + 8)?);
            if let (1, Some(&[w, x, y, z])) = (kind, a.get(i + 10..i + 10 + len)) {
                out.push(Ipv4Addr::new(w, x, y, z));
            }
            i += 10 + len;
        }
        Some(())
    };
    let _ = read();
    out
}

async fn ask(server: SocketAddr, question: &[u8], stream: bool) -> std::io::Result<Vec<u8>> {
    if stream {
        let mut s = TcpStream::connect(server).await?;
        s.write_all(&[&(question.len() as u16).to_be_bytes()[..], question].concat()).await?;
        let mut a = vec![0; s.read_u16().await? as usize];
        s.read_exact(&mut a).await?;
        return Ok(a);
    }
    let any: SocketAddr = if server.is_ipv4() { ([0; 4], 0).into() } else { ([0u16; 8], 0).into() };
    let s = UdpSocket::bind(any).await?;
    s.connect(server).await?;
    s.send(question).await?;
    let mut a = vec![0; 65536];
    loop {
        let n = s.recv(&mut a).await?;
        // Anything with another number is not the answer to this question.
        if n >= 12 && a[..2] == question[..2] {
            a.truncate(n);
            return Ok(a);
        }
    }
}

/// The name asked for in lower case, the kind of record, and where the question ends.
fn question_of(q: &[u8]) -> Option<(String, u16, usize)> {
    if q.len() < 12 || q[2] & 0xf8 != 0 || q[4..6] != [0, 1] {
        return None; // an answer, something else than a plain question, or not exactly one
    }
    let (mut i, mut name) = (12, vec![]);
    loop {
        let len = *q.get(i)? as usize;
        if len == 0 {
            break;
        }
        if len > 63 {
            return None;
        }
        name.push(String::from_utf8_lossy(q.get(i + 1..i + 1 + len)?).to_lowercase());
        i += len + 1;
    }
    let end = i + 5;
    Some((name.join("."), u16::from_be_bytes([*q.get(i + 1)?, *q.get(i + 2)?]), Some(end).filter(|e| *e <= q.len())?))
}

fn answer(question: &[u8], ips: &[Ipv4Addr]) -> Vec<u8> {
    let mut a = question.to_vec();
    (a[2], a[3]) = (0x80 | question[2] & 1, 0x80); // an answer, and longer searches are possible here
    a[6..12].copy_from_slice(&[0, ips.len() as u8, 0, 0, 0, 0]);
    for ip in ips.iter().take(255) {
        a.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 5, 0, 4]); // the same name, type A, valid for 5 seconds, 4 bytes
        a.extend(ip.octets());
    }
    a
}

/// Lets a socket speak with an address that is not ours.
fn speak_as(socket: &impl AsRawFd, ip: Ipv4Addr) -> std::io::Result<()> {
    let on = 1i32;
    // SAFETY: all zeros is a valid address; every pointer is to a live local of the size passed.
    unsafe {
        let mut a: libc::sockaddr_in = std::mem::zeroed();
        (a.sin_family, a.sin_addr.s_addr) = (libc::AF_INET as u16, u32::from(ip).to_be());
        for option in [libc::IP_TRANSPARENT, libc::IP_BIND_ADDRESS_NO_PORT] {
            ok(libc::setsockopt(socket.as_raw_fd(), libc::IPPROTO_IP, option, (&raw const on).cast(), 4))?;
        }
        ok(libc::bind(socket.as_raw_fd(), (&raw const a).cast(), size_of_val(&a) as u32)).map(drop)
    }
}

/// Where a published port leads to.
#[derive(Clone)]
pub struct Goal {
    engine: Arc<Native>,
    to: SocketAddr,
    /// Whether to show visitors' own addresses. Turned off if that does not work for this container.
    real: Arc<AtomicBool>,
}

impl Goal {
    pub fn new(engine: &Arc<Native>, a: &Address, port: u16) -> Goal {
        let ip = a.ip.parse().unwrap_or(Ipv4Addr::LOCALHOST); // no address, no ports
        Goal { engine: engine.clone(), to: SocketAddr::new(ip.into(), port), real: Arc::new(a.answers.into()) }
    }

    async fn call(&self, visitor: SocketAddr) -> std::io::Result<TcpStream> {
        let shown = self.engine.nets.shown(visitor).filter(|_| self.real.load(Relaxed));
        if let Some(ip) = shown {
            let socket = tokio::net::TcpSocket::new_v4()?;
            speak_as(&socket, ip)?;
            match tokio::time::timeout(Duration::from_secs(3), socket.connect(self.to)).await {
                Ok(Ok(s)) => return Ok(s),
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => return Err(e),
                _ => {}
            }
        }
        let s = TcpStream::connect(self.to).await?;
        if shown.is_some() {
            eprintln!("{}: answers to visitors do not come back here, so it sees the gateway's address", self.to);
            self.real.store(false, Relaxed);
        }
        Ok(s)
    }

    pub async fn serve(self, mut visitor_side: TcpStream, visitor: SocketAddr) {
        let Ok(mut inside) = self.call(visitor).await else { return };
        let _ = (visitor_side.set_nodelay(true), inside.set_nodelay(true));
        let ((from_visitor, to_visitor), (from_inside, to_inside)) = (visitor_side.split(), inside.split());
        let _ = tokio::try_join!(flow(from_visitor, to_inside.as_ref()), flow(from_inside, to_visitor.as_ref()));
    }
}

/// Moves everything from one connection to another. Once there is much of it, that happens inside the kernel.
async fn flow(mut reader: ReadHalf<'_>, to: &TcpStream) -> std::io::Result<()> {
    let waits = |e: &std::io::Error| e.kind() == std::io::ErrorKind::WouldBlock;
    // SAFETY: plain call. The other direction goes on until it ends as well.
    let over = || ok(unsafe { libc::shutdown(to.as_raw_fd(), libc::SHUT_WR) }).map(drop);
    // Small pieces, like most requests, are faster without a pipe, and a connection that is only open needs none.
    loop {
        let (n, rest) = std::future::poll_fn(|cx| with_buffer(|buf| {
            let mut buf = ReadBuf::new(buf);
            std::task::ready!(Pin::new(&mut reader).poll_read(cx, &mut buf))?;
            let got = buf.filled();
            // Nearly always all of it goes at once. Only what does not is kept.
            let sent = match to.try_write(got) {
                Err(e) if waits(&e) => 0,
                sent => sent?,
            };
            Poll::Ready(std::io::Result::Ok((got.len(), got[sent..].to_vec())))
        })).await?;
        if n == 0 {
            return over();
        }
        let mut rest = &rest[..];
        while !rest.is_empty() {
            to.writable().await?;
            match to.try_write(rest) {
                Ok(n) => rest = &rest[n..],
                Err(e) if waits(&e) => {}
                Err(e) => return Err(e),
            }
        }
        if n >= 32 << 10 {
            break;
        }
    }
    let from: &TcpStream = reader.as_ref();
    let mut ends = [0; 2];
    // SAFETY: room for two descriptors, which are then ours alone.
    let (out, into) = unsafe {
        ok(libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK))?;
        (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1]))
    };
    let splice = |a: RawFd, b: RawFd, len: usize| {
        // SAFETY: plain call; null means "at the current place".
        ok(unsafe { libc::splice(a, std::ptr::null_mut(), b, std::ptr::null_mut(), len, libc::SPLICE_F_NONBLOCK | libc::SPLICE_F_MOVE) } as libc::c_long)
    };
    loop {
        from.readable().await?;
        let mut left = match from.try_io(Interest::READABLE, || splice(from.as_raw_fd(), into.as_raw_fd(), 1 << 20)) {
            Ok(0) => return over(),
            Ok(n) => n as usize,
            Err(e) if waits(&e) => continue,
            Err(e) => return Err(e),
        };
        while left > 0 {
            to.writable().await?;
            match to.try_io(Interest::WRITABLE, || splice(out.as_raw_fd(), to.as_raw_fd(), left)) {
                Ok(n) => left -= n as usize,
                Err(e) if waits(&e) => {}
                Err(e) => return Err(e),
            }
        }
    }
}

/// A UDP socket that speaks as this visitor, or as us.
fn sender(shown: Option<Ipv4Addr>) -> std::io::Result<UdpSocket> {
    // SAFETY: the new descriptor is ours alone.
    let s = unsafe { OwnedFd::from_raw_fd(ok(libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 0))?) };
    if let Some(ip) = shown {
        speak_as(&s, ip)?;
    }
    UdpSocket::from_std(s.into())
}

/// Passes UDP packets between a port of this computer and a container, with one socket per sender so answers find back.
pub async fn forward_udp(engine: Arc<Native>, socket: UdpSocket, ip: String, port: u16, answers: bool) {
    let socket = Arc::new(socket);
    let mut senders: HashMap<SocketAddr, (Arc<UdpSocket>, tokio::task::AbortHandle)> = HashMap::new();
    let mut open = tokio::task::JoinSet::new(); // dropped with this task, which ends the ones below
    loop {
        if socket.readable().await.is_err() {
            continue;
        }
        let Ok((packet, from)) = with_buffer(|buf| socket.try_recv_from(buf).map(|(n, from)| (buf[..n].to_vec(), from))) else { continue };
        if senders.get(&from).is_none_or(|(_, task)| task.is_finished()) {
            senders.retain(|_, (_, task)| !task.is_finished());
            while open.try_join_next().is_some() {}
            if senders.len() >= 1024 {
                continue; // someone floods this port
            }
            let Ok(out) = sender(engine.nets.shown(from).filter(|_| answers)) else { continue };
            if out.connect((ip.as_str(), port)).await.is_err() {
                continue;
            }
            let (out, back) = (Arc::new(out), socket.clone());
            let reader = out.clone();
            let task = open.spawn(async move {
                while let Ok(Ok(())) = tokio::time::timeout(Duration::from_secs(90), reader.readable()).await {
                    let packet = match with_buffer(|buf| reader.try_recv(buf).map(|n| buf[..n].to_vec())) {
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                        Err(_) => return,
                        Ok(p) => p,
                    };
                    let _ = back.send_to(&packet, from).await;
                }
            });
            senders.insert(from, (out, task));
        }
        let _ = senders[&from].0.send(&packet).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_packets() {
        let mut q = vec![0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 1, 2];
        q.extend(b"Db\x03net\0\0\x01\0\x01");
        q.extend([0, 0, 41, 4, 208, 0, 0, 0, 0, 0, 0]); // the extension most programs add
        let (name, kind, end) = question_of(&q).unwrap();
        assert_eq!((name.as_str(), kind, end), ("db.net", 1, 24));
        let a = answer(&q[..end], &[[10, 0, 0, 2].into(), [10, 0, 0, 3].into()]);
        assert_eq!(a[..12], [0x12, 0x34, 0x81, 0x80, 0, 1, 0, 2, 0, 0, 0, 0]);
        assert_eq!((a.len(), &a[a.len() - 4..]), (24 + 32, &[10, 0, 0, 3][..]));
        for cut in 0..end {
            assert!(question_of(&q[..cut]).is_none(), "{cut}");
        }
        assert!(question_of(&a).is_none(), "an answer is not a question");
        assert_eq!((room(&q, end), room(&q[..end], end)), (1232, 512));
        assert_eq!(addresses_in(&a), [Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(10, 0, 0, 3)]);
        for cut in 0..a.len() {
            addresses_in(&a[..cut]); // must not panic
        }
    }

    #[test]
    fn internal_networks_ask_nobody_outside() {
        let net = |n: u8, internal| Net { id: String::new(), name: String::new(), first: [10, 210, n, 0].into(), prefix: 24, gateway: [10, 210, n, 1].into(), internal, labels: json!({}), options: json!({}), created: 0 };
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let ask = |nets: &[Net], own: &[&str]| servers(nets, own.iter().map(|s| ip(s)).collect(), || vec![ip("192.168.1.1")]);
        assert_eq!(ask(&[net(1, false)], &[]), [ip("192.168.1.1")]);
        assert_eq!(ask(&[net(1, false)], &["1.1.1.1"]), [ip("1.1.1.1")]);
        assert_eq!(ask(&[net(1, true), net(2, false)], &[]), [ip("192.168.1.1")], "the other network leads out");
        assert!(ask(&[net(1, true)], &[]).is_empty() && ask(&[], &[]).is_empty());
        let own = ["1.1.1.1", "::1", "127.0.0.1", "10.210.2.5", "10.210.1.1", "10.210.1.5"];
        assert_eq!(ask(&[net(1, true)], &own), [ip("10.210.1.5")], "only a server in its network, and not this computer");
    }

    #[test]
    fn ranges() {
        let r = |s| range(s).unwrap();
        assert_eq!(r("10.5.3.9/16"), (Ipv4Addr::new(10, 5, 0, 0), 16));
        assert!(overlap(r("10.0.0.0/8"), r("10.210.0.0/24")) && overlap(r("10.210.0.0/24"), r("10.0.0.0/8")));
        assert!(!overlap(r("10.210.0.0/24"), r("10.210.1.0/24")) && overlap(r("0.0.0.0/0"), r("1.2.3.4")));
        assert!(range("10.0.0.0/33").is_none() && range("x/8").is_none());
        let vpn = "0.0.0.0/1 via 10.8.0.1 dev tun0\ndefault via 192.168.1.1 dev eth0\n128.0.0.0/1 via 10.8.0.1 dev tun0\n10.8.0.0/24 dev tun0 scope link\nlocal 127.0.0.1 dev lo\n";
        assert_eq!(routed(vpn), [r("192.168.1.1"), r("10.8.0.0/24")], "a VPN for everything does not use up every range");
    }
}
