//! Puts a newer image under a container that stays the same otherwise, and takes it back when that was no good idea.
//! The container keeps its id, name, networks and volumes. What it had before is kept beside it: its own files as `disk.old`,
//! its settings in `Meta::before`, and its volumes as snapshots.
use super::{api::seconds, layer::remove_tree, *};

/// What a container was before its last update.
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Before {
    pub image_id: String,
    pub layers: Vec<String>,
    config: Value,
    host: Value,
    mounts: Vec<Value>,
    ports: Vec<(String, String, u16, u16)>,
    running: bool,
    /// When it was updated.
    at: i64,
    /// Volume and id of the snapshots from then.
    snapshots: Vec<(String, String)>,
}

impl Meta {
    /// Images it still needs: its own, and the one it can go back to.
    pub(super) fn needs(&self, image: &str) -> bool {
        self.image_id == image || self.before.as_ref().is_some_and(|b| b.image_id == image)
    }

    fn go_back(&mut self) {
        if let Some(b) = self.before.take() {
            (self.image_id, self.layers, self.config, self.host, self.mounts, self.ports, self.fill) = (b.image_id, b.layers, b.config, b.host, b.mounts, b.ports, false);
        }
    }
}

impl Native {
    /// Every container with what is needed to tell whether its image is still the newest.
    pub(super) fn upgrades(&self) -> Value {
        let images = self.images.lock().unwrap().clone();
        let version = |id: &str| images.iter().find(|i| i.id == id).map(|i| json!({ "Id": i.id, "Created": i.config["created"], "Platform": format!("{OS}/{}", i.config["architecture"].as_str().unwrap_or(ARCH)), "Version": i.config["config"]["Labels"]["org.opencontainers.image.version"], "Digests": i.digests }));
        let mut all = self.list();
        all.sort_by_key(|c| c.meta().name);
        all.iter().map(|c| c.meta()).zip(&all).map(|(m, c)| {
            let before = m.before.as_ref().map(|b| json!({ "At": b.at / 1_000_000_000, "Image": version(&b.image_id), "Volumes": b.snapshots.iter().map(|s| &s.0).collect::<Vec<_>>() }));
            let folders: Vec<&Value> = m.mounts.iter().filter(|m| m["Type"] == "bind" && m["RW"] == true).map(|m| &m["Source"]).collect();
            json!({ "Id": c.id, "Name": m.name, "Running": m.running, "Image": m.image, "Now": version(&m.image_id), "Before": before, "Folders": folders })
        }).collect()
    }

    /// Changes over to what the container's image name stands for now. The image has to be here already.
    pub(super) async fn upgrade(self: &Arc<Self>, c: &Arc<Container>) -> Api<Value> {
        // In a task of its own: whoever asked may go away, but the container must not stay stopped because of that.
        let (n, c) = (self.clone(), c.clone());
        tokio::spawn(async move { n.upgrade_now(&c).await }).await.map_err(|e| Fail::from(crate::Error::from(e)))?
    }

