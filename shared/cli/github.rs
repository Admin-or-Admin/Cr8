//! `cr8 github`: the user's repositories on GitHub, and one command that clones, builds and starts one.
//! `git` and `curl` do the transfers: every system has them, or they are quickly installed. The login is never on a command
//! line, where every program could read it, and never saved in a repository.
use super::{args, compose, detect, format, images::image_ports, login::{self, ask}, terminal::{self, Terminal, say}, *};
use crate::Res;
use serde_json::{Value, json};
use std::{io::{IsTerminal, Read, Write}, net::{Ipv4Addr, TcpListener, TcpStream}, path::{Path, PathBuf}, process::{Command, Stdio}, time::Duration};

const USAGE: &str = "Usage: cr8 github COMMAND

  login                   connect your GitHub account; --token-stdin reads an access token, --gh uses the login of the program gh
  repos [WORD]            your repositories, and which of them Cr8 can run
  run REPO [--to DIR]     clone it, build it and start it, all at once. REPO is NAME, OWNER/NAME or its address.
                          If you have it already, get what is new and start it again
  clone REPO [--to DIR]   only clone it
  folder [DIR]            show or choose the folder that repositories are cloned into
  report                  open an issue about Cr8 itself; reads its title, body and labels as JSON from the input
  status, logout

  Without a compose file or a Dockerfile, Cr8 looks at the code and writes what is missing, but not into the repository.
  cr8 init FOLDER puts it there.";

/// The number of the OAuth app that lets people sign in with their browser. It is not a secret. Empty: there is none yet.
/// To make one: github.com/settings/applications/new, tick "Enable Device Flow", and put its client ID here.
const APP: &str = "";
const COMPOSE: [&str; 4] = ["compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"];

pub async fn main(args: &[String]) -> Res<u8> {
    let (name, rest) = args.split_first().map_or(("status", args), |(n, r)| (n.as_str(), r));
    match name {
        "login" => login(rest).await,
        "logout" => logout(),
        "status" => status(rest),
        "repos" | "ls" | "list" => repos(rest).await,
        "clone" => get_it(rest, false).await,
        "run" => get_it(rest, true).await,
        "folder" => folder(rest),
        "report" => report(rest),
        _ => {
            say(USAGE);
            Ok(if ["help", "-h", "--help"].contains(&name) { 0 } else { 1 })
        }
    }
}

// ---- what is remembered ----

fn home() -> Res<PathBuf> {
    Ok(std::env::home_dir().ok_or("this user has no home folder")?.join(".cr8"))
}

/// Who is signed in, the folder for repositories, and where each one is.
fn saved() -> Value {
    let v = home().map(|h| login::read(&h.join("github.json"))).unwrap_or_default();
    if v.is_object() { v } else { json!({}) }
}

fn save(v: &Value) -> Res<()> {
    login::save(&home()?.join("github.json"), v)
}

fn or(name: &str, usual: &str) -> String {
    std::env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| usual.into())
}

/// GitHub's address. A company's own GitHub works too: CR8_GITHUB=https://github.example.com
fn site() -> String {
    or("CR8_GITHUB", "https://github.com").trim_end_matches('/').to_owned()
}

fn app() -> String {
    or("CR8_GITHUB_APP", APP)
}

/// GitHub's own program. A window that was opened from the Dock does not know where Homebrew puts it.
fn gh() -> Option<String> {
    let host = site().split("://").nth(1)?.to_owned();
    ["gh", "/opt/homebrew/bin/gh", "/usr/local/bin/gh"].iter().find_map(|p| ask(p, &["auth", "token", "--hostname", &host], "")).filter(|t| !t.is_empty())
}

fn token() -> Res<String> {
    let v = saved();
    let found = match (v["user"].as_str(), v["from"].as_str()) {
        // A login only ever goes to the GitHub it is for.
        (Some(_), _) if text(&v["site"]) != site() => None,
        (Some(_), Some("gh")) => return gh().ok_or_else(|| "the program gh is no longer signed in. Run: gh auth login, or: cr8 github login".into()),
        (Some(user), _) => match v["token"].as_str() {
            Some(t) => {
                login::move_secret(&home()?.join("github.json"), v.clone(), &["token"], &key(), user);
                Some(t.to_owned())
            }
            None => login::secret(&key(), user),
        },
        _ => None,
    };
    found.ok_or_else(|| "GitHub is not connected. Run: cr8 github login".into())
}

