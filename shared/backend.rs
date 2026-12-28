//! Our own engine lives inside this service, and volumes are folders of this computer. macOS has its own version of this file.
use crate::{Config, Res, engine::Native, http::*, platform, service::{Engine, serve_connection}};
use http_body_util::{BodyExt, channel::Channel};
use hyper::{Request, Response, Uri, body::Incoming};
use serde_json::Value;
use std::{process::Stdio, sync::Arc};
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
