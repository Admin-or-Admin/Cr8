//! What the engines of Linux and Windows have in common, asked the way docker and the window ask. The containers are fake, see `fake.rs`.
use super::*;
use crate::http::{full, request, send};
use http_body_util::BodyExt;

struct Sample {
    engine: Arc<Native>,
    root: PathBuf,
}

impl Drop for Sample {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Sample {
    /// An engine with one image, app:1.
    fn new(name: &str) -> Sample {
        let root = std::env::temp_dir().join(format!("cr8-engine-{name}-{}", std::process::id()));
        for d in ["layers", "containers", "volumes", "downloads"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let image = json!({ "id": "sha256:abcdef", "config": { "config": { "Cmd": ["wait"], "Env": ["A=1"] } }, "layers": [], "size": 5, "tags": ["app:1"], "digests": [] });
        let engine = Arc::new(Native {
            temp: root.join("downloads"), containers: Default::default(), images: Mutex::new(vec![serde_json::from_value(image).unwrap()]), execs: Default::default(), past: Default::default(), events: broadcast::channel(256).0, pulling: Default::default(), closing: AtomicBool::new(false),
            #[cfg(target_os = "linux")]
            nets: net::Nets::none(),
            #[cfg(target_os = "linux")]
            devices: devices::Devices::open(&root),
            #[cfg(target_os = "linux")]
            cache: build::Cache::open(&root),
            #[cfg(target_os = "linux")]
            arriving: Default::default(),
            #[cfg(target_os = "linux")]
            arrived: Default::default(),
            #[cfg(target_os = "linux")]
            snapping: Default::default(),
            root: root.clone(),
        });
        Sample { engine, root }
    }

    /// The status and the answer, as text if it is not JSON.
    async fn ask(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let (here, there) = tokio::io::duplex(1 << 16);
        let n = self.engine.clone();
        tokio::spawn(crate::service::serve_connection(there, move |r| n.clone().handle(r)));
        let res = send(here, request(method.parse().unwrap(), path, full(body.to_string())).unwrap()).await.unwrap();
        let status = res.status().as_u16();
        let b = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&b).unwrap_or_else(|_| String::from_utf8_lossy(&b).into()))
    }

    async fn create(&self, name: &str, command: &[&str], mut host: Value) -> (u16, Value) {
        // Without a network of its own, which is not what these tests are about.
        host["NetworkMode"] = json!(if cfg!(windows) { "none" } else { "host" });
        self.ask("POST", &format!("/containers/create?name={name}"), json!({ "Image": "app:1", "Cmd": command, "HostConfig": host })).await
    }

    async fn start(&self, name: &str) -> (u16, Value) {
        self.ask("POST", &format!("/containers/{name}/start"), Value::Null).await
    }

    async fn state(&self, name: &str) -> Value {
        self.ask("GET", &format!("/containers/{name}/json"), Value::Null).await.1
    }

    async fn ended(&self, name: &str) -> i64 {
        self.ask("POST", &format!("/containers/{name}/wait"), Value::Null).await.1["StatusCode"].as_i64().unwrap()
    }
}

#[test]
fn a_container_from_start_to_end() {
    crate::runtime().block_on(async {
        let s = Sample::new("life");
        assert_eq!(s.create("one", &["say", "hello"], json!({})).await.0, 201);
        assert_eq!(s.state("one").await["State"]["Status"], "created");
        assert_eq!(s.start("one").await.0, 204);
        assert_eq!(s.ended("one").await, 0);
        assert!(s.ask("GET", "/containers/one/logs?stdout=1", Value::Null).await.1.as_str().unwrap().ends_with("hello\n"));
        s.create("two", &["exit", "3"], json!({})).await;
        s.start("two").await;
        assert_eq!(s.ended("two").await, 3);
        let two = s.state("two").await;
        assert_eq!((&two["State"]["Status"], &two["State"]["ExitCode"]), (&json!("exited"), &json!(3)));
        assert_eq!(s.ask("GET", "/containers/json", Value::Null).await.1, json!([]));
        assert_eq!(s.ask("GET", "/containers/json?all=1", Value::Null).await.1.as_array().unwrap().len(), 2);
        assert_eq!(s.ask("DELETE", "/containers/one", Value::Null).await.0, 204);
        assert_eq!(s.ask("GET", "/containers/one/json", Value::Null).await.0, 404);
    });
}