/// The login's name where the system keeps passwords.
fn key() -> String {
    let site = site();
    if site == "https://github.com" { "GitHub".into() } else { format!("GitHub {site}") }
}

// ---- talking to GitHub ----

/// One request. The settings go in through curl's input, because its command line can be seen by others.
fn curl(url: &str, headers: &[String], body: &str) -> Res<Value> {
    let quoted = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r"));
    let mut settings = format!("url = {}\ndata-raw = {}\nuser-agent = \"cr8\"\nheader = \"Accept: application/json\"\n", quoted(url), quoted(body));
    for h in headers {
        settings += &format!("header = {}\n", quoted(h));
    }
    // -q: whatever the user's own .curlrc says is not meant for this.
    let mut c = Command::new("curl").args(["-q", "-sS", "--max-time", "60", "-w", "\n%{http_code}", "-K", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("the program curl is needed to talk to GitHub: {e}"))?;
    c.stdin.take().ok_or("curl has no input")?.write_all(settings.as_bytes())?;
    let out = c.wait_with_output()?;
    if !out.status.success() {
        return Err(format!("GitHub cannot be reached: {}", String::from_utf8_lossy(&out.stderr).trim()).into());
    }
    let all = String::from_utf8_lossy(&out.stdout);
    let (body, code) = all.rsplit_once('\n').unwrap_or(("", &all));
    let answer: Value = serde_json::from_str(body).unwrap_or_default();
    match code {
        "200" | "201" => Ok(answer),
        "401" => Err("GitHub does not accept this login, or no longer. Run: cr8 github login".into()),
        _ => Err(format!("GitHub answered {code}: {}", answer["message"].as_str().unwrap_or("no reason given")).into()),
    }
}

fn query(token: &str, query: &str, variables: Value) -> Res<Value> {
    let site = site();
    let url = if site == "https://github.com" { "https://api.github.com/graphql".into() } else { format!("{site}/api/graphql") };
    let v = curl(&url, &["Content-Type: application/json".into(), format!("Authorization: Bearer {token}")], &json!({ "query": query, "variables": variables }).to_string())?;
    // An organization that wants another kind of login only hides its own repositories.
    if v["data"]["viewer"].is_null() && v["data"]["repository"].is_null() {
        return Err(v["errors"][0]["message"].as_str().map_or("GitHub's answer cannot be read".into(), |m| format!("GitHub: {m}")).into());
    }
    Ok(v["data"].clone())
}

// ---- connecting ----

async fn login(args: &[String]) -> Res<u8> {
    let a = args::read("github login", args, &[",token-stdin", ",gh", ",browser", ",format="], true)?;
    no_more(&a, 0)?;
    let terminal = std::io::stdin().is_terminal();
    let (token, from) = if a.on("token-stdin") {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        (s.trim().to_owned(), "token")
    } else if a.on("gh") {
        (gh().ok_or("the program gh is not installed or not signed in. Run: gh auth login")?, "gh")
    } else if a.on("browser") || !app().is_empty() {
        (browser(a.get("format") == Some("json")).await?, "browser")
    } else if let Some(t) = gh().filter(|_| terminal && terminal::ask("The program gh is signed in to GitHub. Use its login?")) {
        (t, "gh")
    } else if terminal {
        eprintln!("Make an access token here, and copy it: {}", new_token());
        let hidden = Terminal::silent();
        eprint!("Access token: ");
        let mut s = String::new();
        std::io::stdin().read_line(&mut s)?;
        drop(hidden);
        eprintln!();
        (s.trim().to_owned(), "token")
    } else {
        return Err("say how: --token-stdin or --gh".into());
    };
    if token.is_empty() || token.contains(char::is_whitespace) {
        return Err("that is not an access token".into());
    }
    let user = text(&query(&token, "{viewer{login}}", json!({}))?["viewer"]["login"]);
    let _ = forget(); // the one before
    let mut v = saved();
    v["user"] = json!(user);
    v["from"] = json!(from);
    v["site"] = json!(site());
    if from != "gh" {
        // gh's stays with gh.
        if let Some(token) = login::keep(&key(), &user, &token)? {
            v["token"] = json!(token);
        }
    }
    save(&v)?;
    say(&if a.get("format") == Some("json") { json!({ "user": user }).to_string() } else { format!("Connected to GitHub as {user}. Your repositories: cr8 github repos") });
    Ok(0)
}

fn new_token() -> String {
    format!("{}/settings/tokens/new?description=Cr8&scopes=repo", site())
}

/// GitHub shows a page where the user types a short code. We ask every few seconds whether that has happened.
async fn browser(for_the_window: bool) -> Res<String> {
    let app = app();
    if app.is_empty() {
        return Err("this version of Cr8 cannot sign in with the browser yet. Use --gh or --token-stdin".into());
    }
    let s = curl(&format!("{}/login/device/code", site()), &[], &format!("client_id={}&scope=repo", enc(&app)))?;
    let (Some(code), Some(page), Some(device)) = (s["user_code"].as_str(), s["verification_uri"].as_str(), s["device_code"].as_str()) else { return Err(refused(&s)) };
    if for_the_window {
        say(&json!({ "code": code, "page": page }).to_string());
    } else {
        eprintln!("Open {page} and type this code: {code}");
    }
    let mut wait = s["interval"].as_u64().unwrap_or(5);
    let end = std::time::Instant::now() + Duration::from_secs(s["expires_in"].as_u64().unwrap_or(900));
    while std::time::Instant::now() < end {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        let r = curl(&format!("{}/login/oauth/access_token", site()), &[], &format!("client_id={}&device_code={}&grant_type=urn:ietf:params:oauth:grant-type:device_code", enc(&app), enc(device)))?;
        match (r["access_token"].as_str(), r["error"].as_str()) {
            (Some(t), _) => return Ok(t.into()),
            (_, Some("authorization_pending")) => {}
            (_, Some("slow_down")) => wait = r["interval"].as_u64().unwrap_or(wait + 5),
            _ => return Err(refused(&r)),
        }
    }
    Err("nobody typed the code in time. Try again".into())
}

fn refused(v: &Value) -> crate::Error {
    match v["error"].as_str() {
        Some("access_denied") => "you did not allow it on GitHub".into(),
        Some("expired_token") => "nobody typed the code in time. Try again".into(),
        _ => format!("GitHub refused: {}", v["error_description"].as_str().unwrap_or("no reason given")).into(),
    }
}

/// Takes the login out. The folder and what was cloned stay.
fn forget() -> Res<Option<String>> {
    let mut v = saved();
    let Some(user) = v["user"].as_str().map(str::to_owned) else { return Ok(None) };
    if v["from"] != "gh" && v["token"].is_null() {
        login::forget_secret(&key(), &user);
    }
    for k in ["user", "from", "site", "token"] {
        v.as_object_mut().unwrap().remove(k);
    }
    save(&v)?;
    Ok(Some(user))
}

fn logout() -> Res<u8> {
    let user = forget()?.ok_or("GitHub is not connected")?;
    say(&format!("Signed out {user}. What you cloned stays"));
    Ok(0)
}

fn status(args: &[String]) -> Res<u8> {
    let a = args::read("github status", args, &[",format="], true)?;
    let v = saved();
    let user = v["user"].as_str().filter(|_| text(&v["site"]) == site());
    if a.get("format") == Some("json") {
        // What the window needs to know before it asks how to connect.
        let places: serde_json::Map<String, Value> = v["places"].as_object().into_iter().flatten().filter(|p| is_there(p.1)).map(|(k, p)| (k.clone(), p.clone())).collect();
        say(&json!({ "user": user, "folder": v["folder"], "places": places, "browser": !app().is_empty(), "gh": user.is_none() && gh().is_some(), "newToken": new_token(), "version": env!("CARGO_PKG_VERSION") }).to_string());
        return Ok(0);
    }
    say(&match user {
        Some(u) => format!("Connected to GitHub as {u}.\nRepositories go into: {}", v["folder"].as_str().unwrap_or("not chosen yet")),
        None => "GitHub is not connected. Run: cr8 github login".into(),
    });
    Ok(0)
}

/// Opens an issue about Cr8 in the user's own name, and prints its address.
fn report(args: &[String]) -> Res<u8> {
    no_more(&args::read("github report", args, &[], true)?, 0)?;
    if site() != "https://github.com" {
        return Err("Cr8 is on github.com, and you are connected to another GitHub".into());
    }
    let token = token()?;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let v: Value = serde_json::from_str(&input)?;
    let issue = json!({ "title": v["title"], "body": v["body"], "labels": v["labels"] });
    let made = curl("https://api.github.com/repos/Admin-or-Admin/Cr8/issues", &["Content-Type: application/json".into(), format!("Authorization: Bearer {token}")], &issue.to_string())?;
    say(made["html_url"].as_str().ok_or("GitHub's answer cannot be read")?);
    Ok(0)
}

fn folder(args: &[String]) -> Res<u8> {
    let a = args::read("github folder", args, &[], true)?;
    no_more(&a, 1)?;
    if let Some(dir) = a.rest.first() {
        choose(dir)?;
    }
    say(saved()["folder"].as_str().unwrap_or("not chosen yet"));
    Ok(0)
}

fn choose(dir: &str) -> Res<PathBuf> {
    let dir = containers::whole_path(Path::new(dir))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut v = saved();
    v["folder"] = json!(dir);
    save(&v)?;
    Ok(dir)
}

// ---- the list ----

/// What a repository brings along for Docker in its main folder.
fn kind(has: impl Fn(&str) -> bool) -> &'static str {
    if COMPOSE.iter().any(|f| has(f)) { "compose" } else if has("Dockerfile") { "dockerfile" } else { "" }
}

