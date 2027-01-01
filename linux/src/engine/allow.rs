//! Which device files a container may open. The kernel asks a small program about each one, and that program is made here from a list.
use super::{child::NODES, devices::{Gift, Gifts}, run::Setup, sys::*};
use crate::Res;
use std::{collections::BTreeMap, fs::File, os::{fd::{AsRawFd, FromRawFd, OwnedFd}, unix::fs::{FileTypeExt, MetadataExt}}, path::Path};

const MAKE: u32 = 1;
const READ: u32 = 2;
const WRITE: u32 = 4;
const BLOCK: u32 = 1;
const CHARACTER: u32 = 2;

/// Kind, major and minor number, where None means any, and what is allowed with it.
type Rules = BTreeMap<(u32, Option<u32>, Option<u32>), u32>;

/// "rwm" and parts of it, as in `--device /dev/sdb:/dev/sdb:r`. Nothing means everything.
pub fn access(text: &str) -> Res<u32> {
    let one = |c| match c {
        'r' => Ok(READ),
        'w' => Ok(WRITE),
        'm' => Ok(MAKE),
        _ => Err(format!("{text:?} is not a device permission. Use r, w and m")),
    };
    if text.is_empty() { Ok(READ | WRITE | MAKE) } else { text.chars().try_fold(0, |all, c| Ok(all | one(c)?)) }
}

/// "c 189:* rwm", as `--device-cgroup-rule` has it.
pub fn rule(text: &str) -> Res<((u32, Option<u32>, Option<u32>), u32)> {
    let wrong = || format!("{text:?} is not a device rule. For example: c 189:* rwm");
    let words: Vec<&str> = text.split_whitespace().collect();
    let [kind, numbers, allowed] = words[..] else { return Err(wrong().into()) };
    let (major, minor) = numbers.split_once(':').ok_or_else(wrong)?;
    let number = |n: &str| if n == "*" { Ok(None) } else { n.parse::<u32>().map(Some).map_err(|_| wrong()) };
    let kind = match kind { "b" => BLOCK, "c" => CHARACTER, _ => return Err(wrong().into()) };
    Ok(((kind, number(major)?, number(minor)?), access(allowed)?))
}

/// Everything a container may open: what each one has, what it was created with, and what Cr8 hands out.
fn rules(s: &Setup, gifts: &Gifts) -> Res<Rules> {
    let mut out = Rules::new();
    // Making a device file is harmless as long as it cannot be opened, and it needs a right of its own.
    for kind in [BLOCK, CHARACTER] {
        out.insert((kind, None, None), MAKE);
    }
    for (major, minor) in NODES.iter().map(|n| (n.1, Some(n.2))).chain([(5, Some(1)), (5, Some(2)), (136, None)]) { // the last three: terminals
        out.insert((CHARACTER, Some(major), minor), READ | WRITE);
    }
    let mut add = |key, access| *out.entry(key).or_insert(0) |= access;
    for g in gifts.values() {
        if let Gift::Node(major, minor) = *g {
            add((CHARACTER, Some(major), Some(minor)), READ | WRITE);
        }
    }
    for text in &s.device_rules {
        let (key, access) = rule(text)?;
        add(key, access);
    }
    for d in &s.devices {
        let mut left = vec![d.source.clone().into()];
        while let Some(path) = left.pop() {
            let path: std::path::PathBuf = path;
            let m = at(std::fs::metadata(&path), path.display())?;
            let kind = m.file_type();
            if kind.is_dir() {
                // Links are left out, because they could lead anywhere.
                left.extend(std::fs::read_dir(&path)?.flatten().filter(|e| e.file_type().is_ok_and(|t| !t.is_symlink())).map(|e| e.path()));
            } else if kind.is_block_device() || kind.is_char_device() {
                add((if kind.is_block_device() { BLOCK } else { CHARACTER }, Some(libc::major(m.rdev())), Some(libc::minor(m.rdev()))), d.access);
            }
        }
    }
    Ok(out)
}

