//! Builds images from a Dockerfile. Steps whose input did not change are taken from earlier builds.
use super::{
    api::{Wanted, feed, follow, is_on, streaming},
    child::find_user,
    images::{Scratch, line},
    layer::{self, How},
    sys::{Root, inside},
    *,
};
use crate::http::{Body, query};
use hyper::{Request, Response, body::Incoming};
use std::{collections::BTreeMap, fs::File, io::Write};

/// One instruction with everything that belongs to it.
#[derive(Debug, Clone, PartialEq, Default)]
struct Step {
    op: String,
    flags: Vec<(String, String)>,
    rest: String,
    /// Texts written into the Dockerfile itself: name, content, and whether variables in it are filled in.
    files: Vec<(String, String, bool)>,
}

impl Step {
    fn flag(&self, name: &str) -> Option<&str> {
        self.flags.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    fn text(&self) -> String {
        let flags: String = self.flags.iter().map(|(k, v)| if v.is_empty() { format!("--{k} ") } else { format!("--{k}={v} ") }).collect();
        format!("{} {flags}{}", self.op, self.rest)
    }
    fn only(&self, known: &[&str]) -> Res<()> {
        match self.flags.iter().find(|(k, _)| !known.contains(&k.as_str())) {
            Some((k, _)) => Err(format!("{}: the option --{k} is not supported yet", self.op).into()),
            None => Ok(()),
        }
    }
}

fn parse(text: &str) -> Res<Vec<Step>> {
    let mut escape = '\\';
    for l in text.lines() {
        // Settings for the reader itself come first, as "# key=value".
        let Some((k, v)) = l.trim().strip_prefix('#').and_then(|l| l.split_once('=')) else { break };
        if k.trim().eq_ignore_ascii_case("escape") && v.trim() == "`" {
            escape = '`';
        }
    }
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let mut out = vec![];
    while let Some(first) = lines.next() {
        if first.trim().is_empty() || first.trim_start().starts_with('#') {
            continue;
        }
        let mut whole = String::new();
        let mut next = Some(first);
        while let Some(l) = next {
            let t = l.trim_end();
            if !whole.is_empty() && (t.is_empty() || t.trim_start().starts_with('#')) {
                next = lines.next(); // comments and empty lines may stand between continued lines
                continue;
            }
            match t.strip_suffix(escape) {
                Some(part) => {
                    whole += part;
                    if whole.is_empty() {
                        whole.push(' ');
                    }
                    next = lines.next();
                }
                None => {
                    whole += l;
                    break;
                }
            }
        }
        let mut step = split_step(whole.trim())?;
        if ["RUN", "COPY", "ADD"].contains(&step.op.as_str()) {
            for (name, tabs, expand) in inline_files(&step.rest) {
                let mut body = String::new();
                loop {
                    let l = lines.next().ok_or(format!("the text for <<{name} never ends"))?;
                    let l = if tabs { l.trim_start_matches('\t') } else { l };
                    if l == name {
                        break;
                    }
                    body += l;
                    body.push('\n');
                }
                step.files.push((name, body, expand));
            }
        }
        out.push(step);
    }
    Ok(out)
}

fn split_step(line: &str) -> Res<Step> {
    let (op, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let (mut rest, mut flags) = (rest.trim(), vec![]);
    let op = op.to_uppercase();
    const KNOWN: [&str; 18] = ["ADD", "ARG", "CMD", "COPY", "ENTRYPOINT", "ENV", "EXPOSE", "FROM", "HEALTHCHECK", "LABEL", "MAINTAINER", "ONBUILD", "RUN", "SHELL", "STOPSIGNAL", "USER", "VOLUME", "WORKDIR"];
    if !KNOWN.contains(&op.as_str()) {
        return Err(format!("unknown instruction: {op}").into());
    }
    if ["RUN", "COPY", "ADD", "FROM", "HEALTHCHECK"].contains(&op.as_str()) {
        while let Some(r) = rest.strip_prefix("--") {
            let (flag, after) = r.split_once(char::is_whitespace).unwrap_or((r, ""));
            let (k, v) = flag.split_once('=').unwrap_or((flag, ""));
            flags.push((k.to_owned(), v.trim_matches('"').to_owned()));
            rest = after.trim_start();
        }
    }
    Ok(Step { op, flags, rest: rest.into(), files: vec![] })
}

/// Finds <<NAME, <<-NAME and <<"NAME": the name, whether tabs are removed, whether variables are filled in.
fn inline_files(rest: &str) -> Vec<(String, bool, bool)> {
    let mut out = vec![];
    for (i, _) in rest.match_indices("<<") {
        let before = rest[..i].chars().last();
        let (after, tabs) = rest[i + 2..].strip_prefix('-').map_or((&rest[i + 2..], false), |r| (r, true));
        let quote = after.chars().next().filter(|c| "\"'".contains(*c));
        let name: String = after.trim_start_matches(['"', '\'']).chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) && before.is_none_or(|c| c.is_whitespace() || c.is_ascii_digit()) {
            out.push((name, tabs, quote.is_none()));
        }
    }
    out
}

type Look<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Splits like a shell: quotes and backslashes are taken away and variables filled in. With `whole` spaces do not separate.
fn words(text: &str, look: Look, whole: bool) -> Res<Vec<String>> {
    let (mut out, mut word, mut open) = (vec![], String::new(), false);
    let c: Vec<char> = text.chars().collect();
    let (mut i, mut quote) = (0, None);
    while i < c.len() {
        match (c[i], quote) {
            (q @ ('"' | '\''), None) => (quote, open) = (Some(q), true),
            (q, Some(o)) if q == o => quote = None,
            ('\\', None | Some('"')) if i + 1 < c.len() => {
                if quote.is_some() && !"\"\\$".contains(c[i + 1]) {
                    word.push('\\');
                }
                word.push(c[i + 1]);
                i += 1;
            }
            ('$', None | Some('"')) if c.get(i + 1).is_some_and(|n| *n == '{' || n.is_ascii_alphanumeric() || *n == '_') => {
                let (value, used) = variable(&c[i + 1..], look)?;
                word += &value;
                open = true;
                i += used;
            }
            (s, None) if s.is_whitespace() && !whole => {
                if open || !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                open = false;
            }
            (o, _) => word.push(o),
        }
        i += 1;
    }
    if quote.is_some() {
        return Err(format!("a quote is not closed in: {text}").into());
    }
    if open || whole || !word.is_empty() {
        out.push(word);
    }
    Ok(out)
}

/// Reads NAME, {NAME}, {NAME:-other} or {NAME:+other} and returns the value and how many characters that was.
fn variable(c: &[char], look: Look) -> Res<(String, usize)> {
    let plain = |c: &[char]| c.iter().take_while(|c| c.is_ascii_alphanumeric() || **c == '_').count();
    if c[0] != '{' {
        let n = plain(c);
        return Ok((look(&c[..n].iter().collect::<String>()).unwrap_or_default(), n));
    }
    let (mut depth, mut end) = (0, None);
    for (i, ch) in c.iter().enumerate() {
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            end = Some(i);
            break;
        }
    }
    let end = end.ok_or("a variable is missing its closing brace")?;
    let n = plain(&c[1..end]);
    let (name, rest) = (c[1..=n].iter().collect::<String>(), c[n + 1..end].iter().collect::<String>());
    let value = look(&name);
    let other = |t: &str| words(t, look, true).map(|w| w.concat());
    let out = if rest.is_empty() {
        value.unwrap_or_default()
    } else if let Some(o) = rest.strip_prefix(":-") {
        value.filter(|v| !v.is_empty()).map_or_else(|| other(o), Ok)?
    } else if let Some(o) = rest.strip_prefix('-') {
        value.map_or_else(|| other(o), Ok)?
    } else if let Some(o) = rest.strip_prefix(":+") {
        if value.is_some_and(|v| !v.is_empty()) { other(o)? } else { String::new() }
    } else if let Some(o) = rest.strip_prefix('+') {
        if value.is_some() { other(o)? } else { String::new() }
    } else {
        return Err(format!("${{{name}{rest}}} is not supported yet").into());
    };
    Ok((out, end + 1))
}

