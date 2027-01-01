//! The part of `cr8` that becomes a container: started by the engine as a small process of its own,
//! it moves into new namespaces, gives up what a container may not do, and turns into the container's program.
//! It works on a sealed copy of `cr8` in memory, so nothing in a container can reach the program file.
use super::{
    run::{Job, Mount, Sandbox, Setup, Spec},
    sys::*,
};
use crate::Res;
use std::{
    collections::HashMap,
    convert::Infallible,
    ffi::CString,
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::fs::{FileTypeExt, PermissionsExt},
    },
    path::Path,
};

pub const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
pub(super) const NODES: [(&str, u32, u32); 6] = [("null", 1, 3), ("zero", 1, 5), ("full", 1, 7), ("random", 1, 8), ("urandom", 1, 9), ("tty", 5, 0)];
/// What reveals or controls the computer itself: hidden, or only readable.
const HIDDEN: [&str; 12] = ["/proc/acpi", "/proc/asound", "/proc/interrupts", "/proc/kcore", "/proc/keys", "/proc/latency_stats", "/proc/sched_debug", "/proc/scsi", "/proc/timer_list", "/proc/timer_stats", "/sys/firmware", "/sys/devices/virtual/powercap"];
const FIXED: [&str; 5] = ["/proc/bus", "/proc/fs", "/proc/irq", "/proc/sys", "/proc/sysrq-trigger"];
/// What tools like LXCFS replace, to show a container its own limits. Nothing else in /proc can be covered.
const REPLACED: [&str; 8] = ["/proc/cpuinfo", "/proc/diskstats", "/proc/loadavg", "/proc/meminfo", "/proc/slabinfo", "/proc/stat", "/proc/swaps", "/proc/uptime"];

/// `cr8 __container JOB CONTROL`, where both are open files handed down by the engine.
pub fn main(args: &[String]) -> u8 {
    let fd = |i: usize| args.get(i).and_then(|a| a.parse::<RawFd>().ok()).filter(|n| *n > 2);
    let (Some(job), Some(control)) = (fd(0), fd(1)) else {
        eprintln!("cr8: this command is only for the engine itself");
        return 1;
    };
    let Err(e) = work(job, control);
    let mut text = format!("e{e}").into_bytes();
    text.truncate(4000);
    let _ = send(control, &text, None);
    1
}

fn work(job: RawFd, control: RawFd) -> Res<Infallible> {
    // Until the container's program takes over, nobody in the container may look into this process or change it.
    // SAFETY: plain call.
    at(ok(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) }), "protecting the container's process")?;
    // SAFETY: the engine opened this file for us and nobody else uses it.
    let job: Job = serde_json::from_str(&io::read_to_string(unsafe { File::from_raw_fd(job) })?)?;
    let group = at(File::open(&job.cgroup), "opening the container's control group")?;
    let mut flags = libc::CLONE_PARENT; // the engine becomes the parent, so it learns the exit code
    let mut files = Files::default();
    if let Some(fd) = job.join {
        at(setns(fd, libc::CLONE_NEWNS | libc::CLONE_NEWPID | libc::CLONE_NEWNET | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS), "joining the container")?;
    }
    if let Some(s) = &job.setup {
        flags |= s.namespaces & !libc::CLONE_NEWCGROUP;
        files = Files::open(s)?;
        if let Some(net) = s.network {
            at(setns(net, libc::CLONE_NEWNET), "joining the container's network")?;
        }
        if let Some(other) = s.processes {
            at(setns(other, libc::CLONE_NEWPID), "joining the processes of the other container")?;
        }
    }
    // It is born in its control group. Moving there afterwards makes the kernel wait for all processors.
    let mut args = [0u64; 11];
    (args[0], args[10]) = (flags as u64 | 1 << 33, group.as_raw_fd() as u64); // 33 = CLONE_INTO_CGROUP
    // SAFETY: this process has one thread, so the copy is complete. `args` is the kernel's struct clone_args, and
    // a null stack means "continue here", like fork.
    let pid = at(ok(unsafe { libc::syscall(libc::SYS_clone3, args.as_ptr(), size_of_val(&args)) }), "creating the container")?;
    if pid > 0 {
        send(control, format!("p{pid}").as_bytes(), None)?;
        std::process::exit(0);
    }
    drop(group);
    if let Some(fd) = job.join {
        // Only now, because from in there the kernel would not find the group.
        at(setns(fd, libc::CLONE_NEWCGROUP), "joining the container's control groups")?;
    }
    if let Some(s) = &job.setup {
        if s.namespaces & libc::CLONE_NEWCGROUP != 0 {
            // Only now, because its view starts at the group this process is in.
            // SAFETY: plain call.
            at(ok(unsafe { libc::unshare(libc::CLONE_NEWCGROUP) }), "hiding the other control groups")?;
        }
        prepare(s, files, job.sandbox.privileged)?;
    }
    become_program(&job.process, &job.sandbox, job.setup.as_ref(), control)
}