    async fn upgrade_now(self: &Arc<Self>, c: &Arc<Container>) -> Api<Value> {
        let old = c.meta();
        if old.host["AutoRemove"] == true {
            return Err(conflict("this container was started with --rm: updating it means stopping it, and then it would be deleted"));
        }
        let _shared = self.pulling.read().await; // so nobody deletes the image meanwhile
        let image = self.image(&old.image)?;
        if image.id == old.image_id {
            return Ok(json!({ "Changed": false }));
        }
        // Everything that can be wrong is found before the container is touched.
        let own = given(&old.config, &self.image(&old.image_id).map(|i| i.config["config"].clone()).unwrap_or_default());
        let config = merge(&own, &image.config["config"]);
        if arguments(&config).is_empty() {
            return Err(bad("the new image does not say what to run"));
        }
        let ports = if shares_network(&old.host) { vec![] } else { wanted_ports(&config, &old.host)? };
        let mut mounts = self.make_mounts(&config, &old.host, &old.mounts)?;
        // From other containers, or from a volume that only the old image asked for: nothing gets lost.
        let more: Vec<Value> = old.mounts.iter().filter(|m| !mounts.iter().any(|n| n["Destination"] == m["Destination"])).cloned().collect();
        mounts.extend(more);

        self.pause_for_change(c).await?;
        let volumes: std::collections::BTreeSet<String> = old.mounts.iter().filter(|m| m["Type"] == "volume" && m["RW"] == true).filter_map(|m| m["Name"].as_str().map(str::to_owned)).collect();
        let name: String = format!("Before the update of {}", old.name).chars().take(100).collect();
        let mut snapshots = vec![];
        for v in volumes {
            match self.save_snapshot(&v, &name).await {
                Ok(s) => snapshots.push((v, s["Id"].as_str().unwrap_or("").to_owned())),
                Err(e) => return Err(self.as_it_was(c, old.running, e).await),
            }
        }
        if let Err(e) = self.forget_before(c).await {
            return Err(self.as_it_was(c, old.running, e).await);
        }
        let changed = async {
            let _busy = c.busy.lock().await;
            if c.running() {
                return Err(conflict("the container started meanwhile. Nothing was changed"));
            }
            let (dir, parents) = (c.dir.clone(), self.layer_dirs(&image.layers));
            blocking(move || {
                remove_tree(&dir.join("disk.new"))?;
                layer::create_writable(&dir.join("disk.new"), &parents)?;
                std::fs::rename(dir.join("disk"), dir.join("disk.old"))?;
                if let Err(e) = std::fs::rename(dir.join("disk.new"), dir.join("disk")) {
                    std::fs::rename(dir.join("disk.old"), dir.join("disk"))?;
                    return Err(e.into());
                }
                Ok(())
            }).await?;
            let before = Before { image_id: old.image_id.clone(), layers: old.layers, config: old.config, host: old.host, mounts: old.mounts, ports: old.ports, running: old.running, at: now(), snapshots };
            c.change(|m| (m.image_id, m.layers, m.config, m.mounts, m.ports, m.fill, m.before) = (image.id.clone(), image.layers, config, mounts, ports, true, Some(Box::new(before))));
            Ok(())
        }.await;
        if let Err(e) = changed {
            return Err(self.as_it_was(c, old.running, e).await);
        }
        self.touch_image(&image.id);
        if old.running
            && let Err(Fail(status, e)) = self.start(c).await
            && status != StatusCode::NOT_MODIFIED
        {
            self.swap_back(c).await?;
            return Err(self.as_it_was(c, true, conflict(format!("the new image does not start: {e}. The container has its old image again"))).await);
        }
        self.container_event(c, "update", Value::Null);
        Ok(json!({ "Changed": true }))
    }

    /// Back to the image and the files from before the update, and with `data` also to the volumes as they were then.
    pub(super) async fn downgrade(self: &Arc<Self>, c: &Arc<Container>, data: bool) -> Api<()> {
        let (n, c) = (self.clone(), c.clone());
        tokio::spawn(async move {
            let Some(b) = c.meta().before else { return Err(conflict("there is no earlier image to go back to")) };
            let saved = n.snapshots();
            if data && let Some((v, _)) = b.snapshots.iter().find(|(v, id)| !saved.iter().any(|s| s["Volume"] == v.as_str() && s["Id"] == id.as_str())) {
                return Err(conflict(format!("the snapshot of {v} from before the update was deleted. Go back without the volumes instead: --keep-data")));
            }
            let run = b.running || c.running();
            n.pause_for_change(&c).await?;
            for (volume, id) in b.snapshots.iter().filter(|_| data) {
                if let Err(e) = n.restore_snapshot(volume, id).await {
                    return Err(n.as_it_was(&c, run, e).await);
                }
            }
            if let Err(e) = n.swap_back(&c).await {
                return Err(n.as_it_was(&c, run, e).await);
            }
            n.container_event(&c, "update", Value::Null);
            match if run { n.start(&c).await } else { Ok(()) } {
                Err(Fail(StatusCode::NOT_MODIFIED, _)) => Ok(()),
                done => done,
            }
        }).await.map_err(|e| Fail::from(crate::Error::from(e)))?
    }

