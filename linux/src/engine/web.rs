//! HTTPS through libcurl, which nearly every Linux has, with the proxies and certificates this computer is set up for.
//! It runs in small helper processes: they keep their connections open for as long as one download or upload takes,
//! and the memory it needs is gone with them.
use crate::Res;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_long, c_void},
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
};

/// Open connections, shared by everything that belongs to one download or upload.
#[derive(Clone, Default)]
pub struct Line(Arc<Mutex<Vec<Helper>>>);

struct Helper {
    process: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = (self.process.kill(), self.process.wait());
    }
}

impl Helper {
    fn new() -> io::Result<Helper> {
        let me = if cfg!(test) { concat!(env!("CARGO_MANIFEST_DIR"), "/target/debug/cr8") } else { "/proc/self/exe" };
        let mut process = Command::new(me).arg("__fetch").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        Ok(Helper { input: process.stdin.take().unwrap(), output: BufReader::with_capacity(1 << 17, process.stdout.take().unwrap()), process })
    }

    /// What comes next: a header line, a piece of the body, or the end with an error text.
    fn next(&mut self) -> io::Result<(u8, usize)> {
        let mut head = [0; 5];
        self.output.read_exact(&mut head).map_err(|_| io::Error::other("the connection was interrupted"))?;
        Ok((head[0], u32::from_le_bytes(head[1..].try_into().unwrap()) as usize))
    }

    fn text(&mut self, len: usize) -> io::Result<String> {
        let mut raw = vec![0; len.min(1 << 20)];
        self.output.read_exact(&mut raw)?;
        Ok(String::from_utf8_lossy(&raw).trim_end().to_owned())
    }
}

pub struct Answer {
    helper: Option<Helper>,
    line: Line,
    head: Vec<(String, String)>,
    pub status: u32,
    /// What is left of the current piece.
    left: usize,
    over: bool,
}

impl Drop for Answer {
    fn drop(&mut self) {
        // A short rest, like the text of an error page, is read so that the connection can be used again.
        let mut rest = [0; 4096];
        for _ in 0..16 {
            match self.read(&mut rest) {
                Ok(n) if n > 0 => {}
                _ => break,
            }
        }
        if self.over
            && let Some(h) = self.helper.take()
        {
            self.line.0.lock().unwrap().push(h);
        }
    }
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<String> {
        self.head.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
    }

    /// Reads up to the end of the real headers, past any "100 Continue".
    fn read_head(&mut self) -> io::Result<()> {
        loop {
            let h = self.helper.as_mut().unwrap();
            let (kind, len) = h.next()?;
            let line = h.text(len)?;
            if kind != b'h' {
                self.over = true;
                return Err(io::Error::other(if line.is_empty() { "the server sent no answer".into() } else { line }));
            }
            if let Some(rest) = line.strip_prefix("HTTP/") {
                self.status = rest.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                self.head.clear();
            } else if let Some((k, v)) = line.split_once(':') {
                self.head.push((k.into(), v.trim().into()));
            } else if line.is_empty() && self.status >= 200 {
                return Ok(());
            }
        }
    }
}

impl Read for Answer {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(h) = self.helper.as_mut().filter(|_| !self.over) else { return Ok(0) };
        while self.left == 0 {
            match h.next()? {
                (b'b', len) => self.left = len,
                (b'h', len) => drop(h.text(len)?), // what may follow a body, which nobody needs
                (_, len) => {
                    self.over = true;
                    let problem = h.text(len)?;
                    return if problem.is_empty() { Ok(0) } else { Err(io::Error::other(problem)) };
                }
            }
        }
        let want = buf.len().min(self.left);
        let n = h.output.read(&mut buf[..want])?;
        if n == 0 && want > 0 {
            return Err(io::Error::other("the connection was interrupted"));
        }
        self.left -= n;
        Ok(n)
    }
}

/// One GET without following redirects. `head` holds complete header lines.
pub fn get(line: &Line, secure: bool, host: &str, port: u16, path: &str, head: &str) -> Res<Answer> {
    send(line, "GET", secure, host, port, path, head, None)
}