fn list(token: &str) -> Res<Vec<Value>> {
    let all = "[OWNER,COLLABORATOR,ORGANIZATION_MEMBER]";
    let q = format!("query($after:String){{viewer{{repositories(first:100,after:$after,affiliations:{all},ownerAffiliations:{all},orderBy:{{field:PUSHED_AT,direction:DESC}}){{pageInfo{{hasNextPage endCursor}}nodes{{nameWithOwner description isPrivate pushedAt primaryLanguage{{name}}t:object(expression:\"HEAD:\"){{...on Tree{{entries{{name type}}}}}}p:object(expression:\"HEAD:package.json\"){{...on Blob{{text}}}}}}}}}}}}");
    let places = saved()["places"].clone();
    let (mut out, mut unclear, mut after) = (vec![], vec![], Value::Null);
    loop {
        let page = query(token, &q, json!({ "after": after }))?["viewer"]["repositories"].clone();
        for r in page["nodes"].as_array().into_iter().flatten().filter(|r| r["nameWithOwner"].is_string()) {
            let name = text(&r["nameWithOwner"]);
            let root = entries(&r["t"]);
            let files: Vec<&str> = root.iter().map(|e| e.0).collect();
            let package: Value = serde_json::from_str(r["p"]["text"].as_str().unwrap_or("")).unwrap_or_default();
            let (kind, with) = match (kind(|f| files.contains(&f)), detect::guess(&files)) {
                ("", Some(w)) => detect::not_for_containers(&package).map_or(("guess", w), |what| ("", what)),
                ("", None) => {
                    if root.iter().any(|e| e.1 && detect::worth_a_look(&files, e.0)) {
                        unclear.push(out.len());
                    }
                    ("", "")
                }
                (k, _) => (k, ""),
            };
            let place = Some(&places[&name]).filter(|p| is_there(p));
            out.push(json!({ "Name": name, "About": text(&r["description"]), "Private": r["isPrivate"], "Pushed": seconds(&r["pushedAt"]), "Language": text(&r["primaryLanguage"]["name"]), "Kind": kind, "With": with, "Folder": place }));
        }
        if page["pageInfo"]["hasNextPage"] != true {
            break;
        }
        after = page["pageInfo"]["endCursor"].clone();
    }
    // Some keep their programs in folders. GitHub gives up on too many of those at once, so a few at a time.
    let found: Vec<(usize, String)> = std::thread::scope(|s| {
        let out = &out;
        let all: Vec<_> = unclear.chunks(10).map(|some| s.spawn(move || below(token, some, out))).collect();
        all.into_iter().flat_map(|t| t.join().unwrap_or_default()).collect()
    });
    for (i, with) in found {
        out[i]["Kind"] = json!("guess");
        out[i]["With"] = json!(with);
    }
    Ok(out)
}

