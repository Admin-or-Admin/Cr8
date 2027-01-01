//! Turns downloaded image layers into the folders Windows builds containers from, and makes writable layers on top.
//! The format is Microsoft's; github.com/microsoft/hcsshim (internal/wclayer) is the reference for it.
use super::registry::{base64_decode, hex};
use crate::Res;
use flate2::read::MultiGzDecoder;
use sha2::{Digest, Sha256};
use std::{
    sync::Mutex,
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::*},
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::{
    Wdk::{Foundation::OBJECT_ATTRIBUTES, Storage::FileSystem::*},
    Win32::{Foundation::*, Security::*, Storage::FileSystem::*, System::IO::IO_STATUS_BLOCK, System::SystemServices::*, System::Threading::*},
    core::{GUID, HRESULT, PCWSTR},
};

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

pub fn check(what: &str, hr: HRESULT) -> Res<()> {
    if hr >= 0 { Ok(()) } else { Err(format!("{what}: {}", io::Error::from_raw_os_error(hr)).into()) }
}

/// Writing layers needs the rights backup programs use; admins have them, but switched off.
pub fn enable_privileges() -> Res<()> {
    for name in ["SeBackupPrivilege", "SeRestorePrivilege", "SeSecurityPrivilege"] {
        // SAFETY: all pointers are to live locals; the token is closed below.
        unsafe {
            let mut token = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error().into());
            }
            let mut p: TOKEN_PRIVILEGES = std::mem::zeroed();
            p.PrivilegeCount = 1;
            p.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
            LookupPrivilegeValueW(null_mut(), wide(name).as_ptr(), &mut p.Privileges[0].Luid);
            AdjustTokenPrivileges(token, 0, &p, 0, null_mut(), null_mut());
            let e = GetLastError();
            CloseHandle(token);
            if e != ERROR_SUCCESS {
                return Err("the engine needs admin rights".into());
            }
        }
    }
    Ok(())
}

// ---- Safe access below one folder. An image is untrusted: its links must never lead a write outside of it. ----

struct Root(File);

impl Root {
    fn open(path: &Path) -> io::Result<Root> {
        Ok(Root(std::fs::OpenOptions::new().access_mode(FILE_LIST_DIRECTORY | FILE_TRAVERSE | SYNCHRONIZE).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)?))
    }

    /// Opens relative to the folder and refuses to go through any link on the way.
    fn file(&self, rel: &str, access: u32, how: NTCREATEFILE_CREATE_DISPOSITION, options: NTCREATEFILE_CREATE_OPTIONS) -> io::Result<File> {
        let mut name: Vec<u16> = rel.encode_utf16().collect();
        if name.len() > 32_000 {
            return Err(io::Error::other("path too long"));
        }
        let bytes = (name.len() * 2) as u16;
        let name = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: name.as_mut_ptr() };
        let attrs = OBJECT_ATTRIBUTES { Length: size_of::<OBJECT_ATTRIBUTES>() as u32, RootDirectory: self.0.as_raw_handle(), ObjectName: &name, Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE, SecurityDescriptor: null_mut(), SecurityQualityOfService: null_mut() };
        let (mut h, mut io_status) = (null_mut(), IO_STATUS_BLOCK::default());
        // SAFETY: every pointer is to a live local; on success we own the new handle.
        unsafe {
            let st = NtCreateFile(&mut h, access | SYNCHRONIZE, &attrs, &mut io_status, null_mut(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, how, options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT, null_mut(), 0);
            if st < 0 { Err(io::Error::from_raw_os_error(RtlNtStatusToDosError(st) as i32)) } else { Ok(File::from_raw_handle(h)) }
        }
    }

    fn mkdir(&self, rel: &str) -> io::Result<()> {
        match self.file(rel, FILE_LIST_DIRECTORY, FILE_CREATE, FILE_DIRECTORY_FILE) {
            Err(e) if e.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) => Ok(()),
            r => r.map(drop),
        }
    }

    fn remove(&self, rel: &str) -> io::Result<()> {
        match self.file(rel, DELETE, FILE_OPEN, FILE_DELETE_ON_CLOSE | FILE_OPEN_REPARSE_POINT) {
            Err(e) if [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND].contains(&(e.raw_os_error().unwrap_or(0) as u32)) => Ok(()),
            r => r.map(drop),
        }
    }

    fn link(&self, rel: &str, target_root: &Root, target: &str) -> io::Result<()> {
        let old = target_root.file(target, FILE_WRITE_ATTRIBUTES, FILE_OPEN, FILE_OPEN_REPARSE_POINT)?;
        let (dir, leaf) = rel.rsplit_once('\\').unwrap_or(("", rel));
        let parent = self.file(dir, FILE_LIST_DIRECTORY | FILE_TRAVERSE, FILE_OPEN, FILE_DIRECTORY_FILE)?;
        let leaf: Vec<u16> = leaf.encode_utf16().collect();
        // FILE_LINK_INFORMATION with room for the name, in u64s so it is aligned.
        let at = std::mem::offset_of!(FILE_LINK_INFORMATION, FileName);
        let mut buf = vec![0u64; (at + leaf.len() * 2).div_ceil(8) + 1];
        let mut io_status = IO_STATUS_BLOCK::default();
        // SAFETY: buf is large and aligned enough for the struct and the name that follows it.
        let st = unsafe {
            let info = buf.as_mut_ptr().cast::<FILE_LINK_INFORMATION>();
            (*info).RootDirectory = parent.as_raw_handle();
            (*info).FileNameLength = (leaf.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(leaf.as_ptr(), buf.as_mut_ptr().cast::<u8>().add(at).cast(), leaf.len());
            NtSetInformationFile(old.as_raw_handle(), &mut io_status, buf.as_ptr().cast(), (at + leaf.len() * 2) as u32, FileLinkInformation)
        };
        // SAFETY: plain conversion.
        if st < 0 { Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(st) } as i32)) } else { Ok(()) }
    }
}

