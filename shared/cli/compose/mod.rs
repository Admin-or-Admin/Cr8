//! `cr8 compose`: several containers together, as a compose file describes them.
//! file.rs reads the file, body.rs turns a service into a container's settings, up.rs makes it so, and watch.rs keeps it
//! so while someone works on it. page.rs reloads the browser.
mod body;
mod env;
pub mod file;
mod page;
mod up;
mod watch;
mod yaml;

pub use file::duration;
pub use yaml::read as parsed;

use super::{args::{self, Args}, containers::{self, Exec}, format, images, terminal::{self, say, show}, *};
use crate::{Res, http::*};
use body::*;
use file::{Project, Wish, load};
use hyper::Method;
use serde_json::{Value, json};
use std::{collections::{BTreeMap, HashMap}, io::IsTerminal, time::Duration};
use tokio::sync::mpsc;
use up::*;

const USAGE: &str = "Usage: cr8 compose [-f FILE] [-p NAME] [--profile NAME] [--env-file FILE] COMMAND

  up [-d] [--build]       make and start everything the file describes
  down [-v]               stop and delete it again; -v also deletes its volumes
  ps, logs [-f] [--clear], top, stats, port, images, volumes, config, ls, version
  watch [-d] [--every 2s] hot reload: when a file changes, build and swap in the background
  build, pull, push       images only
  create, start, stop, restart, kill, pause, unpause, rm, scale, wait
  exec SERVICE COMMAND    run something in a container that runs
  run SERVICE COMMAND     run something in a new container
  cp, attach

  Each has --help.";

/// What a project in this folder is called.
pub fn project_name(file: Option<&str>, dir: &str) -> Res<String> {
    Ok(load(&Wish { files: file.map(str::to_owned).into_iter().collect(), dir: Some(dir.to_owned()), ..Default::default() }, true)?.name)
}

pub async fn main(args: &[String]) -> Res<u8> {
    let a = args::read("compose", args, &["f,file=", "p,project-name=", ",project-directory=", ",env-file=", ",profile=", ",ansi=", ",progress=", ",parallel=", ",compatibility", ",all-resources", ",verbose", "v,version", "h,help"], false).map_err(|e| if e.to_string().starts_with(args::HELP) { USAGE.into() } else { e })?;
    if a.on("version") {
        return version(&[]);
    }
    let Some((name, rest)) = a.rest.split_first().filter(|_| !a.on("help")) else {
        say(USAGE);
        return Ok(0);
    };
    let wish = Wish { files: a.all("file"), name: a.get("project-name").map(str::to_owned), dir: a.get("project-directory").map(str::to_owned), env_files: a.all("env-file"), profiles: a.all("profile") };
    match name.as_str() {
        "up" => up(&wish, rest).await,
        "down" => down(&wish, rest).await,
        "ps" => ps(&wish, rest).await,
        "logs" => logs(&wish, rest).await,
        "build" => build(&wish, rest).await,
        "pull" => pull(&wish, rest).await,
        "push" => push(&wish, rest).await,
        "create" => create(&wish, rest).await,
        "start" => start(&wish, rest).await,
        "stop" => stop(&wish, rest).await,
        "restart" => restart(&wish, rest).await,
        "kill" => simple(&wish, "kill", rest).await,
        "pause" => simple(&wish, "pause", rest).await,
        "unpause" => simple(&wish, "unpause", rest).await,
        "rm" => rm(&wish, rest).await,
        "watch" => watch::watch(&wish, rest).await,
        "scale" => scale(&wish, rest).await,
        "wait" => wait(&wish, rest).await,
        "exec" => exec(&wish, rest).await,
        "run" => run(&wish, rest).await,
        "cp" => cp(&wish, rest).await,
        "attach" => attach(&wish, rest).await,
        "top" => top(&wish, rest).await,
        "stats" => stats(&wish, rest).await,
        "port" => port(&wish, rest).await,
        "images" => images_of(&wish, rest).await,
        "volumes" => volumes(&wish, rest).await,
        "config" | "convert" => config(&wish, rest),
        "ls" | "list" => ls(rest).await,
        "version" => version(rest),
        "help" => {
            say(USAGE);
            Ok(0)
        }
        "publish" | "events" | "export" | "commit" | "bridge" | "alpha" => Err(format!("cr8 compose does not have {name} yet").into()),
        _ => Err(format!("there is no command cr8 compose {name:?}. See: cr8 compose --help").into()),
    }
}

/// The containers of the services that were named, or of all.
async fn some(p: &Project, names: &[String], once: bool) -> Res<Vec<Value>> {
    let all = containers_of(&p.name, once).await?;
    if let Some(n) = names.iter().find(|n| !p.services.contains_key(*n) && !p.asleep.contains_key(*n) && !all.iter().any(|c| label(c, SERVICE) == **n)) {
        return Err(format!("there is no service {n}").into());
    }
    Ok(all.into_iter().filter(|c| names.is_empty() || names.contains(&label(c, SERVICE))).collect())
}

/// One container of a service, by its number.
async fn one(p: &Project, service: &str, index: Option<usize>) -> Res<Value> {
    let all = some(p, &[service.to_owned()], false).await?;
    let hit = all.into_iter().filter(|c| c["State"] == "running" || c["State"] == "paused").find(|c| index.is_none_or(|i| label(c, NUMBER) == i.to_string()));
    hit.ok_or_else(|| format!("service {service} is not running").into())
}

