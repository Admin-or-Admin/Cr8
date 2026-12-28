//! Turns a service into what the engine needs to make its container.
use super::file::{Project, duration, external, is_on, uses_default};
use crate::{Res, cli::{containers::{device, need_bytes, push, restart, security}, text}};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub const PROJECT: &str = "com.docker.compose.project";
pub const SERVICE: &str = "com.docker.compose.service";
pub const NUMBER: &str = "com.docker.compose.container-number";
pub const ONEOFF: &str = "com.docker.compose.oneoff";
pub const HASH: &str = "com.docker.compose.config-hash";
pub const NEEDS: &str = "com.docker.compose.depends_on";
pub const IMAGE: &str = "com.docker.compose.image";

/// A small file that is put into the container: where, what, and who may read it.
pub struct Extra {
    pub path: String,
    pub data: Vec<u8>,
    pub mode: u32,
    pub owner: (u64, u64),
}

pub fn image_name(p: &Project, name: &str, s: &Value) -> String {
    s["image"].as_str().map_or_else(|| format!("{}-{name}", p.name), str::to_owned)
}

fn set(to: &mut Value, key: &str, v: Option<Value>) {
    if let Some(v) = v {
        to[key] = v;
    }
}

/// `others`: the ids of the containers of services whose network and so on this one shares.
pub fn make(p: &Project, name: &str, s: &Value, others: &HashMap<String, String>) -> Res<(Value, Vec<Extra>)> {
    let word = |k: &str| s[k].as_str().map(|v| json!(v));
    let size = |k: &str| s[k].as_str().map(|v| need_bytes(k, v).map(|n| json!(n))).transpose();
    let number = |v: &Value, k: &str| v.as_str().map(|v| v.parse::<f64>().map_err(|_| format!("{k}: {v:?} is not a number"))).transpose();
    let whole = |k: &str| number(&s[k], k).map(|n| n.map(|n| json!(n as i64)));
    let list = |k: &str| s[k].as_array().filter(|a| !a.is_empty()).map(|a| json!(a));

    let mut b = json!({ "Image": image_name(p, name, s), "Tty": is_on(&s["tty"]), "OpenStdin": is_on(&s["stdin_open"]), "AttachStdout": true, "AttachStderr": true, "ExposedPorts": {}, "Volumes": {} });
    b["Env"] = json!(p.environment(s)?.into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>());
    for (k, key) in [("hostname", "Hostname"), ("domainname", "Domainname"), ("user", "User"), ("working_dir", "WorkingDir"), ("stop_signal", "StopSignal"), ("mac_address", "MacAddress")] {
        set(&mut b, key, word(k));
    }
    set(&mut b, "Cmd", s.get("command").filter(|c| !c.is_null()).cloned());
    set(&mut b, "Entrypoint", s.get("entrypoint").filter(|c| !c.is_null()).map(|e| if e.as_array().is_some_and(Vec::is_empty) { json!([""]) } else { e.clone() }));
    if let Some(t) = s["stop_grace_period"].as_str() {
        b["StopTimeout"] = json!(duration(t)?.div_ceil(1_000_000_000));
    }
    let h = &s["healthcheck"];
    if is_on(&h["disable"]) {
        b["Healthcheck"] = json!({ "Test": ["NONE"] });
    } else if h.is_object() {
        set(&mut b["Healthcheck"], "Test", h.get("test").cloned());
        for (k, key) in [("interval", "Interval"), ("timeout", "Timeout"), ("start_period", "StartPeriod"), ("start_interval", "StartInterval")] {
            if let Some(t) = h[k].as_str() {
                b["Healthcheck"][key] = json!(duration(t).map_err(|e| format!("healthcheck {k}: {e}"))?);
            }
        }
        set(&mut b["Healthcheck"], "Retries", number(&h["retries"], "retries")?.map(|n| json!(n as u64)));
    }

    let mut host = json!({ "Privileged": is_on(&s["privileged"]), "ReadonlyRootfs": is_on(&s["read_only"]), "PortBindings": {}, "Binds": [] });
    if !s["init"].is_null() {
        host["Init"] = json!(is_on(&s["init"]));
    }
    if is_on(&s["oom_kill_disable"]) {
        host["OomKillDisable"] = json!(true);
    }
    for port in s["ports"].as_array().into_iter().flatten() {
        let inside = format!("{}/{}", text(&port["target"]), text(&port["protocol"]));
        b["ExposedPorts"][&inside] = json!({});
        push(&mut host["PortBindings"][&inside], json!({ "HostIp": text(&port["host_ip"]), "HostPort": text(&port["published"]) }));
    }
    for e in s["expose"].as_array().into_iter().flatten() {
        for (inside, _) in crate::cli::containers::publish(&text(e))? {
            b["ExposedPorts"][&inside] = json!({});
        }
    }
    for (k, key) in [("cap_add", "CapAdd"), ("cap_drop", "CapDrop"), ("dns", "Dns"), ("dns_search", "DnsSearch"), ("dns_opt", "DnsOptions"), ("group_add", "GroupAdd"), ("extra_hosts", "ExtraHosts"), ("device_cgroup_rules", "DeviceCgroupRules")] {
        set(&mut host, key, list(k));
    }
    for (k, key) in [("userns_mode", "UsernsMode"), ("uts", "UTSMode"), ("cgroup", "CgroupnsMode"), ("cgroup_parent", "CgroupParent"), ("runtime", "Runtime"), ("isolation", "Isolation"), ("cpuset", "CpusetCpus")] {
        set(&mut host, key, word(k));
    }
    for (k, key) in [("mem_limit", "Memory"), ("memswap_limit", "MemorySwap"), ("mem_reservation", "MemoryReservation"), ("shm_size", "ShmSize")] {
        set(&mut host, key, size(k)?);
    }
    for (k, key) in [("cpu_shares", "CpuShares"), ("cpu_quota", "CpuQuota"), ("cpu_period", "CpuPeriod"), ("pids_limit", "PidsLimit"), ("oom_score_adj", "OomScoreAdj"), ("mem_swappiness", "MemorySwappiness"), ("cpu_count", "CpuCount"), ("cpu_percent", "CpuPercent")] {
        set(&mut host, key, whole(k)?);
    }
    set(&mut host, "NanoCpus", number(&s["cpus"], "cpus")?.map(|n| json!((n * 1e9) as i64)));
    set(&mut host, "RestartPolicy", s["restart"].as_str().map(restart).transpose()?);
    // What `deploy` says, for those who write it that way.
    let (limits, holds, again) = (&s["deploy"]["resources"]["limits"], &s["deploy"]["resources"]["reservations"], &s["deploy"]["restart_policy"]);
    set(&mut host, "NanoCpus", number(&limits["cpus"], "cpus")?.map(|n| json!((n * 1e9) as i64)));
    set(&mut host, "PidsLimit", number(&limits["pids"], "pids")?.map(|n| json!(n as i64)));
    for (v, key) in [(&limits["memory"], "Memory"), (&holds["memory"], "MemoryReservation")] {
        set(&mut host, key, v.as_str().map(|v| need_bytes("memory", v).map(|n| json!(n))).transpose()?);
    }
    if again.is_object() && s["restart"].is_null() {
        let (kind, tries) = (again["condition"].as_str().unwrap_or("any"), number(&again["max_attempts"], "max_attempts")?.unwrap_or(0.0) as u64);
        host["RestartPolicy"] = json!({ "Name": match kind { "none" => "no", "on-failure" => "on-failure", _ => "always" }, "MaximumRetryCount": if kind == "on-failure" { tries } else { 0 } });
    }
    let mut wants: Vec<Value> = holds["devices"].as_array().cloned().unwrap_or_default();
    match &s["gpus"] {
        Value::Array(a) => wants.extend(a.iter().map(|g| { let mut g = g.clone(); push(&mut g["capabilities"], json!("gpu")); g })),
        Value::Null => {}
        g => wants.push(json!({ "count": g, "capabilities": ["gpu"] })),
    }
    for d in wants {
        let count = match d["count"].as_str() {
            Some("all") | None if d["device_ids"].is_null() => -1,
            n => n.unwrap_or("0").parse::<i64>().unwrap_or(-1),
        };
        push(&mut host["DeviceRequests"], json!({ "Driver": text(&d["driver"]), "Count": count, "DeviceIDs": d["device_ids"], "Capabilities": [d["capabilities"]] }));
    }
    for d in s["devices"].as_array().into_iter().flatten() {
        push(&mut host["Devices"], device(&text(d)));
    }
    for o in s["security_opt"].as_array().into_iter().flatten() {
        push(&mut host["SecurityOpt"], json!(security(&text(o))?));
    }
    for (k, u) in s["ulimits"].as_object().into_iter().flatten() {
        let n = |v: &Value| number(v, k).map(|n| n.unwrap_or(0.0) as i64);
        push(&mut host["Ulimits"], json!({ "Name": k, "Soft": n(&u["soft"])?, "Hard": n(&u["hard"])? }));
    }
    let table = |v: &Value| v.as_object().map(|o| Value::Object(o.iter().map(|(k, v)| (k.clone(), json!(text(v)))).collect::<Map<_, _>>()));
    for (k, key) in [("sysctls", "Sysctls"), ("annotations", "Annotations"), ("storage_opt", "StorageOpt")] {
        set(&mut host, key, table(&s[k]).filter(|t| t != &json!({})));
    }
    if s["logging"].is_object() {
        host["LogConfig"] = json!({ "Type": text(&s["logging"]["driver"]), "Config": table(&s["logging"]["options"]).unwrap_or(json!({})) });
    }
    for t in s["tmpfs"].as_array().into_iter().flatten() {
        let t = text(t);
        let (path, options) = t.split_once(':').unwrap_or((&t, ""));
        host["Tmpfs"][path] = json!(options);
    }
    for v in s["volumes"].as_array().into_iter().flatten() {
        mount(p, v, &mut b, &mut host)?;
    }
    for from in s["volumes_from"].as_array().into_iter().flatten().map(text) {
        let from = from.strip_prefix("container:").map_or_else(|| {
            let (n, mode) = from.split_once(':').map_or((from.as_str(), String::new()), |(n, m)| (n, format!(":{m}")));
            others.get(n).map(|id| format!("{id}{mode}")).ok_or_else(|| format!("{n} is not running"))
        }, |c| Ok(c.to_owned()))?;
        push(&mut host["VolumesFrom"], json!(from));
    }

    for (k, key) in [("network_mode", "NetworkMode"), ("pid", "PidMode"), ("ipc", "IpcMode")] {
        if let Some(m) = s[k].as_str() {
            host[key] = json!(match m.strip_prefix("service:") {
                Some(n) => format!("container:{}", others.get(n).ok_or_else(|| format!("{n} is not running"))?),
                None => m.to_owned(),
            });
        }
    }
    if s["network_mode"].is_null() {
        let mut nets: Vec<(String, Value)> = s["networks"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect();
        if nets.is_empty() && uses_default(s) {
            nets.push(("default".into(), json!({})));
        }
        // The most important one first: it leads to the outside.
        nets.sort_by_key(|n| -n.1["priority"].as_str().and_then(|p| p.parse::<i64>().ok()).unwrap_or(0));
        let mut ends = json!({});
        for (i, (k, v)) in nets.iter().enumerate() {
            let real = p.network_name(k);
            let mut names = vec![name.to_owned()];
            names.extend(v["aliases"].as_array().into_iter().flatten().map(text));
            // `links: [db:database]` in another service gives this one a second name.
            for l in p.services.values().flat_map(|o| o["links"].as_array().into_iter().flatten()).map(text) {
                if let Some((n, alias)) = l.split_once(':').filter(|l| l.0 == name) {
                    debug_assert_eq!(n, name);
                    names.push(alias.to_owned());
                }
            }
            names.dedup();
            let mut e = json!({ "Aliases": names });
            for (from, to) in [("ipv4_address", "IPv4Address"), ("ipv6_address", "IPv6Address")] {
                set(&mut e["IPAMConfig"], to, v[from].as_str().map(|a| json!(a)));
            }
            if e["IPAMConfig"].is_null() {
                e.as_object_mut().unwrap().remove("IPAMConfig");
            }
            set(&mut e, "MacAddress", v["mac_address"].as_str().map(|a| json!(a)));
            if i == 0 {
                host["NetworkMode"] = json!(real);
            }
            ends[real] = e;
        }
        b["NetworkingConfig"] = json!({ "EndpointsConfig": ends });
    }
    let extras = files(p, s, &mut host)?;
    b["HostConfig"] = host;

    let mut labels = table(&s["labels"]).unwrap_or(json!({}));
    let needs: Vec<String> = p.needs(s).iter().map(|(n, how)| format!("{n}:{}:{}", text(&how["condition"]), how["restart"])).collect();
    for (k, v) in [(PROJECT, p.name.clone()), (SERVICE, name.to_owned()), (ONEOFF, "False".into()), (NEEDS, needs.join(",")), ("com.docker.compose.version", env!("CARGO_PKG_VERSION").into()), ("com.docker.compose.project.working_dir", p.dir.to_string_lossy().into_owned()), ("com.docker.compose.project.config_files", p.files.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>().join(","))] {
        labels[k] = json!(v);
    }
    b["Labels"] = labels;
    Ok((b, extras))
}

fn mount(p: &Project, v: &Value, b: &mut Value, host: &mut Value) -> Res<()> {
    let (target, only) = (text(&v["target"]), is_on(&v["read_only"]));
    match (v["type"].as_str().unwrap_or("volume"), v["source"].as_str()) {
        ("volume", None) => b["Volumes"][&target] = json!({}),
        ("volume", Some(key)) => {
            let real = p.real_name(key, p.volumes.get(key).unwrap_or(&Value::Null));
            if v["volume"]["subpath"].is_null() && !is_on(&v["volume"]["nocopy"]) {
                push(&mut host["Binds"], json!(format!("{real}:{target}{}", if only { ":ro" } else { "" })));
            } else {
                let mut m = json!({ "Type": "volume", "Source": real, "Target": target, "ReadOnly": only, "VolumeOptions": { "NoCopy": is_on(&v["volume"]["nocopy"]) } });
                set(&mut m["VolumeOptions"], "Subpath", v["volume"]["subpath"].as_str().map(|s| json!(s)));
                push(&mut host["Mounts"], m);
            }
        }
        ("bind", Some(from)) => {
            let create = v["bind"]["create_host_path"].is_null() || is_on(&v["bind"]["create_host_path"]);
            if create {
                let mut how = vec![if only { "ro" } else { "rw" }.to_owned()];
                how.extend(["selinux", "propagation"].iter().filter_map(|k| v["bind"][k].as_str()).map(str::to_owned));
                push(&mut host["Binds"], json!(format!("{from}:{target}:{}", how.join(","))));
            } else {
                let mut m = json!({ "Type": "bind", "Source": from, "Target": target, "ReadOnly": only });
                set(&mut m["BindOptions"], "Propagation", v["bind"]["propagation"].as_str().map(|s| json!(s)));
                if m["BindOptions"].is_null() {
                    m.as_object_mut().unwrap().remove("BindOptions");
                }
                push(&mut host["Mounts"], m);
            }
        }
        ("tmpfs", _) => {
            let mut m = json!({ "Type": "tmpfs", "Target": target, "TmpfsOptions": {} });
            set(&mut m["TmpfsOptions"], "SizeBytes", v["tmpfs"]["size"].as_str().map(|s| need_bytes("tmpfs size", s).map(|n| json!(n))).transpose()?);
            set(&mut m["TmpfsOptions"], "Mode", v["tmpfs"]["mode"].as_str().and_then(|m| u32::from_str_radix(m.trim_start_matches("0o"), 8).ok()).map(|m| json!(m)));
            push(&mut host["Mounts"], m);
        }
        ("npipe", Some(from)) => push(&mut host["Mounts"], json!({ "Type": "npipe", "Source": from, "Target": target })),
        (kind, _) => return Err(format!("volumes of the type {kind} are not supported").into()),
    }
    Ok(())
}

/// Secrets and configs. Those that are files are mounted; the others are written into the container.
fn files(p: &Project, s: &Value, host: &mut Value) -> Res<Vec<Extra>> {
    let mut out = vec![];
    for (kind, all, folder) in [("secrets", &p.secrets, "/run/secrets/"), ("configs", &p.configs, "/")] {
        for x in s[kind].as_array().into_iter().flatten() {
            let key = text(&x["source"]);
            let from = &all[&key];
            let target = match x["target"].as_str() {
                Some(t) if t.starts_with('/') => t.to_owned(),
                t => format!("{folder}{}", t.unwrap_or(&key)),
            };
            if external(from) {
                return Err(format!("{key}: external {kind} only exist in Swarm. Use a file or a variable").into());
            }
            if let Some(f) = from["file"].as_str() {
                push(&mut host["Mounts"], json!({ "Type": "bind", "Source": f, "Target": target, "ReadOnly": true }));
                continue;
            }
            let data = match (from["environment"].as_str(), from["content"].as_str()) {
                (Some(n), _) => p.env.get(n).ok_or_else(|| format!("{key}: the variable {n} is not set"))?,
                (_, Some(c)) => c.to_owned(),
                _ => return Err(format!("{key} needs a file, an environment or a content").into()),
            };
            let n = |k: &str| x[k].as_str().and_then(|n| n.parse().ok()).unwrap_or(0);
            out.push(Extra { path: target, data: data.into_bytes(), mode: x["mode"].as_str().and_then(|m| u32::from_str_radix(m.trim_start_matches("0o"), 8).ok()).unwrap_or(0o444), owner: (n("uid"), n("gid")) });
        }
    }
    Ok(out)
}

/// The same for the same settings, so that only what changed is made again.
pub fn hash(body: &Value, extras: &[Extra], image_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut body = body.clone();
    // Where the files are does not change a container.
    if let Some(l) = body["Labels"].as_object_mut() {
        l.retain(|k, _| !k.starts_with("com.docker.compose.") || k == PROJECT || k == SERVICE);
    }
    let mut h = Sha256::new();
    h.update(body.to_string());
    h.update(image_id);
    for e in extras {
        h.update(format!("\0{}\0{:o}\0{:?}\0{}\0", e.path, e.mode, e.owner, e.data.len()));
        h.update(&e.data);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::compose::file::{Wish, load};

    #[test]
    fn a_service_becomes_a_container() {
        let dir = std::env::temp_dir().join(format!("cr8-body-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("compose.yaml"), r#"
name: shop
services:
  db: {image: db, networks: {back: {aliases: [store], ipv4_address: 10.1.0.5}}}
  web:
    image: web
    command: run it
    environment: {A: 1}
    ports: ["80:8080"]
    volumes: [data:/d:ro, /anon, {type: tmpfs, target: /t, tmpfs: {size: 1m}}]
    networks: [back, front]
    links: ["db:mysql"]
    healthcheck: {test: [CMD, x], interval: 2s, retries: 4}
    deploy: {resources: {limits: {cpus: "0.5", memory: 64M}}, restart_policy: {condition: on-failure, max_attempts: 3}}
    secrets: [s]
    stop_grace_period: 1m
  side: {image: x, network_mode: "service:web"}
networks: {back: , front: {name: outer, external: true}}
volumes: {data: }
secrets: {s: {content: hush}}
"#).unwrap();
        let p = load(&Wish { dir: Some(dir.to_string_lossy().into_owned()), ..Default::default() }, true).unwrap();
        let none = HashMap::new();
        let (b, extras) = make(&p, "web", &p.services["web"], &none).unwrap();
        let h = &b["HostConfig"];
        assert_eq!((&b["Cmd"], &b["Env"], &b["StopTimeout"], &b["Healthcheck"]), (&json!(["run", "it"]), &json!(["A=1"]), &json!(60), &json!({ "Test": ["CMD", "x"], "Interval": 2_000_000_000u64, "Retries": 4 })));
        assert_eq!((&h["Binds"], &b["Volumes"], &h["PortBindings"]), (&json!(["shop_data:/d:ro"]), &json!({ "/anon": {} }), &json!({ "8080/tcp": [{ "HostIp": "", "HostPort": "80" }] })));
        assert_eq!((&h["NanoCpus"], &h["Memory"], &h["RestartPolicy"]), (&json!(500_000_000), &json!(64 << 20), &json!({ "Name": "on-failure", "MaximumRetryCount": 3 })));
        assert_eq!((&h["NetworkMode"], b["NetworkingConfig"]["EndpointsConfig"].as_object().unwrap().keys().cloned().collect::<Vec<_>>()), (&json!("shop_back"), vec!["outer".to_owned(), "shop_back".into()]));
        assert_eq!((extras[0].path.as_str(), &extras[0].data[..], b["Labels"][NEEDS].as_str().unwrap()), ("/run/secrets/s", &b"hush"[..], "db:service_started:false"));
        let (d, _) = make(&p, "db", &p.services["db"], &none).unwrap();
        assert_eq!(d["NetworkingConfig"]["EndpointsConfig"]["shop_back"], json!({ "Aliases": ["db", "store", "mysql"], "IPAMConfig": { "IPv4Address": "10.1.0.5" } }));
        assert!(make(&p, "side", &p.services["side"], &none).is_err());
        assert_eq!(make(&p, "side", &p.services["side"], &HashMap::from([("web".into(), "id1".into())])).unwrap().0["HostConfig"]["NetworkMode"], "container:id1");
        assert_ne!(hash(&b, &extras, "1"), hash(&b, &extras, "2"));
        assert_ne!(hash(&b, &extras, "1"), hash(&b, &[], "1"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
