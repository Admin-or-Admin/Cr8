//! Asks the kernel directly for what `ip` and `iptables` would do for every container, because starting programs
//! takes longer than the work itself.
use super::sys::{ok, text};
use crate::Res;
use std::{
    io,
    net::Ipv4Addr,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
};

const NEW: u16 = 0x600; // create, and fail if it exists
const UP: u32 = 1;
const NESTED: u16 = 0x8000;

/// One attribute: length, kind, data, and padding to four bytes.
fn a(kind: u16, data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u16 + 4).to_ne_bytes().to_vec();
    out.extend(kind.to_ne_bytes());
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
    out
}
fn name(kind: u16, s: &str) -> Vec<u8> {
    a(kind, &[s.as_bytes(), &[0]].concat())
}
fn nest(kind: u16, parts: &[Vec<u8>]) -> Vec<u8> {
    a(kind | NESTED, &parts.concat())
}
/// The firewall wants its numbers in network order.
fn be(kind: u16, n: u32) -> Vec<u8> {
    a(kind, &n.to_be_bytes())
}
fn link(index: u32, flags: u32) -> Vec<u8> {
    [[0; 4], index.to_ne_bytes(), flags.to_ne_bytes(), flags.to_ne_bytes()].concat()
}
fn message(kind: u16, flags: u16, body: &[u8]) -> Vec<u8> {
    let mut m = (body.len() as u32 + 16).to_ne_bytes().to_vec();
    m.extend(kind.to_ne_bytes());
    m.extend((flags | 1).to_ne_bytes()); // 1 = request
    m.extend([0; 8]);
    m.extend(body);
    m.resize(m.len().next_multiple_of(4), 0);
    m
}

/// A connection to the network it was opened in, whichever thread uses it later.
pub struct Netlink(OwnedFd);

impl Netlink {
    pub fn open() -> io::Result<Netlink> {
        Self::to(libc::NETLINK_ROUTE)
    }

    fn to(part: i32) -> io::Result<Netlink> {
        // SAFETY: the new descriptor is ours alone; the time limit is a live struct of the size passed.
        unsafe {
            let s = OwnedFd::from_raw_fd(ok(libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, part))?);
            let limit = libc::timeval { tv_sec: 10, tv_usec: 0 };
            ok(libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&raw const limit).cast(), size_of_val(&limit) as u32))?;
            Ok(Netlink(s))
        }
    }

    /// Sends messages and waits until `answers` of them are confirmed.
    fn send(&self, data: &[u8], answers: usize) -> io::Result<()> {
        // SAFETY: pointer and length belong to the same buffer, here and below.
        ok(unsafe { libc::send(self.0.as_raw_fd(), data.as_ptr().cast(), data.len(), 0) } as libc::c_long)?;
        let (mut buf, mut seen) = (vec![0u8; 16384], 0);
        while seen < answers {
            let n = ok(unsafe { libc::recv(self.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) } as libc::c_long)? as usize;
            let mut rest = &buf[..n];
            while rest.len() >= 20 {
                let number = |at: usize| i32::from_ne_bytes(rest[at..at + 4].try_into().unwrap());
                if u16::from_ne_bytes([rest[4], rest[5]]) == 2 {
                    if number(16) != 0 {
                        return Err(io::Error::from_raw_os_error(-number(16)));
                    }
                    seen += 1;
                }
                rest = rest.get((number(0) as usize).next_multiple_of(4).max(16)..).unwrap_or(&[]);
            }
        }
        Ok(())
    }

    fn ask(&self, kind: u16, flags: u16, body: &[Vec<u8>]) -> io::Result<()> {
        self.send(&message(kind, flags | 4, &body.concat()), 1) // 4 = confirm
    }

    /// Switches a device on. The loopback device always has number 1.
    pub fn up(&self, at: u32) -> io::Result<()> {
        self.ask(libc::RTM_NEWLINK, 0, &[link(at, UP)])
    }

    pub fn delete(&self, device: &str) -> io::Result<()> {
        self.ask(libc::RTM_DELLINK, 0, &[link(0, 0), name(libc::IFLA_IFNAME, device)])
    }

    /// With an address of its own. Otherwise Linux gives it one of its members', which changes when that one leaves,
    /// and then every container on it talks to an address that is gone until it notices.
    pub fn bridge(&self, device: &str, mac: [u8; 6]) -> io::Result<()> {
        self.ask(libc::RTM_NEWLINK, NEW, &[link(0, UP), name(libc::IFLA_IFNAME, device), a(libc::IFLA_ADDRESS, &mac), nest(libc::IFLA_LINKINFO, &[name(1, "bridge")])])
    }

    /// A cable from a bridge here to a new network card `inside` of another network, where it still has to be switched on.
    pub fn cable(&self, device: &str, bridge: &str, space: RawFd, inside: &str, mac: [u8; 6]) -> io::Result<()> {
        let other = [link(0, 0), name(libc::IFLA_IFNAME, inside), a(libc::IFLA_ADDRESS, &mac), a(libc::IFLA_NET_NS_FD, &space.to_ne_bytes())];
        let kind = nest(libc::IFLA_LINKINFO, &[name(1, "veth"), nest(2, &[nest(1, &other)])]);
        self.ask(libc::RTM_NEWLINK, NEW, &[link(0, UP), name(libc::IFLA_IFNAME, device), a(libc::IFLA_MASTER, &index(bridge)?.to_ne_bytes()), kind])
    }

    /// `at` is the number of the device in this connection's own network.
    pub fn address(&self, at: u32, ip: Ipv4Addr, prefix: u8) -> io::Result<()> {
        let last = Ipv4Addr::from(u32::from(ip) | u32::MAX.checked_shr(prefix as u32).unwrap_or(0));
        let head = [&[libc::AF_INET as u8, prefix, 0, 0][..], &at.to_ne_bytes()].concat();
        self.ask(libc::RTM_NEWADDR, NEW, &[head, a(libc::IFA_LOCAL, &ip.octets()), a(libc::IFA_ADDRESS, &ip.octets()), a(libc::IFA_BROADCAST, &last.octets())])
    }

    pub fn way_out(&self, gateway: Ipv4Addr) -> io::Result<()> {
        let head = [libc::AF_INET as u8, 0, 0, 0, libc::RT_TABLE_MAIN, libc::RTPROT_BOOT, libc::RT_SCOPE_UNIVERSE, libc::RTN_UNICAST, 0, 0, 0, 0];
        self.ask(libc::RTM_NEWROUTE, NEW, &[head.to_vec(), a(libc::RTA_GATEWAY, &gateway.octets())])
    }
}