/// Adds to a list that may not exist yet.
pub fn push_to(list: &mut Value, item: Value) {
    match list.as_array_mut() {
        Some(a) => a.push(item),
        None => *list = json!([item]),
    }
}

fn env_of(settings: &Value, name: &str) -> Option<String> {
    strings(&settings["Env"]).iter().find_map(|e| e.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v.to_owned()))
}

/// The two ways to write a command: a JSON list, or a line for the shell.
fn command(settings: &Value, rest: &str) -> Vec<String> {
    if let Ok(list) = serde_json::from_str::<Vec<String>>(rest) {
        return list;
    }
    let mut shell = strings(&settings["Shell"]);
    if shell.is_empty() {
        shell = vec!["/bin/sh".into(), "-c".into()];
    }
    shell.push(rest.into());
    shell
}

/// Instructions that only change an image's settings.
fn apply(s: &mut Value, step: &Step, look: Look, cmd_set: &mut bool) -> Res<()> {
    let one = || words(&step.rest, look, true).map(|w| w.concat());
    let many = || serde_json::from_str::<Vec<String>>(&step.rest).map_or_else(|_| words(&step.rest, look, false), |l| l.iter().map(|w| Ok(words(w, look, true)?.concat())).collect());
    let pairs = || -> Res<Vec<(String, String)>> {
        let all = words(&step.rest, look, false)?;
        if all.first().is_some_and(|w| !w.contains('=')) {
            // The old form: ENV NAME all the rest
            let (k, v) = step.rest.split_once(char::is_whitespace).ok_or(format!("{} needs a name and a value", step.op))?;
            return Ok(vec![(k.into(), words(v.trim(), look, true)?.concat())]);
        }
        all.iter().map(|w| w.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())).ok_or_else(|| format!("{}: {w} is not of the form name=value", step.op).into())).collect()
    };
    if step.rest.is_empty() {
        return Err(format!("{} needs an argument", step.op).into());
    }
    match step.op.as_str() {
        "CMD" => (s["Cmd"], *cmd_set) = (json!(command(s, &step.rest)), true),
        "ENTRYPOINT" => {
            s["Entrypoint"] = json!(command(s, &step.rest));
            if !*cmd_set {
                s["Cmd"] = Value::Null; // the base image's arguments were meant for another program
            }
        }
        "ENV" => {
            for (k, v) in pairs()? {
                let mut env = strings(&s["Env"]);
                let new = format!("{k}={v}");
                match env.iter_mut().find(|e| e.split('=').next() == Some(&k)) {
                    Some(old) => *old = new,
                    None => env.push(new),
                }
                s["Env"] = json!(env);
            }
        }
        "LABEL" => pairs()?.into_iter().for_each(|(k, v)| s["Labels"][k] = json!(v)),
        "MAINTAINER" => s["Labels"]["maintainer"] = json!(one()?),
        "EXPOSE" => {
            for w in many()? {
                let (ports, proto) = w.split_once('/').unwrap_or((&w, "tcp"));
                let (a, b) = ports.split_once('-').unwrap_or((ports, ports));
                let number = |p: &str| p.parse::<u16>().map_err(|_| format!("EXPOSE: {w} is not a port"));
                for p in number(a)?..=number(b)? {
                    s["ExposedPorts"][format!("{p}/{}", proto.to_lowercase())] = json!({});
                }
            }
        }
        "VOLUME" => many()?.into_iter().for_each(|v| s["Volumes"][v] = json!({})),
        "USER" => s["User"] = json!(one()?),
        "WORKDIR" => {
            let old = s["WorkingDir"].as_str().unwrap_or("").to_owned();
            s["WorkingDir"] = json!(join(crate::first(&old, "/"), &one()?));
        }
        "STOPSIGNAL" => {
            let v = one()?;
            run::signal_number(&v).ok_or(format!("STOPSIGNAL: unknown signal {v}"))?;
            s["StopSignal"] = json!(v);
        }
        "SHELL" => s["Shell"] = serde_json::from_str::<Vec<String>>(&step.rest).map_err(|_| "SHELL needs a list like [\"/bin/bash\", \"-c\"]")?.into(),
        "ONBUILD" => {
            let later = split_step(&step.rest)?;
            if ["ONBUILD", "FROM", "MAINTAINER"].contains(&later.op.as_str()) {
                return Err(format!("{} is not allowed after ONBUILD", later.op).into());
            }
            push_to(&mut s["OnBuild"], json!(step.rest));
        }
        "HEALTHCHECK" => {
            step.only(&["interval", "timeout", "start-period", "start-interval", "retries"])?;
            if step.rest.eq_ignore_ascii_case("none") {
                s["Healthcheck"] = json!({ "Test": ["NONE"] });
                return Ok(());
            }
            let (kind, rest) = step.rest.split_once(char::is_whitespace).unwrap_or((&step.rest, ""));
            if !kind.eq_ignore_ascii_case("cmd") {
                return Err(format!("HEALTHCHECK: unknown type {kind}").into());
            }
            let test = serde_json::from_str::<Vec<String>>(rest.trim()).map_or_else(|_| vec!["CMD-SHELL".into(), rest.trim().to_owned()], |l| [vec!["CMD".to_owned()], l].concat());
            let mut h = json!({ "Test": test });
            for (flag, key) in [("interval", "Interval"), ("timeout", "Timeout"), ("start-period", "StartPeriod"), ("start-interval", "StartInterval")] {
                if let Some(t) = step.flag(flag) {
                    h[key] = json!(humantime::parse_duration(t).map_err(|e| format!("HEALTHCHECK --{flag}: {e}"))?.as_nanos() as u64);
                }
            }
            if let Some(n) = step.flag("retries") {
                h["Retries"] = json!(n.parse::<u64>()?);
            }
            s["Healthcheck"] = h;
        }
        other => return Err(format!("{other} is not allowed here").into()),
    }
    Ok(())
}

/// For `docker commit --change` and `docker import --change`.
pub fn change(settings: &mut Value, text: &str) -> Res<()> {
    let step = split_step(text.trim())?;
    let old = settings.clone();
    apply(settings, &step, &|n| env_of(&old, n), &mut false)
}

/// Joins paths of the container and works out . and ..
fn join(base: &str, path: &str) -> String {
    let mut out: Vec<&str> = vec![];
    let whole = if path.starts_with('/') { path.to_owned() } else { format!("{base}/{path}") };
    for part in whole.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(out.pop()),
            p => out.push(p),
        }
    }
    format!("/{}", out.join("/"))
}

/// Shell patterns for one part of a path: * ? [a-z] and \ for a plain character.
fn matches(pattern: &[char], name: &[char]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some('*'), _) => matches(&pattern[1..], name) || !name.is_empty() && matches(pattern, &name[1..]),
        (Some('?'), Some(_)) => matches(&pattern[1..], &name[1..]),
        (Some('['), Some(n)) => {
            let Some(end) = pattern.iter().skip(2).position(|c| *c == ']').map(|i| i + 2) else { return false };
            let (not, set) = if "!^".contains(pattern[1]) { (true, &pattern[2..end]) } else { (false, &pattern[1..end]) };
            let (mut i, mut hit) = (0, false);
            while i < set.len() {
                if i + 2 < set.len() && set[i + 1] == '-' {
                    hit |= (set[i]..=set[i + 2]).contains(n);
                    i += 3;
                } else {
                    hit |= set[i] == *n;
                    i += 1;
                }
            }
            hit != not && matches(&pattern[end + 1..], &name[1..])
        }
        (Some('\\'), Some(n)) => pattern.get(1) == Some(n) && matches(&pattern[2..], &name[1..]),
        (Some(p), Some(n)) => p == n && matches(&pattern[1..], &name[1..]),
        _ => false,
    }
}

