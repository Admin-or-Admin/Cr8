//! Our own engine lives inside this service, and volumes are folders of this computer. macOS has its own version of this file.
use crate::{Config, Res, engine::Native, http::*, platform, service::{Engine, MOST_FILES, path_parts, serve_connection}};
use http_body_util::{BodyExt, channel::Channel};
use hyper::{Request, Response, Uri, body::Incoming};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, sync::Arc, time::UNIX_EPOCH};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, process::Command};

pub type State = tokio::sync::Mutex<Option<Arc<Native>>>;

pub fn state(_: &Config) -> State {
    State::default()
}

impl Engine {
    pub async fn running(&self) -> bool {
        !self.cfg.attach.is_empty() || self.state.lock().await.is_some()
    }

    pub async fn native(&self) -> Res<Arc<Native>> {
        let mut slot = self.state.lock().await;
        if slot.is_none() {
            *slot = Some(Native::open(self.cfg.data_root.clone(), self.cfg.temp_root.clone())?);
        }
        Ok(slot.clone().unwrap())
    }

    pub async fn ensure(&self) -> Res<()> {
        if self.cfg.attach.is_empty() { self.native().await.map(drop) } else { Ok(()) }
    }

    pub async fn dial(&self) -> Res<Box<dyn Io>> {
        if !self.cfg.attach.is_empty() {
            return Ok(Box::new(platform::dial(&self.cfg.attach).await?));
        }
        let native = self.native().await?;
        let (ours, theirs) = tokio::io::duplex(256 << 10);
        tokio::spawn(serve_connection(theirs, move |req| native.clone().handle(req)));
        Ok(Box::new(ours))
    }

    /// Hands a client's request to the engine.
    pub async fn ask(&self, req: Request<Body>) -> Res<Response<Body>> {
        // Without a connection in between, which would copy everything twice. The Windows engine still needs one.
        #[cfg(target_os = "linux")]
        if self.cfg.attach.is_empty() {
            return Ok(self.native().await?.handle(req).await);
        }
        forward(self.dial().await?, req).await
    }

    pub async fn stop(&self) {
        let running = self.state.lock().await.take();
        if let Some(n) = running {
            n.close().await;
        }
    }

    /// Whether the engine is not our own.
    pub async fn attached(&self) -> bool {
        !self.cfg.attach.is_empty()
    }

    /// Moves the data folder, so renaming is instant and never copies.
    pub async fn move_volume(&self, old: &Value, new: &Value) -> Res<()> {
        move_folder(old, new)
    }

    pub async fn volume_export(&self, uri: &Uri) -> Res<Response<Body>> {
        let dir = mountpoint(&self.local_volume(&query(uri, "name"), false).await?)?;
        let mut cmd = Command::new(platform::TAR);
        cmd.args(["-czf", "-", "-C"]).arg(dir).arg(".").stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        platform::hide_window(&mut cmd);
        let mut tar = cmd.spawn()?;
        let mut out = tar.stdout.take().unwrap();
        let (mut tx, body) = Channel::<_, crate::Error>::new(4);
        tokio::spawn(async move {
            loop {
                let mut buf = Vec::with_capacity(65536);
                match out.read_buf(&mut buf).await {
                    Ok(0) => break,
                    Ok(_) if tx.send_data(buf.into()).await.is_ok() => {}
                    _ => return tx.abort("export interrupted".into()),
                }
            }
            // An aborted body reaches the client as an error, never as a short but valid-looking file.
            if !tar.wait().await.is_ok_and(|s| s.success()) {
                tx.abort("tar failed".into());
            }
        });
        Ok(Response::new(body.boxed_unsync()))
    }

    /// What is in one folder of a volume.
    pub async fn volume_files(&self, uri: &Uri) -> Res<Value> {
        let dir = mountpoint(&self.local_volume(&query(uri, "name"), false).await?)?;
        let parts = path_parts(&query(uri, "path"))?;
        tokio::task::spawn_blocking(move || list_folder(Path::new(&dir), &parts)).await?
    }

