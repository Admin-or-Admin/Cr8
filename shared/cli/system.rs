//! Commands about networks, volumes and the engine itself.
use super::{args, containers::{self, pairs}, format, images, progress, terminal::{self, say, show}, *};
use crate::{Res, http::*};
use hyper::Method;
use serde_json::{Value, json};

// ---- inspect ----

pub async fn inspect(kind: Option<&str>, args: &[String]) -> Res<u8> {
    let a = args::read("inspect", args, &["f,format=", ",type=", "s,size", "v,verbose"], true)?;
    if a.rest.is_empty() {
        return Err("inspect what? Name a container, image, network or volume".into());
    }
    let kind = kind.or(a.get("type"));
    let template = a.get("format").filter(|f| *f != "json").map(format::Template::parse).transpose()?;
    let (mut found, mut code) = (vec![], 0);
    for name in &a.rest {
        let mut hit = None;
        for (k, path) in [("container", format!("/containers/{}/json?size={}", enc(name), a.on("size") as u8)), ("image", format!("/images/{}/json", images::path(name))), ("network", format!("/networks/{}", enc(name))), ("volume", format!("/volumes/{}", enc(name)))] {
            if kind.is_some_and(|w| w != k) {
                continue;
            }
            match get(&path).await {
                Ok(v) => {
                    hit = Some(v);
                    break;
                }
                // Only that it is not there means looking further.
                Err(e) if e.to_string().starts_with("Cr8 is not running") => return Err(e),
                Err(_) => {}
            }
        }
        match (hit, &template) {
            (Some(v), Some(t)) => match t.show(&v) {
                Ok(s) => say(&s),
                Err(e) => {
                    eprintln!("cr8: {name}: {e}");
                    code = 1;
                }
            },
            (Some(v), None) => found.push(v),
            (None, _) => {
                eprintln!("cr8: there is no {} {name}", kind.unwrap_or("container, image, network or volume"));
                code = 1;
            }
        }
    }
    if template.is_none() {
        say(&if a.get("format") == Some("json") { json!(found).to_string() } else { serde_json::to_string_pretty(&found)? });
    }
    Ok(code)
}

// ---- volumes ----

pub async fn volume(args: &[String]) -> Res<u8> {
    let (name, rest) = args.split_first().ok_or("cr8 volume has: ls, create, rm, inspect, prune, rename, export, import")?;
    match name.as_str() {
        "ls" | "list" => {
            let a = args::read("volume ls", rest, &["q,quiet", "f,filter=", ",format="], true)?;
            let v = get(&format!("/volumes?filters={}", filters(&a.all("filter"))?)).await?;
            let rows: Vec<Value> = v["Volumes"].as_array().into_iter().flatten().map(|v| json!({ "Driver": v["Driver"], "Name": v["Name"], "Scope": "local", "Mountpoint": v["Mountpoint"], "Labels": labels(&v["Labels"]) })).collect();
            table(&a, &rows, "Name", &[("DRIVER", "Driver"), ("VOLUME NAME", "Name")])
        }
        "create" => {
            let a = args::read("volume create", rest, &["d,driver=", "o,opt=", ",label=", ",name="], true)?;
            let name = a.rest.first().cloned().unwrap_or_else(|| a.text("name"));
            let body = json!({ "Name": name, "Driver": a.get("driver").unwrap_or("local"), "DriverOpts": pairs(&a.all("opt")), "Labels": pairs(&a.all("label")) });
            say(&text(&json_body(call(Method::POST, "/volumes/create", full(body.to_string())).await?).await?["Name"]));
            Ok(0)
        }
        "rm" | "remove" => {
            let a = args::read("volume rm", rest, &["f,force"], true)?;
            let force = a.on("force") as u8;
            each(&a.rest, |n| async move { call(Method::DELETE, &format!("/volumes/{}?force={force}", enc(&n)), empty()).await.map(|_| n) }).await
        }
        "inspect" => inspect(Some("volume"), rest).await,
        "prune" => {
            let a = args::read("volume prune", rest, &["a,all", "f,force", ",filter="], true)?;
            if !a.on("force") && !terminal::ask(if a.on("all") { "This deletes ALL volumes that no container uses, with the data in them. Go on?" } else { "This deletes the volumes without a name that no container uses. Go on?" }) {
                return Ok(1);
            }
            volumes_prune(a.on("all"), &a.all("filter")).await.map(|()| 0)
        }
        "rename" => Err("usage: cr8 volume rename OLD NEW".into()),
        "export" | "import" => Err(format!("usage: cr8 volume {name} NAME FILE.tar.gz").into()),
        n => Err(format!("there is no cr8 volume {n}").into()),
    }
}