/// One end of a TCP connection. Without `bytes` (sent and received), it has just ended.
pub struct Tcp {
    pub listens: bool,
    pub here: (Ipv4Addr, u16),
    pub there: (Ipv4Addr, u16),
    pub bytes: Option<(u64, u64)>,
}

/// All of them in this thread's network.
pub fn tcp() -> io::Result<Vec<Tcp>> {
    let (link, mut out, mut buf) = (Netlink::to(libc::NETLINK_SOCK_DIAG)?, vec![], vec![0u8; 65536]);
    for family in [libc::AF_INET as u8, libc::AF_INET6 as u8] {
        // Open, just ended and listening ones, with their counters.
        let mut wish = vec![family, libc::IPPROTO_TCP as u8, 2, 0];
        wish.extend((1u32 << 1 | 1 << 6 | 1 << 10).to_ne_bytes());
        wish.resize(56, 0);
        let wish = message(20, 0x300, &wish);
        // SAFETY: pointer and length belong to the same buffer, here and below.
        ok(unsafe { libc::send(link.0.as_raw_fd(), wish.as_ptr().cast(), wish.len(), 0) } as libc::c_long)?;
        'answer: loop {
            let n = ok(unsafe { libc::recv(link.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) } as libc::c_long)? as usize;
            let mut rest = &buf[..n];
            while rest.len() >= 16 {
                let len = (u32::from_ne_bytes(rest[..4].try_into().unwrap()) as usize).clamp(16, rest.len());
                let m = &rest[..len];
                match u16::from_ne_bytes([m[4], m[5]]) {
                    2 if len >= 20 => return Err(io::Error::from_raw_os_error(-i32::from_ne_bytes(m[16..20].try_into().unwrap()))),
                    2 | 3 => break 'answer,
                    20 if len >= 88 => out.push(socket(m)),
                    _ => {}
                }
                rest = rest.get(len.next_multiple_of(4)..).unwrap_or(&[]);
            }
        }
    }
    Ok(out)
}