/// "shop-web-1" as "web-1".
fn short_name(p: &str, name: &str) -> String {
    name.strip_prefix(&format!("{p}-")).unwrap_or(name).to_owned()
}

fn scales(a: &Args) -> Res<HashMap<String, usize>> {
    a.all("scale").iter().map(|s| parse_scale(s)).collect()
}

fn parse_scale(s: &str) -> Res<(String, usize)> {
    s.split_once('=').and_then(|(n, c)| Some((n.to_owned(), c.parse().ok()?))).ok_or_else(|| format!("{s:?}: write it like web=3").into())
}

async fn orphans(p: &Project, delete: bool, timeout: Option<i64>, show: &Shown) -> Res<()> {
    let lost: Vec<Value> = containers_of(&p.name, false).await?.into_iter().filter(|c| !p.services.contains_key(&label(c, SERVICE)) && !p.asleep.contains_key(&label(c, SERVICE))).collect();
    if lost.is_empty() {
        return Ok(());
    }
    if delete {
        return from_the_end(&levels(lost), |c| up::remove(c, timeout, false, show)).await;
    }
    eprintln!("cr8: these containers belong to services that are no longer in the file: {}. Delete them with --remove-orphans", lost.iter().map(name_of).collect::<Vec<_>>().join(", "));
    Ok(())
}

// ---- up and down ----

async fn up(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read(
        "compose up",
        args,
        &[
            "d,detach", ",build", ",no-build", ",force-recreate", ",no-recreate", ",no-deps", ",no-start", ",always-recreate-deps", "V,renew-anon-volumes", ",remove-orphans", ",abort-on-container-exit", ",abort-on-container-failure", ",exit-code-from=",
            ",attach=", ",no-attach=", ",attach-dependencies", ",no-color", ",no-log-prefix", ",timestamps", ",wait", ",wait-timeout=", "t,timeout=", ",scale=", ",pull=", ",quiet-pull", ",quiet-build", ",menu", "w,watch", ",every=", ",page=", "y,yes",
        ],
        true,
    )?;
    let mut p = up::ready(wish).await?;
    let names = p.choose(&a.rest, !a.on("no-deps"))?;
    let named = if a.rest.is_empty() || a.on("always-recreate-deps") { names.clone() } else { a.rest.clone() };
    let (abort, code_from) = (a.on("abort-on-container-exit") || a.get("exit-code-from").is_some(), a.get("exit-code-from").map(str::to_owned));
    if let Some(n) = code_from.as_ref().filter(|n| !names.contains(n)) {
        return Err(format!("--exit-code-from: there is no service {n}").into());
    }
    let front = !a.on("detach") && !a.on("no-start") && !a.on("wait");
    let screen = if front { Shown::plain() } else { Shown::new() };
    let timeout = a.number("timeout")?;
    let (tell, mut started) = mpsc::unbounded_channel();
    let how = How {
        again: if a.on("force-recreate") { Again::Always } else if a.on("no-recreate") { Again::Never } else { Again::Changed }, start: !a.on("no-start"), build: a.on("build") || a.on("watch"), no_build: a.on("no-build"), pull: a.get("pull").map(str::to_owned), scale: scales(&a)?, timeout,
        fresh_volumes: a.on("renew-anon-volumes"), quiet: a.on("quiet-pull") || a.on("quiet-build"), started: front.then(|| tell.clone()), watch: None,
    };
    let work = async {
        up::fetch(&p, &names, &how, &screen).await?;
        orphans(&p, a.on("remove-orphans"), timeout, &screen).await?;
        ground(&p, &names, &screen).await?;
        settle_all(&p, &names, &named, &how, &screen).await
    };
    if !front {
        work.await?;
        if a.on("wait") {
            let limit = Duration::from_secs(a.number("wait-timeout")?.unwrap_or(u32::MAX as u64));
            let ready = together(names.iter().map(|n| wait_for(&p.name, n, "ready", Some(&screen))));
            for r in tokio::time::timeout(limit, ready).await.map_err(|_| "not everything was ready in time")? {
                r?;
            }
        }
        if a.on("watch") {
            return watch::detach(wish, &a, &p.name, watch::chosen_timer(&a, &p.name)?).await;
        }
        return Ok(0);
    }

    // In front: everything's output, until all of it has ended or someone presses Ctrl+C.
    let wanted = |n: &String| {
        let picked = a.all("attach");
        let shown = if picked.is_empty() { a.rest.is_empty() || a.on("attach-dependencies") || a.rest.contains(n) } else { picked.contains(n) };
        shown && !a.all("no-attach").contains(n) && (p.services[n]["attach"].is_null() || file::is_on(&p.services[n]["attach"]))
    };
    let look = Look { color: !a.on("no-color") && std::io::stdout().is_terminal(), prefix: !a.on("no-log-prefix"), wide: names.iter().filter(|n| wanted(n)).map(|n| p.services[n]["container_name"].as_str().map_or(n.len() + 2, str::len)).max().unwrap_or(0) };
    let (tell_end, mut ended) = mpsc::unbounded_channel();
    let (mut running, mut number, mut ready) = (0, 0, false);
    let mut code = None;
    let interrupted = terminal::interrupted();
    let watching = async {
        if a.on("watch") { watch::beside_up(wish, &a, &p.name, Some(tell)).await } else { std::future::pending().await }
    };
    tokio::pin!(interrupted, work, watching);
    loop {
        tokio::select! {
            r = &mut work, if !ready => {
                r?;
                ready = true;
            }
            r = &mut watching, if ready => return r.map(|()| 0),
            Some(mut c) = started.recv() => {
                if wanted(&text(&c["Service"])) || abort {
                    c["Short"] = json!(short_name(&p.name, &text(&c["Name"])));
                    tokio::spawn(up::follow(c, look.clone(), number, a.on("timestamps"), tell_end.clone()));
                    (running, number) = (running + 1, number + 1);
                }
            }
            Some((service, exit)) = ended.recv() => {
                running -= 1;
                let failed = a.on("abort-on-container-failure") && exit != 0;
                if abort || failed {
                    if code_from.as_ref().is_none_or(|n| *n == service) {
                        code = Some(exit);
                    }
                    break;
                }
            }
            () = &mut interrupted => {
                code = Some(130);
                break;
            }
        }
        // What was started is on its way through the channel before the work is done.
        if ready && running == 0 && started.is_empty() && !a.on("watch") {
            return Ok(0);
        }
    }
    watch::end(&p.name).await;
    eprintln!("Stopping. Press Ctrl+C again to end everything at once.");
    let all: Vec<Value> = containers_of(&p.name, false).await?.into_iter().filter(|c| names.contains(&label(c, SERVICE))).collect();
    let groups = levels(all.clone());
    tokio::select! {
        r = stop_all(&groups, timeout, &screen) => r?,
        () = terminal::interrupted() => {
            for r in together(all.iter().map(|c| { let path = format!("/containers/{}/kill", text(&c["Id"])); async move { post(&path, Value::Null).await } })).await {
                drop(r); // those that ended meanwhile
            }
        }
    }
    if let (Some(n), None) = (&code_from, code) {
        code = get(&format!("/containers/{}/json", text(&some(&p, std::slice::from_ref(n), false).await?.first().ok_or("it is gone")?["Id"]))).await?["State"]["ExitCode"].as_i64();
    }
    // What the containers still said on their way out.
    let last = async { while running > 0 && ended.recv().await.is_some() { running -= 1 } };
    let _ = tokio::time::timeout(Duration::from_millis(500), last).await;
    Ok(code.unwrap_or(0) as u8)
}

