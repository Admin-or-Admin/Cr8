//! Downloading the command line programs that come from Docker, and checking that they are the right ones.
use crate::{Res, platform};
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path, process::Command};

/// Address, SHA-256, and file name; an empty name means an archive to unpack, a path means one file out of an archive.
pub type Download = (&'static str, &'static str, &'static str);

pub fn fetch((url, sha256, name): &Download, dir: &Path) -> Res<()> {
    println!("Downloading {}", url.rsplit('/').next().unwrap());
    let tmp = dir.join("download.tmp");
    // curl ships with Windows and nearly every Linux, so BetterDocker needs no TLS library of its own.
    let ok = Command::new(platform::CURL).args(["-fL", "--proto-redir", "=https", "--progress-bar", "-o"]).arg(&tmp).arg(url).status()?.success();
    if !ok {
        return Err("download failed".into());
    }
    let got = hash(&tmp)?;
    if got != *sha256 {
        std::fs::remove_file(&tmp)?;
        return Err(format!("checksum is {got}, expected {sha256}; the file was deleted").into());
    }
    if name.is_empty() || name.contains('/') {
        let ok = Command::new(platform::TAR).arg("-xf").arg(&tmp).arg("-C").arg(dir).arg("--strip-components=1").args((!name.is_empty()).then_some(name)).status()?.success();
        std::fs::remove_file(&tmp)?;
        return if ok { Ok(()) } else { Err("could not unpack it".into()) };
    }
    std::fs::rename(&tmp, dir.join(name))?;
    platform::make_executable(&dir.join(name))
}

fn hash(path: &Path) -> Res<String> {
    let (mut f, mut h, mut buf) = (std::fs::File::open(path)?, Sha256::new(), vec![0; 1 << 20]);
    loop {
        match f.read(&mut buf)? {
            0 => return Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect()),
            n => h.update(&buf[..n]),
        }
    }
}