/// What has to be opened while this computer's own files are still visible.
#[derive(Default)]
struct Files {
    mounts: Vec<Option<OwnedFd>>,
    devices: Vec<OwnedFd>,
    nodes: Vec<OwnedFd>,
    gifts: Vec<Option<OwnedFd>>,
}

impl Files {
    fn open(s: &Setup) -> Res<Files> {
        let mut f = Files::default();
        for m in &s.mounts {
            f.mounts.push(match &m.source {
                None => None,
                Some(path) => {
                    let t = tree(path)?;
                    if let Some((users, groups)) = m.owners {
                        swap_owners(&t, users, groups).map_err(|e| format!("{}: {e}. Leave out cr8.own-files for this container", path.display()))?;
                    }
                    let forbid = if m.read_only { READ_ONLY } else { 0 } | if m.devices { 0 } else { NO_DEVICES };
                    restrict(t.as_raw_fd(), "", forbid, m.propagation, true)?;
                    Some(t)
                }
            });
        }
        for d in &s.devices {
            f.devices.push(tree(Path::new(&d.source))?);
        }
        for (path, g) in &s.gifts {
            f.gifts.push(super::devices::open_gift(path, g)?);
        }
        if rootless() {
            for (name, ..) in NODES {
                f.nodes.push(tree(&Path::new("/dev").join(name))?);
            }
        }
        Ok(f)
    }
}

/// Makes sure there is something to mount on. Runs inside the container's own root.
pub(super) fn spot(path: &Path, folder: bool) -> Res<()> {
    if folder {
        return at(std::fs::create_dir_all(path), path.display());
    }
    if let Some(up) = path.parent() {
        at(std::fs::create_dir_all(up), up.display())?;
    }
    match File::create_new(path) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => at(Err(e), path.display()),
        _ => Ok(()),
    }
}

/// Opens the place for a mount, and makes it if it is missing. Whatever is mounted goes to exactly what was opened and checked here,
/// also if a link in the image leads somewhere else. The kernel's own files stay visible, because programs and Cr8 trust them.
pub(super) fn open_spot(path: &Path, folder: bool, allowed: bool) -> Res<OwnedFd> {
    use std::os::unix::fs::OpenOptionsExt;
    spot(path, folder)?;
    let f = at(File::options().read(true).custom_flags(libc::O_PATH).open(path), path.display())?;
    // SAFETY: the struct is live and only read after the call filled it.
    let kind = unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        at(ok(libc::fstatfs(f.as_raw_fd(), &mut s)), path.display())?;
        s.f_type as i64
    };
    if !allowed && [0x9fa0, 0x6265_6572].contains(&kind) { // proc and sysfs
        return Err(format!("{} is part of /proc or /sys, where nothing can be mounted", path.display()).into());
    }
    Ok(f.into())
}

