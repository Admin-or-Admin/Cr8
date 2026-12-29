//! `cr8 build`: packs the folder without what .dockerignore names, sends it to the engine and shows what it does.
use super::{args, containers::{need_bytes, pairs}, images, login, progress, secrets, terminal::say, *};
use crate::{Res, http::*};
use hyper::{Method, Response, body::{Bytes, Incoming}};
use serde_json::{Value, json};
use std::{io::{self, Read, Write}, path::{Path, PathBuf}};

/// What a build needs. Compose fills this in too.
#[derive(Default)]
pub struct Build {
    /// A folder, or "-" for an archive or a Dockerfile from the input.
    pub context: String,
    /// Relative to where the user is, "-" for the input. Empty: Dockerfile in the folder.
    pub file: String,
    /// The Dockerfile itself, when compose has it.
    pub inline: Option<String>,
    pub tags: Vec<String>,
    pub args: Value,
    pub labels: Value,
    pub target: String,
    pub network: String,
    pub platform: String,
    pub hosts: Vec<String>,
    pub memory: i64,
    pub shm: i64,
    pub fresh: bool,
    pub pull: bool,
    pub secrets: Vec<String>,
    pub ssh: Vec<String>,
    /// Not empty: the engine drops what the last build with this name left behind and this one does not use.
    pub slot: String,
}

pub async fn build(args: &[String]) -> Res<u8> {
    let a = args::read(
        "build",
        args,
        &[
            "t,tag=", "f,file=", ",target=", ",build-arg=", ",label=", ",no-cache", ",pull", "q,quiet", ",network=", ",platform=", ",add-host=", ",secret=", ",ssh=", ",iidfile=", "m,memory=", ",shm-size=", ",push", ",load", ",rm", ",force-rm",
            ",progress=", ",cache-from=", ",cache-to=", ",provenance=", ",sbom=", ",builder=", ",compress", ",squash", "o,output=", ",ulimit=", ",build-context=",
        ],
        true,
    )?;
    let [context] = &a.rest[..] else { return Err("which folder? For this one: cr8 build -t NAME .".into()) };
    for o in ["output", "build-context", "squash", "ulimit"] {
        if a.get(o).is_some() {
            return Err(format!("cr8 build does not support --{o}").into());
        }
    }
    let build_args: Vec<String> = a.all("build-arg").into_iter().filter_map(super::containers::from_here).collect();
    let memory = a.get("memory").map(|m| need_bytes("--memory", m)).transpose()?.unwrap_or(0);
    let shm = a.get("shm-size").map(|m| need_bytes("--shm-size", m)).transpose()?.unwrap_or(0);
    let b = Build { context: context.clone(), file: a.text("file"), inline: None, tags: a.all("tag"), args: pairs(&build_args), labels: pairs(&a.all("label")), target: a.text("target"), network: a.text("network"), platform: a.get("platform").map(str::to_owned).unwrap_or_else(default_platform), hosts: a.all("add-host"), memory, shm, fresh: a.on("no-cache"), pull: a.on("pull"), secrets: a.all("secret"), ssh: a.all("ssh"), slot: String::new() };
    let quiet = a.on("quiet");
    let mut kept = String::new();
    let id = match go(b, |s| if quiet { kept += s } else { super::terminal::show(1, s.as_bytes()) }).await {
        Err(e) => {
            eprint!("{kept}");
            return Err(e);
        }
        Ok(id) => id,
    };
    if quiet {
        say(&id);
    }
    if let Some(f) = a.get("iidfile") {
        std::fs::write(f, &id)?;
    }
    if a.on("push") {
        for t in a.all("tag") {
            images::push(&[t]).await?;
        }
    }
    Ok(0)
}

