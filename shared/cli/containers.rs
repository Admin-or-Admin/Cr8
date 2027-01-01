//! Commands about containers.
use super::{args::{self, Args, Spec}, build, format, images, terminal::{self, say, show}, *};
use crate::{Res, http::*};
use hyper::{Method, header};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{path::{Component, Path, PathBuf}, process::exit};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// ---- ps ----

pub async fn ps(args: &[String]) -> Res<u8> {
    let a = args::read("ps", args, &["a,all", "q,quiet", ",no-trunc", "f,filter=", ",format=", "n,last=", "l,latest", "s,size"], true)?;
    no_more(&a, 0)?;
    let last = if a.on("latest") { Some(1) } else { a.number::<u32>("last")? };
    let path = format!("/containers/json?all={}&limit={}&size={}&filters={}", (a.on("all") || last.is_some()) as u8, last.map_or(String::new(), |n| n.to_string()), a.on("size") as u8, filters(&a.all("filter"))?);
    let list = get(&path).await?;
    let rows: Vec<Value> = list.as_array().into_iter().flatten().map(|c| row(c, a.on("no-trunc"))).collect();
    if a.on("quiet") {
        show(1, rows.iter().map(|r| format!("{}\n", text(&r["ID"]))).collect::<String>().as_bytes());
        return Ok(0);
    }
    let mut columns = vec![("CONTAINER ID", "ID"), ("IMAGE", "Image"), ("COMMAND", "Command"), ("CREATED", "RunningFor"), ("STATUS", "Status"), ("PORTS", "Ports"), ("NAMES", "Names")];
    if a.on("size") {
        columns.push(("SIZE", "Size"));
    }
    show(1, format::list(&rows, &columns, a.get("format"))?.as_bytes());
    Ok(0)
}

pub fn row(c: &Value, whole: bool) -> Value {
    let mut command = text(&c["Command"]);
    if !whole && command.chars().count() > 20 {
        command = command.chars().take(19).chain(['…']).collect();
    }
    let image = text(&c["Image"]);
    let list = |v: &Value, f: &dyn Fn(&Value) -> String| v.as_array().into_iter().flatten().map(f).collect::<Vec<_>>().join(",");
    json!({
        "ID": id(&c["Id"], whole), "Image": if whole { image } else { short(&image) }, "Command": format!("\"{command}\""),
        "RunningFor": format!("{} ago", ago(now() - c["Created"].as_i64().unwrap_or_else(now))), "CreatedAt": date(c["Created"].as_i64().unwrap_or(0)),
        "Status": c["Status"], "State": c["State"], "Ports": ports(&c["Ports"]), "Names": list(&c["Names"], &|n| text(n).trim_start_matches('/').to_owned()),
        "Labels": labels(&c["Labels"]), "Mounts": list(&c["Mounts"], &|m| text(if m["Name"].is_null() { &m["Source"] } else { &m["Name"] })),
        "Networks": c["NetworkSettings"]["Networks"].as_object().into_iter().flatten().map(|n| n.0.clone()).collect::<Vec<_>>().join(","),
        "LocalVolumes": c["Mounts"].as_array().into_iter().flatten().filter(|m| m["Type"] == "volume").count().to_string(), "Size": size(c["SizeRw"].as_f64().unwrap_or(0.0)),
    })
}

pub fn ports(list: &Value) -> String {
    let mut all: Vec<_> = list.as_array().into_iter().flatten().map(|p| (p["PrivatePort"].as_u64().unwrap_or(0), p["Type"].as_str().unwrap_or(""), p["IP"].as_str().unwrap_or(""), p["PublicPort"].as_u64().unwrap_or(0))).collect();
    all.sort();
    all.dedup();
    all.iter().map(|(inside, kind, ip, here)| if *here == 0 { format!("{inside}/{kind}") } else { format!("{}:{here}->{inside}/{kind}", address(ip)) }).collect::<Vec<_>>().join(", ")
}

fn address(ip: &str) -> String {
    if ip.contains(':') { format!("[{ip}]") } else { ip.to_owned() }
}

// ---- what `run` and `create` take ----

pub const RUN: Spec = &[
    "d,detach", "i,interactive", "t,tty", ",rm", ",init", ",privileged", ",read-only", "P,publish-all", "q,quiet", ",no-healthcheck", ",oom-kill-disable", ",sig-proxy",
    "a,attach=", "e,env=", ",env-file=", "p,publish=", ",expose=", "v,volume=", ",mount=", ",volumes-from=", "w,workdir=", "u,user=", "l,label=", ",label-file=", "h,hostname=", ",domainname=", ",name=",
    ",network=", ",net=network", ",network-alias=", ",net-alias=network-alias", ",ip=", ",ip6=", ",mac-address=", ",link=", ",dns=", ",dns-option=", ",dns-search=", ",add-host=", ",entrypoint=", ",restart=", ",platform=", ",pull=",
    "m,memory=", ",memory-swap=", ",memory-reservation=", ",cpus=", "c,cpu-shares=", ",cpu-period=", ",cpu-quota=", ",cpuset-cpus=", ",cpuset-mems=", ",pids-limit=", ",shm-size=", ",ulimit=", ",oom-score-adj=", ",blkio-weight=",
    ",cap-add=", ",cap-drop=", ",security-opt=", ",device=", ",gpus=", ",group-add=", ",sysctl=", ",tmpfs=", ",pid=", ",ipc=", ",uts=", ",userns=", ",cgroupns=", ",cgroup-parent=", ",isolation=", ",runtime=",
    ",log-driver=", ",log-opt=", ",stop-signal=", ",stop-timeout=", ",health-cmd=", ",health-interval=", ",health-retries=", ",health-start-period=", ",health-start-interval=", ",health-timeout=", ",cidfile=", ",detach-keys=",
];

#[derive(Debug)]
pub struct Run {
    pub body: Value,
    pub name: String,
    pub platform: String,
    pub pull: String,
    detach: bool,
    quiet: bool,
    file: Option<String>,
}