fn prepare(s: &Setup, files: Files, privileged: bool) -> Res<()> {
    // Without full root the kernel only hands these out while the old ones are still in sight.
    let (proc, sys) = (fresh("proc", false)?, fresh("sysfs", !privileged)?);
    let slash = Path::new("/");
    mount("", slash, "", libc::MS_REC | libc::MS_PRIVATE, "")?;
    at(std::env::set_current_dir(&s.root), s.root.display())?;
    // SAFETY: both paths are constant. The old root ends up on top of the new one and is then detached.
    unsafe {
        at(ok(libc::syscall(libc::SYS_pivot_root, c".".as_ptr(), c".".as_ptr())), "changing the root folder")?;
        at(ok(libc::umount2(c".".as_ptr(), libc::MNT_DETACH)), "leaving the old root folder")?;
        libc::umask(0o022);
    }
    std::env::set_current_dir("/")?;
    // From here on every path is the container's own.
    let safe = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    let put = |kind: &str, target: &str, flags, data: &str| -> Res<()> {
        spot(Path::new(target), true)?;
        mount(kind, Path::new(target), kind, flags, data)
    };
    for (tree, target) in [(proc, "/proc"), (sys, "/sys")] {
        no_link(target)?;
        spot(Path::new(target), true)?;
        place(&tree, Path::new(target))?;
    }
    no_link("/dev")?;
    put("tmpfs", "/dev", libc::MS_NOSUID | libc::MS_STRICTATIME, "mode=755,size=65536k")?;
    put("devpts", "/dev/pts", libc::MS_NOSUID | libc::MS_NOEXEC, "newinstance,ptmxmode=0666,mode=0620,gid=5")?;
    put("tmpfs", "/dev/shm", safe, &format!("mode=1777,size={}", s.shm))?;
    if s.namespaces & libc::CLONE_NEWIPC != 0 {
        put("mqueue", "/dev/mqueue", safe, "")?;
    }
    put("cgroup2", "/sys/fs/cgroup", safe | if privileged { 0 } else { libc::MS_RDONLY }, "")?;
    for (i, (name, major, minor)) in NODES.into_iter().enumerate() {
        let path = Path::new("/dev").join(name);
        if let Some(node) = files.nodes.get(i) {
            spot(&path, false)?;
            place(node, &path)?;
            continue;
        }
        let p = text(&path)?;
        // SAFETY: the path is NUL-terminated and outlives both calls.
        at(ok(unsafe { libc::mknod(p.as_ptr(), libc::S_IFCHR | 0o666, libc::makedev(major, minor)) }), path.display())?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
    }
    for (from, to) in [("/proc/self/fd", "/dev/fd"), ("/proc/self/fd/0", "/dev/stdin"), ("/proc/self/fd/1", "/dev/stdout"), ("/proc/self/fd/2", "/dev/stderr"), ("pts/ptmx", "/dev/ptmx")] {
        std::os::unix::fs::symlink(from, to)?;
    }
    for (key, value) in &s.settings {
        let path = Path::new("/proc/sys").join(key.replace('.', "/"));
        at(std::fs::write(&path, value), format_args!("setting {key}"))?;
    }
    // What Docker sets as well: any user may open low ports and ping. Missing on some kernels, so not required.
    if s.network.is_some() {
        let _ = std::fs::write("/proc/sys/net/ipv4/ip_unprivileged_port_start", "0");
        let _ = std::fs::write("/proc/sys/net/ipv4/ping_group_range", "0 2147483647");
    }
    if s.namespaces & libc::CLONE_NEWUTS != 0 {
        // SAFETY: pointer and length belong to the same string.
        at(ok(unsafe { libc::sethostname(s.hostname.as_ptr().cast(), s.hostname.len()) }), "setting the host name")?;
    }
    if !privileged {
        for path in FIXED {
            if let Ok(t) = tree(Path::new(path)) {
                restrict(t.as_raw_fd(), "", READ_ONLY, 0, true)?;
                place(&t, Path::new(path))?;
            }
        }
        for path in HIDDEN.map(Path::new) {
            match std::fs::metadata(path) {
                Ok(m) if m.is_dir() => mount("tmpfs", path, "tmpfs", safe | libc::MS_RDONLY, "size=0")?,
                Ok(_) => place(&tree(Path::new("/dev/null"))?, path)?,
                Err(_) => {}
            }
        }
    }
    // Only now what the image and the user decide, so that none of it can take the place of what was protected above.
    for (d, device) in s.devices.iter().zip(&files.devices) {
        let to = Path::new(&d.target);
        place_on(device, &open_spot(to, is_folder(device)?, false)?, to)?;
    }
    for (m, file) in s.mounts.iter().zip(&files.mounts) {
        put_mount(m, file.as_ref())?;
    }
    for ((path, g), file) in s.gifts.iter().zip(&files.gifts) {
        super::devices::give(path, g, file.as_ref()).map_err(|e| format!("{path}: {e}"))?;
    }
    drop(files);
    if s.read_only {
        restrict(libc::AT_FDCWD, "/", READ_ONLY, 0, false)?;
    }
    Ok(())
}

