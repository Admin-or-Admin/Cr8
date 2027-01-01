//! Reads compose files into one plain form: every short way of writing something becomes the long one, paths are
//! complete, and several files are merged.
use super::{env::{self, Env}, yaml::{self, OVERRIDE, RESET}};
use crate::{Res, cli::{containers::{publish, volume_parts, whole_path}, text}};
use serde_json::{Map, Value, json};
use std::{collections::{BTreeMap, BTreeSet}, io::Read, path::{Path, PathBuf}};

#[derive(Default)]
pub struct Project {
    pub name: String,
    pub dir: PathBuf,
    pub files: Vec<PathBuf>,
    pub services: BTreeMap<String, Value>,
    /// Those that a profile keeps out for now.
    pub asleep: BTreeMap<String, Value>,
    pub networks: BTreeMap<String, Value>,
    pub volumes: BTreeMap<String, Value>,
    pub secrets: BTreeMap<String, Value>,
    pub configs: BTreeMap<String, Value>,
    pub env: Env,
    /// Cr8's Windows engine has one network, `nat`, which stands for all others.
    pub only_nat: bool,
}

/// What was typed before the command: -f, -p and so on.
#[derive(Default)]
pub struct Wish {
    pub files: Vec<String>,
    pub name: Option<String>,
    pub dir: Option<String>,
    pub env_files: Vec<String>,
    pub profiles: Vec<String>,
}

const NAMES: [&str; 4] = ["compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"];

/// The compose files that are meant. Empty: there is none.
fn find(wish: &Wish) -> Res<Vec<PathBuf>> {
    if !wish.files.is_empty() {
        return wish.files.iter().map(|f| if f == "-" { Ok("-".into()) } else { whole_path(Path::new(f)) }).collect();
    }
    if let Ok(list) = std::env::var("COMPOSE_FILE")
        && !list.is_empty()
    {
        let separator = std::env::var("COMPOSE_PATH_SEPARATOR").unwrap_or(if cfg!(windows) { ";" } else { ":" }.into());
        return list.split(&separator).map(|f| whole_path(Path::new(f))).collect();
    }
    let here = whole_path(Path::new(wish.dir.as_deref().unwrap_or(".")))?;
    for dir in here.ancestors() {
        if let Some(file) = NAMES.iter().map(|n| dir.join(n)).find(|f| f.is_file()) {
            let more = NAMES.iter().map(|n| n.replace(".y", ".override.y")).map(|n| dir.join(n)).find(|f| f.is_file());
            return Ok([Some(file), more].into_iter().flatten().collect());
        }
        if wish.dir.is_some() {
            break;
        }
    }
    Ok(vec![])
}

/// A name that can be part of the names of containers.
fn plain_name(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-".contains(*c)).collect::<String>().trim_start_matches(['_', '-']).to_owned()
}

/// `needed`: without a file there is nothing to do. Otherwise a name is enough.
pub fn load(wish: &Wish, needed: bool) -> Res<Project> {
    let files = find(wish)?;
    let dir = match (&wish.dir, files.first()) {
        (Some(d), _) => whole_path(Path::new(d))?,
        (None, Some(f)) if f != Path::new("-") => f.parent().unwrap_or(Path::new("/")).to_owned(),
        _ => std::env::current_dir()?,
    };
    let mut env = Env::default();
    let given: Vec<String> = if wish.env_files.is_empty() { std::env::var("COMPOSE_ENV_FILES").map(|l| l.split(',').map(str::to_owned).collect()).unwrap_or_default() } else { wish.env_files.clone() };
    if given.is_empty() {
        if dir.join(".env").is_file() {
            env.read(&dir.join(".env"))?;
        }
    } else {
        for f in &given {
            env.read(Path::new(f))?;
        }
    }
    let name = wish.name.clone().or_else(|| env.get("COMPOSE_PROJECT_NAME").filter(|n| !n.is_empty()));
    if let Some(n) = &name
        && plain_name(n) != *n
    {
        return Err(format!("the project name {n:?} may only have small letters, digits, - and _").into());
    }
    if files.is_empty() {
        if needed || name.is_none() {
            return Err("there is no compose.yaml here or in a folder above. Name one with -f".into());
        }
        return Ok(Project { name: name.unwrap(), dir, env, ..Default::default() });
    }
    let mut all = Value::Null;
    for f in &files {
        all = merge(all, read_file(f, &dir, &env, &mut vec![])?, "");
    }
    env.warn();
    clean(&mut all);
    let title = text(&all["name"]);
    let name = name.or_else(|| Some(plain_name(&title)).filter(|n| !n.is_empty())).unwrap_or_else(|| plain_name(&dir.file_name().unwrap_or_default().to_string_lossy()));
    if name.is_empty() {
        return Err("this folder's name cannot be a project's name. Choose one with -p".into());
    }
    let table = |k: &str| -> BTreeMap<String, Value> { all[k].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), if v.is_null() { json!({}) } else { v.clone() })).collect() };
    let mut p = Project { name, dir, files, services: table("services"), asleep: BTreeMap::new(), networks: table("networks"), volumes: table("volumes"), secrets: table("secrets"), configs: table("configs"), env, only_nat: false };
    if p.services.is_empty() && needed {
        return Err("the compose file has no services".into());
    }
    let mut profiles: Vec<String> = wish.profiles.clone();
    if profiles.is_empty() {
        profiles.extend(p.env.get("COMPOSE_PROFILES").unwrap_or_default().split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()));
    }
    let on = |s: &Value| s["profiles"].as_array().is_none_or(|l| l.is_empty() || l.iter().any(|x| profiles.iter().any(|p| p == "*" || x == p)));
    (p.services, p.asleep) = std::mem::take(&mut p.services).into_iter().partition(|(_, s)| on(s));
    p.check()?;
    Ok(p)
}

