//! Files going in and out: docker cp, commit, import, export, save, load and push.
use super::{
    api::{feed, is_on, json_in, streaming},
    build,
    layer::{self, How},
    sys::{Root, inside},
    *,
};
use crate::http::{Body, empty, query, reply};
use http_body_util::BodyExt;
use hyper::{Method, Request, Response, body::Incoming};
use std::{fs::File, io::{BufWriter, Write}, os::unix::fs::MetadataExt};

const PIECE: usize = 64 << 10;

/// Sends what is written to it to a client, from a thread that may wait. Fails once the client is gone.
/// Without `finish` the client sees that what it got is not whole.
pub(super) struct Out {
    have: Vec<u8>,
    to: Option<http_body_util::channel::Sender<Bytes, crate::Error>>,
    runtime: tokio::runtime::Handle,
}
impl Out {
    pub(super) fn new() -> (Out, Body) {
        let (tx, body) = http_body_util::channel::Channel::new(8);
        (Out { have: Vec::with_capacity(PIECE), to: Some(tx), runtime: tokio::runtime::Handle::current() }, body.boxed_unsync())
    }
    pub(super) fn finish(mut self) -> std::io::Result<()> {
        self.flush()?;
        self.to = None;
        Ok(())
    }
}
impl Write for Out {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.have.len() + b.len() > PIECE {
            self.flush()?;
        }
        self.have.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(to) = self.to.as_mut().filter(|_| !self.have.is_empty()) {
            let piece = std::mem::replace(&mut self.have, Vec::with_capacity(PIECE));
            self.runtime.block_on(to.send_data(piece.into())).map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        }
        Ok(())
    }
}
impl Drop for Out {
    fn drop(&mut self) {
        if let Some(to) = self.to.take() {
            to.abort("the archive is not complete".into());
        }
    }
}

