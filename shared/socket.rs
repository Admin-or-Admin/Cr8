//! The Unix socket the service listens on. Linux and macOS use this; Windows has pipes instead.
use crate::Res;
use tokio::net::{UnixListener, UnixStream};

pub async fn dial(path: &str) -> std::io::Result<UnixStream> {
    UnixStream::connect(path).await
}

pub struct Listener(UnixListener);

impl Listener {
    pub fn bind(path: &str, owner: &str) -> Res<Self> {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err("BetterDocker is already running".into());
        }
        let _ = std::fs::remove_file(path);
        // SAFETY: umask only changes this process's default file mode; no other thread creates files yet.
        let old = unsafe { libc::umask(0o177) };
        let listener = UnixListener::bind(path);
        unsafe { libc::umask(old) };
        let listener = listener?;
        std::os::unix::fs::chown(path, Some(owner.parse()?), None)?;
        Ok(Listener(listener))
    }

    pub async fn accept(&mut self) -> std::io::Result<UnixStream> {
        Ok(self.0.accept().await?.0)
    }
}
