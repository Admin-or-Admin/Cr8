//! Talks to image registries over HTTPS, using Windows' own HTTP stack (proxies and certificates included).
use crate::{Res, http::enc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::c_void,
    io::{self, Read, Seek, Write},
    ptr::{null, null_mut},
};
use windows_sys::Win32::Networking::WinHttp::*;

const ACCEPT: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct Handle(*mut c_void);
// SAFETY: WinHTTP handles may be used from any thread; each one is only used by its owner.
unsafe impl Send for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from WinHTTP and is closed once.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}
fn handle(h: *mut c_void) -> io::Result<Handle> {
    if h.is_null() { Err(net_error()) } else { Ok(Handle(h)) }
}

fn net_error() -> io::Error {
    let e = io::Error::last_os_error();
    let text = match e.raw_os_error().unwrap_or(0) as u32 {
        ERROR_WINHTTP_NAME_NOT_RESOLVED => "the server name was not found; is this computer online?",
        ERROR_WINHTTP_CANNOT_CONNECT => "could not connect to the server",
        ERROR_WINHTTP_TIMEOUT => "the server took too long to answer",
        ERROR_WINHTTP_CONNECTION_ERROR => "the connection was interrupted",
        ERROR_WINHTTP_SECURE_FAILURE => "the secure connection failed (a bad certificate, or a damaged transfer)",
        _ => return e,
    };
    io::Error::other(text)
}

pub struct Answer {
    request: Handle,
    _keep: (Handle, Handle),
    pub status: u32,
}

impl Answer {
    fn header(&self, name: &str) -> Option<String> {
        let (mut buf, name) = (vec![0u16; 16384], wide(name));
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: buffer and length match; the name is NUL-terminated.
        let ok = unsafe { WinHttpQueryHeaders(self.request.0, WINHTTP_QUERY_CUSTOM, name.as_ptr(), buf.as_mut_ptr().cast(), &mut bytes, null_mut()) };
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..bytes as usize / 2]))
    }

    /// Reads a small answer; the limit keeps a bad server from filling the memory.
    fn text(self) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        self.take(16 << 20).read_to_end(&mut out)?;
        Ok(out)
    }
}

impl Read for Answer {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        // SAFETY: the buffer is valid for the length we pass.
        match unsafe { WinHttpReadData(self.request.0, buf.as_mut_ptr().cast(), buf.len().min(1 << 20) as u32, &mut n) } {
            0 => Err(net_error()),
            _ => Ok(n as usize),
        }
    }
}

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

fn get(url: &str, auth: &str) -> Res<Answer> {
    get_from(url, auth, 0)
}

/// GET, following redirects, from a byte position on. Credentials are only ever sent to the first host.
fn get_from(url: &str, auth: &str, from: u64) -> Res<Answer> {
    let (mut url, mut auth) = (url.to_owned(), auth);
    for _ in 0..8 {
        let (secure, host, port, path) = split(&url)?;
        let agent = wide(concat!("BetterDocker/", env!("CARGO_PKG_VERSION")));
        // SAFETY: every string is NUL-terminated and outlives its call; option values are valid u32s.
        let answer = unsafe {
            let session = handle(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
            WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
            let connection = handle(WinHttpConnect(session.0, wide(host).as_ptr(), port, 0))?;
            let request = handle(WinHttpOpenRequest(connection.0, wide("GET").as_ptr(), wide(path).as_ptr(), null(), null(), null(), if secure { WINHTTP_FLAG_SECURE } else { 0 }))?;
            let no_redirect = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, (&raw const no_redirect).cast(), 4);
            let mut head = format!("Accept: {ACCEPT}\r\n");
            if !auth.is_empty() {
                head += &format!("Authorization: {auth}\r\n");
            }
            if from > 0 {
                head += &format!("Range: bytes={from}-\r\n");
            }
            if WinHttpSendRequest(request.0, wide(&head).as_ptr(), u32::MAX, null(), 0, 0, 0) == 0 || WinHttpReceiveResponse(request.0, null_mut()) == 0 {
                return Err(format!("{host}: {}", net_error()).into());
            }
            let (mut status, mut len) = (0u32, 4u32);
            WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), (&raw mut status).cast(), &mut len, null_mut());
            Answer { request, _keep: (connection, session), status }
        };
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
}

