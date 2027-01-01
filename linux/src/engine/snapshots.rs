//! Snapshots: the state of a volume at one moment, to go back to later. Each is a complete folder of files, in which
//! everything that did not change since the one before is the same file on disk, so it takes no room again.
use super::{api::seconds, layer::{remove_tree, set_xattr, xattrs}, sys::{at, ok, text}, *};
use std::{collections::HashSet, fs::{File, Metadata}, io::{Read, Seek, SeekFrom, Write}, os::{fd::AsRawFd, unix::fs::{FileTypeExt, MetadataExt, PermissionsExt}}};

/// How many of those are kept that were made by themselves before going back.
const OWN: usize = 3;

impl Native {
    fn snapshots_of(&self, volume: &str) -> PathBuf {
        self.root.join("snapshots").join(volume)
    }

    pub(super) fn snapshots(&self) -> Vec<Value> {
        let below = |d: &Path| -> Vec<PathBuf> { std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect() };
        let mut all: Vec<Value> = below(&self.root.join("snapshots")).iter().flat_map(|v| below(v)).filter(|s| s.extension().is_none())
            .filter_map(|s| serde_json::from_slice(&std::fs::read(s.join("snapshot.json")).ok()?).ok()).collect();
        all.sort_by_key(|s: &Value| std::cmp::Reverse(s["Created"].as_i64()));
        all
    }

    fn snapshot(&self, volume: &str, id: &str) -> Api<(PathBuf, Value)> {
        let list = self.snapshots();
        let s = list.into_iter().find(|s| s["Volume"] == volume && s["Id"] == id).ok_or_else(|| missing(format!("no such snapshot of {volume}: {id}")))?;
        Ok((self.snapshots_of(volume).join(id), s))
    }

    /// Runs in a task of its own: whoever asked may go away, but no container may stay paused because of that.
    pub(super) async fn save_snapshot(self: &Arc<Self>, volume: &str, name: &str) -> Api<Value> {
        if volume.contains('/') {
            return Err(bad("this is not a volume's name"));
        }
        if name.chars().count() > 100 || name.chars().any(char::is_control) {
            return Err(bad("a snapshot's name can have 100 letters, on one line"));
        }
        let (n, volume, name) = (self.clone(), volume.to_owned(), name.to_owned());
        tokio::spawn(async move {
            let _one = n.snapping.lock().await;
            n.volume(&volume)?;
            let users = n.users(&volume);
            let mut still = Still::default();
            for c in &users {
                still.hold(c).await?;
            }
            n.copy_volume(&volume, &name, false).await
        }).await.map_err(|e| Fail::from(crate::Error::from(e)))?
    }

    fn users(&self, volume: &str) -> Vec<Arc<Container>> {
        self.volume_users(volume).iter().filter_map(|id| self.find(id).ok()).collect()
    }

    /// Nothing may write to the volume meanwhile.
    async fn copy_volume(self: &Arc<Self>, volume: &str, name: &str, own: bool) -> Api<Value> {
        let v = self.volume(volume)?;
        let base = self.snapshots_of(volume);
        let created = now();
        let time = stamp(created);
        let mut id: String = time[..19].chars().filter(char::is_ascii_digit).collect();
        while base.join(&id).exists() {
            id = (id.parse::<u64>().unwrap_or(0) + 1).to_string();
        }
        let before = self.snapshots().into_iter().find(|s| s["Volume"] == volume).and_then(|s| Some(base.join(s["Id"].as_str()?).join("_data")));
        let (from, part, to) = (PathBuf::from(v["Mountpoint"].as_str().unwrap_or("")), base.join(format!("{id}.part")), base.join(&id));
        let mut note = json!({ "Id": id, "Name": name, "Volume": volume, "Created": created, "CreatedAt": time, "Labels": v["Labels"], "Own": own });
        let note = blocking(move || {
            std::fs::create_dir_all(&part)?;
            let done = copy_tree(&from, &part.join("_data"), before.as_deref()).and_then(|(size, new)| {
                note["Size"] = json!(size);
                note["New"] = json!(new);
                save(&part.join("snapshot.json"), &note)?;
                Ok(std::fs::rename(&part, &to)?)
            });
            if done.is_err() {
                let _ = remove_tree(&part);
            }
            done.map(|()| note)
        }).await?;
        if own {
            for s in self.snapshots().iter().filter(|s| s["Volume"] == volume && s["Own"] == true).skip(OWN) {
                let old = base.join(s["Id"].as_str().unwrap_or(""));
                let _ = blocking(move || forget(&old)).await;
            }
        }
        Ok(note)
    }

