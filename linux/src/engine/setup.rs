//! Turns the settings a container was created with into what `run` needs, and the few requests only Linux containers have.
use super::{
    child::{User, find_user},
    layer::{self, How},
    net::Address,
    run::{self, DeviceFile, Mount, Plan, Setup},
    sys::{Root, inside},
    *,
};
use std::os::unix::fs::MetadataExt;

/// Makes sure this folder and this computer are fit for the engine.
pub fn prepare(root: &Path) -> Res<()> {
    if ["engine-id", "overlay2"].iter().any(|f| root.join(f).exists()) {
        return Err(format!("{} belongs to Docker's own engine. Choose another folder with: cr8 install --data FOLDER", root.display()).into());
    }
    if let Some(up) = root.parent() {
        std::fs::create_dir_all(up)?;
    }
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    // Images contain programs that run as root for anyone who can reach them.
    match std::fs::DirBuilder::new().mode(0o700).create(root) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?,
        r => r?,
    }
    run::prepare()?;
    // What unfinished work left behind.
    for f in std::fs::read_dir(root.join("downloads")).into_iter().flatten().flatten().filter(|f| f.path().is_dir()) {
        layer::unmount(&f.path());
        layer::unmount(&f.path().join("disk"));
        layer::remove_tree(&f.path())?;
    }
    layer::prepare(root)
}

/// Refuses settings that would silently do nothing.
pub fn check(host: &Value) -> Api<()> {
    let text = |k: &str| host[k].as_str().unwrap_or("");
    let filled = |k: &str| host[k].as_array().is_some_and(|a| !a.is_empty());
    let sorry = |what: &str| Err(bad(format!("Cr8's Linux engine does not support {what} yet")));
    devices::check_gpus(host).map_err(|e| bad(e.to_string()))?;
    for (key, what) in [("PidMode", "--pid"), ("IpcMode", "--ipc"), ("UTSMode", "--uts"), ("UsernsMode", "--userns"), ("CgroupnsMode", "--cgroupns")] {
        if key == "PidMode" && text(key).starts_with("container:") {
            continue;
        }
        if !["", "host", "private", "shareable"].contains(&text(key)) {
            return sorry(&format!("{what} {}", text(key)));
        }
    }
    if filled("Links") {
        return sorry("--link. Put both containers on the same network instead");
    }
    for r in strings(&host["DeviceCgroupRules"]) {
        allow::rule(&r).map_err(|e| bad(e.to_string()))?;
    }
    for d in host["Devices"].as_array().into_iter().flatten() {
        allow::access(d["CgroupPermissions"].as_str().unwrap_or("")).map_err(|e| bad(e.to_string()))?;
    }
    let log = host["LogConfig"]["Type"].as_str().unwrap_or("");
    if !["", "json-file", "local", "none"].contains(&log) {
        return sorry(&format!("the log driver {log}"));
    }
    run::sandbox(host).map(drop).map_err(bad)
}

/// Who a container runs as, by the names in its own files.
fn user_in(root: &Path, user: &str) -> Res<User> {
    inside(Root::Folder(root), || {
        let read = |f: &str| std::fs::read_to_string(f).unwrap_or_default();
        find_user(user, &[], &read("/etc/passwd"), &read("/etc/group"))
    })
}

/// Creates a missing folder on this computer. It gets the owner of the folder it is made in, not root.
pub fn make_folder(path: &Path) -> std::io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    let up = path.parent().unwrap_or(Path::new("/"));
    make_folder(up)?;
    std::fs::create_dir(path)?;
    let owner = std::fs::metadata(up)?;
    std::os::unix::fs::chown(path, Some(owner.uid()), Some(owner.gid()))
}

/// A new volume starts with what the image has at that place, including who owns it.
pub fn fill_volumes(mounts: &[Value], root: &Path) -> Res<()> {
    for m in mounts.iter().filter(|m| m["Type"] == "volume" && !m["Mode"].as_str().is_some_and(|m| m.contains("nocopy"))) {
        let (data, inner) = (PathBuf::from(m["Source"].as_str().unwrap_or("")), PathBuf::from(m["Destination"].as_str().unwrap_or("")));
        if std::fs::read_dir(&data)?.next().is_some() {
            continue;
        }
        let found = inside(Root::Folder(root), || {
            let Ok(meta) = std::fs::metadata(&inner) else { return Ok(None) };
            if !meta.is_dir() {
                return Ok(None);
            }
            let names = std::fs::read_dir(&inner)?.map(|e| e.map(|e| (e.path(), PathBuf::from(e.file_name())))).collect::<std::io::Result<Vec<_>>>()?;
            Ok(Some((meta, names)))
        })?;
        let Some((meta, names)) = found else { continue };
        layer::transfer(Root::Folder(root), &names, Root::Folder(&data), Path::new("/"), &How::default())?;
        std::os::unix::fs::chown(&data, Some(meta.uid()), Some(meta.gid()))?;
        std::fs::set_permissions(&data, meta.permissions())?;
    }
    Ok(())
}

