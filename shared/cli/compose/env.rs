//! Variables: .env files, and ${NAME} in compose files.
use crate::Res;
use serde_json::Value;
use std::{cell::RefCell, collections::{BTreeMap, BTreeSet}, path::Path};

/// What ${NAME} stands for: this terminal's variables first, then the .env files.
#[derive(Default, Clone)]
pub struct Env {
    pub files: BTreeMap<String, String>,
    missing: RefCell<BTreeSet<String>>,
}

impl Env {
    pub fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok().or_else(|| self.files.get(name).cloned())
    }

    /// Fills in the variables of a text.
    pub fn fill(&self, s: &str) -> Res<String> {
        fill(s, &|n| self.get(n), &|n| {
            self.missing.borrow_mut().insert(n.into());
        })
    }

    /// The same for everything in a file. Names of fields stay as they are.
    pub fn fill_all(&self, v: &mut Value, place: &str) -> Res<()> {
        match v {
            Value::String(s) if s.contains('$') => *s = self.fill(s).map_err(|e| format!("{place}: {e}"))?,
            Value::Array(a) => a.iter_mut().try_for_each(|v| self.fill_all(v, place))?,
            Value::Object(o) => {
                for (k, v) in o {
                    self.fill_all(v, &if place.is_empty() { k.clone() } else { format!("{place}.{k}") })?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn warn(&self) {
        for name in std::mem::take(&mut *self.missing.borrow_mut()) {
            eprintln!("cr8: the variable {name} is not set, so it is empty");
        }
    }

    pub fn read(&mut self, file: &Path) -> Res<()> {
        let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
        for (k, v) in parse(&text, &|n| self.get(n)).map_err(|e| format!("{}: {e}", file.display()))? {
            self.files.insert(k, v.unwrap_or_default());
        }
        Ok(())
    }
}

fn fill(s: &str, get: &dyn Fn(&str) -> Option<String>, missing: &dyn Fn(&str)) -> Res<String> {
    let (mut out, mut rest) = (String::new(), s);
    while let Some(at) = rest.find('$') {
        out += &rest[..at];
        rest = &rest[at + 1..];
        if let Some(r) = rest.strip_prefix('$') {
            (out, rest) = (out + "$", r);
        } else if let Some(r) = rest.strip_prefix('{') {
            // The } that belongs to it: there may be more variables inside.
            let mut depth = 1;
            let end = r.char_indices().find(|(i, c)| {
                depth += (*c == '{' && r[..*i].ends_with('$')) as i32 - (*c == '}') as i32;
                depth == 0
            });
            let end = end.ok_or_else(|| format!("${{ without }} in {s:?}"))?.0;
            out += &one(&r[..end], get, missing)?;
            rest = &r[end + 1..];
        } else {
            let end = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(rest.len());
            let name = &rest[..end];
            if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
                return Err(format!("a $ that is not a variable has to be written $$, in {s:?}").into());
            }
            out += &get(name).unwrap_or_else(|| {
                missing(name);
                String::new()
            });
            rest = &rest[end..];
        }
    }
    Ok(out + rest)
}

fn one(inside: &str, get: &dyn Fn(&str) -> Option<String>, missing: &dyn Fn(&str)) -> Res<String> {
    let end = inside.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(inside.len());
    let (name, how) = inside.split_at(end);
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        return Err(format!("${{{inside}}} is not a variable").into());
    }
    let value = get(name);
    let full = value.clone().filter(|v| !v.is_empty());
    let other = |s: &str| fill(s, get, missing);
    let needed = |s: &str| -> Res<String> { Err(format!("the variable {name} is needed: {}", other(s)?).trim_end_matches([':', ' ']).to_owned().into()) };
    match (how.get(..2), how.get(..1)) {
        (_, None) => Ok(value.unwrap_or_else(|| {
            missing(name);
            String::new()
        })),
        (Some(":-"), _) => full.map_or_else(|| other(&how[2..]), Ok),
        (Some(":?"), _) => full.map_or_else(|| needed(&how[2..]), Ok),
        (Some(":+"), _) => full.map_or(Ok(String::new()), |_| other(&how[2..])),
        (_, Some("-")) => value.map_or_else(|| other(&how[1..]), Ok),
        (_, Some("?")) => value.map_or_else(|| needed(&how[1..]), Ok),
        (_, Some("+")) => value.map_or(Ok(String::new()), |_| other(&how[1..])),
        _ => Err(format!("${{{inside}}} is not a variable").into()),
    }
}

/// The lines of an .env file. A name without = has no value, and takes the one from outside.
pub fn parse(text: &str, get: &dyn Fn(&str) -> Option<String>) -> Res<Vec<(String, Option<String>)>> {
    let mut out: Vec<(String, Option<String>)> = vec![];
    let mut rest = text.trim_start_matches('\u{feff}');
    let mut number = 0;
    while !rest.is_empty() {
        number += 1;
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        let l = line.trim();
        let l = l.strip_prefix("export ").map_or(l, str::trim_start);
        if l.is_empty() || l.starts_with('#') {
            rest = after;
            continue;
        }
        let Some((name, value)) = l.split_once('=') else {
            let name = l.split('#').next().unwrap_or("").trim();
            if name.contains(char::is_whitespace) {
                return Err(format!("line {number} is not NAME=value").into());
            }
            out.push((name.into(), get(name)));
            rest = after;
            continue;
        };
        let (name, value) = (name.trim_end(), value.trim_start());
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(format!("line {number} is not NAME=value").into());
        }
        let known = |n: &str| get(n).or_else(|| out.iter().rev().find(|o| o.0 == n).and_then(|o| o.1.clone()));
        let value = match value.chars().next().filter(|q| ['"', '\''].contains(q)) {
            Some(q) => {
                // Up to the same quote, perhaps some lines further down.
                let from = line.find('=').unwrap() + 1;
                let all = &rest[from..];
                let start = all.find(q).unwrap() + 1;
                let (mut text, mut end, mut chars) = (String::new(), None, all[start..].char_indices());
                while let Some((i, c)) = chars.next() {
                    match c {
                        c if c == q => {
                            end = Some(start + i + 1);
                            break;
                        }
                        '\\' if q == '"' => match chars.next().map(|c| c.1) {
                            Some('n') => text.push('\n'),
                            Some('r') => text.push('\r'),
                            Some('t') => text.push('\t'),
                            Some('$') => text += "$$",
                            Some(c @ ('"' | '\\')) => text.push(c),
                            Some(c) => text.extend(['\\', c]),
                            None => {}
                        },
                        c => text.push(c),
                    }
                }
                let end = end.ok_or_else(|| format!("line {number}: a {q} is missing"))?;
                number += all[..end].matches('\n').count();
                rest = all[end..].split_once('\n').map_or("", |r| r.1);
                if q == '"' { fill(&text, &known, &|_| {})? } else { text }
            }
            None => {
                rest = after;
                // A # only starts a remark after a space.
                let cut = value.find(" #").or_else(|| value.find("\t#")).or(value.starts_with('#').then_some(0)).unwrap_or(value.len());
                // Passwords have a $ now and then. One that is no variable stays.
                fill(value[..cut].trim_end(), &known, &|_| {}).unwrap_or_else(|_| value[..cut].trim_end().to_owned())
            }
        };
        out.push((name.into(), Some(value)));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let get = |n: &str| match n {
            "A" => Some("a".to_owned()),
            "E" => Some(String::new()),
            _ => None,
        };
        for (s, wanted) in [
            ("$A-${A}", "a-a"), ("$$A", "$A"), ("${N:-x}", "x"), ("${E:-x}", "x"), ("${E-x}", ""), ("${N:-${A}b}", "ab"), ("${A:+y}|${E:+y}|${E+y}", "y||y"), ("${N}", ""), ("http://${N:-h}:${P:-80}/", "http://h:80/"), ("${N:-{\"a\"}", "{\"a\""),
        ] {
            assert_eq!(fill(s, &get, &|_| {}).unwrap(), wanted, "{s}");
        }
        for wrong in ["${N:?set it}", "${N?}", "${E:?}", "${", "${1a}", "$ x", "${A!}"] {
            assert!(fill(wrong, &get, &|_| {}).is_err(), "{wrong}");
        }
        assert_eq!(fill("${N:?set it}", &get, &|_| {}).unwrap_err().to_string(), "the variable N is needed: set it");
    }

    #[test]
    fn env_files() {
        let text = "# x\nA=1\nexport B = two words # remark\nC='$A #x'\nD=\"$A\\n\\$A\"\nE=a#b\nF=\nG=\"two\nlines\"\nH=${A}2\nI\nJ=pa$$s$\n";
        let got = parse(text, &|n| (n == "I").then(|| "from outside".into())).unwrap();
        let wanted = [("A", "1"), ("B", "two words"), ("C", "$A #x"), ("D", "1\n$A"), ("E", "a#b"), ("F", ""), ("G", "two\nlines"), ("H", "12"), ("I", "from outside"), ("J", "pa$$s$")];
        assert_eq!(got, wanted.map(|(k, v)| (k.to_owned(), Some(v.to_owned()))));
        assert!(parse("a b", &|_| None).is_err() && parse("A=\"x", &|_| None).is_err());
    }
}