fn read_file(file: &Path, dir: &Path, env: &Env, seen: &mut Vec<PathBuf>) -> Res<Value> {
    let shown = file.display();
    if seen.iter().any(|s| s == file) {
        return Err(format!("{shown} includes itself").into());
    }
    seen.push(file.to_owned());
    let mut raw = String::new();
    if file == Path::new("-") {
        std::io::stdin().lock().read_to_string(&mut raw)?;
    } else {
        raw = std::fs::read_to_string(file).map_err(|e| format!("{shown}: {e}"))?;
    }
    let mut v = yaml::read(&raw).map_err(|e| format!("{shown}: {e}"))?;
    if v.is_null() {
        v = json!({});
    }
    if !v.is_object() {
        return Err(format!("{shown} is not a compose file").into());
    }
    env.fill_all(&mut v, "").map_err(|e| format!("{shown}: {e}"))?;
    for k in v.as_object().unwrap().keys() {
        if !["version", "name", "services", "networks", "volumes", "secrets", "configs", "include"].contains(&k.as_str()) && !k.starts_with("x-") {
            return Err(format!("{shown}: {k:?} is not known at the top of a compose file").into());
        }
    }
    let names: Vec<String> = v["services"].as_object().into_iter().flatten().map(|s| s.0.clone()).collect();
    let mut services = Map::new();
    for n in names {
        services.insert(n.clone(), service(&v["services"], &n, file, dir, env, &mut vec![]).map_err(|e| format!("{shown}: service {n}: {e}"))?);
    }
    v["services"] = Value::Object(services);
    for kind in ["secrets", "configs"] {
        for (_, s) in v[kind].as_object_mut().into_iter().flatten() {
            if let Some(f) = s["file"].as_str() {
                s["file"] = json!(path(f, dir)?);
            }
        }
    }
    for i in list(&v["include"]) {
        let i = if i.is_string() { json!({ "path": i }) } else { i };
        let paths = list(&i["path"]).iter().map(|p| path(&text(p), dir)).collect::<Res<Vec<_>>>()?;
        let first = PathBuf::from(paths.first().ok_or("include needs a path")?);
        let below = match i["project_directory"].as_str() {
            Some(d) => PathBuf::from(path(d, dir)?),
            None => first.parent().unwrap_or(dir).to_owned(),
        };
        let mut its = env.clone();
        let files: Vec<PathBuf> = list(&i["env_file"]).iter().map(|f| path(&text(f), dir).map(PathBuf::from)).collect::<Res<_>>()?;
        let own = below.join(".env");
        for f in if files.is_empty() && own.is_file() && below != dir { vec![own] } else { files } {
            let mut more = Env::default();
            more.read(&f)?;
            for (k, v) in more.files {
                its.files.entry(k).or_insert(v);
            }
        }
        let mut other = Value::Null;
        for p in &paths {
            other = merge(other, read_file(Path::new(p), &below, &its, seen)?, "");
        }
        its.warn();
        other.as_object_mut().map(|o| o.remove("name"));
        for kind in ["services", "networks", "volumes", "secrets", "configs"] {
            for (k, x) in other[kind].as_object().into_iter().flatten() {
                if !v[kind][k].is_null() && v[kind][k] != *x {
                    return Err(format!("{shown}: {k} is also in {}, which it includes", first.display()).into());
                }
                v[kind][k] = x.clone();
            }
        }
    }
    v.as_object_mut().unwrap().remove("include");
    seen.pop();
    Ok(v)
}

/// One service in its long form, with what it extends.
fn service(all: &Value, name: &str, file: &Path, dir: &Path, env: &Env, seen: &mut Vec<(PathBuf, String)>) -> Res<Value> {
    if seen.iter().any(|s| s.0 == file && s.1 == name) {
        return Err(format!("{name} extends itself").into());
    }
    seen.push((file.to_owned(), name.to_owned()));
    let mut own = normal(all.get(name).ok_or_else(|| format!("there is no service {name}"))?, dir)?;
    let extends = own.as_object_mut().and_then(|o| o.remove("extends")).unwrap_or_default();
    if extends.is_null() {
        return Ok(own);
    }
    let from = if extends.is_string() { text(&extends) } else { text(&extends["service"]) };
    let mut base = match extends["file"].as_str() {
        None => service(all, &from, file, dir, env, seen)?,
        Some(f) => {
            let f = PathBuf::from(path(f, dir)?);
            let mut other = yaml::read(&std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?).map_err(|e| format!("{}: {e}", f.display()))?;
            env.fill_all(&mut other, "")?;
            let below = f.parent().unwrap_or(dir).to_owned();
            service(&other["services"], &from, &f, &below, env, seen)?
        }
    };
    base.as_object_mut().map(|b| b.remove("profiles"));
    Ok(merge(base, own, "services.x"))
}

