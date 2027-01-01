//! Image layers as plain folders, stacked by the kernel's overlay file system, and the archives they come from.
use super::{registry::hex, sys::*};
use crate::Res;
use flate2::read::MultiGzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{File, Metadata},
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{Condvar, Mutex},
};

/// A folder below every image with the few things a container needs mounted over,
/// so they never end up in an image built from it.
fn base(layers: &Path) -> PathBuf {
    layers.join("base")
}

pub fn prepare(root: &Path) -> Res<()> {
    let base = base(&root.join("layers"));
    std::fs::create_dir_all(root.join("layers/work"))?;
    for d in ["proc", "sys", "dev", "etc", "tmp"] {
        std::fs::create_dir_all(base.join(d))?;
    }
    std::fs::set_permissions(base.join("tmp"), std::fs::Permissions::from_mode(0o1777))?;
    for f in ["hosts", "hostname", "resolv.conf"] {
        File::create(base.join("etc").join(f))?;
    }
    Ok(())
}

pub fn create_writable(dir: &Path, _parents: &[PathBuf]) -> Res<()> {
    for d in ["upper", "work", "merged"] {
        std::fs::create_dir_all(dir.join(d))?;
    }
    Ok(())
}

/// Stacks the layers, nearest first, with the writable folder on top. Returns the place to use as root.
/// `brief`: the writable folder is deleted after this use, so nothing in it has to reach the disk. Otherwise the kernel
/// writes everything out when the stack is taken apart, which takes longer than all the rest of a short container.
pub fn mount(dir: &Path, parents: &[PathBuf], brief: bool) -> Res<String> {
    let merged = dir.join("merged");
    let open = |p: &Path| -> Res<OwnedFd> {
        let c = text(p)?;
        // SAFETY: the path is NUL-terminated; the new descriptor is ours alone.
        at(ok(unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC | libc::O_DIRECTORY) }), p.display()).map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
    };
    let layers = dir.ancestors().map(|d| d.join("layers")).find(|d| d.is_dir()).ok_or("the layers folder is missing")?;
    let lower = parents.iter().map(|p| open(p)).chain([open(&base(&layers))]).collect::<Res<Vec<_>>>()?;
    let (upper, work) = (open(&dir.join("upper"))?, open(&dir.join("work"))?);
    // Open files as names keep the text short enough for any number of layers, and free of special characters.
    let name = |fd: &OwnedFd| format!("/proc/self/fd/{}", fd.as_raw_fd());
    let list = lower.iter().map(name).collect::<Vec<_>>().join(":");
    // Without these, some kernels store changes in ways that only make sense together with the layers below.
    let plain = if rootless() { "userxattr" } else { "index=off,metacopy=off,redirect_dir=off" };
    // The kernel leaves a mark after a brief use, and refuses the folder as long as it is there.
    let _ = std::fs::remove_dir_all(dir.join("work/work/incompat"));
    let brief = if brief { ",volatile" } else { "" };
    // Device files in an image would open this computer's disks, so they are inert.
    super::sys::mount("overlay", &merged, "overlay", libc::MS_NODEV, &format!("lowerdir={list},upperdir={},workdir={},{plain}{brief}", name(&upper), name(&work)))?;
    Ok(merged.to_str().ok_or("the data folder name is not valid text")?.into())
}

pub fn unmount(dir: &Path) {
    super::sys::unmount(&dir.join("merged"));
}

pub fn remove_tree(dir: &Path) -> Res<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(format!("{}: {e}", dir.display()).into()),
        _ => Ok(()),
    }
}

pub fn disk_size(dir: &Path) -> u64 {
    super::api::folder_size(&dir.join("upper"))
}

/// Counts what is read and checksums it.
struct Watched<R, F> {
    from: R,
    done: u64,
    hash: Option<Sha256>,
    tell: F,
}
impl<R: Read, F: FnMut(u64) -> bool> Read for Watched<R, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.from.read(buf)?;
        self.done += n as u64;
        if let Some(h) = &mut self.hash {
            h.update(&buf[..n]);
        }
        if (self.tell)(self.done) { Ok(n) } else { Err(io::Error::other("cancelled")) }
    }
}

/// How an archive is packed, from its first bytes.
fn unpacker(start: &[u8]) -> Option<&'static str> {
    [(&b"\x1f\x8b"[..], "gzip"), (b"\x28\xb5\x2f\xfd", "zstd"), (b"BZh", "bzip2"), (b"\xfd7zXZ", "xz")].iter().find(|(m, _)| start.starts_with(m)).map(|m| m.1)
}

