//! Container output on disk: small binary records that any number of readers can follow.
//! Record: time in ns (8 bytes), stream (1), length (4), data. A record never holds more than one line.
use crate::Res;
use hyper::body::Bytes;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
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
    /// A part of what was read, not a copy of it.
    pub data: Bytes,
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
                let _ = f.seek(SeekFrom::End(0));
            }
        }
        let version = *self.changed.borrow() >> 32;
        drop(slot);
        Reader { log: self, files, version, pending: Vec::new() }
    }

    /// For the last lines: starts shortly before them, if they are close to the end, and otherwise at the oldest record.
    pub fn last(&self, lines: usize) -> Reader<'_> {
        let mut reader = self.reader(false);
        let _slot = self.file.lock().unwrap(); // so the newest record is whole
        if let Some(f) = reader.files.last_mut() {
            let at = before_last(f, lines).ok().flatten();
            if f.seek(SeekFrom::Start(at.unwrap_or(0))).is_ok() && at.is_some() {
                reader.files.drain(..reader.files.len() - 1);
            }
        }
        reader
    }
}

/// Where a record begins that has more than this many lines after it. Records can only be read forwards, so this looks
/// for a place from which they fit together up to the very end of the file.
fn before_last(f: &mut File, lines: usize) -> std::io::Result<Option<u64>> {
    let size = f.metadata()?.len();
    for room in [64 << 10, 256 << 10].into_iter().filter(|r| *r < size) {
        let mut buf = vec![0; room as usize];
        f.seek(SeekFrom::Start(size - room))?;
        f.read_exact(&mut buf)?;
        let lines_from = |mut at: usize| {
            let mut ends = 0;
            while at < buf.len() {
                let head = buf.get(at..at + 13)?;
                // The years 2006 to 2043. The highest byte of these is never part of readable text.
                let real = (1 << 60..1 << 61).contains(&i64::from_le_bytes(head[..8].try_into().unwrap())) && head[8] <= 2;
                let end = at + 13 + u32::from_le_bytes(head[9..].try_into().unwrap()) as usize;
                ends += buf.get(at + 13..end).filter(|_| real)?.ends_with(b"\n") as usize;
                at = end;
            }
            Some(ends)
        };
        // A record is smaller than this, so one begins in here.
        if let Some((at, _)) = (0..64 << 10).find_map(|at| Some((at, lines_from(at)?))).filter(|(_, n)| *n > lines) {
            return Ok(Some(size - room + at as u64));
        }
    }
    Ok(None)
}

pub struct Reader<'a> {
    log: &'a Log,
    files: Vec<File>,
    version: u64,
    pending: Vec<u8>,
}

impl Reader<'_> {
    /// Everything written since the last call, up to about 300 KB at a time.
    pub fn next(&mut self) -> Vec<Record> {
        while self.pending.len() < 256 << 10 {
            let n = match self.files.first_mut() {
                Some(f) => f.take(64 << 10).read_to_end(&mut self.pending).unwrap_or(0),
                None => 0,
            };
            if n > 0 {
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
                    && let Ok(1..) = f.take(64 << 10).read_to_end(&mut self.pending)
                {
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
        let len = |at: usize| Some(u32::from_le_bytes(self.pending.get(at + 9..at + 13)?.try_into().unwrap()) as usize);
        let mut whole = 0;
        while let Some(end) = len(whole).map(|n| whole + 13 + n).filter(|end| *end <= self.pending.len()) {
            whole = end;
        }
        let rest = self.pending.split_off(whole);
        let all = Bytes::from(std::mem::replace(&mut self.pending, rest));
        let (mut out, mut at) = (Vec::new(), 0);
        while at < all.len() {
            let head = &all[at..at + 13];
            let end = at + 13 + u32::from_le_bytes(head[9..].try_into().unwrap()) as usize;
            out.push(Record { time: i64::from_le_bytes(head[..8].try_into().unwrap()), stream: head[8], data: all.slice(at + 13..end) });
            at = end;
        }
        out
    }

    /// The last lines of everything written since the last call. No more than these are kept while reading.
    pub fn tail(&mut self, lines: usize) -> Vec<Record> {
        let mut out: Vec<Record> = Vec::new();
        loop {
            let more = self.next();
            if more.is_empty() {
                return out;
            }
            out.extend(more);
            let len = out.len();
            let before = out.iter().enumerate().rev().filter(|(i, r)| i + 1 == len || r.data.ends_with(b"\n")).nth(lines);
            let from = before.map_or(0, |(i, _)| i + 1);
            out.drain(..from);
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
        let text = |r: Vec<Record>| r.into_iter().map(|r| String::from_utf8(r.data.into()).unwrap()).collect::<Vec<_>>();
        assert_eq!(text(early.next()), ["one\n", "two\n", "part"]);
        assert_eq!(text(log.reader(false).tail(2)), ["two\n", "part"]);
        assert!(log.reader(false).tail(0).is_empty());
        let mut late = log.reader(true);
        log.write(2, b"three\n").unwrap();
        assert_eq!(text(late.next()), ["three\n"]);
        // Push it over the limit while a reader follows.
        let line = [b'x'; 1000];
        let mut seen = 0;
        for i in 0..12_000 {
            log.write(1, &line).unwrap();
            if i % 3000 == 0 {
                seen += early.tail(usize::MAX).len();
            }
        }
        seen += early.tail(usize::MAX).len();
        assert_eq!(seen, 12_001, "a follower lost lines when the file was replaced");
        assert!(std::fs::metadata(dir.join("output.log")).unwrap().len() < LIMIT);
        // The last lines are the same from wherever the reading starts, and the far ones too.
        for i in 0..5000u32 {
            log.write(1 + (i % 2) as u8, format!("line {i}\n").as_bytes()).unwrap();
        }
        for n in [0, 1, 10, 3000, 6000] {
            let mut short = log.last(n);
            assert_eq!(short.files[0].stream_position().unwrap() > 0, n < 6000, "{n}");
            assert_eq!(text(short.tail(n)), text(log.reader(false).tail(n)), "{n}");
        }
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
        let text = |r: Vec<Record>| r.into_iter().map(|r| String::from_utf8(r.data.into()).unwrap()).collect::<Vec<_>>();
        assert_eq!(text(follower.next()), ["old\n"]);
        log.clear().unwrap();
        assert!(follower.next().is_empty() && log.reader(false).tail(usize::MAX).is_empty());
        log.write(1, b"new\n").unwrap();
        assert_eq!(text(follower.next()), ["new\n"]);
        assert_eq!(text(log.reader(false).tail(usize::MAX)), ["new\n"]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
