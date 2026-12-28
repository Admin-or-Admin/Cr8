//! Talks to image registries over HTTPS. `web` is the system's own HTTP client, proxies and certificates included.
use super::web::{self, Answer, Line};
use crate::{Res, http::enc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{self, Read, Seek, Write},
    sync::Mutex,
    time::{Duration, Instant},
};

const ACCEPT: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

fn split(url: &str) -> Res<(bool, &str, u16, &str)> {
    let (secure, rest) = match url.strip_prefix("https://") {
        Some(r) => (true, r),
        None => (false, url.strip_prefix("http://").ok_or("bad address")?),
    };
    let (host, path) = rest.find('/').map_or((rest, "/"), |i| rest.split_at(i));
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) => (n, p.parse()?),
        None => (host, if secure { 443 } else { 80 }),
    };
    if !secure && !local(name) {
        return Err(format!("{name} does not use HTTPS").into());
    }
    Ok((secure, name, port, path))
}

fn local(host: &str) -> bool {
    host == "localhost" || host.starts_with("127.") // the registries Docker also accepts without HTTPS
}

/// Reads a small answer; the limit keeps a bad server from filling the memory.
fn text(answer: Answer) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    answer.take(16 << 20).read_to_end(&mut out)?;
    Ok(out)
}

fn get(line: &Line, url: &str, auth: &str) -> Res<Answer> {
    get_from(line, url, auth, 0)
}

/// GET, following redirects, from a byte position on. Credentials are only ever sent to the first host.
fn get_from(line: &Line, url: &str, auth: &str, from: u64) -> Res<Answer> {
    let (mut url, mut auth) = (url.to_owned(), auth);
    for _ in 0..8 {
        let (secure, host, port, path) = split(&url)?;
        let mut head = format!("Accept: {ACCEPT}\r\n");
        if !auth.is_empty() {
            head += &format!("Authorization: {auth}\r\n");
        }
        if from > 0 {
            head += &format!("Range: bytes={from}-\r\n");
        }
        let answer = web::get(line, secure, host, port, path, &head)?;
        if !(301..=308).contains(&answer.status) {
            return Ok(answer);
        }
        let next = answer.header("Location").ok_or("redirect without an address")?;
        let next = if next.starts_with('/') { format!("{}://{host}:{port}{next}", if secure { "https" } else { "http" }) } else { next };
        if split(&next)?.1 != host {
            auth = "";
        }
        url = next;
    }
    Err("too many redirects".into())
}

/// An image name as people write it: nginx, user/app:1.2, mcr.microsoft.com/windows/nanoserver@sha256:...
#[derive(Clone, Debug, PartialEq)]
pub struct Ref {
    pub host: String,
    pub repo: String,
    /// A tag, or a digest starting with sha256:
    pub tag: String,
}

impl Ref {
    pub fn parse(s: &str) -> Res<Ref> {
        let bad = || format!("invalid reference format: {s:?}");
        let (name, tag) = if let Some((n, d)) = s.split_once('@') {
            let hex = d.strip_prefix("sha256:").ok_or_else(bad)?;
            if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(bad().into());
            }
            (n.rsplit_once(':').filter(|(_, t)| !t.contains('/')).map_or(n, |(n, _)| n), d)
        } else {
            s.rsplit_once(':').filter(|(_, t)| !t.contains('/')).unwrap_or((s, "latest"))
        };
        let (host, repo) = match name.split_once('/') {
            Some((h, r)) if h.contains(['.', ':']) || h == "localhost" => (h, r.to_owned()),
            Some(_) => ("docker.io", name.to_owned()),
            None => ("docker.io", format!("library/{name}")),
        };
        let host = if host == "index.docker.io" { "docker.io" } else { host };
        let repo = if host == "docker.io" && !repo.contains('/') { format!("library/{repo}") } else { repo };
        let part = |p: &str| !p.is_empty() && p != "." && p != ".." && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b));
        let tag_ok = tag.starts_with("sha256:") || !tag.is_empty() && tag.len() <= 128 && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        if !repo.split('/').all(part) || !tag_ok || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b)) {
            return Err(bad().into());
        }
        Ok(Ref { host: host.into(), repo, tag: tag.into() })
    }

    /// The short name the docker CLI shows.
    pub fn name(&self) -> String {
        match (self.host.as_str(), self.repo.strip_prefix("library/")) {
            ("docker.io", Some(short)) => short.into(),
            ("docker.io", None) => self.repo.clone(),
            _ => format!("{}/{}", self.host, self.repo),
        }
    }

    pub fn full(&self) -> String {
        format!("{}{}{}", self.name(), if self.tag.starts_with("sha256:") { "@" } else { ":" }, self.tag)
    }
}