/// How much of a file has arrived, for whoever reads it while it is still being downloaded.
#[derive(Default)]
pub struct Arriving(Mutex<(u64, Option<bool>)>, Condvar);
impl Arriving {
    pub fn came(&self, bytes: u64) {
        self.0.lock().unwrap().0 = bytes;
        self.1.notify_all();
    }
    /// Nothing more comes: the file is complete, or the download failed.
    pub fn end(&self, complete: bool) {
        self.0.lock().unwrap().1 = Some(complete);
        self.1.notify_all();
    }
    pub fn over(&self) -> bool {
        self.0.lock().unwrap().1.is_some()
    }
    /// Waits until there is something to read at this place. False: the file ends here.
    fn wait(&self, at: u64) -> io::Result<bool> {
        let s = self.1.wait_while(self.0.lock().unwrap(), |s| s.0 <= at && s.1.is_none()).unwrap();
        if s.1 == Some(false) { Err(io::Error::other("the download failed")) } else { Ok(s.0 > at) }
    }
}

/// Reads a file from its start, whatever place others are at. It may still be growing.
struct Following<'a> {
    file: File,
    at: u64,
    more: Option<&'a Arriving>,
}
impl Read for Following<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let more = self.more.map(|m| m.wait(self.at)).transpose()?;
            let n = std::os::unix::fs::FileExt::read_at(&self.file, buf, self.at)?;
            // A download that has to start over makes the file short again for a moment.
            if n == 0 && !buf.is_empty() && more == Some(true) {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            self.at += n as u64;
            return Ok(n);
        }
    }
}

/// Undoes the compression of a file. gzip is built in; the rare others need their program.
fn plain<'a>(mut file: File, more: Option<&'a Arriving>, tell: impl FnMut(u64) -> bool + Send + 'a) -> Res<Box<dyn Read + Send + 'a>> {
    let mut start = Vec::new();
    Following { file: file.try_clone()?, at: 0, more }.take(6).read_to_end(&mut start)?;
    let from = |file| BufReader::with_capacity(1 << 18, Watched { from: Following { file, at: 0, more }, done: 0, hash: None, tell });
    Ok(match unpacker(&start) {
        None => Box::new(from(file)),
        Some("gzip") => Box::new(MultiGzDecoder::new(from(file))),
        Some(program) => {
            if let Some(m) = more {
                m.wait(u64::MAX)?; // that program cannot know that more comes
            }
            file.rewind()?;
            Box::new(unpack_with(program, file.into())?)
        }
    })
}

fn unpack_with(program: &str, from: Stdio) -> Res<Finished> {
    let child = Command::new(program).arg("-dc").stdin(from).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    Ok(Finished(child.map_err(|e| format!("this archive is compressed with {program}, which could not start: {e}"))?))
}

/// The output of a program that has to succeed.
struct Finished(std::process::Child);
impl Read for Finished {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.stdout.as_mut().unwrap().read(buf)? {
            0 if !buf.is_empty() && !self.0.wait()?.success() => Err(io::Error::other("the archive is damaged")),
            n => Ok(n),
        }
    }
}
impl Drop for Finished {
    fn drop(&mut self) {
        let _ = (self.0.kill(), self.0.wait());
    }
}

/// Unpacks a layer and checks it. Returns the size of its files. `more`: the archive is still being downloaded.
pub fn import(blob: File, more: Option<&Arriving>, dest: &Path, _parents: &[PathBuf], diff_id: &str, progress: impl FnMut(u64) -> bool + Send) -> Res<u64> {
    let (size, got) = unpack_layer(blob, more, dest, progress)?;
    if got != diff_id {
        return Err("a layer does not match its checksum".into());
    }
    Ok(size)
}

/// Returns the size of the files, and the checksum of the archive without its compression.
pub fn unpack_layer(blob: File, more: Option<&Arriving>, dest: &Path, progress: impl FnMut(u64) -> bool + Send) -> Res<(u64, String)> {
    std::fs::create_dir_all(dest)?;
    let from = plain(blob, more, progress)?;
    extract_layer(from, dest)
}

fn extract_layer(from: impl Read + Send, dest: &Path) -> Res<(u64, String)> {
    inside(Root::Folder(dest), move || {
        let mut from = Watched { from, done: 0, hash: Some(Sha256::new()), tell: |_| true };
        let size = extract(&mut from, Path::new("/"), &How { layer: true, ..Default::default() })?;
        io::copy(&mut from, &mut io::sink())?; // the checksum includes the padding at the end
        Ok((size, format!("sha256:{}", hex(&from.hash.take().unwrap().finalize()))))
    })
}