async fn stop_all(groups: &[Vec<Value>], timeout: Option<i64>, screen: &Shown) -> Res<()> {
    from_the_end(groups, |c| async move {
        if c["State"] != "running" && c["State"] != "paused" {
            return Ok(());
        }
        let title = format!("Container {}", name_of(c));
        screen.set(&title, "Stopping");
        post(&format!("/containers/{}/stop{}", text(&c["Id"]), timeout.map_or(String::new(), |t| format!("?t={t}"))), Value::Null).await?;
        screen.set(&title, "Stopped");
        Ok(())
    })
    .await
}

async fn down(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose down", args, &["v,volumes", ",remove-orphans", ",rmi=", "t,timeout="], true)?;
    let p = load(wish, false)?;
    if a.rest.is_empty() {
        watch::end(&p.name).await;
    }
    let (screen, timeout) = (Shown::new(), a.number("timeout")?);
    // Those of `run` go too, because the networks are taken away from under them.
    let all: Vec<Value> = some(&p, &a.rest, true).await?.into_iter().filter(|c| a.on("remove-orphans") || p.services.is_empty() || p.services.contains_key(&label(c, SERVICE)) || p.asleep.contains_key(&label(c, SERVICE))).collect();
    from_the_end(&levels(all), |c| up::remove(c, timeout, a.on("volumes"), &screen)).await?;
    if !a.rest.is_empty() {
        return Ok(0);
    }
    if !a.on("remove-orphans") {
        orphans(&p, false, None, &screen).await?;
    }
    let own = filters(&[format!("label={PROJECT}={}", p.name)])?;
    for n in get(&format!("/networks?filters={own}")).await?.as_array().into_iter().flatten() {
        let name = text(&n["Name"]);
        match call(Method::DELETE, &format!("/networks/{}", text(&n["Id"])), empty()).await {
            Ok(_) => screen.set(&format!("Network {name}"), "Removed"),
            Err(e) => eprintln!("cr8: the network {name} stays: {e}"),
        }
    }
    if a.on("volumes") {
        for v in get(&format!("/volumes?filters={own}")).await?["Volumes"].as_array().into_iter().flatten() {
            let name = text(&v["Name"]);
            match call(Method::DELETE, &format!("/volumes/{}", enc(&name)), empty()).await {
                Ok(_) => screen.set(&format!("Volume {name}"), "Removed"),
                Err(e) => eprintln!("cr8: the volume {name} stays: {e}"),
            }
        }
    }
    if let Some(which) = a.get("rmi") {
        for (n, s) in p.services.iter().chain(&p.asleep).filter(|s| which == "all" || s.1["image"].is_null()) {
            let image = image_name(&p, n, s);
            if call(Method::DELETE, &format!("/images/{}", images::path(&image)), empty()).await.is_ok() {
                screen.set(&format!("Image {image}"), "Removed");
            }
        }
    }
    Ok(0)
}

async fn create(wish: &Wish, args: &[String]) -> Res<u8> {
    let mut all = args.to_vec();
    all.push("--no-start".into());
    up(wish, &all).await
}