#[allow(clippy::too_many_arguments)]
pub fn send(line: &Line, method: &str, secure: bool, host: &str, port: u16, path: &str, head: &str, body: Option<&Path>) -> Res<Answer> {
    let url = format!("{}://{host}:{port}{path}", if secure { "https" } else { "http" });
    let mut headers: Vec<&str> = head.lines().filter(|l| !l.is_empty()).collect();
    if [&url].into_iter().map(String::as_str).chain(headers.iter().copied()).any(|v| v.contains(|c: char| c.is_control())) {
        return Err("the address or a header contains control characters".into());
    }
    if body.is_none() && method != "GET" && method != "HEAD" {
        headers.push("Content-Length: 0");
    }
    // Through the input and not as arguments, because every user can see those, and passwords are in here.
    crate::guest::network_ready();
    let known = if crate::guest::is_guest() && host.parse::<std::net::IpAddr>().is_err() { super::net::look_up(host) } else { vec![] };
    let known = if known.is_empty() { String::new() } else { format!("{host}:{port}:{}", known.iter().map(ToString::to_string).collect::<Vec<_>>().join(",")) };
    let wish = serde_json::to_string(&(method, url, headers, body, known))?;
    let idle = line.0.lock().unwrap().pop();
    let mut helper = match idle {
        Some(h) => h,
        None => Helper::new()?,
    };
    helper.input.write_all(format!("{wish}\n").as_bytes())?;
    let mut answer = Answer { helper: Some(helper), line: line.clone(), head: vec![], status: 0, left: 0, over: false };
    answer.read_head().map_err(|e| format!("{host}: {e}"))?;
    Ok(answer)
}

// ---- The helper process ----

type Curl = *mut c_void;

/// The few functions we need, found while running, so `cr8` itself starts without this library.
struct Library {
    init: unsafe extern "C" fn() -> Curl,
    set: unsafe extern "C" fn(Curl, c_int, ...) -> c_int,
    perform: unsafe extern "C" fn(Curl) -> c_int,
    reset: unsafe extern "C" fn(Curl),
    explain: unsafe extern "C" fn(c_int) -> *const c_char,
    append: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
}

impl Library {
    fn open() -> Option<Library> {
        // SAFETY: every name is NUL-terminated, a missing one ends this, and the types are those of curl.h,
        // which has kept them unchanged for all of libcurl.so.4.
        unsafe {
            let lib = libc::dlopen(c"libcurl.so.4".as_ptr(), libc::RTLD_NOW);
            let find = |name: &CStr| Some(libc::dlsym(if lib.is_null() { return None } else { lib }, name.as_ptr())).filter(|p| !p.is_null());
            use std::mem::transmute as to;
            Some(Library {
                init: to::<Curl, unsafe extern "C" fn() -> Curl>(find(c"curl_easy_init")?),
                set: to::<Curl, unsafe extern "C" fn(Curl, c_int, ...) -> c_int>(find(c"curl_easy_setopt")?),
                perform: to::<Curl, unsafe extern "C" fn(Curl) -> c_int>(find(c"curl_easy_perform")?),
                reset: to::<Curl, unsafe extern "C" fn(Curl)>(find(c"curl_easy_reset")?),
                explain: to::<Curl, unsafe extern "C" fn(c_int) -> *const c_char>(find(c"curl_easy_strerror")?),
                append: to::<Curl, unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void>(find(c"curl_slist_append")?),
                free: to::<Curl, unsafe extern "C" fn(*mut c_void)>(find(c"curl_slist_free_all")?),
            })
        }
    }
}

fn frame(kind: u8, data: &[u8]) -> io::Result<()> {
    // Past Rust's stdout, which would search the data for line ends and hand it over in several pieces.
    // SAFETY: standard output stays open, because this never closes it.
    let mut out = std::mem::ManuallyDrop::new(unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(1) });
    let [a, b, c, d] = (data.len() as u32).to_le_bytes();
    let head = [kind, a, b, c, d];
    let n = match out.write_vectored(&[io::IoSlice::new(&head), io::IoSlice::new(data)]) {
        Err(e) if e.kind() == io::ErrorKind::Interrupted => 0,
        n => n?,
    };
    out.write_all(&head[n.min(5)..])?;
    out.write_all(&data[n.saturating_sub(5)..])
}

/// Called by libcurl for every header line and piece of the body. Taking less than offered ends the transfer.
unsafe extern "C" fn pass_on(data: *const u8, size: usize, count: usize, kind: *mut c_void) -> usize {
    // SAFETY: libcurl passes that many readable bytes.
    let data = unsafe { std::slice::from_raw_parts(data, size * count) };
    if data.is_empty() || frame(kind as usize as u8, data).is_ok() { data.len() } else { 0 }
}