/// Builds, and returns the id of the image. `out` gets what the engine says.
pub async fn go(b: Build, mut out: impl FnMut(&str)) -> Res<String> {
    let (mut dockerfile, mut given) = ("Dockerfile".to_owned(), b.inline.clone());
    let mut raw = None;
    let folder = PathBuf::from(&b.context);
    if b.context.contains("://") || b.context.starts_with("git@") {
        return Err("cr8 builds folders. Clone the repository first, then build its folder".into());
    }
    if b.context == "-" {
        let mut all = vec![];
        io::stdin().lock().read_to_end(&mut all)?;
        // An archive says so 257 bytes in, or is packed; anything else is a Dockerfile.
        let archive = all.get(257..262) == Some(b"ustar") || all.starts_with(&[0x1f, 0x8b]) || all.starts_with(b"BZh") || all.starts_with(&[0xfd, b'7', b'z']) || all.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]);
        if archive {
            raw = Some(all);
            if !b.file.is_empty() {
                dockerfile = b.file.clone();
            }
        } else {
            given = Some(String::from_utf8(all).map_err(|_| "the input is neither an archive nor a Dockerfile")?);
        }
    } else if !folder.is_dir() {
        return Err(format!("{} is not a folder", b.context).into());
    } else if b.file == "-" {
        let mut all = String::new();
        io::stdin().lock().read_to_string(&mut all)?;
        given = Some(all);
    }
    let mut ignore = Rules::default();
    if raw.is_none() && given.is_none() {
        let path = if b.file.is_empty() { folder.join("Dockerfile") } else { PathBuf::from(&b.file) };
        let real = path.canonicalize().map_err(|_| format!("there is no {}", path.display()))?;
        ignore = Rules::of(&folder, &path)?;
        match real.strip_prefix(folder.canonicalize()?) {
            Ok(inside) if !ignore.skips(&slashes(inside)) => dockerfile = slashes(inside),
            // The engine needs it, but the image must not get it.
            _ => given = Some(std::fs::read_to_string(&real).map_err(|e| format!("{}: {e}", path.display()))?),
        }
    } else if raw.is_none() && b.context != "-" {
        ignore = Rules::read(&folder.join(".dockerignore"))?.unwrap_or_default();
    }
    if given.is_some() {
        dockerfile = ".cr8-dockerfile".into();
    }
    let mut query = format!("dockerfile={}&target={}&networkmode={}&platform={}&nocache={}&pull={}&rm=1&forcerm=1&memory={}&shmsize={}&slot={}", enc(&dockerfile), enc(&b.target), enc(&b.network), enc(&b.platform), b.fresh as u8, b.pull as u8, b.memory, b.shm, enc(&b.slot));
    query += &format!("&buildargs={}&labels={}&extrahosts={}", enc(&object(&b.args)), enc(&object(&b.labels)), enc(&b.hosts.iter().map(|h| if h.contains('=') { h.replacen('=', ":", 1) } else { h.clone() }).collect::<Vec<_>>().join(",")));
    for t in &b.tags {
        query += &format!("&t={}", enc(t));
    }
    let mut headers = vec![("X-Registry-Config", base64_encode(login::all().await.to_string().as_bytes())), ("Content-Type", "application/x-tar".to_owned())];
    if let Some(token) = secrets::hand_over(&b.secrets, &b.ssh).await? {
        headers.push(("X-Cr8-Build", token));
    }
    let context = b.context.clone();
    let body = match raw {
        Some(all) => full(all),
        None => upload(move |out| {
            let mut tar = archive(out);
            if context != "-" {
                add(&mut tar, Path::new(&context), Path::new(""), false, &|p, enter| if enter { ignore.enters(&slashes(p)) } else { !ignore.skips(&slashes(p)) })?;
            }
            if let Some(text) = &given {
                let mut h = tar::Header::new_gnu();
                h.set_size(text.len() as u64);
                h.set_mode(0o644);
                h.set_uid(0);
                h.set_gid(0);
                h.set_mtime(0);
                tar.append_data(&mut h, &dockerfile, text.as_bytes())?;
            }
            tar.into_inner().map(drop)
        }),
    };
    let res = call_with(Method::POST, &format!("/build?{query}"), body, &headers).await?;
    let (mut id, mut layers) = (String::new(), progress::Layers::new());
    progress::lines(res, |v| {
        progress::problem(&v)?;
        if let Some(s) = v["stream"].as_str() {
            out(s);
            if let Some(i) = s.strip_prefix("Successfully built ") {
                id = if id.is_empty() { i.trim().into() } else { std::mem::take(&mut id) };
            }
        }
        if let Some(i) = v["aux"]["ID"].as_str() {
            id = i.into();
        }
        layers.show(&v);
        Ok(())
    })
    .await?;
    Ok(id)
}

fn object(v: &Value) -> String {
    if v.is_null() { json!({}).to_string() } else { v.to_string() }
}

pub fn slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', if cfg!(windows) { "/" } else { "\\" })
}

// ---- .dockerignore ----

#[derive(Default, Clone, PartialEq)]
pub struct Rules(Vec<(bool, Vec<String>)>);

impl Rules {
    /// Those for a folder that is built with this Dockerfile, which may have its own.
    pub fn of(folder: &Path, dockerfile: &Path) -> Res<Rules> {
        let own = dockerfile.with_file_name(format!("{}.dockerignore", dockerfile.file_name().unwrap_or_default().to_string_lossy()));
        Ok(Rules::read(&own)?.map_or_else(|| Rules::read(&folder.join(".dockerignore")), |i| Ok(Some(i)))?.unwrap_or_default())
    }