/// The names in a folder on GitHub, and which of them are folders.
fn entries(tree: &Value) -> Vec<(&str, bool)> {
    tree["entries"].as_array().into_iter().flatten().filter_map(|e| Some((e["name"].as_str()?, e["type"] == "tree"))).collect()
}

/// What is in the folders of some repositories. If GitHub does not say, they are listed as unclear, which is no reason to fail.
fn below(token: &str, some: &[usize], all: &[Value]) -> Vec<(usize, String)> {
    let one = |i: &usize| {
        let name = text(&all[*i]["Name"]);
        let (owner, name) = name.split_once('/').unwrap_or_default();
        format!(" r{i}:repository(owner:{},name:{}){{t:object(expression:\"HEAD:\"){{...on Tree{{entries{{name type object{{...on Tree{{entries{{name type}}}}}}}}}}}}}}", json!(owner), json!(name))
    };
    let v = query(token, &format!("{{viewer{{login}}{}}}", some.iter().map(one).collect::<String>()), json!({})).unwrap_or_default();
    some.iter().filter_map(|i| {
        let tree = &v[format!("r{i}")]["t"];
        let root: Vec<&str> = entries(tree).iter().map(|e| e.0).collect();
        let found: Vec<String> = tree["entries"].as_array()?.iter().filter_map(|e| {
            let dir = e["name"].as_str().filter(|d| e["type"] == "tree" && detect::worth_a_look(&root, d))?;
            let inside: Vec<&str> = entries(&e["object"]).iter().map(|e| e.0).collect();
            Some(format!("{} in {dir}", detect::guess_below(dir, &inside)?))
        }).collect();
        (1..=detect::MOST).contains(&found.len()).then(|| (*i, found.join(", ")))
    }).collect()
}