/// An image could make one of these a link, and what is protected would then be somewhere else.
fn no_link(path: &str) -> Res<()> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) { Err(format!("{path} is a link in this image, which is not allowed").into()) } else { Ok(()) }
}

pub(super) fn is_folder(fd: &OwnedFd) -> Res<bool> {
    Ok(File::from(fd.try_clone()?).metadata()?.is_dir())
}

fn put_mount(m: &Mount, file: Option<&OwnedFd>) -> Res<()> {
    let target = Path::new(&m.target);
    // Files of /sys may only be covered with what this computer has in its own /sys, as monitoring tools want it.
    let allowed = REPLACED.contains(&m.target.as_str()) || target.starts_with("/sys") && m.source.as_ref().is_some_and(|s| s.starts_with("/sys"));
    let Some(file) = file else {
        let place = open_spot(target, true, false)?;
        let (mut flags, mut data) = (libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, vec![]);
        for word in m.options.split(',').filter(|w| !w.is_empty()) {
            match word {
                "rw" | "noexec" | "nosuid" | "nodev" => {}
                "ro" => flags |= libc::MS_RDONLY,
                "exec" => flags &= !libc::MS_NOEXEC,
                "suid" => flags &= !libc::MS_NOSUID,
                "noatime" => flags |= libc::MS_NOATIME,
                _ => data.push(word),
            }
        }
        return mount("tmpfs", Path::new(&format!("/proc/self/fd/{}", place.as_raw_fd())), "tmpfs", flags, &data.join(",")).map_err(|e| format!("{}: {e}", target.display()).into());
    };
    place_on(file, &open_spot(target, is_folder(file)?, allowed)?, target)
}

