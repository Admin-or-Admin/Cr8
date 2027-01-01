//! The Linux calls behind containers that Rust's standard library does not wrap.
use crate::Res;
use libc::{c_long, c_ulong};
use std::{
    ffi::{CString, OsStr},
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    ptr::null,
};

pub const READ_ONLY: u64 = 1;
pub const NO_DEVICES: u64 = 4;
const EMPTY_PATH: i32 = libc::AT_EMPTY_PATH;

pub fn text(s: impl AsRef<OsStr>) -> io::Result<CString> {
    CString::new(s.as_ref().as_bytes()).map_err(|_| io::Error::other("a name contains a zero byte"))
}

pub fn ok(r: impl Into<c_long>) -> io::Result<i32> {
    match r.into() {
        n if n < 0 => Err(io::Error::last_os_error()),
        n => Ok(n as i32),
    }
}

/// Adds what was being done to an error.
pub fn at<T>(r: io::Result<T>, what: impl std::fmt::Display) -> Res<T> {
    r.map_err(|e| format!("{what}: {e}").into())
}

pub fn mount(source: &str, target: &Path, kind: &str, flags: c_ulong, data: &str) -> Res<()> {
    let (s, t, k, d) = (text(source)?, text(target)?, text(kind)?, text(data)?);
    // SAFETY: all four strings are NUL-terminated and outlive the call.
    at(ok(unsafe { libc::mount(s.as_ptr(), t.as_ptr(), k.as_ptr(), flags, d.as_ptr().cast()) }), format_args!("mounting {}", target.display())).map(drop)
}

/// Detaches a mount now; it goes away once nobody uses it. A path without a mount is fine.
pub fn unmount(target: &Path) {
    if let Ok(t) = text(target) {
        // SAFETY: the path is NUL-terminated and outlives the call.
        unsafe { libc::umount2(t.as_ptr(), libc::MNT_DETACH | libc::UMOUNT_NOFOLLOW) };
    }
}

/// A private copy of a folder or file as a mount that is not placed anywhere yet.
pub fn tree(path: &Path) -> Res<OwnedFd> {
    let p = text(path)?;
    let flags = 1 | libc::O_CLOEXEC | libc::AT_RECURSIVE; // 1 = OPEN_TREE_CLONE
    // SAFETY: the path is NUL-terminated; the new descriptor is ours alone.
    unsafe { at(ok(libc::syscall(libc::SYS_open_tree, libc::AT_FDCWD, p.as_ptr(), flags)), path.display()).map(|fd| OwnedFd::from_raw_fd(fd)) }
}

/// A new mount of a kernel file system that is not placed anywhere yet.
pub fn fresh(kind: &str, read_only: bool) -> Res<OwnedFd> {
    let k = text(kind)?;
    let limits = 2 | NO_DEVICES | 8 | if read_only { READ_ONLY } else { 0 }; // 2 = no setuid, 8 = no programs
    // SAFETY: all strings are NUL-terminated; both new descriptors are ours alone. 6 = FSCONFIG_CMD_CREATE.
    unsafe {
        let fs = OwnedFd::from_raw_fd(at(ok(libc::syscall(libc::SYS_fsopen, k.as_ptr(), 1)), kind)?);
        at(ok(libc::syscall(libc::SYS_fsconfig, fs.as_raw_fd(), 6, null::<u8>(), null::<u8>(), 0)), format_args!("creating {kind}"))?;
        at(ok(libc::syscall(libc::SYS_fsmount, fs.as_raw_fd(), 1, limits)), format_args!("creating {kind}")).map(|fd| OwnedFd::from_raw_fd(fd))
    }
}

/// Changes what a mount allows, for everything below it if `recursive`.
pub fn restrict(fd: RawFd, path: &str, set: u64, propagation: u64, recursive: bool) -> Res<()> {
    let (attr, p) = ([set, 0, propagation, 0u64], text(path)?);
    let flags = EMPTY_PATH | if recursive { libc::AT_RECURSIVE } else { 0 };
    // SAFETY: `attr` is the kernel's struct mount_attr (four u64) and its real size is passed.
    at(ok(unsafe { libc::syscall(libc::SYS_mount_setattr, fd, p.as_ptr(), flags, attr.as_ptr(), size_of_val(&attr)) }), "protecting a mount").map(drop)
}