    /// Puts a snapshot's files in place of the volume's. What was there becomes a snapshot itself first.
    pub(super) async fn restore_snapshot(self: &Arc<Self>, volume: &str, id: &str) -> Api<Value> {
        let (n, volume, id) = (self.clone(), volume.to_owned(), id.to_owned());
        tokio::spawn(async move {
            let _one = n.snapping.lock().await;
            let (dir, note) = n.snapshot(&volume, &id)?;
            let running: Vec<_> = n.users(&volume).into_iter().filter(|c| c.running()).collect();
            if let Some(c) = running.iter().find(|c| c.meta().host["AutoRemove"] == true) {
                return Err(conflict(format!("the container {} uses this volume and was started with --rm, so stopping it would delete it. Stop it yourself first", c.meta().name)));
            }
            for c in &running {
                match n.stop(c, seconds("", c)).await {
                    Ok(()) | Err(Fail(StatusCode::NOT_MODIFIED, _)) => {}
                    Err(e) => return Err(n.start_again(&running).await.err().unwrap_or(e)),
                }
            }
            let work = n.put_back(&volume, dir, &note).await;
            let started = n.start_again(&running).await;
            let saved = work?;
            started?;
            Ok(json!({ "Restored": note, "Before": saved }))
        }).await.map_err(|e| Fail::from(crate::Error::from(e)))?
    }

    async fn start_again(self: &Arc<Self>, list: &[Arc<Container>]) -> Api<()> {
        let mut problem = Ok(());
        for c in list.iter().filter(|c| !c.running()) {
            match self.start(c).await {
                Ok(()) | Err(Fail(StatusCode::NOT_MODIFIED, _)) => {}
                Err(Fail(s, e)) => problem = Err(Fail(s, format!("the container {} did not start again: {e}", c.meta().name))),
            }
        }
        problem
    }

    async fn put_back(self: &Arc<Self>, volume: &str, snapshot: PathBuf, note: &Value) -> Api<Value> {
        self.make_volume(volume, &note["Labels"])?; // it may have been deleted
        let mut still = Still::default();
        for c in &self.users(volume) {
            if c.running() {
                return Err(conflict(format!("the container {} started meanwhile. Nothing was changed", c.meta().name)));
            }
            still.hold(c).await?;
        }
        let dir = self.root.join("volumes").join(volume);
        let has_files = std::fs::read_dir(dir.join("_data"))?.next().is_some();
        let saved = if has_files { self.copy_volume(volume, "Before going back", true).await? } else { Value::Null };
        blocking(move || {
            let (now, new, old) = (dir.join("_data"), dir.join("_data.new"), dir.join("_data.old"));
            remove_tree(&new)?;
            remove_tree(&old)?;
            if let Err(e) = copy_tree(&snapshot.join("_data"), &new, None) {
                let _ = remove_tree(&new);
                return Err(format!("nothing was changed: {e}").into());
            }
            std::fs::rename(&now, &old)?;
            if let Err(e) = std::fs::rename(&new, &now) {
                std::fs::rename(&old, &now)?;
                return Err(e.into());
            }
            let _ = remove_tree(&old);
            Ok(())
        }).await?;
        Ok(saved)
    }

    pub(super) async fn remove_snapshot(self: &Arc<Self>, volume: &str, id: &str) -> Api<()> {
        let _one = self.snapping.lock().await;
        let (dir, _) = self.snapshot(volume, id)?;
        blocking(move || forget(&dir)).await?;
        let _ = std::fs::remove_dir(self.snapshots_of(volume)); // only works without any left
        Ok(())
    }

    /// A snapshot as a .tar.gz.
    pub(super) fn pack_snapshot(&self, volume: &str, id: &str) -> Api<crate::http::Body> {
        let files = self.snapshot(volume, id)?.0.join("_data");
        let (tx, body) = http_body_util::channel::Channel::<Bytes, crate::Error>::new(8);
        let mut out = Out(tx, tokio::runtime::Handle::current());
        spawn_blocking(move || {
            let mut zip = flate2::write::GzEncoder::new(&mut out, flate2::Compression::fast());
            let done = layer::pack(&mut zip, &[(files, PathBuf::from("."))], &layer::How::default()).and_then(|()| Ok(zip.try_finish()?));
            drop(zip);
            // Whoever reads it must see that it is not whole.
            if let Err(e) = done {
                out.0.abort(e);
            }
        });
        Ok(http_body_util::BodyExt::boxed_unsync(body))
    }

