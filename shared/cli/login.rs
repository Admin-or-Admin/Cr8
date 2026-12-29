//! Signing in to registries. On a Mac passwords go to the Keychain; elsewhere to a file only this user can read.
//! Logins that Docker saved in its own file still count, but no program of Docker's is asked for them.
use super::{args, terminal::{self, Terminal}, *};
use crate::{Res, http::*};
use hyper::Method;
use serde_json::{Value, json};
use std::{io::{Read, Write}, path::PathBuf, process::Stdio};

const HUB: &str = "docker.io";
/// How the hub is called in Docker's own file and in builds.
const HUB_ADDRESS: &str = "https://index.docker.io/v1/";

fn file() -> Res<PathBuf> {
    Ok(std::env::home_dir().ok_or("this user has no home folder")?.join(".cr8").join("logins.json"))
}

pub fn read(path: &std::path::Path) -> Value {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Into a file that only this user can read.
pub fn save(path: &std::path::Path, v: &Value) -> Res<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    // Beside it and then renamed, so that a crash leaves the old one.
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options.open(&tmp)?;
    f.write_all(&serde_json::to_vec_pretty(v)?)?;
    drop(f);
    Ok(std::fs::rename(tmp, path)?)
}

/// "https://ghcr.io/v2/" as "ghcr.io".
fn host(s: &str) -> String {
    let s = s.trim_start_matches("https://").trim_start_matches("http://");
    let s = s.split('/').next().unwrap_or("");
    if s.is_empty() || s == "index.docker.io" || s == "registry-1.docker.io" { HUB.into() } else { s.into() }
}

/// Where an image comes from.
fn host_of(image: &str) -> String {
    match image.split_once('/') {
        Some((h, _)) if h.contains(['.', ':']) || h == "localhost" => host(h),
        _ => HUB.into(),
    }
}

fn address(host: &str) -> &str {
    if host == HUB { HUB_ADDRESS } else { host }
}

/// Runs a small program with something on its input. None: it failed, or is not there.
pub fn ask(program: &str, args: &[&str], input: &str) -> Option<String> {
    let mut c = std::process::Command::new(program).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    c.stdin.take()?.write_all(input.as_bytes()).ok()?;
    let out = c.wait_with_output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

const KEYCHAIN: &str = "/usr/bin/security";

/// The password is not on the command line, where every program could read it.
pub fn keep_secret(host: &str, user: &str, password: &str) -> Res<()> {
    let quoted = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let hex: String = base64_encode(password.as_bytes()).bytes().map(|b| format!("{b:02x}")).collect();
    ask(KEYCHAIN, &["-i"], &format!("add-generic-password -U -s {} -a {} -X {hex}\n", quoted(&format!("Cr8 {host}")), quoted(user))).ok_or("the Keychain did not take the password")?;
    if secret(host, user).as_deref() == Some(password) { Ok(()) } else { Err("the Keychain did not take the password".into()) }
}

pub fn secret(host: &str, user: &str) -> Option<String> {
    let saved = ask(KEYCHAIN, &["find-generic-password", "-s", &format!("Cr8 {host}"), "-a", user, "-w"], "")?;
    String::from_utf8(base64_decode(&saved).ok()?).ok()
}

pub fn forget_secret(host: &str, user: &str) {
    ask(KEYCHAIN, &["delete-generic-password", "-s", &format!("Cr8 {host}"), "-a", user], "");
}

fn login_of(host: &str, user: &str, password: &str) -> Value {
    json!({ "username": user, "password": password, "serveraddress": address(host) })
}

/// Who is signed in at a registry.
async fn find(host: &str) -> Option<Value> {
    if let Ok(f) = file() {
        let own = read(&f);
        if let Some(user) = own[host]["username"].as_str() {
            let password = match own[host]["password"].as_str() {
                Some(p) => p.to_owned(),
                None => secret(host, user)?,
            };
            return Some(login_of(host, user, &password));
        }
    }
    let folder = std::env::var_os("DOCKER_CONFIG").map(PathBuf::from).or_else(|| Some(std::env::home_dir()?.join(".docker")))?;
    let theirs = read(&folder.join("config.json"));
    // Cloud registries hand out passwords for a few hours, with a program of theirs that the user set up.
    if let Some(helper) = theirs["credHelpers"][host].as_str().filter(|h| !["desktop", "osxkeychain", "wincred", "secretservice", "pass"].contains(h) && h.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))) {
        let v: Value = serde_json::from_str(&ask(&format!("docker-credential-{helper}"), &["get"], host)?).ok()?;
        return Some(login_of(host, v["Username"].as_str()?, v["Secret"].as_str()?));
    }
    let (_, entry) = theirs["auths"].as_object()?.iter().find(|a| self::host(a.0) == host)?;
    let both = String::from_utf8(base64_decode(entry["auth"].as_str()?).ok()?).ok()?;
    let (user, password) = both.split_once(':')?;
    Some(login_of(host, user, password))
}