#[derive(Default, Clone)]
pub struct How {
    /// Translate between the overlay file system's marks for deleted files and those in image layers.
    pub layer: bool,
    /// Leave out times, so equal files give equal archives.
    pub timeless: bool,
    /// Do not read the files, and write as many zeros instead.
    pub measure: bool,
    pub owner: Option<(u32, u32)>,
    pub mode: Option<u32>,
}

fn opaque() -> &'static std::ffi::CStr {
    if rootless() { c"user.overlay.opaque" } else { c"trusted.overlay.opaque" }
}

pub(super) fn set_xattr(path: &Path, name: &std::ffi::CStr, value: &[u8]) -> io::Result<()> {
    let p = text(path)?;
    // SAFETY: both names are NUL-terminated and the length is the value's own.
    ok(unsafe { libc::lsetxattr(p.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0) }).map(drop)
}

pub(super) fn xattrs(path: &Path) -> io::Result<Vec<(String, Vec<u8>)>> {
    let p = text(path)?;
    // SAFETY: without a buffer it only says how much there is. Most files have none, and then this is all.
    if unsafe { libc::llistxattr(p.as_ptr(), std::ptr::null_mut(), 0) } == 0 {
        return Ok(vec![]);
    }
    let (mut names, mut value) = (vec![0u8; 65536], vec![0u8; 65536]);
    // SAFETY: the buffer is as long as we say.
    let n = match ok(unsafe { libc::llistxattr(p.as_ptr(), names.as_mut_ptr().cast(), names.len()) } as i64) {
        Err(e) if e.raw_os_error() == Some(libc::EOPNOTSUPP) => return Ok(vec![]),
        n => n? as usize,
    };
    let mut out = vec![];
    for name in names[..n].split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let Ok(name) = std::str::from_utf8(name) else { continue };
        if name.starts_with("trusted.") || name.starts_with("user.overlay.") || name == "security.selinux" {
            continue;
        }
        let c = text(name)?;
        // SAFETY: as above.
        let n = ok(unsafe { libc::lgetxattr(p.as_ptr(), c.as_ptr(), value.as_mut_ptr().cast(), value.len()) } as i64)?;
        out.push((name.to_owned(), value[..n as usize].to_vec()));
    }
    out.sort();
    Ok(out)
}

/// A name from an archive as a path below `to`, or nothing for the top folder itself.
fn below(to: &Path, name: &Path) -> Res<Option<PathBuf>> {
    let mut out = to.to_path_buf();
    for c in name.components() {
        match c {
            Component::Normal(n) => out.push(n),
            Component::ParentDir => return Err(format!("the archive contains an unsafe path: {}", name.display()).into()),
            _ => {}
        }
    }
    Ok(Some(out).filter(|o| o != to))
}

/// Programs in Go may add their own bits for links and folders, which need the binary form that the tar library cannot read here.
fn mode_of(h: &tar::Header) -> io::Result<u32> {
    match h.as_old().mode {
        [first, .., a, b] if first & 0x80 != 0 => Ok(u16::from_be_bytes([a, b]).into()),
        _ => h.mode(),
    }
}

