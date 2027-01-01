//! Moves images, containers and volumes to another folder or drive.
use crate::{Res, platform, windows_engine::folder_size};
use std::{
    io,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Component, Path, PathBuf, Prefix},
    process::Command,
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Storage::FileSystem::*, System::Threading::CREATE_NO_WINDOW};

fn wide(s: &Path) -> Vec<u16> {
    s.as_os_str().encode_wide().chain([0]).collect()
}

struct Drive {
    name: Vec<u16>,
    /// Built in or plugged in, and not from the network.
    local: bool,
    format: String,
    free: u64,
}

/// The drive a folder is on, or would be on.
fn drive(path: &Path) -> Res<Drive> {
    let there = path.ancestors().find(|p| p.exists()).ok_or_else(|| format!("{}: this drive is not connected", path.display()))?;
    let error = || format!("{}: {}", there.display(), io::Error::last_os_error());
    let (mut name, mut format, mut free) = (vec![0u16; 1024], [0u16; 64], 0);
    // SAFETY: the path is NUL-terminated, every buffer is as long as we say, and what is null may be.
    let kind = unsafe {
        if GetVolumePathNameW(wide(there).as_ptr(), name.as_mut_ptr(), name.len() as u32) == 0
            || GetVolumeInformationW(name.as_ptr(), null_mut(), 0, null_mut(), null_mut(), null_mut(), format.as_mut_ptr(), format.len() as u32) == 0
            || GetDiskFreeSpaceExW(name.as_ptr(), &mut free, null_mut(), null_mut()) == 0
        {
            return Err(error().into());
        }
        GetDriveTypeW(name.as_ptr())
    };
    name.truncate(name.iter().position(|c| *c == 0).unwrap_or(0));
    name.iter_mut().for_each(|c| *c = if *c < 128 { (*c as u8).to_ascii_uppercase().into() } else { *c });
    // 2 is a removable drive and 3 a fixed one.
    Ok(Drive { name, local: [2, 3].contains(&kind), format: String::from_utf16_lossy(&format).trim_end_matches('\0').into(), free })
}

pub fn free(path: &Path) -> u64 {
    drive(path).map_or(0, |d| d.free)
}

/// How much is kept there. Images are counted with what is noted about them, because they have very many files.
pub fn used(root: &Path) -> u64 {
    let notes = std::fs::read_dir(root.join("layers")).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "json"));
    let layers: u64 = notes.filter_map(|p| serde_json::from_slice::<serde_json::Value>(&std::fs::read(p).ok()?).ok()?["size"].as_u64()).sum();
    layers + ["containers", "volumes"].iter().map(|d| folder_size(&root.join(d))).sum::<u64>() + crate::machine::disk_size(root)
}

/// Whether Cr8 can keep something in this folder.
pub fn fit(path: &Path) -> Res<()> {
    // Asking for a computer that is not there takes Windows half a minute, so these are refused by their name.
    let far = matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..)));
    if far {
        return Err(from_the_network(path));
    }
    fits(path, &drive(path)?)
}

fn from_the_network(path: &Path) -> crate::Error {
    format!("{} is on the network. Choose a folder on a drive of this PC", path.display()).into()
}

fn fits(path: &Path, d: &Drive) -> Res<()> {
    if !d.local {
        return Err(from_the_network(path));
    }
    if d.format != "NTFS" {
        return Err(format!("{} is on a drive with the format {}. Cr8 needs NTFS", path.display(), d.format).into());
    }
    Ok(())
}

fn inside(path: &Path, dir: &Path) -> bool {
    let parts = |p: &Path| p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect::<Vec<_>>();
    parts(path).starts_with(&parts(dir))
}

pub fn same(a: &Path, b: &Path) -> bool {
    inside(a, b) && inside(b, a)
}

/// Finds everything that would be in the way, before anything stops for a move.
pub fn can_move(from: &Path, to: &Path) -> Res<()> {
    if to.parent().is_none() {
        return Err(format!("{} is a whole drive. Choose a folder on it", to.display()).into());
    }
    if inside(to, from) || inside(from, to) {
        return Err(format!("{} and {} are inside each other. Choose another folder", from.display(), to.display()).into());
    }
    fit(to)?;
    match std::fs::symlink_metadata(to) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", to.display()).into()),
        Ok(m) if m.is_dir() && std::fs::read_dir(to)?.next().is_none() => {}
        Ok(_) => return Err(format!("{} is there already and not an empty folder. Choose another one", to.display()).into()),
    }
    if !from.exists() {
        return Err(format!("{} is missing, so there is nothing to move. Is its drive connected?", from.display()).into());
    }
    let (old, new) = (drive(from)?, drive(to)?);
    if old.name != new.name {
        let need = folder_size(from) + (1 << 30);
        if need > new.free {
            return Err(format!("{} has {} GB free, and this needs {} GB", to.display(), new.free >> 30, (need >> 30) + 1).into());
        }
    }
    Ok(())
}

const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 5 });