// ---- the long form of everything ----

pub fn list(v: &Value) -> Vec<Value> {
    match v {
        Value::Null => vec![],
        Value::Array(a) => a.clone(),
        v => vec![v.clone()],
    }
}

fn strings(v: &Value) -> Res<Value> {
    let l = list(v);
    match l.iter().find(|x| !x.is_string()) {
        Some(x) => Err(format!("{x} should be a simple text").into()),
        None => Ok(json!(l)),
    }
}

/// "a=b" lines or a map, as a map. A name without a value stays without one.
fn table(v: &Value) -> Res<Value> {
    match v {
        Value::Array(a) => Ok(Value::Object(a.iter().map(text).map(|s| s.split_once('=').map_or((s.clone(), Value::Null), |(k, v)| (k.to_owned(), json!(v)))).collect())),
        Value::Object(o) => match o.iter().find(|x| x.1.is_object() || x.1.is_array()) {
            Some((k, _)) => Err(format!("{k} should be a simple text").into()),
            None => Ok(v.clone()),
        },
        Value::Null => Ok(json!({})),
        _ => Err("should be a list or a map".into()),
    }
}

pub fn path(p: &str, dir: &Path) -> Res<String> {
    let p = match (p.strip_prefix('~'), std::env::home_dir()) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => home.join(rest.trim_start_matches(['/', '\\'])),
        _ => PathBuf::from(p),
    };
    Ok(whole_path(&dir.join(p))?.to_string_lossy().into_owned())
}

/// Takes a command line apart as a shell would.
pub fn split(s: &str) -> Res<Vec<String>> {
    split_as(s, true)
}

/// `escapes`: whether \ protects the next character, or is one like any other, as in Windows paths.
pub fn split_as(s: &str, escapes: bool) -> Res<Vec<String>> {
    let (mut out, mut word, mut open, mut quote) = (vec![], String::new(), false, None);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') if escapes => match chars.next() {
                Some(c @ ('"' | '\\' | '$' | '`')) => word.push(c),
                Some(c) => word.extend(['\\', c]),
                None => {}
            },
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => (quote, open) = (Some(c), true),
            (None, '\\') if escapes => {
                word.extend(chars.next().filter(|c| *c != '\n'));
                open = true;
            }
            (None, c) if c.is_whitespace() => {
                if open {
                    out.push(std::mem::take(&mut word));
                }
                open = false;
            }
            (None, c) => {
                word.push(c);
                open = true;
            }
        }
    }
    if quote.is_some() {
        return Err(format!("a quote is missing in {s:?}").into());
    }
    if open {
        out.push(word);
    }
    Ok(out)
}

pub fn is_on(v: &Value) -> bool {
    matches!(v.as_str().unwrap_or("").to_lowercase().as_str(), "true" | "yes" | "on" | "y" | "1") || *v == true
}

/// "1m30s" and "1.5s" in nanoseconds.
pub fn duration(s: &str) -> Res<u64> {
    let wrong = || format!("{s:?} is not a time like 30s or 1m30s");
    let (mut out, mut rest) = (0.0, s.trim());
    if rest == "0" {
        return Ok(0);
    }
    if rest.is_empty() {
        return Err(wrong().into());
    }
    while !rest.is_empty() {
        let at = rest.find(|c: char| !c.is_ascii_digit() && c != '.').ok_or_else(wrong)?;
        let n: f64 = rest[..at].parse().map_err(|_| wrong())?;
        rest = &rest[at..];
        let end = rest.find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len());
        out += n * match &rest[..end] {
            "ns" => 1.0,
            "us" | "µs" => 1e3,
            "ms" => 1e6,
            "s" => 1e9,
            "m" => 60e9,
            "h" => 3600e9,
            "d" => 86400e9,
            _ => return Err(wrong().into()),
        };
        rest = &rest[end..];
    }
    Ok(out as u64)
}

fn port(v: &Value) -> Res<Vec<Value>> {
    if v.is_object() {
        if v["target"].is_null() {
            return Err("a port needs a target".into());
        }
        let long = [text(&v["host_ip"]), text(&v["published"]), text(&v["target"])];
        let spec = match (long[0].is_empty(), long[1].is_empty()) {
            (true, true) => long[2].clone(),
            (true, false) => format!("{}:{}", long[1], long[2]),
            _ => format!("{}:{}:{}", if long[0].contains(':') { format!("[{}]", long[0]) } else { long[0].clone() }, long[1], long[2]),
        };
        return port(&json!(format!("{spec}/{}", v["protocol"].as_str().unwrap_or("tcp"))));
    }
    Ok(publish(&text(v))?.into_iter().map(|(inside, to)| {
        let (target, protocol) = inside.split_once('/').unwrap_or((&inside, "tcp"));
        let mut p = json!({ "target": target, "protocol": protocol });
        for (k, from) in [("published", "HostPort"), ("host_ip", "HostIp")] {
            if to[from] != "" {
                p[k] = to[from].clone();
            }
        }
        p
    }).collect())
}

