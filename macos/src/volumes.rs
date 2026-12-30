//! Reaching volumes, which are inside the engine's virtual machine and so not in a folder we can open.
use crate::{Res, cli::build::Reader, http::*, service::{Engine, MOST_FILES}};
use http_body_util::{BodyExt, channel::Channel};
use hyper::{Method, Response, body::Incoming};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    process::Stdio,
    sync::Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const FOLDER: &str = "cr8-volume";

/// A container that is never started, only there so that the engine opens a volume for us.
struct Helper {
    engine: Arc<Engine>,
    id: String,
}

impl Helper {
    async fn new(engine: &Arc<Engine>, volume: &str) -> Res<Self> {
        let images = engine.get("/images/json").await?;
        let mut problem = "this needs an image, no matter which. Get one with: cr8 pull alpine".to_owned();
        for image in images.as_array().into_iter().flatten().take(5) {
            let body = json!({
                "Image": image["Id"], "Cmd": ["none"], "Labels": { "cr8.helper": "volume" },
                "HostConfig": { "NetworkMode": "none", "Mounts": [{
                    "Type": "volume", "Source": volume, "Target": format!("/{FOLDER}"), "VolumeOptions": { "NoCopy": true },
                }] },
            });
            match engine.call(Method::POST, "/containers/create", body).await {
                Ok(made) => {
                    let id = json_body(made).await?["Id"].as_str().ok_or("the engine did not name the container")?.to_owned();
                    return Ok(Helper { engine: engine.clone(), id });
                }
                Err(e) => problem = e.to_string(),
            }
        }
        Err(problem.into())
    }

    /// The volume as a tar stream. With `inside`, names start at the volume; otherwise they start with FOLDER.
    async fn read(&self, inside: bool) -> Res<Incoming> {
        let path = format!("/containers/{}/archive?path=/{FOLDER}{}", self.id, if inside { "/." } else { "" });
        Ok(self.engine.call(Method::GET, &path, Value::Null).await?.into_body())
    }

    /// One file or folder of the volume as an archive, in which names start with its own.
    async fn part(&self, parts: &[String]) -> Res<Response<Incoming>> {
        let path: String = parts.iter().map(|p| format!("/{p}")).collect();
        self.engine.call(Method::GET, &format!("/containers/{}/archive?path={}", self.id, enc(&format!("/{FOLDER}{path}"))), Value::Null).await
    }

    async fn write(&self, to: &str, tar: Body) -> Res<()> {
        let path = format!("/containers/{}/archive?path={to}", self.id);
        checked(send(self.engine.dial().await?, request(Method::PUT, &path, tar)?).await?).await?.into_body().collect().await?;
        Ok(())
    }

    /// Without v=1, which would also delete volumes that have no name.
    async fn remove(self) {
        let _ = self.engine.call(Method::DELETE, &format!("/containers/{}?force=1", self.id), Value::Null).await;
    }
}

/// Copies everything, then reads the copy back. Only Ok when both are the same, so the original may go.
pub async fn copy_volume(engine: &Arc<Engine>, from: &str, to: &str) -> Res<()> {
    let old = Helper::new(engine, from).await?;
    let new = match Helper::new(engine, to).await {
        Ok(new) => new,
        Err(e) => {
            old.remove().await;
            return Err(e);
        }
    };
    let work = async {
        let mut source = old.read(false).await?;
        let (mut tx, body) = Channel::<_, crate::Error>::new(4);
        let sum = tokio::spawn(async move {
            let mut sum = Sha256::new();
            while let Some(frame) = source.frame().await {
                match frame {
                    Ok(f) => {
                        if let Ok(data) = f.into_data() {
                            sum.update(&data);
                            tx.send_data(data).await.map_err(|_| "the engine stopped reading")?;
                        }
                    }
                    Err(e) => {
                        tx.abort("the volume could not be read".into());
                        return Err(e.into());
                    }
                }
            }
            Res::Ok(sum.finalize())
        });
        let written = new.write("/", body.boxed_unsync()).await;
        let sum = sum.await?;
        written?;
        let (mut copy, mut check) = (new.read(false).await?, Sha256::new());
        while let Some(frame) = copy.frame().await {
            if let Ok(data) = frame?.into_data() {
                check.update(&data);
            }
        }
        if sum? == check.finalize() { Ok(()) } else { Err(crate::Error::from("the copy is not the same as the original")) }
    };
    let result = work.await;
    old.remove().await;
    new.remove().await;
    result
}