    async fn pause_for_change(self: &Arc<Self>, c: &Arc<Container>) -> Api<()> {
        match self.stop(c, seconds("", c)).await {
            Err(Fail(StatusCode::NOT_MODIFIED, _)) => Ok(()),
            done => done,
        }
    }

    /// Nothing came of it, so it runs again if it did before.
    async fn as_it_was(self: &Arc<Self>, c: &Arc<Container>, run: bool, why: Fail) -> Fail {
        match if run { self.start(c).await } else { Ok(()) } {
            Ok(()) | Err(Fail(StatusCode::NOT_MODIFIED, _)) => why,
            Err(e) => Fail(why.0, format!("{}. And it did not start again: {}", why.1, e.1)),
        }
    }

    async fn swap_back(&self, c: &Arc<Container>) -> Api<()> {
        let _busy = c.busy.lock().await;
        if c.running() {
            return Err(conflict("the container started meanwhile. Nothing was changed"));
        }
        let dir = c.dir.clone();
        blocking(move || {
            remove_tree(&dir.join("disk.new"))?;
            std::fs::rename(dir.join("disk"), dir.join("disk.new"))?;
            if let Err(e) = std::fs::rename(dir.join("disk.old"), dir.join("disk")) {
                std::fs::rename(dir.join("disk.new"), dir.join("disk"))?;
                return Err(e.into());
            }
            Ok(())
        }).await?;
        c.change(Meta::go_back);
        let gone = c.dir.join("disk.new");
        let _ = blocking(move || remove_tree(&gone)).await;
        Ok(())
    }

    /// The update stays, so what is there to go back to can go. Its snapshots stay in the list of snapshots.
    pub(super) async fn forget_before(&self, c: &Arc<Container>) -> Api<()> {
        let (old, gone) = (c.dir.join("disk.old"), c.dir.join("disk.gone"));
        let there = c.meta().before.is_some();
        if there {
            let (old, gone) = (old, gone.clone());
            blocking(move || {
                remove_tree(&gone)?;
                Ok(std::fs::rename(old, gone)?)
            }).await?;
            c.change(|m| m.before = None);
        }
        blocking(move || remove_tree(&gone)).await?;
        Ok(())
    }
}

/// After a crash in the middle of an update or of going back: finishes or undoes it, so that files and settings belong together.
pub(super) fn mend(dir: &Path, meta: &mut Meta) -> Res<()> {
    let [disk, old, new, gone] = ["disk", "disk.old", "disk.new", "disk.gone"].map(|n| dir.join(n));
    if meta.before.is_some() {
        if !disk.exists() && new.exists() {
            std::fs::rename(&new, &disk)?;
        } else if !old.exists() {
            if new.exists() { meta.go_back() } else { meta.before = None }
            save(&dir.join("container.json"), meta)?;
        }
    } else if old.exists() {
        remove_tree(&disk)?;
        std::fs::rename(&old, &disk)?;
    }
    remove_tree(&new)?;
    remove_tree(&gone)
}