/// Where a path of this computer really is, without needing it to exist.
pub fn whole_path(p: &Path) -> Res<PathBuf> {
    let mut out = PathBuf::new();
    for c in std::path::absolute(p)?.components() {
        match c {
            Component::ParentDir => drop(out.pop()),
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    Ok(out)
}

/// Splits "from:to:mode", where Windows paths have colons of their own.
pub fn volume_parts(s: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for p in s.split(':') {
        match out.last_mut() {
            Some(l) if cfg!(windows) && l.len() == 1 && l.as_bytes()[0].is_ascii_alphabetic() && p.starts_with(['\\', '/']) => *l += &format!(":{p}"),
            _ => out.push(p.into()),
        }
    }
    out
}

/// "8080:80", "127.0.0.1::80/udp" or "8000-8010:80-90": every port inside, with where it goes.
pub fn publish(s: &str) -> Res<Vec<(String, Value)>> {
    let wrong = || format!("invalid port {s:?}: write it like 8080:80, 127.0.0.1:8080:80 or 8000-8010:8000-8010");
    let (rest, inside) = s.rsplit_once(':').unwrap_or(("", s));
    let (inside, kind) = inside.split_once('/').unwrap_or((inside, "tcp"));
    let (ip, here) = rest.rsplit_once(':').unwrap_or(("", rest));
    let ip = ip.trim_matches(['[', ']']);
    let range = |p: &str| -> Res<Vec<u16>> {
        let (a, b) = p.split_once('-').unwrap_or((p, p));
        let (a, b): (u16, u16) = (a.parse().map_err(|_| wrong())?, b.parse().map_err(|_| wrong())?);
        if a == 0 || b < a { Err(wrong().into()) } else { Ok((a..=b).collect()) }
    };
    if !["tcp", "udp", "sctp"].contains(&kind) || !ip.is_empty() && ip.parse::<std::net::IpAddr>().is_err() {
        return Err(wrong().into());
    }
    let (inside, here) = (range(inside)?, if here.is_empty() || here == "0" { vec![] } else { range(here)? });
    // A range for one port means any free one of them.
    if inside.len() == 1 && here.len() > 1 {
        return Ok(vec![(format!("{}/{kind}", inside[0]), json!({ "HostIp": ip, "HostPort": format!("{}-{}", here[0], here[here.len() - 1]) }))]);
    }
    if !here.is_empty() && here.len() != inside.len() {
        return Err(format!("invalid port {s:?}: both ranges need the same length").into());
    }
    Ok(inside.iter().enumerate().map(|(i, p)| (format!("{p}/{kind}"), json!({ "HostIp": ip, "HostPort": here.get(i).map_or(String::new(), u16::to_string) }))).collect())
}

/// Every "KEY=value" of a file, as in .env files for containers: taken as they are.
pub fn env_file(path: &str) -> Res<Vec<String>> {
    let all = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    Ok(all.trim_start_matches('\u{feff}').lines().map(str::trim_start).filter(|l| !l.is_empty() && !l.starts_with('#')).filter_map(|l| from_here(l.into())).collect())
}

/// A name without a value takes it from here; one that is not set here is left out.
pub fn from_here(e: String) -> Option<String> {
    if e.contains('=') { Some(e) } else { std::env::var(&e).ok().map(|v| format!("{e}={v}")) }
}

fn nanos(name: &str, v: &str) -> Res<u64> {
    super::compose::duration(v).map_err(|e| format!("--{name}: {e}").into())
}

/// "type=bind,src=/a,dst=/b,readonly" as the API wants it.
fn mount(s: &str) -> Res<Value> {
    let mut m = json!({ "Type": "volume" });
    for part in s.split(',') {
        let (k, v) = part.split_once('=').unwrap_or((part, "true"));
        let yes = v == "true" || v == "1";
        match k {
            "type" => m["Type"] = json!(v),
            "source" | "src" => m["Source"] = json!(v),
            "target" | "dst" | "destination" => m["Target"] = json!(v),
            "readonly" | "ro" => m["ReadOnly"] = json!(yes),
            "bind-propagation" => m["BindOptions"]["Propagation"] = json!(v),
            "bind-create-src" => m["BindOptions"]["CreateMountpoint"] = json!(yes),
            "volume-nocopy" => m["VolumeOptions"]["NoCopy"] = json!(yes),
            "volume-subpath" => m["VolumeOptions"]["Subpath"] = json!(v),
            "volume-label" => {
                let (k, v) = v.split_once('=').unwrap_or((v, ""));
                m["VolumeOptions"]["Labels"][k] = json!(v);
            }
            "tmpfs-size" => m["TmpfsOptions"]["SizeBytes"] = json!(need_bytes("tmpfs-size", v)?),
            "tmpfs-mode" => m["TmpfsOptions"]["Mode"] = json!(u32::from_str_radix(v, 8).map_err(|_| format!("--mount: {v:?} is not a mode like 1777"))?),
            "consistency" => {}
            _ => return Err(format!("--mount: {k} is not known").into()),
        }
    }
    if m["Target"].is_null() {
        return Err("--mount needs a target".into());
    }
    if m["Type"] == "bind" {
        let from = m["Source"].as_str().ok_or("--mount type=bind needs a source")?;
        m["Source"] = json!(whole_path(Path::new(from))?);
    }
    Ok(m)
}

pub fn need_bytes(name: &str, v: &str) -> Res<i64> {
    if v == "-1" { Ok(-1) } else { bytes(v).map(|b| b as i64).ok_or_else(|| format!("{name}: {v:?} is not a size like 512m").into()) }
}

/// "nofile=1024:2048"
pub fn ulimit(s: &str) -> Res<Value> {
    let wrong = || format!("ulimit {s:?}: write it like nofile=1024:2048");
    let (name, v) = s.split_once('=').ok_or_else(wrong)?;
    let (soft, hard) = v.split_once(':').unwrap_or((v, v));
    Ok(json!({ "Name": name, "Soft": soft.parse::<i64>().map_err(|_| wrong())?, "Hard": hard.parse::<i64>().map_err(|_| wrong())? }))
}

/// "/dev/a:/dev/b:rwm"
pub fn device(s: &str) -> Value {
    let p: Vec<&str> = s.split(':').collect();
    let mode = |m: &str| !m.is_empty() && m.chars().all(|c| "rwm".contains(c));
    let (to, how) = match p[..] {
        [from, how] if mode(how) => (from, how),
        [from] => (from, "rwm"),
        [_, to] => (to, "rwm"),
        _ => (p[1], p[2]),
    };
    json!({ "PathOnHost": p[0], "PathInContainer": to, "CgroupPermissions": how })
}

/// A rule file for system calls is read here, because the engine may not see it.
pub fn security(s: &str) -> Res<String> {
    match s.split_once(['=', ':']) {
        Some(("seccomp", file)) if !["unconfined", "builtin"].contains(&file) => Ok(format!("seccomp={}", std::fs::read_to_string(file).map_err(|e| format!("--security-opt {file}: {e}"))?)),
        _ => Ok(s.into()),
    }
}

/// "a=b" texts as an object.
pub fn pairs(list: &[String]) -> Value {
    Value::Object(list.iter().map(|l| l.split_once('=').unwrap_or((l, ""))).map(|(k, v)| (k.to_owned(), json!(v))).collect())
}

pub fn restart(v: &str) -> Res<Value> {
    let (kind, tries) = v.split_once(':').unwrap_or((v, "0"));
    if !["", "no", "always", "unless-stopped", "on-failure"].contains(&kind) {
        return Err(format!("restart is no, always, unless-stopped or on-failure, not {kind:?}").into());
    }
    Ok(json!({ "Name": if kind.is_empty() { "no" } else { kind }, "MaximumRetryCount": tries.parse::<u64>().map_err(|_| format!("{tries:?} is not a number of tries"))? }))
}

pub fn push(list: &mut Value, v: Value) {
    if list.is_null() {
        *list = json!([]);
    }
    if let Some(l) = list.as_array_mut() {
        l.push(v);
    }
}

impl Run {
    pub fn read(command: &str, args: &[String]) -> Res<Run> {
        let a = args::read(command, args, RUN, false)?;
        let (image, rest) = a.rest.split_first().ok_or_else(|| format!("which image? For example: cr8 {command} nginx"))?;
        let (detach, stdin, tty) = (a.on("detach") || command == "create", a.on("interactive"), a.on("tty"));
        let attached = a.all("attach").iter().map(|s| s.to_lowercase()).collect::<Vec<_>>();
        let sees = |s: &str| !detach && (attached.is_empty() || attached.iter().any(|a| a == s));
        let keeps = stdin && (!detach || command == "create");
        let mut b = json!({ "Image": image, "Tty": tty, "OpenStdin": stdin, "StdinOnce": keeps, "AttachStdin": keeps && !detach, "AttachStdout": sees("stdout"), "AttachStderr": sees("stderr"), "ExposedPorts": {}, "Volumes": {} });
        let mut h = json!({ "AutoRemove": a.on("rm"), "Privileged": a.on("privileged"), "ReadonlyRootfs": a.on("read-only"), "PublishAllPorts": a.on("publish-all"), "PortBindings": {} });
        if !rest.is_empty() {
            b["Cmd"] = json!(rest);
        }
        if a.on("init") {
            h["Init"] = json!(true);
        }
        let mut env = vec![];
        for f in a.all("env-file") {
            env.extend(env_file(&f)?);
        }
        env.extend(a.all("env").into_iter().filter_map(from_here));
        b["Env"] = json!(env);
        let mut labels = vec![];
        for f in a.all("label-file") {
            labels.extend(env_file(&f)?);
        }
        labels.extend(a.all("label"));
        b["Labels"] = pairs(&labels);
        for p in a.all("publish") {
            for (inside, to) in publish(&p)? {
                b["ExposedPorts"][&inside] = json!({});
                push(&mut h["PortBindings"][&inside], to);
            }
        }
        for p in a.all("expose") {
            for (inside, _) in publish(&p)? {
                b["ExposedPorts"][&inside] = json!({});
            }
        }
        for v in a.all("volume") {
            let mut parts = volume_parts(&v);
            if parts.len() == 1 {
                b["Volumes"][&v] = json!({});
                continue;
            }
            if parts[0].starts_with(['.', '~']) || cfg!(windows) && parts[0].contains(['\\', '/']) && !parts[0].starts_with(r"\\") {
                parts[0] = whole_path(Path::new(&parts[0]))?.to_string_lossy().into_owned();
            }
            push(&mut h["Binds"], json!(parts.join(":")));
        }
        for m in a.all("mount") {
            push(&mut h["Mounts"], mount(&m)?);
        }
        for (option, key) in [("workdir", "WorkingDir"), ("user", "User"), ("hostname", "Hostname"), ("domainname", "Domainname"), ("stop-signal", "StopSignal"), ("mac-address", "MacAddress")] {
            if let Some(v) = a.get(option) {
                b[key] = json!(v);
            }
        }
        if let Some(e) = a.get("entrypoint") {
            b["Entrypoint"] = json!(if e.is_empty() { vec![""] } else { vec![e] });
        }
        if let Some(t) = a.number::<i64>("stop-timeout")? {
            b["StopTimeout"] = json!(t);
        }
        for (option, key) in [("volumes-from", "VolumesFrom"), ("cap-add", "CapAdd"), ("cap-drop", "CapDrop"), ("dns", "Dns"), ("dns-option", "DnsOptions"), ("dns-search", "DnsSearch"), ("group-add", "GroupAdd"), ("link", "Links")] {
            let list = a.all(option);
            if !list.is_empty() {
                h[key] = json!(list);
            }
        }
        h["ExtraHosts"] = json!(a.all("add-host").iter().map(|x| if x.contains('=') { x.replacen('=', ":", 1) } else { x.clone() }).collect::<Vec<_>>());
        for (option, key) in [("pid", "PidMode"), ("ipc", "IpcMode"), ("uts", "UTSMode"), ("userns", "UsernsMode"), ("cgroupns", "CgroupnsMode"), ("cgroup-parent", "CgroupParent"), ("isolation", "Isolation"), ("runtime", "Runtime"), ("cpuset-cpus", "CpusetCpus"), ("cpuset-mems", "CpusetMems")] {
            if let Some(v) = a.get(option) {
                h[key] = json!(v);
            }
        }
        limits(&a, &mut h)?;
        if let Some(v) = a.get("shm-size") {
            h["ShmSize"] = json!(need_bytes("--shm-size", v)?);
        }
        if let Some(n) = a.number::<i64>("oom-score-adj")? {
            h["OomScoreAdj"] = json!(n);
        }
        if a.on("oom-kill-disable") {
            h["OomKillDisable"] = json!(true);
        }
        for u in a.all("ulimit") {
            push(&mut h["Ulimits"], ulimit(&u)?);
        }
        for d in a.all("device") {
            push(&mut h["Devices"], device(&d));
        }
        for s in a.all("security-opt") {
            push(&mut h["SecurityOpt"], json!(security(&s)?));
        }
        if let Some(g) = a.get("gpus") {
            // As Docker has it: all, a number, or "device=0,1" for certain ones.
            let ids: Vec<&str> = g.trim_matches('"').strip_prefix("device=").map(|d| d.split(',').collect()).unwrap_or_default();
            let count = if !ids.is_empty() { json!(0) } else if g == "all" { json!(-1) } else { json!(g.trim_start_matches("count=").parse::<i64>().map_err(|_| format!("--gpus is all or a number, not {g:?}"))?) };
            h["DeviceRequests"] = json!([{ "Driver": "", "Count": count, "DeviceIDs": ids, "Capabilities": [["gpu"]] }]);
        }
        if !a.all("sysctl").is_empty() {
            h["Sysctls"] = pairs(&a.all("sysctl"));
        }
        for t in a.all("tmpfs") {
            let (path, options) = t.split_once(':').unwrap_or((&t, ""));
            h["Tmpfs"][path] = json!(options);
        }
        if a.get("log-driver").is_some() || a.get("log-opt").is_some() {
            h["LogConfig"] = json!({ "Type": a.text("log-driver"), "Config": pairs(&a.all("log-opt")) });
        }
        if a.on("no-healthcheck") {
            b["Healthcheck"] = json!({ "Test": ["NONE"] });
        }
        if let Some(c) = a.get("health-cmd") {
            b["Healthcheck"]["Test"] = json!(["CMD-SHELL", c]);
        }
        for (option, key) in [("health-interval", "Interval"), ("health-timeout", "Timeout"), ("health-start-period", "StartPeriod"), ("health-start-interval", "StartInterval")] {
            if let Some(v) = a.get(option) {
                b["Healthcheck"][key] = json!(nanos(option, v)?);
            }
        }
        if let Some(n) = a.number::<u64>("health-retries")? {
            b["Healthcheck"]["Retries"] = json!(n);
        }
        let mut ends = json!({});
        for (i, n) in a.all("network").iter().enumerate() {
            // name=x,alias=y,ip=z
            let parts: Vec<(&str, &str)> = n.split(',').filter_map(|p| p.split_once('=')).collect();
            let name = parts.iter().find(|p| p.0 == "name").map_or(n.as_str(), |p| p.1);
            if i == 0 {
                h["NetworkMode"] = json!(name);
            }
            let e = &mut ends[name];
            *e = json!({});
            for (k, v) in parts {
                match k {
                    "name" => {}
                    "alias" => push(&mut e["Aliases"], json!(v)),
                    "ip" => e["IPAMConfig"]["IPv4Address"] = json!(v),
                    "ip6" => e["IPAMConfig"]["IPv6Address"] = json!(v),
                    "mac-address" => e["MacAddress"] = json!(v),
                    _ => return Err(format!("--network: {k} is not known").into()),
                }
            }
        }
        let main = h["NetworkMode"].as_str().unwrap_or("default").to_owned();
        for v in a.all("network-alias") {
            push(&mut ends[&main]["Aliases"], json!(v));
        }
        if let Some(v) = a.get("ip") {
            ends[&main]["IPAMConfig"]["IPv4Address"] = json!(v);
        }
        if let Some(v) = a.get("ip6") {
            ends[&main]["IPAMConfig"]["IPv6Address"] = json!(v);
        }
        // Only when there is something to say, because some networks take no settings.
        if ends.as_object().is_some_and(|e| e.len() > 1 || e.values().any(|v| v.as_object().is_some_and(|o| !o.is_empty()))) {
            b["NetworkingConfig"] = json!({ "EndpointsConfig": ends });
        }
        b["HostConfig"] = h;
        Ok(Run { body: b, name: a.text("name"), platform: a.get("platform").map(str::to_owned).unwrap_or_else(default_platform), pull: a.get("pull").unwrap_or("missing").into(), detach, quiet: a.on("quiet"), file: a.get("cidfile").map(str::to_owned) })
    }
}

/// What `run`, `create` and `update` can limit.
fn limits(a: &Args, h: &mut Value) -> Res<()> {
    for (option, key) in [("memory", "Memory"), ("memory-swap", "MemorySwap"), ("memory-reservation", "MemoryReservation")] {
        if let Some(v) = a.get(option) {
            h[key] = json!(need_bytes(&format!("--{option}"), v)?);
        }
    }
    for (option, key) in [("cpu-shares", "CpuShares"), ("cpu-period", "CpuPeriod"), ("cpu-quota", "CpuQuota"), ("pids-limit", "PidsLimit"), ("blkio-weight", "BlkioWeight")] {
        if let Some(n) = a.number::<i64>(option)? {
            h[key] = json!(n);
        }
    }
    if let Some(n) = a.number::<f64>("cpus")? {
        h["NanoCpus"] = json!((n * 1e9) as i64);
    }
    if let Some(v) = a.get("restart") {
        h["RestartPolicy"] = restart(v)?;
    }
    Ok(())
}

/// Makes a container. An image that is not here is downloaded first.
pub async fn make(body: &Value, name: &str, platform: &str, pull: &str, quiet: bool) -> Res<String> {
    let image = body["Image"].as_str().unwrap_or("");
    if pull == "always" {
        images::pull_one(image, platform, quiet).await?;
    }
    let path = format!("/containers/create?name={}&platform={}", enc(name), enc(platform));
    let ask = || async { json_body(call(Method::POST, &path, full(body.to_string())).await?).await };
    let made = match ask().await {
        Err(e) if pull != "never" && pull != "always" && e.to_string().to_lowercase().contains("no such image") => {
            eprintln!("The image {image} is not here yet, so it is downloaded.");
            images::pull_one(image, platform, quiet).await?;
            ask().await?
        }
        r => r?,
    };
    for w in made["Warnings"].as_array().into_iter().flatten() {
        eprintln!("cr8: {}", text(w));
    }
    Ok(text(&made["Id"]))
}

/// The exit code everyone expects when a container or command could not start.
fn failure(e: &str) -> u8 {
    match e {
        _ if ["not found in $PATH", "no such file or directory", "executable file not found"].iter().any(|t| e.contains(t)) => 127,
        _ if e.contains("permission denied") || e.contains("is a directory") => 126,
        _ => 125,
    }
}

fn complain(e: &crate::Error) -> u8 {
    let e = e.to_string();
    if e.starts_with(args::HELP) {
        say(&e);
        return 0;
    }
    eprintln!("cr8: {e}");
    failure(&e)
}

pub async fn create(args: &[String]) -> Res<u8> {
    // For the window: every option with what it does, and one request made from its fields, which come as JSON.
    // They come through standard input, because every program can see what is on a command line.
    let answer = match args {
        [a] if a == "--options" => Some(options::list()),
        [a] if a == "--print" => Some(options::combine(&serde_json::from_reader(std::io::stdin())?)?),
        _ => None,
    };
    if let Some(v) = answer {
        say(&v.to_string());
        return Ok(0);
    }
    let r = Run::read("create", args)?;
    let id = make(&r.body, &r.name, &r.platform, &r.pull, r.quiet).await?;
    write_id(&r, &id)?;
    say(&id);
    Ok(0)
}

fn write_id(r: &Run, id: &str) -> Res<()> {
    let Some(f) = &r.file else { return Ok(()) };
    let mut out = std::fs::File::create_new(f).map_err(|e| format!("--cidfile {f}: {e}"))?;
    Ok(std::io::Write::write_all(&mut out, id.as_bytes())?)
}

pub async fn run(args: &[String]) -> Res<u8> {
    match run_now(args).await {
        // Whatever goes wrong before the container's own program has a say is 125 or more.
        Err(e) => Ok(match complain(&e) {
            0 => 0,
            c if c == 127 && !e.to_string().contains("$PATH") && !e.to_string().contains("no such file or directory") => 125,
            c => c,
        }),
        ok => ok,
    }
}

async fn run_now(args: &[String]) -> Res<u8> {
    let mut r = Run::read("run", args)?;
    let (tty, stdin) = (r.body["Tty"] == true && !r.detach, r.body["AttachStdin"] == true);
    terminal::check(tty, stdin)?;
    if let Some((h, w)) = terminal::size().filter(|_| tty) {
        r.body["HostConfig"]["ConsoleSize"] = json!([h, w]);
    }
    let id = make(&r.body, &r.name, &r.platform, &r.pull, r.quiet).await?;
    write_id(&r, &id)?;
    if r.detach {
        post(&format!("/containers/{id}/start"), Value::Null).await?;
        say(&id);
        return Ok(0);
    }
    let removed = r.body["HostConfig"]["AutoRemove"] == true;
    begin(&id, tty, stdin, (r.body["AttachStdout"] == true, r.body["AttachStderr"] == true), removed, true).await
}

/// Starts a container and stays with it until it ends, or the user leaves.
pub async fn begin(id: &str, tty: bool, stdin: bool, (out, err): (bool, bool), removed: bool, start: bool) -> Res<u8> {
    // Both before the start, so that nothing it says or does is missed.
    let io = raw(&format!("/containers/{}/attach?stream=1&stdout={}&stderr={}&stdin={}", enc(id), out as u8, err as u8, stdin as u8), Value::Null).await?;
    let ended = call(Method::POST, &format!("/containers/{}/wait?condition={}", enc(id), if removed { "removed" } else { "next-exit" }), empty()).await?;
    if start {
        post(&format!("/containers/{}/start", enc(id)), Value::Null).await?;
    }
    let signals = tokio::spawn(terminal::pass_signals(id.to_owned()));
    if talk(io, tty, stdin, format!("/containers/{}/resize", enc(id))).await {
        exit(0);
    }
    let code = json_body(ended).await?["StatusCode"].as_u64().unwrap_or(125);
    signals.abort();
    // Not by returning: a thread may still wait for a key.
    exit(code as i32)
}

pub async fn start(args: &[String]) -> Res<u8> {
    let a = args::read("start", args, &["a,attach", "i,interactive", ",detach-keys="], true)?;
    if a.on("attach") || a.on("interactive") {
        let [id] = &a.rest[..] else { return Err("with -a or -i, name one container".into()) };
        let c = get(&format!("/containers/{}/json", enc(id))).await?;
        let (tty, stdin) = (c["Config"]["Tty"] == true, a.on("interactive") && c["Config"]["OpenStdin"] == true);
        terminal::check(tty, stdin)?;
        return begin(id, tty, stdin, (true, true), c["HostConfig"]["AutoRemove"] == true, true).await;
    }
    each(&a.rest, |id| async move { post(&format!("/containers/{}/start", enc(&id)), Value::Null).await.map(|()| id) }).await
}

pub async fn attach(args: &[String]) -> Res<u8> {
    let a = args::read("attach", args, &[",no-stdin", ",detach-keys=", ",sig-proxy"], true)?;
    let [id] = &a.rest[..] else { return Err("which container?".into()) };
    let c = get(&format!("/containers/{}/json", enc(id))).await?;
    if c["State"]["Running"] != true {
        return Err(format!("{id} is not running").into());
    }
    let (tty, stdin) = (c["Config"]["Tty"] == true, !a.on("no-stdin") && c["Config"]["OpenStdin"] == true);
    terminal::check(tty, stdin)?;
    if let Some((h, w)) = terminal::size().filter(|_| tty) {
        let _ = post(&format!("/containers/{}/resize?h={h}&w={w}", enc(id)), Value::Null).await;
    }
    begin(id, tty, stdin, (true, true), c["HostConfig"]["AutoRemove"] == true, false).await
}

pub async fn exec(args: &[String]) -> Res<u8> {
    let a = args::read("exec", args, &["i,interactive", "t,tty", "d,detach", ",privileged", "e,env=", ",env-file=", "w,workdir=", "u,user=", ",detach-keys="], false)?;
    let (id, command) = a.rest.split_first().filter(|r| !r.1.is_empty()).ok_or("which container, and which command? For example: cr8 exec web ls")?;
    let mut env = vec![];
    for f in a.all("env-file") {
        env.extend(env_file(&f)?);
    }
    env.extend(a.all("env").into_iter().filter_map(from_here));
    exec_in(id, command, Exec { tty: a.on("tty"), stdin: a.on("interactive"), detach: a.on("detach"), privileged: a.on("privileged"), env, dir: a.text("workdir"), user: a.text("user") }).await
}

pub struct Exec {
    pub tty: bool,
    pub stdin: bool,
    pub detach: bool,
    pub privileged: bool,
    pub env: Vec<String>,
    pub dir: String,
    pub user: String,
}

pub async fn exec_in(id: &str, command: &[String], e: Exec) -> Res<u8> {
    let (tty, stdin, shown) = (e.tty, e.stdin && !e.detach, !e.detach);
    terminal::check(tty, stdin)?;
    let mut body = json!({ "Cmd": command, "Tty": tty, "AttachStdin": stdin, "AttachStdout": shown, "AttachStderr": shown, "Detach": e.detach, "Env": e.env, "WorkingDir": e.dir, "User": e.user, "Privileged": e.privileged });
    let mut start = json!({ "Detach": e.detach, "Tty": tty });
    if let Some((h, w)) = terminal::size().filter(|_| tty) {
        (body["ConsoleSize"], start["ConsoleSize"]) = (json!([h, w]), json!([h, w]));
    }
    let made = json_body(call(Method::POST, &format!("/containers/{}/exec", enc(id)), full(body.to_string())).await?).await?;
    let id = text(&made["Id"]);
    let path = format!("/exec/{id}/start");
    if e.detach {
        return post(&path, start).await.map(|()| 0);
    }
    let io = match raw(&path, start).await {
        Ok(io) => io,
        Err(e) => return Ok(complain(&e)),
    };
    if talk(io, tty, stdin, format!("/exec/{id}/resize")).await {
        exit(0);
    }
    exit(get(&format!("/exec/{id}/json")).await?["ExitCode"].as_i64().unwrap_or(1) as i32)
}

/// Runs a program in a container with this as its input, and waits for it. What it says is the error if it fails.
pub async fn feed(id: &str, command: &[&str], user: &str, input: &[u8]) -> Res<()> {
    let body = json!({ "Cmd": command, "AttachStdin": true, "AttachStdout": true, "AttachStderr": true, "Tty": false, "User": user });
    let made = json_body(call(Method::POST, &format!("/containers/{}/exec", enc(id)), full(body.to_string())).await?).await?;
    let id = text(&made["Id"]);
    let (mut from, mut to) = tokio::io::split(raw(&format!("/exec/{id}/start"), json!({ "Detach": false, "Tty": false })).await?);
    let write = async {
        let _ = to.write_all(input).await; // when it ends early, what it said is more useful
        let _ = to.shutdown().await;
    };
    let mut said = vec![];
    let (_, read) = tokio::join!(write, from.read_to_end(&mut said));
    read?;
    match get(&format!("/exec/{id}/json")).await?["ExitCode"].as_i64() {
        Some(0) => Ok(()),
        code => {
            let mut text = vec![];
            Streams::default().add(&said, |_, d| text.extend_from_slice(d));
            Err(format!("{}: {} (code {})", command[0], String::from_utf8_lossy(&text).trim(), code.unwrap_or(-1)).into())
        }
    }
}

pub type Raw = TokioIo<hyper::upgrade::Upgraded>;

/// A request whose connection then carries input and output.
pub async fn raw(path: &str, body: Value) -> Res<Raw> {
    let io = connect().await.map_err(|e| format!("Cr8 is not running. Run: cr8 doctor ({e})"))?;
    let mut req = request(Method::POST, path, if body.is_null() { empty() } else { full(body.to_string()) })?;
    req.headers_mut().insert(header::CONNECTION, "Upgrade".parse()?);
    req.headers_mut().insert(header::UPGRADE, "tcp".parse()?);
    let mut res = checked(send(io, req).await?).await?;
    if res.status() != hyper::StatusCode::SWITCHING_PROTOCOLS {
        return Err("the engine did not open a connection".into());
    }
    Ok(TokioIo::new(hyper::upgrade::on(&mut res).await?))
}

/// Takes the engine's output apart: which stream each piece belongs to.
#[derive(Default)]
pub struct Streams {
    /// A header that has not arrived completely.
    have: Vec<u8>,
    stream: u8,
    left: usize,
}

impl Streams {
    pub fn add(&mut self, mut data: &[u8], mut each: impl FnMut(u8, &[u8])) {
        while !data.is_empty() {
            if self.left == 0 {
                let (head, rest) = data.split_at(data.len().min(8 - self.have.len()));
                self.have.extend_from_slice(head);
                data = rest;
                if let [stream, _, _, _, a, b, c, d] = self.have[..] {
                    (self.stream, self.left) = (stream, u32::from_be_bytes([a, b, c, d]) as usize);
                    self.have.clear();
                }
                continue;
            }
            let (now, rest) = data.split_at(self.left.min(data.len()));
            each(self.stream, now);
            (self.left, data) = (self.left - now.len(), rest);
        }
    }
}

/// Joins this terminal with a container until its output ends. Returns true if the user left it with Ctrl+P Ctrl+Q.
async fn talk(io: Raw, tty: bool, stdin: bool, resize: String) -> bool {
    let (mut from, mut to) = tokio::io::split(io);
    let _terminal = terminal::Terminal::raw(tty && stdin);
    if tty {
        tokio::spawn(terminal::follow_size(resize));
    }
    let output = async {
        let (mut buf, mut streams) = (vec![0u8; 32 << 10], Streams::default());
        while let Ok(n) = from.read(&mut buf).await {
            match n {
                0 => break,
                n if tty => show(1, &buf[..n]),
                n => streams.add(&buf[..n], show),
            }
        }
    };
    let input = async {
        let (mut keys, mut buf, mut asked) = (tokio::io::stdin(), vec![0u8; 16 << 10], false);
        if !stdin {
            std::future::pending::<()>().await;
        }
        loop {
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
        let _ = to.shutdown().await;
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = output => false,
        () = input => true,
    }
}

// ---- the simple ones ----

pub async fn stop(verb: &'static str, args: &[String]) -> Res<u8> {
    let a = args::read(verb, args, &["t,time=", ",timeout=time", "s,signal="], true)?;
    let query = format!("?signal={}{}", enc(&a.text("signal")), a.number::<i64>("time")?.map_or(String::new(), |t| format!("&t={t}")));
    let query = &query;
    each(&a.rest, |id| async move { post(&format!("/containers/{}/{verb}{query}", enc(&id)), Value::Null).await.map(|()| id) }).await
}

pub async fn simple(verb: &'static str, args: &[String]) -> Res<u8> {
    let a = args::read(verb, args, &[], true)?;
    each(&a.rest, |id| async move { post(&format!("/containers/{}/{verb}", enc(&id)), Value::Null).await.map(|()| id) }).await
}

pub async fn kill(args: &[String]) -> Res<u8> {
    let a = args::read("kill", args, &["s,signal="], true)?;
    let signal = &enc(a.get("signal").unwrap_or("KILL"));
    each(&a.rest, |id| async move { post(&format!("/containers/{}/kill?signal={signal}", enc(&id)), Value::Null).await.map(|()| id) }).await
}

pub async fn rm(args: &[String]) -> Res<u8> {
    let a = args::read("rm", args, &["f,force", "v,volumes", "l,link"], true)?;
    let query = &format!("?force={}&v={}", a.on("force") as u8, a.on("volumes") as u8);
    let force = a.on("force");
    each(&a.rest, |id| async move {
        match call(Method::DELETE, &format!("/containers/{}{query}", enc(&id)), empty()).await {
            Err(e) if force && e.to_string().contains("No such container") => Err(e),
            r => r.map(|_| id),
        }
    })
    .await
}

pub async fn wait(args: &[String]) -> Res<u8> {
    let a = args::read("wait", args, &[], true)?;
    each(&a.rest, |id| async move { Ok(json_body(call(Method::POST, &format!("/containers/{}/wait", enc(&id)), empty()).await?).await?["StatusCode"].to_string()) }).await
}

pub async fn rename(args: &[String]) -> Res<u8> {
    let a = args::read("rename", args, &[], true)?;
    let [from, to] = &a.rest[..] else { return Err("usage: cr8 rename CONTAINER NEW_NAME".into()) };
    post(&format!("/containers/{}/rename?name={}", enc(from), enc(to)), Value::Null).await.map(|()| 0)
}

pub async fn update(args: &[String]) -> Res<u8> {
    let a = args::read("update", args, &["m,memory=", ",memory-swap=", ",memory-reservation=", ",cpus=", "c,cpu-shares=", ",cpu-period=", ",cpu-quota=", ",cpuset-cpus=", ",cpuset-mems=", ",pids-limit=", ",blkio-weight=", ",restart="], true)?;
    let mut h = json!({});
    limits(&a, &mut h)?;
    for (option, key) in [("cpuset-cpus", "CpusetCpus"), ("cpuset-mems", "CpusetMems")] {
        if let Some(v) = a.get(option) {
            h[key] = json!(v);
        }
    }
    let h = &h;
    each(&a.rest, |id| async move { post(&format!("/containers/{}/update", enc(&id)), h.clone()).await.map(|()| id) }).await
}

pub async fn top(args: &[String]) -> Res<u8> {
    let a = args::read("top", args, &[], false)?;
    let (id, options) = a.rest.split_first().ok_or("which container?")?;
    let options = if options.is_empty() { String::new() } else { format!("?ps_args={}", enc(&options.join(" "))) };
    let v = get(&format!("/containers/{}/top{options}", enc(id))).await?;
    let cells = |v: &Value| v.as_array().into_iter().flatten().map(text).collect::<Vec<_>>();
    let mut rows = vec![cells(&v["Titles"])];
    rows.extend(v["Processes"].as_array().into_iter().flatten().map(cells));
    show(1, format::table(&rows).as_bytes());
    Ok(0)
}

pub async fn port(args: &[String]) -> Res<u8> {
    let a = args::read("port", args, &[], true)?;
    let (id, wanted) = match &a.rest[..] {
        [id] => (id, None),
        [id, port] => (id, Some(if port.contains('/') { port.clone() } else { format!("{port}/tcp") })),
        _ => return Err("usage: cr8 port CONTAINER [PORT]".into()),
    };
    let c = get(&format!("/containers/{}/json", enc(id))).await?;
    let mut lines = vec![];
    for (inside, to) in c["NetworkSettings"]["Ports"].as_object().into_iter().flatten().filter(|p| wanted.as_ref().is_none_or(|w| w == p.0)) {
        for t in to.as_array().into_iter().flatten() {
            let here = format!("{}:{}", address(&text(&t["HostIp"])), text(&t["HostPort"]));
            lines.push(if wanted.is_some() { here } else { format!("{inside} -> {here}") });
        }
    }
    if let (Some(w), true) = (&wanted, lines.is_empty()) {
        return Err(format!("{w} of {id} is not published").into());
    }
    lines.iter().for_each(|l| say(l));
    Ok(0)
}

pub async fn diff(args: &[String]) -> Res<u8> {
    let a = args::read("diff", args, &[], true)?;
    let [id] = &a.rest[..] else { return Err("which container?".into()) };
    for c in get(&format!("/containers/{}/changes", enc(id))).await?.as_array().into_iter().flatten() {
        say(&format!("{} {}", ["C", "A", "D"][c["Kind"].as_u64().unwrap_or(0).min(2) as usize], text(&c["Path"])));
    }
    Ok(0)
}

pub async fn export(args: &[String]) -> Res<u8> {
    let a = args::read("export", args, &["o,output="], true)?;
    let [id] = &a.rest[..] else { return Err("which container?".into()) };
    save_to(call(Method::GET, &format!("/containers/{}/export", enc(id)), empty()).await?, a.get("output")).await
}

pub async fn commit(args: &[String]) -> Res<u8> {
    let a = args::read("commit", args, &["a,author=", "m,message=", "c,change=", "p,pause", ",no-pause"], true)?;
    let (id, name) = match &a.rest[..] {
        [id] => (id, String::new()),
        [id, name] => (id, name.clone()),
        _ => return Err("usage: cr8 commit CONTAINER [IMAGE]".into()),
    };
    let (repo, tag) = images::split_tag(&name);
    let changes: String = a.all("change").iter().map(|c| format!("&changes={}", enc(c))).collect();
    let path = format!("/commit?container={}&repo={}&tag={}&author={}&comment={}&pause={}{changes}", enc(id), enc(&repo), enc(&tag), enc(&a.text("author")), enc(&a.text("message")), !a.on("no-pause") as u8);
    say(&text(&json_body(call(Method::POST, &path, full("{}")).await?).await?["Id"]));
    Ok(0)
}

/// A moment as the API wants it: "10m" ago, or a date.
pub fn moment(s: &str) -> Res<String> {
    let since = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).map(|d| format!("{}.{:09}", d.as_secs(), d.subsec_nanos())).unwrap_or_default();
    if s.is_empty() || s.parse::<f64>().is_ok() {
        return Ok(s.into());
    }
    if let Ok(d) = humantime::parse_duration(s) {
        return Ok(since(std::time::SystemTime::now() - d));
    }
    humantime::parse_rfc3339_weak(s).map(since).map_err(|_| format!("{s:?} is neither a time like 10m nor a date like 2026-01-31T12:00:00Z").into())
}

pub async fn logs(args: &[String]) -> Res<u8> {
    let a = args::read("logs", args, &["f,follow", "t,timestamps", "n,tail=", ",since=", ",until=", ",details", ",clear"], true)?;
    let [id] = &a.rest[..] else { return Err("which container?".into()) };
    if a.on("clear") {
        return clear_logs(id).await.map(|()| 0);
    }
    let query = format!("follow={}&timestamps={}&tail={}&since={}&until={}", a.on("follow") as u8, a.on("timestamps") as u8, enc(a.get("tail").unwrap_or("all")), moment(&a.text("since"))?, moment(&a.text("until"))?);
    read_logs(id, &query, show).await.map(|()| 0)
}

/// The end of what a container wrote, to show with a problem.
pub async fn last_lines(id: &str, lines: usize) -> String {
    let mut all = vec![];
    let _ = read_logs(id, &format!("tail={lines}"), |_, data| all.extend_from_slice(data)).await;
    String::from_utf8_lossy(&all).into_owned()
}

pub async fn clear_logs(id: &str) -> Res<()> {
    call(Method::DELETE, &format!("/containers/{}/logs", enc(id)), empty()).await.map(drop)
}

/// Passes a container's output on, piece by piece.
pub async fn read_logs(id: &str, query: &str, mut each: impl FnMut(u8, &[u8])) -> Res<()> {
    let res = call(Method::GET, &format!("/containers/{}/logs?stdout=1&stderr=1&{query}", enc(id)), empty()).await?;
    let plain = match res.headers().get(header::CONTENT_TYPE).and_then(|t| t.to_str().ok()) {
        Some(t) if t.contains("multiplexed") => false,
        _ => get(&format!("/containers/{}/json", enc(id))).await?["Config"]["Tty"] == true,
    };
    let (mut body, mut streams) = (res.into_body(), Streams::default());
    while let Some(frame) = http_body_util::BodyExt::frame(&mut body).await {
        if let Ok(data) = frame?.into_data() {
            if plain { each(1, &data) } else { streams.add(&data, &mut each) }
        }
    }
    Ok(())
}

// ---- stats ----

fn use_of(v: &Value) -> Value {
    let n = |v: &Value| v.as_f64().unwrap_or(0.0);
    let (now, old, m) = (&v["cpu_stats"], &v["precpu_stats"], &v["memory_stats"]);
    let used = n(&now["cpu_usage"]["total_usage"]) - n(&old["cpu_usage"]["total_usage"]);
    let windows = !m["privateworkingset"].is_null() || !v["num_procs"].is_null() && now["system_cpu_usage"].is_null() && v["num_procs"] != 0;
    let share = if windows {
        // Windows counts in steps of 100 ns, and does not say how much time the whole computer had.
        let at = |k: &str| v[k].as_str().and_then(|t| humantime::parse_rfc3339(t).ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_nanos() as f64 / 100.0);
        let all = (at("read") - at("preread")) * n(&v["num_procs"]);
        if all > 0.0 && at("preread") > 0.0 { used / all * 100.0 } else { 0.0 }
    } else {
        let all = n(&now["system_cpu_usage"]) - n(&old["system_cpu_usage"]);
        if all > 0.0 && used > 0.0 { used / all * n(&now["online_cpus"]).max(1.0) * 100.0 } else { 0.0 }
    };
    let cache = [&m["stats"]["inactive_file"], &m["stats"]["total_inactive_file"]].into_iter().find(|c| !c.is_null()).map_or(0.0, n);
    let (memory, limit) = if windows && !m["privateworkingset"].is_null() { (n(&m["privateworkingset"]), 0.0) } else { ((n(&m["usage"]) - cache).max(0.0), n(&m["limit"])) };
    let net = |k: &str| v["networks"].as_object().into_iter().flatten().map(|i| n(&i.1[k])).sum::<f64>();
    let disk = |op: &str, key: &str| v["blkio_stats"]["io_service_bytes_recursive"].as_array().into_iter().flatten().filter(|b| b["op"].as_str().is_some_and(|o| o.eq_ignore_ascii_case(op))).map(|b| n(&b["value"])).sum::<f64>() + n(&v["storage_stats"][key]);
    let name = text(&v["name"]).trim_start_matches('/').to_owned();
    json!({ "Container": id(&v["id"], false), "ID": id(&v["id"], false), "Name": name, "CPUPerc": format!("{share:.2}%"), "MemUsage": if limit > 0.0 { format!("{} / {}", binary(memory), binary(limit)) } else { binary(memory) },
        "MemPerc": format!("{:.2}%", if limit > 0.0 { memory / limit * 100.0 } else { 0.0 }), "NetIO": format!("{} / {}", size(net("rx_bytes")), size(net("tx_bytes"))),
        "BlockIO": format!("{} / {}", size(disk("read", "read_size_bytes")), size(disk("write", "write_size_bytes"))), "PIDs": plain_number(&v["pids_stats"]["current"]) })
}

fn plain_number(v: &Value) -> String {
    v.as_u64().unwrap_or(0).to_string()
}

pub async fn stats(args: &[String]) -> Res<u8> {
    let a = args::read("stats", args, &["a,all", ",no-stream", ",no-trunc", ",format="], true)?;
    stats_of(&a.rest, a.on("all"), a.on("no-stream"), a.get("format")).await
}

pub async fn stats_of(wanted: &[String], all: bool, once: bool, format: Option<&str>) -> Res<u8> {
    let columns = [("CONTAINER ID", "ID"), ("NAME", "Name"), ("CPU %", "CPUPerc"), ("MEM USAGE / LIMIT", "MemUsage"), ("MEM %", "MemPerc"), ("NET I/O", "NetIO"), ("BLOCK I/O", "BlockIO"), ("PIDS", "PIDs")];
    loop {
        let ids = if wanted.is_empty() {
            get(&format!("/containers/json?all={}", all as u8)).await?.as_array().into_iter().flatten().map(|c| text(&c["Id"])).collect()
        } else {
            wanted.to_vec()
        };
        // All at once, because each takes a moment to measure.
        let tasks: Vec<_> = ids.iter().map(|id| { let path = format!("/containers/{}/stats?stream=0", enc(id)); tokio::spawn(async move { get(&path).await }) }).collect();
        let mut rows = vec![];
        for t in tasks {
            match t.await? {
                Ok(v) => rows.push(use_of(&v)),
                Err(_) if wanted.is_empty() => {} // gone since the list was made
                Err(e) => return Err(e),
            }
        }
        let out = format::list(&rows, &columns, format)?;
        if once {
            show(1, out.as_bytes());
            return Ok(0);
        }
        show(1, format!("\x1b[H\x1b[J{out}").as_bytes());
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

// ---- cp ----

/// "web:/etc/hosts" as container and path. A Windows drive is not a container.
fn place(s: &str) -> Option<(&str, &str)> {
    s.split_once(':').filter(|(c, _)| !c.is_empty() && !c.contains(['/', '\\', '.']) && !(cfg!(windows) && c.len() == 1))
}

pub async fn cp(args: &[String]) -> Res<u8> {
    // "-" is a place here, not an option.
    let a = args::read("cp", args, &["a,archive", "L,follow-link", "q,quiet"], true)?;
    let [from, to] = &a.rest[..] else { return Err("usage: cr8 cp CONTAINER:FROM TO, or cr8 cp FROM CONTAINER:TO".into()) };
    match (place(from), place(to)) {
        (Some((c, path)), None) => copy_out(c, path, to, a.on("follow-link")).await,
        (None, Some((c, path))) => copy_in(from, c, path, a.on("archive"), a.on("follow-link")).await,
        (Some(_), Some(_)) => Err("copying from one container to another is not possible; copy to a folder in between".into()),
        (None, None) => Err("one side has to be a container, like web:/etc/hosts".into()),
    }?;
    Ok(0)
}

/// What is at a path in a container. None: nothing.
async fn look(c: &str, path: &str) -> Res<Option<Value>> {
    let io = connect().await?;
    let res = send(io, request(Method::HEAD, &format!("/containers/{}/archive?path={}", enc(c), enc(path)), empty())?).await?;
    if res.status() == hyper::StatusCode::NOT_FOUND {
        // The container itself may be what is missing.
        get(&format!("/containers/{}/json", enc(c))).await?;
        return Ok(None);
    }
    let head = res.headers().get("X-Docker-Container-Path-Stat").and_then(|h| h.to_str().ok()).ok_or_else(|| format!("{path}: {}", res.status()))?;
    Ok(Some(serde_json::from_slice(&base64_decode(head)?)?))
}

fn is_folder(stat: &Value) -> bool {
    stat["mode"].as_u64().unwrap_or(0) & 1 << 31 != 0
}

/// "/a/b/." means what is in the folder, not the folder itself.
fn contents(path: &str) -> bool {
    path == "." || path.ends_with("/.") || path.ends_with("\\.")
}

async fn copy_out(c: &str, path: &str, to: &str, follow: bool) -> Res<()> {
    let mut path = path.to_owned();
    let stat = look(c, &path).await?.ok_or_else(|| format!("there is no {path} in {c}"))?;
    if follow && stat["linkTarget"].as_str().is_some_and(|t| !t.is_empty()) {
        path = text(&stat["linkTarget"]);
    }
    let res = call(Method::GET, &format!("/containers/{}/archive?path={}", enc(c), enc(&path)), empty()).await?;
    if to == "-" {
        return save_to(res, None).await.map(drop);
    }
    let target = Path::new(to);
    let folder = is_folder(&stat);
    // What the first name in the archive becomes.
    let base = if target.is_dir() {
        if contents(&path) { target.to_owned() } else { target.join(Path::new(path.trim_end_matches('/')).file_name().unwrap_or_default()) }
    } else if to.ends_with(['/', std::path::MAIN_SEPARATOR]) && !folder {
        return Err(format!("{to} is not a folder").into());
    } else {
        target.to_owned()
    };
    if base.is_file() && folder {
        return Err(format!("{} is a file, but {path} is a folder", base.display()).into());
    }
    if !base.parent().is_none_or(|p| p.as_os_str().is_empty() || p.is_dir()) {
        return Err(format!("the folder {} does not exist", base.parent().unwrap().display()).into());
    }
    let reader = build::Reader::new(res);
    let named = !contents(&path) && !path.trim_end_matches('/').is_empty();
    tokio::task::spawn_blocking(move || unpack(reader, &base, named)).await?
}

/// Unpacks an archive into `base`. `named`: its names begin with the folder's, which `base` stands for.
/// Nothing in it can lead anywhere else.
fn unpack(from: impl std::io::Read, base: &Path, named: bool) -> Res<()> {
    let mut archive = tar::Archive::new(from);
    let inside = |p: &Path| -> Res<PathBuf> {
        let mut parts = p.components().filter(|c| *c != Component::CurDir && *c != Component::RootDir);
        if named {
            parts.next();
        }
        let mut out = base.to_owned();
        for c in parts {
            let Component::Normal(n) = c else { return Err(format!("the archive has a bad name: {}", p.display()).into()) };
            // A link that came with the archive must not be walked through.
            if out != base && out.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                return Err(format!("the archive leads through a link: {}", p.display()).into());
            }
            out.push(n);
        }
        Ok(out)
    };
    let mut folders = vec![];
    for entry in archive.entries()? {
        let mut entry = entry?;
        let to = inside(&entry.path()?)?;
        let kind = entry.header().entry_type();
        if kind.is_hard_link() {
            let from = inside(&entry.link_name()?.ok_or("a link without a target")?)?;
            let _ = std::fs::remove_file(&to);
            std::fs::hard_link(&from, &to).or_else(|_| std::fs::copy(&from, &to).map(drop))?;
        } else if kind.is_dir() {
            std::fs::create_dir_all(&to)?;
            folders.push((to, entry.header().mode().unwrap_or(0o755)));
        } else if kind.is_file() || kind.is_symlink() || kind.is_contiguous() {
            if let Some(p) = to.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(p)?;
            }
            if to.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
                std::fs::remove_file(&to)?;
            }
            entry.unpack(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        }
    }
    // Last, because a folder may not allow writing.
    #[cfg(unix)]
    for (f, mode) in folders.iter().rev() {
        std::fs::set_permissions(f, std::os::unix::fs::PermissionsExt::from_mode(mode & 0o7777))?;
    }
    drop(folders);
    Ok(())
}

async fn copy_in(from: &str, c: &str, path: &str, archive: bool, follow: bool) -> Res<()> {
    let put = |p: &str| format!("/containers/{}/archive?path={}&noOverwriteDirNonDir=true", enc(c), enc(p));
    if from == "-" {
        call(Method::PUT, &put(path), build::upload(|out| std::io::copy(&mut std::io::stdin().lock(), out).map(drop))).await?;
        return Ok(());
    }
    let source = whole_path(Path::new(from))?;
    let source = if follow { source.canonicalize()? } else { source };
    let folder = std::fs::metadata(&source).or_else(|_| source.symlink_metadata()).map_err(|e| format!("{from}: {e}"))?.is_dir();
    let mut path = path.to_owned();
    let mut there = look(c, &path).await?;
    if let Some(t) = there.as_ref().and_then(|s| s["linkTarget"].as_str()).filter(|t| !t.is_empty()) {
        path = t.to_owned();
        there = look(c, &path).await?;
    }
    let own = source.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let (into, name) = match &there {
        Some(s) if is_folder(s) => (path.clone(), if contents(from) { String::new() } else { own }),
        Some(_) if folder => return Err(format!("{path} in {c} is a file, but {from} is a folder").into()),
        None if path.ends_with('/') && !folder => return Err(format!("there is no folder {path} in {c}").into()),
        _ => {
            let p = path.trim_end_matches('/');
            let (dir, name) = p.rsplit_once('/').unwrap_or(("", p));
            (if dir.is_empty() { "/".into() } else { dir.to_owned() }, name.to_owned())
        }
    };
    let body = build::upload(move |out| {
        let mut tar = build::archive(out);
        build::add(&mut tar, &source, Path::new(&name), archive, &|_, _| true)?;
        tar.into_inner().map(drop)
    });
    call(Method::PUT, &put(&into), body).await.map(drop)
}

// ---- everything at once ----

pub async fn prune(args: &[String]) -> Res<u8> {
    let a = args::read("container prune", args, &["f,force", ",filter="], true)?;
    if !a.on("force") && !terminal::ask("This deletes all stopped containers. Go on?") {
        return Ok(1);
    }
    let v = json_body(call(Method::POST, &format!("/containers/prune?filters={}", filters(&a.all("filter"))?), empty()).await?).await?;
    deleted("Containers", &v["ContainersDeleted"], &v["SpaceReclaimed"]);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &str) -> Res<Run> {
        Run::read("run", &s.split(' ').map(str::to_owned).collect::<Vec<_>>())
    }

    #[test]
    fn run_options() {
        let b = run("-dit --rm -p80 -p 127.0.0.1:8080:80/udp -e A=b=c -v vol:/y:ro -m 64m --name=n --restart on-failure:3 --ulimit nofile=1:2 --network a --network-alias z img:1 sh -c -x").unwrap();
        assert_eq!((b.detach, b.name.as_str(), &b.body["Cmd"], &b.body["Image"]), (true, "n", &json!(["sh", "-c", "-x"]), &json!("img:1")));
        let h = &b.body["HostConfig"];
        assert_eq!(h["PortBindings"], json!({ "80/tcp": [{ "HostIp": "", "HostPort": "" }], "80/udp": [{ "HostIp": "127.0.0.1", "HostPort": "8080" }] }));
        assert_eq!((&h["Memory"], &h["Binds"], &h["RestartPolicy"]["MaximumRetryCount"], &h["AutoRemove"]), (&json!(64 << 20), &json!(["vol:/y:ro"]), &json!(3), &json!(true)));
        assert_eq!((&b.body["OpenStdin"], &b.body["AttachStdin"], &b.body["Env"]), (&json!(true), &json!(false), &json!(["A=b=c"])));
        assert_eq!((&h["Ulimits"], &b.body["NetworkingConfig"]), (&json!([{ "Name": "nofile", "Soft": 1, "Hard": 2 }]), &json!({ "EndpointsConfig": { "a": { "Aliases": ["z"] } } })));
        for wrong in ["-it", "-v", "-m lots img", "-x img", "-p 0 img", "-p a:b img", "-p 1-2:1-3 img", "--restart sometimes img", "--ulimit x img", "--mount type=bind,dst=/x img"] {
            assert!(run(wrong).is_err(), "{wrong}");
        }
        assert_eq!(publish("80-81:90-91").unwrap(), [("90/tcp".to_owned(), json!({ "HostIp": "", "HostPort": "80" })), ("91/tcp".to_owned(), json!({ "HostIp": "", "HostPort": "81" }))]);
        #[cfg(windows)]
        assert_eq!(volume_parts(r"C:\a:C:\b:ro"), [r"C:\a", r"C:\b", "ro"]);
        assert_eq!(mount("type=tmpfs,target=/t,tmpfs-size=1m,tmpfs-mode=1777").unwrap(), json!({ "Type": "tmpfs", "Target": "/t", "TmpfsOptions": { "SizeBytes": 1 << 20, "Mode": 0o1777 } }));
    }

    #[test]
    fn port_texts() {
        let p = json!([{ "PrivatePort": 80, "Type": "tcp", "IP": "0.0.0.0", "PublicPort": 8080 }, { "PrivatePort": 80, "Type": "tcp", "IP": "::", "PublicPort": 8080 }, { "PrivatePort": 9, "Type": "udp" }]);
        assert_eq!(ports(&p), "9/udp, 0.0.0.0:8080->80/tcp, [::]:8080->80/tcp");
        assert_eq!((bytes("64m"), bytes("1GB"), bytes("5"), bytes("1.5g"), bytes("m")), (Some(64 << 20), Some(1 << 30), Some(5), Some(3 << 29), None));
    }

    #[test]
    fn streams_come_apart() {
        let (mut s, mut out) = (Streams::default(), vec![]);
        for piece in [&[1, 0, 0, 0, 0, 0][..], &[0, 3, b'a'], &[b'b', b'c', 2, 0, 0, 0, 0, 0, 0, 1], b"x"] {
            s.add(piece, |n, d| out.push((n, d.to_vec())));
        }
        assert_eq!(out, [(1, b"a".to_vec()), (1, b"bc".to_vec()), (2, b"x".to_vec())]);
    }

    #[test]
    fn archives_stay_where_they_belong() {
        let dir = std::env::temp_dir().join(format!("cr8-cp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pack = |list: &[(&str, tar::EntryType, &str)]| {
            let mut t = tar::Builder::new(vec![]);
            for (name, kind, link) in list {
                let mut h = tar::Header::new_gnu();
                h.set_entry_type(*kind);
                h.set_mode(0o755);
                h.set_size(0);
                h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
                if !link.is_empty() {
                    h.set_link_name(link).unwrap();
                }
                h.set_cksum();
                t.append(&h, &[][..]).unwrap();
            }
            t.into_inner().unwrap()
        };
        use tar::EntryType as T;
        unpack(&pack(&[("d/", T::Directory, ""), ("d/f", T::Regular, "")])[..], &dir.join("new"), true).unwrap();
        assert!(dir.join("new/f").is_file());
        unpack(&pack(&[("./", T::Directory, ""), ("./f", T::Regular, "")])[..], &dir.join("new/sub"), false).unwrap();
        assert!(dir.join("new/sub/f").is_file());
        assert!(unpack(&pack(&[("d/", T::Directory, ""), ("d/../../up", T::Regular, "")])[..], &dir.join("a"), true).is_err());
        #[cfg(unix)]
        assert!(unpack(&pack(&[("d/", T::Directory, ""), ("d/l", T::Symlink, "/tmp"), ("d/l/x", T::Regular, "")])[..], &dir.join("b"), true).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
