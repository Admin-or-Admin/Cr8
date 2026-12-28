//! The commands people type most, answered without starting Docker's own client.
use crate::{Res, http::*, platform};
use hyper::{Method, header};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{IsTerminal, Write},
    process::exit,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Runs a command here if every part of it is known. None: Docker's client has to do it.
pub async fn own(args: &[String]) -> Option<Res<u8>> {
    let args = if args[0] == "container" { &args[1..] } else { args };
    let (name, rest) = args.split_first()?;
    if !["ps", "ls", "list", "run", "exec"].contains(&name.as_str()) || own_settings() {
        return None;
    }
    match name.as_str() {
        "run" => run(Run::read(rest)?).await,
        "exec" => Some(exec(Exec::read(rest)?).await),
        _ => ps(rest).await.map(|r| r.map(|()| 0)),
    }
}

/// Whether someone set up Docker's client in a way only it understands.
fn own_settings() -> bool {
    let folder = std::env::var_os("DOCKER_CONFIG").map(Into::into).or_else(|| Some(std::env::home_dir()?.join(".docker")));
    let file = folder.and_then(|f: std::path::PathBuf| std::fs::read(f.join("config.json")).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or_default();
    ["proxies", "detachKeys", "psFormat", "HttpHeaders"].iter().any(|k| !file[k].is_null()) || std::env::var_os("DOCKER_DEFAULT_PLATFORM").is_some() || std::env::var_os("DOCKER_CUSTOM_HEADERS").is_some()
}

/// Reads options up to the first other word. `flags` need no value, `values` do. Returns None for anything unknown.
fn options<'a>(args: &'a [String], flags: &[(&str, &'static str)], values: &[(&str, &'static str)]) -> Option<(Vec<(&'static str, String)>, &'a [String])> {
    let (mut out, mut i) = (vec![], 0);
    let find = |list: &[(&str, &'static str)], short: &str, long: &str| list.iter().find(|(s, l)| !short.is_empty() && *s == short || *l == long).map(|(_, l)| *l);
    while let Some(a) = args.get(i).filter(|a| a.len() > 1 && a.starts_with('-')) {
        i += 1;
        if a == "--" {
            break;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v.to_owned())));
            if let Some(n) = find(flags, "", name) {
                if value.as_deref().unwrap_or("true") != "true" {
                    return None;
                }
                out.push((n, String::new()));
            } else {
                let n = find(values, "", name)?;
                out.push((n, value.or_else(|| args.get({ i += 1; i - 1 }).cloned())?));
            }
            continue;
        }
        // -it, -p80:80, -p 80:80
        let mut rest = &a[1..];
        while let Some(c) = rest.chars().next() {
            let short = &rest[..c.len_utf8()];
            rest = &rest[c.len_utf8()..];
            if let Some(n) = find(flags, short, "") {
                out.push((n, String::new()));
                continue;
            }
            let n = find(values, short, "")?;
            let value = if rest.is_empty() { args.get({ i += 1; i - 1 }).cloned()? } else { rest.trim_start_matches('=').to_owned() };
            out.push((n, value));
            break;
        }
    }
    Some((out, args.get(i..)?))
}

// ---- ps ----

async fn ps(args: &[String]) -> Option<Res<()>> {
    let (options, rest) = options(args, &[("a", "all"), ("q", "quiet"), ("", "no-trunc")], &[])?;
    if !rest.is_empty() {
        return None;
    }
    let on = |n: &str| options.iter().any(|o| o.0 == n);
    let list = match get(if on("all") { "/containers/json?all=1" } else { "/containers/json" }).await {
        Ok(l) => l,
        Err(e) => return Some(Err(e)),
    };
    let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
    let id = |c: &Value| if on("no-trunc") { text(&c["Id"]) } else { text(&c["Id"]).chars().take(12).collect() };
    let list = list.as_array().cloned().unwrap_or_default();
    let mut rows = vec![["CONTAINER ID", "IMAGE", "COMMAND", "CREATED", "STATUS", "PORTS", "NAMES"].map(String::from)];
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    for c in &list {
        let mut command = text(&c["Command"]);
        if !on("no-trunc") && command.chars().count() > 20 {
            command = command.chars().take(19).chain(['…']).collect();
        }
        let names = c["Names"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|n| n.trim_start_matches('/')).collect::<Vec<_>>().join(",");
        rows.push([id(c), text(&c["Image"]), format!("\"{command}\""), format!("{} ago", crate::http::ago(now - c["Created"].as_i64().unwrap_or(now))), text(&c["Status"]), ports(&c["Ports"]), names]);
    }
    let mut out = String::new();
    if on("quiet") {
        list.iter().for_each(|c| out += &format!("{}\n", id(c)));
    } else {
        let wide: Vec<usize> = (0..7).map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0).max(7) + 3).collect();
        for r in &rows {
            for (i, cell) in r.iter().enumerate() {
                out += cell;
                if i < 6 {
                    out += &" ".repeat(wide[i] - cell.chars().count());
                }
            }
            out.push('\n');
        }
    }
    show(1, out.as_bytes());
    Some(Ok(()))
}