fn volume(v: &Value, dir: &Path) -> Res<Value> {
    let here = |s: &str| s.starts_with(['.', '/', '~', '\\']) || cfg!(windows) && s.as_bytes().get(1) == Some(&b':');
    let mut out = match v {
        Value::Object(_) => v.clone(),
        v => {
            let s = text(v);
            let p = volume_parts(&s);
            match &p[..] {
                [target] => json!({ "type": "volume", "target": target }),
                [source, target, more @ ..] if more.len() < 2 => {
                    let mut m = json!({ "type": if here(source) { "bind" } else { "volume" }, "source": source, "target": target });
                    for option in more.iter().flat_map(|m| m.split(',')) {
                        match option {
                            "ro" => m["read_only"] = json!("true"),
                            "nocopy" => m["volume"]["nocopy"] = json!("true"),
                            "z" | "Z" => m["bind"]["selinux"] = json!(option),
                            "shared" | "slave" | "private" | "rshared" | "rslave" | "rprivate" => m["bind"]["propagation"] = json!(option),
                            _ => {} // rw, cached and so on change nothing here
                        }
                    }
                    m
                }
                _ => return Err(format!("volume {s:?}: write it like name:/path or ./folder:/path").into()),
            }
        }
    };
    if out["target"].as_str().is_none_or(str::is_empty) {
        return Err("a volume needs a target".into());
    }
    let target = text(&out["target"]);
    out["target"] = json!(if target.len() > 1 { target.trim_end_matches('/') } else { &target });
    if out["type"].is_null() {
        out["type"] = json!("volume");
    }
    if out["type"] == "bind" {
        out["source"] = json!(path(out["source"].as_str().ok_or("a bind mount needs a source")?, dir)?);
    }
    Ok(out)
}

/// The fields a service may have. Those that Cr8 does not use yet are told apart in `unused`.
const TEXTS: &[&str] = &[
    "image", "container_name", "hostname", "domainname", "user", "working_dir", "stop_signal", "platform", "pull_policy", "network_mode", "pid", "ipc", "uts", "userns_mode", "cgroup", "cgroup_parent", "runtime", "isolation", "mac_address", "restart",
    "stop_grace_period", "mem_limit", "memswap_limit", "mem_reservation", "cpus", "cpu_shares", "cpu_quota", "cpu_period", "cpuset", "cpu_count", "cpu_percent", "pids_limit", "shm_size", "oom_score_adj", "scale", "mem_swappiness",
    "init", "privileged", "read_only", "tty", "stdin_open", "oom_kill_disable", "attach",
];
const LISTS: &[&str] = &["tmpfs", "dns", "dns_search", "dns_opt", "cap_add", "cap_drop", "devices", "security_opt", "group_add", "profiles", "volumes_from", "links", "external_links", "expose", "device_cgroup_rules"];
const TABLES: &[&str] = &["environment", "labels", "sysctls", "annotations", "storage_opt"];
const UNUSED: &[&str] = &["post_start", "pre_stop", "credential_spec", "blkio_config", "label_file", "use_api_socket"];

fn normal(s: &Value, dir: &Path) -> Res<Value> {
    let Some(s) = s.as_object() else { return Err("a service needs at least an image or a build".into()) };
    let mut out = Map::new();
    for (k, v) in s {
        if k.starts_with("x-") {
            continue;
        }
        if v.get(RESET).is_some() {
            out.insert(k.clone(), v.clone());
            continue;
        }
        let (over, v) = v.get(OVERRIDE).map_or((false, v), |v| (true, v));
        let v = field(k, v, dir).map_err(|e| format!("{k}: {e}"))?;
        let v = if over { json!({ OVERRIDE: v }) } else { v };
        out.insert(k.clone(), v);
    }
    Ok(Value::Object(out))
}