/// Someone may have deleted the clone.
fn is_there(place: &Value) -> bool {
    place.as_str().is_some_and(|p| Path::new(p).join(".git").exists())
}

async fn repos(args: &[String]) -> Res<u8> {
    let a = args::read("github repos", args, &[",format="], true)?;
    no_more(&a, 1)?;
    let word = a.rest.first().map(|w| w.to_lowercase()).unwrap_or_default();
    let mut all = list(&token()?)?;
    all.retain(|r| text(&r["Name"]).to_lowercase().contains(&word));
    if a.get("format") == Some("json") {
        say(&json!(all).to_string());
        return Ok(0);
    }
    for r in &mut all {
        r["With"] = json!(match r["Kind"].as_str() { Some("compose") => "compose file".to_owned(), Some("dockerfile") => "Dockerfile".into(), _ => Some(text(&r["With"])).filter(|w| !w.is_empty()).unwrap_or("-".into()) });
        r["Day"] = json!(date(r["Pushed"].as_i64().unwrap_or(0)).get(..10));
        r["Folder"] = json!(r["Folder"].as_str().unwrap_or("-"));
    }
    terminal::show(1, format::list(&all, &[("REPOSITORY", "Name"), ("RUNS WITH", "With"), ("LAST PUSH", "Day"), ("FOLDER", "Folder")], a.get("format"))?.as_bytes());
    Ok(0)
}

// ---- clone, build, run ----

/// "https://github.com/me/app.git", "me/app" or "app" as owner and name. Nothing else gets through: both become part of paths.
fn parts(s: &str, me: &str) -> Res<(String, String)> {
    let site = site();
    let host = site.split("://").nth(1).unwrap_or("");
    let s = s.trim().trim_end_matches('/');
    let s = s.strip_prefix(&site).or_else(|| s.strip_prefix(&format!("git@{host}:"))).or_else(|| s.strip_prefix(host)).unwrap_or(s).trim_start_matches('/');
    let s = s.strip_suffix(".git").unwrap_or(s);
    let (owner, name) = s.split_once('/').unwrap_or((me, s));
    let good = |x: &str| !x.is_empty() && !x.starts_with(['-', '.']) && x.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    // A repository may be called .github, but never . or ..
    let named = |x: &str| good(x) || x.strip_prefix('.').is_some_and(good);
    if good(owner) && named(name) { Ok((owner.into(), name.into())) } else { Err(format!("{s:?} is not a repository. Write it like OWNER/NAME").into()) }
}

/// git, which gets the login from us for GitHub alone, and does not keep it.
fn git(token: Option<&str>) -> Command {
    let mut c = Command::new("git");
    c.env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    if let Some(t) = token {
        let key = format!("credential.{}.helper", site());
        c.env("CR8_GIT_TOKEN", t).args(["-c", &format!("{key}="), "-c", &format!("{key}=!f() {{ test \"$1\" = get && echo username=x-access-token && echo \"password=$CR8_GIT_TOKEN\"; }}; f")]);
    }
    c
}

fn no_git(e: std::io::Error) -> String {
    format!("the program git is needed: {e}")
}

/// Whether this folder is a clone of that repository.
fn is_clone(dir: &Path, repo: &str) -> bool {
    let out = git(None).arg("-C").arg(dir).args(["remote", "get-url", "origin"]).stderr(Stdio::null()).output();
    dir.join(".git").exists() && out.is_ok_and(|o| parts(&String::from_utf8_lossy(&o.stdout), "").is_ok_and(|(o, n)| format!("{o}/{n}").eq_ignore_ascii_case(repo)))
}