fn ports(list: &Value) -> String {
    let mut all: Vec<_> = list.as_array().into_iter().flatten().map(|p| (p["PrivatePort"].as_u64().unwrap_or(0), p["Type"].as_str().unwrap_or(""), p["IP"].as_str().unwrap_or(""), p["PublicPort"].as_u64().unwrap_or(0))).collect();
    all.sort();
    all.dedup();
    all.iter().map(|(inside, kind, ip, here)| if *here == 0 { format!("{inside}/{kind}") } else { format!("{}:{here}->{inside}/{kind}", if ip.contains(':') { format!("[{ip}]") } else { ip.to_string() }) }).collect::<Vec<_>>().join(", ")
}

/// Writes out at once. When nobody reads any more, as in `bd logs x | head`, there is nothing left to do.
fn show(stream: u8, data: &[u8]) {
    let done = if stream == 2 { std::io::stderr().write_all(data) } else { std::io::stdout().write_all(data).and_then(|()| std::io::stdout().flush()) };
    if done.is_err() {
        exit(141); // what a shell reports for a program whose output was closed
    }
}

// ---- run and exec ----

#[derive(Debug)]
struct Run {
    body: Value,
    name: String,
    detach: bool,
}

/// "64m" and friends in bytes.
fn bytes(s: &str) -> Option<u64> {
    let s = s.to_lowercase();
    let s = s.trim_end_matches('b');
    let at = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let unit = ["", "k", "m", "g", "t"].iter().position(|u| *u == &s[at..])?;
    s[..at].parse::<u64>().ok()?.checked_mul(1 << (10 * unit))
}

/// [address:][port here:]port[/tcp|udp], as Docker's API wants it.
fn publish(s: &str) -> Option<(String, Value)> {
    let (rest, inside) = s.rsplit_once(':').unwrap_or(("", s));
    let (port, kind) = inside.split_once('/').unwrap_or((inside, "tcp"));
    let (ip, here) = rest.rsplit_once(':').unwrap_or(("", rest));
    let number = |p: &str| p.parse::<u16>().is_ok_and(|p| p > 0);
    if !number(port) || !here.is_empty() && !number(here) || !["tcp", "udp"].contains(&kind) || !ip.is_empty() && ip.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_err() {
        return None; // ranges and mistakes are for Docker's client, which explains them
    }
    Some((format!("{port}/{kind}"), json!({ "HostIp": ip.trim_matches(['[', ']']), "HostPort": here })))
}