async fn scale(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose scale", args, &[",no-deps"], true)?;
    let wanted: HashMap<String, usize> = a.rest.iter().map(|s| parse_scale(s)).collect::<Res<_>>()?;
    let mut p = up::ready(wish).await?;
    let named: Vec<String> = wanted.keys().cloned().collect();
    if named.is_empty() {
        return Err("which service? For example: cr8 compose scale web=3".into());
    }
    let names = p.choose(&named, !a.on("no-deps"))?;
    let (screen, how) = (Shown::new(), How { scale: wanted, ..Default::default() });
    up::fetch(&p, &names, &how, &screen).await?;
    ground(&p, &names, &screen).await?;
    settle_all(&p, &names, &named, &how, &screen).await.map(|()| 0)
}

// ---- images ----

async fn build(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose build", args, &[",no-cache", ",pull", ",push", "q,quiet", ",build-arg=", ",with-dependencies", "m,memory=", ",ssh=", ",builder=", ",progress="], true)?;
    let mut p = load(wish, true)?;
    let names: Vec<String> = p.choose(&a.rest, a.on("with-dependencies"))?.into_iter().filter(|n| !p.services[n]["build"].is_null()).collect();
    for n in &names {
        let b = &mut p.services.get_mut(n).unwrap()["build"];
        for arg in a.all("build-arg").into_iter().filter_map(containers::from_here) {
            let (k, v) = arg.split_once('=').unwrap_or((&arg, ""));
            b["args"][k] = json!(v);
        }
        for s in a.all("ssh") {
            containers::push(&mut b["ssh"], json!(s));
        }
    }
    if names.is_empty() {
        eprintln!("There is nothing to build.");
    }
    build_all(&p, &names, a.on("no-cache"), a.on("pull"), a.on("quiet"), None).await?;
    for n in &names {
        let image = image_name(&p, n, &p.services[n]);
        eprintln!("Image {image} Built");
        if a.on("push") {
            images::push(&[image]).await?;
        }
    }
    Ok(0)
}

async fn pull(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose pull", args, &["q,quiet", ",ignore-buildable", ",include-deps", ",ignore-pull-failures", ",policy="], true)?;
    let mut p = load(wish, true)?;
    let mut list = BTreeMap::new();
    for n in p.choose(&a.rest, a.on("include-deps"))? {
        let s = &p.services[&n];
        let image = image_name(&p, &n, s);
        // What is built here is nowhere to be downloaded, unless it has a name of its own.
        let skip = s["image"].is_null() || !s["build"].is_null() && a.on("ignore-buildable") || a.get("policy") == Some("missing") && image_id(&image).await.is_some();
        if !skip {
            list.insert(image, text(&s["platform"]));
        }
    }
    match up::pull(list, &Shown::new(), a.on("quiet")).await {
        Err(e) if a.on("ignore-pull-failures") => {
            eprintln!("cr8: {e}");
            Ok(0)
        }
        r => r.map(|()| 0),
    }
}

async fn push(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose push", args, &["q,quiet", ",include-deps", ",ignore-push-failures"], true)?;
    let mut p = load(wish, true)?;
    for n in p.choose(&a.rest, a.on("include-deps"))? {
        let s = &p.services[&n];
        if s["build"].is_null() || s["image"].is_null() {
            continue;
        }
        match images::push(&[image_name(&p, &n, s)]).await {
            Err(e) if a.on("ignore-push-failures") => eprintln!("cr8: {e}"),
            r => drop(r?),
        }
    }
    Ok(0)
}

async fn images_of(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose images", args, &["q,quiet", ",format="], true)?;
    let p = load(wish, false)?;
    let mut rows = vec![];
    for c in some(&p, &a.rest, false).await? {
        let i = get(&format!("/images/{}/json", images::path(&text(&c["ImageID"])))).await.unwrap_or_default();
        let (name, tag) = images::split_tag(&text(&c["Image"]));
        rows.push(json!({ "ContainerName": name_of(&c), "Repository": name, "Tag": if tag.is_empty() { "latest".into() } else { tag }, "ID": id(&c["ImageID"], false), "Size": size(i["Size"].as_f64().unwrap_or(0.0)) }));
    }
    if a.on("quiet") {
        rows.iter().for_each(|r| say(&text(&r["ID"])));
        return Ok(0);
    }
    show(1, format::list(&rows, &[("CONTAINER", "ContainerName"), ("REPOSITORY", "Repository"), ("TAG", "Tag"), ("IMAGE ID", "ID"), ("SIZE", "Size")], a.get("format"))?.as_bytes());
    Ok(0)
}

// ---- containers that are already there ----