/// Unpacks an archive into a folder. Only to be used with a root folder that contains nothing else worth protecting.
pub fn extract(from: impl Read, to: &Path, how: &How) -> Res<u64> {
    let mut archive = tar::Archive::new(from);
    archive.set_preserve_permissions(true);
    archive.set_preserve_ownerships(true);
    let (mut size, mut times, mut buf) = (0, vec![], vec![0; 128 << 10]);
    make_folders(to, how.owner)?;
    for entry in archive.entries()? {
        let mut e = entry?;
        let Some(path) = below(to, &e.path()?)? else { continue };
        let (parent, name) = (path.parent().unwrap().to_path_buf(), path.file_name().unwrap().as_bytes().to_vec());
        make_folders(&parent, how.owner)?;
        if how.layer && name.starts_with(b".wh.") {
            if name == b".wh..wh..opq" {
                at(set_xattr(&parent, opaque(), b"y"), parent.display())?;
            } else if !name.starts_with(b".wh..wh.") {
                let hidden = text(parent.join(std::ffi::OsStr::from_bytes(&name[4..])))?;
                // SAFETY: the path is NUL-terminated. Device 0/0 is how overlayfs marks a deleted file.
                at(ok(unsafe { libc::mknod(hidden.as_ptr(), libc::S_IFCHR, 0) }).or_else(|e| if e.kind() == io::ErrorKind::AlreadyExists { Ok(0) } else { Err(e) }), path.display())?;
            }
            continue;
        }
        let kind = e.header().entry_type();
        let old = if how.layer { std::fs::symlink_metadata(&path) } else { std::fs::metadata(&path).or_else(|_| std::fs::symlink_metadata(&path)) }.ok();
        match old {
            Some(m) if m.is_dir() && kind.is_dir() && std::fs::symlink_metadata(&path)?.is_symlink() => continue, // a link to a folder stays
            Some(m) if m.is_dir() && kind.is_dir() => {}
            Some(m) if m.is_dir() && !how.layer => return Err(format!("cannot overwrite the folder {} with a file", path.display()).into()),
            Some(m) if m.is_dir() => std::fs::remove_dir_all(&path)?,
            Some(_) => std::fs::remove_file(&path)?,
            None => {}
        }
        let mut extra = vec![];
        if let Some(all) = e.pax_extensions()? {
            for x in all {
                let x = x?;
                if let Some(name) = x.key().ok().and_then(|k| k.strip_prefix("SCHILY.xattr.")) {
                    extra.push((name.to_owned(), x.value_bytes().to_vec()));
                }
            }
        }
        if kind.is_hard_link() {
            let target = e.link_name()?.and_then(|l| below(to, &l).transpose()).ok_or("a link without a target")??;
            at(std::fs::hard_link(&target, &path), path.display())?;
            continue;
        }
        if kind.is_block_special() || kind.is_character_special() {
            continue; // these would do nothing in a container anyway
        }
        let (owner, mode) = (how.owner.unwrap_or((e.header().uid()? as u32, e.header().gid()? as u32)), how.mode.map_or_else(|| mode_of(e.header()), Ok)? & 0o7777);
        if kind.is_fifo() {
            let p = text(&path)?;
            // SAFETY: the path is NUL-terminated.
            ok(unsafe { libc::mkfifo(p.as_ptr(), 0o600) })?;
        } else if kind.is_file() && !e.path_bytes().ends_with(b"/") {
            // Most of an archive. In larger pieces than the library does it, and everything about the file is set only once.
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(e.header().mtime()?.max(1));
            let mut write = |e: &mut tar::Entry<_>| -> io::Result<()> {
                let mut f = File::create_new(&path)?;
                let mut left = e.size();
                while left > 0 {
                    let n = match e.read(&mut buf) {
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        n => n?,
                    };
                    if n == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    f.write_all(&buf[..n])?;
                    left -= n as u64;
                }
                std::os::unix::fs::fchown(&f, Some(owner.0), Some(owner.1))?;
                f.set_permissions(std::fs::Permissions::from_mode(mode))?; // after the owner, which resets some bits
                f.set_times(std::fs::FileTimes::new().set_accessed(time).set_modified(time))
            };
            size += e.size();
            at(write(&mut e), path.display())?;
        } else {
            size += e.size();
            at(e.unpack(&path), path.display())?;
        }
        if kind.is_dir() || kind.is_symlink() {
            times.push((path.clone(), e.header().mtime()?));
        }
        if !kind.is_file() && (kind.is_fifo() || how.owner.is_some() || how.mode.is_some()) {
            std::os::unix::fs::lchown(&path, Some(owner.0), Some(owner.1))?;
            if !kind.is_symlink() && !(kind.is_dir() && how.mode.is_some()) {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?; // after the owner, which resets some bits
            }
        }
        for (name, value) in extra {
            if let Err(e) = set_xattr(&path, &text(&name)?, &value) {
                eprintln!("{}: the attribute {name} was not kept: {e}", path.display());
            }
        }
    }
    // Last, because every file written into a folder changes the folder's time.
    for (path, time) in times {
        let (p, t) = (text(&path)?, libc::timespec { tv_sec: time as i64, tv_nsec: 0 });
        // SAFETY: the path is NUL-terminated and two times are passed. A later entry may have replaced the path, so failing is fine.
        unsafe { libc::utimensat(libc::AT_FDCWD, p.as_ptr(), [t, t].as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
    }
    Ok(size)
}

fn make_folders(path: &Path, owner: Option<(u32, u32)>) -> Res<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(up) = path.parent() {
        make_folders(up, owner)?;
    }
    at(std::fs::create_dir(path), path.display())?;
    if let Some((u, g)) = owner {
        std::os::unix::fs::chown(path, Some(u), Some(g))?;
    }
    Ok(())
}

/// How long the archive of a layer will be, from its names and sizes alone.
pub fn packed_size(dir: &Path) -> Res<u64> {
    struct Count<'a>(&'a mut u64);
    impl Write for Count<'_> {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            *self.0 += b.len() as u64;
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut size = 0;
    pack(Count(&mut size), &[(dir.to_path_buf(), PathBuf::new())], &How { layer: true, measure: true, ..Default::default() })?;
    Ok(size)
}