/// Clones a repository, or gets what is new in it. Returns its folder.
fn fetch(repo: &str, token: Option<&str>, to: Option<&str>) -> Res<PathBuf> {
    let name = repo.split('/').next_back().unwrap_or(repo);
    let known = saved()["places"][repo].as_str().map(PathBuf::from).filter(|p| to.is_none() && is_clone(p, repo));
    let dir = match (known, to, saved()["folder"].as_str()) {
        (Some(p), ..) => p,
        (_, Some(d), _) => containers::whole_path(Path::new(d))?.join(name),
        (_, _, Some(d)) => Path::new(d).join(name),
        _ => {
            let usual = std::env::home_dir().ok_or("this user has no home folder")?.join("Cr8");
            if !std::io::stdin().is_terminal() {
                return Err("choose a folder for your repositories first: cr8 github folder DIR, or --to DIR".into());
            }
            eprint!("Which folder should your repositories go into? [{}] ", usual.display());
            let mut s = String::new();
            std::io::stdin().read_line(&mut s)?;
            choose(if s.trim().is_empty() { usual.to_str().ok_or("a bad folder name")? } else { s.trim() })?.join(name)
        }
    };
    if is_clone(&dir, repo) {
        say(&format!("Looking for changes in {}", dir.display()));
        let out = git(token).arg("-C").arg(&dir).args(["pull", "--ff-only"]).output().map_err(no_git)?;
        if !out.status.success() {
            // Someone works on it. That is never undone, and what is there can still run.
            let why = String::from_utf8_lossy(&out.stderr);
            eprintln!("cr8: it stays as it is on this computer, because git could not update it: {}", why.lines().find(|l| l.starts_with("error:") || l.starts_with("fatal:")).unwrap_or("no reason given"));
        }
    } else {
        if dir.read_dir().is_ok_and(|mut d| d.next().is_some()) || dir.is_file() {
            return Err(format!("there is already something else in {}. Choose another folder with --to", dir.display()).into());
        }
        std::fs::create_dir_all(dir.parent().ok_or("a bad folder")?)?;
        if !git(token).args(["clone", "--progress", "--", &format!("{}/{repo}.git", site())]).arg(&dir).status().map_err(no_git)?.success() {
            return Err(format!("{repo} could not be cloned").into());
        }
    }
    if dir.join(".gitmodules").exists() && !git(token).arg("-C").arg(&dir).args(["submodule", "update", "--init", "--recursive"]).status()?.success() {
        eprintln!("cr8: a repository inside this one could not be cloned, so parts may be missing");
    }
    let mut v = saved();
    v["places"][repo] = json!(dir);
    save(&v)?;
    Ok(dir)
}

async fn get_it(args: &[String], run: bool) -> Res<u8> {
    let a = args::read(if run { "github run" } else { "github clone" }, args, &[",to="], true)?;
    let [repo] = &a.rest[..] else { return Err("which repository? See: cr8 github repos".into()) };
    let v = saved();
    let (owner, name) = parts(repo, v["user"].as_str().unwrap_or(""))?;
    // What is public needs no login.
    let token = if v["user"].is_null() { None } else { Some(token()?) };
    let dir = fetch(&format!("{owner}/{name}"), token.as_deref(), a.get("to"))?;
    if !run {
        say(&format!("It is in {}", dir.display()));
        return Ok(0);
    }
    start(&format!("{owner}/{name}"), &dir).await
}