async fn volumes_prune(all: bool, wanted: &[String]) -> Res<()> {
    let mut wanted = wanted.to_vec();
    if all {
        wanted.push("all=true".into());
    }
    let v = json_body(call(Method::POST, &format!("/volumes/prune?filters={}", filters(&wanted)?), empty()).await?).await?;
    deleted("Volumes", &v["VolumesDeleted"], &v["SpaceReclaimed"]);
    Ok(())
}

/// Only names for -q, a table otherwise.
fn table(a: &args::Args, rows: &[Value], name: &str, columns: &[(&str, &str)]) -> Res<u8> {
    let out = if a.on("quiet") { rows.iter().map(|r| format!("{}\n", text(&r[name]))).collect() } else { format::list(rows, columns, a.get("format"))? };
    show(1, out.as_bytes());
    Ok(0)
}

// ---- networks ----

pub async fn network(args: &[String]) -> Res<u8> {
    let (name, rest) = args.split_first().ok_or("cr8 network has: ls, create, rm, inspect, connect, disconnect, move, prune")?;
    match name.as_str() {
        "ls" | "list" => {
            let a = args::read("network ls", rest, &["q,quiet", "f,filter=", ",format=", ",no-trunc"], true)?;
            let v = get(&format!("/networks?filters={}", filters(&a.all("filter"))?)).await?;
            let mut rows: Vec<Value> = v.as_array().into_iter().flatten().map(|n| json!({ "ID": id(&n["Id"], a.on("no-trunc")), "Name": n["Name"], "Driver": n["Driver"], "Scope": n["Scope"], "Internal": n["Internal"], "Labels": labels(&n["Labels"]) })).collect();
            rows.sort_by_key(|r| text(&r["Name"]));
            table(&a, &rows, "ID", &[("NETWORK ID", "ID"), ("NAME", "Name"), ("DRIVER", "Driver"), ("SCOPE", "Scope")])
        }
        "create" => {
            let a = args::read("network create", rest, &["d,driver=", ",subnet=", ",gateway=", ",ip-range=", ",aux-address=", ",internal", ",ipv6", ",attachable", "o,opt=", ",label="], true)?;
            let [name] = &a.rest[..] else { return Err("which name? For example: cr8 network create shop".into()) };
            let one = |o: &str| a.all(o);
            let pools: Vec<Value> = one("subnet").iter().enumerate().map(|(i, s)| {
                let mut p = json!({ "Subnet": s });
                for (option, key) in [("gateway", "Gateway"), ("ip-range", "IPRange")] {
                    if let Some(v) = one(option).get(i) {
                        p[key] = json!(v);
                    }
                }
                p
            }).collect();
            let body = json!({ "Name": name, "Driver": a.get("driver").unwrap_or("bridge"), "Internal": a.on("internal"), "Attachable": a.on("attachable"), "EnableIPv6": a.on("ipv6"), "Options": pairs(&one("opt")), "Labels": pairs(&one("label")), "IPAM": { "Driver": "default", "Config": pools } });
            say(&text(&json_body(call(Method::POST, "/networks/create", full(body.to_string())).await?).await?["Id"]));
            Ok(0)
        }
        "rm" | "remove" => {
            let a = args::read("network rm", rest, &["f,force"], true)?;
            each(&a.rest, |n| async move { call(Method::DELETE, &format!("/networks/{}", enc(&n)), empty()).await.map(|_| n) }).await
        }
        "inspect" => inspect(Some("network"), rest).await,
        "connect" => {
            let a = args::read("network connect", rest, &[",ip=", ",ip6=", ",alias=", ",link="], true)?;
            let [net, c] = &a.rest[..] else { return Err("usage: cr8 network connect NETWORK CONTAINER".into()) };
            let mut e = json!({});
            if !a.all("alias").is_empty() {
                e["Aliases"] = json!(a.all("alias"));
            }
            for (option, key) in [("ip", "IPv4Address"), ("ip6", "IPv6Address")] {
                if let Some(v) = a.get(option) {
                    e["IPAMConfig"][key] = json!(v);
                }
            }
            post(&format!("/networks/{}/connect", enc(net)), json!({ "Container": c, "EndpointConfig": e })).await.map(|()| 0)
        }
        "disconnect" => {
            let a = args::read("network disconnect", rest, &["f,force"], true)?;
            let [net, c] = &a.rest[..] else { return Err("usage: cr8 network disconnect NETWORK CONTAINER".into()) };
            post(&format!("/networks/{}/disconnect", enc(net)), json!({ "Container": c, "Force": a.on("force") })).await.map(|()| 0)
        }
        "move" => {
            let a = args::read("network move", rest, &["f,force"], true)?;
            let (net, subnet) = match &a.rest[..] {
                [net] => (net, ""),
                [net, subnet] => (net, subnet.as_str()),
                _ => return Err("usage: cr8 network move NETWORK [SUBNET]. For example: cr8 network move shop 10.50.0.0/24".into()),
            };
            if !a.on("force") && !terminal::ask("This stops the containers in this network, gives them new addresses, and starts them again. Go on?") {
                return Ok(1);
            }
            post(&format!("/_cr8/networks/move?name={}&subnet={}", enc(net), enc(subnet)), Value::Null).await.map(|()| 0)
        }
        "prune" => {
            let a = args::read("network prune", rest, &["f,force", ",filter="], true)?;
            if !a.on("force") && !terminal::ask("This deletes all networks that no container uses. Go on?") {
                return Ok(1);
            }
            networks_prune(&a.all("filter")).await.map(|()| 0)
        }
        n => Err(format!("there is no cr8 network {n}").into()),
    }
}