/// The program for the kernel. It gets the kind and what is wanted in one number, then the major and the minor number.
fn program(rules: &Rules) -> Vec<u64> {
    let op = |code: u64, to: u64, from: u64, offset: i16, n: u32| code | to << 8 | from << 12 | (offset as u16 as u64) << 16 | (n as u64) << 32;
    const LOAD: u64 = 0x61;
    const AND: u64 = 0x54;
    const SHIFT: u64 = 0x74;
    const COPY: u64 = 0xbc;
    const SET: u64 = 0xb4;
    const UNLESS: u64 = 0x55;
    const UNLESS_SAME: u64 = 0x5d;
    const END: u64 = 0x95;
    // 2 = kind, 3 = wanted, 4 = major, 5 = minor
    let mut p = vec![op(LOAD, 2, 1, 0, 0), op(LOAD, 3, 1, 0, 0), op(LOAD, 4, 1, 4, 0), op(LOAD, 5, 1, 8, 0), op(AND, 2, 0, 0, 0xffff), op(SHIFT, 3, 0, 0, 16)];
    for ((kind, major, minor), access) in rules {
        let numbers: Vec<(u64, u32)> = [(4, *major), (5, *minor)].into_iter().filter_map(|(r, n)| Some((r, n?))).collect();
        let mut left = 6 + numbers.len() as i16; // how much of this rule is still to come
        let mut skip = || { left -= 1; left };
        p.push(op(UNLESS, 2, 0, skip(), *kind));
        p.extend([op(COPY, 1, 3, 0, 0), op(AND, 1, 0, 0, *access)]);
        skip();
        skip();
        p.push(op(UNLESS_SAME, 1, 3, skip(), 0)); // more is wanted than this rule allows
        for (register, n) in numbers {
            p.push(op(UNLESS, register, 0, skip(), n));
        }
        p.extend([op(SET, 0, 0, 0, 1), op(END, 0, 0, 0, 0)]);
    }
    p.extend([op(SET, 0, 0, 0, 0), op(END, 0, 0, 0, 0)]);
    p
}

/// Puts the list into force for a control group, in place of the one before.
pub fn apply(group: &Path, s: &Setup, gifts: &Gifts) -> Res<()> {
    let program = program(&rules(s, gifts)?);
    let group = at(File::open(group), "opening the container's control group")?;
    let mut load = [0u32; 32]; // the kernel's union bpf_attr: kind, length, program, license
    (load[0], load[1]) = (15, program.len() as u32); // 15 = BPF_PROG_TYPE_CGROUP_DEVICE
    for (i, address) in [(2, program.as_ptr() as u64), (4, c"Apache-2.0".as_ptr() as u64)] {
        (load[i], load[i + 1]) = (address as u32, (address >> 32) as u32); // low half first, on every processor Cr8 is made for
    }
    // SAFETY: both addresses are of live data, `load` is larger than what the kernel reads, and the new descriptor is ours alone.
    let fd = unsafe { OwnedFd::from_raw_fd(at(ok(libc::syscall(libc::SYS_bpf, 5, load.as_ptr(), size_of_val(&load))), "limiting the devices of a container")?) };
    let attach = [group.as_raw_fd() as u32, fd.as_raw_fd() as u32, 6, 0]; // 6 = BPF_CGROUP_DEVICE
    // SAFETY: as above.
    at(ok(unsafe { libc::syscall(libc::SYS_bpf, 8, attach.as_ptr(), size_of_val(&attach)) }), "limiting the devices of a container").map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the program as the kernel does.
    fn asks(p: &[u64], kind: u32, wanted: u32, major: u32, minor: u32) -> bool {
        let (mut r, mut i) = ([0u32; 16], 0);
        loop {
            let (code, to, from, offset, n) = (p[i] & 0xff, (p[i] >> 8 & 15) as usize, (p[i] >> 12 & 15) as usize, (p[i] >> 16) as u16 as i16 as usize, (p[i] >> 32) as u32);
            i += 1;
            match code {
                0x61 => r[to] = [wanted << 16 | kind, major, minor][offset / 4],
                0x54 => r[to] &= n,
                0x74 => r[to] >>= n,
                0xbc => r[to] = r[from],
                0xb4 => r[to] = n,
                0x55 if r[to] != n => i += offset,
                0x5d if r[to] != r[from] => i += offset,
                0x55 | 0x5d => {}
                0x95 => return r[0] == 1,
                _ => panic!("operation {code:#x}"),
            }
        }
    }

    #[test]
    fn only_what_was_given() {
        let s = Setup { device_rules: vec!["b 8:16 r".into(), "c 189:* rwm".into()], ..Default::default() };
        let gifts = Gifts::from([("/dev/ttyACM0".into(), Gift::Node(166, 0))]);
        let p = program(&rules(&s, &gifts).unwrap());
        for (major, minor) in [(1, 3), (1, 9), (5, 0), (5, 2), (136, 0), (136, 70000), (166, 0), (189, 5)] {
            assert!(asks(&p, CHARACTER, READ | WRITE, major, minor), "{major}:{minor}");
        }
        for (major, minor) in [(1, 1), (1, 11), (10, 200), (166, 1), (8, 16)] {
            assert!(!asks(&p, CHARACTER, READ, major, minor), "{major}:{minor}");
        }
        assert!(asks(&p, BLOCK, READ, 8, 16) && !asks(&p, BLOCK, READ | WRITE, 8, 16) && !asks(&p, BLOCK, WRITE, 8, 16) && !asks(&p, BLOCK, READ, 8, 0));
        assert!(asks(&p, BLOCK, MAKE, 8, 0));
    }

    #[test]
    fn permissions() {
        assert_eq!([access("").unwrap(), access("rwm").unwrap(), access("r").unwrap()], [7, 7, READ]);
        assert!(access("rx").is_err() && rule("a *:* rwm").is_err() && rule("c 1 r").is_err() && rule("c x:1 r").is_err());
    }
}