    fn read(file: &Path) -> Res<Option<Rules>> {
        match std::fs::read_to_string(file) {
            Ok(s) => Ok(Some(Rules::parse(&s))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", file.display()).into()),
        }
    }

    pub fn parse(s: &str) -> Rules {
        let rules = s.trim_start_matches('\u{feff}').lines().filter(|l| !l.starts_with('#')).map(str::trim).filter(|l| !l.is_empty() && *l != "!");
        Rules(rules.map(|l| {
            let (back, l) = l.strip_prefix('!').map_or((false, l), |l| (true, l.trim_start()));
            let mut parts: Vec<String> = vec![];
            for p in l.replace('\\', if cfg!(windows) { "/" } else { "\\" }).split('/') {
                match p {
                    "" | "." => {}
                    ".." => drop(parts.pop()),
                    p => parts.push(p.into()),
                }
            }
            (back, parts)
        }).filter(|r| !r.1.is_empty()).collect())
    }

    /// Whether a file stays out. The last rule that fits it, or a folder above it, decides.
    pub fn skips(&self, path: &str) -> bool {
        let path: Vec<&str> = path.split('/').collect();
        let mut out = false;
        for (back, rule) in &self.0 {
            if out == *back && (1..=path.len()).any(|n| fits(rule, &path[..n])) {
                out = !back;
            }
        }
        out
    }

    /// Whether anything in a folder may be wanted.
    pub fn enters(&self, path: &str) -> bool {
        !self.skips(path) || self.0.iter().any(|r| r.0)
    }
}

fn fits(rule: &[String], path: &[&str]) -> bool {
    match (rule.first().map(String::as_str), path) {
        (None, p) => p.is_empty(),
        (Some("**"), p) => (0..=p.len()).any(|n| fits(&rule[1..], &p[n..])) && !p.is_empty(),
        (Some(r), [p, more @ ..]) => {
            // A ** inside a name is the same as one *.
            let (r, p): (Vec<char>, Vec<char>) = (r.replace("**", "*").chars().collect(), p.chars().collect());
            name_fits(&r, &p) && fits(&rule[1..], more)
        }
        _ => false,
    }
}

fn name_fits(rule: &[char], name: &[char]) -> bool {
    match (rule, name) {
        ([], []) => true,
        (['*', r @ ..], n) => (0..=n.len()).any(|i| name_fits(r, &n[i..])),
        (['?', r @ ..], [_, n @ ..]) => name_fits(r, n),
        (['[', r @ ..], [c, n @ ..]) if r.contains(&']') => {
            let end = r.iter().position(|x| *x == ']').unwrap();
            let (not, set) = if r[..end].first() == Some(&'^') { (true, &r[1..end]) } else { (false, &r[..end]) };
            let mut hit = false;
            let mut i = 0;
            while i < set.len() {
                if set.get(i + 1) == Some(&'-') && i + 2 < set.len() {
                    hit |= (set[i]..=set[i + 2]).contains(c);
                    i += 3;
                } else {
                    hit |= set[i] == *c;
                    i += 1;
                }
            }
            hit != not && name_fits(&r[end + 1..], n)
        }
        (['\\', x, r @ ..], [c, n @ ..]) => x == c && name_fits(r, n),
        ([x, r @ ..], [c, n @ ..]) => x == c && name_fits(r, n),
        _ => false,
    }
}

// ---- archives ----

pub fn archive<W: Write>(out: W) -> tar::Builder<W> {
    let mut t = tar::Builder::new(out);
    t.follow_symlinks(false);
    t
}

/// Adds a file, or a folder with everything in it, under a name; "" puts what is in it at the top.
/// `wanted(path, false)`: whether this goes in. `wanted(path, true)`: whether anything below it may.
pub fn add<W: Write>(tar: &mut tar::Builder<W>, from: &Path, name: &Path, owners: bool, wanted: &dyn Fn(&Path, bool) -> bool) -> io::Result<()> {
    // The one that was named may be a link to the folder that was meant.
    let info = if name.as_os_str().is_empty() { from.metadata()? } else { from.symlink_metadata()? };
    put(tar, from, name, &info, owners, wanted)
}

fn put<W: Write>(tar: &mut tar::Builder<W>, from: &Path, name: &Path, info: &std::fs::Metadata, owners: bool, wanted: &dyn Fn(&Path, bool) -> bool) -> io::Result<()> {
    let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", from.display()));
    let top = name.as_os_str().is_empty();
    if !top && wanted(name, false) {
        let mut h = tar::Header::new_gnu();
        h.set_metadata(info);
        if !owners {
            h.set_uid(0);
            h.set_gid(0);
        }
        if cfg!(windows) {
            h.set_mode(0o755); // Windows does not know what may run
        }
        if info.is_symlink() {
            h.set_size(0);
            tar.append_link(&mut h, name, std::fs::read_link(from).map_err(named)?)?;
        } else if info.is_dir() {
            h.set_size(0);
            tar.append_data(&mut h, name, io::empty())?;
        } else if info.is_file() {
            // A file that grows meanwhile, like a log, must not break the archive.
            let size = info.len();
            let file = std::fs::File::open(from).map_err(named)?;
            h.set_size(size);
            tar.append_data(&mut h, name, file.take(size).chain(io::repeat(0)).take(size)).map_err(named)?;
        }
    }
    if info.is_dir() && (top || wanted(name, true)) {
        let mut all = std::fs::read_dir(from).map_err(named)?.collect::<io::Result<Vec<_>>>()?;
        all.sort_by_key(std::fs::DirEntry::file_name);
        for e in all {
            put(tar, &e.path(), &name.join(e.file_name()), &e.path().symlink_metadata()?, owners, wanted)?;
        }
    }
    Ok(())
}

/// A body that is written while it is sent.
pub fn upload(write: impl FnOnce(&mut Upload) -> io::Result<()> + Send + 'static) -> Body {
    let (tx, body) = http_body_util::channel::Channel::<Bytes, crate::Error>::new(8);
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let mut out = Upload { tx, have: Vec::with_capacity(PIECE), runtime };
        if let Err(e) = write(&mut out).and_then(|()| out.flush()) {
            out.tx.abort(e.into());
        }
    });
    http_body_util::BodyExt::boxed_unsync(body)
}