    /// The other way: such an archive becomes a snapshot, which can then be gone back to. The volume need not exist.
    pub(super) async fn unpack_snapshot(self: &Arc<Self>, volume: &str, name: &str, req: hyper::Request<crate::http::Body>) -> Api<Value> {
        if volume.contains('/') || !volume.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            return Err(bad("this is not a volume's name"));
        }
        // Next to where it goes, so that it only has to be moved. The ending makes sure a crash leaves nothing behind.
        let upload = self.unpack_upload(req, images::Scratch(self.snapshots_of(volume).join(format!("{}.part", new_id()?))), Default::default()).await?;
        let _one = self.snapping.lock().await;
        let (base, created) = (self.snapshots_of(volume), now());
        let time = stamp(created);
        let mut id: String = time[..19].chars().filter(char::is_ascii_digit).collect();
        while base.join(&id).exists() {
            id = (id.parse::<u64>().unwrap_or(0) + 1).to_string();
        }
        let labels = self.volume(volume).map(|v| v["Labels"].clone()).unwrap_or_default();
        let mut note = json!({ "Id": id, "Name": name, "Volume": volume, "Created": created, "CreatedAt": time, "Labels": labels, "Own": true });
        let (part, to) = (base.join(format!("{id}.part")), base.join(&id));
        Ok(blocking(move || {
            let data = part.join("_data");
            std::fs::create_dir_all(&part)?;
            let done = std::fs::rename(&upload.0, &data).map_err(crate::Error::from).and_then(|()| {
                let size = super::api::folder_size(&data);
                (note["Size"], note["New"]) = (json!(size), json!(size));
                save(&part.join("snapshot.json"), &note)?;
                Ok(std::fs::rename(&part, &to)?)
            });
            if done.is_err() {
                let _ = remove_tree(&part);
            }
            done.map(|()| note)
        }).await?)
    }

    /// A volume got another name, and its snapshots go with it.
    pub(super) async fn move_snapshots(self: &Arc<Self>, volume: &str, to: &str) -> Api<()> {
        let _one = self.snapping.lock().await;
        self.volume(to)?;
        for mut s in self.snapshots().into_iter().filter(|s| s["Volume"] == volume) {
            let id = s["Id"].as_str().unwrap_or("").to_owned();
            let (old, new) = (self.snapshots_of(volume).join(&id), self.snapshots_of(to).join(&id));
            if new.exists() {
                continue; // of a volume that once had this name
            }
            std::fs::create_dir_all(self.snapshots_of(to))?;
            std::fs::rename(old, &new)?;
            s["Volume"] = json!(to);
            save(&new.join("snapshot.json"), &s)?;
        }
        let _ = std::fs::remove_dir(self.snapshots_of(volume));
        Ok(())
    }
}

/// Sends what is written to it, from a thread that may wait.
struct Out(http_body_util::channel::Sender<Bytes, crate::Error>, tokio::runtime::Handle);
impl Write for Out {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.1.block_on(self.0.send_data(Bytes::copy_from_slice(b))).map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Without its note first, so that a crash halfway cannot leave half a snapshot that looks whole.
fn forget(dir: &Path) -> Res<()> {
    let gone = dir.with_extension("part");
    remove_tree(&gone)?;
    std::fs::rename(dir, &gone)?;
    remove_tree(&gone)
}

/// After a crash: finishes or undoes what was under way.
pub fn tidy(root: &Path) {
    let below = |d: PathBuf| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path());
    for v in below(root.join("volumes")) {
        if !v.join("_data").exists() {
            let _ = std::fs::rename(v.join("_data.old"), v.join("_data"));
        }
        let _ = (remove_tree(&v.join("_data.old")), remove_tree(&v.join("_data.new")));
    }
    for s in below(root.join("snapshots")).flat_map(below).filter(|s| s.extension().is_some_and(|e| e == "part")) {
        let _ = remove_tree(&s);
    }
}

/// Keeps containers from writing: a running one is paused, and any other cannot start. Until this is dropped.
#[derive(Default)]
struct Still {
    paused: Vec<Arc<System>>,
    held: Vec<OwnedMutexGuard<()>>,
}

impl Still {
    async fn hold(&mut self, c: &Arc<Container>) -> Api<()> {
        c.settled().await;
        let system = c.run.lock().unwrap().as_ref().map(|r| r.system.clone()).filter(|_| c.running());
        let Some(system) = system else {
            self.held.push(c.busy.clone().lock_owned().await);
            return Ok(());
        };
        if !c.meta().paused {
            self.paused.push(system.clone());
            blocking(move || system.pause_and_wait()).await?;
        }
        Ok(())
    }
}