async fn networks_prune(wanted: &[String]) -> Res<()> {
    let v = json_body(call(Method::POST, &format!("/networks/prune?filters={}", filters(wanted)?), empty()).await?).await?;
    deleted("Networks", &v["NetworksDeleted"], &Value::Null);
    Ok(())
}

// ---- the engine ----

pub async fn cache_prune(args: &[String]) -> Res<u8> {
    let a = args::read("builder prune", args, &["a,all", "f,force", ",filter=", ",keep-storage="], true)?;
    if !a.on("force") && !terminal::ask("This deletes what builds keep to be faster next time. Go on?") {
        return Ok(1);
    }
    cache_prune_now(a.on("all"), &a.all("filter")).await.map(|()| 0)
}

async fn cache_prune_now(all: bool, wanted: &[String]) -> Res<()> {
    let v = json_body(call(Method::POST, &format!("/build/prune?all={}&filters={}", all as u8, filters(wanted)?), empty()).await?).await?;
    deleted("build cache objects", &v["CachesDeleted"], &v["SpaceReclaimed"]);
    Ok(())
}

pub async fn prune(args: &[String]) -> Res<u8> {
    let a = args::read("system prune", args, &["a,all", "f,force", ",volumes", ",filter="], true)?;
    let mut what = vec!["all stopped containers", "all networks that no container uses"];
    if a.on("volumes") {
        what.push("all volumes without a name that no container uses");
    }
    what.push(if a.on("all") { "all images that no container uses" } else { "all images without a name" });
    what.push("what builds keep to be faster next time");
    if !a.on("force") && !terminal::ask(&format!("This deletes:\n  - {}\nGo on?", what.join("\n  - "))) {
        return Ok(1);
    }
    let wanted = a.all("filter");
    let v = json_body(call(Method::POST, &format!("/containers/prune?filters={}", filters(&wanted)?), empty()).await?).await?;
    deleted("Containers", &v["ContainersDeleted"], &v["SpaceReclaimed"]);
    networks_prune(&wanted).await?;
    if a.on("volumes") {
        volumes_prune(false, &wanted.iter().filter(|f| f.starts_with("label")).cloned().collect::<Vec<_>>()).await?;
    }
    images::prune_now(a.on("all"), &wanted).await?;
    cache_prune_now(a.on("all"), &wanted.iter().filter(|f| !f.starts_with("label")).cloned().collect::<Vec<_>>()).await?;
    Ok(0)
}

