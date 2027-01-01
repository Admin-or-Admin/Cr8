//! Reading the options of a command.
use crate::Res;

/// What was typed: options in their order, and everything else.
#[derive(Debug, Default)]
pub struct Args {
    options: Vec<(&'static str, String)>,
    pub rest: Vec<String>,
}

impl Args {
    pub fn on(&self, name: &str) -> bool {
        self.get(name).is_some_and(|v| v != "false")
    }
    /// The last one counts, as everywhere.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.options.iter().rev().find(|o| o.0 == name).map(|o| o.1.as_str())
    }
    pub fn all(&self, name: &str) -> Vec<String> {
        self.options.iter().filter(|o| o.0 == name).map(|o| o.1.clone()).collect()
    }
    pub fn text(&self, name: &str) -> String {
        self.get(name).unwrap_or("").to_owned()
    }
    pub fn number<T: std::str::FromStr>(&self, name: &str) -> Res<Option<T>> {
        self.get(name).map(|v| v.parse().map_err(|_| format!("--{name}: {v:?} is not a number").into())).transpose()
    }
}

/// How options are described: "a,all" is a flag, "f,filter=" needs a value, ",format=" has no short form.
/// "net=network" is another name for one.
pub type Spec = &'static [&'static str];

pub struct Known {
    pub short: &'static str,
    pub long: &'static str,
    pub value: bool,
    pub name: &'static str,
}

pub fn known(spec: Spec) -> impl Iterator<Item = Known> {
    spec.iter().map(|s| {
        let (short, long) = s.split_once(',').unwrap_or(("", s));
        match long.split_once('=') {
            Some((long, name)) => Known { short, long, value: true, name: if name.is_empty() { long } else { name } },
            None => Known { short, long, value: false, name: long },
        }
    })
}

/// `mixed`: options may also come after other words. For commands that end with somebody else's command they may not.
pub fn read(command: &str, args: &[String], spec: Spec, mixed: bool) -> Res<Args> {
    let mut out = Args::default();
    let mut it = args.iter();
    let unknown = |o: &str| format!("unknown option {o}. See: cr8 {command} --help");
    while let Some(a) = it.next() {
        if a == "--" {
            out.rest.extend(it.cloned());
            break;
        }
        if a.len() < 2 || !a.starts_with('-') {
            out.rest.push(a.clone());
            if !mixed {
                out.rest.extend(it.cloned());
                break;
            }
            continue;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v.to_owned())));
            // A command that knows the option itself has a better text.
            if name == "help" && !known(spec).any(|k| k.long == name) {
                return Err(help(command, spec).into());
            }
            let k = known(spec).find(|k| k.long == name).ok_or_else(|| unknown(&format!("--{name}")))?;
            let value = match value {
                Some(v) if !k.value && !["true", "false", "1", "0"].contains(&v.as_str()) => return Err(format!("--{name} is on or off, not {v:?}").into()),
                Some(v) if !k.value => if v == "0" { "false".into() } else { v },
                Some(v) => v,
                None if k.value => it.next().cloned().ok_or_else(|| format!("--{name} needs a value"))?,
                None => String::new(),
            };
            out.options.push((k.name, value));
            continue;
        }
        // -it, -p80:80, -p 80:80
        let mut rest = &a[1..];
        while let Some(c) = rest.chars().next() {
            let (short, more) = rest.split_at(c.len_utf8());
            let k = known(spec).find(|k| k.short == short).ok_or_else(|| unknown(&format!("-{short}")))?;
            rest = more;
            if k.value {
                let value = if rest.is_empty() { it.next().cloned().ok_or_else(|| format!("-{short} needs a value"))? } else { rest.strip_prefix('=').unwrap_or(rest).to_owned() };
                out.options.push((k.name, value));
                break;
            }
            out.options.push((k.name, String::new()));
        }
    }
    Ok(out)
}

/// How a help text is told apart from a mistake on its way out.
pub const HELP: &str = "Usage: cr8 ";

fn help(command: &str, spec: Spec) -> String {
    let mut out = format!("{HELP}{command} [options] ...\n\nOptions:\n");
    for k in known(spec) {
        let short = if k.short.is_empty() { "    ".into() } else { format!("-{}, ", k.short) };
        out += &format!("  {short}--{}{}\n", k.long, if k.value { " VALUE" } else { "" });
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: Spec = &["d,detach", "i,interactive", "t,tty", "p,publish=", ",name=", ",net=network", ",network="];

    fn try_read(s: &str, mixed: bool) -> Res<Args> {
        read("x", &s.split(' ').map(str::to_owned).collect::<Vec<_>>(), SPEC, mixed)
    }

    #[test]
    fn options() {
        let a = try_read("-dit -p80 -p 81:81 --name=n --net a img sh -c -d", false).unwrap();
        assert!(a.on("detach") && a.on("tty") && a.on("interactive"));
        assert_eq!((a.all("publish"), a.text("name"), a.text("network")), (vec!["80".into(), "81:81".into()], "n".into(), "a".into()));
        assert_eq!(a.rest, ["img", "sh", "-c", "-d"]);
        assert_eq!(try_read("a -d b -- -x", true).unwrap().rest, ["a", "b", "-x"]);
        assert!(!try_read("--detach=false", true).unwrap().on("detach"));
        for bad in ["-x", "--nope", "-p", "--name", "--tty=maybe"] {
            assert!(try_read(bad, true).is_err(), "{bad}");
        }
        assert!(try_read("--help", true).unwrap_err().to_string().starts_with(HELP));
        assert!(read("x", &["--help".into()], &["h,help"], true).unwrap().on("help"));
    }
}