/// Rejects names that could reach outside the layer, and returns them with backslashes.
fn clean(raw: &[u8]) -> Res<String> {
    let s = std::str::from_utf8(raw)?.trim_end_matches('/').trim_start_matches("./").replace('/', "\\");
    if s.is_empty() || s.contains('\0') || s.split('\\').any(|p| p.is_empty() || p == "." || p == "..") {
        return Err(format!("the image contains an unsafe file name: {s:?}").into());
    }
    Ok(s)
}

fn below(name: &str, dir: &str) -> bool {
    name.get(..dir.len()).is_some_and(|p| p.eq_ignore_ascii_case(dir)) && matches!(name.as_bytes().get(dir.len()), None | Some(b'\\'))
}

// ---- Windows backup streams, the format that carries permissions, attributes and links. ----

/// Restores a file from a backup stream.
struct Restore {
    file: File,
    security: i32,
    context: *mut std::ffi::c_void,
}
impl Write for Restore {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut n = 0;
        // SAFETY: the buffer is valid; context belongs to this file and is freed in drop.
        match unsafe { BackupWrite(self.file.as_raw_handle(), buf.as_ptr(), buf.len() as u32, &mut n, 0, self.security, &mut self.context) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(n as usize),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Drop for Restore {
    fn drop(&mut self) {
        // SAFETY: bAbort=1 only frees the context.
        unsafe { BackupWrite(self.file.as_raw_handle(), std::ptr::null(), 0, &mut 0, 1, self.security, &mut self.context) };
    }
}

fn stream_header(w: &mut impl Write, id: u32, size: u64, name: &str) -> io::Result<()> {
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    w.write_all(&id.to_le_bytes())?;
    w.write_all(&0u32.to_le_bytes())?;
    w.write_all(&size.to_le_bytes())?;
    w.write_all(&(name.len() as u32).to_le_bytes())?;
    w.write_all(&name)
}

fn reparse_data(target: &str, mount_point: bool) -> Vec<u8> {
    let drive = target.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && target.as_bytes().get(1) == Some(&b':');
    let (nt, relative) = if let Some(t) = target.strip_prefix(r"\\?\") {
        (format!(r"\??\{t}"), false)
    } else if let Some(t) = target.strip_prefix(r"\\") {
        (format!(r"\??\UNC\{t}"), false)
    } else if drive {
        (format!(r"\??\{target}"), false)
    } else {
        (target.to_owned(), true)
    };
    let bytes = |s: &str| -> Vec<u8> { s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect() };
    let (nt, shown) = (bytes(&nt), bytes(target));
    let size = 8 + nt.len() + shown.len() + if mount_point { 0 } else { 4 };
    let mut out = Vec::new();
    out.extend(if mount_point { 0xA000_0003u32 } else { 0xA000_000C }.to_le_bytes());
    for v in [size, 0, 0, nt.len() - 2, nt.len(), shown.len() - 2] {
        out.extend((v as u16).to_le_bytes());
    }
    if !mount_point {
        out.extend((relative as u32).to_le_bytes());
    }
    out.extend(nt);
    out.extend(shown);
    out
}

fn extended_attributes(pax: &HashMap<String, Vec<u8>>) -> Res<Vec<u8>> {
    let mut all = Vec::new();
    for (k, v) in pax {
        if let Some(name) = k.strip_prefix("MSWINDOWS.xattr.") {
            let value = base64_decode(std::str::from_utf8(v)?)?;
            let mut e = vec![0u8; 4];
            e.push(0);
            e.push(u8::try_from(name.len())?);
            e.extend(u16::try_from(value.len())?.to_le_bytes());
            e.extend(name.as_bytes());
            e.push(0);
            e.extend(value);
            all.push(e);
        }
    }
    let count = all.len();
    let mut out = Vec::new();
    for (i, mut e) in all.into_iter().enumerate() {
        if i + 1 < count {
            e.resize(e.len().next_multiple_of(4), 0);
            let next = (e.len() as u32).to_le_bytes();
            e[..4].copy_from_slice(&next);
        }
        out.extend(e);
    }
    Ok(out)
}

/// "1712345678.123456789" as a Windows file time.
fn file_time(s: &str) -> Option<i64> {
    let (secs, frac) = s.split_once('.').unwrap_or((s, ""));
    let digits: String = frac.chars().chain("0000000".chars()).take(7).collect();
    let part: i64 = digits.parse().ok()?;
    let secs: i64 = secs.parse().ok()?;
    secs.checked_add(11_644_473_600)?.checked_mul(10_000_000)?.checked_add(if s.starts_with('-') { -part } else { part })
}

fn set_info(f: &File, info: &FILE_BASIC_INFO) -> io::Result<()> {
    // SAFETY: info is a valid FILE_BASIC_INFO of the size we pass.
    match unsafe { SetFileInformationByHandle(f.as_raw_handle(), FileBasicInfo, (info as *const FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>() as u32) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Counts and hashes what passes through.
struct Counted<R>(R, Sha256);
impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.update(&buf[..n]);
        Ok(n)
    }
}

/// Unpacks a layer into `dest`, on top of `parents` (nearest first). Returns the size of its files.
/// `diff_id` is the checksum of the unpacked data from the image configuration.
pub fn import(blob: File, dest: &Path, parents: &[PathBuf], diff_id: &str, mut progress: impl FnMut(u64) -> bool) -> Res<u64> {
    std::fs::create_dir_all(dest)?;
    let base = parents.is_empty();
    // Layers after the first go through a temporary folder, which Windows then merges with the ones below.
    let staging = dest.with_extension("import");
    let work = if base { dest } else { &staging };
    std::fs::create_dir_all(work)?;
    let result = unpack(blob, dest, work, parents, diff_id, &mut progress);
    if !base {
        let _ = remove_tree(&staging);
    }
    result
}

fn unpack(mut blob: File, dest: &Path, work: &Path, parents: &[PathBuf], diff_id: &str, progress: &mut dyn FnMut(u64) -> bool) -> Res<u64> {
    let base = parents.is_empty();
    let root = Root::open(work)?;
    blob.rewind()?;
    let mut magic = [0; 2];
    blob.read_exact(&mut magic)?;
    blob.rewind()?;
    let total = blob.metadata()?.len();
    let position = blob.try_clone()?;
    let plain: Box<dyn Read> = if magic == [0x1f, 0x8b] { Box::new(MultiGzDecoder::new(BufReader::with_capacity(128 << 10, blob))) } else { Box::new(blob) };
    // Small enough to stay in the processor's cache, where the next step finds the data again.
    let mut archive = tar::Archive::new(BufReader::with_capacity(128 << 10, Counted(plain, Sha256::new())));

    let mut size = 0;
    let mut dirs: Vec<(String, FILE_BASIC_INFO)> = Vec::new();
    let (mut added, mut links, mut deleted, mut link_dirs) = (HashSet::new(), Vec::new(), Vec::new(), Vec::new());
    // The file being written, kept open because its extra data streams follow as separate entries.
    let mut open: Option<(String, Box<dyn Write>)> = None;
    for (count, entry) in archive.entries()?.enumerate() {
        let mut entry = entry?;
        if count % 64 == 0 && !progress((&position).stream_position()?.min(total)) {
            return Err("cancelled".into());
        }
        let raw = entry.path_bytes().into_owned();
        let kind = entry.header().entry_type();
        if let Some((name, out)) = &mut open
            && kind.is_file()
            && let Some(stream) = std::str::from_utf8(&raw)?.replace('/', "\\").strip_prefix(name.as_str()).filter(|s| s.starts_with(':'))
        {
            stream_header(out, BACKUP_ALTERNATE_DATA, entry.size(), &format!("{stream}:$DATA"))?;
            io::copy(&mut entry, out)?;
            continue;
        }
        if let Some((_, mut out)) = open.take() {
            out.flush()?;
        }
        let name = clean(&raw)?;
        if name.contains(':') {
            return Err(format!("the image contains an unsafe file name: {name:?}").into());
        }
        // The part only virtual machines need; Cr8 never uses one, so it saves the space.
        if below(&name, "UtilityVM") {
            continue;
        }
        let (dir, leaf) = name.rsplit_once('\\').unwrap_or(("", &name));
        if let Some(gone) = leaf.strip_prefix(".wh.") {
            if base || !below(&name, "Files") {
                return Err("the image deletes a file that cannot exist".into());
            }
            deleted.push(format!("{dir}\\{gone}"));
            continue;
        }
        if kind.is_hard_link() {
            let target = clean(&entry.link_name_bytes().ok_or("bad link")?)?;
            if !below(&name, "Files") || !below(&target, "Files") {
                return Err("the image contains an invalid hard link".into());
            }
            if base {
                root.link(&name, &root, &target).map_err(|e| format!("{name}: {e}"))?;
            } else {
                links.push((name.clone(), target));
                added.insert(name);
            }
            continue;
        }

        let mut pax = HashMap::new();
        for p in entry.pax_extensions()?.into_iter().flatten() {
            let p = p?;
            pax.insert(p.key()?.to_owned(), p.value_bytes().to_vec());
        }
        let text = |k: &str| pax.get(k).and_then(|v| std::str::from_utf8(v).ok());
        let modified = text("mtime").and_then(file_time).or_else(|| file_time(&entry.header().mtime().ok()?.to_string())).unwrap_or(0);
        let mut attributes = text("MSWINDOWS.fileattr").and_then(|v| v.parse().ok()).unwrap_or(if kind.is_dir() { FILE_ATTRIBUTE_DIRECTORY } else { 0 });
        // Set by the link data itself, never directly.
        attributes &= !FILE_ATTRIBUTE_REPARSE_POINT;
        let is_dir = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        let time = |k: &str| text(k).and_then(file_time).unwrap_or(modified);
        let info = FILE_BASIC_INFO { CreationTime: time("LIBARCHIVE.creationtime"), LastAccessTime: time("atime"), LastWriteTime: modified, ChangeTime: time("ctime"), FileAttributes: attributes };
        let symlink = kind.is_symlink();
        if is_dir && !symlink {
            dirs.push((name.clone(), info));
        }

        let everything = FILE_GENERIC_READ | FILE_GENERIC_WRITE | WRITE_DAC | WRITE_OWNER | ACCESS_SYSTEM_SECURITY;
        let failed = |e: io::Error| format!("{name}: {e}");
        let mut out: Box<dyn Write> = if base {
            // Only top folders may exist already.
            let how = if is_dir && !name.contains('\\') { FILE_OPEN_IF } else { FILE_CREATE };
            let file = root.file(&name, everything, how, if is_dir { FILE_DIRECTORY_FILE } else { 0 }).map_err(failed)?;
            set_info(&file, &info).map_err(failed)?;
            Box::new(BufWriter::with_capacity(64 << 10, Restore { file, security: 1, context: null_mut() }))
        } else {
            if is_dir && symlink {
                // Windows wants the folder to appear only after its description is complete.
                link_dirs.push(name.clone());
            } else if is_dir {
                root.mkdir(&name).map_err(failed)?;
            }
            let file = root.file(&if is_dir { format!("{name}.$wcidirs$") } else { name.clone() }, FILE_GENERIC_READ | FILE_GENERIC_WRITE, FILE_CREATE, 0).map_err(failed)?;
            set_info(&file, &FILE_BASIC_INFO { FileAttributes: 0, ..info }).map_err(failed)?;
            added.insert(name.clone());
            if below(&name, "Hives") && !is_dir {
                Box::new(BufWriter::with_capacity(64 << 10, Restore { file, security: 0, context: null_mut() }))
            } else {
                let mut w = BufWriter::with_capacity(64 << 10, file);
                w.write_all(&attributes.to_le_bytes())?;
                Box::new(w)
            }
        };
        if let Some(sd) = text("MSWINDOWS.rawsd") {
            let sd = base64_decode(sd)?;
            stream_header(&mut out, BACKUP_SECURITY_DATA, sd.len() as u64, "")?;
            out.write_all(&sd)?;
        }
        let ea = extended_attributes(&pax)?;
        if !ea.is_empty() {
            stream_header(&mut out, BACKUP_EA_DATA, ea.len() as u64, "")?;
            out.write_all(&ea)?;
        }
        if symlink {
            let target = String::from_utf8(entry.link_name_bytes().ok_or("bad link")?.into_owned())?.replace('/', "\\");
            let data = reparse_data(&target, pax.contains_key("MSWINDOWS.mountpoint"));
            stream_header(&mut out, BACKUP_REPARSE_DATA, data.len() as u64, "")?;
            out.write_all(&data)?;
        } else if kind.is_file() {
            stream_header(&mut out, BACKUP_DATA, entry.size(), "")?;
            size += io::copy(&mut entry, &mut out).map_err(failed)?;
        }
        open = Some((name, out));
    }
    if let Some((_, mut out)) = open.take() {
        out.flush()?;
    }
    let mut rest = archive.into_inner();
    io::copy(&mut rest, &mut io::sink())?;
    if format!("sha256:{}", hex(&rest.into_inner().1.finalize())) != diff_id {
        return Err("an unpacked layer does not match its checksum".into());
    }

    let finished = Root::open(dest)?;
    if !base {
        for d in link_dirs {
            root.mkdir(&d)?;
        }
        let d = Descriptors::new(parents)?;
        // SAFETY: strings are NUL-terminated, and the descriptors outlive the call.
        check("merging a layer failed", unsafe { ImportLayer(&driver(), wide(dest).as_ptr(), wide(work).as_ptr(), d.list.as_ptr(), d.list.len()) })?;
        for name in &deleted {
            finished.remove(name)?;
        }
        let below: Vec<Root> = parents.iter().map(|p| Root::open(p)).collect::<Result<_, _>>()?;
        for (name, target) in &links {
            let home = if added.contains(target) { Some(&finished) } else { below.iter().find(|r| r.file(target, FILE_READ_ATTRIBUTES, FILE_OPEN, FILE_OPEN_REPARSE_POINT).is_ok()) };
            finished.remove(name)?;
            finished.link(name, home.ok_or("a hard link points to a missing file")?, target)?;
        }
    }
    // Creating files changed the folder times, so they go last, inner folders first.
    for (name, info) in dirs.iter().rev() {
        if below(name, "Files") {
            let f = finished.file(name, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, FILE_OPEN, FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT).map_err(|e| format!("{name}: {e}"))?;
            set_info(&f, info)?;
        }
    }
    if base {
        // SAFETY: the string is NUL-terminated.
        check("preparing the base layer failed", unsafe { ProcessBaseImage(wide(dest).as_ptr()) })?;
    }
    Ok(size)
}

// ---- Windows' own layer functions. ----

#[repr(C)]
struct DriverInfo {
    flavour: i32,
    home: PCWSTR,
}

#[repr(C)]
struct Descriptor {
    id: GUID,
    flags: u32,
    path: PCWSTR,
}

struct Descriptors {
    list: Vec<Descriptor>,
    _paths: Vec<Vec<u16>>,
}
impl Descriptors {
    fn new(layers: &[PathBuf]) -> Res<Self> {
        let paths: Vec<_> = layers.iter().map(wide).collect();
        let list = layers.iter().zip(&paths).map(|(l, p)| Ok(Descriptor { id: layer_guid(l)?, flags: 0, path: p.as_ptr() })).collect::<Res<_>>()?;
        Ok(Descriptors { list, _paths: paths })
    }
}

#[link(name = "vmcompute", kind = "raw-dylib")]
unsafe extern "system" {
    fn NameToGuid(name: PCWSTR, guid: *mut GUID) -> HRESULT;
    fn ImportLayer(info: *const DriverInfo, id: PCWSTR, path: PCWSTR, layers: *const Descriptor, count: usize) -> HRESULT;
    fn ProcessBaseImage(path: PCWSTR) -> HRESULT;
    fn CreateSandboxLayer(info: *const DriverInfo, id: PCWSTR, parent: usize, layers: *const Descriptor, count: usize) -> HRESULT;
    fn ActivateLayer(info: *const DriverInfo, id: PCWSTR) -> HRESULT;
    fn PrepareLayer(info: *const DriverInfo, id: PCWSTR, layers: *const Descriptor, count: usize) -> HRESULT;
    fn GetLayerMountPath(info: *const DriverInfo, id: PCWSTR, len: *mut usize, buf: *mut u16) -> HRESULT;
    fn UnprepareLayer(info: *const DriverInfo, id: PCWSTR) -> HRESULT;
    fn DeactivateLayer(info: *const DriverInfo, id: PCWSTR) -> HRESULT;
    fn DestroyLayer(info: *const DriverInfo, id: PCWSTR) -> HRESULT;
}

fn driver() -> DriverInfo {
    static EMPTY: [u16; 1] = [0];
    DriverInfo { flavour: 1, home: EMPTY.as_ptr() }
}

fn layer_guid(path: &Path) -> Res<GUID> {
    let mut g = GUID::from_u128(0);
    // SAFETY: the name is NUL-terminated and g is a valid GUID.
    check("NameToGuid", unsafe { NameToGuid(wide(path.file_name().ok_or("bad layer path")?).as_ptr(), &mut g) })?;
    Ok(g)
}

pub fn layer_id(path: &Path) -> Res<String> {
    Ok(guid_text(&layer_guid(path)?))
}

pub fn guid_text(g: &GUID) -> String {
    let d = g.data4;
    format!("{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{}", g.data1, g.data2, g.data3, d[0], d[1], hex(&d[2..]))
}

/// Windows now and then breaks a new disk for good when several are made or opened at the same time, mostly the first ones after
/// it has started. Microsoft's own library (hcsshim) also lets only one pass.
static ONE: Mutex<()> = Mutex::new(());

/// Creates the writable layer of a container.
pub fn create_writable(dir: &Path, parents: &[PathBuf]) -> Res<()> {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let d = Descriptors::new(parents)?;
    // SAFETY: strings are NUL-terminated, and the descriptors outlive the call.
    check("creating the container's disk failed", unsafe { CreateSandboxLayer(&driver(), wide(dir).as_ptr(), 0, d.list.as_ptr(), d.list.len()) })
}

/// Makes the container's file system appear, and returns where.
pub fn mount(dir: &Path, parents: &[PathBuf]) -> Res<String> {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (d, id, info) = (Descriptors::new(parents)?, wide(dir), driver());
    // SAFETY: strings are NUL-terminated, the descriptors outlive the calls, and buf is as long as we say.
    unsafe {
        check("opening the container's disk failed", ActivateLayer(&info, id.as_ptr()))?;
        let mounted = check("combining the image layers failed", PrepareLayer(&info, id.as_ptr(), d.list.as_ptr(), d.list.len())).and_then(|()| {
            let (mut buf, mut len) = (vec![0u16; 512], 512usize);
            check("finding the container's disk failed", GetLayerMountPath(&info, id.as_ptr(), &mut len, buf.as_mut_ptr()))?;
            Ok(String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(0)]))
        });
        if mounted.is_err() {
            unmount(dir);
        }
        mounted
    }
}

/// Marks our lines in a hosts file, so that everything else in it stays.
const OURS: &str = "\t# Cr8";

fn with_names(old: &str, names: &str) -> String {
    let others = old.lines().filter(|l| !l.ends_with(OURS)).map(|l| format!("{l}\r\n"));
    others.chain(names.lines().map(|l| format!("{l}{OURS}\r\n"))).collect()
}

/// Puts the names of other containers in the hosts file of a mounted disk. The container may run and could have
/// put a link there, so this goes through `Root` too.
pub fn write_names(volume: &str, names: &str) -> Res<()> {
    let root = Root::open(Path::new(&format!("{}\\", volume.trim_end_matches('\\'))))?;
    let mut f = root.file(r"Windows\System32\drivers\etc\hosts", FILE_GENERIC_READ | FILE_GENERIC_WRITE, FILE_OPEN_IF, FILE_NON_DIRECTORY_FILE)?;
    let mut old = Vec::new();
    (&f).take(1 << 20).read_to_end(&mut old)?;
    let old = String::from_utf8_lossy(&old);
    let new = with_names(&old, names);
    if new != old {
        f.rewind()?;
        f.write_all(new.as_bytes())?;
        f.set_len(new.len() as u64)?;
    }
    Ok(())
}

/// A folder in a volume, and the path to list it by. Containers could have put links there, and none is followed.
pub fn folder_inside(dir: &Path, parts: &[String]) -> Res<(File, PathBuf)> {
    let f = Root::open(dir)?.file(&parts.join("\\"), FILE_LIST_DIRECTORY, FILE_OPEN, FILE_DIRECTORY_FILE).map_err(|e| format!("{}: {e}", parts.join("/")))?;
    Ok((f, parts.iter().fold(dir.to_owned(), |p, name| p.join(name))))
}

pub fn file_inside(dir: &Path, parts: &[String]) -> Res<File> {
    Ok(Root::open(dir)?.file(&parts.join("\\"), FILE_GENERIC_READ, FILE_OPEN, FILE_NON_DIRECTORY_FILE).map_err(|e| format!("{}: {e}", parts.join("/")))?)
}

pub fn disk_size(dir: &Path) -> u64 {
    std::fs::metadata(dir.join("sandbox.vhdx")).map_or(0, |m| m.len())
}

pub fn unmount(dir: &Path) {
    let (id, info) = (wide(dir), driver());
    // SAFETY: strings are NUL-terminated. Both calls fail harmlessly if the layer is not mounted.
    unsafe {
        UnprepareLayer(&info, id.as_ptr());
        DeactivateLayer(&info, id.as_ptr());
    }
}

/// Deletes a layer folder. Its files belong to the system account, so a normal delete is refused.
pub fn remove_tree(dir: &Path) -> Res<()> {
    if !dir.exists() {
        return Ok(());
    }
    // SAFETY: the string is NUL-terminated.
    check("deleting a layer failed", unsafe { DestroyLayer(&driver(), wide(dir).as_ptr()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_names() {
        assert_eq!(clean(b"Files/Windows/").unwrap(), r"Files\Windows");
        for bad in ["", "/etc", "a/../b", "..", "a//b", r"a\..\b", "./.."] {
            assert!(clean(bad.as_bytes()).is_err(), "{bad}");
        }
        assert!(below(r"files\a", "Files") && below("Files", "Files") && !below("Files2", "Files"));
    }

    #[test]
    fn times() {
        assert_eq!(file_time("0"), Some(116_444_736_000_000_000));
        assert_eq!(file_time("1.5"), Some(116_444_736_015_000_000));
        assert_eq!(file_time("1.123456789"), Some(116_444_736_011_234_567));
        assert_eq!(file_time("x"), None);
    }

    #[test]
    fn names_replace_only_ours() {
        let one = with_names("# mine\r\n1.2.3.4 a\r\n", "172.24.0.2\tweb\n");
        assert_eq!(one, "# mine\r\n1.2.3.4 a\r\n172.24.0.2\tweb\t# Cr8\r\n");
        assert_eq!(with_names(&one, ""), "# mine\r\n1.2.3.4 a\r\n");
    }

    /// A link inside an image must not let a later file land outside the layer.
    #[test]
    fn links_are_not_followed() {
        let base = std::env::temp_dir().join(format!("cr8-layer-{}", std::process::id()));
        let (layer, outside) = (base.join("layer"), base.join("outside"));
        std::fs::create_dir_all(&layer).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(layer.join("door")).arg(&outside).output().unwrap();
        assert!(made.status.success());
        let root = Root::open(&layer).unwrap();
        root.mkdir("dir").unwrap();
        root.file(r"dir\ok", FILE_GENERIC_WRITE, FILE_CREATE, 0).unwrap();
        root.link(r"dir\ok2", &root, r"dir\ok").unwrap();
        assert!(layer.join(r"dir\ok2").exists());
        assert!(root.file(r"door\evil", FILE_GENERIC_WRITE, FILE_CREATE, 0).is_err());
        assert!(root.link(r"door\evil", &root, r"dir\ok").is_err());
        assert!(!outside.join("evil").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