/// `cr8 __fetch`: answers one request after the other until its input closes.
pub fn fetch_main() -> u8 {
    let lib = Library::open();
    // SAFETY: plain call.
    let curl = lib.as_ref().map(|l| unsafe { (l.init)() });
    for wish in io::stdin().lock().lines().map_while(Result::ok) {
        let problem = match (&lib, curl) {
            (Some(l), Some(c)) if !c.is_null() => fetch(l, c, &wish).err().map(|e| e.to_string()).unwrap_or_default(),
            _ => "downloading needs libcurl. Install your system's curl package".into(),
        };
        if frame(b'e', problem.as_bytes()).is_err() {
            return 1;
        }
    }
    0
}

fn fetch(l: &Library, c: Curl, wish: &str) -> Res<()> {
    let (method, url, headers, file, known): (String, String, Vec<String>, Option<String>, String) = serde_json::from_str(wish)?;
    let text = |s: &str| CString::new(s);
    let (url, method_c, known, agent) = (text(&url)?, text(&method)?, text(&known)?, concat!("Cr8/", env!("CARGO_PKG_VERSION"), "\0"));
    let bundle = ["CURL_CA_BUNDLE", "SSL_CERT_FILE"].iter().find_map(|k| std::env::var(k).ok()).filter(|b| !b.is_empty()).map(|b| text(&b)).transpose()?;
    let headers = headers.iter().map(|h| text(h)).collect::<Result<Vec<_>, _>>()?;
    let mut why = [0 as c_char; 256]; // the size libcurl asks for
    // SAFETY: strings are NUL-terminated and live until `perform` returned; numbers are passed as C's long,
    // sizes as a 64-bit number, as each option wants. The numbers are those of curl.h.
    unsafe {
        (l.reset)(c); // forgets the settings and keeps the connections
        let number = |option: c_int, n: c_long| (l.set)(c, option, n);
        let list = headers.iter().fold(null_mut(), |list, h| (l.append)(list, h.as_ptr()));
        let addresses = if known.is_empty() { null_mut() } else { (l.append)(null_mut(), known.as_ptr()) };
        if !addresses.is_null() {
            (l.set)(c, 10203, addresses); // RESOLVE
        }
        number(99, 1); // NOSIGNAL
        number(78, 15); // CONNECTTIMEOUT
        number(19, 1); // LOW_SPEED_LIMIT
        number(20, 60); // LOW_SPEED_TIME
        number(181, if url.to_bytes().starts_with(b"https") { 2 } else { 1 }); // PROTOCOLS
        number(213, 1); // TCP_KEEPALIVE
        number(234, 1); // PATH_AS_IS
        number(265, 1); // SUPPRESS_CONNECT_HEADERS
        number(98, 128 << 10); // BUFFERSIZE
        (l.set)(c, 10002, url.as_ptr()); // URL
        (l.set)(c, 10018, agent.as_ptr()); // USERAGENT
        (l.set)(c, 10023, list); // HTTPHEADER
        (l.set)(c, 10010, why.as_mut_ptr()); // ERRORBUFFER
        if let Some(b) = &bundle {
            (l.set)(c, 10065, b.as_ptr()); // CAINFO
        }
        for (function, data, kind) in [(20011, 10001, b'b'), (20079, 10029, b'h')] {
            (l.set)(c, function, pass_on as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize);
            (l.set)(c, data, kind as usize as *mut c_void);
        }
        if method == "HEAD" {
            number(44, 1); // NOBODY
        } else if method != "GET" {
            (l.set)(c, 10036, method_c.as_ptr()); // CUSTOMREQUEST
        }
        let mut upload = null_mut();
        if let Some(path) = &file {
            upload = libc::fopen(text(path)?.as_ptr(), c"rb".as_ptr());
            if upload.is_null() {
                (l.free)(list);
                (l.free)(addresses);
                return Err(format!("{path}: {}", io::Error::last_os_error()).into());
            }
            number(46, 1); // UPLOAD
            (l.set)(c, 10009, upload); // READDATA, read with the C library's own fread
            (l.set)(c, 30115, std::fs::metadata(path)?.len() as i64); // INFILESIZE_LARGE
        }
        let code = (l.perform)(c);
        (l.set)(c, 10010, null::<c_char>());
        (l.free)(list);
        (l.free)(addresses);
        if !upload.is_null() {
            libc::fclose(upload);
        }
        if code == 0 {
            return Ok(());
        }
        let text = CStr::from_ptr(if why[0] == 0 { (l.explain)(code) } else { why.as_ptr() });
        Err(text.to_string_lossy().into_owned().into())
    }
}