/// Writes and calculates the checksum in one go.
struct Both<W>(W, Sha256);
impl<W: Write> Write for Both<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.write_all(b)?;
        self.1.update(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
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

    /// Writes an upload to disk first, because unpacking is slow work for another thread.
    pub(super) async fn spool(&self, req: Request<Incoming>) -> Res<Scratch> {
        let path = self.passing()?;
        let (mut file, mut body) = (File::create(&path.0)?, req.into_body());
        let (tx, mut rx) = mpsc::channel::<Bytes>(16);
        let written = blocking(move || {
            while let Some(data) = rx.blocking_recv() {
                file.write_all(&data)?;
            }
            Ok(())
        });
        let arrived = async move {
            while let Some(frame) = body.frame().await {
                if let Ok(data) = frame?.into_data()
                    && tx.send(data).await.is_err()
                {
                    break; // the writer says why
                }
            }
            Res::Ok(())
        };
        let (written, arrived) = tokio::join!(written, arrived);
        written?;
        arrived?;
        Ok(path)
    }

    /// Works on a container's files: with its volumes while it runs, otherwise on its disk.
    async fn in_container<T: Send + 'static>(&self, c: &Arc<Container>, f: impl FnOnce(Root) -> Res<T> + Send + 'static) -> Res<T> {
        let system = c.run.lock().unwrap().as_ref().map(|r| r.system.clone());
        if let Some(s) = system {
            return blocking(move || f(Root::Process(s.main()?))).await;
        }
        let busy = c.busy.clone().lock_owned().await;
        let (disk, parents) = (c.disk(), self.layer_dirs(&c.meta.lock().unwrap().layers));
        blocking(move || {
            let _busy = busy; // so that it cannot start or go away meanwhile
            let root = layer::mount(&disk, &parents, false)?;
            let r = f(Root::Folder(Path::new(&root)));
            layer::unmount(&disk);
            r
        })
        .await
    }

    pub(super) async fn archive(self: &Arc<Self>, req: Request<Incoming>, c: Arc<Container>) -> Api<Response<Body>> {
        let path = query(req.uri(), "path");
        if path.is_empty() {
            return Err(bad("path cannot be empty"));
        }
        let path = Path::new("/").join(path);
        if req.method() == Method::PUT {
            // Without this option files belong to root, as docker cp promises.
            let owner = if is_on(&req, "copyUIDGID") { None } else { Some((0, 0)) };
            let upload = self.spool(req).await?;
            self.in_container(&c, move |root| {
                inside(root, || if path.is_dir() { Ok(()) } else { Err(format!("Could not find the file {} in container", path.display()).into()) })?;
                layer::unpack_archive(File::open(&upload.0)?, root, &path, &How { owner, ..Default::default() })
            })
            .await
            .map_err(|e| if e.to_string().starts_with("Could not find") { missing(e) } else { bad(e) })?;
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
        let (mut out, body) = Out::new();
        let n = self.clone();
        tokio::spawn(async move {
            // "/etc/." asks for the contents without the folder's name; Rust drops that dot, so look at the text.
            let name = if path.as_os_str().to_string_lossy().ends_with("/.") { PathBuf::new() } else { path.file_name().map(PathBuf::from).unwrap_or_default() };
            let sent = n.in_container(&c, move |root| {
                inside(root, || layer::pack(&mut out, &[(path, name)], &How::default()))?;
                Ok(out.finish()?)
            });
            if let Err(e) = sent.await {
                eprintln!("copying from a container: {e}");
            }
        });
        body
    }

    /// Takes a folder over as a layer on top of others. Returns its name and its checksum.
    pub(super) fn commit_layer(&self, dir: &Path, below: Option<&String>) -> Res<(String, String)> {
        let diff = layer::checksum(dir)?;
        let chain = match below {
            None => diff.trim_start_matches("sha256:").to_owned(),
            Some(b) => hex(&Sha256::digest(format!("sha256:{b} {diff}"))),
        };
        self.keep_layer(dir, &chain)?;
        Ok((chain, diff))
    }

    fn layer_note(&self, chain: &str) -> PathBuf {
        self.root.join("layers").join(format!("{chain}.json"))
    }

    /// Makes a folder the layer with this name, unless there is one.
    fn keep_layer(&self, dir: &Path, chain: &str) -> Res<()> {
        let (to, note) = (self.layer_dir(chain), self.layer_note(chain));
        if !note.exists() {
            layer::remove_tree(&to)?;
            std::fs::rename(dir, &to)?;
            save(&note, &json!({ "size": api::folder_size(&to) }))?;
        }
        Ok(())
    }

    /// Stores an image under these names and returns its id.
    pub(super) fn add_image(&self, config: Value, layers: Vec<String>, tags: &[String]) -> Res<String> {
        let id = format!("sha256:{}", hex(&Sha256::digest(serde_json::to_vec(&config)?)));
        {
            let mut images = self.images.lock().unwrap();
            for i in images.iter_mut() {
                i.tags.retain(|t| !tags.contains(t));
            }
            match images.iter_mut().find(|i| i.id == id) {
                Some(i) => i.tags.extend(tags.iter().cloned()),
                None => {
                    let size = layers.iter().map(|l| self.layer_size(l)).sum();
                    images.push(Image { id: id.clone(), config, layers, size, tags: tags.to_vec(), digests: vec![], used: now() });
                }
            }
        }
        self.save_images()?;
        for t in tags {
            self.event("image", "tag", &id, json!({ "name": t }));
        }
        Ok(id)
    }

    pub(super) async fn commit(self: &Arc<Self>, req: Request<Incoming>) -> Api<Value> {
        let q = |k: &str| query(req.uri(), k);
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
            n.commit_layer(&copy.0, below.as_ref())
        })
        .await;
        if let Some(s) = &system {
            s.pause(false)?;
        }
        let (chain, diff) = made?;
        // The image may be gone by name, but its layers are still here as long as the container is.
        let mut config = self.image(&m.image_id).map(|i| i.config).unwrap_or_else(|_| json!({ "architecture": ARCH, "os": OS, "rootfs": { "type": "layers", "diff_ids": [] } }));
        (config["config"], config["created"], config["author"]) = (settings, json!(stamp(now())), json!(author));
        build::push_to(&mut config["rootfs"]["diff_ids"], json!(diff));
        build::push_to(&mut config["history"], json!({ "created": stamp(now()), "created_by": arguments(&m.config).join(" "), "comment": comment, "author": author }));
        let id = self.add_image(config, [m.layers, vec![chain]].concat(), &tags)?;
        self.container_event(&c, "commit", json!({ "imageID": id }));
        Ok(json!({ "Id": id }))
    }

    /// `docker import`: a plain archive of files becomes an image with one layer.
    pub(super) async fn import_files(self: &Arc<Self>, req: Request<Incoming>) -> Api<Response<Body>> {
        let q = |k: &str| query(req.uri(), k);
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
        let upload = self.spool(req).await?;
        let _one = self.pulling.write().await;
        let n = self.clone();
        let (chain, diff) = blocking(move || {
            let dir = n.scratch()?;
            let (_, diff) = layer::unpack_layer(File::open(&upload.0)?, None, &dir.0, |_| true)?;
            let chain = diff.trim_start_matches("sha256:").to_owned();
            n.keep_layer(&dir.0, &chain)?;
            Ok((chain, diff))
        })
        .await
        .map_err(bad)?;
        let time = stamp(now());
        let config = json!({ "architecture": ARCH, "os": OS, "created": time, "config": settings, "rootfs": { "type": "layers", "diff_ids": [diff] }, "history": [{ "created": time, "comment": crate::first(&message, "Imported from -") }] });
        let id = self.add_image(config, vec![chain], &tags)?;
        Ok(reply(&json!({ "status": id })))
    }

    /// `docker save`: an archive that `docker load` reads here and everywhere else.
    pub(super) fn save_archive(self: &Arc<Self>, names: Vec<String>) -> Api<Response<Body>> {
        let mut wanted: Vec<(Image, Vec<String>)> = vec![];
        for name in names {
            let i = self.image(&name)?;
            let tag: Vec<String> = Ref::parse(&name).ok().map(|r| r.full()).filter(|t| i.tags.contains(t)).into_iter().collect();
            match wanted.iter_mut().find(|(o, _)| o.id == i.id) {
                Some((_, tags)) => tags.extend(tag),
                None => wanted.push((i, tag)),
            }
        }
        let (mut out, body) = Out::new();
        let n = self.clone();
        let sent = blocking(move || {
            let dir = n.scratch()?;
            std::fs::create_dir(&dir.0)?;
            let (mut list, mut done) = (vec![], HashMap::<String, String>::new());
            for (image, tags) in wanted {
                let (mut config, mut files, mut diffs) = (image.config, vec![], vec![]);
                for l in &image.layers {
                    let file = format!("{l}.tar");
                    if !done.contains_key(l) {
                        done.insert(l.clone(), n.write_layer(l, BufWriter::with_capacity(PIECE, File::create(dir.0.join(&file))?))?);
                    }
                    diffs.push(done[l].clone());
                    files.push(file);
                }
                config["rootfs"]["diff_ids"] = json!(diffs);
                let raw = serde_json::to_vec(&config)?;
                let name = format!("{}.json", hex(&Sha256::digest(&raw)));
                std::fs::write(dir.0.join(&name), raw)?;
                list.push(json!({ "Config": name, "RepoTags": tags, "Layers": files }));
            }
            std::fs::write(dir.0.join("manifest.json"), serde_json::to_vec(&list)?)?;
            layer::pack(&mut out, &[(dir.0.clone(), PathBuf::new())], &How::default())?;
            Ok(out.finish()?)
        });
        tokio::spawn(async move {
            if let Err(e) = sent.await {
                eprintln!("saving images: {e}");
            }
        });
        Ok(streaming("application/x-tar", body))
    }

    /// Writes a layer as an archive and returns its checksum. It can differ from the one it was downloaded with,
    /// because the order of files in an archive is not kept; the files themselves are the same.
    fn write_layer(&self, name: &str, out: impl Write) -> Res<String> {
        let mut both = Both(out, Sha256::new());
        layer::pack(&mut both, &[(self.layer_dir(name), PathBuf::new())], &How { layer: true, ..Default::default() })?;
        Ok(format!("sha256:{}", hex(&both.1.finalize())))
    }

    pub(super) async fn load(self: &Arc<Self>, req: Request<Incoming>) -> Api<Response<Body>> {
        let upload = self.spool(req).await?;
        let _one = self.pulling.write().await;
        let n = self.clone();
        let names = blocking(move || {
            let dir = n.scratch()?;
            std::fs::create_dir(&dir.0)?;
            layer::unpack_archive(File::open(&upload.0)?, Root::Folder(&dir.0), Path::new("/"), &How { owner: Some((0, 0)), ..Default::default() })?;
            // Opened with the archive's folder as root, so a link in it cannot point at this computer's files.
            let open = |name: &str| inside(Root::Folder(&dir.0), || File::open(Path::new("/").join(name)).map_err(|e| format!("{name}: {e}").into()));
            let list: Vec<Value> = serde_json::from_reader(open("manifest.json").map_err(|_| "this is not an image archive from docker save. For a plain archive of files use: cr8 import")?)?;
            let mut names = vec![];
            for i in list {
                let config: Value = serde_json::from_reader(open(i["Config"].as_str().unwrap_or(""))?)?;
                let (files, diffs) = (strings(&i["Layers"]), strings(&config["rootfs"]["diff_ids"]));
                if config["os"] != OS || !runs(config["architecture"].as_str().unwrap_or("")) || files.len() != diffs.len() || !diffs.iter().all(|d| is_checksum(d)) {
                    return Err(format!("this image is not made for {OS} on {ARCH}, or it is damaged").into());
                }
                let chains = chain_ids(&diffs);
                for ((file, diff), chain) in files.iter().zip(&diffs).zip(&chains) {
                    if !n.layer_note(chain).exists() {
                        let to = n.scratch()?;
                        layer::import(open(file)?, None, &to.0, &[], diff, |_| true)?;
                        n.keep_layer(&to.0, chain)?;
                    }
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

    fn push_now(&self, name: &Ref, image: Image, login: String, tell: impl Fn(Value) -> bool) -> Res<()> {
        tell(json!({ "status": format!("The push refers to repository [{}/{}]", name.host, name.repo) }));
        let mut reg = Registry::new(name, login);
        let (mut config, mut layers, mut diffs) = (image.config, vec![], vec![]);
        for l in &image.layers {
            let label = &l[..12];
            if !tell(json!({ "status": "Preparing", "progressDetail": {}, "id": label })) {
                return Err("cancelled".into());
            }
            let file = self.passing()?;
            let mut zip = flate2::write::GzEncoder::new(Both(File::create(&file.0)?, Sha256::new()), flate2::Compression::fast());
            diffs.push(self.write_layer(l, &mut zip)?);
            let Both(zipped, hash) = zip.finish()?;
            let (digest, size) = (format!("sha256:{}", hex(&hash.finalize())), zipped.metadata()?.len());
            tell(json!({ "status": "Pushing", "progressDetail": {}, "id": label }));
            let new = reg.upload(&file.0, &digest)?;
            tell(json!({ "status": if new { "Pushed" } else { "Layer already exists" }, "progressDetail": {}, "id": label }));
            layers.push(json!({ "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": digest, "size": size }));
        }
        config["rootfs"]["diff_ids"] = json!(diffs);
        let file = self.passing()?;
        let raw = serde_json::to_vec(&config)?;
        let (digest, size) = (format!("sha256:{}", hex(&Sha256::digest(&raw))), raw.len());
        std::fs::write(&file.0, raw)?;
        reg.upload(&file.0, &digest)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_client_sees_that_an_archive_is_cut() {
        for whole in [true, false] {
            let (mut out, body) = Out::new();
            let sent = blocking(move || {
                out.write_all(&vec![7; PIECE + 1])?;
                if whole { Ok(out.finish()?) } else { Err("the disk broke".into()) }
            });
            let (_, got) = tokio::join!(sent, body.collect());
            assert_eq!(got.ok().map(|b| b.to_bytes().len()), whole.then_some(PIECE + 1));
        }
    }
}