/// Finds what a COPY source means. Runs with the source's folder as root, so the results are always inside it.
fn find_sources(pattern: &str) -> Res<Vec<PathBuf>> {
    let mut found = vec![PathBuf::from("/")];
    for part in join("/", pattern).split('/').filter(|p| !p.is_empty()) {
        if !part.contains(['*', '?', '[', '\\']) {
            found.iter_mut().for_each(|f| f.push(part));
            continue;
        }
        let want: Vec<char> = part.chars().collect();
        let mut next = vec![];
        for f in &found {
            for e in std::fs::read_dir(f).into_iter().flatten().flatten() {
                if matches(&want, &e.file_name().to_string_lossy().chars().collect::<Vec<_>>()) {
                    next.push(e.path());
                }
            }
        }
        next.sort();
        found = next;
    }
    found.retain(|f| f.exists());
    Ok(found)
}

/// A finished step that can be used again.
#[derive(Serialize, Deserialize, Clone)]
struct Kept {
    layer: String,
    diff: String,
    created: i64,
    used: i64,
    step: String,
}

/// What a build may use but never keep: secrets, and sockets of SSH agents. Only ever in memory.
#[derive(Deserialize, Default, Clone)]
pub struct Gift {
    secrets: HashMap<String, Vec<u8>>,
    agents: HashMap<String, PathBuf>,
}

/// The folder in memory that secrets are in while a step that needs them runs.
const VAULT: &str = "/run/cr8-secrets";

pub struct Cache {
    /// Handed over, and waiting for the build that names them.
    gifts: Mutex<HashMap<String, (Instant, Gift)>>,
    file: PathBuf,
    steps: Mutex<HashMap<String, Kept>>,
    /// Builds that count on these steps right now.
    running: std::sync::atomic::AtomicUsize,
    /// The steps of what is built again and again while someone works on it, by a name the client chose.
    slots: Mutex<HashMap<String, HashSet<String>>>,
}

impl Cache {
    pub fn open(root: &Path) -> Cache {
        let file = root.join("build.json");
        // Damaged or missing only means that the next build starts from nothing.
        let steps = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let _ = std::fs::remove_dir_all(VAULT); // from a crash in the middle of a build
        Cache { gifts: Default::default(), file, steps: Mutex::new(steps), running: Default::default(), slots: Default::default() }
    }
}

impl Cache {
    pub fn accept(&self, gift: Gift) -> Res<String> {
        let (token, mut all) = (new_id()?, self.gifts.lock().unwrap());
        all.retain(|_, g| g.0.elapsed() < Duration::from_secs(600)); // builds that never came
        all.insert(token.clone(), (Instant::now(), gift));
        Ok(token)
    }
}

/// A stage while it is being built, and what later stages copy from.
#[derive(Clone, Default)]
struct Stage {
    settings: Value,
    base: Value,
    layers: Vec<String>,
    /// Stands for everything that went into this stage so far.
    key: String,
    args: BTreeMap<String, String>,
    /// When its newest part was made. Not the current time, so an unchanged build gives the same image.
    time: i64,
    cmd_set: bool,
}

impl Stage {
    fn look(&self, name: &str) -> Option<String> {
        env_of(&self.settings, name).or_else(|| self.args.get(name).cloned())
    }
    fn note(&mut self, text: &str, layer: Option<Kept>) {
        let mut h = json!({ "created_by": text });
        match layer {
            Some(k) => {
                self.time = k.created;
                push_to(&mut self.base["rootfs"]["diff_ids"], json!(k.diff));
                self.layers.push(k.layer);
            }
            None => h["empty_layer"] = json!(true),
        }
        h["created"] = json!(stamp(self.time));
        push_to(&mut self.base["history"], h);
    }
}

/// What the client asked for.
struct Wish {
    /// Not empty: what the last build with this name used, and this one does not, goes.
    slot: String,
    used: Mutex<HashSet<String>>,
    dockerfile: String,
    target: String,
    tags: Vec<String>,
    args: HashMap<String, Option<String>>,
    labels: Value,
    host: Value,
    network: String,
    fresh: bool,
    pull: bool,
    logins: Value,
    gift: Gift,
}

struct Running<'a>(&'a Cache);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, SeqCst);
    }
}

fn digest(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    hex(&h.finalize())
}

impl Native {
    pub(super) fn cached_layers(&self) -> Vec<String> {
        self.cache.steps.lock().unwrap().values().map(|k| k.layer.clone()).collect()
    }

    pub(super) fn cache_list(&self) -> Vec<Value> {
        let images: HashSet<String> = self.images.lock().unwrap().iter().flat_map(|i| i.layers.clone()).collect();
        let steps = self.cache.steps.lock().unwrap();
        let mut seen = HashSet::new();
        steps.values().filter(|k| seen.insert(&k.layer)).map(|k| json!({ "ID": k.layer[..25], "Type": "regular", "Description": k.step, "InUse": false, "Shared": images.contains(&k.layer), "Size": self.layer_size(&k.layer), "CreatedAt": stamp(k.created), "LastUsedAt": stamp(k.used), "UsageCount": 1 })).collect()
    }

    pub(super) async fn cache_prune(&self, until: i64) -> Api<Value> {
        let _one = self.pulling.write().await;
        if self.cache.running.load(SeqCst) > 0 {
            return Err(conflict("a build is running and needs the build cache"));
        }
        let old: Vec<String> = self.cached_layers();
        let empty = {
            let mut steps = self.cache.steps.lock().unwrap();
            steps.retain(|_, k| k.used >= until);
            save(&self.cache.file, &json!(&*steps))?;
            steps.is_empty()
        };
        let (used, mut freed, mut gone) = (self.layers_in_use(), 0, vec![]);
        for l in old.into_iter().collect::<HashSet<_>>().into_iter().filter(|l| !used.contains(l)) {
            freed += self.layer_size(&l);
            self.delete_layer(&l).await?;
            gone.push(l);
        }
        // What RUN --mount=type=cache keeps has no date of its own. It goes when no build is left that could want it.
        let folder = self.root.join("build-cache");
        if empty && folder.exists() {
            freed += api::folder_size(&folder);
            blocking(move || layer::remove_tree(&folder)).await?;
        }
        Ok(json!({ "CachesDeleted": gone, "SpaceReclaimed": freed }))
    }