impl Run {
    fn read(args: &[String]) -> Option<Run> {
        const FLAGS: [(&str, &str); 7] = [("d", "detach"), ("i", "interactive"), ("t", "tty"), ("", "rm"), ("", "init"), ("", "privileged"), ("", "read-only")];
        const VALUES: [(&str, &str); 19] = [
            ("e", "env"), ("p", "publish"), ("v", "volume"), ("w", "workdir"), ("u", "user"), ("m", "memory"), ("l", "label"), ("h", "hostname"), ("", "name"), ("", "network"), ("", "net"),
            ("", "entrypoint"), ("", "restart"), ("", "cpus"), ("", "add-host"), ("", "cap-add"), ("", "cap-drop"), ("", "tmpfs"), ("", "shm-size"),
        ];
        let (options, rest) = options(args, &FLAGS, &VALUES)?;
        let (image, command) = rest.split_first()?;
        let on = |n: &str| options.iter().any(|o| o.0 == n);
        let (detach, stdin, tty) = (on("detach"), on("interactive"), on("tty"));
        let mut b = json!({ "Image": image, "Tty": tty, "OpenStdin": stdin, "StdinOnce": stdin && !detach, "AttachStdin": stdin && !detach, "AttachStdout": !detach, "AttachStderr": !detach, "Env": [], "Labels": {}, "ExposedPorts": {}, "Volumes": {} });
        let mut h = json!({ "AutoRemove": on("rm"), "Privileged": on("privileged"), "ReadonlyRootfs": on("read-only"), "Binds": [], "PortBindings": {}, "ExtraHosts": [], "CapAdd": [], "CapDrop": [], "Tmpfs": {} });
        if !command.is_empty() {
            b["Cmd"] = json!(command);
        }
        if on("init") {
            h["Init"] = json!(true);
        }
        let push = |list: &mut Value, v: Value| list.as_array_mut().unwrap().push(v);
        let mut name = String::new();
        for (option, v) in &options {
            match *option {
                "env" => {
                    let known = if v.contains('=') { None } else { std::env::var(v).ok() };
                    push(&mut b["Env"], json!(known.map_or(v.clone(), |k| format!("{v}={k}"))));
                }
                "publish" => {
                    let (inside, binding) = publish(v)?;
                    b["ExposedPorts"][&inside] = json!({});
                    let list = &mut h["PortBindings"][&inside];
                    if list.is_null() {
                        *list = json!([]);
                    }
                    push(list, binding);
                }
                "volume" => match v.split_once(':') {
                    None => b["Volumes"][v] = json!({}),
                    Some((from, to)) if from.starts_with('.') => push(&mut h["Binds"], json!(format!("{}:{to}", std::fs::canonicalize(from).ok()?.display()))),
                    Some(_) => push(&mut h["Binds"], json!(v)),
                },
                "label" => {
                    let (k, v) = v.split_once('=').unwrap_or((v, ""));
                    b["Labels"][k] = json!(v);
                }
                "workdir" => b["WorkingDir"] = json!(v),
                "user" => b["User"] = json!(v),
                "hostname" => b["Hostname"] = json!(v),
                "entrypoint" if !v.is_empty() => b["Entrypoint"] = json!([v]),
                "memory" => h["Memory"] = json!(bytes(v)?),
                "shm-size" => h["ShmSize"] = json!(bytes(v)?),
                "cpus" => h["NanoCpus"] = json!((v.parse::<f64>().ok().filter(|n| *n > 0.0)? * 1e9) as u64),
                "network" | "net" if !v.contains([',', '=']) && h["NetworkMode"].is_null() => h["NetworkMode"] = json!(v),
                "restart" => {
                    let (kind, tries) = v.split_once(':').unwrap_or((v, "0"));
                    h["RestartPolicy"] = json!({ "Name": kind, "MaximumRetryCount": tries.parse::<u64>().ok()? });
                }
                "add-host" => push(&mut h["ExtraHosts"], json!(v.replacen('=', ":", 1))),
                "cap-add" => push(&mut h["CapAdd"], json!(v)),
                "cap-drop" => push(&mut h["CapDrop"], json!(v)),
                "tmpfs" => {
                    let (path, options) = v.split_once(':').unwrap_or((v, ""));
                    h["Tmpfs"][path] = json!(options);
                }
                "name" => name = v.clone(),
                "detach" | "interactive" | "tty" | "rm" | "init" | "privileged" | "read-only" => {}
                _ => return None,
            }
        }
        b["HostConfig"] = h;
        Some(Run { body: b, name, detach })
    }
}

/// The exit code Docker's client gives when a container or command could not start.
fn failure(e: &str) -> u8 {
    match e {
        _ if ["not found in $PATH", "no such file or directory", "executable file not found"].iter().any(|t| e.contains(t)) => 127,
        _ if e.contains("permission denied") || e.contains("is a directory") => 126,
        _ => 125,
    }
}