pub async fn df(args: &[String]) -> Res<u8> {
    let a = args::read("system df", args, &["v,verbose", ",format="], true)?;
    let v = get("/system/df").await?;
    let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    let n = |v: &Value| v.as_f64().unwrap_or(0.0).max(0.0);
    let (images, containers, volumes, cache) = (list("Images"), list("Containers"), list("Volumes"), list("BuildCache"));
    let row = |name: &str, all: usize, active: usize, total: f64, free: f64| {
        let share = if total > 0.0 { format!(" ({:.0}%)", (free / total * 100.0).min(100.0)) } else { String::new() };
        json!({ "Type": name, "TotalCount": all.to_string(), "Active": active.to_string(), "Size": size(total), "Reclaimable": format!("{}{share}", size(free)) })
    };
    let (total, busy) = (n(&v["LayersSize"]), images.iter().filter(|i| n(&i["Containers"]) > 0.0).collect::<Vec<_>>());
    // Layers that an image in use shares with others cannot go.
    let used = busy.iter().map(|i| n(&i["Size"]) - n(&i["SharedSize"])).sum::<f64>() + busy.iter().map(|i| n(&i["SharedSize"])).fold(0.0, f64::max);
    let rows = [
        row("Images", images.len(), busy.len(), total, (total - used).max(0.0)),
        row("Containers", containers.len(), containers.iter().filter(|c| c["State"] == "running").count(), containers.iter().map(|c| n(&c["SizeRw"])).sum(), containers.iter().filter(|c| c["State"] != "running").map(|c| n(&c["SizeRw"])).sum()),
        row("Local Volumes", volumes.len(), volumes.iter().filter(|v| n(&v["UsageData"]["RefCount"]) > 0.0).count(), volumes.iter().map(|v| n(&v["UsageData"]["Size"])).sum(), volumes.iter().filter(|v| n(&v["UsageData"]["RefCount"]) == 0.0).map(|v| n(&v["UsageData"]["Size"])).sum()),
        row("Build Cache", cache.len(), cache.iter().filter(|c| c["InUse"] == true).count(), cache.iter().map(|c| n(&c["Size"])).sum(), cache.iter().filter(|c| c["InUse"] != true && c["Shared"] != true).map(|c| n(&c["Size"])).sum()),
    ];
    show(1, format::list(&rows, &[("TYPE", "Type"), ("TOTAL", "TotalCount"), ("ACTIVE", "Active"), ("SIZE", "Size"), ("RECLAIMABLE", "Reclaimable")], a.get("format"))?.as_bytes());
    if !a.on("verbose") {
        return Ok(0);
    }
    let line = |cells: &[String]| cells.to_vec();
    let mut all = vec![line(&["IMAGE".into(), "IMAGE ID".into(), "SIZE".into(), "SHARED".into(), "CONTAINERS".into()])];
    all.extend(images.iter().map(|i| line(&[i["RepoTags"].as_array().into_iter().flatten().map(text).collect::<Vec<_>>().join(","), id(&i["Id"], false), size(n(&i["Size"])), size(n(&i["SharedSize"])), text(&i["Containers"])])));
    say(&format!("\n{}", format::table(&all)));
    let mut all = vec![line(&["CONTAINER".into(), "IMAGE".into(), "SIZE".into(), "STATUS".into()])];
    all.extend(containers.iter().map(|c| { let r = containers::row(c, false); line(&[text(&r["Names"]), text(&r["Image"]), text(&r["Size"]), text(&r["Status"])]) }));
    say(&format::table(&all));
    let mut all = vec![line(&["VOLUME".into(), "USED BY".into(), "SIZE".into()])];
    all.extend(volumes.iter().map(|v| line(&[text(&v["Name"]), text(&v["UsageData"]["RefCount"]), size(n(&v["UsageData"]["Size"]))])));
    show(1, format::table(&all).as_bytes());
    Ok(0)
}