    pub(super) async fn build(self: &Arc<Self>, req: Request<Incoming>) -> Api<Response<Body>> {
        let q = |k: &str| query(req.uri(), k);
        if q("version") == "2" {
            return Err(bad("BuildKit is not part of Cr8. Build with 'cr8 build', or set DOCKER_BUILDKIT=0"));
        }
        if !q("remote").is_empty() {
            return Err(bad("building from an address is not supported; clone it first and build the folder"));
        }
        let object = |k: &str| -> Api<Value> { if q(k).is_empty() { Ok(Value::Null) } else { Ok(serde_json::from_str(&q(k))?) } };
        let mut tags = vec![];
        for t in req.uri().query().unwrap_or("").split('&').filter_map(|kv| kv.strip_prefix("t=")).filter(|t| !t.is_empty()) {
            tags.push(Ref::parse(&crate::http::dec(t)).map_err(bad)?.full());
        }
        let logins = req.headers().get("X-Registry-Config").and_then(|v| v.to_str().ok()).and_then(|v| registry::base64_decode(v).ok()).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default();
        let mut host = json!({});
        for (key, name) in [("memory", "Memory"), ("memswap", "MemorySwap"), ("cpushares", "CpuShares"), ("cpuquota", "CpuQuota"), ("cpuperiod", "CpuPeriod"), ("shmsize", "ShmSize")] {
            if let Some(n) = q(key).parse::<i64>().ok().filter(|n| *n != 0) {
                host[name] = json!(n);
            }
        }
        let hosts: Vec<String> = q("extrahosts").split(',').filter(|h| !h.is_empty()).map(str::to_owned).collect();
        host["ExtraHosts"] = json!(hosts);
        let wish = Wish {
            slot: q("slot"),
            used: Default::default(),
            dockerfile: crate::first(&q("dockerfile"), "Dockerfile").into(),
            target: q("target"),
            tags,
            args: serde_json::from_value(object("buildargs")?).unwrap_or_default(),
            labels: object("labels")?,
            host,
            network: q("networkmode"),
            fresh: is_on(&req, "nocache"),
            pull: is_on(&req, "pull"),
            logins,
            gift: req.headers().get("X-Cr8-Build").and_then(|t| self.cache.gifts.lock().unwrap().remove(t.to_str().ok()?)).map(|g| g.1).unwrap_or_default(),
        };
        let upload = self.spool(req).await?;
        let (tx, body) = feed();
        let n = self.clone();
        tokio::spawn(async move {
            n.cache.running.fetch_add(1, SeqCst);
            let _running = Running(&n.cache);
            let result = n.build_now(upload, &wish, &tx).await;
            if result.is_ok()
                && !wish.slot.is_empty()
                && let Err(e) = n.forget_replaced(&wish).await
            {
                eprintln!("old build steps: {}", e.1);
            }
            if let Err(e) = result {
                let text = e.to_string();
                let _ = tx.send(line(json!({ "errorDetail": { "message": text }, "error": text }))).await;
            }
        });
        Ok(streaming("application/json", body))
    }

