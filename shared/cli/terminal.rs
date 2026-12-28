//! This terminal: its size, handing every key on as it is typed, and signals. Different on Windows and everywhere else.
use crate::http::{enc, post};
use serde_json::Value;
use std::{io::{IsTerminal, Write}, process::exit};

/// Writes out at once. When nobody reads any more, as in `cr8 logs x | head`, there is nothing left to do.
pub fn show(stream: u8, data: &[u8]) {
    // Windows' console refuses anything that is not text.
    #[cfg(windows)]
    let lossy = String::from_utf8_lossy(data);
    #[cfg(windows)]
    let data = if std::str::from_utf8(data).is_err_and(|e| e.error_len().is_some()) && std::io::stdout().is_terminal() { lossy.as_bytes() } else { data };
    let done = if stream == 2 { std::io::stderr().write_all(data) } else { std::io::stdout().write_all(data).and_then(|()| std::io::stdout().flush()) };
    if done.is_err() {
        exit(141); // what a shell reports for a program whose output was closed
    }
}

pub fn say(text: &str) {
    show(1, format!("{text}\n").as_bytes());
}

pub fn check(tty: bool, stdin: bool) -> crate::Res<()> {
    if tty && stdin && !std::io::stdin().is_terminal() { Err("cannot use -t with -i: the input is not a terminal".into()) } else { Ok(()) }
}

/// Asks a yes or no question. Anything but yes is no.
pub fn ask(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).is_ok() && ["y", "yes"].contains(&answer.trim().to_lowercase().as_str())
}

async fn resize(path: &str, (h, w): (u16, u16)) {
    let _ = post(&format!("{path}?h={h}&w={w}"), Value::Null).await;
}

pub use system::*;

#[cfg(unix)]
mod system {
    use super::*;
    use tokio::signal::unix::{SignalKind, signal};

    /// Rows and columns of this terminal.
    pub fn size() -> Option<(u16, u16)> {
        // SAFETY: all zeros is a valid struct, and it is live.
        unsafe {
            let mut s: libc::winsize = std::mem::zeroed();
            [1, 0, 2].iter().any(|fd| libc::ioctl(*fd, libc::TIOCGWINSZ, &mut s) == 0 && s.ws_row > 0).then_some((s.ws_row, s.ws_col))
        }
    }

    pub async fn follow_size(path: String) {
        let Ok(mut changed) = signal(SignalKind::window_change()) else { return };
        loop {
            // Also at first, because it may have changed while the container was starting.
            if let Some(s) = size() {
                resize(&path, s).await;
            }
            if changed.recv().await.is_none() {
                return;
            }
        }
    }

    /// Ctrl+C and friends belong to the container, not to this program.
    pub async fn pass_signals(id: String) {
        let mut tasks = tokio::task::JoinSet::new();
        for (name, kind) in [("INT", SignalKind::interrupt()), ("TERM", SignalKind::terminate()), ("HUP", SignalKind::hangup()), ("QUIT", SignalKind::quit()), ("USR1", SignalKind::user_defined1()), ("USR2", SignalKind::user_defined2())] {
            let (path, Ok(mut s)) = (format!("/containers/{}/kill?signal={name}", enc(&id)), signal(kind)) else { continue };
            tasks.spawn(async move {
                while s.recv().await.is_some() {
                    let _ = post(&path, Value::Null).await;
                }
            });
        }
        tasks.join_all().await;
    }

    /// Ctrl+C, or being asked to end.
    pub async fn interrupted() {
        let Ok(mut end) = signal(SignalKind::terminate()) else { return std::future::pending().await };
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = end.recv() => {} }
    }

    /// Hands every key to the container as it is typed, until this is dropped.
    pub struct Terminal(Option<libc::termios>);

    impl Terminal {
        pub fn raw(wanted: bool) -> Terminal {
            if !wanted {
                return Terminal(None);
            }
            // SAFETY: all zeros is a valid struct; the calls only fill in and read live ones.
            unsafe {
                let mut old: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(0, &mut old) != 0 {
                    return Terminal(None);
                }
                let mut raw = old;
                libc::cfmakeraw(&mut raw);
                libc::tcsetattr(0, libc::TCSANOW, &raw);
                Terminal(Some(old))
            }
        }
        /// Only stops showing what is typed, for passwords.
        pub fn silent() -> Terminal {
            // SAFETY: as above.
            unsafe {
                let mut old: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(0, &mut old) != 0 {
                    return Terminal(None);
                }
                let mut quiet = old;
                quiet.c_lflag &= !libc::ECHO;
                libc::tcsetattr(0, libc::TCSANOW, &quiet);
                Terminal(Some(old))
            }
        }
    }

    impl Drop for Terminal {
        fn drop(&mut self) {
            if let Some(old) = &self.0 {
                // SAFETY: the struct is live.
                unsafe { libc::tcsetattr(0, libc::TCSADRAIN, old) };
            }
        }
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use windows_sys::Win32::System::Console::*;

    /// Rows and columns of this terminal.
    pub fn size() -> Option<(u16, u16)> {
        // SAFETY: all zeros is a valid struct, and it is live.
        unsafe {
            let mut i: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            let ok = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].iter().any(|h| GetConsoleScreenBufferInfo(GetStdHandle(*h), &mut i) != 0);
            ok.then_some(((i.srWindow.Bottom - i.srWindow.Top + 1).max(1) as u16, (i.srWindow.Right - i.srWindow.Left + 1).max(1) as u16))
        }
    }

    /// Windows does not tell when the size changes in a way that fits here, so it is looked at now and then.
    pub async fn follow_size(path: String) {
        let mut old = size();
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let new = size();
            if new != old
                && let Some(s) = new
            {
                resize(&path, s).await;
            }
            old = new;
        }
    }

    /// Ctrl+C belongs to the container, not to this program.
    pub async fn pass_signals(id: String) {
        while tokio::signal::ctrl_c().await.is_ok() {
            let _ = post(&format!("/containers/{}/kill?signal=INT", enc(&id)), Value::Null).await;
        }
    }

    pub async fn interrupted() {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Hands every key to the container as it is typed, until this is dropped.
    pub struct Terminal(Vec<(u32, u32)>);

    impl Terminal {
        fn change(list: &[(u32, u32, u32)]) -> Terminal {
            let mut old = vec![];
            for (which, off, on) in list {
                let mut mode = 0;
                // SAFETY: the calls only look at a standard handle and fill in a live number.
                unsafe {
                    if GetConsoleMode(GetStdHandle(*which), &mut mode) != 0 {
                        old.push((*which, mode));
                        SetConsoleMode(GetStdHandle(*which), mode & !off | on);
                    }
                }
            }
            Terminal(old)
        }
        pub fn raw(wanted: bool) -> Terminal {
            let keys = (STD_INPUT_HANDLE, ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT, ENABLE_VIRTUAL_TERMINAL_INPUT);
            let out = (STD_OUTPUT_HANDLE, 0, ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            if wanted { Self::change(&[keys, out]) } else { Terminal(vec![]) }
        }
        /// Only stops showing what is typed, for passwords.
        pub fn silent() -> Terminal {
            Self::change(&[(STD_INPUT_HANDLE, ENABLE_ECHO_INPUT, 0)])
        }
    }

    impl Drop for Terminal {
        fn drop(&mut self) {
            for (which, mode) in &self.0 {
                // SAFETY: sets back what was there.
                unsafe { SetConsoleMode(GetStdHandle(*which), *mode) };
            }
        }
    }
}