fn field(k: &str, v: &Value, dir: &Path) -> Res<Value> {
    Ok(match k {
        _ if TEXTS.contains(&k) => match v {
            Value::Array(_) | Value::Object(_) => return Err("should be a simple text".into()),
            v => v.clone(),
        },
        _ if LISTS.contains(&k) => strings(v)?,
        _ if TABLES.contains(&k) => table(v)?,
        "extends" | "logging" => v.clone(),
        "develop" => {
            let mut d = v.clone();
            for w in d["watch"].as_array_mut().into_iter().flatten() {
                w["path"] = json!(path(w["path"].as_str().ok_or("watch needs a path")?, dir)?);
            }
            d
        }
        "gpus" => v.clone(),
        "command" | "entrypoint" => match v {
            Value::String(s) => json!(split(s)?),
            Value::Null => Value::Null,
            v => strings(v)?,
        },
        "extra_hosts" => match v {
            Value::Object(o) => json!(o.iter().flat_map(|(h, ip)| list(ip).into_iter().map(move |ip| format!("{h}:{}", text(&ip)))).collect::<Vec<_>>()),
            v => json!(list(v).iter().map(|h| { let h = text(h); if h.contains('=') { h.replacen('=', ":", 1) } else { h } }).collect::<Vec<_>>()),
        },
        "ports" => json!(list(v).iter().map(port).collect::<Res<Vec<_>>>()?.concat()),
        "volumes" => json!(list(v).iter().map(|v| volume(v, dir)).collect::<Res<Vec<_>>>()?),
        "env_file" => json!(list(v).iter().map(|f| {
            let f = if f.is_object() { f.clone() } else { json!({ "path": f }) };
            Ok(json!({ "path": path(&text(&f["path"]), dir)?, "required": f["required"].is_null() || is_on(&f["required"]), "format": f["format"] }))
        }).collect::<Res<Vec<_>>>()?),
        "networks" => match v {
            Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), if v.is_null() { json!({}) } else { v.clone() })).collect()),
            v => Value::Object(list(v).iter().map(|n| (text(n), json!({}))).collect()),
        },
        "depends_on" => match v {
            Value::Object(o) => Value::Object(o.iter().map(|(k, d)| (k.clone(), json!({ "condition": d["condition"].as_str().unwrap_or("service_started"), "restart": is_on(&d["restart"]), "required": d["required"].is_null() || is_on(&d["required"]) }))).collect()),
            v => Value::Object(list(v).iter().map(|n| (text(n), json!({ "condition": "service_started", "restart": false, "required": true }))).collect()),
        },
        "secrets" | "configs" => json!(list(v).iter().map(|s| if s.is_object() { s.clone() } else { json!({ "source": s }) }).collect::<Vec<_>>()),
        "healthcheck" => {
            let mut h = v.clone();
            if let Some(t) = v["test"].as_str() {
                h["test"] = json!(["CMD-SHELL", t]);
            }
            h
        }
        "ulimits" => Value::Object(v.as_object().ok_or("should be a map")?.iter().map(|(k, u)| (k.clone(), if u.is_object() { u.clone() } else { json!({ "soft": u, "hard": u }) })).collect()),
        "build" => {
            let mut b = if v.is_string() { json!({ "context": v }) } else { v.clone() };
            let context = b["context"].as_str().unwrap_or(".").to_owned();
            if context.contains("://") || context.starts_with("git@") {
                return Err("only folders can be built. Clone the repository, and name its folder".into());
            }
            let context = path(&context, dir)?;
            if let Some(f) = b["dockerfile"].as_str() {
                b["dockerfile"] = json!(path(f, Path::new(&context))?);
            }
            b["context"] = json!(context);
            for k in ["args", "labels"] {
                if !b[k].is_null() {
                    b[k] = table(&b[k])?;
                }
            }
            for k in ["tags", "extra_hosts", "secrets", "ssh"] {
                if let Some(o) = b[k].as_object() {
                    b[k] = json!(o.iter().map(|(k, v)| if v.is_null() { k.clone() } else { format!("{k}={}", text(v)) }).collect::<Vec<_>>());
                }
            }
            b.as_object().unwrap().iter().filter(|x| !x.1.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect::<Map<_, _>>().into()
        }
        "deploy" => {
            let mut d = v.clone();
            if !d["labels"].is_null() {
                d["labels"] = table(&d["labels"])?;
            }
            d.as_object().ok_or("should be a map")?.iter().filter(|x| !x.1.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect::<Map<_, _>>().into()
        }
        "provider" | "models" => return Err("Cr8 does not have this".into()),
        _ if UNUSED.contains(&k) => v.clone(),
        _ => return Err("this is not known for a service".into()),
    })
}

// ---- merging ----

/// The second counts more. Maps are joined, most lists too.
fn merge(a: Value, b: Value, place: &str) -> Value {
    if b.get(RESET).is_some() || b.get(OVERRIDE).is_some() {
        return b; // the marks go when all files are merged
    }
    let last = place.rsplit('.').next().unwrap_or("");
    match (a, b) {
        (a, Value::Null) => a,
        (Value::Null, b) => b,
        (a, b) if a.get(OVERRIDE).is_some() => merge(a[OVERRIDE].clone(), b, place),
        (a, b) if a.get(RESET).is_some() => b,
        (Value::Object(mut a), Value::Object(b)) => {
            // Another driver has other options.
            if last == "logging" && b.get("driver").is_some_and(|d| a.get("driver").is_some_and(|x| x != d)) {
                return Value::Object(b);
            }
            for (k, v) in b {
                let old = a.remove(&k).unwrap_or_default();
                let v = merge(old, v, &format!("{place}.{k}"));
                a.insert(k, v);
            }
            Value::Object(a)
        }
        (Value::Array(_), b) if ["command", "entrypoint", "test"].contains(&last) => b,
        (Value::Array(mut a), Value::Array(b)) => {
            // Two for the same place are one.
            let key = |v: &Value| match last {
                "volumes" | "secrets" | "configs" if v.is_object() => text(if v["target"].is_null() { &v["source"] } else { &v["target"] }),
                _ => v.to_string(),
            };
            for v in b {
                match a.iter().position(|o| key(o) == key(&v)) {
                    Some(i) => a[i] = v,
                    None => a.push(v),
                }
            }
            Value::Array(a)
        }
        (_, b) => b,
    }
}