async fn run(mut r: Run) -> Option<Res<u8>> {
    let (tty, stdin) = (r.body["Tty"] == true && !r.detach, r.body["AttachStdin"] == true);
    if let Err(e) = check_terminal(tty, stdin) {
        return Some(Err(e));
    }
    if let Some((h, w)) = size().filter(|_| tty) {
        r.body["HostConfig"]["ConsoleSize"] = json!([h, w]);
    }
    let query = if r.name.is_empty() { String::new() } else { format!("?name={}", enc(&r.name)) };
    let made = async { json_body(call(Method::POST, &format!("/containers/create{query}"), full(r.body.to_string())).await?).await };
    let made = match made.await {
        Ok(m) => m,
        // Docker's client downloads the image and shows how far it is.
        Err(e) if e.to_string().contains("No such image") => return None,
        Err(e) => {
            eprintln!("bd: {e}");
            return Some(Ok(125));
        }
    };
    let id = made["Id"].as_str().unwrap_or("").to_owned();
    Some(run_made(&r, &id, tty, stdin).await)
}

async fn run_made(r: &Run, id: &str, tty: bool, stdin: bool) -> Res<u8> {
    let start = format!("/containers/{id}/start");
    let failed = |e: crate::Error| {
        eprintln!("bd: {e}");
        Ok(failure(&e.to_string()))
    };
    if r.detach {
        if let Err(e) = post(&start, Value::Null).await {
            return failed(e);
        }
        println!("{id}");
        return Ok(0);
    }
    // Both before the start, so that nothing it says or does is missed.
    let io = raw(&format!("/containers/{id}/attach?stream=1&stdout=1&stderr=1{}", if stdin { "&stdin=1" } else { "" }), Value::Null).await?;
    let ended = call(Method::POST, &format!("/containers/{id}/wait?condition={}", if r.body["HostConfig"]["AutoRemove"] == true { "removed" } else { "next-exit" }), empty()).await?;
    if let Err(e) = post(&start, Value::Null).await {
        return failed(e);
    }
    let signals = tokio::spawn(pass_signals(id.to_owned()));
    let left = talk(io, tty, stdin, format!("/containers/{id}/resize")).await;
    if left {
        exit(0);
    }
    let code = json_body(ended).await?["StatusCode"].as_u64().unwrap_or(125);
    signals.abort();
    // Not by returning: a thread may still wait for a key.
    exit(code as i32)
}

struct Exec {
    body: Value,
    container: String,
}

impl Exec {
    fn read(args: &[String]) -> Option<Exec> {
        let (options, rest) = options(args, &[("i", "interactive"), ("t", "tty"), ("d", "detach")], &[("e", "env"), ("w", "workdir"), ("u", "user")])?;
        let (container, command) = rest.split_first().filter(|r| !r.1.is_empty())?;
        let on = |n: &str| options.iter().any(|o| o.0 == n);
        let all = |n: &str| options.iter().filter(|o| o.0 == n).map(|o| o.1.clone()).collect::<Vec<_>>();
        let env: Vec<String> = all("env").into_iter().map(|e| if e.contains('=') { e } else { std::env::var(&e).map_or(e.clone(), |v| format!("{e}={v}")) }).collect();
        let shown = !on("detach");
        Some(Exec { body: json!({ "Cmd": command, "Tty": on("tty"), "AttachStdin": on("interactive") && shown, "AttachStdout": shown, "AttachStderr": shown, "Detach": !shown, "Env": env, "WorkingDir": all("workdir").pop().unwrap_or_default(), "User": all("user").pop().unwrap_or_default() }), container: container.clone() })
    }
}

async fn exec(mut e: Exec) -> Res<u8> {
    let (tty, stdin, detach) = (e.body["Tty"] == true, e.body["AttachStdin"] == true, e.body["Detach"] == true);
    check_terminal(tty, stdin)?;
    let mut begin = json!({ "Detach": detach, "Tty": tty });
    if let Some((h, w)) = size().filter(|_| tty) {
        (e.body["ConsoleSize"], begin["ConsoleSize"]) = (json!([h, w]), json!([h, w]));
    }
    let made = json_body(call(Method::POST, &format!("/containers/{}/exec", enc(&e.container)), full(e.body.to_string())).await?).await?;
    let id = made["Id"].as_str().unwrap_or("");
    let start = format!("/exec/{id}/start");
    if detach {
        return post(&start, begin).await.map(|()| 0);
    }
    let io = match raw(&start, begin).await {
        Ok(io) => io,
        Err(e) => {
            eprintln!("bd: {e}");
            return Ok(failure(&e.to_string()));
        }
    };
    if talk(io, tty, stdin, format!("/exec/{id}/resize")).await {
        exit(0);
    }
    exit(get(&format!("/exec/{id}/json")).await?["ExitCode"].as_i64().unwrap_or(1) as i32)
}