/// A terminal of the container's own. The engine gets the other end.
fn open_terminal(size: (u64, u64), control: RawFd, console: bool) -> Res<()> {
    let main = at(File::options().read(true).write(true).open("/dev/ptmx"), "/dev/ptmx")?;
    let (mut number, unlock) = (0i32, 0i32);
    let size = libc::winsize { ws_row: size.0 as u16, ws_col: size.1 as u16, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: every pointer is to a live local of the type each request wants.
    unsafe {
        at(ok(libc::ioctl(main.as_raw_fd(), libc::TIOCSPTLCK, &unlock)), "opening a terminal")?;
        ok(libc::ioctl(main.as_raw_fd(), libc::TIOCGPTN, &mut number))?;
        ok(libc::ioctl(main.as_raw_fd(), libc::TIOCSWINSZ, &size))?;
    }
    let path = format!("/dev/pts/{number}");
    let end = at(File::options().read(true).write(true).open(&path), &path)?;
    if console {
        spot(Path::new("/dev/console"), false)?;
        place(&tree(Path::new(&path))?, Path::new("/dev/console"))?;
    }
    send(control, b"t", Some(main.as_raw_fd()))?;
    for n in 0..3 {
        // SAFETY: plain calls on descriptors we own.
        ok(unsafe { libc::dup2(end.as_raw_fd(), n) })?;
    }
    // SAFETY: as above; 0 means "do not steal it from another session".
    at(ok(unsafe { libc::ioctl(0, libc::TIOCSCTTY, 0) }), "taking over the terminal").map(drop)
}

fn become_program(p: &Spec, s: &Sandbox, setup: Option<&Setup>, control: RawFd) -> Res<Infallible> {
    // SAFETY: plain call; it only fails when we already lead a session.
    unsafe { libc::setsid() };
    if p.tty {
        open_terminal(p.size, control, setup.is_some())?;
    }
    // Nothing of the engine may stay open: a leftover folder would be a way out of the container.
    // SAFETY: no Rust object owns any of these descriptors any more.
    unsafe {
        ok(libc::syscall(libc::SYS_close_range, 3, control as u32 - 1, 0)).or_else(|e| if control == 3 { Ok(0) } else { Err(e) })?;
        ok(libc::syscall(libc::SYS_close_range, control as u32 + 1, u32::MAX, 0))?;
        ok(libc::fcntl(control, libc::F_SETFD, libc::FD_CLOEXEC))?;
    }
    let read = |f: &str| std::fs::read_to_string(f).unwrap_or_default();
    let user = find_user(&p.user, &s.groups, &read("/etc/passwd"), &read("/etc/group"))?;
    for n in 0..3 {
        // Programs like nginx open /dev/stdout again, which needs the right owner.
        // SAFETY: plain call; a shared /dev/null must keep its owner.
        if !File::from(unsafe { std::os::fd::BorrowedFd::borrow_raw(n) }.try_clone_to_owned()?).metadata()?.file_type().is_char_device() || p.tty {
            unsafe { libc::fchown(n, user.uid, u32::MAX) };
        }
    }
    for (kind, soft, hard) in &s.limits {
        let l = libc::rlimit { rlim_cur: *soft, rlim_max: *hard };
        // SAFETY: the struct is live.
        at(ok(unsafe { libc::setrlimit(*kind as _, &l) }), "setting a ulimit")?;
    }
    if let Some(n) = s.oom {
        at(std::fs::write("/proc/self/oom_score_adj", n.to_string()), "setting the out-of-memory score")?;
    }
    if setup.is_some() && !Path::new(&p.dir).exists() {
        at(std::fs::create_dir_all(&p.dir), &p.dir)?;
    }

    let mut env: HashMap<String, String> = p.env.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned())).collect();
    let mut fallback = |k: &str, v: &str| {
        env.entry(k.into()).or_insert_with(|| v.into());
    };
    fallback("PATH", PATH);
    fallback("HOME", &user.home);
    fallback("HOSTNAME", read("/proc/sys/kernel/hostname").trim());
    if p.tty {
        fallback("TERM", "xterm");
    }
    let program = p.command_line.first().ok_or("no command specified")?;
    let args = p.command_line.iter().map(text).collect::<io::Result<Vec<_>>>()?;
    let vars = env.iter().map(|(k, v)| text(format!("{k}={v}"))).collect::<io::Result<Vec<_>>>()?;

    let went = std::env::set_current_dir(&p.dir); // some folders open only for root, some only for the user
    give_up_rights(s, &user)?;
    if setup.is_some_and(|s| s.init) {
        run_as_init(control)?;
    }
    if let Err(e) = went {
        at(std::env::set_current_dir(&p.dir), format_args!("changing to {} ({e})", p.dir))?;
    }
    at(std::env::current_dir(), format_args!("{} is outside of the container", p.dir))?;

    let paths: Vec<String> = if program.contains('/') { vec![program.clone()] } else { env["PATH"].split(':').map(|d| format!("{}/{program}", if d.is_empty() { "." } else { d })).collect() };
    let list = |v: &[CString]| v.iter().map(|s| s.as_ptr()).chain([std::ptr::null()]).collect::<Vec<_>>();
    let (argv, envp) = (list(&args), list(&vars));
    let mut why = io::Error::from_raw_os_error(libc::ENOENT);
    for path in paths {
        let c = text(&path)?;
        if !program.contains('/') && std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        // SAFETY: both lists end with a null pointer and point to live strings.
        unsafe {
            for n in 1..32 {
                libc::signal(n, libc::SIG_DFL); // Rust ignores SIGPIPE, and that would be inherited
            }
            libc::execve(c.as_ptr(), argv.as_ptr(), envp.as_ptr());
        }
        match io::Error::last_os_error() {
            e if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {}
            e => why = e,
        }
    }
    Err(match why.raw_os_error() {
        Some(libc::ENOENT) if program.contains('/') => format!("exec: {program:?}: stat {program}: no such file or directory"),
        Some(libc::ENOENT) => format!("exec: {program:?}: executable file not found in $PATH"),
        Some(libc::EACCES) => format!("exec: {program:?}: permission denied"),
        Some(libc::ENOEXEC) => format!("exec: {program:?}: exec format error (it is made for another processor, or a script without a #! line)"),
        _ => format!("exec: {program:?}: {why}"),
    }
    .into())
}

