//! Shows how far a download, upload or build is, from the lines the engine sends.
use crate::Res;
use http_body_util::BodyExt;
use hyper::{Response, body::Incoming};
use serde_json::Value;
use std::io::{IsTerminal, Write};

/// Calls `each` with every JSON line of an answer.
pub async fn lines(res: Response<Incoming>, mut each: impl FnMut(Value) -> Res<()>) -> Res<()> {
    let (mut body, mut have) = (res.into_body(), Vec::new());
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else { continue };
        have.extend_from_slice(&data);
        while let Some(end) = have.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = have.drain(..=end).collect();
            if !line.trim_ascii().is_empty() {
                each(serde_json::from_slice(&line)?)?;
            }
        }
    }
    if have.trim_ascii().is_empty() { Ok(()) } else { each(serde_json::from_slice(&have)?) }
}

/// One line for each layer, rewritten in place. Where that is not possible, only what is finished.
pub struct Layers {
    live: bool,
    lines: Vec<(String, String)>,
}

impl Layers {
    pub fn new() -> Layers {
        Layers { live: std::io::stderr().is_terminal() && cfg!(unix), lines: vec![] }
    }
    pub fn set(&mut self, id: &str, text: &str) {
        let mut out = std::io::stderr().lock();
        let wide = super::terminal::size().map_or(80, |s| s.1 as usize).max(20);
        let cut = |s: String| s.chars().take(wide - 1).collect::<String>();
        let at = self.lines.iter().position(|l| l.0 == id);
        if at.is_some_and(|i| self.lines[i].1 == text) {
            return;
        }
        let _ = match at {
            Some(i) if self.live => {
                let up = self.lines.len() - i;
                write!(out, "\x1b[{up}A\r\x1b[2K{}\x1b[{up}B\r", cut(format!("{id} {text}")))
            }
            _ => writeln!(out, "{}", if self.live { cut(format!("{id} {text}")) } else { format!("{id} {text}") }),
        };
        match at {
            Some(i) => self.lines[i].1 = text.into(),
            None => self.lines.push((id.into(), text.into())),
        }
    }
    /// Every state on a line of its own, because something else writes to this terminal too.
    pub fn still(&mut self) {
        self.live = false;
    }
    /// Something that changes often, and is not worth a line of its own.
    pub fn passing(&mut self, id: &str, text: &str) {
        if self.live {
            self.set(id, text);
        }
    }
    /// A line from the engine about a download or upload.
    pub fn show(&mut self, v: &Value) {
        let (status, id) = (v["status"].as_str().unwrap_or(""), v["id"].as_str().unwrap_or(""));
        if status.is_empty() {
            return;
        }
        let (now, all) = (v["progressDetail"]["current"].as_u64().unwrap_or(0), v["progressDetail"]["total"].as_u64().unwrap_or(0));
        if id.is_empty() {
            self.lines.clear(); // what follows starts a new list
            eprintln!("{status}");
        } else if now == 0 && all == 0 {
            self.set(&format!("{id}:"), status);
        } else if self.live {
            let size = super::size(now as f64);
            self.set(&format!("{id}:"), &if all > 0 { format!("{status} {size} of {}", super::size(all as f64)) } else { format!("{status} {size}") });
        }
    }
}

/// The engine reports what goes wrong halfway as one more line.
pub fn problem(v: &Value) -> Res<()> {
    match v["error"].as_str().or(v["errorDetail"]["message"].as_str()) {
        Some(e) => Err(e.into()),
        None => Ok(()),
    }
}