/// Takes the marks of `!reset` and `!override` out again.
fn clean(v: &mut Value) {
    if let Some(inner) = v.get_mut(OVERRIDE) {
        *v = inner.take();
    }
    match v {
        Value::Object(o) => {
            o.retain(|_, v| v.get(RESET).is_none());
            o.values_mut().for_each(clean);
        }
        Value::Array(a) => a.iter_mut().for_each(clean),
        _ => {}
    }
}

// ---- the whole project ----

impl Project {
    /// What services need of each other: named, or by sharing a network, volumes and so on.
    pub fn needs(&self, service: &Value) -> BTreeMap<String, Value> {
        let mut out: BTreeMap<String, Value> = service["depends_on"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect();
        let mut add = |n: &str| {
            out.entry(n.into()).or_insert(json!({ "condition": "service_started", "restart": false, "required": true }));
        };
        for k in ["network_mode", "pid", "ipc"] {
            if let Some(n) = service[k].as_str().and_then(|s| s.strip_prefix("service:")) {
                add(n);
            }
        }
        for l in service["links"].as_array().into_iter().flatten().chain(service["volumes_from"].as_array().into_iter().flatten()) {
            let l = text(l);
            if !l.starts_with("container:") {
                add(l.split(':').next().unwrap_or(""));
            }
        }
        out
    }

    /// The name of a network that containers are put in.
    pub fn network_name(&self, key: &str) -> String {
        if self.only_nat { "nat".into() } else { self.real_name(key, self.networks.get(key).unwrap_or(&Value::Null)) }
    }

    fn check(&mut self) -> Res<()> {
        let known: BTreeSet<String> = self.services.keys().cloned().collect();
        let mut problem = None;
        for (name, s) in &self.services {
            if s["image"].is_null() && s["build"].is_null() {
                return Err(format!("service {name} needs an image or a build").into());
            }
            for (need, how) in self.needs(s) {
                if !known.contains(&need) && how["required"] == true {
                    let asleep = self.asleep.contains_key(&need);
                    problem.get_or_insert(if asleep { format!("service {name} needs {need}, which a profile keeps out. Add --profile {}", text(&self.asleep[&need]["profiles"][0])) } else { format!("service {name} needs {need}, which is not in the file") });
                }
            }
            for n in s["networks"].as_object().into_iter().flatten().map(|n| n.0) {
                if n != "default" && !self.networks.contains_key(n) {
                    return Err(format!("service {name} uses the network {n}, which is not under networks:").into());
                }
            }
            for v in s["volumes"].as_array().into_iter().flatten().filter(|v| v["type"] == "volume") {
                if let Some(n) = v["source"].as_str().filter(|n| !self.volumes.contains_key(*n)) {
                    return Err(format!("service {name} uses the volume {n}, which is not under volumes:").into());
                }
            }
            for (kind, all) in [("secrets", &self.secrets), ("configs", &self.configs)] {
                for x in s[kind].as_array().into_iter().flatten() {
                    if !all.contains_key(&text(&x["source"])) {
                        return Err(format!("service {name} uses {}, which is not under {kind}:", text(&x["source"])).into());
                    }
                }
            }
            let unused: Vec<&str> = UNUSED.iter().copied().filter(|k| !s[*k].is_null()).collect();
            if !unused.is_empty() {
                eprintln!("cr8: service {name}: {} has no effect yet", unused.join(", "));
            }
        }
        if let Some(p) = problem {
            return Err(p.into());
        }
        self.order(&known.iter().cloned().collect::<Vec<_>>()).map(drop)
    }

    /// Names, each after everything it needs.
    pub fn order(&self, names: &[String]) -> Res<Vec<String>> {
        let mut out: Vec<String> = vec![];
        let mut left: Vec<String> = names.to_vec();
        while !left.is_empty() {
            let ready: Vec<String> = left.iter().filter(|n| self.services.get(*n).is_none_or(|s| self.needs(s).keys().all(|d| !left.contains(d)))).cloned().collect();
            if ready.is_empty() {
                return Err(format!("these services need each other in a circle: {}", left.join(", ")).into());
            }
            left.retain(|n| !ready.contains(n));
            out.extend(ready);
        }
        Ok(out)
    }

    /// The services that were named, or all, with what they need. One that was named works without its profile.
    pub fn choose(&mut self, names: &[String], with_needs: bool) -> Res<Vec<String>> {
        if names.is_empty() {
            return self.order(&self.services.keys().cloned().collect::<Vec<_>>());
        }
        let (mut out, mut todo): (Vec<String>, Vec<String>) = (vec![], names.to_vec());
        while let Some(n) = todo.pop() {
            if out.contains(&n) {
                continue;
            }
            if let Some(s) = self.asleep.remove(&n) {
                self.services.insert(n.clone(), s);
            }
            let s = self.services.get(&n).ok_or_else(|| format!("there is no service {n}. There are: {}", self.services.keys().chain(self.asleep.keys()).cloned().collect::<Vec<_>>().join(", ")))?;
            if with_needs {
                todo.extend(self.needs(s).into_iter().filter(|(d, how)| self.services.contains_key(d) || how["required"] == true).map(|d| d.0));
            }
            out.push(n);
        }
        self.order(&out)
    }

    /// All variables of a service: from its files, then from the compose file.
    pub fn environment(&self, s: &Value) -> Res<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for f in s["env_file"].as_array().into_iter().flatten() {
            let file = text(&f["path"]);
            let raw = match std::fs::read_to_string(&file) {
                Ok(r) => r,
                Err(_) if f["required"] == false => continue,
                Err(e) => return Err(format!("{file}: {e}").into()),
            };
            if f["format"] == "raw" {
                out.extend(raw.lines().filter(|l| !l.trim_start().starts_with('#')).filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())));
                continue;
            }
            let known = out.clone();
            let lines = env::parse(&raw, &|n| self.env.get(n).or_else(|| known.get(n).cloned())).map_err(|e| format!("{file}: {e}"))?;
            out.extend(lines.into_iter().filter_map(|(k, v)| Some((k, v?))));
        }
        for (k, v) in s["environment"].as_object().into_iter().flatten() {
            match v {
                Value::Null => match self.env.get(k) {
                    Some(v) => drop(out.insert(k.clone(), v)),
                    None => drop(out.remove(k)),
                },
                v => drop(out.insert(k.clone(), text(v))),
            }
        }
        Ok(out)
    }

    /// The whole project as one compose file.
    pub fn show(&self) -> Res<Value> {
        let mut services = json!({});
        for (n, s) in &self.services {
            let mut s = s.clone();
            let env = self.environment(&s)?;
            let o = s.as_object_mut().unwrap();
            o.remove("env_file");
            if !env.is_empty() {
                o.insert("environment".into(), json!(env));
            }
            o.retain(|_, v| !v.is_null());
            services[n] = s;
        }
        let mut out = json!({ "name": self.name, "services": services });
        let mut networks = self.networks.clone();
        if self.services.values().any(uses_default) {
            networks.entry("default".into()).or_insert(json!({}));
        }
        for (kind, all, named) in [("networks", &networks, true), ("volumes", &self.volumes, true), ("secrets", &self.secrets, false), ("configs", &self.configs, false)] {
            for (k, v) in all {
                out[kind][k] = v.clone();
                if named {
                    out[kind][k]["name"] = json!(self.real_name(k, v));
                }
            }
        }
        written(&mut out, "");
        Ok(out)
    }

    /// What a network or volume is called outside of the file.
    pub fn real_name(&self, key: &str, v: &Value) -> String {
        match v["name"].as_str().or(v["external"]["name"].as_str()) {
            Some(n) => n.into(),
            None if external(v) => key.into(),
            None => format!("{}_{key}", self.name),
        }
    }
}