/// Shows the files of a mount with other owners: who owns them on the disk, and who a container sees, are swapped.
pub fn swap_owners(tree: &OwnedFd, users: (u32, u32), groups: (u32, u32)) -> Res<()> {
    // The kernel takes the list from a user namespace, and one of those needs a process to live in for a moment.
    // SAFETY: this process has one thread, so the copy is complete; it only sleeps until it is ended below.
    let pid = at(ok(unsafe { libc::syscall(libc::SYS_clone, libc::CLONE_NEWUSER | libc::SIGCHLD, 0, 0, 0, 0) }), "preparing the owners of files")?;
    if pid == 0 {
        // SAFETY: plain calls. The first one ends this process together with its parent.
        unsafe {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            loop {
                libc::pause();
            }
        }
    }
    let namespace = || -> Res<File> {
        for (file, (a, b)) in [("uid_map", users), ("gid_map", groups)] {
            // Everyone we know ourselves: all, or a part when we are root only inside a user namespace.
            let known = std::fs::read_to_string(format!("/proc/self/{file}"))?;
            let known: Vec<_> = known.lines().filter_map(|l| l.split_whitespace().map(|n| n.parse::<u64>().ok()).collect::<Option<Vec<_>>>()).map(|n| (n[0], n[0] + n[2])).collect();
            std::fs::write(format!("/proc/{pid}/{file}"), owner_map(a, b, &known))?;
        }
        Ok(File::open(format!("/proc/{pid}/ns/user"))?)
    };
    let namespace = namespace();
    // SAFETY: our own child, which nobody else waits for.
    unsafe { (libc::kill(pid, libc::SIGKILL), libc::waitpid(pid, std::ptr::null_mut(), 0)) };
    let namespace = namespace?;
    let attr = [1u64 << 20, 0, 0, namespace.as_raw_fd() as u64]; // MOUNT_ATTR_IDMAP
    // SAFETY: as in `restrict`.
    at(ok(unsafe { libc::syscall(libc::SYS_mount_setattr, tree.as_raw_fd(), c"".as_ptr(), EMPTY_PATH, attr.as_ptr(), size_of_val(&attr)) }), "this file system cannot show its files with other owners").map(drop)
}

/// Lines of "number there, number here, how many": two numbers change places, all others we know stay.
fn owner_map(a: u32, b: u32, known: &[(u64, u64)]) -> String {
    let (a, b) = (a.min(b) as u64, a.max(b) as u64);
    let mut out = if a == b { String::new() } else { format!("{a} {b} 1\n{b} {a} 1\n") };
    let rest = if a == b { vec![(0, u64::MAX)] } else { vec![(0, a), (a + 1, b), (b + 1, u64::MAX)] };
    for (from, to) in rest {
        // A line may not reach across two ranges we know.
        for (from, to) in known.iter().map(|k| (from.max(k.0), to.min(k.1))).filter(|r| r.0 < r.1) {
            out += &format!("{from} {from} {}\n", to - from);
        }
    }
    out
}

/// Shows a folder that the Mac just shared at the same place as on the Mac, on top of what was there before.
pub fn place_share(tag: &str, path: &str) -> Res<()> {
    let to = Path::new(path);
    at(std::fs::create_dir_all(to), path)?;
    mount(tag, to, "virtiofs", 0, "")
}

