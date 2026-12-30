//! Small settings that the service itself remembers, each in a file of its own.
use crate::{Config, Res};
use serde::{Serialize, de::DeserializeOwned};
use std::path::PathBuf;

/// On a Mac the storage can move to another drive, and these stay. Elsewhere only the service may write, and only there.
fn file(cfg: &Config, name: &str) -> PathBuf {
    if cfg!(target_os = "macos") { crate::install_dir() } else { cfg.data_root.clone() }.join(format!("{name}.json"))
}

/// What was saved last. A missing or damaged file counts as nothing saved.
pub fn read<T: DeserializeOwned + Default>(cfg: &Config, name: &str) -> T {
    std::fs::read(file(cfg, name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn write(cfg: &Config, name: &str, v: &impl Serialize) -> Res<()> {
    let file = file(cfg, name);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let new = file.with_extension("new");
    std::fs::write(&new, serde_json::to_vec_pretty(v)?)?;
    Ok(std::fs::rename(new, file)?)
}