type Raw = TokioIo<hyper::upgrade::Upgraded>;

/// A request whose connection then carries input and output.
async fn raw(path: &str, body: Value) -> Res<Raw> {
    let io = platform::dial(&crate::sock()).await.map_err(|e| format!("BetterDocker is not running. Run: bd doctor ({e})"))?;
    let mut req = request(Method::POST, path, if body.is_null() { empty() } else { full(body.to_string()) })?;
    req.headers_mut().insert(header::CONNECTION, "Upgrade".parse()?);
    req.headers_mut().insert(header::UPGRADE, "tcp".parse()?);
    let mut res = checked(send(io, req).await?).await?;
    if res.status() != hyper::StatusCode::SWITCHING_PROTOCOLS {
        return Err("the engine did not open a connection".into());
    }
    Ok(TokioIo::new(hyper::upgrade::on(&mut res).await?))
}

/// Joins this terminal with a container until its output ends. Returns true if the user left it with Ctrl+P Ctrl+Q.
async fn talk(io: Raw, tty: bool, stdin: bool, resize: String) -> bool {
    let (mut from, mut to) = tokio::io::split(io);
    let _terminal = Terminal::raw(tty && stdin);
    if tty {
        tokio::spawn(follow_size(resize));
    }
    let output = async {
        let (mut buf, mut have) = (vec![0u8; 32 << 10], 0);
        // Of a message: which stream, and how much is still to come.
        let (mut stream, mut left) = (1, 0usize);
        while let Ok(n) = from.read(&mut buf[have..]).await {
            if n == 0 {
                break;
            }
            have += n;
            if tty {
                show(1, &buf[..have]);
                have = 0;
                continue;
            }
            let mut at = 0;
            while at < have {
                if left == 0 {
                    let Some(head) = buf[at..have].first_chunk::<8>() else { break };
                    (stream, left) = (head[0], u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize);
                    at += 8;
                    continue;
                }
                let n = left.min(have - at);
                show(stream, &buf[at..at + n]);
                (left, at) = (left - n, at + n);
            }
            buf.copy_within(at..have, 0);
            have -= at;
        }
    };
    let input = async {
        let (mut keys, mut buf, mut asked) = (tokio::io::stdin(), vec![0u8; 16 << 10], false);
        while stdin {
            let n = keys.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            let mut data = Vec::with_capacity(n + 1);
            for b in &buf[..n] {
                match (tty, asked, b) {
                    (true, true, 17) => return, // Ctrl+P Ctrl+Q
                    (true, false, 16) => asked = true, // held back until the next key says what was meant
                    _ => {
                        if std::mem::take(&mut asked) {
                            data.push(16);
                        }
                        data.push(*b);
                    }
                }
            }
            if to.write_all(&data).await.and(to.flush().await).is_err() {
                break;
            }
        }
        if stdin {
            let _ = to.shutdown().await;
        }
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = output => false,
        () = input => true,
    }
}

fn check_terminal(tty: bool, stdin: bool) -> Res<()> {
    if tty && stdin && !std::io::stdin().is_terminal() { Err("cannot use -t with -i: the input is not a terminal".into()) } else { Ok(()) }
}

/// Rows and columns of this terminal.
fn size() -> Option<(u16, u16)> {
    // SAFETY: all zeros is a valid struct, and it is live.
    unsafe {
        let mut s: libc::winsize = std::mem::zeroed();
        [1, 0, 2].iter().any(|fd| libc::ioctl(*fd, libc::TIOCGWINSZ, &mut s) == 0 && s.ws_row > 0).then_some((s.ws_row, s.ws_col))
    }
}