impl Drop for Still {
    fn drop(&mut self) {
        for s in &self.paused {
            let _ = s.pause(false);
        }
    }
}

// ---- copying ----

struct Copy<'a> {
    /// Files that have several names, by their number on disk.
    names: HashMap<(u64, u64), PathBuf>,
    before: Option<&'a Path>,
    shared: HashSet<u64>,
    size: u64,
    new: u64,
}

/// Copies a folder with everything about its files. What is the same in `before` is shared with it, which is only right
/// for copies that nobody changes. Returns the size of all files, and of those that were not shared.
fn copy_tree(from: &Path, to: &Path, before: Option<&Path>) -> Res<(u64, u64)> {
    let mut c = Copy { names: HashMap::new(), before, shared: HashSet::new(), size: 0, new: 0 };
    c.folder(from, to, Path::new(""))?;
    // On disk for sure, before anyone counts on it.
    let top = File::open(to)?;
    // SAFETY: the file is open for as long as the call takes.
    at(ok(unsafe { libc::syncfs(top.as_raw_fd()) }), "writing to the disk")?;
    Ok((c.size, c.new))
}

impl Copy<'_> {
    fn folder(&mut self, from: &Path, to: &Path, inside: &Path) -> Res<()> {
        std::fs::create_dir(to)?;
        for e in at(std::fs::read_dir(from), from.display())? {
            let name = e?.file_name();
            let (f, t, i) = (from.join(&name), to.join(&name), inside.join(&name));
            let m = f.symlink_metadata()?;
            at_path(self.one(&f, &t, &i, &m), &f)?;
        }
        same_marks(from, to, &from.symlink_metadata()?)
    }

    fn one(&mut self, from: &Path, to: &Path, inside: &Path, m: &Metadata) -> Res<()> {
        let kind = m.file_type();
        if kind.is_dir() {
            return self.folder(from, to, inside);
        }
        if kind.is_socket() {
            return Ok(()); // only means something to the program that made it
        }
        if m.nlink() > 1 {
            if let Some(first) = self.names.get(&(m.dev(), m.ino())) {
                return Ok(std::fs::hard_link(first, to)?);
            }
            self.names.insert((m.dev(), m.ino()), to.to_owned());
        }
        if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
        } else if kind.is_file() {
            self.size += m.len();
            if let Some(old) = self.before.map(|b| b.join(inside))
                && let Ok(o) = old.symlink_metadata()
                && !self.shared.contains(&o.ino())
                && looks_same(from, m, &old, &o)?
                && same_content(from, &old)?
                && std::fs::hard_link(&old, to).is_ok()
            {
                self.shared.insert(o.ino());
                return Ok(());
            }
            self.new += m.len();
            copy_file(from, to, m.len())?;
        } else {
            let p = text(to)?;
            // SAFETY: the path is NUL-terminated.
            ok(unsafe { libc::mknod(p.as_ptr(), m.mode(), m.rdev()) })?;
        }
        same_marks(from, to, m)
    }
}

fn at_path(r: Res<()>, path: &Path) -> Res<()> {
    r.map_err(|e| { let e = e.to_string(); if e.starts_with('/') { e.into() } else { format!("{}: {e}", path.display()).into() } })
}

fn looks_same(a: &Path, m: &Metadata, b: &Path, o: &Metadata) -> Res<bool> {
    let about = |m: &Metadata| (m.len(), m.mode(), m.uid(), m.gid(), m.mtime(), m.mtime_nsec());
    Ok(o.is_file() && about(m) == about(o) && xattrs(a)? == xattrs(b)?)
}

/// Compared for real: a program that writes through memory can change a file without a new time on it.
fn same_content(a: &Path, b: &Path) -> Res<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let room = a.metadata()?.len().clamp(1, 256 << 10) as usize;
    let (mut x, mut y) = (vec![0u8; room], vec![0u8; room]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(b.read(&mut y)? == 0);
        }
        if b.read_exact(&mut y[..n]).is_err() || x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

