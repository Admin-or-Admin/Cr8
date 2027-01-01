//! Files going in and out: docker cp, commit, import, export, save, load and push.
use super::{
    api::{feed, is_on, json_in, parts, streaming},
    build,
    layer::{self, How},
    sys::{Root, inside},
    *,
};
use crate::http::{Body, empty, query, reply};
use http_body_util::BodyExt;
use hyper::{Method, Request, Response};
use std::{fs::File, io::{Read, Write}, os::unix::fs::MetadataExt};

/// Sends what is written to it to a client, in larger pieces. Fails once the client is gone.
struct Sink(mpsc::Sender<Res<Bytes>>, Vec<u8>);
impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.1.extend_from_slice(b);
        if self.1.len() >= 64 << 10 {
            self.flush()?;
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if !self.1.is_empty() {
            self.0.blocking_send(Ok(std::mem::replace(&mut self.1, Vec::with_capacity(72 << 10)).into())).map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        }
        Ok(())
    }
}

/// An upload while it arrives, and the piece that is being read. An empty piece is its end: without one it was cut off.
struct Upload(mpsc::Receiver<Bytes>, Option<Bytes>);
impl Read for Upload {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let piece = match &mut self.1 {
            Some(p) => p,
            None => self.1.insert(self.0.blocking_recv().ok_or_else(|| std::io::Error::other("the upload was cut off"))?),
        };
        let n = buf.len().min(piece.len());
        buf[..n].copy_from_slice(&piece.split_to(n));
        if n > 0 && piece.is_empty() {
            self.1 = None;
        }
        Ok(n)
    }
}

/// Lets a thread work with an upload while it arrives.
async fn receive<T: Send + 'static>(req: Request<Body>, work: impl FnOnce(Upload) -> Res<T> + Send + 'static) -> Res<T> {
    let (upload, arriving) = upload(req);
    tokio::join!(blocking(move || work(upload)), arriving).0
}

/// An upload, and what has to run beside whoever reads it.
fn upload(req: Request<Body>) -> (Upload, impl Future<Output = ()>) {
    let (tx, rx) = mpsc::channel(4);
    let mut body = req.into_body();
    let arriving = async move {
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else { return };
            if let Ok(data) = frame.into_data() && !data.is_empty() {
                let _ = tx.send(data).await; // read to the end also when the work is over, or the client sees no answer
            }
        }
        let _ = tx.send(Bytes::new()).await;
    };
    (Upload(rx, None), arriving)
}

/// What was in an archive of images.
enum Found {
    File(Vec<u8>),
    Link(String),
    /// Unpacked, with the size of its files and its checksum.
    Layer(Scratch, u64, String),
    /// It became this layer, of this size.
    Used(String, u64),
    /// Skipped, because we have it.
    Here,
}

/// Follows links, which some archives have for layers that are in there twice.
fn target(found: &HashMap<String, Found>, name: &str) -> String {
    let mut name = name.trim_start_matches("./");
    for _ in 0..8 {
        if let Some(Found::Link(to)) = found.get(name) {
            name = to;
        }
    }
    name.to_owned()
}

fn file<'a>(found: &'a HashMap<String, Found>, name: &str) -> Res<&'a [u8]> {
    match found.get(&target(found, name)) {
        Some(Found::File(f)) => Ok(f),
        _ => Err(format!("{name} is missing in this archive").into()),
    }
}

/// A folder or file for a moment, removed again when this is dropped.
pub struct Scratch(pub PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        layer::unmount(&self.0);
        if std::fs::remove_file(&self.0).is_err() {
            // Folders can be large, and this may be the thread that answers everyone.
            let dir = std::mem::take(&mut self.0);
            std::thread::spawn(move || drop(std::fs::remove_dir_all(dir)));
        }
    }
}

/// Go's way of writing down what kind of file something is.
fn go_mode(mode: u32) -> u32 {
    let kind = match mode & libc::S_IFMT {
        libc::S_IFDIR => 1 << 31,
        libc::S_IFLNK => 1 << 27,
        libc::S_IFBLK => 1 << 26,
        libc::S_IFIFO => 1 << 25,
        libc::S_IFSOCK => 1 << 24,
        libc::S_IFCHR => 1 << 26 | 1 << 21,
        _ => 0,
    };
    let bit = |from: u32, to: u32| if mode & from != 0 { 1 << to } else { 0 };
    kind | bit(0o4000, 23) | bit(0o2000, 22) | bit(0o1000, 20) | mode & 0o777
}