/// Values as other programs expect them in a finished file: yes and no without quotes, and every $ as $$.
fn written(v: &mut Value, key: &str) {
    const YES_NO: [&str; 13] = ["init", "privileged", "read_only", "tty", "stdin_open", "oom_kill_disable", "internal", "external", "attachable", "enable_ipv6", "nocopy", "create_host_path", "disable"];
    match v {
        Value::String(s) if YES_NO.contains(&key) => *v = json!(is_on(&json!(s))),
        Value::String(s) => *s = s.replace('$', "$$"),
        Value::Array(a) => a.iter_mut().for_each(|v| {
            if key == "ports" && let Ok(n) = text(&v["target"]).parse::<u16>() {
                v["target"] = json!(n);
            }
            written(v, "");
        }),
        // Names in these are chosen by the user, and mean nothing.
        Value::Object(o) => o.iter_mut().for_each(|(k, v)| written(v, if ["environment", "labels", "args", "annotations", "driver_opts", "options"].contains(&key) { "" } else { k })),
        _ => {}
    }
}

pub fn external(v: &Value) -> bool {
    v["external"].is_object() || is_on(&v["external"])
}

/// Whether a service is in the project's own network, because it names no other.
pub fn uses_default(s: &Value) -> bool {
    s["network_mode"].is_null() && s["networks"].as_object().is_none_or(|n| n.is_empty() || n.contains_key("default"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long(s: &str) -> Res<Value> {
        normal(&yaml::read(s)?, Path::new("/p"))
    }

    #[test]
    fn short_forms_become_long() {
        let s = long("image: x\ncommand: sh -c \"echo 'a b'\"\nenvironment: [A=1, B]\nports: ['8080:80', '127.0.0.1:53:53/udp', {target: 9, published: 90}]\nvolumes: [./a:/a:ro, data:/d, /anon, ~/x:/x]\ndepends_on: [db]\nnetworks: [n]\nbuild: ./b\nhealthcheck: {test: curl x}\nextra_hosts: {h: 1.2.3.4}\nulimits: {nofile: 5}\ntmpfs: /t").unwrap();
        assert_eq!(s["command"], json!(["sh", "-c", "echo 'a b'"]));
        assert_eq!(s["environment"], json!({ "A": "1", "B": null }));
        assert_eq!(s["ports"], json!([{ "target": "80", "published": "8080", "protocol": "tcp" }, { "target": "53", "published": "53", "host_ip": "127.0.0.1", "protocol": "udp" }, { "target": "9", "published": "90", "protocol": "tcp" }]));
        assert_eq!((&s["volumes"][1], &s["volumes"][2]), (&json!({ "type": "volume", "source": "data", "target": "/d" }), &json!({ "type": "volume", "target": "/anon" })));
        #[cfg(unix)]
        assert_eq!((&s["volumes"][0], &s["build"]), (&json!({ "type": "bind", "source": "/p/a", "target": "/a", "read_only": "true" }), &json!({ "context": "/p/b" })));
        assert_eq!((&s["depends_on"]["db"]["condition"], &s["networks"], &s["healthcheck"]["test"]), (&json!("service_started"), &json!({ "n": {} }), &json!(["CMD-SHELL", "curl x"])));
        assert_eq!((&s["extra_hosts"], &s["ulimits"]["nofile"]["hard"], &s["tmpfs"]), (&json!(["h:1.2.3.4"]), &json!("5"), &json!(["/t"])));
        for wrong in ["imagee: x", "ports: [x]", "volumes: ['a:b:c:d']", "command: 'a \"b'", "image: [x]", "build: https://x/y.git"] {
            assert!(long(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn files_are_merged() {
        let a = long("image: x\ncommand: [a]\nenvironment: {A: 1, B: 2}\nports: ['80:80']\nvolumes: [./a:/a, d:/d]\ncap_add: [X]\nuser: me").unwrap();
        let b = long("command: [b, c]\nenvironment: [B=3]\nports: ['80:80', '81:81']\nvolumes: [./z:/a]\ncap_add: !override [Y]\nuser: !reset null").unwrap();
        let mut m = merge(a, b, "services.x");
        clean(&mut m);
        assert_eq!((&m["image"], &m["command"], &m["environment"]), (&json!("x"), &json!(["b", "c"]), &json!({ "A": "1", "B": "3" })));
        assert_eq!((m["ports"].as_array().unwrap().len(), m["volumes"].as_array().unwrap().len(), &m["cap_add"], m.get("user")), (2, 2, &json!(["Y"]), None));
    }

    #[test]
    fn a_whole_project() {
        let dir = std::env::temp_dir().join(format!("cr8-My.App-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let write = |f: &str, s: &str| std::fs::write(dir.join(f), s).unwrap();
        write(".env", "TAG=7\nP=pw$1\n");
        write("a.env", "X=file\nY=file\n");
        write("compose.yaml", "x-c: &c {restart: always}\ninclude: [sub/more.yaml]\nservices:\n  web:\n    <<: *c\n    image: web:${TAG}\n    env_file: a.env\n    environment: {X: here, P: }\n    depends_on: [db]\n  tool: {image: t, profiles: [dev], depends_on: [web]}\n  twin: {extends: web, container_name: t2}\n");
        write("compose.override.yaml", "services: {web: {ports: ['1:1']}}\n");
        write("sub/more.yaml", "services: {db: {image: db, volumes: ['data:/d', './f:/f']}}\nvolumes: {data: }\n");
        let wish = |profiles: &[&str]| Wish { dir: Some(dir.to_string_lossy().into_owned()), profiles: profiles.iter().map(|p| p.to_string()).collect(), ..Default::default() };
        let mut p = load(&wish(&[]), true).unwrap();
        assert!(p.name.starts_with("cr8-myapp-"), "{}", p.name);
        assert_eq!((&p.services["web"]["image"], &p.services["web"]["restart"], p.services["web"]["ports"].as_array().unwrap().len()), (&json!("web:7"), &json!("always"), 1));
        assert_eq!(p.environment(&p.services["web"]).unwrap().into_iter().collect::<Vec<_>>(), [("P", "pw$1"), ("X", "here"), ("Y", "file")].map(|(a, b)| (a.to_owned(), b.to_owned())));
        assert_eq!((&p.services["twin"]["image"], p.real_name("data", &p.volumes["data"])), (&json!("web:7"), format!("{}_data", p.name)));
        assert!(text(&p.services["db"]["volumes"][1]["source"]).replace('\\', "/").ends_with("sub/f"));
        assert_eq!(p.choose(&[], true).unwrap(), ["db", "twin", "web"]);
        assert_eq!(p.choose(&["tool".into()], true).unwrap(), ["db", "web", "tool"]);
        assert!(p.choose(&["nope".into()], true).is_err());
        assert_eq!(load(&wish(&["dev"]), true).unwrap().services.len(), 4);
        for (wrong, why) in [("services: {a: {image: x, depends_on: [b]}, b: {image: x, depends_on: [a]}}", "circle"), ("services: {a: {image: x, depends_on: [z]}}", "z"), ("services: {a: {image: x, volumes: ['data:/v']}}", "volumes"), ("services: {a: {}}", "image"), ("servces: {}", "servces"), ("services: {a: {image: '${NOPE_X:?set}'}}", "set")] {
            write("bad.yaml", wrong);
            let e = load(&Wish { files: vec![dir.join("bad.yaml").to_string_lossy().into_owned()], ..Default::default() }, true).err().unwrap().to_string();
            assert!(e.contains(why), "{wrong}: {e}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn times() {
        assert_eq!((duration("1m30s").unwrap(), duration("1.5s").unwrap(), duration("200ms").unwrap(), duration("0").unwrap()), (90_000_000_000, 1_500_000_000, 200_000_000, 0));
        assert!(duration("5").is_err() && duration("s").is_err() && duration("").is_err());
    }
}