/// For --init: this process stays as number 1, passes signals on and collects orphans. The copy returns and becomes the program.
fn run_as_init(control: RawFd) -> Res<()> {
    // SAFETY: one thread, live locals, and only plain system calls.
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::sigprocmask(libc::SIG_BLOCK, &all, std::ptr::null_mut());
        let main = ok(libc::fork())?;
        if main == 0 {
            // So that Ctrl+C in a terminal reaches the program. Without a terminal this does nothing.
            libc::setpgid(0, 0);
            libc::tcsetpgrp(0, libc::getpid());
            libc::sigprocmask(libc::SIG_UNBLOCK, &all, std::ptr::null_mut());
            return Ok(());
        }
        libc::close(control);
        loop {
            let n = libc::sigwaitinfo(&all, std::ptr::null_mut());
            if n > 0 && n != libc::SIGCHLD {
                libc::kill(main, n);
            }
            let mut status = 0;
            loop {
                match libc::waitpid(-1, &mut status, libc::WNOHANG) {
                    pid if pid == main => libc::_exit(super::run::exit_code(status) as i32),
                    pid if pid <= 0 => break,
                    _ => {}
                }
            }
        }
    }
}

fn give_up_rights(s: &Sandbox, user: &User) -> Res<()> {
    #[repr(C)]
    struct Head(u32, i32);
    let part = |n: u32| (s.rights >> (32 * n)) as u32;
    // effective, permitted, inheritable: first the low half, then the high half
    let data = [part(0), part(0), 0, part(1), part(1), 0];
    // SAFETY: plain calls; the pointers are to live locals of the layout the kernel documents.
    unsafe {
        let none: libc::c_ulong = 0;
        for right in 0..64 as libc::c_ulong {
            if s.rights >> right & 1 == 0 && libc::prctl(libc::PR_CAPBSET_DROP, right, none, none, none) != 0 {
                break; // the kernel does not know rights with higher numbers
            }
        }
        if s.no_new_rights {
            ok(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1 as libc::c_ulong, none, none, none))?;
        }
        if s.filter {
            let program = filter(s.rights >> 21 & 1 == 1); // 21 = CAP_SYS_ADMIN
            let p = libc::sock_fprog { len: program.len() as u16, filter: program.as_ptr() as *mut _ };
            at(ok(libc::syscall(libc::SYS_seccomp, libc::SECCOMP_SET_MODE_FILTER, 0, &p)), "restricting system calls")?;
        }
        at(ok(libc::setgroups(user.groups.len(), user.groups.as_ptr())), "setting the groups")?;
        at(ok(libc::setresgid(user.gid, user.gid, user.gid)), "changing the group")?;
        at(ok(libc::setresuid(user.uid, user.uid, user.uid)), "changing the user")?; // takes every right away, unless it is root
        if user.uid == 0 {
            at(ok(libc::syscall(libc::SYS_capset, &Head(0x2008_0522, 0), data.as_ptr())), "limiting root's rights")?;
        }
    }
    Ok(())
}