async fn start(repo: &str, dir: &Path) -> Res<u8> {
    let place = dir.to_str().ok_or("the folder's name is not text")?;
    let kind = kind(|f| dir.join(f).is_file());
    let plan = match kind {
        "compose" => None,
        "dockerfile" => Some(detect::Plan::plain()),
        _ => Some(detect::look(dir).map_err(|e| format!("{repo} is in {place}, but {e}"))?.ok_or_else(|| format!("{repo} is in {place}, but it has no compose file and no Dockerfile, and Cr8 does not see how to build it"))?),
    };
    let mut words = vec!["--project-directory".to_owned(), place.to_owned()];
    let Some(plan) = plan else {
        // Many projects keep a sample of the settings they need, for everyone to copy.
        let sample = [".env.example", ".env.sample", ".env.template"].iter().map(|f| dir.join(f)).find(|f| f.is_file());
        if let Some(s) = sample.filter(|_| !dir.join(".env").exists()) {
            std::fs::copy(&s, dir.join(".env"))?;
            say(&format!("Made .env from {}. Look into it if something does not work", s.file_name().unwrap_or_default().to_string_lossy()));
        }
        free_name(&compose::project_name(None, place)?, place).await?;
        let code = compose::main(&[&words[..], &["up".to_owned(), "-d".into(), "--build".into()]].concat()).await?;
        return if code == 0 { running(repo, place, false).await } else { Ok(code) };
    };
    let base = home()?.join("github");
    let made = base.join(repo.replace('/', "--"));
    let file = base.join(format!("{}.yaml", repo.replace('/', "--")));
    std::fs::create_dir_all(&base)?;
    let dockerfile = |a: &detect::App| made.join(format!("{}.Dockerfile", a.name));
    if plan.apps.iter().any(|a| a.dockerfile.is_some()) {
        std::fs::create_dir_all(&made)?;
        say(&format!("Found {}. What Cr8 wrote to build it is in {}", plan.about(), made.display()));
    }
    for a in &plan.apps {
        if let Some(t) = &a.dockerfile {
            let f = dockerfile(a);
            std::fs::write(&f, format!("# Made by `cr8 github run`, new each time. To keep it in the project: cr8 init {place}\n{t}"))?;
            let own = std::fs::read_to_string(dir.join(&a.dir).join(".dockerignore")).unwrap_or_default();
            std::fs::write(made.join(format!("{}.Dockerfile.dockerignore", a.name)), format!("{own}\n{}", detect::ignored(a)))?;
        }
    }
    let write = |ports: &[Vec<(u16, u16)>]| std::fs::write(&file, format!("# Made by `cr8 github run`, because {repo} has no compose file.\n{}", plan.compose(place, |a| a.dockerfile.as_ref().map(|_| dockerfile(a).to_string_lossy().into_owned()), ports)));
    let before = std::fs::read_to_string(&file).unwrap_or_default();
    write(&[])?;
    words.splice(0..0, ["-f".to_owned(), file.to_string_lossy().into_owned()]);
    let project = compose::project_name(Some(&words[1]), place)?;
    free_name(&project, place).await?;
    // The images say which ports the programs inside listen on.
    let code = compose::main(&[&words[..], &["build".to_owned()]].concat()).await?;
    if code != 0 {
        return Ok(code);
    }
    let (mut ports, mut taken) = (vec![], vec![]);
    for a in &plan.apps {
        let mut own = vec![];
        for p in image_ports(&format!("{project}-{}", a.name)).await? {
            let host = port_from(&before, &a.name, p).filter(|h| !taken.contains(h)).unwrap_or_else(|| free_port(p, &taken));
            taken.push(host);
            own.push((host, p));
        }
        ports.push(own);
    }
    write(&ports)?;
    let code = compose::main(&[&words[..], &["up".to_owned(), "-d".into()]].concat()).await?;
    if code == 0 { running(repo, place, kind.is_empty()).await } else { Ok(code) }
}

