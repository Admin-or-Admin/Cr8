//! macOS has no containers of its own, so an engine that already runs does the work.
use crate::{Config, Res, http::*, platform, service::Engine, volumes};
use hyper::{Method, Request, Response, StatusCode, Uri, body::Incoming};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

pub const NO_ENGINE: &str = "no Docker engine is running. Start Docker Desktop, OrbStack or Colima first";

/// The engine in use. It changes when the user stops one and starts another.
pub type State = std::sync::Mutex<String>;

pub fn state(cfg: &Config) -> State {
    cfg.attach.clone().into()
}

impl Engine {
    pub async fn running(&self) -> bool {
        self.ensure().await.is_ok()
    }

    pub async fn ensure(&self) -> Res<()> {
        self.call(Method::GET, "/_ping", Value::Null).await.map(drop)
    }

    pub async fn dial(&self) -> Res<Box<dyn Io>> {
        let known = self.state.lock().unwrap().clone();
        if !known.is_empty()
            && let Ok(io) = platform::dial(&known).await
        {
            return Ok(Box::new(io));
        }
        let engine = find_engine().await.ok_or(NO_ENGINE)?;
        let io = platform::dial(&engine).await?;
        *self.state.lock().unwrap() = engine;
        Ok(Box::new(io))
    }

    pub async fn stop(&self) {}

    /// The engine is never our own here.
    pub fn attached(&self) -> bool {
        true
    }

    /// The data is inside the engine's virtual machine, so it is copied.
    pub async fn move_volume(self: &Arc<Self>, old: &Value, new: &Value) -> Res<()> {
        let name = |v: &Value| v["Name"].as_str().unwrap_or("").to_owned();
        volumes::copy_volume(self, &name(old), &name(new)).await
    }

    pub async fn volume_export(self: &Arc<Self>, uri: &Uri) -> Res<Response<Body>> {
        let name = query(uri, "name");
        self.local_volume(&name, false).await?;
        Ok(Response::new(volumes::export_volume(self, &name).await?))
    }

    pub async fn volume_import(self: &Arc<Self>, req: Request<Incoming>) -> Res<()> {
        let name = query(req.uri(), "name");
        self.create_volume(&name, &Value::Null).await?;
        if let Err(e) = volumes::import_volume(self, &name, req.into_body()).await {
            let _ = self.remove_volume(&name).await;
            return Err(format!("import failed and the new volume was removed: {e}").into());
        }
        Ok(())
    }
}

async fn ping(socket: &str) -> bool {
    let probe = async {
        let res = send(platform::dial(socket).await?, request(Method::GET, "/_ping", empty())?).await?;
        Res::Ok(res.status() == StatusCode::OK)
    };
    matches!(tokio::time::timeout(Duration::from_secs(5), probe).await, Ok(Ok(true)))
}

/// Every place an engine may listen, the most likely first. Colima can run several machines, each with a folder.
fn sockets(home: &str, chosen: Option<String>, mut machines: Vec<String>) -> Vec<String> {
    machines.sort();
    let mut all: Vec<String> = chosen.and_then(|h| h.strip_prefix("unix://").map(str::to_owned)).into_iter().collect();
    all.extend([".docker/run/docker.sock", ".orbstack/run/docker.sock", ".colima/default/docker.sock"].map(|p| format!("{home}/{p}")));
    all.extend(machines.iter().map(|m| format!("{home}/.colima/{m}/docker.sock")));
    all.extend([format!("{home}/.rd/docker.sock"), "/var/run/docker.sock".into()]);
    let mut seen = std::collections::HashSet::new();
    all.retain(|s| seen.insert(s.clone()));
    all
}

async fn find_engine() -> Option<String> {
    let ours = crate::sock();
    let machines = std::fs::read_dir(format!("{}/.colima", platform::home())).into_iter().flatten().filter_map(|d| d.ok()?.file_name().into_string().ok()).collect();
    for socket in sockets(&platform::home(), std::env::var("DOCKER_HOST").ok(), machines) {
        if socket != ours && ping(&socket).await {
            return Some(socket);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_every_colima_machine() {
        let machines = || vec!["work".to_owned(), "default".to_owned()];
        let found = sockets("/h", Some("unix:///mine.sock".into()), machines());
        assert_eq!(found[0], "/mine.sock");
        assert_eq!(found.iter().filter(|s| s.contains("/default/")).count(), 1);
        assert!(found.contains(&"/h/.colima/work/docker.sock".to_owned()));
        assert!(!sockets("/h", Some("tcp://1.2.3.4:2375".into()), machines()).iter().any(|s| s.contains("1.2.3.4")));
    }
}