/// At once where the file system can share the data, otherwise without the holes that databases leave in their files.
fn copy_file(from: &Path, to: &Path, size: u64) -> Res<()> {
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let (mut a, mut b) = (File::open(from)?, File::create_new(to)?);
    // SAFETY: both files are open for as long as the call takes.
    if unsafe { libc::ioctl(b.as_raw_fd(), FICLONE as _, a.as_raw_fd()) } == 0 {
        return Ok(());
    }
    b.set_len(size)?;
    let mut done = 0;
    while done < size {
        // SAFETY: as above. ENXIO: only a hole is left. A file system that does not know holes shows the whole file as data.
        let start = unsafe { libc::lseek(a.as_raw_fd(), done as i64, libc::SEEK_DATA) };
        if start < 0 {
            match std::io::Error::last_os_error() {
                e if e.raw_os_error() == Some(libc::ENXIO) => break,
                e if e.raw_os_error() != Some(libc::EINVAL) => return Err(e.into()),
                _ => {}
            }
        }
        let start = if start < 0 { done } else { start as u64 };
        // SAFETY: as above.
        let end = unsafe { libc::lseek(a.as_raw_fd(), start as i64, libc::SEEK_HOLE) };
        let end = if end < 0 { size } else { (end as u64).min(size) };
        if end <= start {
            break;
        }
        a.seek(SeekFrom::Start(start))?;
        b.seek(SeekFrom::Start(start))?;
        std::io::copy(&mut (&mut a).take(end - start), &mut b)?;
        done = end;
    }
    Ok(b.flush()?)
}

/// Owner, rights, extra attributes and times, in this order: each may undo the ones before.
fn same_marks(from: &Path, to: &Path, m: &Metadata) -> Res<()> {
    std::os::unix::fs::lchown(to, Some(m.uid()), Some(m.gid()))?;
    if !m.is_symlink() {
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(m.mode() & 0o7777))?;
    }
    for (name, value) in xattrs(from)? {
        at(set_xattr(to, &text(&name)?, &value), &name)?;
    }
    let time = |s: i64, n: i64| libc::timespec { tv_sec: s as _, tv_nsec: n as _ };
    let (p, times) = (text(to)?, [time(m.atime(), m.atime_nsec()), time(m.mtime(), m.mtime_nsec())]);
    // SAFETY: the path is NUL-terminated and there are two times.
    ok(unsafe { libc::utimensat(libc::AT_FDCWD, p.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies() {
        let dir = std::env::temp_dir().join(format!("cr8-snap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let from = dir.join("from");
        std::fs::create_dir_all(from.join("sub")).unwrap();
        std::fs::write(from.join("same"), "same").unwrap();
        std::fs::write(from.join("sub/log"), "one").unwrap();
        std::fs::hard_link(from.join("same"), from.join("twin")).unwrap();
        std::os::unix::fs::symlink("nowhere", from.join("link")).unwrap();
        std::fs::set_permissions(from.join("sub"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut f = File::create(from.join("holes")).unwrap();
        f.seek(SeekFrom::Start(5 << 20)).unwrap();
        f.write_all(b"end").unwrap();
        drop(f);
        let (a, b, back) = (dir.join("a"), dir.join("b"), dir.join("back"));
        let all = (4 + 3 + (5 << 20) + 3) as u64;
        assert_eq!(copy_tree(&from, &a, None).unwrap(), (all, all));
        // The same size and time, but not the same words.
        let time = from.join("sub/log").metadata().unwrap().modified().unwrap();
        std::fs::write(from.join("sub/log"), "two").unwrap();
        File::options().write(true).open(from.join("sub/log")).unwrap().set_modified(time).unwrap();
        assert_eq!(copy_tree(&from, &b, Some(&a)).unwrap(), (all, 3));
        copy_tree(&a, &back, None).unwrap();
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        assert_eq!((read(a.join("sub/log")), read(b.join("sub/log")), read(back.join("sub/log"))), ("one".into(), "two".into(), "one".into()));
        let ino = |p: PathBuf| p.symlink_metadata().unwrap().ino();
        assert!(ino(a.join("holes")) == ino(b.join("holes")) && ino(back.join("same")) == ino(back.join("twin")) && ino(back.join("same")) != ino(a.join("same")));
        assert_eq!((std::fs::read_link(back.join("link")).unwrap(), back.join("sub").metadata().unwrap().mode() & 0o777), ("nowhere".into(), 0o700));
        assert!(back.join("holes").metadata().unwrap().len() == (5 << 20) + 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn after_a_crash() {
        let dir = std::env::temp_dir().join(format!("cr8-tidy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["volumes/a/_data.old", "volumes/a/_data.new", "volumes/b/_data", "volumes/b/_data.old", "snapshots/a/1.part", "snapshots/a/2"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("volumes/a/_data.old/mine"), "").unwrap();
        tidy(&dir);
        let is = |p: &str| dir.join(p).exists();
        assert!(is("volumes/a/_data/mine") && !is("volumes/a/_data.new") && is("volumes/b/_data") && !is("volumes/b/_data.old") && !is("snapshots/a/1.part") && is("snapshots/a/2"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