/// A .tar.gz of the volume.
pub async fn export_volume(engine: &Arc<Engine>, name: &str) -> Res<Body> {
    let helper = Helper::new(engine, name).await?;
    let start = async {
        let source = helper.read(true).await?;
        Res::Ok((source, Command::new("/usr/bin/gzip").arg("-c").stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?))
    };
    let (mut source, mut gzip) = match start.await {
        Ok(started) => started,
        Err(e) => {
            helper.remove().await;
            return Err(e);
        }
    };
    let (mut tx, body) = Channel::<_, crate::Error>::new(4);
    let (mut stdin, mut out) = (gzip.stdin.take().unwrap(), gzip.stdout.take().unwrap());
    tokio::spawn(async move {
        let feed = async move {
            while let Some(frame) = source.frame().await {
                if let Ok(data) = frame?.into_data() {
                    stdin.write_all(&data).await?;
                }
            }
            Res::Ok(())
        };
        let drain = async {
            loop {
                let mut buf = Vec::with_capacity(65536);
                if out.read_buf(&mut buf).await? == 0 {
                    return Res::Ok(());
                }
                tx.send_data(buf.into()).await.map_err(|_| "nobody reads the backup any more")?;
            }
        };
        let done = tokio::try_join!(feed, drain).is_ok() && gzip.wait().await.is_ok_and(|s| s.success());
        helper.remove().await;
        // An aborted body reaches the client as an error, never as a short but valid-looking file.
        if !done {
            tx.abort("the backup was interrupted".into());
        }
    });
    Ok(body.boxed_unsync())
}

/// What is in one folder of a volume. The engine only hands out a folder with everything below it, so large ones take a while.
pub async fn list_files(engine: &Arc<Engine>, name: &str, parts: &[String]) -> Res<Value> {
    let helper = Helper::new(engine, name).await?;
    let work = async {
        let from = Reader::new(helper.part(parts).await?);
        tokio::task::spawn_blocking(move || list_archive(from)).await?
    };
    let result = work.await;
    helper.remove().await;
    result
}

fn list_archive(from: impl Read) -> Res<Value> {
    let (mut files, mut more) = (vec![], false);
    for (n, entry) in tar::Archive::new(from).entries()?.enumerate() {
        let entry = entry?;
        let (path, head) = (entry.path()?, entry.header());
        let kind = head.entry_type();
        if n == 0 {
            if !kind.is_dir() {
                return Err("this is not a folder".into());
            }
            continue;
        }
        if path.components().count() != 2 {
            continue;
        }
        if files.len() == MOST_FILES {
            more = true;
            break;
        }
        files.push(json!({
            "Name": path.file_name().map(|n| n.to_string_lossy()),
            // Another name of a file that came before says nothing about its size.
            "Size": if kind.is_hard_link() { None } else { Some(entry.size()) },
            "Kind": if kind.is_symlink() { "link" } else if kind.is_dir() { "folder" } else if kind.is_file() || kind.is_hard_link() { "file" } else { "other" },
            "Changed": head.mtime().ok(),
            "Link": if kind.is_symlink() { entry.link_name()?.map(|l| l.to_string_lossy().into_owned()) } else { None },
        }));
    }
    Ok(json!({ "Files": files, "More": more }))
}

/// One file of a volume, or only its first bytes.
pub async fn read_file(engine: &Arc<Engine>, name: &str, parts: &[String], most: u64) -> Res<Body> {
    let helper = Helper::new(engine, name).await?;
    let from = match helper.part(parts).await {
        Ok(answer) => Reader::new(answer),
        Err(e) => {
            helper.remove().await;
            return Err(e);
        }
    };
    let (mut tx, body) = Channel::<_, crate::Error>::new(4);
    let (found, is_file) = tokio::sync::oneshot::channel();
    let here = tokio::runtime::Handle::current();
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            let mut archive = tar::Archive::new(from);
            let first = archive.entries().ok().and_then(|mut e| e.next()).and_then(Result::ok).filter(|e| e.header().entry_type().is_file());
            let _ = found.send(first.is_some());
            let Some(file) = first else { return };
            let mut file = file.take(most);
            loop {
                let mut buf = vec![0; 65536];
                match file.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => {
                        buf.truncate(n);
                        if here.block_on(tx.send_data(buf.into())).is_err() {
                            return;
                        }
                    }
                    Err(_) => return tx.abort("the file could not be read to its end".into()),
                }
            }
        })
        .await;
        helper.remove().await;
    });
    if is_file.await.unwrap_or(false) { Ok(body.boxed_unsync()) } else { Err("this is not a file".into()) }
}