async fn start(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose start", args, &[",wait", ",wait-timeout="], true)?;
    let p = load(wish, false)?;
    let all = some(&p, &a.rest, false).await?;
    if all.is_empty() {
        return Err("there are no containers yet. Make them with: cr8 compose up -d".into());
    }
    let screen = Shown::new();
    // Each as soon as what it needs is ready. In a circle, nobody waits for those that come with or after them.
    let all: Vec<(usize, Value, tokio::sync::watch::Sender<bool>)> = levels(all).into_iter().enumerate().flat_map(|(n, l)| l.into_iter().map(move |c| (n, c, tokio::sync::watch::channel(false).0))).collect();
    let (p, screen, everyone) = (&p, &screen, &all);
    for r in together(everyone.iter().map(|(level, c, done)| async move {
        let work = async {
            for need in label(c, NEEDS).split(',') {
                let mut parts = need.split(':');
                if let (Some(n), Some(condition)) = (parts.next().filter(|n| !n.is_empty()), parts.next()) {
                    for (_, _, other) in everyone.iter().filter(|o| o.0 < *level && label(&o.1, SERVICE) == n) {
                        let _ = other.subscribe().wait_for(|d| *d).await;
                    }
                    wait_for(&p.name, n, condition, Some(screen)).await?;
                }
            }
            if c["State"] != "running" {
                post(&format!("/containers/{}/start", text(&c["Id"])), Value::Null).await?;
                screen.set(&format!("Container {}", name_of(c)), "Started");
            }
            Res::Ok(())
        };
        let result = work.await;
        done.send_replace(true);
        result
    })).await {
        r?;
    }
    if a.on("wait") {
        let names: Vec<String> = some(p, &a.rest, false).await?.iter().map(|c| label(c, SERVICE)).collect();
        let limit = Duration::from_secs(a.number("wait-timeout")?.unwrap_or(u32::MAX as u64));
        for r in tokio::time::timeout(limit, together(names.iter().map(|n| wait_for(&p.name, n, "ready", Some(screen))))).await.map_err(|_| "not everything was ready in time")? {
            r?;
        }
    }
    Ok(0)
}

async fn stop(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose stop", args, &["t,timeout="], true)?;
    let p = load(wish, false)?;
    if a.rest.is_empty() {
        watch::end(&p.name).await;
    }
    stop_all(&levels(some(&p, &a.rest, false).await?), a.number("timeout")?, &Shown::new()).await.map(|()| 0)
}

async fn restart(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose restart", args, &["t,timeout=", ",no-deps"], true)?;
    let p = load(wish, false)?;
    let t = a.number::<i64>("timeout")?.map_or(String::new(), |t| format!("?t={t}"));
    let (screen, t) = (Shown::new(), &t);
    for level in levels(some(&p, &a.rest, false).await?) {
        for r in together(level.iter().map(|c| async {
            post(&format!("/containers/{}/restart{t}", text(&c["Id"])), Value::Null).await?;
            screen.set(&format!("Container {}", name_of(c)), "Restarted");
            Res::Ok(())
        })).await {
            r?;
        }
    }
    Ok(0)
}

async fn simple(wish: &Wish, verb: &'static str, args: &[String]) -> Res<u8> {
    let a = args::read(verb, args, if verb == "kill" { &["s,signal=", ",remove-orphans"] } else { &[] }, true)?;
    let p = load(wish, false)?;
    let query = a.get("signal").map_or(String::new(), |s| format!("?signal={}", enc(s)));
    let (screen, query) = (Shown::new(), &query);
    let wanted = if verb == "unpause" { "paused" } else { "running" };
    for r in together(some(&p, &a.rest, false).await?.iter().filter(|c| c["State"] == wanted).map(|c| async {
        post(&format!("/containers/{}/{verb}{query}", text(&c["Id"])), Value::Null).await?;
        screen.set(&format!("Container {}", name_of(c)), match verb { "kill" => "Killed", "pause" => "Paused", _ => "Unpaused" });
        Res::Ok(())
    })).await {
        r?;
    }
    Ok(0)
}

async fn rm(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose rm", args, &["f,force", "s,stop", "v,volumes"], true)?;
    let p = load(wish, false)?;
    let all: Vec<Value> = some(&p, &a.rest, false).await?.into_iter().filter(|c| a.on("stop") || c["State"] != "running" && c["State"] != "paused").collect();
    if all.is_empty() {
        eprintln!("There are no stopped containers.");
        return Ok(0);
    }
    if !a.on("force") && !terminal::ask(&format!("This deletes {}. Go on?", all.iter().map(name_of).collect::<Vec<_>>().join(", "))) {
        return Ok(1);
    }
    let screen = Shown::new();
    from_the_end(&levels(all), |c| up::remove(c, None, a.on("volumes"), &screen)).await.map(|()| 0)
}

async fn wait(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose wait", args, &[",down-project"], true)?;
    let p = load(wish, false)?;
    let mut code = 0;
    for c in some(&p, &a.rest, false).await? {
        let v = json_body(call(Method::POST, &format!("/containers/{}/wait", text(&c["Id"])), empty()).await?).await?;
        say(&v["StatusCode"].to_string());
        code = v["StatusCode"].as_i64().unwrap_or(0) as u8;
    }
    if a.on("down-project") {
        down(wish, &[]).await?;
    }
    Ok(code)
}

// ---- looking ----