impl Registry {
    pub fn new(image: &Ref, login: String) -> Self {
        let host = if image.host == "docker.io" { "registry-1.docker.io" } else { &image.host };
        let scheme = if local(host.split(':').next().unwrap_or("")) { "http" } else { "https" };
        Registry { base: format!("{scheme}://{host}/v2/{}", image.repo), image: image.clone(), auth: String::new(), login }
    }

    fn get(&mut self, path: &str, from: u64) -> Res<Answer> {
        let url = format!("{}/{path}", self.base);
        let mut answer = get_from(&url, &self.auth, from)?;
        if answer.status == 401 {
            self.auth = self.sign_in(&answer.header("WWW-Authenticate").unwrap_or_default())?;
            answer = get_from(&url, &self.auth, from)?;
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
            url += &format!("&scope={}", enc(&format!("repository:{}:pull", self.image.repo)));
        }
        let answer = get(&url, &basic)?;
        if answer.status != 200 {
            return Err(format!("signing in to {} failed (error {})", self.image.host, answer.status).into());
        }
        let v: Value = serde_json::from_slice(&answer.text()?)?;
        let token = v["token"].as_str().or(v["access_token"].as_str()).ok_or("the registry sent no access token")?;
        Ok(format!("Bearer {token}"))
    }

    /// Used by `bd login`.
    pub fn check_login(host: &str, login: String) -> Res<()> {
        let host = host.trim_start_matches("https://").split('/').next().unwrap_or("");
        let host = if host.is_empty() || host.ends_with("docker.io") { "registry-1.docker.io" } else { host };
        let scheme = if local(host.split(':').next().unwrap_or("")) { "http" } else { "https" };
        let image = Ref { host: host.into(), repo: String::new(), tag: String::new() };
        let reg = Registry { base: String::new(), image, auth: String::new(), login };
        let url = format!("{scheme}://{host}/v2/");
        let first = get(&url, "")?;
        if first.status == 200 {
            return Ok(());
        }
        let auth = reg.sign_in(&first.header("WWW-Authenticate").unwrap_or_default())?;
        match get(&url, &auth)?.status {
            200 => Ok(()),
            _ => Err("unauthorized: incorrect username or password".into()),
        }
    }

    /// Fetches a manifest and returns it with its digest.
    pub fn manifest(&mut self, reference: &str) -> Res<(Value, String)> {
        let raw = self.get(&format!("manifests/{reference}"), 0)?.text()?;
        let digest = format!("sha256:{}", hex(&Sha256::digest(&raw)));
        if reference.starts_with("sha256:") && reference != digest {
            return Err("the manifest does not match its checksum".into());
        }
        Ok((serde_json::from_slice(&raw)?, digest))
    }

    pub fn config(&mut self, digest: &str) -> Res<Value> {
        let raw = self.get(&format!("blobs/{digest}"), 0)?.text()?;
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
                    Some(url) => get_from(url, "", done).and_then(|a| if matches!(a.status, 200 | 206) { Ok(a) } else { Err(format!("error {}", a.status).into()) })?,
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
        let digest = super::super::choose(index["manifests"].as_array().unwrap(), 26100).unwrap();
        let manifest = reg.manifest(&digest).unwrap().0;
        assert_eq!(reg.config(manifest["config"]["digest"].as_str().unwrap()).unwrap()["os"], "windows");
        let small = manifest["layers"].as_array().unwrap().last().unwrap();
        let path = std::env::temp_dir().join(format!("bd-hub-{}", std::process::id()));
        reg.layer(small, &mut std::fs::File::create(&path).unwrap(), |_| true).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), small["size"].as_u64().unwrap());
        std::fs::remove_file(path).unwrap();
        assert!(Registry::new(&Ref::parse("bd-no/such-image").unwrap(), String::new()).manifest("latest").unwrap_err().to_string().contains("pull access denied"));
    }
}