/// Unpacks a .tar.gz into a new, empty volume.
pub async fn import_volume(engine: &Arc<Engine>, name: &str, mut file: Incoming) -> Res<()> {
    let helper = Helper::new(engine, name).await?;
    let work = async {
        // The engine leaves the volume's own folder as it is, so its owner and rights follow separately.
        let mut gunzip = Command::new("/usr/bin/gzip").arg("-dc").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn()?;
        let (mut stdin, mut out) = (gunzip.stdin.take().unwrap(), gunzip.stdout.take().unwrap());
        let (mut tx, body) = Channel::<_, crate::Error>::new(4);
        let feed = async move {
            while let Some(frame) = file.frame().await {
                if let Ok(data) = frame?.into_data()
                    && stdin.write_all(&data).await.is_err()
                {
                    break; // not a gzip file; its exit code below says so
                }
            }
            Res::Ok(())
        };
        let drain = async move {
            let mut first = Vec::new();
            loop {
                let mut buf = Vec::with_capacity(65536);
                if out.read_buf(&mut buf).await? == 0 {
                    break;
                }
                if first.len() < 512 {
                    first.extend_from_slice(&buf[..buf.len().min(512 - first.len())]);
                }
                if tx.send_data(buf.into()).await.is_err() {
                    break; // the engine's answer says why
                }
            }
            if !gunzip.wait().await?.success() {
                tx.abort("not a whole .tar.gz file".into());
                return Err("the file is damaged or not a .tar.gz".into());
            }
            Res::Ok(first)
        };
        let target = format!("/{FOLDER}");
        let write = async { Res::Ok(helper.write(&target, body.boxed_unsync()).await) };
        let (fed, first, written) = tokio::join!(feed, drain, write);
        fed?;
        let first = first?;
        written??;
        match root_entry(&first) {
            Some(tar) => helper.write("/", full(tar)).await,
            None => Ok(()),
        }
    };
    let result = work.await;
    helper.remove().await;
    result
}

/// When an archive starts with an entry for its top folder: an archive with only that entry, named FOLDER.
fn root_entry(block: &[u8]) -> Option<Vec<u8>> {
    let mut head: [u8; 512] = block.try_into().ok()?;
    let name = head[..100].split(|b| *b == 0).next()?;
    if ![&b"./"[..], b"."].contains(&name) || head[156] != b'5' {
        return None;
    }
    head[..100].fill(0);
    head[..FOLDER.len()].copy_from_slice(FOLDER.as_bytes());
    head[FOLDER.len()] = b'/';
    head[148..156].fill(b' '); // the sum counts its own field as spaces
    let sum: u32 = head.iter().map(|b| u32::from(*b)).sum();
    head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut tar = head.to_vec();
    tar.resize(512 * 3, 0);
    Some(tar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_one_folder_of_an_archive() {
        let mut t = tar::Builder::new(vec![]);
        for (name, kind, text) in [("d/", tar::EntryType::Directory, ""), ("d/a", tar::EntryType::Regular, "hi"), ("d/sub/", tar::EntryType::Directory, ""), ("d/sub/deep", tar::EntryType::Regular, "no"), ("d/l", tar::EntryType::Symlink, "")] {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(kind);
            h.set_size(text.len() as u64);
            h.set_mtime(7);
            if kind.is_symlink() {
                h.set_link_name("/etc/passwd").unwrap();
            }
            t.append_data(&mut h, name, text.as_bytes()).unwrap();
        }
        let raw = t.into_inner().unwrap();
        let list = list_archive(&raw[..]).unwrap();
        let of = |k: &str| list["Files"].as_array().unwrap().iter().map(|f| f[k].clone()).collect::<Vec<_>>();
        assert_eq!((of("Name"), of("Kind")), (vec![json!("a"), json!("sub"), json!("l")], vec![json!("file"), json!("folder"), json!("link")]));
        assert_eq!((&list["Files"][0]["Size"], &list["Files"][0]["Changed"], &list["Files"][2]["Link"], &list["More"]), (&json!(2), &json!(7), &json!("/etc/passwd"), &json!(false)));
        assert!(list_archive(&raw[512..]).is_err(), "a file is not a folder");
    }

    #[test]
    fn top_folder_of_an_archive() {
        let mut head = [0u8; 512];
        head[..2].copy_from_slice(b"./");
        head[100..107].copy_from_slice(b"0000750");
        head[156] = b'5';
        let tar = root_entry(&head).unwrap();
        assert!(tar.len() == 1536 && tar.starts_with(b"cr8-volume/\0") && &tar[100..107] == b"0000750");
        head[2] = b'f';
        assert!(root_entry(&head).is_none() && root_entry(b"short").is_none());
    }
}