fn socket(m: &[u8]) -> Tcp {
    // Programs that listen for both kinds of address have IPv4 ones at the end of an IPv6 one.
    let end = |port: usize, at: usize| {
        let at = if m[16] == libc::AF_INET6 as u8 { at + 12 } else { at };
        (Ipv4Addr::new(m[at], m[at + 1], m[at + 2], m[at + 3]), u16::from_be_bytes([m[port], m[port + 1]]))
    };
    let (mut rest, mut bytes) = (&m[88..], None);
    while rest.len() >= 4 {
        let len = (u16::from_ne_bytes([rest[0], rest[1]]) as usize).clamp(4, rest.len());
        if u16::from_ne_bytes([rest[2], rest[3]]) == 2 && len >= 140 {
            let number = |at: usize| u64::from_ne_bytes(rest[at..at + 8].try_into().unwrap());
            bytes = Some((number(124), number(132)));
        }
        rest = rest.get(len.next_multiple_of(4)..).unwrap_or(&[]);
    }
    Tcp { listens: m[17] == 10, here: end(20, 24), there: end(22, 40), bytes }
}

/// The number of a device in this thread's network.
pub fn index(device: &str) -> io::Result<u32> {
    let n = text(device)?;
    // SAFETY: the name is NUL-terminated.
    match unsafe { libc::if_nametoindex(n.as_ptr()) } {
        0 => Err(io::Error::last_os_error()),
        i => Ok(i),
    }
}

pub fn mac(s: &str) -> Option<[u8; 6]> {
    let bytes = s.split(':').map(|b| u8::from_str_radix(b, 16).ok().filter(|_| b.len() == 2)).collect::<Option<Vec<_>>>()?;
    bytes.try_into().ok()
}

/// In this thread's network: questions to `ip`, port 53, go to these ports of the same address instead.
pub fn redirect_names(ip: Ipv4Addr, udp: u16, tcp: u16) -> io::Result<()> {
    const TABLE: &str = "cr8";
    let head = |family: u8, part: u16| [&[family, 0][..], &part.to_be_bytes()].concat();
    let change = |kind: u16, body: &[Vec<u8>]| message(10 << 8 | kind, 0x404, &[vec![head(2, 0)], body.to_vec()].concat().concat()); // create, confirm
    let step = |kind: &str, body: &[Vec<u8>]| nest(1, &[name(1, kind), nest(2, body)]);
    let value = |data: &[u8]| nest(3, &[a(1, data)]);
    let same = |data: &[u8]| step("cmp", &[be(1, 1), be(2, 0), value(data)]);
    let put = |register: u32, data: &[u8]| step("immediate", &[be(1, register), nest(2, &[a(1, data)])]);
    let read = |part: u32, at: u32, len: u32| step("payload", &[be(1, 1), be(2, part), be(3, at), be(4, len)]);
    let rule = |protocol: u8, port: u16| {
        let steps = [
            read(1, 16, 4), // the address it goes to
            same(&ip.octets()),
            step("meta", &[be(1, 1), be(2, 16)]), // the protocol
            same(&[protocol]),
            read(2, 2, 2), // the port it goes to
            same(&53u16.to_be_bytes()),
            put(1, &ip.octets()),
            put(2, &port.to_be_bytes()),
            step("nat", &[be(1, 1), be(2, 2), be(3, 1), be(5, 2)]), // new destination, IPv4, from registers 1 and 2
        ];
        change(6, &[name(1, TABLE), name(2, "names"), nest(4, &steps)])
    };
    let all = [
        message(0x10, 0, &head(0, 10)), // everything up to the end counts as one change
        change(0, &[name(1, TABLE)]),
        change(3, &[name(1, TABLE), name(3, "names"), nest(4, &[be(1, 3), be(2, -100i32 as u32)]), name(7, "nat")]), // 3 = what programs here send
        rule(libc::IPPROTO_UDP as u8, udp),
        rule(libc::IPPROTO_TCP as u8, tcp),
        message(0x11, 0, &head(0, 10)),
    ];
    Netlink::to(libc::NETLINK_NETFILTER)?.send(&all.concat(), 4)
}

/// Opens a connection inside another network.
pub fn open_in(space: &OwnedFd) -> Res<Netlink> {
    super::net::in_space(space, || Ok(Netlink::open()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        assert_eq!(a(3, b"ab"), [6, 0, 3, 0, b'a', b'b', 0, 0]);
        assert_eq!(message(16, 4, &[1, 2]).len(), 20);
        assert_eq!((mac("02:42:0a:00:00:ff"), mac("02:42:0a:00:00"), mac("2:42:0a:00:00:ff")), (Some([2, 0x42, 10, 0, 0, 255]), None, None));
    }
}