pub async fn info(args: &[String]) -> Res<u8> {
    let a = args::read("info", args, &["f,format="], true)?;
    let v = get("/info").await?;
    if let Some(f) = a.get("format") {
        say(&if f == "json" { v.to_string() } else { format::Template::parse(f)?.show(&v)? });
        return Ok(0);
    }
    for (name, key) in [("Containers", "Containers"), (" Running", "ContainersRunning"), (" Paused", "ContainersPaused"), (" Stopped", "ContainersStopped"), ("Images", "Images"), ("Server Version", "ServerVersion"), ("Storage Driver", "Driver"), ("Cgroup Version", "CgroupVersion"), ("Kernel Version", "KernelVersion"), ("Operating System", "OperatingSystem"), ("OSType", "OSType"), ("Architecture", "Architecture"), ("CPUs", "NCPU"), ("Name", "Name"), ("Data Folder", "DockerRootDir")] {
        say(&format!("{name}: {}", text(&v[key])));
    }
    say(&format!("Total Memory: {}", binary(v["MemTotal"].as_f64().unwrap_or(0.0))));
    Ok(0)
}

pub async fn version(args: &[String]) -> Res<u8> {
    let a = args::read("version", args, &["f,format="], true)?;
    let own = env!("CARGO_PKG_VERSION");
    let server = get("/version").await;
    let mut v = json!({ "Client": { "Version": own, "ApiVersion": "1.47", "Os": std::env::consts::OS, "Arch": std::env::consts::ARCH } });
    if let Ok(s) = &server {
        v["Server"] = s.clone();
    }
    match a.get("format") {
        Some("json") => say(&v.to_string()),
        Some(f) => say(&format::Template::parse(f)?.show(&v)?),
        None => {
            say(&format!("Cr8 {own}"));
            if let Ok(s) = &server {
                say(&format!("Engine {} for {} containers ({}), API {}", text(&s["Version"]), text(&s["Os"]), text(&s["Arch"]), text(&s["ApiVersion"])));
            }
        }
    }
    server.map(|_| 0)
}

pub async fn events(args: &[String]) -> Res<u8> {
    let a = args::read("events", args, &["f,filter=", ",since=", ",until=", ",format="], true)?;
    let path = format!("/events?since={}&until={}&filters={}", containers::moment(&a.text("since"))?, containers::moment(&a.text("until"))?, filters(&a.all("filter"))?);
    let template = a.get("format").filter(|f| *f != "json").map(format::Template::parse).transpose()?;
    progress::lines(call(Method::GET, &path, empty()).await?, |v| {
        let shown = match &template {
            Some(t) => t.show(&v)?,
            None if a.get("format").is_some() => v.to_string(),
            None => {
                let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(v["timeNano"].as_u64().unwrap_or(0));
                format!("{} {} {} {} ({})", humantime::format_rfc3339_nanos(t), text(&v["Type"]), text(&v["Action"]), text(&v["Actor"]["ID"]), labels(&v["Actor"]["Attributes"]).replace(',', ", "))
            }
        };
        say(&shown);
        Ok(())
    })
    .await?;
    Ok(0)
}

// ---- names for the browser ----

pub async fn names(args: &[String]) -> Res<u8> {
    let a = args::read("names", args, &["p,port="], true)?;
    no_more(&a, 1)?;
    let v = match a.rest.first().map(String::as_str) {
        None | Some("ls" | "list" | "status") => get("/_cr8/names").await?,
        Some(word @ ("on" | "off")) => json_body(call(Method::POST, &format!("/_cr8/names?on={}&port={}", (word == "on") as u8, enc(&a.text("port"))), empty()).await?).await?,
        Some(w) => return Err(format!("cr8 names has: ls, on, off, but not {w}").into()),
    };
    if v["On"] != true {
        say("Names are off. Turn them on with: cr8 names on");
        return Ok(0);
    }
    if let Some(p) = v["Problem"].as_str().filter(|p| !p.is_empty()) {
        return Err(p.into());
    }
    let rows: Vec<Value> = v["Containers"].as_array().into_iter().flatten().map(|c| json!({ "Url": c["Url"], "Container": c["Container"], "Port": c["Port"].as_u64().map_or("unknown, set the label cr8.port".into(), |p| p.to_string()) })).collect();
    if rows.is_empty() {
        say("Names are on. No container is running.");
        return Ok(0);
    }
    show(1, format::list(&rows, &[("ADDRESS", "Url"), ("CONTAINER", "Container"), ("PORT", "Port")], None)?.as_bytes());
    Ok(0)
}