    async fn build_now(self: &Arc<Self>, upload: Scratch, wish: &Wish, tx: &mpsc::Sender<Bytes>) -> Res<()> {
        let context = Arc::new(self.scratch()?);
        let (ctx, file) = (context.clone(), wish.dockerfile.clone());
        let text = blocking(move || {
            std::fs::create_dir(&ctx.0)?;
            layer::unpack_archive(File::open(&upload.0)?, Root::Folder(&ctx.0), Path::new("/"), &How { owner: Some((0, 0)), ..Default::default() })?;
            inside(Root::Folder(&ctx.0), || {
                let path = Path::new("/").join(&file);
                let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read the Dockerfile {file}: {e}"))?;
                // One that cr8 only sent along is not part of the folder that is built.
                if file.starts_with(".cr8-dockerfile") {
                    std::fs::remove_file(&path)?;
                }
                Ok(text)
            })
        })
        .await?;
        let steps = parse(&text).map_err(|e| format!("Dockerfile: {e}"))?;

        // Arguments before the first FROM are for the FROM lines, and defaults for the stages that ask for them.
        let mut globals = BTreeMap::new();
        for (k, v) in [("TARGETPLATFORM", format!("{OS}/{ARCH}")), ("BUILDPLATFORM", format!("{OS}/{ARCH}")), ("TARGETOS", OS.into()), ("BUILDOS", OS.into()), ("TARGETARCH", ARCH.into()), ("BUILDARCH", ARCH.into()), ("TARGETVARIANT", String::new()), ("BUILDVARIANT", String::new())] {
            globals.insert(k.to_owned(), v);
        }
        let first = steps.iter().position(|s| s.op == "FROM").ok_or("Dockerfile: there is no FROM")?;
        for s in &steps[..first] {
            if s.op != "ARG" {
                return Err(format!("Dockerfile: {} is not allowed before FROM", s.op).into());
            }
            let known = globals.clone();
            for w in words(&s.rest, &|n| known.get(n).cloned(), false)? {
                let (k, v) = w.split_once('=').map_or((w.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
                if let Some(v) = wish.args.get(k).cloned().flatten().or(v) {
                    globals.insert(k.into(), v);
                }
            }
        }
        // (image, name, steps) of every stage
        let mut stages: Vec<(String, String, Vec<Step>)> = vec![];
        for s in &steps[first..] {
            if s.op != "FROM" {
                stages.last_mut().unwrap().2.push(s.clone());
                continue;
            }
            s.only(&["platform"])?;
            let look = |n: &str| globals.get(n).cloned();
            let w = words(&s.rest, &look, false)?;
            let platform = words(s.flag("platform").unwrap_or(""), &look, true)?.concat();
            if !platform.is_empty() && !platform.starts_with(&format!("{OS}/{ARCH}")) {
                return Err(format!("FROM --platform={platform}: Cr8 builds for {OS}/{ARCH} only").into());
            }
            match w.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                [image] => stages.push((image.into(), String::new(), vec![])),
                [image, by, name] if by.eq_ignore_ascii_case("as") => stages.push((image.into(), name.to_lowercase(), vec![])),
                _ => return Err("FROM needs an image, and optionally AS and a name".into()),
            }
        }
        let earlier = |name: &str, before: usize| stages[..before].iter().rposition(|s| !s.1.is_empty() && s.1 == name.to_lowercase());
        let source = |name: &str, before: usize| earlier(name, before).or_else(|| name.parse().ok().filter(|n| *n < before));
        let goal = if wish.target.is_empty() { stages.len() - 1 } else { source(&wish.target, stages.len()).ok_or(format!("target stage {:?} could not be found", wish.target))? };
        // Only what the wanted stage depends on is built.
        let (mut needed, mut look_at) = (HashSet::new(), vec![goal]);
        while let Some(i) = look_at.pop() {
            if needed.insert(i) {
                look_at.extend(earlier(&stages[i].0, i));
                for s in &stages[i].2 {
                    let mounts = s.flags.iter().filter(|(k, _)| k == "mount").flat_map(|(_, v)| v.split(',')).filter_map(|o| o.strip_prefix("from="));
                    look_at.extend(s.flag("from").into_iter().chain(mounts).filter_map(|f| source(f, i)));
                }
            }
        }
        let total: usize = needed.iter().map(|i| stages[*i].2.len() + 1).sum();
        let mut count = 0;
        let mut done: Vec<Option<Stage>> = vec![None; stages.len()];
        for i in (0..=goal).filter(|i| needed.contains(i)) {
            let (image, name, steps) = &stages[i];
            count += 1;
            say(tx, &format!("Step {count}/{total} : FROM {image}{}\n", if name.is_empty() { String::new() } else { format!(" AS {name}") })).await?;
            let mut stage = match earlier(image, i) {
                Some(from) => Stage { args: BTreeMap::new(), cmd_set: false, ..done[from].clone().unwrap() },
                None if image == "scratch" => Stage { settings: json!({}), base: json!({ "architecture": ARCH, "os": OS, "rootfs": { "type": "layers", "diff_ids": [] } }), key: "scratch".into(), ..Default::default() },
                None => self.base_image(image, wish, tx).await?,
            };
            let triggers = strings(&stage.settings["OnBuild"].take());
            for t in &triggers {
                say(tx, &format!("# From the base image: {t}\n")).await?;
                self.step(&mut stage, &split_step(t)?, wish, &globals, &context, &done, &source, i, tx).await?;
            }
            for s in steps {
                count += 1;
                say(tx, &format!("Step {count}/{total} : {}\n", s.text())).await?;
                self.step(&mut stage, s, wish, &globals, &context, &done, &source, i, tx).await.map_err(|e| format!("{}: {e}", s.op))?;
            }
            done[i] = Some(stage);
        }
        let mut stage = done[goal].take().unwrap();
        for (k, v) in wish.labels.as_object().into_iter().flatten() {
            stage.settings["Labels"][k] = v.clone();
        }
        stage.base["created"] = json!(stamp(stage.time));
        stage.base["config"] = stage.settings;
        let id = {
            let _one = self.pulling.write().await;
            self.add_image(stage.base, stage.layers, &wish.tags)?
        };
        let _ = tx.send(line(json!({ "aux": { "ID": id } }))).await;
        say(tx, &format!("Successfully built {}\n", &id[7..19])).await?;
        for t in &wish.tags {
            say(tx, &format!("Successfully tagged {t}\n")).await?;
        }
        Ok(())
    }

    /// Finds an image, or downloads it.
    async fn image_for_build(self: &Arc<Self>, name: &str, wish: &Wish, tx: &mpsc::Sender<Bytes>) -> Res<Image> {
        if let Some(i) = self.image(name).ok().filter(|_| !wish.pull) {
            return Ok(i);
        }
        let r = Ref::parse(name)?;
        let hub = "https://index.docker.io/v1/";
        let login = wish.logins.get(if r.host == "docker.io" { hub } else { &r.host }).map(api::login).transpose().map_err(|e| e.1)?.unwrap_or_default();
        self.pull(r, login, None, tx.clone()).await?;
        Ok(self.image(name).map_err(|e| e.1)?)
    }

    async fn base_image(self: &Arc<Self>, name: &str, wish: &Wish, tx: &mpsc::Sender<Bytes>) -> Res<Stage> {
        let i = self.image_for_build(name, wish, tx).await?;
        self.touch_image(&i.id);
        let time = i.config["created"].as_str().and_then(|t| humantime::parse_rfc3339(t).ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_nanos() as i64);
        let settings = if i.config["config"].is_object() { i.config["config"].clone() } else { json!({}) };
        Ok(Stage { settings, base: i.config, layers: i.layers, key: i.id, time, ..Default::default() })
    }

    #[allow(clippy::too_many_arguments)]
    async fn step(self: &Arc<Self>, stage: &mut Stage, s: &Step, wish: &Wish, globals: &BTreeMap<String, String>, context: &Arc<Scratch>, done: &[Option<Stage>], source: &impl Fn(&str, usize) -> Option<usize>, index: usize, tx: &mpsc::Sender<Bytes>) -> Res<()> {
        match s.op.as_str() {
            "ARG" => {
                for w in words(&s.rest, &|n| stage.look(n), false)? {
                    let (k, v) = w.split_once('=').map_or((w.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
                    if let Some(v) = wish.args.get(k).cloned().flatten().or(v).or_else(|| globals.get(k).cloned()) {
                        stage.args.insert(k.into(), v);
                    }
                }
                return Ok(());
            }
            "RUN" | "COPY" | "ADD" => {}
            _ => {
                let before = stage.clone();
                apply(&mut stage.settings, s, &|n| before.look(n), &mut stage.cmd_set)?;
                stage.key = digest(&[&stage.key, &s.op, &stage.settings.to_string()]);
                stage.note(&s.text(), None);
                return Ok(());
            }
        }
        // The roots of other stages that this step reads from, for as long as it runs.
        let mut roots: Vec<Scratch> = vec![];
        let kept = if s.op == "RUN" {
            let (command, shown) = run_command(stage, s);
            let mut env: Vec<String> = stage.args.iter().filter(|(k, _)| env_of(&stage.settings, k).is_none()).map(|(k, v)| format!("{k}={v}")).collect();
            for (k, v) in &wish.args {
                // Proxies work without being declared, and do not count as a change.
                if let Some(v) = v.as_ref().filter(|_| ["http_proxy", "https_proxy", "no_proxy", "ftp_proxy", "all_proxy"].contains(&k.to_lowercase().as_str()) && !stage.args.contains_key(k)) {
                    env.push(format!("{k}={v}"));
                }
            }
            let used = json!([command, stage.args, s.flags, s.files.iter().map(|f| &f.1).collect::<Vec<_>>()]).to_string();
            let key = digest(&[&stage.key, "RUN", &used]);
            stage.key = key.clone();
            match self.cached(&key, wish) {
                Some(k) => {
                    say(tx, " ---> Using cache\n").await?;
                    k
                }
                None => {
                    env.extend(strings(&stage.settings["Env"]));
                    let (mut mounts, mut host) = (vec![], wish.host.clone());
                    host["NetworkMode"] = json!(crate::first(s.flag("network").filter(|n| *n != "default").unwrap_or(""), &wish.network));
                    s.only(&["mount", "network"])?;
                    for (_, m) in s.flags.iter().filter(|(k, v)| k == "mount" && !is_gift(v)) {
                        self.run_mount(stage, m, context, done, source, index, wish, tx, &mut roots, &mut mounts, &mut host).await?;
                    }
                    let vault = Scratch(Path::new(VAULT).join(new_id()?));
                    let secret = self.run_gifts(stage, s, wish, &vault.0, &mut mounts, &mut env, tx).await?;
                    let made = self.run_step(stage, command, env, mounts, host, tx).await?;
                    drop(vault);
                    // The empty files they were put on would otherwise become part of the image.
                    let upper = made.0.join("disk/upper");
                    for path in secret.iter().map(|p| p.trim_start_matches('/')) {
                        inside(Root::Folder(&upper), || {
                            if std::fs::symlink_metadata(path).is_ok_and(|m| m.len() == 0 && m.is_file()) {
                                std::fs::remove_file(path)?;
                            }
                            ["run/secrets", "run/buildkit", "run"].iter().filter(|d| path.starts_with(**d)).for_each(|d| drop(std::fs::remove_dir(d)));
                            Ok(())
                        })?;
                    }
                    self.keep(&key, made, stage, &shown).await?
                }
            }
        } else {
            self.copy_step(stage, s, wish, context, done, source, index, tx).await?
        };
        stage.note(&s.text(), Some(kept));
        Ok(())
    }

    /// Someone who saves a file every minute must not fill the disk with every version of it.
    async fn forget_replaced(&self, wish: &Wish) -> Api<()> {
        let used = std::mem::take(&mut *wish.used.lock().unwrap());
        let _one = self.pulling.write().await;
        let layers: Vec<String> = {
            let (mut steps, mut slots) = (self.cache.steps.lock().unwrap(), self.cache.slots.lock().unwrap());
            let mut old = slots.remove(&wish.slot).unwrap_or_default();
            old.retain(|k| !used.contains(k));
            if self.cache.running.load(SeqCst) > 1 {
                old.extend(used); // another build may count on them, so they go after a later one
                slots.insert(wish.slot.clone(), old);
                return Ok(());
            }
            old.retain(|k| !slots.values().any(|s| s.contains(k)));
            slots.insert(wish.slot.clone(), used);
            let gone = old.iter().filter_map(|k| steps.remove(k)).map(|k| k.layer).collect();
            save(&self.cache.file, &*steps)?;
            gone
        };
        let kept = self.layers_in_use();
        for l in layers.into_iter().collect::<HashSet<_>>().into_iter().filter(|l| !kept.contains(l)) {
            self.delete_layer(&l).await?;
        }
        Ok(())
    }

    fn cached(&self, key: &str, wish: &Wish) -> Option<Kept> {
        if !wish.slot.is_empty() {
            wish.used.lock().unwrap().insert(key.into()); // found or not: it is about to be made
        }
        if wish.fresh {
            return None;
        }
        let mut steps = self.cache.steps.lock().unwrap();
        let k = steps.get_mut(key)?;
        k.used = now();
        Some(k.clone()).filter(|k| self.root.join("layers").join(format!("{}.json", k.layer)).exists())
    }

    /// Turns the folder with a step's changes into a layer and remembers it.
    async fn keep(self: &Arc<Self>, key: &str, made: Scratch, stage: &Stage, step: &str) -> Res<Kept> {
        let _one = self.pulling.write().await; // so that nobody removes it as unused before it is remembered
        let (n, below) = (self.clone(), stage.layers.last().cloned());
        let (layer, diff) = blocking(move || n.commit_layer(&made.0.join("disk/upper"), below.as_ref())).await?;
        let k = Kept { layer, diff, created: now(), used: now(), step: step.into() };
        let mut steps = self.cache.steps.lock().unwrap();
        steps.insert(key.into(), k.clone());
        save(&self.cache.file, &*steps)?;
        Ok(k)
    }

    async fn run_step(self: &Arc<Self>, stage: &Stage, command: Vec<String>, env: Vec<String>, mounts: Vec<Value>, host: Value, tx: &mpsc::Sender<Bytes>) -> Res<Scratch> {
        let dir = self.scratch()?;
        std::fs::create_dir(&dir.0)?;
        let config = json!({ "Entrypoint": command, "Env": env, "User": stage.settings["User"], "WorkingDir": stage.settings["WorkingDir"] });
        let nets = self.wanted_networks(&json!({ "HostConfig": host })).map_err(|e| e.1)?;
        let id = new_id()?;
        let c = Container::new(id.clone(), dir.0.clone(), Meta { name: format!("build-{}", &id[..12]), created: now(), started: 1, layers: stage.layers.clone(), config, host, mounts, nets, ..Default::default() });
        c.gone.store(true, SeqCst); // nothing about it is written down, as its variables can hold secrets
        layer::create_writable(&c.disk(), &[])?;
        let (out, mut lines) = mpsc::channel(32);
        tokio::spawn(follow(c.clone(), Wanted { stdout: true, stderr: true, follow: true, live: true, ..Default::default() }, out));
        tokio::task::yield_now().await;
        let mut life = c.life.subscribe();
        self.launch(&c, c.busy.clone().lock_owned().await).await?;
        let show = async {
            while let Some(b) = lines.recv().await {
                say(tx, &crate::insight::log_text(&b, false)).await?;
            }
            Res::Ok(())
        };
        let shown = show.await;
        if shown.is_err() {
            self.halt(&c, 0).await;
        }
        let code = life.wait_for(|l| l.exits > 0).await?.exit_code;
        drop(c.busy.lock().await); // free once everything is unmounted
        shown?;
        if code != 0 {
            let why = if c.meta().starved { ". It ran out of memory" } else { "" };
            return Err(format!("The command '{}' returned a non-zero code: {code}{why}", arguments(&c.meta().config).join(" ")).into());
        }
        Ok(dir)
    }

    /// The files of an earlier stage or an image, mounted for reading.
    async fn root_of(self: &Arc<Self>, from: &str, done: &[Option<Stage>], source: &impl Fn(&str, usize) -> Option<usize>, index: usize, wish: &Wish, tx: &mpsc::Sender<Bytes>) -> Res<(Scratch, String)> {
        let (layers, key) = match source(from, index) {
            Some(i) => done[i].as_ref().map(|s| (s.layers.clone(), s.key.clone())).ok_or("this stage is not built yet")?,
            None => {
                let i = self.image_for_build(from, wish, tx).await?;
                (i.layers, i.id)
            }
        };
        let (dir, parents) = (self.scratch()?, self.layer_dirs(&layers));
        blocking(move || {
            layer::create_writable(&dir.0, &parents)?;
            layer::mount(&dir.0, &parents, false)?;
            Ok((dir, key))
        })
        .await
    }

    /// The secrets and SSH agents a step asks for. Returns where they are put.
    #[allow(clippy::too_many_arguments)]
    async fn run_gifts(&self, stage: &Stage, s: &Step, wish: &Wish, vault: &Path, mounts: &mut Vec<Value>, env: &mut Vec<String>, tx: &mpsc::Sender<Bytes>) -> Res<Vec<String>> {
        let mut places = vec![];
        for (_, text) in s.flags.iter().filter(|(k, v)| k == "mount" && is_gift(v)) {
            let text = words(text, &|n| stage.look(n), true)?.concat();
            let options: HashMap<&str, &str> = text.split(',').map(|o| o.split_once('=').unwrap_or((o, "true"))).collect();
            let get = |names: &[&str]| names.iter().find_map(|n| options.get(n).copied());
            let ssh = options["type"] == "ssh";
            let target = get(&["target", "dst", "destination"]).map(|t| join(stage.settings["WorkingDir"].as_str().unwrap_or("/"), t));
            let id = get(&["id"]).or_else(|| if ssh { Some("default") } else { target.as_deref()?.rsplit('/').next() }).ok_or("--mount=type=secret needs an id")?;
            let (secret, agent) = (wish.gift.secrets.get(id).filter(|_| !ssh), wish.gift.agents.get(id).filter(|_| ssh));
            if secret.is_none() && agent.is_none() {
                let hint = if ssh { format!("--ssh {id}") } else { format!("--secret id={id},src=FILE") };
                if get(&["required"]) == Some("true") {
                    return Err(format!("this step needs 'cr8 build {hint}'").into());
                }
                say(tx, &format!(" ---> [Warning] this step can use 'cr8 build {hint}', and runs without it\n")).await?;
                continue;
            }
            let variable = get(&["env"]).filter(|_| !ssh);
            if let (Some(name), Some(data)) = (variable, secret) {
                env.push(format!("{name}={}", String::from_utf8_lossy(data)));
                if target.is_none() {
                    continue;
                }
            }
            let target = target.clone().unwrap_or_else(|| if ssh { "/run/buildkit/ssh_agent.0".into() } else { format!("/run/secrets/{id}") });
            let from = match (secret, agent) {
                (Some(data), _) => {
                    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, fchown};
                    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(vault)?;
                    let path = vault.join(places.len().to_string());
                    let number = |n: &str| get(&[n]).map_or(Ok(0), str::parse::<u32>);
                    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
                    f.write_all(data)?;
                    fchown(&f, Some(number("uid")?), Some(number("gid")?))?;
                    f.set_permissions(std::fs::Permissions::from_mode(u32::from_str_radix(get(&["mode"]).unwrap_or("400"), 8)?))?;
                    path
                }
                (_, Some(socket)) => {
                    env.push(format!("SSH_AUTH_SOCK={target}"));
                    socket.clone()
                }
                _ => continue,
            };
            mounts.push(json!({ "Type": "bind", "Source": from, "Destination": target, "RW": ssh }));
            places.push(target);
        }
        Ok(places)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_mount(self: &Arc<Self>, stage: &Stage, text: &str, context: &Arc<Scratch>, done: &[Option<Stage>], source: &impl Fn(&str, usize) -> Option<usize>, index: usize, wish: &Wish, tx: &mpsc::Sender<Bytes>, roots: &mut Vec<Scratch>, mounts: &mut Vec<Value>, host: &mut Value) -> Res<()> {
        let text = words(text, &|n| stage.look(n), true)?.concat();
        let options: HashMap<&str, &str> = text.split(',').map(|o| o.split_once('=').unwrap_or((o, "true"))).collect();
        let get = |names: &[&str]| names.iter().find_map(|n| options.get(n).copied());
        let target = get(&["target", "dst", "destination"]).map(|t| join(stage.settings["WorkingDir"].as_str().unwrap_or("/"), t));
        let kind = get(&["type"]).unwrap_or("bind");
        let target = target.ok_or("--mount needs a target")?;
        match kind {
            "tmpfs" => host["Tmpfs"][&target] = json!(get(&["size"]).map(|s| format!("size={s},exec")).unwrap_or("exec".into())),
            "cache" => {
                use std::os::unix::fs::{PermissionsExt, chown};
                let folder = self.root.join("build-cache").join(digest(&[get(&["id"]).unwrap_or(&target)]));
                if !folder.exists() {
                    std::fs::create_dir_all(&folder)?;
                    let number = |n: &str| get(&[n]).map_or(Ok(0), str::parse::<u32>);
                    chown(&folder, Some(number("uid")?), Some(number("gid")?))?;
                    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(u32::from_str_radix(get(&["mode"]).unwrap_or("755"), 8)?))?;
                }
                mounts.push(json!({ "Type": "bind", "Source": folder, "Destination": target, "RW": true }));
            }
            "bind" => {
                let root = match get(&["from"]) {
                    Some(f) => {
                        let (dir, _) = self.root_of(f, done, source, index, wish, tx).await?;
                        roots.push(dir);
                        roots.last().unwrap().0.join("merged")
                    }
                    None => context.0.clone(),
                };
                // Links are followed inside that root first, so none can lead to this computer's own files.
                let from = join("/", get(&["source", "src"]).unwrap_or("/"));
                let real = inside(Root::Folder(&root), || std::fs::canonicalize(&from).map_err(|e| format!("{from}: {e}").into()))?;
                mounts.push(json!({ "Type": "bind", "Source": root.join(real.strip_prefix("/")?), "Destination": target, "RW": get(&["rw", "readwrite"]) == Some("true") && get(&["from"]).is_some() }));
            }
            other => return Err(format!("--mount=type={other} is not supported").into()),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn copy_step(self: &Arc<Self>, stage: &mut Stage, s: &Step, wish: &Wish, context: &Arc<Scratch>, done: &[Option<Stage>], source: &impl Fn(&str, usize) -> Option<usize>, index: usize, tx: &mpsc::Sender<Bytes>) -> Res<Kept> {
        s.only(&["from", "chown", "chmod", "link"])?;
        let look = |n: &str| stage.look(n);
        let mut names = match serde_json::from_str::<Vec<String>>(&s.rest) {
            Ok(l) => l.iter().map(|w| Ok(words(w, &look, true)?.concat())).collect::<Res<Vec<_>>>()?,
            Err(_) => words(&s.rest, &look, false)?,
        };
        let to = names.pop().filter(|_| !names.is_empty()).ok_or(format!("{} needs at least one source and a destination", s.op))?;
        let (chown, chmod) = (words(s.flag("chown").unwrap_or(""), &look, true)?.concat(), words(s.flag("chmod").unwrap_or(""), &look, true)?.concat());
        let mode = if chmod.is_empty() { None } else { Some(u32::from_str_radix(&chmod, 8).map_err(|_| format!("--chmod={chmod}: only numbers like 755 are supported"))?) };

        // Each source: the folder that is its root, the file in it, the name it gets.
        let extra = Arc::new(self.scratch()?);
        std::fs::create_dir(&extra.0)?;
        let from = match s.flag("from") {
            Some(f) => Some(self.root_of(f, done, source, index, wish, tx).await?.0),
            None => None,
        };
        let root = from.as_ref().map_or_else(|| context.0.clone(), |f| f.0.join("merged"));
        let mut sources: Vec<(PathBuf, PathBuf, PathBuf)> = vec![];
        let mut fetched = HashSet::new();
        for name in &names {
            let inline = name.strip_prefix("<<").map(|n| n.trim_start_matches('-').trim_matches(['"', '\'']));
            if let Some((file, body, expand)) = inline.and_then(|n| s.files.iter().find(|f| f.0 == n)) {
                let body = if *expand { expand_text(body, &look)? } else { body.clone() };
                std::fs::write(extra.0.join(file), body)?;
                sources.push((extra.0.clone(), Path::new("/").join(file), file.into()));
            } else if s.op == "ADD" && (name.starts_with("https://") || name.starts_with("http://")) {
                let file = name.split(['?', '#']).next().unwrap().rsplit('/').next().filter(|f| !f.is_empty() && *f != "..").ok_or("ADD: the address has no file name")?.to_owned();
                say(tx, &format!("Downloading {name}\n")).await?;
                let (url, path) = (name.clone(), extra.0.join(&file));
                blocking(move || {
                    let out = std::process::Command::new(platform::CURL).args(["-q", "-fsSL", "--globoff", "--proto", "=http,https", "--proto-redir", "=http,https", "-o"]).arg(&path).arg("--").arg(&url).output()?;
                    use std::os::unix::fs::PermissionsExt;
                    if !out.status.success() {
                        return Err(format!("downloading {url} failed: {}", String::from_utf8_lossy(&out.stderr).trim()).into());
                    }
                    Ok(std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?)
                })
                .await?;
                fetched.insert(file.clone());
                sources.push((extra.0.clone(), Path::new("/").join(&file), file.into()));
            } else {
                let (r, pattern) = (root.clone(), name.clone());
                let found = blocking(move || {
                    inside(Root::Folder(&r), || find_sources(&pattern)?.into_iter().map(|f| Ok((std::fs::canonicalize(&f)?, PathBuf::from(f.file_name().unwrap_or_default())))).collect::<Res<Vec<_>>>())
                })
                .await?;
                if found.is_empty() {
                    return Err(format!("file not found in build context or excluded by .dockerignore: stat {name}: file does not exist").into());
                }
                sources.extend(found.into_iter().map(|(f, n)| (root.clone(), f, n)));
            }
        }
        let list = sources.clone();
        let content = blocking(move || {
            let mut all = vec![];
            for (root, file, name) in &list {
                let mut h = SumWriter(Sha256::new());
                inside(Root::Folder(root), || layer::pack(&mut h, &[(file.clone(), if file.is_dir() { PathBuf::new() } else { name.clone() })], &How { timeless: true, ..Default::default() }))?;
                all.push(hex(&h.0.finalize()));
            }
            Ok(all.join(" "))
        })
        .await?;
        let workdir = stage.settings["WorkingDir"].as_str().unwrap_or("/").to_owned();
        let key = digest(&[&stage.key, &s.op, &chown, &chmod, &to, &workdir, &names.join("\0"), &content]);
        stage.key = key.clone();
        if let Some(k) = self.cached(&key, wish) {
            say(tx, " ---> Using cache\n").await?;
            return Ok(k);
        }

        let (dir, parents) = (self.scratch()?, self.layer_dirs(&stage.layers));
        let (unpacks, keep_owner) = (s.op == "ADD", from.is_some());
        let made = blocking(move || {
            let disk = dir.0.join("disk");
            layer::create_writable(&disk, &parents)?;
            let merged = PathBuf::from(layer::mount(&disk, &parents, false)?);
            let copied = (|| -> Res<()> {
                let goal = join(&workdir, &to);
                let into = Root::Folder(&merged);
                let (user, exists) = inside(into, || {
                    let read = |f: &str| std::fs::read_to_string(f).unwrap_or_default();
                    Ok((if chown.is_empty() { None } else { Some(find_user(&chown, &[], &read("/etc/passwd"), &read("/etc/group"))?) }, Path::new(&goal).is_dir()))
                })?;
                let own_group = chown.contains(':');
                // "--chown=1000" alone means group 1000 as well, when the image has no such user.
                let owner = match &user {
                    Some(u) if !own_group && u.gid == 0 && chown.parse::<u32>().is_ok() => Some((u.uid, u.uid)),
                    Some(u) => Some((u.uid, u.gid)),
                    None => (!keep_owner).then_some((0, 0)),
                };
                let how = How { owner, mode, ..Default::default() };
                let folder = to.ends_with('/') || to.ends_with("/.") || to == "." || sources.len() > 1 || exists;
                for (root, file, name) in &sources {
                    let source = Root::Folder(root);
                    if inside(source, || Ok(file.is_dir()))? {
                        let items = inside(source, || Ok(std::fs::read_dir(file)?.map(|e| e.map(|e| (e.path(), PathBuf::from(e.file_name())))).collect::<std::io::Result<Vec<_>>>()?))?;
                        layer::transfer(source, &items, into, Path::new(&goal), &how)?;
                        continue;
                    }
                    let here = root.join(file.strip_prefix("/")?);
                    if unpacks && !fetched.contains(name.to_str().unwrap_or("")) && layer::is_archive(&here) {
                        layer::unpack_archive(File::open(here)?, into, Path::new(&goal), &How { owner: if chown.is_empty() { None } else { owner }, ..Default::default() })?;
                        continue;
                    }
                    let whole = Path::new(&goal);
                    let (at, name) = if folder { (whole, name.clone()) } else { (whole.parent().unwrap_or(Path::new("/")), PathBuf::from(whole.file_name().ok_or("the destination needs a file name")?)) };
                    layer::transfer(source, &[(file.clone(), name)], into, at, &how)?;
                }
                Ok(())
            })();
            layer::unmount(&disk);
            copied.map(|()| dir)
        })
        .await?;
        self.keep(&key, made, stage, &s.text()).await
    }
}

fn is_gift(mount: &str) -> bool {
    mount.split(',').any(|o| o == "type=secret" || o == "type=ssh")
}

struct SumWriter(Sha256);
impl Write for SumWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.update(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Fails once nobody listens any more, which ends the build.
async fn say(tx: &mpsc::Sender<Bytes>, text: &str) -> Res<()> {
    tx.send(line(json!({ "stream": text }))).await.map_err(|_| "cancelled".into())
}

/// Fills in variables in a text and leaves everything else, quotes included, as it is.
fn expand_text(text: &str, look: Look) -> Res<String> {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (String::new(), 0);
    while i < c.len() {
        match c[i] {
            '\\' if c.get(i + 1) == Some(&'$') => {
                out.push('$');
                i += 1;
            }
            '$' if c.get(i + 1).is_some_and(|n| *n == '{' || n.is_ascii_alphanumeric() || *n == '_') => {
                let (v, used) = variable(&c[i + 1..], look)?;
                out += &v;
                i += used;
            }
            o => out.push(o),
        }
        i += 1;
    }
    Ok(out)
}

/// The command of a RUN step, and how to show it.
fn run_command(stage: &Stage, s: &Step) -> (Vec<String>, String) {
    let Some((name, body, _)) = s.files.first() else {
        let c = command(&stage.settings, &s.rest);
        let shown = c.join(" ");
        return (c, shown);
    };
    let bare = s.files.len() == 1 && s.rest.trim_start_matches("<<").trim_start_matches('-').trim_matches(['"', '\'']) == name;
    let script = if !bare {
        // The shell knows these texts itself, so it gets them back the way they were written.
        format!("{}\n{}", s.rest, s.files.iter().map(|(n, b, _)| format!("{b}{n}\n")).collect::<String>())
    } else if body.starts_with("#!") {
        format!("f=$(mktemp) && cat >\"$f\" <<'{name}' && chmod 700 \"$f\" && \"$f\"; r=$?; rm -f \"$f\"; exit $r\n{body}{name}\n")
    } else {
        body.clone()
    };
    (command(&stage.settings, &script), s.rest.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dockerfiles() {
        let text = "# syntax=docker/dockerfile:1\nARG V=3\nfrom alpine:$V as base\n\nRUN --mount=type=cache,target=/c a \\\n  # why\n\n  && b\nCOPY <<-EOF <<'raw' /etc/\n\thi $V\n\tEOF\nkeep $V\nraw\nRUN <<EOF\necho \"$V\" <<x\nEOF\nCMD [\"a b\"]\n";
        let s = parse(text).unwrap();
        assert_eq!(s.iter().map(|s| s.op.as_str()).collect::<Vec<_>>(), ["ARG", "FROM", "RUN", "COPY", "RUN", "CMD"]);
        assert_eq!((s[2].flag("mount"), s[2].rest.split_whitespace().collect::<Vec<_>>().join(" ")), (Some("type=cache,target=/c"), "a && b".into()));
        assert_eq!(s[3].files, [("EOF".into(), "hi $V\n".into(), true), ("raw".into(), "keep $V\n".into(), false)]);
        assert_eq!(s[4].files, [("EOF".into(), "echo \"$V\" <<x\n".into(), true)]);
        assert!(parse("RUNN x").is_err() && parse("RUN <<EOF\nx").is_err());
        let (c, _) = run_command(&Stage::default(), &s[4]);
        assert_eq!(c, ["/bin/sh", "-c", "echo \"$V\" <<x\n"]);
    }

    #[test]
    fn variables() {
        let look = |n: &str| match n {
            "A" => Some("1 2".to_owned()),
            "E" => Some(String::new()),
            _ => None,
        };
        let w = |t: &str| words(t, &look, false).map(|w| w.join("|")).unwrap_or("bad".into());
        assert_eq!(w("$A ${A}x \"$A\" '$A' \\$A"), "1 2|1 2x|1 2|$A|$A");
        assert_eq!(w("${N:-d} ${E:-d} ${E-d}. ${A:+y} ${N:+y}. ${N:-${A}}"), "d|d|.|y|.|1 2");
        assert_eq!(w("a=\"b c\" d='e'f  g"), "a=b c|d=ef|g");
        assert_eq!((w("\"open"), w("${A"), w("${A%x}")), ("bad".into(), "bad".into(), "bad".into()));
        assert_eq!(expand_text("\"$A\" \\$A 'x'\n", &look).unwrap(), "\"1 2\" $A 'x'\n");
    }

    #[test]
    fn settings() {
        let mut s = json!({ "Cmd": ["old"], "Env": ["A=1"] });
        let mut cmd = false;
        for l in ["ENV A=2 B=\"x y\"", "ENV C all of it", "LABEL a.b=c", "EXPOSE 80 53/udp 90-91", "WORKDIR /srv", "WORKDIR app/../web", "ENTRYPOINT [\"run\"]", "CMD go", "ENTRYPOINT x", "HEALTHCHECK --interval=5s --retries=2 CMD curl -f x", "VOLUME [\"/data\"]", "STOPSIGNAL SIGINT", "ONBUILD RUN x"] {
            let old = s.clone();
            apply(&mut s, &split_step(l).unwrap(), &|n| env_of(&old, n), &mut cmd).unwrap();
            if l.starts_with("ENTRYPOINT [") {
                assert_eq!(s["Cmd"], Value::Null, "the base image's CMD goes with its ENTRYPOINT");
            }
        }
        assert_eq!(s["Env"], json!(["A=2", "B=x y", "C=all of it"]));
        assert_eq!((&s["WorkingDir"], &s["Cmd"], &s["Entrypoint"]), (&json!("/srv/web"), &json!(["/bin/sh", "-c", "go"]), &json!(["/bin/sh", "-c", "x"])));
        assert_eq!(s["ExposedPorts"].as_object().unwrap().keys().collect::<Vec<_>>(), ["53/udp", "80/tcp", "90/tcp", "91/tcp"]);
        assert_eq!(s["Healthcheck"], json!({ "Test": ["CMD-SHELL", "curl -f x"], "Interval": 5_000_000_000u64, "Retries": 2 }));
        assert!(change(&mut s, "RUN x").is_err() && change(&mut s, "STOPSIGNAL NOPE").is_err());
    }

    #[test]
    fn patterns() {
        let m = |p: &str, n: &str| matches(&p.chars().collect::<Vec<_>>(), &n.chars().collect::<Vec<_>>());
        assert!(m("*.js", "a.js") && m("package*.json", "package.json") && m("?[a-c]*", "xb") && m("[!a]x", "bx") && m("\\*", "*"));
        assert!(!m("*.js", "a.ts") && !m("?", "") && !m("[a-c]", "d") && !m("[!a]", "a") && !m("[", "[") && !m("a", "ab"));
        assert_eq!(join("/a/b", "../c/./d"), "/a/c/d");
        assert_eq!(join("/", "../../x"), "/x");
    }
}
