//! Stands in for the system in unit tests of the engine, so that they check our own logic without real containers or special rights.
//! What a container does is in its command: `exit 3`, `say hello`, `wait` until it is stopped, `stubborn` which only ends when it
//! is killed, and `broken` which cannot start.
use super::run::Spec;
use crate::Res;
use serde_json::{Value, json};
use std::{io::Cursor, path::{Path, PathBuf}, sync::{Arc, Condvar, Mutex}};
use tokio::io::{AsyncRead, AsyncWrite};

/// The exit code, as soon as there is one.
#[derive(Default)]
struct Life(Mutex<Option<i64>>, Condvar);

impl Life {
    fn end(&self, code: i64) {
        self.0.lock().unwrap().get_or_insert(code);
        self.1.notify_all();
    }
}

pub struct Process {
    pub id: u32,
    life: Arc<Life>,
    stubborn: bool,
}

impl Process {
    #[cfg(target_os = "linux")]
    pub async fn ended(&self) -> i64 {
        let life = self.life.clone();
        tokio::task::spawn_blocking(move || life.1.wait_while(life.0.lock().unwrap(), |code| code.is_none()).unwrap().unwrap()).await.unwrap()
    }
    #[cfg(windows)]
    pub fn wait(&self) -> i64 {
        self.life.1.wait_while(self.life.0.lock().unwrap(), |code| code.is_none()).unwrap().unwrap()
    }
    pub fn resize(&self, _rows: u64, _columns: u64) -> Res<()> {
        Ok(())
    }
    pub fn close_stdin(&self) {}
    pub fn ask_to_stop(&self, _signal: &str) -> bool {
        if !self.stubborn {
            self.life.end(0);
        }
        true
    }
    #[cfg(target_os = "linux")]
    pub fn signal(&self, n: i32) -> bool {
        self.life.end(128 + n as i64);
        true
    }
    pub fn kill(&self) {
        self.life.end(137);
    }
}

pub struct Pipes {
    pub stdin: Option<Box<dyn AsyncWrite + Send + Unpin>>,
    pub stdout: Option<Box<dyn AsyncRead + Send + Unpin>>,
    pub stderr: Option<Box<dyn AsyncRead + Send + Unpin>>,
}

#[derive(Default)]
pub struct System(Mutex<Vec<Arc<Life>>>);

impl System {
    pub fn start<T>(_id: &str, _config: T) -> Res<System> {
        Ok(System::default())
    }

    pub fn run(&self, spec: &Spec) -> Res<(Process, Pipes)> {
        #[cfg(windows)]
        let words: Vec<&str> = spec.command_line.split(' ').collect();
        #[cfg(not(windows))]
        let words: Vec<&str> = spec.command_line.iter().map(String::as_str).collect();
        let life = Arc::new(Life::default());
        let mut out = String::new();
        match words[..] {
            ["exit", code] => life.end(code.parse()?),
            ["say", text] => {
                out = format!("{text}\n");
                life.end(0);
            }
            ["wait" | "stubborn"] => {}
            _ => return Err(format!("{words:?}: no such file or directory").into()),
        }
        self.0.lock().unwrap().push(life.clone());
        let stdout: Box<dyn AsyncRead + Send + Unpin> = Box::new(Cursor::new(out.into_bytes()));
        Ok((Process { id: 7, life, stubborn: words == ["stubborn"] }, Pipes { stdin: spec.stdin.then(|| Box::new(tokio::io::sink()) as _), stdout: Some(stdout), stderr: None }))
    }

    pub fn end(&self) {
        self.0.lock().unwrap().iter().for_each(|l| l.end(137));
    }
    pub fn pause(&self, _on: bool) -> Res<()> {
        Ok(())
    }
    pub fn statistics(&self) -> Res<Value> {
        Ok(json!({}))
    }
}

#[cfg(windows)]
impl System {
    pub fn processes(&self) -> Res<Value> {
        Ok(json!([]))
    }
}

#[cfg(target_os = "linux")]
impl System {
    pub fn processes(&self) -> Vec<String> {
        vec![]
    }
    pub fn pause_and_wait(&self) -> Res<()> {
        Ok(())
    }
    pub fn out_of_memory(&self) -> bool {
        false
    }
    pub fn allow(&self, _: &super::devices::Gifts) -> Res<()> {
        Ok(())
    }
    pub fn limit(&self, _: &[(&str, String)]) -> Res<()> {
        Ok(())
    }
    pub fn network(&self) -> Option<Arc<std::os::fd::OwnedFd>> {
        None
    }
    pub fn main(&self) -> Res<&Arc<std::os::fd::OwnedFd>> {
        Err("a fake container has no process".into())
    }
}

// ---- disks ----

pub fn create_writable(dir: &Path, _parents: &[PathBuf]) -> Res<()> {
    Ok(std::fs::create_dir(dir)?)
}

#[cfg(windows)]
pub fn mount(dir: &Path, _parents: &[PathBuf]) -> Res<String> {
    Ok(dir.to_string_lossy().into_owned())
}

#[cfg(not(windows))]
pub fn mount(dir: &Path, _parents: &[PathBuf], _brief: bool) -> Res<String> {
    Ok(dir.to_string_lossy().into_owned())
}

pub fn unmount(_dir: &Path) {}

pub fn remove_tree(dir: &Path) -> Res<()> {
    Ok(std::fs::remove_dir_all(dir)?)
}

#[cfg(windows)]
pub fn write_names(_volume: &str, _names: &str) -> Res<()> {
    Ok(())
}

// ---- network ----

#[cfg(windows)]
pub fn connect(_id: &str, _ports: &[(String, String, u16, u16)]) -> Res<super::net::Address> {
    Ok(super::net::Address { ip: "127.0.0.1".into(), gateway: "127.0.0.1".into(), mac: String::new(), prefix: 20 })
}

#[cfg(windows)]
pub fn disconnect(_id: &str) {}
