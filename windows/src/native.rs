//! The engine this Windows can run: its own containers, or on Windows Home the Linux engine in a small machine.
use crate::{Res, http::Body, machine::{self, Machine}, platform, service, windows_engine};
use hyper::{Method, Request, Response, body::Incoming};
use std::{path::PathBuf, sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst}}, time::{Duration, Instant}};

pub enum Native {
    Windows(Arc<windows_engine::Native>),
    Linux(Arc<Machine>),
}

impl Native {
    pub fn open(root: PathBuf, temp: Option<PathBuf>) -> Res<Arc<Self>> {
        settled()?;
        Ok(Arc::new(if platform::is_home() { Native::Linux(Machine::start(&root)?) } else { Native::Windows(windows_engine::Native::open(root, temp)?) }))
    }

    pub async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        match &*self {
            Native::Windows(n) => n.clone().handle(req).await,
            Native::Linux(m) => m.handle(req).await,
        }
    }

    pub async fn close(&self) {
        match self {
            Native::Windows(n) => n.close().await,
            Native::Linux(m) => m.stop().await,
        }
    }
}

/// Set from the moment the storage has moved until this program ends and starts again. The old place must not be opened any more.
pub static MOVED: AtomicBool = AtomicBool::new(false);

fn settled() -> Res<()> {
    if MOVED.load(SeqCst) { Err("Cr8 is starting again with its new settings. Try again in a moment".into()) } else { Ok(()) }
}

/// How many programs are connected, and whether one was since the last look.
static VISITORS: AtomicUsize = AtomicUsize::new(0);
static VISITS: AtomicBool = AtomicBool::new(false);

/// A program that is connected to us keeps the machine awake.
pub async fn visit(talk: impl Future<Output = ()>) {
    VISITORS.fetch_add(1, SeqCst);
    VISITS.store(true, SeqCst);
    talk.await;
    VISITORS.fetch_sub(1, SeqCst);
}

/// The machine that runs now, started if needed.
pub async fn machine(e: &service::Engine) -> Res<Arc<Machine>> {
    let mut slot = e.state.lock().await;
    if let Some(Native::Linux(m)) = slot.as_deref() {
        if m.running() {
            return Ok(m.clone());
        }
        *slot = None; // it ended by itself
    }
    settled()?;
    let m = Machine::start(&e.cfg.data_root)?;
    *slot = Some(Arc::new(Native::Linux(m.clone())));
    Ok(m)
}

/// Stops the machine while nobody needs it: no container runs, and no program is connected for a minute.
pub async fn doze(e: Arc<service::Engine>) {
    let (mut idle, mut shrunk) = (Instant::now(), 0);
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut slot = e.state.lock().await; // whoever comes meanwhile waits, and then starts it again
        let Some(Native::Linux(m)) = slot.as_deref() else {
            idle = Instant::now();
            continue;
        };
        if VISITS.swap(false, SeqCst) || VISITORS.load(SeqCst) > 0 || m.call(Method::GET, "/containers/json").await.map_or(true, |l| l != serde_json::json!([])) {
            idle = Instant::now();
        } else if idle.elapsed() >= Duration::from_secs(60) {
            m.stop().await;
            *slot = None;
            // Only when it grew since the last time. Whoever comes meanwhile waits for the slot, and that ends it.
            let root = e.cfg.data_root.clone();
            if machine::disk_size(&root) > shrunk + (64 << 20) {
                let r = tokio::task::spawn_blocking(move || (machine::shrink(&root, || VISITORS.load(SeqCst) > 0), machine::disk_size(&root))).await;
                match r {
                    Ok((Ok(()), size)) if VISITORS.load(SeqCst) == 0 => shrunk = size,
                    Ok((Err(e), _)) => eprintln!("the disk could not be made smaller: {e}"),
                    _ => {} // interrupted, so the next time tries again
                }
            }
        }
    }
}