/// Moves everything. On the same drive that only changes a name. To another drive it is a copy, which gets its name when it is
/// complete. The original then stays, and this returns true. If it fails, everything is where it was.
pub fn move_data(from: &Path, to: &Path) -> Res<bool> {
    can_move(from, to)?;
    std::fs::create_dir_all(to.parent().ok_or("bad folder")?)?;
    let copies = drive(from)?.name != drive(to)?.name;
    let source = if copies { copy(from, to)? } else { from.to_owned() };
    let _ = std::fs::remove_dir(to); // only goes when it is empty
    let begin = Instant::now();
    // Windows refuses while a file in there is open, for example for a program that still reads a log.
    while let Err(e) = std::fs::rename(&source, to) {
        if begin.elapsed() > PATIENCE {
            if copies {
                discard(&source);
            }
            return Err(format!("nothing was moved: {}: {e}. Is something in there open?", from.display()).into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(copies)
}

/// Copies to a folder next to the new place that only the system and admins can open.
fn copy(from: &Path, to: &Path) -> Res<PathBuf> {
    let mut name = to.file_name().ok_or("bad folder")?.to_owned();
    name.push(".part");
    let part = to.with_file_name(name);
    if part.exists() {
        return Err(format!("{} is left from an earlier try. Delete it first", part.display()).into());
    }
    platform::protect_temp(&part)?;
    // The files of images have owners, rights and links that containers need, and only the rights of a backup program can read them all.
    let done = copy_tree(from, &part, &["/COPYALL", "/B"]);
    if let Err(e) = done {
        discard(&part);
        return Err(format!("nothing was moved: {e}").into());
    }
    Ok(part)
}

fn copy_tree(from: &Path, to: &Path, how: &[&str]) -> Res<()> {
    let mut c = Command::new(r"C:\Windows\System32\robocopy.exe");
    c.arg(from).arg(to).args(["/E", "/SL", "/SJ", "/DCOPY:DAT", "/R:2", "/W:1", "/NP", "/NFL", "/NDL", "/NJH", "/NJS"]).args(how).creation_flags(CREATE_NO_WINDOW);
    let out = c.output()?;
    // 1: files were copied, 2: there are others in the new place. Everything above means that something is missing.
    if !out.status.code().is_some_and(|c| (0..4).contains(&c)) {
        return Err(format!("the copy failed: {}", String::from_utf8_lossy(&out.stdout).trim()).into());
    }
    let (a, b) = (folder_size(from), folder_size(to));
    if a != b { Err(format!("the copy has {b} bytes in place of {a}").into()) } else { Ok(()) }
}

/// Deletes our own copy, never the original.
fn discard(part: &Path) {
    for l in std::fs::read_dir(part.join("layers")).into_iter().flatten().flatten().filter(|l| l.file_type().is_ok_and(|t| t.is_dir())) {
        let _ = crate::windows_engine::layer::remove_tree(&l.path());
    }
    let _ = std::fs::remove_dir_all(part);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("cr8-{name}-{}", std::process::id()));
        std::fs::create_dir_all(base.join(r"old\volumes\db\_data")).unwrap();
        std::fs::write(base.join(r"old\volumes\db\_data\file"), "data").unwrap();
        std::fs::write(base.join(r"old\images.json"), "[]").unwrap();
        base
    }

    #[test]
    fn moves_on_one_drive() {
        let base = sample("move");
        let (old, new) = (base.join("old"), base.join(r"deeper\new"));
        std::fs::create_dir_all(&new).unwrap(); // an empty one is fine
        assert!(!move_data(&old, &new).unwrap());
        assert!(!old.exists() && std::fs::read(new.join(r"volumes\db\_data\file")).unwrap() == b"data");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn refuses_what_cannot_work() {
        let base = sample("refuse");
        let old = base.join("old");
        std::fs::create_dir(base.join("full")).unwrap();
        std::fs::write(base.join(r"full\mine"), "").unwrap();
        let upper = PathBuf::from(old.to_str().unwrap().to_uppercase());
        for to in [old.join("in"), upper.join("in"), base.clone(), base.join("full"), base.join(r"full\mine"), r"C:\".into(), r"\\nowhere\share\x".into(), r"\\?\UNC\nowhere\share\x".into()] {
            assert!(move_data(&old, &to).is_err(), "{}", to.display());
        }
        assert!(same(&old, &upper) && !same(&old, &base));
        assert!(old.join("images.json").exists() && base.join(r"full\mine").exists());
        // Something open in there stops it, and nothing is lost.
        let open = std::fs::File::open(old.join("images.json")).unwrap();
        assert!(move_data(&old, &base.join("new")).is_err());
        drop(open);
        assert!(old.join("images.json").exists() && !base.join("new").exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn only_some_drives_fit() {
        let on = |local: bool, format: &str| fits(Path::new(r"D:\Cr8"), &Drive { name: vec![], local, format: format.into(), free: 0 });
        assert!(on(true, "NTFS").is_ok() && on(true, "exFAT").is_err() && on(false, "NTFS").is_err());
    }
}