/// Takes it away again, unless something still uses it.
pub fn remove_share(tag: &str) -> Res<()> {
    let places = || -> Res<Vec<String>> {
        let all = std::fs::read_to_string("/proc/self/mounts")?;
        Ok(all.lines().filter_map(|l| l.strip_prefix(tag)?.strip_prefix(' ')?.split(' ').next()).map(|p| p.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\")).collect())
    };
    for p in places()? {
        let name = text(&p)?;
        // SAFETY: the path is NUL-terminated and outlives the call.
        at(ok(unsafe { libc::umount2(name.as_ptr(), libc::UMOUNT_NOFOLLOW) }), &p)?;
    }
    if places()?.is_empty() { Ok(()) } else { Err(format!("{tag} is still in use").into()) }
}

/// Puts a mount from `tree` at a path.
pub fn place(tree: &OwnedFd, target: &Path) -> Res<()> {
    let (empty, t) = (c"", text(target)?);
    // SAFETY: both strings are NUL-terminated; 4 = MOVE_MOUNT_F_EMPTY_PATH, 0x10 = MOVE_MOUNT_T_SYMLINKS.
    at(ok(unsafe { libc::syscall(libc::SYS_move_mount, tree.as_raw_fd(), empty.as_ptr(), libc::AT_FDCWD, t.as_ptr(), 0x14) }), format_args!("mounting {}", target.display())).map(drop)
}

/// The same for a place that is open already.
pub fn place_on(tree: &OwnedFd, spot: &OwnedFd, name: &Path) -> Res<()> {
    let empty = c"";
    // SAFETY: both strings are NUL-terminated; 4 = MOVE_MOUNT_F_EMPTY_PATH, 0x40 = MOVE_MOUNT_T_EMPTY_PATH.
    at(ok(unsafe { libc::syscall(libc::SYS_move_mount, tree.as_raw_fd(), empty.as_ptr(), spot.as_raw_fd(), empty.as_ptr(), 0x44) }), format_args!("mounting {}", name.display())).map(drop)
}

/// A file that only exists in memory and that nobody can change any more.
pub fn sealed(name: &str, data: &[u8]) -> Res<OwnedFd> {
    let n = text(name)?;
    // SAFETY: the name is NUL-terminated; the new descriptor is ours alone.
    let fd = unsafe { OwnedFd::from_raw_fd(ok(libc::memfd_create(n.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING))?) };
    let mut f = File::from(fd);
    f.write_all(data)?;
    io::Seek::rewind(&mut f)?;
    // SAFETY: plain call on a descriptor we own.
    ok(unsafe { libc::fcntl(f.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL) })?;
    Ok(f.into())
}

pub fn pidfd(pid: i32) -> io::Result<OwnedFd> {
    // SAFETY: the new descriptor is ours alone.
    unsafe { ok(libc::syscall(libc::SYS_pidfd_open, pid, 0)).map(|fd| OwnedFd::from_raw_fd(fd)) }
}

pub fn signal(pidfd: &OwnedFd, signal: i32) -> io::Result<()> {
    // SAFETY: a null siginfo is allowed.
    ok(unsafe { libc::syscall(libc::SYS_pidfd_send_signal, pidfd.as_raw_fd(), signal, null::<u8>(), 0) }).map(drop)
}

pub fn setns(fd: RawFd, kinds: i32) -> io::Result<()> {
    // SAFETY: plain call.
    ok(unsafe { libc::setns(fd, kinds) }).map(drop)
}

/// Whose files a piece of work sees as "/".
#[derive(Clone, Copy)]
pub enum Root<'a> {
    Folder(&'a Path),
    /// A running container, with its volumes.
    Process(&'a OwnedFd),
}

/// Runs `f` with another root folder, so no link inside a container or image can lead to this computer's files.
/// Only the short-lived thread made here is affected.
pub fn inside<T: Send>(root: Root, f: impl FnOnce() -> Res<T> + Send) -> Res<T> {
    let work = || {
        // SAFETY: plain call; gives this thread a root folder of its own.
        ok(unsafe { libc::unshare(libc::CLONE_FS) })?;
        match root {
            Root::Folder(dir) => at(std::os::unix::fs::chroot(dir), dir.display())?,
            Root::Process(fd) => setns(fd.as_raw_fd(), libc::CLONE_NEWNS)?,
        }
        std::env::set_current_dir("/")?;
        // SAFETY: plain call; since the unshare above it only affects this thread.
        unsafe { libc::umask(0o022) };
        f()
    };
    std::thread::scope(|s| s.spawn(work).join()).map_err(|_| "a worker ended unexpectedly")?
}

/// Whether we are root only inside a user namespace, as in the tests. Some things then need another way.
pub fn rootless() -> bool {
    static ANSWER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANSWER.get_or_init(|| std::fs::read_to_string("/proc/self/uid_map").is_ok_and(|m| !m.split_whitespace().eq(["0", "0", "4294967295"])))
}

/// A connected pair that keeps message boundaries and can carry open files.
pub fn channel() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: room for two descriptors, which are then ours alone.
    unsafe {
        ok(libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()))?;
        Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])))
    }
}