async fn follow_size(path: String) {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(mut changed) = signal(SignalKind::window_change()) else { return };
    while changed.recv().await.is_some() {
        if let Some((h, w)) = size() {
            let _ = post(&format!("{path}?h={h}&w={w}"), Value::Null).await;
        }
    }
}

/// Ctrl+C and friends belong to the container, not to this program.
async fn pass_signals(id: String) {
    use tokio::signal::unix::{SignalKind, signal};
    let mut tasks = tokio::task::JoinSet::new();
    for (name, kind) in [("INT", SignalKind::interrupt()), ("TERM", SignalKind::terminate()), ("HUP", SignalKind::hangup()), ("QUIT", SignalKind::quit()), ("USR1", SignalKind::user_defined1()), ("USR2", SignalKind::user_defined2())] {
        let (path, Ok(mut s)) = (format!("/containers/{id}/kill?signal={name}"), signal(kind)) else { continue };
        tasks.spawn(async move {
            while s.recv().await.is_some() {
                let _ = post(&path, Value::Null).await;
            }
        });
    }
    tasks.join_all().await;
}

/// Hands every key to the container as it is typed, until this is dropped.
struct Terminal(Option<libc::termios>);

impl Terminal {
    fn raw(wanted: bool) -> Terminal {
        if !wanted {
            return Terminal(None);
        }
        // SAFETY: all zeros is a valid struct; the calls only fill in and read live ones.
        unsafe {
            let mut old: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut old) != 0 {
                return Terminal(None);
            }
            let mut raw = old;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSANOW, &raw);
            Terminal(Some(old))
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(old) = &self.0 {
            // SAFETY: the struct is live.
            unsafe { libc::tcsetattr(0, libc::TCSADRAIN, old) };
        }
    }
}

// ---- build ----

/// Takes --secret and --ssh out of a build command, because Docker's client only accepts them for BuildKit.
/// Returns the rest and what is to be handed to the engine.
fn gifts(args: &[String]) -> Res<(Vec<String>, HashMap<String, Vec<u8>>, HashMap<String, String>)> {
    let (mut rest, mut secrets, mut agents) = (vec![], HashMap::new(), HashMap::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (name, value) = a.split_once('=').map_or((a.as_str(), None), |(n, v)| (n, Some(v.to_owned())));
        if name != "--secret" && name != "--ssh" {
            rest.push(a.clone());
            continue;
        }
        let value = value.or_else(|| it.next().cloned()).ok_or(format!("{name} needs a value"))?;
        if name == "--ssh" {
            let (id, path) = value.split_once('=').map_or((value.clone(), None), |(i, p)| (i.to_owned(), Some(p.to_owned())));
            let path = path.or_else(|| std::env::var("SSH_AUTH_SOCK").ok()).filter(|p| !p.is_empty()).ok_or("--ssh: no SSH agent is running (SSH_AUTH_SOCK is not set)")?;
            let path = std::path::absolute(path)?;
            #[cfg(unix)]
            if !std::os::unix::fs::FileTypeExt::is_socket(&std::fs::metadata(&path).map_err(|e| format!("--ssh {}: {e}", path.display()))?.file_type()) {
                return Err(format!("--ssh {}: only an agent's socket works, not a key file. Add the key to your agent with ssh-add and use --ssh default", path.display()).into());
            }
            agents.insert(id, path.to_string_lossy().into_owned());
            continue;
        }
        let options: HashMap<&str, &str> = value.split(',').filter_map(|o| o.split_once('=')).collect();
        let id = *options.get("id").ok_or("--secret needs an id, like --secret id=token,src=token.txt")?;
        let file = options.get("src").or(options.get("source"));
        let variable = options.get("env").copied().or(file.is_none().then_some(id));
        let data = match (file, variable.and_then(std::env::var_os)) {
            (None, Some(v)) => v.into_encoded_bytes(),
            _ if options.contains_key("env") => return Err(format!("--secret id={id}: the variable {} is not set", options["env"]).into()),
            _ => std::fs::read(file.unwrap_or(&id)).map_err(|e| format!("--secret id={id}: {}: {e}", file.unwrap_or(&id)))?,
        };
        if data.len() > 500 << 10 {
            return Err(format!("--secret id={id} is larger than 500 KB").into());
        }
        secrets.insert(id.into(), data);
    }
    Ok((rest, secrets, agents))
}