const PIECE: usize = 256 << 10;

pub struct Upload {
    tx: http_body_util::channel::Sender<Bytes, crate::Error>,
    have: Vec<u8>,
    runtime: tokio::runtime::Handle,
}

impl Write for Upload {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.have.extend_from_slice(data);
        if self.have.len() >= PIECE {
            self.flush()?;
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.have.is_empty() {
            return Ok(());
        }
        let data = std::mem::replace(&mut self.have, Vec::with_capacity(PIECE)).into();
        self.runtime.block_on(self.tx.send_data(data)).map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}

/// An answer that can be read like a file, from a thread of its own.
pub struct Reader {
    rx: tokio::sync::mpsc::Receiver<io::Result<Bytes>>,
    have: Bytes,
}

impl Reader {
    pub fn new(res: Response<Incoming>) -> Reader {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let mut body = res.into_body();
        tokio::spawn(async move {
            while let Some(f) = http_body_util::BodyExt::frame(&mut body).await {
                let piece = match f.map(hyper::body::Frame::into_data) {
                    Ok(Ok(d)) => Ok(d),
                    Ok(Err(_)) => continue,
                    Err(e) => Err(io::Error::other(e)),
                };
                if tx.send(piece).await.is_err() {
                    return;
                }
            }
        });
        Reader { rx, have: Bytes::new() }
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.have.is_empty() {
            match self.rx.blocking_recv() {
                Some(d) => self.have = d?,
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.have.len());
        buf[..n].copy_from_slice(&self.have.split_to(n));
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_files() {
        let i = Rules::parse("# no\n**/*.log\n/node_modules\nbuild/\n!build/keep.txt\ndocs/*.m[dk]\n*.tmp\n**/cache\n");
        for (path, skipped) in [
            ("a.log", true), ("x/y/a.log", true), ("a.logs", false), ("node_modules", true), ("node_modules/a/b", true), ("x/node_modules", false),
            ("build/a", true), ("build/keep.txt", false), ("docs/a.md", true), ("docs/a.mx", false), ("docs/x/a.md", false), ("a.tmp", true), ("x/a.tmp", false), ("x/y/cache/z", true), ("cache", true),
        ] {
            assert_eq!(i.skips(path), skipped, "{path}");
        }
        assert!(i.enters("build") && !Rules::parse("a").enters("a"));
        assert!(Rules::parse("*\n!src").skips("x") && !Rules::parse("*\n!src").skips("src/a"));
    }

    #[test]
    fn folders_become_archives() {
        let dir = std::env::temp_dir().join(format!("cr8-tar-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/f"), "hi").unwrap();
        std::fs::write(dir.join("no.log"), "").unwrap();
        let mut t = archive(vec![]);
        add(&mut t, &dir, Path::new(""), false, &|p, _| p != Path::new("no.log")).unwrap();
        let all = t.into_inner().unwrap();
        let names: Vec<_> = tar::Archive::new(&all[..]).entries().unwrap().map(|e| e.unwrap().path().unwrap().to_string_lossy().trim_end_matches('/').to_owned()).collect();
        assert_eq!(names, ["a", "a/b", "a/b/f"]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