/// Room for the header and one descriptor, aligned as the kernel wants it.
type Extra = [u64; 4];

pub fn send(to: RawFd, data: &[u8], file: Option<RawFd>) -> io::Result<()> {
    let mut extra: Extra = [0; 4];
    let mut io = libc::iovec { iov_base: data.as_ptr() as *mut _, iov_len: data.len() };
    // SAFETY: every pointer is to a live local and every length is its real one.
    unsafe {
        let mut m: libc::msghdr = std::mem::zeroed();
        (m.msg_iov, m.msg_iovlen) = (&mut io, 1);
        if let Some(fd) = file {
            (m.msg_control, m.msg_controllen) = (extra.as_mut_ptr().cast(), libc::CMSG_SPACE(4) as _);
            let h = libc::CMSG_FIRSTHDR(&m);
            ((*h).cmsg_level, (*h).cmsg_type, (*h).cmsg_len) = (libc::SOL_SOCKET, libc::SCM_RIGHTS, libc::CMSG_LEN(4) as _);
            libc::CMSG_DATA(h).cast::<RawFd>().write_unaligned(fd);
        }
        ok(libc::sendmsg(to, &m, libc::MSG_NOSIGNAL) as c_long).map(drop)
    }
}

/// The next message, or an empty one when the other side is gone. Waits only this long for it.
pub fn receive(from: &OwnedFd, patience: std::time::Duration) -> io::Result<(Vec<u8>, Option<OwnedFd>)> {
    let end = std::time::Instant::now() + patience;
    loop {
        let mut p = libc::pollfd { fd: from.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let left = end.saturating_duration_since(std::time::Instant::now());
        // SAFETY: one live struct, as the number says.
        match ok(unsafe { libc::poll(&mut p, 1, left.as_millis() as i32) }) {
            Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
            Ok(_) => break,
        }
    }
    let (mut buf, mut extra) = (vec![0u8; 8192], [0u64; 4] as Extra);
    let mut io = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    // SAFETY: as in send; a received descriptor is ours alone.
    unsafe {
        let mut m: libc::msghdr = std::mem::zeroed();
        (m.msg_iov, m.msg_iovlen) = (&mut io, 1);
        (m.msg_control, m.msg_controllen) = (extra.as_mut_ptr().cast(), size_of::<Extra>() as _);
        let n = loop {
            match ok(libc::recvmsg(from.as_raw_fd(), &mut m, libc::MSG_CMSG_CLOEXEC) as c_long) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                r => break r?,
            }
        };
        buf.truncate(n as usize);
        let h = libc::CMSG_FIRSTHDR(&m);
        let file = (!h.is_null() && (*h).cmsg_type == libc::SCM_RIGHTS).then(|| OwnedFd::from_raw_fd(libc::CMSG_DATA(h).cast::<RawFd>().read_unaligned()));
        Ok((buf, file))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn owner_maps() {
        assert_eq!(super::owner_map(1000, 0, &[(0, 65536)]), "0 1000 1\n1000 0 1\n1 1 999\n1001 1001 64535\n");
        assert_eq!(super::owner_map(5, 5, &[(0, 10)]), "0 0 10\n");
        assert_eq!(super::owner_map(4, 5, &[(0, 1), (1, 6)]), "4 5 1\n5 4 1\n0 0 1\n1 1 3\n");
    }
}