    /// One file of a volume, or only its first `limit` bytes.
    pub async fn volume_file(&self, uri: &Uri) -> Res<Response<Body>> {
        let dir = mountpoint(&self.local_volume(&query(uri, "name"), false).await?)?;
        let parts = path_parts(&query(uri, "path"))?;
        let file = tokio::task::spawn_blocking(move || platform::file_inside(Path::new(&dir), &parts)).await??;
        // Not more than it has now, because a log may grow as fast as we read it.
        let most = file.metadata()?.len().min(query(uri, "limit").parse().unwrap_or(u64::MAX));
        let mut from = tokio::fs::File::from_std(file).take(most);
        let (mut tx, body) = Channel::<_, crate::Error>::new(4);
        tokio::spawn(async move {
            loop {
                let mut buf = Vec::with_capacity(65536);
                match from.read_buf(&mut buf).await {
                    Ok(0) => break,
                    Ok(_) if tx.send_data(buf.into()).await.is_ok() => {}
                    _ => return tx.abort("the file could not be read to its end".into()),
                }
            }
        });
        Ok(Response::new(body.boxed_unsync()))
    }

    pub async fn volume_import(&self, req: Request<Incoming>) -> Res<()> {
        let name = query(req.uri(), "name");
        let v = self.create_volume(&name, &Value::Null).await?;
        let unpack = async {
            let mut cmd = Command::new(platform::TAR);
            cmd.args(["-xzf", "-", "-C"]).arg(mountpoint(&v)?).stdin(Stdio::piped()).stderr(Stdio::piped());
            platform::hide_window(&mut cmd);
            let mut tar = cmd.spawn()?;
            let mut stdin = tar.stdin.take().unwrap();
            let mut body = req.into_body();
            while let Some(frame) = body.frame().await {
                if let Ok(data) = frame?.into_data()
                    && stdin.write_all(&data).await.is_err()
                {
                    break; // tar gave up; its own message below says why
                }
            }
            drop(stdin);
            let out = tar.wait_with_output().await?;
            if out.status.success() { Ok(()) } else { Err(crate::Error::from(String::from_utf8_lossy(&out.stderr).trim().to_owned())) }
        };
        if let Err(e) = unpack.await {
            let _ = self.remove_volume(&name).await;
            return Err(format!("import failed and the new volume was removed: {e}").into());
        }
        Ok(())
    }
}

fn list_folder(dir: &Path, parts: &[String]) -> Res<Value> {
    let (_open, path) = platform::folder_inside(dir, parts)?;
    let (mut files, mut more) = (vec![], false);
    for entry in std::fs::read_dir(path)? {
        if files.len() == MOST_FILES {
            more = true;
            break;
        }
        let entry = entry?;
        let Ok(m) = entry.metadata() else { continue }; // deleted meanwhile. This is about a link itself, not where it leads
        let kind = m.file_type();
        files.push(json!({
            "Name": entry.file_name().to_string_lossy(), "Size": m.len(),
            "Kind": if kind.is_symlink() { "link" } else if kind.is_dir() { "folder" } else if kind.is_file() { "file" } else { "other" },
            "Changed": m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()),
            "Link": if kind.is_symlink() { std::fs::read_link(entry.path()).ok().map(|l| l.to_string_lossy().into_owned()) } else { None },
        }));
    }
    Ok(json!({ "Files": files, "More": more }))
}

fn move_folder(old: &Value, new: &Value) -> Res<()> {
    let (src, dst) = (mountpoint(old)?, mountpoint(new)?);
    // remove_dir only succeeds while the folder is empty.
    std::fs::remove_dir(&dst).and_then(|()| std::fs::rename(&src, &dst)).map_err(|e| {
        let _ = std::fs::create_dir(&dst);
        e.into()
    })
}

fn mountpoint(v: &Value) -> Res<String> {
    Ok(v["Mountpoint"].as_str().filter(|m| !m.is_empty()).ok_or("the engine did not say where the volume is")?.to_owned())
}