#[derive(Clone)]
pub struct Registry {
    base: String,
    image: Ref,
    auth: String,
    /// "user:password" in base64, or empty.
    login: String,
    /// What to ask permission for: pull, or pull,push.
    access: &'static str,
    line: Line,
}

/// Permissions that still hold, so that asking for the same image again saves two questions.
static PASSES: Mutex<Vec<(String, String, Instant)>> = Mutex::new(Vec::new());

impl Registry {
    pub fn new(image: &Ref, login: String) -> Self {
        let host = if image.host == "docker.io" { "registry-1.docker.io" } else { &image.host };
        let scheme = if local(host.split(':').next().unwrap_or("")) { "http" } else { "https" };
        let mut r = Registry { base: format!("{scheme}://{host}/v2/{}", image.repo), image: image.clone(), auth: String::new(), login, access: "pull", line: Line::default() };
        let mut passes = PASSES.lock().unwrap();
        passes.retain(|p| p.2 > Instant::now());
        r.auth = passes.iter().find(|p| p.0 == r.pass()).map(|p| p.1.clone()).unwrap_or_default();
        r
    }

    /// Who may do what where.
    fn pass(&self) -> String {
        format!("{} {} {}", self.base, self.access, hex(&Sha256::digest(&self.login)))
    }

    fn get(&mut self, path: &str, from: u64) -> Res<Answer> {
        let url = format!("{}/{path}", self.base);
        let mut answer = get_from(&self.line, &url, &self.auth, from)?;
        if answer.status == 401 {
            self.auth = self.sign_in(&answer.header("WWW-Authenticate").unwrap_or_default())?;
            answer = get_from(&self.line, &url, &self.auth, from)?;
        }
        match answer.status {
            200 | 206 => Ok(answer),
            401 | 403 | 404 => Err(format!("pull access denied for {}, repository or tag does not exist or may require 'docker login'", self.image.full()).into()),
            429 => Err(format!("{} says you have reached its download limit. Sign in with 'bd login' or try again later", self.image.host).into()),
            code => Err(format!("{} answered with error {code}", self.image.host).into()),
        }
    }

    /// Follows the registry's own instructions: WWW-Authenticate: Bearer realm="...",service="..."
    fn sign_in(&self, challenge: &str) -> Res<String> {
        let basic = if self.login.is_empty() { String::new() } else { format!("Basic {}", self.login) };
        let Some(rest) = challenge.strip_prefix("Bearer ") else { return Ok(basic) };
        let fields: HashMap<&str, &str> = rest.split("\",").filter_map(|kv| kv.trim().split_once("=\"")).map(|(k, v)| (k, v.trim_end_matches('"'))).collect();
        let realm = fields.get("realm").ok_or("the registry did not say where to sign in")?;
        let mut url = format!("{realm}?service={}", enc(fields.get("service").unwrap_or(&"")));
        if !self.image.repo.is_empty() {
            url += &format!("&scope={}", enc(&format!("repository:{}:{}", self.image.repo, self.access)));
        }
        let answer = get(&self.line, &url, &basic)?;
        if answer.status != 200 {
            return Err(format!("signing in to {} failed (error {})", self.image.host, answer.status).into());
        }
        let v: Value = serde_json::from_slice(&text(answer)?)?;
        let token = v["token"].as_str().or(v["access_token"].as_str()).ok_or("the registry sent no access token")?;
        let auth = format!("Bearer {token}");
        // A minute is what the rules promise at least. Half of it is left for whatever is being downloaded.
        let good = Duration::from_secs(v["expires_in"].as_u64().unwrap_or(60).min(3600) / 2);
        PASSES.lock().unwrap().push((self.pass(), auth.clone(), Instant::now() + good));
        Ok(auth)
    }

    /// Used by `bd login`.
    pub fn check_login(host: &str, login: String) -> Res<()> {
        let host = host.trim_start_matches("https://").split('/').next().unwrap_or("");
        let host = if host.is_empty() || host.ends_with("docker.io") { "registry-1.docker.io" } else { host };
        let scheme = if local(host.split(':').next().unwrap_or("")) { "http" } else { "https" };
        let image = Ref { host: host.into(), repo: String::new(), tag: String::new() };
        let reg = Registry { base: String::new(), image, auth: String::new(), login, access: "pull", line: Line::default() };
        let url = format!("{scheme}://{host}/v2/");
        let first = get(&reg.line, &url, "")?;
        if first.status == 200 {
            return Ok(());
        }
        let auth = reg.sign_in(&first.header("WWW-Authenticate").unwrap_or_default())?;
        match get(&reg.line, &url, &auth)?.status {
            200 => Ok(()),
            _ => Err("unauthorized: incorrect username or password".into()),
        }
    }