impl Native {
    pub(super) fn system_config(&self, c: &Container, m: &Meta, root: &str, address: Option<&Address>) -> Res<Plan> {
        let host = &m.host;
        let shares = |key: &str| host[key] == "host";
        let mut namespaces = libc::CLONE_NEWNS;
        for (key, flag) in [("PidMode", libc::CLONE_NEWPID), ("IpcMode", libc::CLONE_NEWIPC), ("UTSMode", libc::CLONE_NEWUTS), ("CgroupnsMode", libc::CLONE_NEWCGROUP)] {
            if !shares(key) && !host[key].as_str().is_some_and(|m| m.starts_with("container:")) {
                namespaces |= flag;
            }
        }
        let name = m.config["Hostname"].as_str().filter(|h| !h.is_empty());
        let hostname = match name {
            Some(n) => n.to_owned(),
            None if host["NetworkMode"].as_str().is_some_and(|n| n.starts_with("container:")) => {
                let other = self.find(&host["NetworkMode"].as_str().unwrap_or("")[10..]).map_err(|e| e.1)?;
                std::fs::read_to_string(other.dir.join("hostname"))?.trim().to_owned()
            }
            None if shares("NetworkMode") || shares("UTSMode") => std::fs::read_to_string("/proc/sys/kernel/hostname")?.trim().to_owned(),
            None => c.id[..12].to_owned(),
        };
        let processes = match host["PidMode"].as_str().and_then(|p| p.strip_prefix("container:")) {
            Some(other) => {
                let other = self.find(other).map_err(|e| e.1)?;
                let system = other.run.lock().unwrap().as_ref().map(|r| r.system.clone());
                Some(system.ok_or(format!("cannot join the processes of container {}: it is not running", other.meta().name))?.main()?.clone())
            }
            None => None,
        };
        let sandbox = run::sandbox(host)?;
        let mut mounts = vec![];
        for (path, target) in self.name_files(c, m, address, &hostname)? {
            mounts.push(Mount { source: Some(path), target: target.into(), propagation: libc::MS_PRIVATE, ..Default::default() });
        }
        // The files a container leaves in your folders belong to whoever owns the folder, not to root.
        let me = if m.config["Labels"]["cr8.own-files"] == "true" { Some(user_in(Path::new(root), m.config["User"].as_str().unwrap_or(""))?) } else { None };
        for v in &m.mounts {
            let text = |k: &str| v[k].as_str().unwrap_or("").to_owned();
            let propagation = match text("Propagation").trim_start_matches('r') {
                "shared" => libc::MS_SHARED,
                "slave" => libc::MS_SLAVE,
                _ => libc::MS_PRIVATE,
            };
            let owners = match &me {
                Some(me) if v["Type"] == "bind" => {
                    let at = std::fs::metadata(text("Source")).map_err(|e| format!("{}: {e}", text("Source")))?;
                    Some(((me.uid, at.uid()), (me.gid, at.gid()))).filter(|(u, g)| u.0 != u.1 || g.0 != g.1)
                }
                _ => None,
            };
            mounts.push(Mount { source: Some(text("Source").into()), target: text("Destination"), read_only: v["RW"] == false, devices: sandbox.privileged, propagation, options: String::new(), owners });
        }
        for (target, options) in host["Tmpfs"].as_object().into_iter().flatten() {
            mounts.push(Mount { target: target.clone(), options: options.as_str().unwrap_or("").into(), ..Default::default() });
        }
        for v in host["Mounts"].as_array().into_iter().flatten().filter(|v| v["Type"] == "tmpfs") {
            let o = &v["TmpfsOptions"];
            let mut options: Vec<String> = o["SizeBytes"].as_u64().filter(|n| *n > 0).map(|n| format!("size={n}")).into_iter().collect();
            options.extend(o["Mode"].as_u64().filter(|n| *n > 0).map(|n| format!("mode={n:o}")));
            options.extend((v["ReadOnly"] == true).then(|| "ro".to_owned()));
            mounts.push(Mount { target: v["Target"].as_str().unwrap_or("").into(), options: options.join(","), ..Default::default() });
        }
        // Outer folders first, so that none hides another.
        mounts.sort_by_key(|m| Path::new(&m.target).components().count());
        let mut devices: Vec<DeviceFile> = vec![];
        for d in host["Devices"].as_array().into_iter().flatten() {
            let from = d["PathOnHost"].as_str().unwrap_or("");
            devices.push(DeviceFile { source: from.into(), target: crate::first(d["PathInContainer"].as_str().unwrap_or(""), from).into(), access: allow::access(d["CgroupPermissions"].as_str().unwrap_or(""))? });
        }
        if sandbox.privileged {
            // The terminals and memory folders below /dev are the container's own.
            let own = ["null", "zero", "full", "random", "urandom", "tty", "console", "ptmx", "pts", "shm", "mqueue", "fd", "stdin", "stdout", "stderr", "core", "log", "hugepages"];
            for e in std::fs::read_dir("/dev")?.flatten() {
                let (name, path) = (e.file_name().to_string_lossy().into_owned(), e.path().to_string_lossy().into_owned());
                if !own.contains(&name.as_str()) && !e.file_type()?.is_symlink() {
                    devices.push(DeviceFile { source: path.clone(), target: path, access: 0 }); // these containers may open everything
                }
            }
        }
        let settings = host["Sysctls"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned())).collect();
        let shm = host["ShmSize"].as_u64().filter(|n| *n > 0).unwrap_or(64 << 20);
        let setup = Setup { root: root.into(), namespaces, network: None, processes: None, hostname, mounts, devices, device_rules: strings(&host["DeviceCgroupRules"]), gifts: Default::default(), shm, settings, read_only: host["ReadonlyRootfs"] == true, init: host["Init"] == true };
        Ok(Plan { sandbox, setup, network: address.map(|a| a.space.clone()), processes, limits: run::limits(host) })
    }

    /// `docker kill`, which can send any signal and only counts as a stop if it is meant to end the container.
    pub(super) async fn send_signal(&self, c: &Arc<Container>, name: &str) -> Api<()> {
        let n = run::signal_number(crate::first(name, "KILL")).ok_or_else(|| bad(format!("Invalid signal: {name}")))?;
        let process = c.run.lock().unwrap().as_ref().map(|r| r.process.clone()).ok_or_else(|| conflict(format!("container {} is not running", c.id)))?;
        let stop = run::signal_number(c.meta().config["StopSignal"].as_str().unwrap_or("")).unwrap_or(libc::SIGTERM);
        if n == libc::SIGKILL || n == stop {
            c.change(|m| m.stopped = true);
        }
        self.container_event(c, "kill", json!({ "signal": n.to_string() }));
        if n == libc::SIGKILL {
            self.halt(c, 0).await;
        } else {
            process.signal(n);
        }
        Ok(())
    }

    /// `docker update`: limits apply at once, also while the container runs.
    pub(super) fn update(&self, c: &Container, wanted: &Value) -> Api<()> {
        const KEYS: [&str; 10] = ["Memory", "MemorySwap", "MemoryReservation", "NanoCpus", "CpuQuota", "CpuPeriod", "CpuShares", "CpusetCpus", "CpusetMems", "PidsLimit"];
        let mut host = c.meta().host.clone();
        for k in KEYS {
            if !wanted[k].is_null() && wanted[k] != 0 && wanted[k] != "" {
                host[k] = wanted[k].clone();
            }
        }
        if let Some(r) = c.run.lock().unwrap().as_ref() {
            r.system.limit(&run::limits(&host)).map_err(bad)?;
        }
        if wanted["RestartPolicy"]["Name"].as_str().is_some_and(|n| !n.is_empty()) {
            host["RestartPolicy"] = wanted["RestartPolicy"].clone();
        }
        c.change(|m| m.host = host);
        Ok(())
    }
}

/// `docker top`: what ps says about the container's processes.
pub fn top(ids: &[String], options: &str) -> Res<Value> {
    let options: Vec<&str> = options.split_whitespace().collect();
    let out = std::process::Command::new("ps").args(if options.is_empty() { vec!["-ef"] } else { options }).output()?;
    if !out.status.success() {
        return Err(format!("ps: {}", String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("")).into());
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let titles: Vec<&str> = lines.next().unwrap_or("").split_whitespace().collect();
    let at = titles.iter().position(|t| *t == "PID").ok_or("these ps options show no PID column")?;
    let mut rows = vec![];
    for l in lines {
        // Only the last column, the command, may contain spaces.
        let mut words = l.split_whitespace();
        let mut row: Vec<String> = words.by_ref().take(titles.len() - 1).map(str::to_owned).collect();
        row.push(words.collect::<Vec<_>>().join(" "));
        if row.get(at).is_some_and(|p| ids.contains(p)) {
            rows.push(row);
        }
    }
    Ok(json!({ "Titles": titles, "Processes": rows }))
}
