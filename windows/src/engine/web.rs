//! HTTPS through Windows' own HTTP stack.
use crate::Res;
use std::{
    ffi::c_void,
    io::{self, Read},
    ptr::{null, null_mut},
    sync::{Arc, OnceLock},
};
use windows_sys::Win32::Networking::WinHttp::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct Handle(*mut c_void);
// SAFETY: WinHTTP handles may be used from any thread; each one is only used by its owner.
unsafe impl Send for Handle {}
// SAFETY: as above; the only shared one is the session, which is made for that.
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from WinHTTP and is closed once.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}
fn handle(h: *mut c_void) -> io::Result<Handle> {
    if h.is_null() { Err(net_error()) } else { Ok(Handle(h)) }
}

fn net_error() -> io::Error {
    let e = io::Error::last_os_error();
    let text = match e.raw_os_error().unwrap_or(0) as u32 {
        ERROR_WINHTTP_NAME_NOT_RESOLVED => "the server name was not found; is this computer online?",
        ERROR_WINHTTP_CANNOT_CONNECT => "could not connect to the server",
        ERROR_WINHTTP_TIMEOUT => "the server took too long to answer",
        ERROR_WINHTTP_CONNECTION_ERROR => "the connection was interrupted",
        ERROR_WINHTTP_SECURE_FAILURE => "the secure connection failed (a bad certificate, or a damaged transfer)",
        _ => return e,
    };
    io::Error::other(text)
}

/// Open connections, shared by everything that belongs to one download. Windows keeps them in the session.
#[derive(Clone, Default)]
pub struct Line(Arc<OnceLock<Handle>>);

pub struct Answer {
    request: Handle,
    _keep: (Handle, Line),
    pub status: u32,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<String> {
        let (mut buf, name) = (vec![0u16; 16384], wide(name));
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: buffer and length match; the name is NUL-terminated.
        let ok = unsafe { WinHttpQueryHeaders(self.request.0, WINHTTP_QUERY_CUSTOM, name.as_ptr(), buf.as_mut_ptr().cast(), &mut bytes, null_mut()) };
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..bytes as usize / 2]))
    }
}

impl Read for Answer {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        // SAFETY: the buffer is valid for the length we pass.
        match unsafe { WinHttpReadData(self.request.0, buf.as_mut_ptr().cast(), buf.len().min(1 << 20) as u32, &mut n) } {
            0 => Err(net_error()),
            _ => Ok(n as usize),
        }
    }
}

/// One GET without following redirects. `head` holds complete header lines.
pub fn get(line: &Line, secure: bool, host: &str, port: u16, path: &str, head: &str) -> Res<Answer> {
    let agent = wide(concat!("BetterDocker/", env!("CARGO_PKG_VERSION")));
    // SAFETY: every string is NUL-terminated and outlives its call; option values are valid u32s.
    unsafe {
        if line.0.get().is_none() {
            let session = handle(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
            WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
            let _ = line.0.set(session); // another thread may have been faster, and its session does as well
        }
        let session = line.0.get().unwrap();
        let connection = handle(WinHttpConnect(session.0, wide(host).as_ptr(), port, 0))?;
        let request = handle(WinHttpOpenRequest(connection.0, wide("GET").as_ptr(), wide(path).as_ptr(), null(), null(), null(), if secure { WINHTTP_FLAG_SECURE } else { 0 }))?;
        let no_redirect = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, (&raw const no_redirect).cast(), 4);
        if WinHttpSendRequest(request.0, wide(head).as_ptr(), u32::MAX, null(), 0, 0, 0) == 0 || WinHttpReceiveResponse(request.0, null_mut()) == 0 {
            return Err(format!("{host}: {}", net_error()).into());
        }
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), (&raw mut status).cast(), &mut len, null_mut());
        Ok(Answer { request, _keep: (connection, line.clone()), status })
    }
}