/// Writes files and folders, each under the given name, as an archive. In small pieces, so `out` may need a buffer.
pub fn pack(out: impl Write, items: &[(PathBuf, PathBuf)], how: &How) -> Res<()> {
    let mut b = tar::Builder::new(out);
    let (mut links, mut buf) = (HashMap::new(), vec![0; 64 << 10]);
    for (path, name) in items {
        pack_one(&mut b, path, name, how, &mut links, &mut buf)?;
    }
    b.into_inner()?.flush()?;
    Ok(())
}

fn pack_one(b: &mut tar::Builder<impl Write>, path: &Path, name: &Path, how: &How, links: &mut HashMap<(u64, u64), PathBuf>, buf: &mut [u8]) -> Res<()> {
    let m = at(std::fs::symlink_metadata(path), path.display())?;
    let kind = m.file_type();
    let mut h = tar::Header::new_gnu();
    h.set_metadata(&m);
    if how.timeless {
        h.set_mtime(0);
    }
    if kind.is_socket() {
        return Ok(());
    }
    if how.layer && kind.is_char_device() && m.rdev() == 0 {
        let mut mark = std::ffi::OsString::from(".wh.");
        mark.push(name.file_name().unwrap_or_default());
        return Ok(b.append_data(&mut empty(&h), name.with_file_name(mark), io::empty())?);
    }
    if !m.is_dir() && m.nlink() > 1 {
        if let Some(first) = links.get(&(m.dev(), m.ino())) {
            h.set_entry_type(tar::EntryType::Link);
            h.set_size(0);
            return Ok(b.append_link(&mut h, name, first)?);
        }
        links.insert((m.dev(), m.ino()), name.to_owned());
    }
    let extra = xattrs(path)?;
    let extra: Vec<_> = extra.iter().map(|(k, v)| (format!("SCHILY.xattr.{k}"), v)).collect();
    if !extra.is_empty() {
        b.append_pax_extensions(extra.iter().map(|(k, v)| (k.as_str(), v.as_slice())))?;
    }
    if m.is_dir() {
        if name.as_os_str().is_empty() {
            // The top folder itself has no name in an archive.
        } else {
            b.append_data(&mut h, name, io::empty())?;
        }
        if how.layer && is_opaque(path)? {
            b.append_data(&mut empty(&h), name.join(".wh..wh..opq"), io::empty())?;
        }
        let mut list = std::fs::read_dir(path)?.map(|e| e.map(|e| e.file_name())).collect::<io::Result<Vec<_>>>()?;
        list.sort();
        for n in list {
            pack_one(b, &path.join(&n), &name.join(&n), how, links, buf)?;
        }
        return Ok(());
    }
    if kind.is_symlink() {
        return Ok(b.append_link(&mut h, name, std::fs::read_link(path)?)?);
    }
    if kind.is_file() {
        // The size is already written, so a file that changes meanwhile is cut or filled up. The library only writes the
        // start of the entry, because it would copy the content in very small pieces.
        let whole = m.len().next_multiple_of(512);
        b.append_data(&mut h, name, io::empty())?;
        if how.measure {
            static ZEROS: [u8; 64 << 10] = [0; 64 << 10];
            let mut left = whole;
            while left > 0 {
                let n = left.min(ZEROS.len() as u64);
                b.get_mut().write_all(&ZEROS[..n as usize])?;
                left -= n;
            }
            return Ok(());
        }
        let mut f = at(File::open(path), path.display())?.chain(io::repeat(0)).take(whole);
        let (out, mut left) = (b.get_mut(), m.len());
        loop {
            let n = match f.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                n => at(n, path.display())?,
            };
            if n == 0 {
                return Ok(());
            }
            let real = left.min(n as u64) as usize;
            buf[real..n].fill(0); // it may have grown, and this is only the padding
            left -= real as u64;
            out.write_all(&buf[..n])?;
        }
    }
    device(&mut h, &m)?;
    Ok(b.append_data(&mut h, name, io::empty())?)
}