    /// Fetches a manifest and returns it with its digest.
    pub fn manifest(&mut self, reference: &str) -> Res<(Value, String)> {
        let raw = text(self.get(&format!("manifests/{reference}"), 0)?)?;
        let digest = format!("sha256:{}", hex(&Sha256::digest(&raw)));
        if reference.starts_with("sha256:") && reference != digest {
            return Err("the manifest does not match its checksum".into());
        }
        Ok((serde_json::from_slice(&raw)?, digest))
    }

    pub fn config(&mut self, digest: &str) -> Res<Value> {
        let raw = text(self.get(&format!("blobs/{digest}"), 0)?)?;
        if format!("sha256:{}", hex(&Sha256::digest(&raw))) != digest {
            return Err("the image configuration does not match its checksum".into());
        }
        Ok(serde_json::from_slice(&raw)?)
    }

    /// Downloads a layer to a file and checks it. `progress` gets the bytes so far and returns false to give up.
    pub fn layer(&mut self, layer: &Value, out: &mut std::fs::File, mut progress: impl FnMut(u64) -> bool) -> Res<()> {
        let digest = layer["digest"].as_str().ok_or("bad layer")?;
        let size = layer["size"].as_u64().ok_or("bad layer")?;
        let (mut hash, mut buf, mut done, mut failures) = (Sha256::new(), vec![0; 256 << 10], 0, 0);
        // A dropped connection carries on where it stopped.
        while done < size {
            let before = done;
            let piece = (|| -> Res<bool> {
                let mut answer = match layer["urls"][0].as_str() {
                    Some(url) => get_from(&self.line, url, "", done).and_then(|a| if matches!(a.status, 200 | 206) { Ok(a) } else { Err(format!("error {}", a.status).into()) })?,
                    None => self.get(&format!("blobs/{digest}"), done)?,
                };
                if done > 0 && answer.status == 200 {
                    // This server cannot resume, so start over.
                    (hash, done) = (Sha256::new(), 0);
                    out.set_len(0)?;
                    out.rewind()?;
                }
                loop {
                    let n = answer.read(&mut buf)?;
                    if n == 0 {
                        return Ok(true);
                    }
                    hash.update(&buf[..n]);
                    out.write_all(&buf[..n])?;
                    done += n as u64;
                    if done > size {
                        return Err("a layer is larger than announced".into());
                    }
                    if !progress(done) {
                        return Ok(false);
                    }
                }
            })();
            match piece {
                Ok(true) => {}
                Ok(false) => return Err("cancelled".into()),
                Err(e) if done > size || failures == 4 && done < before + (1 << 20) => return Err(e),
                Err(e) => eprintln!("download of {digest} interrupted at {done} bytes: {e}"),
            }
            if done < size {
                // Only attempts that got nowhere count, so a bad connection is slow but still arrives.
                failures = if done >= before + (1 << 20) { 1 } else { failures + 1 };
                if failures > 4 || !progress(done) {
                    return Err("the download keeps getting interrupted".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(300 << failures));
            }
        }
        if format!("sha256:{}", hex(&hash.finalize())) != digest {
            return Err("a layer does not match its checksum; the download was damaged".into());
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Registry {
    fn send(&mut self, method: &str, url: &str, kind: &str, body: Option<&std::path::Path>) -> Res<Answer> {
        for signed_in in [false, true] {
            let (secure, host, port, path) = split(url)?;
            // An upload may be sent to a storage server, which must not see the registry's password.
            let ours = split(&self.base)?.1 == host;
            let auth = if ours && !self.auth.is_empty() { format!("Authorization: {}\r\n", self.auth) } else { String::new() };
            let answer = web::send(&self.line, method, secure, host, port, path, &format!("Content-Type: {kind}\r\n{auth}"), body)?;
            match answer.status {
                401 if !signed_in => {
                    self.access = "pull,push";
                    self.auth = self.sign_in(&answer.header("WWW-Authenticate").unwrap_or_default())?;
                }
                401 | 403 => break,
                _ => return Ok(answer),
            }
        }
        Err(format!("{} does not let you push to {}. Sign in with 'bd login' first", self.image.host, self.image.repo).into())
    }

    /// Sends a file unless the registry has it. Returns its digest, its size, and whether it was new.
    pub fn upload(&mut self, file: &std::path::Path) -> Res<(String, u64, bool)> {
        let (mut hash, mut from) = (Sha256::new(), std::fs::File::open(file)?);
        let size = io::copy(&mut from, &mut HashInto(&mut hash))?;
        let digest = format!("sha256:{}", hex(&hash.finalize()));
        let (base, kind) = (self.base.clone(), "application/octet-stream");
        if self.send("HEAD", &format!("{base}/blobs/{digest}"), kind, None)?.status == 200 {
            return Ok((digest, size, false));
        }
        let start = self.send("POST", &format!("{base}/blobs/uploads/"), kind, None)?;
        let to = start.header("Location").filter(|_| start.status == 202).ok_or_else(|| format!("{} did not accept the upload (error {})", self.image.host, start.status))?;
        let to = if to.starts_with('/') { format!("{}{to}", &base[..base.find("/v2/").unwrap_or(0)]) } else { to };
        let end = self.send("PUT", &format!("{to}{}digest={}", if to.contains('?') { '&' } else { '?' }, enc(&digest)), kind, Some(file))?;
        if end.status != 201 {
            return Err(format!("{} did not accept a layer (error {})", self.image.host, end.status).into());
        }
        Ok((digest, size, true))
    }

    pub fn publish(&mut self, tag: &str, manifest: &std::path::Path) -> Res<()> {
        let url = format!("{}/manifests/{tag}", self.base);
        match self.send("PUT", &url, "application/vnd.oci.image.manifest.v1+json", Some(manifest))?.status {
            201 | 200 => Ok(()),
            code => Err(format!("{} did not accept the image (error {code})", self.image.host).into()),
        }
    }
}

#[cfg(target_os = "linux")]
struct HashInto<'a>(&'a mut Sha256);
#[cfg(target_os = "linux")]
impl Write for HashInto<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.update(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Both the normal and the URL-safe alphabet, with or without padding.
pub fn base64_decode(s: &str) -> Res<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(s.len() * 3 / 4), 0u32, 0);
    for b in s.trim_end().trim_end_matches('=').bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err("bad base64".into()),
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

pub fn base64_encode(b: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_names() {
        let show = |s: &str| Ref::parse(s).map(|r| format!("{} {} {} | {}", r.host, r.repo, r.tag, r.full())).unwrap_or("bad".into());
        assert_eq!(show("hello-world"), "docker.io library/hello-world latest | hello-world:latest");
        assert_eq!(show("me/app:1.2"), "docker.io me/app 1.2 | me/app:1.2");
        assert_eq!(show("docker.io/nats"), "docker.io library/nats latest | nats:latest");
        assert_eq!(show("localhost:5000/a/b"), "localhost:5000 a/b latest | localhost:5000/a/b:latest");
        assert_eq!(show("mcr.microsoft.com/windows/nanoserver:ltsc2025"), "mcr.microsoft.com windows/nanoserver ltsc2025 | mcr.microsoft.com/windows/nanoserver:ltsc2025");
        let digest = format!("a@sha256:{}", "0".repeat(64));
        assert_eq!(Ref::parse(&digest).unwrap().full(), digest);
        for bad in ["", "A", "a/../b", "a:", "a@sha256:12", "a b", "a//b", "x/y?z"] {
            assert_eq!(show(bad), "bad", "{bad}");
        }
    }

    #[test]
    fn base64_both_ways() {
        for s in ["", "a", "ab", "abc", "\u{1}ÿ\0z"] {
            assert_eq!(base64_decode(&base64_encode(s.as_bytes())).unwrap(), s.as_bytes());
        }
        assert_eq!(base64_encode(b"hi"), "aGk=");
        assert!(base64_decode("a b").is_err());
    }

    /// Needs the internet: cargo test -- --ignored
    #[test]
    #[ignore]
    fn docker_hub() {
        let name = Ref::parse("hello-world").unwrap();
        let mut reg = Registry::new(&name, String::new());
        let (index, _) = reg.manifest(&name.tag).unwrap();
        let digest = super::super::choose(index["manifests"].as_array().unwrap(), #[cfg(windows)] 26100, #[cfg(not(windows))] "amd64").unwrap();
        let manifest = reg.manifest(&digest).unwrap().0;
        assert_eq!(reg.config(manifest["config"]["digest"].as_str().unwrap()).unwrap()["os"], super::super::OS);
        let small = manifest["layers"].as_array().unwrap().last().unwrap();
        let path = std::env::temp_dir().join(format!("bd-hub-{}", std::process::id()));
        reg.layer(small, &mut std::fs::File::create(&path).unwrap(), |_| true).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), small["size"].as_u64().unwrap());
        std::fs::remove_file(path).unwrap();
        assert!(Registry::new(&Ref::parse("bd-no/such-image").unwrap(), String::new()).manifest("latest").unwrap_err().to_string().contains("pull access denied"));
    }
}
