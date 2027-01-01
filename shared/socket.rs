//! The Unix socket the service listens on. Linux and macOS use this; Windows has pipes instead.
use crate::Res;
use tokio::net::{UnixListener, UnixStream};

pub async fn dial(path: &str) -> std::io::Result<UnixStream> {
    UnixStream::connect(path).await
}

pub struct Listener(UnixListener);

/// A socket that only its owner can open, from its first moment on.
#[cfg(target_os = "linux")]
fn private(path: &str) -> std::io::Result<UnixListener> {
    use std::os::fd::AsRawFd;
    let socket = tokio::net::UnixSocket::new_stream()?;
    // The file gets the rights that the socket has before it. Unlike umask, this does not touch what other threads create meanwhile.
    // SAFETY: plain call on a descriptor we own.
    if unsafe { libc::fchmod(socket.as_raw_fd(), 0o600) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    socket.bind(path)?;
    socket.listen(1024)
}

#[cfg(not(target_os = "linux"))]
fn private(path: &str) -> std::io::Result<UnixListener> {
    // SAFETY: umask only changes this process's default file mode; no other thread creates files yet.
    let old = unsafe { libc::umask(0o177) };
    let listener = UnixListener::bind(path);
    unsafe { libc::umask(old) };
    listener
}

impl Listener {
    pub fn bind(path: &str, owner: &str) -> Res<Self> {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err("Cr8 is already running".into());
        }
        let _ = std::fs::remove_file(path);
        let listener = private(path)?;
        std::os::unix::fs::chown(path, Some(owner.parse()?), None)?;
        Ok(Listener(listener))
    }

    pub async fn accept(&mut self) -> std::io::Result<UnixStream> {
        Ok(self.0.accept().await?.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_for_its_owner() {
        use std::os::unix::fs::MetadataExt;
        if !crate::app::alone() {
            return;
        }
        let path = std::env::temp_dir().join(format!("cr8-private-{}.sock", std::process::id()));
        crate::runtime().block_on(async {
            // SAFETY: plain call.
            let me = unsafe { libc::getuid() }.to_string();
            let mut l = Listener::bind(path.to_str().unwrap(), &me).unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
            let (there, here) = tokio::join!(dial(path.to_str().unwrap()), l.accept());
            assert!(there.is_ok() && here.is_ok());
        });
        std::fs::remove_file(path).unwrap();
    }
}