fn empty(like: &tar::Header) -> tar::Header {
    let mut h = like.clone();
    h.set_entry_type(tar::EntryType::Regular);
    h.set_mode(0o600);
    h.set_size(0);
    h
}

fn device(h: &mut tar::Header, m: &Metadata) -> Res<()> {
    h.set_size(0);
    h.set_device_major(libc::major(m.rdev()))?;
    Ok(h.set_device_minor(libc::minor(m.rdev()))?)
}

fn is_opaque(path: &Path) -> Res<bool> {
    let (p, mut v) = (text(path)?, [0u8; 1]);
    // SAFETY: the buffer is as long as we say.
    Ok(unsafe { libc::lgetxattr(p.as_ptr(), opaque().as_ptr(), v.as_mut_ptr().cast(), 1) } == 1 && v[0] == b'y')
}

/// The checksum a folder has as a layer, and the size of its files.
pub fn checksum(dir: &Path) -> Res<String> {
    struct Sum(Sha256);
    impl Write for Sum {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.update(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut sum = Sum(Sha256::new());
    pack(&mut sum, &[(dir.to_owned(), PathBuf::new())], &How { layer: true, ..Default::default() })?;
    Ok(format!("sha256:{}", hex(&sum.0.finalize())))
}

/// What a container changed: 0 = modified, 1 = added, 2 = deleted.
/// shortcut: a new file below a folder that was deleted and made again counts as modified; follow opaque marks if that matters
pub fn changes(disk: &Path, parents: &[PathBuf]) -> Res<Vec<(u8, PathBuf)>> {
    fn gone(m: &Metadata) -> bool {
        m.file_type().is_char_device() && m.rdev() == 0
    }
    fn walk(upper: &Path, at: &Path, parents: &[PathBuf], out: &mut Vec<(u8, PathBuf)>) -> Res<()> {
        let mut list = std::fs::read_dir(upper.join(at))?.collect::<io::Result<Vec<_>>>()?;
        list.sort_by_key(|e| e.file_name());
        for e in list {
            let (m, path) = (e.metadata()?, at.join(e.file_name()));
            let before = parents.iter().find_map(|p| std::fs::symlink_metadata(p.join(&path)).ok()).is_some_and(|m| !gone(&m));
            out.push((if gone(&m) { 2 } else { !before as u8 }, path.clone()));
            if m.is_dir() {
                walk(upper, &path, parents, out)?;
            }
        }
        Ok(())
    }
    let mut out = vec![];
    walk(&disk.join("upper"), Path::new(""), parents, &mut out)?;
    Ok(out)
}

/// Copies between two places that each have their own idea of "/".
pub fn transfer(from: Root, items: &[(PathBuf, PathBuf)], to: Root, folder: &Path, how: &How) -> Res<()> {
    let (r, w) = io::pipe()?;
    // Room for several pieces, so that the two sides do not wait for each other at every one. Without it, it is only slower.
    // SAFETY: plain call on a pipe we own.
    unsafe { libc::fcntl(w.as_raw_fd(), libc::F_SETPIPE_SZ, 256 << 10) };
    std::thread::scope(|s| {
        let reading = s.spawn(move || inside(from, move || pack(BufWriter::with_capacity(1 << 16, w), items, how)));
        let written = inside(to, move || extract(BufReader::with_capacity(1 << 16, r), folder, how));
        // The first problem on the reading side is usually the cause of any on the other.
        reading.join().map_err(|_| "copying ended unexpectedly")??;
        written.map(drop)
    })
}

/// Hands on what is read without its compression.
fn plainly<T>(mut from: impl Read + Send, work: impl FnOnce(&mut (dyn Read + Send)) -> Res<T>) -> Res<T> {
    let mut start = vec![];
    from.by_ref().take(6).read_to_end(&mut start)?;
    let kind = unpacker(&start);
    let mut from = BufReader::with_capacity(1 << 16, io::Cursor::new(start).chain(from));
    match kind {
        None => work(&mut from),
        Some("gzip") => work(&mut MultiGzDecoder::new(from)),
        Some(program) => std::thread::scope(|s| {
            let mut child = unpack_with(program, Stdio::piped())?;
            let mut input = child.0.stdin.take().unwrap();
            // Ends with an error when the program does, which then says what is wrong.
            s.spawn(move || io::copy(&mut from, &mut input));
            work(&mut child)
        }),
    }
}

/// Unpacks an archive the user gave us, whatever its compression.
pub fn unpack_archive(from: impl Read + Send, to: Root, folder: &Path, how: &How) -> Res<()> {
    plainly(from, |r| inside(to, move || extract(r, folder, how))).map(drop)
}

/// The same for a layer. Returns the size of its files and its checksum.
pub fn unpack_stream(from: impl Read + Send, dest: &Path) -> Res<(u64, String)> {
    std::fs::create_dir_all(dest)?;
    plainly(from, |r| extract_layer(r, dest))
}

/// Reads an archive of archives. `file` gets each name with what it is, which it need not read.
pub fn each_entry(from: impl Read + Send, mut file: impl FnMut(&str, Inner) -> Res<()>) -> Res<()> {
    plainly(from, |r| {
        for e in tar::Archive::new(r).entries()? {
            let mut e = e?;
            let (kind, name) = (e.header().entry_type(), e.path()?.to_path_buf());
            let Some(path) = tidy_name(Path::new(""), &name) else { continue };
            if kind.is_symlink() || kind.is_hard_link() {
                let to = e.link_name()?.ok_or("a link without a target")?;
                let from = if kind.is_symlink() { name.parent().unwrap_or(Path::new("")) } else { Path::new("") };
                if let Some(to) = tidy_name(from, &to) {
                    file(&path, Inner::Link(to))?;
                }
            } else if kind.is_file() {
                let mut start = vec![];
                e.by_ref().take(512).read_to_end(&mut start)?;
                let archive = unpacker(&start).is_some() || start.get(257..262) == Some(b"ustar") || path.ends_with(".tar") || !start.is_empty() && start.iter().all(|b| *b == 0);
                let size = e.size();
                let all = io::Cursor::new(start).chain(&mut e);
                file(&path, if archive { Inner::Archive(Box::new(Lent(all))) } else { Inner::File(size, Box::new(all)) })?;
            }
        }
        Ok(())
    })
}

pub enum Inner<'a> {
    Archive(Box<dyn Read + Send + 'a>),
    File(u64, Box<dyn Read + 'a>),
    /// The name of what it stands for.
    Link(String),
}

struct Lent<T>(T);
// SAFETY: only used for an entry of an archive whose source may move between threads. The thread that lends it out waits
// until the other one is done, so they never use it at the same time.
unsafe impl<T> Send for Lent<T> {}
impl<T: Read> Read for Lent<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

/// A name in an archive without detours. None: it leads out of it, or to nothing.
fn tidy_name(from: &Path, name: &Path) -> Option<String> {
    let mut out = PathBuf::new();
    for c in from.join(name).components() {
        match c {
            Component::Normal(n) => out.push(n),
            Component::ParentDir => if !out.pop() { return None },
            _ => {}
        }
    }
    out.to_str().filter(|o| !o.is_empty()).map(str::to_owned)
}

pub fn is_archive(path: &Path) -> bool {
    let mut start = vec![];
    let _ = File::open(path).and_then(|f| f.take(512).read_to_end(&mut start));
    unpacker(&start).is_some() || start.get(257..262) == Some(b"ustar")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An archive as an attacker would write it: the tar library itself refuses to make such names.
    fn archive(entries: &[(&str, tar::EntryType, &str)]) -> Vec<u8> {
        let mut out = vec![];
        for (name, kind, link) in entries {
            let mut h = tar::Header::new_ustar();
            h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            h.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
            h.set_entry_type(*kind);
            h.set_mode(if *kind == tar::EntryType::Directory { 0o755 } else { 0o644 });
            // SAFETY: plain calls.
            h.set_uid(unsafe { libc::getuid() } as u64);
            h.set_gid(unsafe { libc::getgid() } as u64);
            h.set_size(0);
            h.set_mtime(1000);
            h.set_cksum();
            out.extend(h.as_bytes());
        }
        out.extend([0; 1024]);
        out
    }

    #[test]
    fn unpacking_while_it_arrives() {
        let path = std::env::temp_dir().join(format!("cr8-arriving-{}", std::process::id()));
        let read = |more: &Arriving| {
            let mut all = vec![];
            plain(File::open(&path)?, Some(more), |_| true)?.read_to_end(&mut all).map(|_| all).map_err(crate::Error::from)
        };
        let text: Vec<u8> = (0..300_000u32).flat_map(|n| n.to_le_bytes()).collect();
        for complete in [true, false] {
            let (mut out, more) = (File::create(&path).unwrap(), Arriving::default());
            let got = std::thread::scope(|s| {
                let reading = s.spawn(|| read(&more).map_err(|e| e.to_string()));
                let mut done = 0;
                for piece in text.chunks(100_001) {
                    out.write_all(piece).unwrap();
                    done += piece.len() as u64;
                    more.came(done);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                more.end(complete);
                reading.join().unwrap()
            });
            if complete { assert!(got.unwrap() == text) } else { assert!(got.unwrap_err().contains("the download failed")) }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rights_as_go_writes_them() {
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o4755);
        assert_eq!(mode_of(&h).unwrap() & 0o7777, 0o4755);
        h.as_old_mut().mode = [0x80, 0, 0, 0, 0x08, 0, 0x01, 0xff]; // a link
        assert_eq!(mode_of(&h).unwrap() & 0o7777, 0o777);
    }

    #[test]
    fn archives_of_archives() {
        let (mut b, inner) = (tar::Builder::new(vec![]), archive(&[("f", tar::EntryType::Regular, "")]));
        let mut add = |name: &str, data: &[u8]| {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            b.append_data(&mut h, name, data).unwrap();
        };
        let mut packed = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        packed.write_all(&inner).unwrap();
        add("manifest.json", b"[]");
        add("blobs/one", &inner);
        add("blobs/two", &packed.finish().unwrap());
        add("none/layer.tar", &[0; 1024]);
        for (name, to) in [("b/layer.tar", "../blobs/one"), ("out", "../../x")] {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            b.append_link(&mut h, name, to).unwrap();
        }
        let mut seen = vec![];
        each_entry(&b.into_inner().unwrap()[..], |name, what| {
            seen.push(match what {
                Inner::Archive(from) => {
                    let mut all = vec![];
                    plainly(from, |r| Ok(r.read_to_end(&mut all)?))?;
                    format!("{name} {}", if all == inner { "same" } else { "other" })
                }
                Inner::File(size, _) => format!("{name} {size}"),
                Inner::Link(to) => format!("{name}>{to}"),
            });
            Ok(())
        }).unwrap();
        assert_eq!(seen, ["manifest.json 2", "blobs/one same", "blobs/two same", "none/layer.tar other", "b/layer.tar>blobs/one"]);
    }

    #[test]
    fn archives_cannot_leave_their_folder() {
        let dir = std::env::temp_dir().join(format!("cr8-layer-{}", std::process::id()));
        let to = dir.join("to");
        let unpack = |e: &[(&str, tar::EntryType, &str)]| extract(&archive(e)[..], &to, &How::default()).map_err(|e| e.to_string());
        use tar::EntryType::{Directory, Link, Regular, Symlink};
        assert!(unpack(&[("../out", Regular, "")]).unwrap_err().contains("unsafe path"));
        assert!(unpack(&[("a/../../out", Regular, "")]).unwrap_err().contains("unsafe path"));
        assert!(unpack(&[("x", Link, "../../etc/passwd")]).unwrap_err().contains("unsafe path"));
        unpack(&[("/abs", Regular, ""), ("d/e", Regular, ""), ("s", Symlink, "/etc"), ("h", Link, "abs"), ("d", Directory, ""), ("d/late", Regular, "")]).unwrap();
        assert!(to.join("abs").is_file() && to.join("d/e").is_file() && !dir.join("out").exists());
        assert_eq!(std::fs::metadata(to.join("h")).unwrap().ino(), std::fs::metadata(to.join("abs")).unwrap().ino());
        assert!(unpack(&[("d", Regular, "")]).unwrap_err().contains("cannot overwrite the folder"));

        // Packing what was unpacked keeps links together and gives the same bytes every time.
        let mut one = vec![];
        pack(&mut one, &[(to.clone(), PathBuf::new())], &How::default()).unwrap();
        let mut names = vec![];
        for e in tar::Archive::new(&one[..]).entries().unwrap() {
            let e = e.unwrap();
            assert_eq!(e.header().mtime().unwrap(), 1000, "{:?}", e.path());
            names.push(format!("{}{}", e.path().unwrap().display(), e.link_name().unwrap().map_or(String::new(), |l| format!(">{}", l.display()))));
        }
        assert_eq!(names, ["abs", "d", "d/e", "d/late", "h>abs", "s>/etc"]);
        assert_eq!(checksum(&to).unwrap(), checksum(&to).unwrap());

        // The length is known before, also of files with something in them.
        std::fs::write(to.join("full"), vec![7; 200_001]).unwrap();
        let mut whole = vec![];
        pack(&mut whole, &[(to.clone(), PathBuf::new())], &How { layer: true, ..Default::default() }).unwrap();
        assert_eq!(packed_size(&to).unwrap(), whole.len() as u64);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