/// Refuses system calls that a container has no business with and that the kernel would otherwise allow,
/// and any call newer than this list. The rest is up to the rights a container has.
fn filter(admin: bool) -> Vec<libc::sock_filter> {
    const NEWEST: u32 = 462;
    // The same calls for every processor: keyrings, userfaultfd, io_uring
    let always = [libc::SYS_add_key, libc::SYS_request_key, libc::SYS_keyctl, libc::SYS_userfaultfd, libc::SYS_io_uring_setup, libc::SYS_io_uring_enter, libc::SYS_io_uring_register].map(|n| n as u32);
    // bpf, perf, mounts, namespaces, fanotify
    let admin_only = [libc::SYS_bpf, libc::SYS_perf_event_open, libc::SYS_mount, libc::SYS_umount2, libc::SYS_pivot_root, libc::SYS_unshare, libc::SYS_setns, libc::SYS_open_tree, libc::SYS_move_mount, libc::SYS_fsopen, libc::SYS_fsconfig, libc::SYS_fsmount, libc::SYS_fspick, libc::SYS_mount_setattr, libc::SYS_fanotify_init].map(|n| n as u32);
    // Intel and AMD also have an older number for lookup_dcookie.
    #[cfg(target_arch = "x86_64")]
    let admin_only = admin_only.into_iter().chain([212]).collect::<Vec<_>>();
    let op = |code: u32, jt: usize, jf: usize, k: u32| libc::sock_filter { code: code as u16, jt: jt as u8, jf: jf as u8, k };
    let (load, equal, greater, any_bit, answer) = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K, libc::BPF_JMP | libc::BPF_JGT | libc::BPF_K, libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K, libc::BPF_RET | libc::BPF_K);
    let refuse = |e: i32| libc::SECCOMP_RET_ERRNO | e as u32;
    let half = |always: &[u32], admin_only: &[u32], clone: u32, socket: u32| {
        let mut p = vec![op(load, 0, 0, 0), op(greater, 0, 1, NEWEST), op(answer, 0, 0, refuse(libc::ENOSYS))];
        // The line between a virtual machine and its host is not for containers: folders of the Mac or of Windows come through it.
        p.extend([op(equal, 0, 4, socket), op(load, 0, 0, 16), op(equal, 0, 1, libc::AF_VSOCK as u32), op(answer, 0, 0, refuse(libc::EAFNOSUPPORT)), op(load, 0, 0, 0)]);
        for n in always.iter().chain(if admin { &[] } else { admin_only }) {
            p.extend([op(equal, 0, 1, *n), op(answer, 0, 0, refuse(libc::EPERM))]);
        }
        if !admin {
            // clone3 hides its flags from us, so programs are sent back to clone, where new namespaces are refused.
            p.extend([op(equal, 0, 1, 435), op(answer, 0, 0, refuse(libc::ENOSYS)), op(equal, 0, 3, clone), op(load, 0, 0, 16), op(any_bit, 0, 1, 0x7E02_0000), op(answer, 0, 0, refuse(libc::EPERM))]);
        }
        p.push(op(answer, 0, 0, libc::SECCOMP_RET_ALLOW));
        p
    };
    // The processor mode a call comes from, as the kernel names it.
    let mode = if cfg!(target_arch = "x86_64") { 0xC000_003E } else { 0xC000_00B7 };
    let wide = half(&always, &admin_only, libc::SYS_clone as u32, libc::SYS_socket as u32);
    let mut p = vec![op(load, 0, 0, 4), op(equal, 0, wide.len(), mode)];
    p.extend(wide);
    // 32-bit programs number their calls differently. On ARM they are refused, because Apple's processors cannot run them anyway.
    #[cfg(target_arch = "x86_64")]
    {
        p.extend([op(equal, 1, 0, 0x4000_0003), op(answer, 0, 0, libc::SECCOMP_RET_KILL_PROCESS)]);
        p.extend(half(&[286, 287, 288, 374, 425, 426, 427], &[357, 336, 21, 52, 22, 217, 310, 346, 428, 429, 430, 431, 432, 433, 442, 338, 253], 120, 359));
    }
    #[cfg(not(target_arch = "x86_64"))]
    p.push(op(answer, 0, 0, libc::SECCOMP_RET_KILL_PROCESS));
    p
}

#[derive(Debug, PartialEq)]
pub struct User {
    pub uid: u32,
    pub gid: u32,
    groups: Vec<u32>,
    home: String,
}