/// What whoever made the container asked for, without what only came from its image. Then a new image can bring its own.
fn given(config: &Value, image: &Value) -> Value {
    let mut c = config.as_object().cloned().unwrap_or_default();
    if c.get("Entrypoint").unwrap_or(&Value::Null) == &image["Entrypoint"] {
        c.remove("Entrypoint");
        if c.get("Cmd").unwrap_or(&Value::Null) == &image["Cmd"] {
            c.remove("Cmd");
            c.remove("ArgsEscaped");
        }
    }
    for k in ["WorkingDir", "User", "Shell", "StopSignal", "StopTimeout"] {
        if c.get(k).is_some_and(|v| *v == image[k]) {
            c.remove(k);
        }
    }
    if let Some(env) = c.get_mut("Env").and_then(Value::as_array_mut) {
        let theirs = image["Env"].as_array().cloned().unwrap_or_default();
        env.retain(|e| !theirs.contains(e));
    }
    for k in ["Labels", "ExposedPorts", "Volumes", "Healthcheck"] {
        if let Some(all) = c.get_mut(k).and_then(Value::as_object_mut) {
            all.retain(|name, v| image[k].get(name) != Some(v));
        }
    }
    c.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_image_brings_its_own() {
        let old = json!({ "Entrypoint": ["/start"], "Cmd": ["serve"], "Env": ["PATH=/bin", "VERSION=1"], "User": "app", "Labels": { "v": "1", "who": "them" }, "Volumes": { "/data": {} } });
        let new = json!({ "Entrypoint": ["/start2"], "Cmd": ["serve", "--fast"], "Env": ["PATH=/bin:/new", "VERSION=2"], "User": "app2", "Labels": { "v": "2" } });
        let c = merge(&given(&merge(&json!({ "Env": ["MINE=1"], "Labels": { "a": "b" }, "Hostname": "h" }), &old), &old), &new);
        assert_eq!((&c["Entrypoint"], &c["Cmd"], &c["User"], &c["Hostname"]), (&json!(["/start2"]), &json!(["serve", "--fast"]), &json!("app2"), &json!("h")));
        assert_eq!((&c["Env"], &c["Labels"]), (&json!(["MINE=1", "PATH=/bin:/new", "VERSION=2"]), &json!({ "a": "b", "v": "2" })));
        // What was asked for stays, also when the image says something else now.
        let c = merge(&given(&merge(&json!({ "Cmd": ["mine"], "User": "me", "Env": ["VERSION=x"] }), &old), &old), &new);
        assert_eq!((&c["Entrypoint"], &c["Cmd"], &c["User"], &c["Env"]), (&json!(["/start2"]), &json!(["mine"]), &json!("me"), &json!(["VERSION=x", "PATH=/bin:/new"])));
        // An entrypoint of its own never gets the new image's arguments.
        assert_eq!(merge(&given(&merge(&json!({ "Entrypoint": ["sh"] }), &old), &old), &new)["Cmd"], Value::Null);
    }

    #[test]
    fn mends_after_a_crash() {
        let root = std::env::temp_dir().join(format!("cr8-mend-{}", std::process::id()));
        let before = || Some(Box::new(Before { image_id: "old".into(), layers: vec![], config: json!({}), host: json!({}), mounts: vec![], ports: vec![], running: true, at: 1, snapshots: vec![] }));
        // The folders there are, each with a file that says what it is; then what has to come out.
        let run = |there: &[(&str, &str)], had: bool| {
            let _ = std::fs::remove_dir_all(&root);
            for (dir, what) in there {
                std::fs::create_dir_all(root.join(dir)).unwrap();
                std::fs::write(root.join(dir).join("what"), what).unwrap();
            }
            let mut m = Meta { image_id: "new".into(), before: if had { before() } else { None }, ..Default::default() };
            mend(&root, &mut m).unwrap();
            assert!(!root.join("disk.new").exists() && !root.join("disk.gone").exists() && root.join("disk.old").exists() == m.before.is_some());
            (std::fs::read_to_string(root.join("disk/what")).unwrap(), m.image_id, m.before.is_some())
        };
        let is = |d: &str, i: &str, b| (d.to_owned(), i.to_owned(), b);
        // An update that was cut off: the settings are still the old ones.
        assert_eq!(run(&[("disk", "a"), ("disk.new", "b")], false), is("a", "new", false));
        assert_eq!(run(&[("disk.old", "a"), ("disk.new", "b")], false), is("a", "new", false));
        assert_eq!(run(&[("disk.old", "a"), ("disk", "b")], false), is("a", "new", false));
        // One that is done, then going back that was cut off.
        assert_eq!(run(&[("disk.old", "a"), ("disk", "b")], true), is("b", "new", true));
        assert_eq!(run(&[("disk.old", "a"), ("disk.new", "b")], true), is("b", "new", true));
        assert_eq!(run(&[("disk", "a"), ("disk.new", "b")], true), is("a", "old", false));
        // Forgetting the old one was cut off.
        assert_eq!(run(&[("disk", "b"), ("disk.gone", "a")], true), is("b", "new", false));
        std::fs::remove_dir_all(root).unwrap();
    }
}