#[test]
fn stopping() {
    crate::runtime().block_on(async {
        let s = Sample::new("stop");
        let always = json!({ "RestartPolicy": { "Name": "always" } });
        s.create("polite", &["wait"], always).await;
        s.create("stubborn", &["stubborn"], json!({})).await;
        for name in ["polite", "stubborn"] {
            s.start(name).await;
            assert_eq!(s.state(name).await["State"]["Running"], true);
            assert_eq!(s.start(name).await.0, 304, "it runs already");
            assert_eq!(s.ask("DELETE", &format!("/containers/{name}"), Value::Null).await.0, 409, "only when it is forced");
            assert_eq!(s.ask("POST", &format!("/containers/{name}/stop?t={}", (name == "polite") as u8), Value::Null).await.0, 204);
        }
        // Stopped on purpose, so its restart policy leaves it alone.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!((&s.state("polite").await["State"]["ExitCode"], &s.state("polite").await["State"]["Running"]), (&json!(0), &json!(false)));
        assert_eq!(s.state("stubborn").await["State"]["ExitCode"], 137);
    });
}

#[test]
fn restart_policies() {
    crate::runtime().block_on(async {
        let s = Sample::new("restart");
        s.create("fails", &["exit", "1"], json!({ "RestartPolicy": { "Name": "on-failure", "MaximumRetryCount": 1 } })).await;
        s.create("works", &["exit", "0"], json!({ "RestartPolicy": { "Name": "on-failure" } })).await;
        s.create("gone", &["exit", "0"], json!({ "AutoRemove": true })).await;
        for name in ["fails", "works", "gone"] {
            s.start(name).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!((&s.state("fails").await["RestartCount"], &s.state("works").await["RestartCount"]), (&json!(1), &json!(0)));
        assert_eq!(s.ask("GET", "/containers/gone/json", Value::Null).await.0, 404);
    });
}

#[test]
fn mistakes() {
    crate::runtime().block_on(async {
        let s = Sample::new("mistakes");
        assert_eq!(s.create("a1", &["wait"], json!({})).await.0, 201);
        assert_eq!(s.create("a1", &["wait"], json!({})).await.0, 409);
        assert_eq!(s.create("a%2Fb", &["wait"], json!({})).await.0, 400);
        assert_eq!(s.ask("POST", "/containers/create", json!({ "Image": "other" })).await.0, 404);
        assert_eq!(s.ask("GET", "/containers/nope/json", Value::Null).await.0, 404);
        s.create("bad", &["broken"], json!({})).await;
        assert!(s.start("bad").await.0 >= 400);
        let bad = s.state("bad").await;
        assert_eq!((&bad["State"]["Running"], &bad["State"]["ExitCode"]), (&json!(false), &json!(127)));
        assert!(bad["State"]["Error"].as_str().unwrap().contains("no such file"));
    });
}

#[test]
fn wanted_things() {
    let ports = |bindings: Value| wanted_ports(&Value::Null, &json!({ "PortBindings": bindings }));
    assert_eq!(ports(json!({ "80/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "8080" }] })).ok().unwrap(), [("tcp".to_owned(), "127.0.0.1".to_owned(), 8080, 80)]);
    for wrong in [json!({ "80/x": [] }), json!({ "80/tcp": [{ "HostPort": "x" }] }), json!({ "80/tcp": [{ "HostIp": "here" }] })] {
        assert!(ports(wrong.clone()).is_err(), "{wrong}");
    }
    let (inside, whole) = if cfg!(windows) { (r"C:\d", "data:C:/d:ro") } else { ("/d", "data:/d:ro") };
    let m = wanted_mounts(&json!({ "Volumes": { inside: {} } }), &json!({ "Binds": [whole] })).ok().unwrap();
    assert_eq!((m.len(), m[0].source.as_deref(), m[0].target.as_str(), m[0].read_only), (1, Some("data"), inside, true));
    assert!(wanted_mounts(&Value::Null, &json!({ "Binds": ["data:not/whole"] })).is_err());
}