/// Reads "name", "1000", "name:group" and "1000:1000" against the container's own user list.
pub fn find_user(wanted: &str, extra: &[String], passwd: &str, group: &str) -> Res<User> {
    let rows = |t: &str| t.lines().map(|l| l.split(':').map(str::to_owned).collect::<Vec<_>>()).filter(|r| r.len() >= 4).collect::<Vec<_>>();
    let (users, groups) = (rows(passwd), rows(group));
    let (name, group) = wanted.split_once(':').unwrap_or((wanted, ""));
    let name = crate::first(name, "0");
    let row = users.iter().find(|r| r[0] == name || r[2] == name);
    let uid = match row {
        Some(r) => r[2].parse()?,
        None => name.parse().map_err(|_| format!("unable to find user {name}: no matching entries in passwd file"))?,
    };
    let group_id = |g: &str| -> Res<u32> {
        match groups.iter().find(|r| r[0] == g) {
            Some(r) => Ok(r[2].parse()?),
            None => Ok(g.parse().map_err(|_| format!("unable to find group {g}: no matching entries in group file"))?),
        }
    };
    let mut also = extra.iter().map(|g| group_id(g)).collect::<Res<Vec<_>>>()?;
    let gid = match (group, row) {
        ("", Some(r)) => {
            also.extend(groups.iter().filter(|g| g[3].split(',').any(|m| m == r[0])).filter_map(|g| g[2].parse::<u32>().ok()));
            r[3].parse()?
        }
        ("", None) => 0,
        (g, _) => group_id(g)?,
    };
    let home = row.and_then(|r| r.get(5)).filter(|h| !h.is_empty()).map_or("/", String::as_str).to_owned();
    Ok(User { uid, gid, groups: also, home })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the filter answers to a call, worked out as the kernel does it.
    fn answer(p: &[libc::sock_filter], mode: u32, call: u32, first: u32) -> u32 {
        let (mut a, mut i) = (0u32, 0);
        loop {
            let o = p[i];
            i += 1 + match o.code as u32 {
                0x20 => { a = match o.k { 0 => call, 4 => mode, 16 => first, k => panic!("reads {k}") }; 0 }
                0x15 => if a == o.k { o.jt } else { o.jf },
                0x25 => if a > o.k { o.jt } else { o.jf },
                0x45 => if a & o.k != 0 { o.jt } else { o.jf },
                0x06 => return o.k,
                c => panic!("operation {c:#x}"),
            } as usize;
        }
    }

    #[test]
    fn filtered_calls() {
        let (allow, no) = (libc::SECCOMP_RET_ALLOW, |e: i32| libc::SECCOMP_RET_ERRNO | e as u32);
        let mode = if cfg!(target_arch = "x86_64") { 0xC000_003E } else { 0xC000_00B7 };
        for admin in [false, true] {
            let p = filter(admin);
            let ask = |call: libc::c_long, first: i32| answer(&p, mode, call as u32, first as u32);
            assert!(p.len() < 256);
            assert_eq!(ask(libc::SYS_socket, libc::AF_INET), allow);
            assert_eq!(ask(libc::SYS_socket, libc::AF_UNIX), allow);
            assert_eq!(ask(libc::SYS_socket, libc::AF_VSOCK), no(libc::EAFNOSUPPORT));
            assert_eq!(ask(libc::SYS_read, 0), allow);
            assert_eq!(ask(libc::SYS_keyctl, 0), no(libc::EPERM));
            assert_eq!(ask(libc::SYS_mount, 0), if admin { allow } else { no(libc::EPERM) });
            assert_eq!(ask(libc::SYS_clone, libc::CLONE_NEWUSER), if admin { allow } else { no(libc::EPERM) });
            assert_eq!(ask(libc::SYS_clone, libc::SIGCHLD), allow);
            #[cfg(target_arch = "x86_64")]
            assert_eq!([libc::AF_INET, libc::AF_VSOCK].map(|f| answer(&p, 0x4000_0003, 359, f as u32)), [allow, no(libc::EAFNOSUPPORT)]);
        }
    }

    #[test]
    fn users() {
        let passwd = "root:x:0:0:root:/root:/bin/sh\nnode:x:1000:1001::/home/node:/bin/sh\nbroken\n";
        let group = "root:x:0:\nwheel:x:10:root,node\nnode:x:1001:\naudio:x:29:nodejs\n";
        let find = |u: &str| find_user(u, &[], passwd, group).map(|u| (u.uid, u.gid, u.groups, u.home)).map_err(|e| e.to_string());
        assert_eq!(find(""), Ok((0, 0, vec![10], "/root".into())));
        assert_eq!(find("node"), Ok((1000, 1001, vec![10], "/home/node".into())));
        assert_eq!(find("1000"), find("node"));
        assert_eq!(find("node:audio"), Ok((1000, 29, vec![], "/home/node".into())));
        assert_eq!(find("5000"), Ok((5000, 0, vec![], "/".into())));
        assert_eq!(find("5000:6"), Ok((5000, 6, vec![], "/".into())));
        assert!(find("nobody").is_err() && find("node:nobody").is_err());
        assert_eq!(find_user("node", &["audio".into(), "77".into()], passwd, group).unwrap().groups, [29, 77, 10]);
    }
}
