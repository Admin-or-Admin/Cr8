//! Container output on disk: small binary records that any number of readers can follow.
//! Record: time in ns (8 bytes), stream (1), length (4), data. A record never holds more than one line.
use crate::Res;
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use tokio::sync::watch;

const LIMIT: u64 = 10 << 20;

pub struct Log {
    path: PathBuf,
    /// The open file, its size, and how often it was replaced.
    file: Mutex<Option<(File, u64)>>,
    pub changed: watch::Sender<u64>,
}

pub struct Record {
    pub time: i64,
    pub stream: u8,
    pub data: Vec<u8>,
}

impl Log {
    pub fn new(dir: &Path) -> Log {
        Log { path: dir.join("output.log"), file: Mutex::new(None), changed: watch::Sender::new(0) }
    }

    fn older(&self) -> PathBuf {
        self.path.with_extension("old")
    }

    pub fn write(&self, stream: u8, data: &[u8]) -> Res<()> {
        let mut out = Vec::with_capacity(data.len() + 64);
        let now = super::now().to_le_bytes();
        for line in data.split_inclusive(|b| *b == b'\n') {
            out.extend(now);
            out.push(stream);
            out.extend((line.len() as u32).to_le_bytes());
            out.extend(line);
        }
        let mut slot = self.file.lock().unwrap();
        let mut replaced = 0;
        if slot.as_ref().is_some_and(|(_, size)| *size > LIMIT) {
            *slot = None;
            std::fs::rename(&self.path, self.older())?;
            replaced = 1;
        }
        if slot.is_none() {
            let f = std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
            let size = f.metadata()?.len();
            *slot = Some((f, size));
        }
        let (f, size) = slot.as_mut().unwrap();
        f.write_all(&out)?;
        *size += out.len() as u64;
        drop(slot);
        // The upper half counts replaced files, the lower half writes.
        self.changed.send_modify(|v| *v = ((*v >> 32) + replaced) << 32 | (*v + 1) & 0xffff_ffff);
        Ok(())
    }

    /// Lets go of the file, so that the folder it is in can be moved. The next write opens it again.
    #[allow(dead_code)] // only the Windows engine moves its folder
    pub fn close(&self) {
        *self.file.lock().unwrap() = None;
    }

    /// Forgets everything written so far. Whoever follows goes on with what comes next.
    pub fn clear(&self) -> Res<()> {
        let mut slot = self.file.lock().unwrap();
        *slot = None;
        for f in [self.older(), self.path.clone()] {
            match std::fs::remove_file(f) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        drop(slot);
        self.changed.send_modify(|v| *v = ((*v >> 32) + 1) << 32);
        Ok(())
    }

    /// Reads from the oldest record, or only what is written from now on.
    pub fn reader(&self, from_end: bool) -> Reader<'_> {
        let slot = self.file.lock().unwrap();
        let mut files: Vec<File> = [self.older(), self.path.clone()].iter().filter_map(|p| File::open(p).ok()).collect();
        if from_end {
            files.drain(..files.len().saturating_sub(1));
            if let Some(f) = files.first_mut() {
                let _ = std::io::Seek::seek(f, std::io::SeekFrom::End(0));
            }
        }
        let version = *self.changed.borrow() >> 32;
        drop(slot);
        Reader { log: self, files, version, pending: Vec::new() }
    }
}

pub struct Reader<'a> {
    log: &'a Log,
    files: Vec<File>,
    version: u64,
    pending: Vec<u8>,
}

impl Reader<'_> {
    /// Everything written since the last call, up to about 1 MB at a time.
    pub fn next(&mut self) -> Vec<Record> {
        let mut buf = vec![0; 256 << 10];
        while self.pending.len() < 1 << 20 {
            let n = match self.files.first_mut() {
                Some(f) => f.read(&mut buf).unwrap_or(0),
                None => 0,
            };
            if n > 0 {
                self.pending.extend(&buf[..n]);
                continue;
            }
            if self.files.len() > 1 {
                self.files.remove(0);
                continue;
            }
            // The end of the newest file we know. Move on only if it was replaced since; what it still got is read above.
            let version = *self.log.changed.borrow() >> 32;
            if self.files.is_empty() || version != self.version {
                if let Some(f) = self.files.first_mut()
                    && let Ok(n @ 1..) = f.read(&mut buf)
                {
                    self.pending.extend(&buf[..n]);
                    continue;
                }
                match File::open(&self.log.path) {
                    Ok(f) => (self.files, self.version) = (vec![f], version),
                    Err(_) => break,
                }
                continue;
            }
            break;
        }
        let (mut out, mut at) = (Vec::new(), 0);
        while let Some(head) = self.pending.get(at..at + 13) {
            let len = u32::from_le_bytes(head[9..13].try_into().unwrap()) as usize;
            let Some(data) = self.pending.get(at + 13..at + 13 + len) else { break };
            out.push(Record { time: i64::from_le_bytes(head[..8].try_into().unwrap()), stream: head[8], data: data.to_vec() });
            at += 13 + len;
        }
        self.pending.drain(..at);
        out
    }

    pub fn all(&mut self) -> Vec<Record> {
        let mut out = Vec::new();
        loop {
            let more = self.next();
            if more.is_empty() {
                return out;
            }
            out.extend(more);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_miss_nothing() {
        let dir = std::env::temp_dir().join(format!("cr8-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = Log::new(&dir);
        let mut early = log.reader(true);
        log.write(1, b"one\ntwo\npart").unwrap();
        let text = |r: Vec<Record>| r.into_iter().map(|r| String::from_utf8(r.data).unwrap()).collect::<Vec<_>>();
        assert_eq!(text(early.next()), ["one\n", "two\n", "part"]);
        let mut late = log.reader(true);
        log.write(2, b"three\n").unwrap();
        assert_eq!(text(late.next()), ["three\n"]);
        // Push it over the limit while a reader follows.
        let line = [b'x'; 1000];
        let mut seen = 0;
        for i in 0..12_000 {
            log.write(1, &line).unwrap();
            if i % 3000 == 0 {
                seen += early.all().len();
            }
        }
        seen += early.all().len();
        assert_eq!(seen, 12_001, "a follower lost lines when the file was replaced");
        assert!(std::fs::metadata(dir.join("output.log")).unwrap().len() < LIMIT);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_cleared_log_goes_on() {
        let dir = std::env::temp_dir().join(format!("cr8-log-clear-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = Log::new(&dir);
        log.clear().unwrap(); // nothing there yet
        log.write(1, b"old\n").unwrap();
        let mut follower = log.reader(false);
        let text = |r: Vec<Record>| r.into_iter().map(|r| String::from_utf8(r.data).unwrap()).collect::<Vec<_>>();
        assert_eq!(text(follower.next()), ["old\n"]);
        log.clear().unwrap();
        assert!(follower.next().is_empty() && log.reader(false).all().is_empty());
        log.write(1, b"new\n").unwrap();
        assert_eq!(text(follower.next()), ["new\n"]);
        assert_eq!(text(log.reader(false).all()), ["new\n"]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