/// Says where it runs. With `guessed`, first looks whether it does, because nobody but us said that this is how it starts.
async fn running(repo: &str, place: &str, guessed: bool) -> Res<u8> {
    let path = format!("/containers/json?all=1&filters={}", filters(&[format!("label=com.docker.compose.project.working_dir={place}")])?);
    let start = std::time::Instant::now();
    let (mut quiet, mut ports);
    loop {
        let list = get(&path).await?;
        let all: Vec<&Value> = list.as_array().into_iter().flatten().collect();
        ports = all.iter().flat_map(|c| c["Ports"].as_array().into_iter().flatten()).filter(|p| p["Type"] == "tcp").filter_map(|p| p["PublicPort"].as_u64()?.try_into().ok()).collect::<Vec<u16>>();
        ports.sort_unstable();
        ports.dedup();
        quiet = vec![];
        if !guessed {
            break;
        }
        if let Some(c) = all.iter().find(|c| c["State"] == "exited") {
            let (id, name) = (text(&c["Id"]), text(&c["Labels"]["com.docker.compose.service"]));
            let code = get(&format!("/containers/{id}/json")).await?["State"]["ExitCode"].as_i64().unwrap_or(1);
            containers::logs(&["--tail".into(), "30".into(), id]).await?;
            if code != 0 {
                return Err(format!("{repo} was built, but {name} stopped with code {code}. The lines above are the last it said").into());
            }
            if ports.is_empty() {
                say(&format!("{repo} ran and is done. Above is what it said"));
                return Ok(0);
            }
        }
        quiet = tokio::task::spawn_blocking({ let ports = ports.clone(); move || ports.into_iter().filter(|p| !answers(*p)).collect::<Vec<_>>() }).await?;
        // One that listens nowhere gets a moment to fail. Others may have to build a page first.
        if start.elapsed() > Duration::from_secs(if ports.is_empty() { 4 } else { 60 }) || (quiet.is_empty() && !ports.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if !quiet.is_empty() {
        eprintln!("cr8: nothing answers yet at port {}. It may still be starting, or only listen to itself (on 127.0.0.1 instead of 0.0.0.0). See what it says with: cr8 logs", quiet.iter().map(u16::to_string).collect::<Vec<_>>().join(", "));
    }
    say(&format!("{repo} runs{}", if ports.is_empty() { ".".into() } else { format!(": {}", ports.iter().map(|p| format!("http://localhost:{p}")).collect::<Vec<_>>().join(" ")) }));
    Ok(0)
}

/// Whether a web server is there. A connection alone says nothing: the engine takes it before the program inside does.
fn answers(port: u16) -> bool {
    let ask = || -> std::io::Result<usize> {
        let mut s = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(1))?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        s.write_all(format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n").as_bytes())?;
        s.read(&mut [0; 16])
    };
    ask().is_ok_and(|n| n > 0)
}

/// Another project with the same name would lose its containers to this one.
async fn free_name(project: &str, place: &str) -> Res<()> {
    let list = get(&format!("/containers/json?all=1&filters={}", filters(&[format!("label=com.docker.compose.project={project}")])?)).await?;
    let other = list.as_array().into_iter().flatten().map(|c| text(&c["Labels"]["com.docker.compose.project.working_dir"])).find(|d| d != place);
    other.map_or(Ok(()), |d| Err(format!("there is already a project called {project}, from {}. Delete that one first, or clone this into a folder with another name", if d.is_empty() { "somewhere else" } else { &d }).into()))
}

/// The port that a container's port had the last time, so that its address stays the same.
fn port_from(file: &str, app: &str, inside: u16) -> Option<u16> {
    let v = compose::parsed(file).ok()?;
    v["services"][app]["ports"].as_array()?.iter().filter_map(Value::as_str).find_map(|p| p.strip_prefix("127.0.0.1:")?.strip_suffix(&format!(":{inside}"))?.parse().ok())
}

/// `taken`: what this project already uses, although nothing listens there yet.
fn free_port(inside: u16, taken: &[u16]) -> u16 {
    // Someone may listen on all addresses, which does not always keep us from listening on one.
    let free = |p: u16| !taken.contains(&p) && TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, p).into(), Duration::from_millis(200)).is_err() && TcpListener::bind((Ipv4Addr::LOCALHOST, p)).is_ok();
    let first = if inside < 1024 { inside + 8000 } else { inside };
    (first..=first.saturating_add(50)).find(|p| free(*p)).or_else(|| Some(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?.local_addr().ok()?.port())).unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repositories() {
        let is = |s: &str| parts(s, "me").map(|(o, n)| format!("{o}/{n}")).unwrap_or_default();
        for (s, wanted) in [("app", "me/app"), ("you/app", "you/app"), ("https://github.com/you/app.git", "you/app"), ("git@github.com:you/app.git\n", "you/app"), ("github.com/you/app/", "you/app"), ("you/.github", "you/.github"), ("you/a.b_c-d", "you/a.b_c-d")] {
            assert_eq!(is(s), wanted, "{s}");
        }
        for bad in ["", "../app", "you/..", "you/.", "you/a/b", "--upload-pack=x", "you/-x", "you/a b", "https://example.com/you/app", "you/a$b"] {
            assert_eq!(is(bad), "", "{bad}");
        }
        assert!(parts("app", "").is_err());
    }

    #[test]
    fn what_it_runs_with() {
        assert_eq!((kind(|f| f == "docker-compose.yml"), kind(|f| f == "Dockerfile"), kind(|_| true), kind(|_| false)), ("compose", "dockerfile", "compose", ""));
    }

    #[test]
    fn ports_stay() {
        let file = "# Made\n{\"services\":{\"app\":{\"ports\":[\"127.0.0.1:8080:80\",\"127.0.0.1:3001:3000\"]}}}\n";
        assert_eq!((port_from(file, "app", 80), port_from(file, "app", 3000), port_from(file, "web", 80), port_from("", "app", 80)), (Some(8080), Some(3001), None, None));
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let p = taken.local_addr().unwrap().port();
        assert_ne!(free_port(p, &[]), p);
        let next = free_port(p, &[]);
        assert_ne!(free_port(p, &[next]), next);
    }
}