pub fn line(v: Value) -> Bytes {
    Bytes::from(format!("{v}\r\n"))
}

/// The name for a new image. `docker import` sends the tag as part of the name, `docker commit` apart.
fn named(repo: &str, tag: &str) -> Api<Vec<String>> {
    let whole = if tag.is_empty() { repo.to_owned() } else { format!("{repo}:{tag}") };
    if repo.is_empty() { Ok(vec![]) } else { Ok(vec![Ref::parse(&whole).map_err(bad)?.full()]) }
}

impl Native {
    /// A new, empty place next to the layers, because what is made there often becomes one.
    pub(super) fn scratch(&self) -> Res<Scratch> {
        Ok(Scratch(self.root.join("layers/work").join(new_id()?)))
    }

    /// A place for a file that is only needed for a moment.
    fn passing(&self) -> Res<Scratch> {
        Ok(Scratch(self.temp.join(new_id()?)))
    }

    /// Unpacks an upload into this new folder while it arrives, so that the archive itself is never stored.
    pub(super) async fn unpack_upload(&self, req: Request<Body>, dir: Scratch, how: How) -> Res<Scratch> {
        receive(req, move |upload| {
            std::fs::create_dir_all(&dir.0)?;
            layer::unpack_archive(upload, Root::Folder(&dir.0), Path::new("/"), &how)?;
            Ok(dir)
        })
        .await
    }