async fn ps(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose ps", args, &["a,all", "q,quiet", ",services", ",format=", ",filter=", ",status=", ",no-trunc", ",orphans"], true)?;
    let p = load(wish, false)?;
    let mut states: Vec<String> = a.all("status");
    states.extend(a.all("filter").iter().filter_map(|f| f.strip_prefix("status=").map(str::to_owned)));
    let list: Vec<Value> = some(&p, &a.rest, false).await?.into_iter().filter(|c| if states.is_empty() { a.on("all") || c["State"] == "running" || c["State"] == "paused" } else { states.iter().any(|s| c["State"] == *s) }).collect();
    if a.on("quiet") {
        list.iter().for_each(|c| say(&text(&c["Id"])));
        return Ok(0);
    }
    if a.on("services") {
        let mut names: Vec<String> = list.iter().map(|c| label(c, SERVICE)).collect();
        names.dedup();
        names.iter().for_each(|n| say(n));
        return Ok(0);
    }
    let rows: Vec<Value> = list.iter().map(|c| {
        let mut r = containers::row(c, a.on("no-trunc"));
        let status = text(&c["Status"]);
        r["Name"] = json!(name_of(c));
        r["Service"] = json!(label(c, SERVICE));
        r["Project"] = json!(p.name);
        r["Health"] = json!(["healthy", "unhealthy", "starting"].iter().find(|h| status.contains(&format!("({h}")) || status.contains(&format!("health: {h}"))).unwrap_or(&""));
        r["ExitCode"] = json!(status.strip_prefix("Exited (").and_then(|s| s.split(')').next()).and_then(|n| n.parse::<i64>().ok()).unwrap_or(0));
        r["Publishers"] = json!(c["Ports"].as_array().into_iter().flatten().map(|p| json!({ "URL": text(&p["IP"]), "TargetPort": p["PrivatePort"], "PublishedPort": p["PublicPort"].as_u64().unwrap_or(0), "Protocol": p["Type"] })).collect::<Vec<_>>());
        r
    }).collect();
    show(1, format::list(&rows, &[("NAME", "Name"), ("IMAGE", "Image"), ("COMMAND", "Command"), ("SERVICE", "Service"), ("CREATED", "RunningFor"), ("STATUS", "Status"), ("PORTS", "Ports")], a.get("format"))?.as_bytes());
    Ok(0)
}

async fn logs(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose logs", args, &["f,follow", "n,tail=", "t,timestamps", ",since=", ",until=", ",no-color", ",no-log-prefix", ",index=", ",clear"], true)?;
    let p = load(wish, false)?;
    let list: Vec<Value> = some(&p, &a.rest, false).await?.into_iter().filter(|c| a.get("index").is_none_or(|i| label(c, NUMBER) == i)).collect();
    if a.on("clear") {
        for c in &list {
            containers::clear_logs(&text(&c["Id"])).await?;
        }
        return Ok(0);
    }
    let names: Vec<String> = list.iter().map(|c| short_name(&p.name, &name_of(c))).collect();
    let look = Look { color: !a.on("no-color") && std::io::stdout().is_terminal(), prefix: !a.on("no-log-prefix"), wide: names.iter().map(String::len).max().unwrap_or(0) };
    let query = format!("follow={}&timestamps={}&tail={}&since={}&until={}", a.on("follow") as u8, a.on("timestamps") as u8, enc(a.get("tail").unwrap_or("all")), containers::moment(&a.text("since"))?, containers::moment(&a.text("until"))?);
    let query = &query;
    let tasks = list.iter().zip(&names).enumerate().map(|(i, (c, n))| {
        let (id, front) = (text(&c["Id"]), prefix(&look, n, i));
        async move { show_logs(&id, query, &front).await }
    });
    if a.on("follow") {
        for r in together(tasks).await {
            r?;
        }
    } else {
        for t in tasks {
            t.await?;
        }
    }
    Ok(0)
}

async fn top(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose top", args, &[], true)?;
    let p = load(wish, false)?;
    for c in some(&p, &a.rest, false).await?.iter().filter(|c| c["State"] == "running") {
        say(&name_of(c));
        containers::top(&[text(&c["Id"])]).await?;
        say("");
    }
    Ok(0)
}

async fn stats(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose stats", args, &["a,all", ",no-stream", ",no-trunc", ",format="], true)?;
    let p = load(wish, false)?;
    let ids: Vec<String> = some(&p, &a.rest, false).await?.iter().filter(|c| a.on("all") || c["State"] == "running").map(|c| text(&c["Id"])).collect();
    if ids.is_empty() {
        return Err("nothing of this project is running".into());
    }
    containers::stats_of(&ids, false, a.on("no-stream"), a.get("format")).await
}

async fn port(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose port", args, &[",protocol=", ",index="], true)?;
    let [service, port] = &a.rest[..] else { return Err("usage: cr8 compose port SERVICE PORT".into()) };
    let p = load(wish, false)?;
    let c = one(&p, service, a.number("index")?).await?;
    containers::port(&[text(&c["Id"]), format!("{port}/{}", a.get("protocol").unwrap_or("tcp"))]).await
}

async fn volumes(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose volumes", args, &["q,quiet", ",format="], true)?;
    let p = load(wish, false)?;
    let v = get(&format!("/volumes?filters={}", filters(&[format!("label={PROJECT}={}", p.name)])?)).await?;
    let rows: Vec<Value> = v["Volumes"].as_array().cloned().unwrap_or_default();
    if a.on("quiet") {
        rows.iter().for_each(|r| say(&text(&r["Name"])));
        return Ok(0);
    }
    show(1, format::list(&rows, &[("DRIVER", "Driver"), ("VOLUME NAME", "Name")], a.get("format"))?.as_bytes());
    Ok(0)
}

