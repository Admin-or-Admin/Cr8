//! What only macOS needs: finding the engine this Mac runs, finding Docker's tools, and reaching volumes,
//! which are inside that engine's virtual machine and so not in a folder we can open.
use crate::{Res, engine::Engine, http::*};
use http_body_util::{BodyExt, channel::Channel};
use hyper::{Method, body::Incoming};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

pub const NO_ENGINE: &str = "no Docker engine is running. Start Docker Desktop, OrbStack or Colima first";

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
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

pub async fn find_engine() -> Option<String> {
    let ours = crate::sock();
    let machines = std::fs::read_dir(format!("{}/.colima", home())).into_iter().flatten().filter_map(|d| d.ok()?.file_name().into_string().ok()).collect();
    for socket in sockets(&home(), std::env::var("DOCKER_HOST").ok(), machines) {
        if socket != ours && crate::engine::ping(&socket).await {
            return Some(socket);
        }
    }
    None
}

/// Programs started from the Dock, or by an editor or AI tool, do not get the PATH of the terminal.
pub fn path() -> String {
    let now = std::env::var("PATH").unwrap_or_default();
    format!("{now}:/opt/homebrew/bin:/usr/local/bin:{}/.orbstack/bin:/Applications/Docker.app/Contents/Resources/bin", home())
}

/// Homebrew puts Docker's plugins where `docker` does not look. They also work as programs of their own.
/// None when `docker` finds the plugin itself, or when it is not installed.
fn plugin(name: &str) -> Option<PathBuf> {
    let own = [&format!("{}/.docker", home()), "/usr/local/lib/docker", "/usr/local/libexec/docker"];
    if own.iter().any(|d| Path::new(d).join("cli-plugins").join(name).exists()) {
        return None;
    }
    Some(Path::new("/opt/homebrew/lib/docker/cli-plugins").join(name)).filter(|p| p.exists())
}

/// The program and arguments for a docker command that needs a plugin `docker` cannot find.
pub fn plugin_command(args: &[String]) -> Option<(PathBuf, Vec<String>)> {
    let (name, rest) = as_plugin(args)?;
    Some((plugin(name)?, rest))
}

fn as_plugin(args: &[String]) -> Option<(&'static str, Vec<String>)> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (name, skip, build) = match words[..] {
        ["compose", ..] => ("docker-compose", 1, false),
        ["buildx", ..] => ("docker-buildx", 1, false),
        ["build", ..] => ("docker-buildx", 1, true),
        ["image" | "builder", "build", ..] => ("docker-buildx", 2, true),
        _ => return None,
    };
    let build = build.then(|| "build".to_owned());
    Some((name, build.into_iter().chain(args[skip..].iter().cloned()).collect()))
}

const FOLDER: &str = "bd-volume";

/// A container that is never started, only there so that the engine opens a volume for us.
struct Helper {
    engine: Arc<Engine>,
    id: String,
}

impl Helper {
    async fn new(engine: &Arc<Engine>, volume: &str) -> Res<Self> {
        let images = engine.get("/images/json").await?;
        let mut problem = "this needs an image, no matter which. Get one with: bd pull alpine".to_owned();
        for image in images.as_array().into_iter().flatten().take(5) {
            let body = json!({
                "Image": image["Id"], "Cmd": ["none"], "Labels": { "betterdocker.helper": "volume" },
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
    fn finds_every_colima_machine() {
        let machines = || vec!["work".to_owned(), "default".to_owned()];
        let found = sockets("/h", Some("unix:///mine.sock".into()), machines());
        assert_eq!(found[0], "/mine.sock");
        assert_eq!(found.iter().filter(|s| s.contains("/default/")).count(), 1);
        assert!(found.contains(&"/h/.colima/work/docker.sock".to_owned()));
        assert!(!sockets("/h", Some("tcp://1.2.3.4:2375".into()), machines()).iter().any(|s| s.contains("1.2.3.4")));
    }

    #[test]
    fn plugin_arguments() {
        let run = |line: &str| as_plugin(&line.split(' ').map(str::to_owned).collect::<Vec<_>>()).map(|(name, args)| format!("{name} {}", args.join(" ")));
        assert_eq!(run("compose -f x up").unwrap(), "docker-compose -f x up");
        assert_eq!(run("build -t a .").unwrap(), "docker-buildx build -t a .");
        assert_eq!(run("image build .").unwrap(), "docker-buildx build .");
        assert_eq!(run("buildx ls").unwrap(), "docker-buildx ls");
        assert!(run("image ls").is_none() && run("ps").is_none());
    }

    #[test]
    fn top_folder_of_an_archive() {
        let mut head = [0u8; 512];
        head[..2].copy_from_slice(b"./");
        head[100..107].copy_from_slice(b"0000750");
        head[156] = b'5';
        let tar = root_entry(&head).unwrap();
        assert!(tar.len() == 1536 && tar.starts_with(b"bd-volume/\0") && &tar[100..107] == b"0000750");
        head[2] = b'f';
        assert!(root_entry(&head).is_none() && root_entry(b"short").is_none());
    }
}
