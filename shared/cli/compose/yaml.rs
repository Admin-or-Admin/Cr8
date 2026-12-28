//! YAML as compose files use it. Every simple value stays the text that was written, so `1.10` does not become 1.1
//! and `no` does not become false; whoever uses a value knows what it should be.
use crate::Res;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use yaml_rust2::{parser::{Event, MarkedEventReceiver, Parser, Tag}, scanner::{Marker, TScalarStyle}};

/// `!reset` and `!override` change how a value is merged. They are kept as a field with a name nobody else can use.
pub const RESET: &str = "\0reset";
pub const OVERRIDE: &str = "\0override";

enum Open {
    List(usize, Option<String>, Vec<Value>),
    /// With the key that waits for its value.
    Map(usize, Option<String>, Map<String, Value>, Option<String>, Vec<Value>),
}

#[derive(Default)]
struct Reader {
    open: Vec<Open>,
    anchors: HashMap<usize, Value>,
    done: Option<Value>,
    problem: Option<String>,
}

fn tagged(tag: Option<String>, v: Value) -> Value {
    match tag.as_deref() {
        Some("reset") => json!({ RESET: true }),
        Some("override") => json!({ OVERRIDE: v }),
        _ => v,
    }
}

impl Reader {
    fn value(&mut self, v: Value, line: usize) {
        match self.open.last_mut() {
            None => {
                self.done.get_or_insert(v);
            }
            Some(Open::List(_, _, l)) => l.push(v),
            Some(Open::Map(_, _, m, key, below)) => match key.take() {
                None => match v {
                    Value::String(s) => *key = Some(s),
                    Value::Null => *key = Some("null".into()),
                    _ => self.problem = Some(format!("line {line}: only simple names can be keys")),
                },
                Some(k) if k == "<<" => match v {
                    Value::Array(l) => below.extend(l),
                    v => below.push(v),
                },
                Some(k) => {
                    if m.insert(k.clone(), v).is_some() {
                        self.problem = Some(format!("line {line}: {k} is there twice"));
                    }
                }
            },
        }
    }
}

impl MarkedEventReceiver for Reader {
    fn on_event(&mut self, event: Event, at: Marker) {
        if self.problem.is_some() {
            return;
        }
        let name = |t: Option<Tag>| t.map(|t| t.suffix);
        let v = match event {
            Event::Scalar(s, style, anchor, tag) => {
                let empty = style == TScalarStyle::Plain && ["", "~", "null", "Null", "NULL"].contains(&s.as_str()) && tag.is_none();
                let v = tagged(name(tag), if empty { Value::Null } else { json!(s) });
                (anchor, v)
            }
            Event::SequenceStart(anchor, tag) => return self.open.push(Open::List(anchor, name(tag), vec![])),
            Event::MappingStart(anchor, tag) => return self.open.push(Open::Map(anchor, name(tag), Map::new(), None, vec![])),
            Event::SequenceEnd | Event::MappingEnd => match self.open.pop() {
                Some(Open::List(anchor, tag, l)) => (anchor, tagged(tag, Value::Array(l))),
                Some(Open::Map(anchor, tag, mut m, _, below)) => {
                    // What stands here counts more than what `<<` brings, and the first of those more than the others.
                    for b in below {
                        let Value::Object(b) = b else {
                            self.problem = Some(format!("line {}: << needs a map", at.line()));
                            return;
                        };
                        for (k, v) in b {
                            m.entry(k).or_insert(v);
                        }
                    }
                    (anchor, tagged(tag, Value::Object(m)))
                }
                None => return,
            },
            Event::Alias(id) => match self.anchors.get(&id) {
                Some(v) => (0, v.clone()),
                None => {
                    self.problem = Some(format!("line {}: * without its &", at.line()));
                    return;
                }
            },
            _ => return,
        };
        if v.0 > 0 {
            self.anchors.insert(v.0, v.1.clone());
        }
        self.value(v.1, at.line());
    }
}

pub fn read(text: &str) -> Res<Value> {
    // A few lines can be made to unfold into more than fits in memory.
    if text.matches('*').count() > 20_000 {
        return Err("too many references".into());
    }
    let mut r = Reader::default();
    Parser::new_from_str(text.trim_start_matches('\u{feff}')).load(&mut r, false).map_err(|e| e.to_string())?;
    match r.problem {
        Some(p) => Err(p.into()),
        None => Ok(r.done.unwrap_or_default()),
    }
}

/// Writes a value as YAML.
pub fn write(v: &Value) -> String {
    let mut out = String::new();
    show(v, 0, false, &mut out);
    out
}

fn show(v: &Value, depth: usize, in_list: bool, out: &mut String) {
    let pad = "  ".repeat(depth);
    match v {
        Value::Object(o) if !o.is_empty() => {
            for (i, (k, v)) in o.iter().enumerate() {
                if i > 0 || !in_list {
                    *out += &pad;
                }
                *out += &format!("{}:", word(k));
                below(v, depth, out);
            }
        }
        Value::Array(a) if !a.is_empty() => {
            for v in a {
                *out += &format!("{pad}- ");
                match v {
                    Value::Object(o) if !o.is_empty() => show(v, depth + 1, true, out),
                    v => *out += &format!("{}\n", simple(v)),
                }
            }
        }
        v => *out += &format!("{}\n", simple(v)),
    }
}

fn below(v: &Value, depth: usize, out: &mut String) {
    if v.as_object().is_some_and(|o| !o.is_empty()) || v.as_array().is_some_and(|a| !a.is_empty()) {
        out.push('\n');
        show(v, depth + 1, false, out);
    } else {
        *out += &format!(" {}\n", simple(v));
    }
}

fn simple(v: &Value) -> String {
    match v {
        Value::String(s) => word(s),
        v => v.to_string(), // JSON's empty lists, numbers and so on are YAML as well
    }
}

/// Quoted whenever it could be taken for something else.
fn word(s: &str) -> String {
    let plain = s.starts_with(|c: char| c.is_ascii_alphabetic() || "/_.".contains(c)) && s.chars().all(|c| c.is_ascii_alphanumeric() || "/_.-+@".contains(c) || c == ' ') && !s.ends_with(' ');
    let taken = ["true", "false", "yes", "no", "on", "off", "null", "y", "n", ".nan", ".inf"].contains(&s.to_lowercase().as_str());
    if plain && !taken { s.into() } else { json!(s).to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        let v = read("a: 1.10\nb: no\nc:\nd: \"\"\ne: [1, 'x']\nbase: &b {k: v, l: w}\nf:\n  <<: *b\n  l: z\ng: !reset null\nh: !override [1]\ni: |\n  two\n  lines\n").unwrap();
        assert_eq!(v, json!({ "a": "1.10", "b": "no", "c": null, "d": "", "e": ["1", "x"], "base": { "k": "v", "l": "w" }, "f": { "k": "v", "l": "z" }, "g": { RESET: true }, "h": { OVERRIDE: ["1"] }, "i": "two\nlines\n" }));
        for wrong in ["a: [", "a: 1\na: 2", "a: *nope", "a:\n\t- x", "<<: text\nb: 1"] {
            assert!(read(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn written_values_read_the_same() {
        let v = json!({ "s": { "list": [{ "a": "yes", "b": ["x: y", "#no"] }, "8080:80", ""], "empty": {}, "text": "two\nlines", "k ey": "1.0" } });
        assert_eq!(read(&write(&v)).unwrap(), json!({ "s": { "list": [{ "a": "yes", "b": ["x: y", "#no"] }, "8080:80", ""], "empty": {}, "text": "two\nlines", "k ey": "1.0" } }));
    }
}