async fn ls(args: &[String]) -> Res<u8> {
    let a = args::read("compose ls", args, &["a,all", "q,quiet", ",format=", ",filter="], true)?;
    let list = get(&format!("/containers/json?all={}&filters={}", a.on("all") as u8, filters(&[format!("label={PROJECT}")])?)).await?;
    let mut all: BTreeMap<String, (BTreeMap<String, usize>, String)> = BTreeMap::new();
    for c in list.as_array().into_iter().flatten().filter(|c| label(c, ONEOFF) != "True") {
        let e = all.entry(label(c, PROJECT)).or_default();
        *e.0.entry(text(&c["State"])).or_default() += 1;
        e.1 = label(c, "com.docker.compose.project.config_files");
    }
    let rows: Vec<Value> = all.into_iter().map(|(n, (states, files))| json!({ "Name": n, "Status": states.iter().map(|(s, n)| format!("{s}({n})")).collect::<Vec<_>>().join(", "), "ConfigFiles": files })).collect();
    if a.on("quiet") {
        rows.iter().for_each(|r| say(&text(&r["Name"])));
        return Ok(0);
    }
    if a.get("format") == Some("json") {
        say(&json!(rows).to_string());
        return Ok(0);
    }
    show(1, format::list(&rows, &[("NAME", "Name"), ("STATUS", "Status"), ("CONFIG FILES", "ConfigFiles")], a.get("format"))?.as_bytes());
    Ok(0)
}

fn version(args: &[String]) -> Res<u8> {
    let a = args::read("compose version", args, &[",short", "f,format="], true)?;
    let v = env!("CARGO_PKG_VERSION");
    say(&if a.on("short") { v.to_owned() } else if a.get("format") == Some("json") { json!({ "version": v }).to_string() } else { format!("Cr8 Compose version {v}") });
    Ok(0)
}

fn config(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose config", args, &["q,quiet", ",services", ",volumes", ",networks", ",images", ",profiles", ",environment", ",hash=", ",format=", "o,output=", ",no-interpolate", ",no-normalize", ",no-path-resolution", ",no-consistency", ",resolve-image-digests", ",variables"], true)?;
    if a.on("no-interpolate") || a.on("resolve-image-digests") || a.on("variables") || a.get("hash").is_some() {
        return Err("cr8 compose config does not support this option yet".into());
    }
    let mut p = load(wish, true)?;
    let lines = |l: Vec<String>| {
        l.iter().for_each(|l| say(l));
        Ok(0)
    };
    if !a.rest.is_empty() {
        let names = p.choose(&a.rest, true)?;
        p.services.retain(|n, _| names.contains(n));
    }
    if a.on("services") {
        return lines(p.order(&p.services.keys().cloned().collect::<Vec<_>>())?);
    }
    if a.on("volumes") {
        return lines(p.volumes.keys().cloned().collect());
    }
    if a.on("networks") {
        return lines(p.networks.keys().cloned().collect());
    }
    if a.on("images") {
        return lines(p.services.iter().map(|(n, s)| image_name(&p, n, s)).collect());
    }
    if a.on("environment") {
        return lines(p.env.files.iter().map(|(k, v)| format!("{k}={v}")).collect());
    }
    if a.on("profiles") {
        let mut all: Vec<String> = p.services.values().chain(p.asleep.values()).flat_map(|s| s["profiles"].as_array().into_iter().flatten().map(text)).collect();
        all.sort();
        all.dedup();
        return lines(all);
    }
    let v = p.show()?;
    if a.on("quiet") {
        return Ok(0);
    }
    let out = if a.get("format") == Some("json") { serde_json::to_string_pretty(&v)? + "\n" } else { yaml::write(&v) };
    match a.get("output") {
        Some(f) => std::fs::write(f, out)?,
        None => show(1, out.as_bytes()),
    }
    Ok(0)
}

// ---- working inside ----

async fn exec(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose exec", args, &["d,detach", "T,no-tty", "i,interactive", "t,tty", ",privileged", "e,env=", "u,user=", "w,workdir=", ",index="], false)?;
    let (service, command) = a.rest.split_first().filter(|r| !r.1.is_empty()).ok_or("which service, and which command? For example: cr8 compose exec web sh")?;
    let p = load(wish, false)?;
    let c = one(&p, service, a.number("index")?).await?;
    let tty = !a.on("no-tty") && !a.on("detach") && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let wants_input = a.get("interactive").is_none_or(|v| v != "false");
    let e = Exec { tty, stdin: wants_input && !a.on("detach"), detach: a.on("detach"), privileged: a.on("privileged"), env: a.all("env").into_iter().filter_map(containers::from_here).collect(), dir: a.text("workdir"), user: a.text("user") };
    containers::exec_in(&text(&c["Id"]), command, e).await
}

