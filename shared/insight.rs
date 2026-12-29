//! Explains slow starts and finds what can be deleted.
use crate::{Res, http::*};
use http_body_util::BodyExt;
use hyper::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Write,
    time::{SystemTime, UNIX_EPOCH},
};

const MS: i64 = 1_000_000;

#[derive(Serialize, Default)]
pub struct Report {
    pub name: String,
    pub phases: Vec<(i64, &'static str)>,
    /// The longest silences in its log: milliseconds, line before, line after.
    pub gaps: Vec<(i64, String, String)>,
    pub findings: Vec<String>,
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as i64
}

fn nanos(t: &str) -> Option<i64> {
    Some(humantime::parse_rfc3339(t).ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos() as i64)
}

/// Container events the engine still remembers: (time, container id, action).
async fn events(since: i64, id: Option<&str>) -> Vec<(i64, String, String)> {
    let mut filter = json!({ "type": ["container"] });
    if let Some(id) = id {
        filter["container"] = json!([id]);
    }
    let path = format!("/events?since={}&until={}&filters={}", since / 1_000_000_000, now() / 1_000_000_000 + 1, enc(&filter.to_string()));
    let read = async { Res::Ok(call(Method::GET, &path, empty()).await?.into_body().collect().await?.to_bytes()) };
    let raw = read.await.unwrap_or_default();
    serde_json::Deserializer::from_slice(&raw)
        .into_iter::<Value>()
        .map_while(Result::ok)
        .map(|e| (e["timeNano"].as_i64().unwrap_or(0), e["Actor"]["ID"].as_str().unwrap_or("").into(), e["Action"].as_str().unwrap_or("").into()))
        .collect()
}

/// How long each container took to become healthy at its latest start, in milliseconds.
pub async fn ready_times() -> HashMap<String, i64> {
    let (mut started, mut out) = (HashMap::new(), HashMap::new());
    for (t, id, action) in events(0, None).await {
        match action.as_str() {
            "start" => {
                out.remove(&id);
                started.insert(id, t);
            }
            "health_status: healthy" => {
                if let Some(s) = started.get(&id) {
                    out.entry(id).or_insert((t - s) / MS);
                }
            }
            _ => {}
        }
    }
    out
}

pub async fn why(id: &str) -> Res<Report> {
    let c = get(&format!("/containers/{}/json", enc(id))).await?;
    let mut rep = Report { name: c["Name"].as_str().unwrap_or("").trim_start_matches('/').into(), ..Default::default() };
    let Some(start) = c["State"]["StartedAt"].as_str().and_then(nanos) else {
        return Err(format!("{} has never been started", rep.name).into());
    };
    let created = c["Created"].as_str().and_then(nanos).unwrap_or(start);
    let mut end = now().min(start + 120_000 * MS);
    let (mut asked, mut healthy) = (None, None);
    for (t, _, action) in events(created - 1000 * MS, c["Id"].as_str()).await {
        match action.as_str() {
            "create" | "die" if t < start => asked = Some(t),
            "health_status: healthy" if t > start => healthy = healthy.or(Some(t)),
            _ => {}
        }
    }
    // A long gap before the start means a person or a dependency waited, not the engine.
    if let Some(t) = asked {
        rep.phases.push(((start - t) / MS, "from created (or last stopped) to started"));
    }
    if let Some(t) = healthy {
        rep.phases.push(((t - start) / MS, "from started to healthy"));
        end = t;
    }

    let raw = call(Method::GET, &format!("/containers/{}/logs?stdout=1&stderr=1&timestamps=1&since={}&until={}", enc(id), start / 1_000_000_000, end / 1_000_000_000 + 1), empty()).await?;
    let raw = raw.into_body().collect().await?.to_bytes();
    let (mut prev, mut prev_text) = (start, "container started".to_owned());
    for line in log_text(&raw, c["Config"]["Tty"] == true).lines() {
        let (ts, text) = line.split_once(' ').unwrap_or((line, ""));
        let Some(t) = nanos(ts).filter(|t| (start..=end).contains(t)) else { continue };
        let text = clip(text.trim());
        if t - prev >= 300 * MS {
            rep.gaps.push(((t - prev) / MS, prev_text, text.clone()));
        }
        if rep.findings.is_empty() && installs_packages(&text) {
            rep.findings.push(format!("It installs packages every time it starts ({text}). Move that step into the Dockerfile and it only happens once."));
        }
        (prev, prev_text) = (t, text);
    }
    rep.gaps.sort_by_key(|g| -g.0);
    rep.gaps.truncate(3);

    let h = &c["Config"]["Healthcheck"];
    let interval = h["Interval"].as_i64().filter(|i| *i > 0).unwrap_or(30_000 * MS);
    if h["Test"][0].as_str().is_some_and(|t| t != "NONE") && h["StartInterval"].as_i64().unwrap_or(0) == 0 && interval > 1000 * MS {
        rep.findings.push(format!("Docker waits {} s before its first health check, and everything that depends on this container waits too. Recreate it with Cr8 and it is checked every second while starting.", interval / (1000 * MS)));
    }
    if let Some(n) = c["RestartCount"].as_i64().filter(|n| *n > 0) {
        rep.findings.push(format!("It crashed and restarted {n} times. Read its log for the error."));
    }
    if c["State"]["OOMKilled"] == true {
        rep.findings.push("It ran out of memory. Raise its memory limit.".into());
    }
    let cmd: Vec<_> = [&c["Config"]["Entrypoint"], &c["Config"]["Cmd"]].into_iter().filter_map(Value::as_array).flatten().filter_map(Value::as_str).collect();
    if let [shell, "-c", script, ..] = cmd[..]
        && shell.ends_with("sh")
        && !script.contains("exec ")
    {
        rep.findings.push(r#"Its command runs through a shell, which can ignore the stop signal and make every stop take 10 seconds. Write the command as a list, like CMD ["node","app.js"], or start it with exec."#.into());
    }
    Ok(rep)
}

impl Report {
    pub fn text(&self) -> String {
        let s = |ms: &i64| format!("{:>8.2} s", *ms as f64 / 1000.0);
        let mut out: String = self.phases.iter().map(|(ms, label)| format!("{}  {label}\n", s(ms))).collect();
        if !self.gaps.is_empty() {
            out += "\nLongest waits inside the container:\n";
        }
        for (ms, after, before) in &self.gaps {
            out += &format!("{}  after:  {after}\n            before: {before}\n", s(ms));
        }
        if self.findings.is_empty() {
            out += "\nNo setting is slowing this container down. Any time left is the program itself.\n";
        }
        for f in &self.findings {
            out += &format!("\n- {f}\n");
        }
        out
    }
}

/// Removes the 8-byte headers Docker puts in front of each stdout or stderr chunk.
pub fn log_text(raw: &[u8], tty: bool) -> String {
    if tty {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let (mut out, mut rest) = (Vec::with_capacity(raw.len()), raw);
    while let Some((head, tail)) = rest.split_first_chunk::<8>() {
        let n = (u32::from_be_bytes(head[4..].try_into().unwrap()) as usize).min(tail.len());
        out.extend_from_slice(&tail[..n]);
        rest = &tail[n..];
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn installs_packages(line: &str) -> bool {
    let l = line.to_lowercase();
    ["npm install", "npm ci", "yarn install", "pnpm install", "pip install", "apt install", "apt-get install", "apk add", "bundle install", "composer install", "go mod download", "npm warn deprecated"].iter().any(|p| l.contains(p))
        || (l.starts_with("added ") && l.contains(" packages"))
        || (l.starts_with("collecting ") && l.split(' ').count() == 2)
}

fn clip(s: &str) -> String {
    if s.chars().count() > 90 { s.chars().take(90).chain(['…']).collect() } else { s.into() }
}

/// One thing that can be deleted.
#[derive(Serialize, Deserialize)]
pub struct Junk {
    pub kind: String,
    pub id: String,
    pub name: String,
    pub size: i64,
    /// When it was last used, in seconds. 0: not known.
    #[serde(default)]
    pub used: i64,
}

/// Lists exactly what cleaning would delete. Volumes hold user data, so callers must ask for them.
pub async fn find_junk(volumes: bool, all_images: bool) -> Res<Vec<Junk>> {
    let df = get("/v1.44/system/df").await?;
    let list = |k: &str| df[k].as_array().cloned().unwrap_or_default();
    let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
    let size = |v: &Value| v.as_i64().unwrap_or(0).max(0);
    let used = |v: &Value| v["LastUsed"].as_i64().unwrap_or(0);
    let mut out = Vec::new();
    for c in list("Containers") {
        if ["exited", "dead", "created"].contains(&c["State"].as_str().unwrap_or("")) {
            out.push(Junk { kind: "container".into(), id: text(&c["Id"]), name: text(&c["Names"][0]).trim_start_matches('/').into(), size: size(&c["SizeRw"]), used: used(&c) });
        }
    }
    for i in list("Images") {
        let tag = i["RepoTags"][0].as_str().filter(|t| *t != "<none>:<none>");
        if i["Containers"] == 0 && (tag.is_none() || all_images) {
            out.push(Junk { kind: "image".into(), id: tag.map_or_else(|| text(&i["Id"]), Into::into), name: tag.unwrap_or("untagged image").into(), size: size(&i["Size"]) - size(&i["SharedSize"]), used: used(&i) });
        }
    }
    let steps = list("BuildCache");
    let cache: i64 = steps.iter().filter(|b| b["InUse"] != true && b["Shared"] != true).map(|b| size(&b["Size"])).sum();
    if cache > 0 {
        out.push(Junk { kind: "build cache".into(), id: "all".into(), name: "everything not in use".into(), size: cache, used: steps.iter().filter_map(|b| b["LastUsedAt"].as_str().and_then(nanos)).max().unwrap_or(0) / 1_000_000_000 });
    }
    if volumes {
        for v in list("Volumes") {
            if v["UsageData"]["RefCount"] == 0 {
                out.push(Junk { kind: "volume".into(), id: text(&v["Name"]), name: text(&v["Name"]), size: size(&v["UsageData"]["Size"]), used: 0 });
            }
        }
        // Snapshots of volumes that are gone. Nobody would find them otherwise. Only our own engine has any.
        let snapshots = get("/_cr8/snapshots").await.unwrap_or_default();
        for s in snapshots.as_array().into_iter().flatten().filter(|s| !list("Volumes").iter().any(|v| v["Name"] == s["Volume"])) {
            let (volume, id) = (text(&s["Volume"]), text(&s["Id"]));
            out.push(Junk { kind: "snapshot".into(), id: format!("{volume}/{id}"), name: format!("{volume}, {}", s["CreatedAt"].as_str().and_then(|t| t.get(..10)).unwrap_or(&id)), size: size(&s["New"]), used: s["Created"].as_i64().unwrap_or(0) / 1_000_000_000 });
        }
    }
    Ok(out)
}

/// Deletes only the given items. Nothing is forced: whatever came into use meanwhile stays.
pub async fn remove_junk(items: &[Junk]) -> (i64, Vec<String>) {
    let (mut freed, mut problems) = (0, Vec::new());
    for j in items {
        let id = enc(&j.id);
        let result = match j.kind.as_str() {
            "container" => call(Method::DELETE, &format!("/containers/{id}"), empty()).await,
            "image" => call(Method::DELETE, &format!("/images/{id}"), empty()).await,
            "volume" => call(Method::DELETE, &format!("/volumes/{id}"), empty()).await,
            "snapshot" => call(Method::DELETE, &format!("/_cr8/snapshots/{}", j.id.split('/').map(enc).collect::<Vec<_>>().join("/")), empty()).await,
            "build cache" => call(Method::POST, "/build/prune?all=1", empty()).await,
            _ => continue,
        };
        match result {
            Ok(_) => freed += j.size,
            Err(e) => problems.push(format!("{}: {e}", j.name)),
        }
    }
    (freed, problems)
}

pub fn junk_text(items: &[Junk]) -> String {
    let mb = |n: i64| format!("{:.1} MB", n as f64 / 1e6);
    let days = |j: &Junk| match (now() / 1_000_000_000 - j.used) / 86_400 {
        _ if j.used == 0 => String::new(),
        0 => "used today".into(),
        1 => "used yesterday".into(),
        n => format!("used {n} days ago"),
    };
    let mut lines = String::new();
    for (title, yours) in [("Can be built or downloaded again:", false), ("May hold something of yours:", true)] {
        let some: String = items.iter().filter(|j| ["container", "volume", "snapshot"].contains(&j.kind.as_str()) == yours).map(|j| format!("  {:<12} {:>11}  {:<18} {}\n", j.kind, mb(j.size), days(j), j.name)).collect();
        if !some.is_empty() {
            lines += &format!("{title}\n{some}\n");
        }
    }
    format!("{lines}{} items, about {}", items.len(), mb(items.iter().map(|j| j.size).sum()))
}

pub async fn clean_cli(flags: &[&str]) -> Res<()> {
    let mut age = 0;
    let mut rest = flags.iter();
    while let Some(f) = rest.next() {
        match *f {
            "--volumes" | "--all-images" | "--yes" => {}
            "--unused-for" => {
                let t = rest.next().ok_or("--unused-for needs a time, like 30d")?;
                age = humantime::parse_duration(t).map_err(|_| format!("{t:?} is not a time like 30d or 12h"))?.as_secs() as i64;
            }
            bad => return Err(format!("unknown option {bad}; use --volumes, --all-images, --unused-for 30d or --yes").into()),
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(s) = get("/_cr8/settings").await
        && s["engine"] == "own"
    {
        let gb = |k: &str| s[k].as_f64().unwrap_or(0.0) / 1e9;
        println!("Everything is in {}/cr8.img and takes {:.1} GB. {:.0} GB are free on that disk.\n", s["storage"].as_str().unwrap_or(""), gb("used"), gb("free"));
    }
    let mut items = find_junk(flags.contains(&"--volumes"), flags.contains(&"--all-images")).await?;
    for (flag, kind, what) in [("--volumes", "volume", "volumes that no container uses"), ("--all-images", "image", "more images that no container uses")] {
        if !flags.contains(&flag) {
            let hidden: Vec<Junk> = find_junk(true, true).await?.into_iter().filter(|j| j.kind == kind && !items.iter().any(|i| i.id == j.id)).collect();
            if !hidden.is_empty() {
                println!("Not included: {} {what}, {:.1} MB. Add {flag} to see them.\n", hidden.len(), hidden.iter().map(|j| j.size).sum::<i64>() as f64 / 1e6);
            }
        }
    }
    if age > 0 {
        // What has no known date is kept: it could have been used a minute ago.
        items.retain(|j| j.used > 0 && now() / 1_000_000_000 - j.used >= age);
    }
    if items.is_empty() {
        println!("Nothing to clean.");
        return Ok(());
    }
    println!("{}", junk_text(&items));
    if !flags.contains(&"--yes") {
        print!("\nDelete all of these? [y/N] ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !["y", "yes"].contains(&answer.trim().to_lowercase().as_str()) {
            println!("Nothing was deleted.");
            return Ok(());
        }
    }
    let (freed, problems) = remove_junk(&items).await;
    println!("Freed about {:.1} MB.", freed as f64 / 1e6);
    if problems.is_empty() { Ok(()) } else { Err(format!("not deleted:\n  {}", problems.join("\n  ")).into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_frames() {
        let raw = b"\x01\0\0\0\0\0\0\x03hi\n\x02\0\0\0\0\0\0\x04err\n";
        assert_eq!(log_text(raw, false), "hi\nerr\n");
        assert_eq!(log_text(b"plain", true), "plain");
        assert_eq!(log_text(b"\x01\0\0\0\0\0\0\x09cut", false), "cut");
    }

    #[test]
    fn package_installs() {
        assert!(installs_packages("added 212 packages in 9s") && installs_packages("+ pip install -r req.txt"));
        assert!(!installs_packages("collecting metrics every 5 s") && !installs_packages("listening on 80"));
    }
}