/// Hands secrets to the engine before a build. Returns the arguments that are left, and the header that names them.
#[cfg_attr(target_os = "macos", allow(dead_code))] // no engine of our own there
pub async fn hand_over(args: &[String]) -> Res<(Vec<String>, Option<String>)> {
    let (rest, secrets, agents) = gifts(args)?;
    if secrets.is_empty() && agents.is_empty() {
        return Ok((rest, None));
    }
    let body = json!({ "secrets": secrets, "agents": agents }).to_string();
    let token = json_body(call(hyper::Method::POST, "/_bd/build-gift", full(body)).await?).await?;
    Ok((rest, Some(format!("X-BD-Build={}", token["token"].as_str().unwrap_or("")))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(s: &str) -> Vec<String> {
        s.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn run_options() {
        let b = Run::read(&list("-dit --rm -p80 -p 127.0.0.1:8080:80/udp -e A=b=c -v /x:/y:ro -m 64m --name=n --restart on-failure:3 img:1 sh -c -x")).unwrap();
        assert_eq!((b.detach, b.name.as_str(), &b.body["Cmd"], &b.body["Image"]), (true, "n", &json!(["sh", "-c", "-x"]), &json!("img:1")));
        let h = &b.body["HostConfig"];
        assert_eq!(h["PortBindings"], json!({ "80/tcp": [{ "HostIp": "", "HostPort": "" }], "80/udp": [{ "HostIp": "127.0.0.1", "HostPort": "8080" }] }));
        assert_eq!((&h["Memory"], &h["Binds"], &h["RestartPolicy"]["MaximumRetryCount"], &h["AutoRemove"]), (&json!(64 << 20), &json!(["/x:/y:ro"]), &json!(3), &json!(true)));
        assert_eq!((&b.body["OpenStdin"], &b.body["AttachStdin"], &b.body["Env"]), (&json!(true), &json!(false), &json!(["A=b=c"])));
        for other in ["--gpus all img", "-p 80-90:80-90 img", "-it", "-v", "--rm=false img", "-m lots img", "--network a,b=c img", "-x img", "--entrypoint= img"] {
            assert!(Run::read(&list(other)).is_none(), "{other}");
        }
    }

    #[test]
    fn exec_options() {
        let e = Exec::read(&list("-it -w /etc -u 1:2 web sh -c ls -la")).unwrap();
        assert_eq!((e.container.as_str(), &e.body["Cmd"], &e.body["User"], &e.body["Tty"]), ("web", &json!(["sh", "-c", "ls", "-la"]), &json!("1:2"), &json!(true)));
        assert!(Exec::read(&list("web")).is_none() && Exec::read(&list("--privileged web sh")).is_none());
    }

    #[test]
    fn port_texts() {
        let p = json!([{ "PrivatePort": 80, "Type": "tcp", "IP": "0.0.0.0", "PublicPort": 8080 }, { "PrivatePort": 80, "Type": "tcp", "IP": "::", "PublicPort": 8080 }, { "PrivatePort": 9, "Type": "udp" }]);
        assert_eq!(ports(&p), "9/udp, 0.0.0.0:8080->80/tcp, [::]:8080->80/tcp");
        assert_eq!((bytes("64m"), bytes("1GB"), bytes("5"), bytes("1.5g"), bytes("m")), (Some(64 << 20), Some(1 << 30), Some(5), None, None));
    }

    #[test]
    fn secrets_leave_the_command() {
        let split = |s: &str| gifts(&list(s));
        let (rest, secrets, agents) = split("build --secret id=a,src=Cargo.toml -t x --secret=id=PATH .").unwrap();
        assert_eq!(rest.join(" "), "build -t x .");
        assert!(secrets["a"].starts_with(b"[package]") && !secrets["PATH"].is_empty() && agents.is_empty());
        for bad in ["build --secret", "build --secret src=x", "build --secret id=a,src=/no/such", "build --secret id=a,env=NOT_SET_ANYWHERE", "build --ssh default=/no/such"] {
            assert!(split(bad).is_err(), "{bad}");
        }
    }
}