async fn run(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read(
        "compose run",
        args,
        &["d,detach", "T,no-TTY", "i,interactive", ",rm", ",no-deps", ",build", ",service-ports", "P,publish-all=service-ports", ",use-aliases", ",remove-orphans", ",quiet-pull", ",quiet", ",name=", ",entrypoint=", "e,env=", ",env-from-file=", "l,label=", "p,publish=", "u,user=", "v,volume=", "w,workdir=", ",cap-add=", ",cap-drop=", ",pull="],
        false,
    )?;
    let (service, command) = a.rest.split_first().ok_or("which service? For example: cr8 compose run --rm web sh")?;
    let mut p = up::ready(wish).await?;
    let names = p.choose(std::slice::from_ref(service), !a.on("no-deps"))?;
    let needs: Vec<String> = names.iter().filter(|n| *n != service).cloned().collect();
    let (screen, how) = (Shown::new(), How { build: a.on("build"), pull: a.get("pull").map(str::to_owned), quiet: a.on("quiet") || a.on("quiet-pull"), ..Default::default() });
    if a.on("build") || image_id(&image_name(&p, service, &p.services[service])).await.is_none() || how.pull.is_some() {
        up::fetch(&p, std::slice::from_ref(service), &how, &screen).await?;
    }
    up::fetch(&p, &needs, &How { quiet: how.quiet, ..Default::default() }, &screen).await?;
    ground(&p, &names, &screen).await?;
    settle_all(&p, &needs, &[], &How::default(), &screen).await?;
    if !a.on("no-deps") {
        for (n, need) in p.needs(&p.services[service]) {
            if p.services.contains_key(&n) {
                wait_for(&p.name, &n, need["condition"].as_str().unwrap_or(""), Some(&screen)).await?;
            }
        }
    }
    // This one container differs from the service in what was typed.
    let mut s = p.services[service].clone();
    if !command.is_empty() {
        s["command"] = json!(command);
    }
    for (option, key) in [("user", "user"), ("workdir", "working_dir")] {
        if let Some(v) = a.get(option) {
            s[key] = json!(v);
        }
    }
    if let Some(e) = a.get("entrypoint") {
        s["entrypoint"] = json!(file::split(e)?);
        if command.is_empty() {
            s["command"] = Value::Null;
        }
    }
    let mut extra = vec![];
    for f in a.all("env-from-file") {
        extra.extend(containers::env_file(&f)?);
    }
    extra.extend(a.all("env").into_iter().filter_map(containers::from_here));
    for e in extra {
        let (k, v) = e.split_once('=').unwrap_or((&e, ""));
        s["environment"][k] = json!(v);
    }
    for l in a.all("label") {
        let (k, v) = l.split_once('=').unwrap_or((&l, ""));
        s["labels"][k] = json!(v);
    }
    for (option, key) in [("cap-add", "cap_add"), ("cap-drop", "cap_drop")] {
        for c in a.all(option) {
            containers::push(&mut s[key], json!(c));
        }
    }
    if !a.on("service-ports") {
        s["ports"] = Value::Null;
    }
    s["restart"] = Value::Null;
    s["deploy"]["restart_policy"] = Value::Null;
    let shared = containers_of(&p.name, false).await?.iter().map(|c| (label(c, SERVICE), text(&c["Id"]))).collect();
    let (mut b, files) = body::make(&p, service, &s, &shared)?;
    let tty = !a.on("no-TTY") && !a.on("detach") && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let stdin = !a.on("detach") && a.get("interactive").is_none_or(|v| v != "false");
    (b["Tty"], b["OpenStdin"], b["StdinOnce"], b["AttachStdin"]) = (json!(tty), json!(stdin), json!(stdin), json!(stdin));
    b["HostConfig"]["AutoRemove"] = json!(a.on("rm"));
    if let Some((h, w)) = terminal::size().filter(|_| tty) {
        b["HostConfig"]["ConsoleSize"] = json!([h, w]);
    }
    for port in a.all("publish") {
        for (inside, to) in containers::publish(&port)? {
            b["ExposedPorts"][&inside] = json!({});
            containers::push(&mut b["HostConfig"]["PortBindings"][&inside], to);
        }
    }
    for v in a.all("volume") {
        let mut parts = containers::volume_parts(&v);
        if parts.len() == 1 {
            b["Volumes"][&v] = json!({});
            continue;
        }
        if parts[0].starts_with(['.', '~']) {
            parts[0] = file::path(&parts[0], &std::env::current_dir()?)?;
        }
        containers::push(&mut b["HostConfig"]["Binds"], json!(parts.join(":")));
    }
    if !a.on("use-aliases") {
        // Others should reach the service, not this one.
        for (_, e) in b["NetworkingConfig"]["EndpointsConfig"].as_object_mut().into_iter().flatten() {
            e.as_object_mut().map(|e| e.remove("Aliases"));
        }
    }
    b["Labels"][ONEOFF] = json!("True");
    let unique: String = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()).chars().rev().take(12).collect();
    let name = a.get("name").map_or_else(|| format!("{}-{service}-run-{unique}", p.name), str::to_owned);
    let id = up::make_extra(&b, &files, &name, &text(&s["platform"])).await?;
    if a.on("detach") {
        post(&format!("/containers/{id}/start"), Value::Null).await?;
        say(&name);
        return Ok(0);
    }
    containers::begin(&id, tty, stdin, (true, true), a.on("rm"), true).await
}

async fn cp(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose cp", args, &["a,archive", "L,follow-link", ",index=", ",all"], true)?;
    let p = load(wish, false)?;
    let index = a.number("index")?;
    let mut out: Vec<String> = ["archive", "follow-link"].iter().filter(|o| a.on(o)).map(|o| format!("--{o}")).collect();
    for place in &a.rest {
        out.push(match place.split_once(':').filter(|(s, _)| p.services.contains_key(*s)) {
            Some((s, path)) => format!("{}:{path}", text(&one(&p, s, index).await?["Id"])),
            None => place.clone(),
        });
    }
    containers::cp(&out).await
}

async fn attach(wish: &Wish, args: &[String]) -> Res<u8> {
    let a = args::read("compose attach", args, &[",index=", ",no-stdin", ",detach-keys=", ",sig-proxy"], true)?;
    let [service] = &a.rest[..] else { return Err("which service?".into()) };
    let p = load(wish, false)?;
    let c = one(&p, service, a.number("index")?).await?;
    let mut out = vec![text(&c["Id"])];
    if a.on("no-stdin") {
        out.push("--no-stdin".into());
    }
    containers::attach(&out).await
}