    /// Works on a container's files: with its volumes while it runs, otherwise on its disk.
    async fn in_container<T: Send + 'static>(&self, c: &Arc<Container>, f: impl FnOnce(Root) -> Res<T> + Send + 'static) -> Res<T> {
        c.settled().await;
        let system = c.run.lock().unwrap().as_ref().map(|r| r.system.clone());
        if let Some(s) = system {
            return blocking(move || f(Root::Process(s.main()?))).await;
        }
        // None: it started just now, so its disk is in use.
        let busy = c.at_rest().await.ok_or("the container is starting. Try again")?;
        let (disk, parents) = (c.disk(), self.layer_dirs(&c.meta().layers));
        blocking(move || {
            let _busy = busy; // so that it cannot start or go away meanwhile
            let root = layer::mount(&disk, &parents, false)?;
            let r = f(Root::Folder(Path::new(&root)));
            layer::unmount(&disk);
            r
        })
        .await
    }

    pub(super) async fn archive(self: &Arc<Self>, req: Request<Body>, c: Arc<Container>) -> Api<Response<Body>> {
        let path = query(req.uri(), "path");
        if path.is_empty() {
            return Err(bad("path cannot be empty"));
        }
        let path = Path::new("/").join(path);
        if req.method() == Method::PUT {
            // Without this option files belong to root, as docker cp promises.
            let owner = if is_on(&req, "copyUIDGID") { None } else { Some((0, 0)) };
            let (upload, arriving) = upload(req);
            let unpacked = self.in_container(&c, move |root| {
                inside(root, || if path.is_dir() { Ok(()) } else { Err(format!("Could not find the file {} in container", path.display()).into()) })?;
                layer::unpack_archive(upload, root, &path, &How { owner, ..Default::default() })
            });
            tokio::join!(unpacked, arriving).0.map_err(|e| if e.to_string().starts_with("Could not find") { missing(e) } else { bad(e) })?;
            return Ok(Response::new(empty()));
        }
        let shown = path.clone();
        let stat = self.in_container(&c, move |root| {
            inside(root, || {
                let Ok(m) = std::fs::symlink_metadata(&shown) else { return Ok(None) };
                let link = std::fs::read_link(&shown).map(|l| shown.parent().unwrap_or(Path::new("/")).join(l).display().to_string()).unwrap_or_default();
                Ok(Some(json!({ "name": shown.file_name().map_or("/".into(), |n| n.to_string_lossy()), "size": m.len(), "mode": go_mode(m.mode()), "mtime": stamp(m.mtime() * 1_000_000_000), "linkTarget": link })))
            })
        });
        let stat = stat.await?.ok_or_else(|| missing(format!("Could not find the file {} in container {}", path.display(), c.meta().name)))?;
        let mut answer = if req.method() == Method::HEAD { Response::new(empty()) } else { streaming("application/x-tar", self.send_files(c, path)) };
        answer.headers_mut().insert("X-Docker-Container-Path-Stat", registry::base64_encode(stat.to_string().as_bytes()).parse().unwrap());
        Ok(answer)
    }

    /// Streams a file or folder of a container as an archive. The whole disk is `/`.
    pub(super) fn send_files(self: &Arc<Self>, c: Arc<Container>, path: PathBuf) -> Body {
        let (tx, body) = parts();
        let n = self.clone();
        tokio::spawn(async move {
            // "/etc/." asks for the contents without the folder's name; Rust drops that dot, so look at the text.
            let name = if path.as_os_str().to_string_lossy().ends_with("/.") { PathBuf::new() } else { path.file_name().map(PathBuf::from).unwrap_or_default() };
            let out = Sink(tx.clone(), vec![]);
            let sent = n.in_container(&c, move |root| inside(root, || layer::pack(out, &[(path, name)], &How::default())));
            if let Err(e) = sent.await {
                eprintln!("copying from a container: {e}");
                let _ = tx.send(Err(e)).await;
            }
        });
        body
    }

    /// Takes a folder over as a layer on top of others. Returns its name and its checksum.
    /// `known`: the size and checksum, if it was just unpacked from an archive.
    pub(super) fn commit_layer(&self, dir: &Path, below: Option<&String>, known: Option<(u64, String)>) -> Res<(String, String)> {
        let (size, diff) = match known {
            Some((size, diff)) => (size, diff),
            None => (api::folder_size(dir), layer::checksum(dir)?),
        };
        let chain = match below {
            None => diff.trim_start_matches("sha256:").to_owned(),
            Some(b) => hex(&Sha256::digest(format!("sha256:{b} {diff}"))),
        };
        let (to, note) = (self.layer_dir(&chain), self.root.join("layers").join(format!("{chain}.json")));
        if !note.exists() {
            layer::remove_tree(&to)?;
            std::fs::rename(dir, &to)?;
            save(&note, &json!({ "size": size }))?;
        }
        Ok((chain, diff))
    }

    /// Stores an image under these names and returns its id.
    pub(super) fn add_image(&self, config: Value, layers: Vec<String>, tags: &[String]) -> Res<String> {
        let id = format!("sha256:{}", hex(&Sha256::digest(serde_json::to_vec(&config)?)));
        {
            let mut images = self.images.lock().unwrap();
            for i in images.iter_mut() {
                Arc::make_mut(i).tags.retain(|t| !tags.contains(t));
            }
            match images.iter_mut().find(|i| i.id == id) {
                Some(i) => Arc::make_mut(i).tags.extend(tags.iter().cloned()),
                None => {
                    let size = layers.iter().map(|l| self.layer_size(l)).sum();
                    images.push(Arc::new(Image { id: id.clone(), config, layers, size, tags: tags.to_vec(), digests: vec![], used: now() }));
                }
            }
        }
        self.save_images()?;
        for t in tags {
            self.event("image", "tag", &id, json!({ "name": t }));
        }
        Ok(id)
    }

    pub(super) async fn commit(self: &Arc<Self>, req: Request<Body>) -> Api<Value> {
        let uri = req.uri().clone();
        let q = |k: &str| query(&uri, k);
        let (c, repo, tag, comment, author, changes, pause) = (self.find(&q("container"))?, q("repo"), q("tag"), q("comment"), q("author"), q("changes"), !["0", "false"].contains(&q("pause").as_str()));
        let tags = named(&repo, &tag)?;
        let m = c.meta();
        let mut settings = m.config.clone();
        let given = json_in(req).await?;
        for (k, v) in given.as_object().into_iter().flatten().filter(|(_, v)| !v.is_null() && **v != "" && **v != json!([]) && **v != json!({}) && **v != false) {
            settings[k] = v.clone();
        }
        for k in ["Image", "Hostname", "Domainname", "AttachStdin", "AttachStdout", "AttachStderr", "Tty", "OpenStdin", "StdinOnce"] {
            settings.as_object_mut().unwrap().remove(k);
        }
        for change in changes.lines() {
            build::change(&mut settings, change).map_err(bad)?;
        }
        let _one = self.pulling.write().await;
        let system = c.run.lock().unwrap().as_ref().map(|r| r.system.clone()).filter(|_| pause && !m.paused);
        if let Some(s) = &system {
            s.pause(true)?;
        }
        let (n, disk, below) = (self.clone(), c.disk(), m.layers.last().cloned());
        let made = blocking(move || {
            let copy = n.scratch()?;
            layer::transfer(Root::Folder(&disk.join("upper")), &[("/".into(), PathBuf::new())], Root::Folder({ std::fs::create_dir(&copy.0)?; &copy.0 }), Path::new("/"), &How { layer: true, ..Default::default() })?;
            n.commit_layer(&copy.0, below.as_ref(), None)
        })
        .await;
        if let Some(s) = &system {
            s.pause(false)?;
        }
        let (chain, diff) = made?;
        // The image may be gone by name, but its layers are still here as long as the container is.
        let mut config = self.image(&m.image_id).map(|i| i.config.clone()).unwrap_or_else(|_| json!({ "architecture": ARCH, "os": OS, "rootfs": { "type": "layers", "diff_ids": [] } }));
        (config["config"], config["created"], config["author"]) = (settings, json!(stamp(now())), json!(author));
        build::push_to(&mut config["rootfs"]["diff_ids"], json!(diff));
        build::push_to(&mut config["history"], json!({ "created": stamp(now()), "created_by": arguments(&m.config).join(" "), "comment": comment, "author": author }));
        let id = self.add_image(config, [&m.layers[..], &[chain]].concat(), &tags)?;
        self.container_event(&c, "commit", json!({ "imageID": id }));
        Ok(json!({ "Id": id }))
    }

    /// `docker import`: a plain archive of files becomes an image with one layer.
    pub(super) async fn import_files(self: &Arc<Self>, req: Request<Body>) -> Api<Response<Body>> {
        let uri = req.uri().clone();
        let q = |k: &str| query(&uri, k);
        let (from, repo, tag, message) = (q("fromSrc"), q("repo"), q("tag"), q("message"));
        if from != "-" {
            return Err(bad("Cr8 imports files only. Download the address first"));
        }
        let mut settings = json!({});
        // Can be given several times.
        for change in req.uri().query().unwrap_or("").split('&').filter_map(|kv| kv.strip_prefix("changes=")) {
            build::change(&mut settings, &crate::http::dec(&change.replace('+', " "))).map_err(bad)?;
        }
        let tags = named(&repo, &tag)?;
        let n = self.clone();
        let (dir, known) = receive(req, move |upload| {
            let dir = n.scratch()?;
            let known = layer::unpack_stream(upload, &dir.0)?;
            Ok((dir, known))
        })
        .await
        .map_err(bad)?;
        let _one = self.pulling.write().await;
        let n = self.clone();
        let (chain, diff) = blocking(move || n.commit_layer(&dir.0, None, Some(known))).await.map_err(bad)?;
        let time = stamp(now());
        let config = json!({ "architecture": ARCH, "os": OS, "created": time, "config": settings, "rootfs": { "type": "layers", "diff_ids": [diff] }, "history": [{ "created": time, "comment": crate::first(&message, "Imported from -") }] });
        let id = self.add_image(config, vec![chain], &tags)?;
        Ok(reply(&json!({ "status": id })))
    }

    /// `docker save`: an archive that `docker load` reads here and everywhere else.
    pub(super) fn save_archive(self: &Arc<Self>, names: Vec<String>) -> Api<Response<Body>> {
        let mut wanted: Vec<(Arc<Image>, Vec<String>)> = vec![];
        for name in names {
            let i = self.image(&name)?;
            let tag: Vec<String> = Ref::parse(&name).ok().map(|r| r.full()).filter(|t| i.tags.contains(t)).into_iter().collect();
            match wanted.iter_mut().find(|(o, _)| o.id == i.id) {
                Some((_, tags)) => tags.extend(tag),
                None => wanted.push((i, tag)),
            }
        }
        let (tx, body) = parts();
        let n = self.clone();
        tokio::spawn(async move {
            let (n, mut out) = (n.clone(), tar::Builder::new(Sink(tx.clone(), vec![])));
            let sent = blocking(move || {
                // Straight to the client. An archive says first how long each file is, so every layer is measured before.
                let add = |out: &mut tar::Builder<Sink>, name: &str, size: u64, data: &[u8]| -> Res<()> {
                    let mut h = tar::Header::new_gnu();
                    h.set_size(size);
                    h.set_mode(0o644);
                    Ok(out.append_data(&mut h, name, data)?)
                };
                let (mut list, mut done) = (vec![], HashMap::<String, String>::new());
                for (image, tags) in wanted {
                    let (mut config, mut files, mut diffs) = (image.config.clone(), vec![], vec![]);
                    for l in &image.layers {
                        let file = format!("{l}.tar");
                        if !done.contains_key(l) {
                            let size = layer::packed_size(&n.layer_dir(l))?;
                            add(&mut out, &file, size, &[])?;
                            let (diff, real) = n.write_layer(l, out.get_mut())?;
                            if real != size {
                                return Err(format!("the layer {l} changed while it was read").into());
                            }
                            done.insert(l.clone(), diff);
                        }
                        diffs.push(done[l].clone());
                        files.push(file);
                    }
                    config["rootfs"]["diff_ids"] = json!(diffs);
                    let raw = serde_json::to_vec(&config)?;
                    let name = format!("{}.json", hex(&Sha256::digest(&raw)));
                    add(&mut out, &name, raw.len() as u64, &raw)?;
                    list.push(json!({ "Config": name, "RepoTags": tags, "Layers": files }));
                }
                let raw = serde_json::to_vec(&list)?;
                add(&mut out, "manifest.json", raw.len() as u64, &raw)?;
                Ok(out.into_inner()?.flush()?)
            });
            if let Err(e) = sent.await {
                eprintln!("saving images: {e}");
                let _ = tx.send(Err(e)).await;
            }
        });
        Ok(streaming("application/x-tar", body))
    }

    /// Writes a layer as an archive and returns its checksum and length. It can differ from the one it was downloaded with,
    /// because the order of files in an archive is not kept; the files themselves are the same.
    fn write_layer(&self, name: &str, mut out: impl Write) -> Res<(String, u64)> {
        struct Both<'a, W>(&'a mut W, Sha256, u64);
        impl<W: Write> Write for Both<'_, W> {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.write_all(b)?;
                self.1.update(b);
                self.2 += b.len() as u64;
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.0.flush()
            }
        }
        let mut both = Both(&mut out, Sha256::new(), 0);
        layer::pack(&mut both, &[(self.layer_dir(name), PathBuf::new())], &How { layer: true, ..Default::default() })?;
        Ok((format!("sha256:{}", hex(&both.1.finalize())), both.2))
    }

    pub(super) async fn load(self: &Arc<Self>, req: Request<Body>) -> Api<Response<Body>> {
        let n = self.clone();
        let mut found = receive(req, move |upload| n.take_apart(upload)).await.map_err(bad)?;
        let _one = self.pulling.write().await;
        let n = self.clone();
        let names = blocking(move || {
            let list: Vec<Value> = serde_json::from_slice(file(&found, "manifest.json").map_err(|_| "this is not an image archive from docker save. For a plain archive of files use: cr8 import")?)?;
            let mut names = vec![];
            for i in list {
                let config: Value = serde_json::from_slice(file(&found, i["Config"].as_str().unwrap_or(""))?)?;
                let (files, diffs) = (strings(&i["Layers"]), strings(&config["rootfs"]["diff_ids"]));
                if config["os"] != OS || !runs(config["architecture"].as_str().unwrap_or("")) || files.len() != diffs.len() || !diffs.iter().all(|d| is_checksum(d)) {
                    return Err(format!("this image is not made for {OS} on {ARCH}, or it is damaged").into());
                }
                let chains = chain_ids(&diffs);
                for (i, (name, diff)) in files.iter().zip(&diffs).enumerate() {
                    if n.have_layer(&chains[i]) {
                        continue; // came with another image
                    }
                    let name = target(&found, name);
                    let below = i.checked_sub(1).map(|b| &chains[b]);
                    let to = match found.get(&name) {
                        Some(Found::Layer(_, _, got)) if got != diff => return Err("a layer does not match its checksum".into()),
                        Some(Found::Layer(dir, size, _)) => {
                            n.commit_layer(&dir.0, below, Some((*size, diff.clone())))?;
                            Found::Used(chains[i].clone(), *size)
                        }
                        // The same files on top of something else, which makes it another layer.
                        Some(Found::Used(other, size)) => {
                            let copy = n.scratch()?;
                            std::fs::create_dir(&copy.0)?;
                            layer::transfer(Root::Folder(&n.layer_dir(other)), &[("/".into(), PathBuf::new())], Root::Folder(&copy.0), Path::new("/"), &How { layer: true, ..Default::default() })?;
                            n.commit_layer(&copy.0, below, Some((*size, diff.clone())))?;
                            continue;
                        }
                        Some(Found::Here) => return Err("one of these layers was deleted meanwhile. Load the archive again".into()),
                        _ => return Err(format!("{name} is missing in this archive").into()),
                    };
                    found.insert(name, to);
                }
                let tags = strings(&i["RepoTags"]).iter().map(|t| Ok(Ref::parse(t)?.full())).collect::<Res<Vec<_>>>()?;
                let id = n.add_image(config, chains, &tags)?;
                names.extend(if tags.is_empty() { vec![format!("Loaded image ID: {id}")] } else { tags.iter().map(|t| format!("Loaded image: {t}")).collect() });
            }
            Ok(names)
        })
        .await
        .map_err(bad)?;
        Ok(reply(&json!({ "stream": names.iter().map(|n| format!("{n}\n")).collect::<String>() })))
    }

    fn have_layer(&self, chain: &str) -> bool {
        self.root.join("layers").join(format!("{chain}.json")).exists()
    }

    /// Unpacks the layers of an image archive while it arrives. Which image they belong to is only said at its end.
    fn take_apart(&self, upload: Upload) -> Res<HashMap<String, Found>> {
        let (mut found, mut room) = (HashMap::new(), 32 << 20);
        layer::each_entry(upload, |name, what| {
            let it = match what {
                layer::Inner::Link(to) => Found::Link(to),
                layer::Inner::File(size, mut from) => {
                    let mut all = vec![];
                    if size <= room {
                        room -= size;
                        from.read_to_end(&mut all)?;
                    }
                    Found::File(all)
                }
                // Our own archives name a layer after everything up to it, so there is no need to unpack one that is here.
                layer::Inner::Archive(_) if name.strip_suffix(".tar").is_some_and(|l| l.len() == 64 && self.have_layer(l)) => Found::Here,
                layer::Inner::Archive(from) => {
                    let to = self.scratch()?;
                    let (size, diff) = layer::unpack_stream(from, &to.0).map_err(|e| format!("{name}: {e}"))?;
                    Found::Layer(to, size, diff)
                }
            };
            found.insert(name.to_owned(), it);
            Ok(())
        })?;
        Ok(found)
    }

    pub(super) fn push(self: &Arc<Self>, name: &str, tag: &str, login: String) -> Api<Response<Body>> {
        let name = Ref::parse(&if tag.is_empty() { name.to_owned() } else { format!("{name}:{tag}") }).map_err(bad)?;
        let image = self.image(&name.full())?;
        let (tx, body) = feed();
        let n = self.clone();
        tokio::spawn(async move {
            let say = tx.clone();
            let sent = blocking(move || n.push_now(&name, image, login, |v| say.blocking_send(line(v)).is_ok())).await;
            if let Err(e) = sent {
                let text = e.to_string();
                let _ = tx.send(line(json!({ "errorDetail": { "message": text }, "error": text }))).await;
            }
        });
        Ok(streaming("application/json", body))
    }

    fn push_now(&self, name: &Ref, image: Arc<Image>, login: String, tell: impl Fn(Value) -> bool) -> Res<()> {
        tell(json!({ "status": format!("The push refers to repository [{}/{}]", name.host, name.repo) }));
        let mut reg = Registry::new(name, login);
        let (mut config, mut layers, mut diffs) = (image.config.clone(), vec![], vec![]);
        for l in &image.layers {
            let label = &l[..12];
            if !tell(json!({ "status": "Preparing", "progressDetail": {}, "id": label })) {
                return Err("cancelled".into());
            }
            let file = self.passing()?;
            let mut zip = flate2::write::GzEncoder::new(File::create(&file.0)?, flate2::Compression::fast());
            diffs.push(self.write_layer(l, &mut zip)?.0);
            zip.finish()?;
            tell(json!({ "status": "Pushing", "progressDetail": {}, "id": label }));
            let (digest, size, new) = reg.upload(&file.0)?;
            tell(json!({ "status": if new { "Pushed" } else { "Layer already exists" }, "progressDetail": {}, "id": label }));
            layers.push(json!({ "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": digest, "size": size }));
        }
        config["rootfs"]["diff_ids"] = json!(diffs);
        let file = self.passing()?;
        std::fs::write(&file.0, serde_json::to_vec(&config)?)?;
        let (digest, size, _) = reg.upload(&file.0)?;
        let manifest = json!({ "schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json", "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": digest, "size": size }, "layers": layers });
        let raw = serde_json::to_vec(&manifest)?;
        std::fs::write(&file.0, &raw)?;
        reg.publish(&name.tag, &file.0)?;
        let digest = format!("sha256:{}", hex(&Sha256::digest(&raw)));
        tell(json!({ "status": format!("{}: digest: {digest} size: {}", name.tag, raw.len()) }));
        tell(json!({ "progressDetail": {}, "aux": { "Tag": name.tag, "Digest": digest, "Size": raw.len() } }));
        Ok(())
    }
}