/// What a request about this image has to say about who asks.
pub async fn header(image: &str) -> Option<(&'static str, String)> {
    let login = find(&host_of(image)).await?;
    Some(("X-Registry-Auth", base64_encode(login.to_string().as_bytes())))
}

/// Every login, for builds, which may need images from anywhere.
pub async fn all() -> Value {
    let mut hosts: Vec<String> = file().map(|f| read(&f)).unwrap_or_default().as_object().into_iter().flatten().map(|l| l.0.clone()).collect();
    if let Some(folder) = std::env::var_os("DOCKER_CONFIG").map(PathBuf::from).or_else(|| Some(std::env::home_dir()?.join(".docker"))) {
        let theirs = read(&folder.join("config.json"));
        for list in ["auths", "credHelpers"] {
            hosts.extend(theirs[list].as_object().into_iter().flatten().map(|l| host(l.0)));
        }
    }
    hosts.sort();
    hosts.dedup();
    let mut out = json!({});
    for h in hosts {
        if let Some(l) = find(&h).await {
            out[address(&h)] = l;
        }
    }
    out
}

pub async fn login(args: &[String]) -> Res<u8> {
    let a = args::read("login", args, &["u,username=", "p,password=", ",password-stdin"], true)?;
    no_more(&a, 1)?;
    let host = host(a.rest.first().map_or("", String::as_str));
    let line = |question: &str| -> Res<String> {
        eprint!("{question}");
        let mut s = String::new();
        std::io::stdin().read_line(&mut s)?;
        Ok(s.trim_end_matches(['\r', '\n']).to_owned())
    };
    let user = match a.get("username") {
        Some(u) => u.to_owned(),
        None if a.on("password-stdin") => return Err("--password-stdin needs a user name: -u NAME".into()),
        None => line(&format!("User name at {host}: "))?,
    };
    let password = if a.on("password-stdin") {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s.trim_end_matches(['\r', '\n']).to_owned()
    } else if let Some(p) = a.get("password") {
        eprintln!("A password on the command line can be seen by others. --password-stdin is safer.");
        p.to_owned()
    } else {
        let hidden = Terminal::silent();
        let p = line("Password or access token: ")?;
        drop(hidden);
        eprintln!();
        p
    };
    if user.is_empty() || password.is_empty() {
        return Err("a user name and a password are needed".into());
    }
    call(Method::POST, "/auth", full(login_of(&host, &user, &password).to_string())).await?;
    let mut own = read(&file()?);
    if !own.is_object() {
        own = json!({});
    }
    own[&host] = if cfg!(target_os = "macos") {
        keep_secret(&host, &user, &password)?;
        json!({ "username": user })
    } else {
        json!({ "username": user, "password": password })
    };
    save(&file()?, &own)?;
    terminal::say("Login Succeeded");
    Ok(0)
}

pub async fn logout(args: &[String]) -> Res<u8> {
    let a = args::read("logout", args, &[], true)?;
    no_more(&a, 1)?;
    let host = host(a.rest.first().map_or("", String::as_str));
    let mut own = read(&file()?);
    let Some(gone) = own.as_object_mut().and_then(|o| o.remove(&host)) else {
        return Err(format!("you are not signed in at {host} with cr8").into());
    };
    if cfg!(target_os = "macos") {
        forget_secret(&host, &text(&gone["username"]));
    }
    save(&file()?, &own)?;
    terminal::say(&format!("Signed out of {host}"));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        for (image, wanted) in [("nginx", HUB), ("me/app:1", HUB), ("ghcr.io/me/app", "ghcr.io"), ("localhost:5000/a", "localhost:5000"), ("docker.io/library/x", HUB), ("index.docker.io/x", HUB)] {
            assert_eq!(host_of(image), wanted, "{image}");
        }
        assert_eq!((host("https://index.docker.io/v1/"), host(""), host("https://ghcr.io")), (HUB.into(), HUB.into(), "ghcr.io".into()));
    }
}
