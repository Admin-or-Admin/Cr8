//! Tables, and the templates of --format, as in `cr8 ps --format '{{.Names}}'`.
use crate::Res;
use serde_json::{Value, json};
use std::iter::Peekable;

/// Columns wide enough for their longest cell.
pub fn table(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let wide: Vec<usize> = (0..columns).map(|i| rows.iter().filter_map(|r| r.get(i)).map(|c| c.chars().count()).max().unwrap_or(0).max(7) + 3).collect();
    let mut out = String::new();
    for r in rows {
        for (i, cell) in r.iter().enumerate() {
            out += cell;
            if i + 1 < r.len() {
                out += &" ".repeat(wide[i] - cell.chars().count());
            }
        }
        out.push('\n');
    }
    out
}

/// Prints a list the way --format asks for. `columns`: heading and field, for the usual table.
pub fn list(rows: &[Value], columns: &[(&str, &str)], format: Option<&str>) -> Res<String> {
    let text = |v: &Value| plain(v);
    match format.unwrap_or("table") {
        "" | "table" => {
            let mut all = vec![columns.iter().map(|c| c.0.to_owned()).collect::<Vec<_>>()];
            all.extend(rows.iter().map(|r| columns.iter().map(|c| text(&r[c.1])).collect()));
            Ok(table(&all))
        }
        "json" => Ok(rows.iter().map(|r| format!("{r}\n")).collect()),
        f => {
            let (f, heading) = f.strip_prefix("table").map_or((f, false), |f| (f.trim_start(), true));
            let f = f.replace("\\t", "\t").replace("\\n", "\n");
            let template = Template::parse(&f)?;
            if !heading {
                return rows.iter().map(|r| Ok(template.show(r)? + "\n")).collect();
            }
            let cells = |s: String| s.split('\t').map(str::to_owned).collect::<Vec<_>>();
            // The heading is the template itself, with names in place of values.
            let mut names = json!({});
            for field in rows.iter().take(1).filter_map(Value::as_object).flat_map(|o| o.keys()) {
                names[field] = json!(columns.iter().find(|c| c.1 == field).map_or_else(|| spaced(field), |c| c.0.to_owned()));
            }
            for c in columns {
                names[c.1] = json!(c.0);
            }
            let mut all = vec![cells(template.show(&names).unwrap_or_default())];
            for r in rows {
                all.push(cells(template.show(r)?));
            }
            Ok(table(&all))
        }
    }
}

/// "RunningFor" as "RUNNING FOR".
fn spaced(s: &str) -> String {
    let mut out = String::new();
    let mut before = ' ';
    for c in s.chars() {
        if c.is_uppercase() && before.is_lowercase() {
            out.push(' ');
        }
        out.extend(c.to_uppercase());
        before = c;
    }
    out
}

/// A value as Go prints it, because that is what scripts expect.
pub fn plain(v: &Value) -> String {
    match v {
        Value::Null => "<no value>".into(),
        Value::String(s) => s.clone(),
        Value::Array(a) => format!("[{}]", a.iter().map(plain).collect::<Vec<_>>().join(" ")),
        Value::Object(o) => format!("map[{}]", o.iter().map(|(k, v)| format!("{k}:{}", plain(v))).collect::<Vec<_>>().join(" ")),
        v => v.to_string(),
    }
}

pub struct Template(Vec<Part>);

enum Part {
    Text(String),
    Value(Vec<Vec<Word>>),
    /// `if` and `with`: condition, then, else. The flag: whether the dot changes.
    If(Vec<Vec<Word>>, Vec<Part>, Vec<Part>, bool),
    Range(Vec<String>, Vec<Vec<Word>>, Vec<Part>, Vec<Part>),
    Set(String, Vec<Vec<Word>>),
}

#[derive(Clone, Debug, PartialEq)]
enum Word {
    /// Where it starts ("" is the dot, "$" the top, "$x" a variable), and the fields to follow.
    Path(String, Vec<String>),
    Text(Value),
    Name(String),
    Group(Vec<Vec<Word>>),
}

type Tokens<'a> = Peekable<std::vec::IntoIter<(bool, String)>>;

impl Template {
    pub fn parse(s: &str) -> Res<Template> {
        let (mut tokens, mut rest, mut trim) = (vec![], s, false);
        while let Some((text, after)) = rest.split_once("{{") {
            let end = close(after).ok_or("template: {{ without }}")?;
            let (mut inside, next) = (&after[..end], &after[end + 2..]);
            let mut text = if trim { text.trim_start() } else { text };
            if let Some(i) = inside.strip_prefix("- ") {
                (inside, text) = (i, text.trim_end());
            }
            trim = inside.ends_with(" -");
            inside = inside.strip_suffix(" -").unwrap_or(inside);
            tokens.push((false, text.to_owned()));
            tokens.push((true, inside.trim().to_owned()));
            rest = next;
        }
        tokens.push((false, if trim { rest.trim_start() } else { rest }.to_owned()));
        let mut it = tokens.into_iter().peekable();
        let parts = block(&mut it)?;
        if let Some((_, t)) = it.next() {
            return Err(format!("template: {t} without a beginning").into());
        }
        Ok(Template(parts))
    }

    pub fn show(&self, v: &Value) -> Res<String> {
        let mut out = String::new();
        run(&self.0, v, &mut vec![("$".into(), v.clone())], &mut out)?;
        Ok(out)
    }
}

/// Where the }} is that closes this, which may also stand inside a text.
fn close(s: &str) -> Option<usize> {
    let (mut quote, mut before) = (None, ' ');
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q && (before != '\\' || q == '`') => quote = None,
            Some(_) => {}
            None if c == '"' || c == '`' => quote = Some(c),
            None if s[i..].starts_with("}}") => return Some(i),
            None => {}
        }
        before = c;
    }
    None
}

/// Parts up to an `end` or `else`, which stays for the caller.
fn block(it: &mut Tokens) -> Res<Vec<Part>> {
    let mut out = vec![];
    while let Some((code, t)) = it.peek().cloned() {
        if code && (t == "end" || t == "else" || t.starts_with("else ")) {
            break;
        }
        it.next();
        if !code {
            if !t.is_empty() {
                out.push(Part::Text(t));
            }
            continue;
        }
        let (word, more) = t.split_once(char::is_whitespace).unwrap_or((&t, ""));
        match word {
            _ if t.starts_with("/*") => {}
            "if" | "with" => out.push(branch(word, more, it)?),
            "range" => {
                let (names, list) = match more.split_once(":=") {
                    Some((n, l)) => (n.split(',').map(|n| n.trim().to_owned()).collect(), l),
                    None => (vec![], more),
                };
                let (then, other) = (block(it)?, ending(it)?);
                out.push(Part::Range(names, pipeline(list)?, then, other));
            }
            _ if word.starts_with('$') && more.trim_start().starts_with([':', '=']) => out.push(Part::Set(word.into(), pipeline(more.trim_start().trim_start_matches(':').trim_start_matches('='))?)),
            _ => out.push(Part::Value(pipeline(&t)?)),
        }
    }
    Ok(out)
}

fn branch(word: &str, condition: &str, it: &mut Tokens) -> Res<Part> {
    let (condition, then) = (pipeline(condition)?, block(it)?);
    let other = match it.peek() {
        Some((true, t)) if t.starts_with("else ") => {
            let t = t["else ".len()..].trim().to_owned();
            it.next();
            let (word, more) = t.split_once(char::is_whitespace).unwrap_or((&t, ""));
            vec![branch(word, more, it)?]
        }
        _ => ending(it)?,
    };
    Ok(Part::If(condition, then, other, word == "with"))
}

fn ending(it: &mut Tokens) -> Res<Vec<Part>> {
    match it.next() {
        Some((_, t)) if t == "end" => Ok(vec![]),
        Some((_, t)) if t == "else" => {
            let other = block(it)?;
            it.next().filter(|t| t.1 == "end").ok_or("template: a block without {{end}}")?;
            Ok(other)
        }
        _ => Err("template: a block without {{end}}".into()),
    }
}

/// Commands joined with |, each a list of words.
fn pipeline(s: &str) -> Res<Vec<Vec<Word>>> {
    let mut chars = s.trim().char_indices().peekable();
    let (mut out, mut now) = (vec![], vec![]);
    while let Some(&(i, c)) = chars.peek() {
        match c {
            ' ' | '\t' | '\n' => {
                chars.next();
            }
            '|' => {
                chars.next();
                out.push(std::mem::take(&mut now));
            }
            '(' => {
                let (mut depth, mut end) = (0, None);
                for (j, c) in chars.by_ref() {
                    depth += (c == '(') as i32 - (c == ')') as i32;
                    if depth == 0 {
                        end = Some(j);
                        break;
                    }
                }
                now.push(Word::Group(pipeline(&s.trim()[i + 1..end.ok_or("template: ( without )")?])?));
            }
            '"' | '`' => {
                chars.next();
                let (mut text, mut done) = (String::new(), false);
                while let Some((_, d)) = chars.next() {
                    match d {
                        _ if d == c => {
                            done = true;
                            break;
                        }
                        '\\' if c == '"' => text.push(match chars.next().map(|c| c.1) {
                            Some('n') => '\n',
                            Some('t') => '\t',
                            Some(o) => o,
                            None => break,
                        }),
                        d => text.push(d),
                    }
                }
                if !done {
                    return Err("template: a text without its end".into());
                }
                now.push(Word::Text(json!(text)));
            }
            _ => {
                let mut word = String::new();
                while let Some(&(_, c)) = chars.peek().filter(|c| !" \t\n|()".contains(c.1)) {
                    word.push(c);
                    chars.next();
                }
                if word.is_empty() {
                    return Err("template: ) without (".into());
                }
                now.push(if let Ok(n) = serde_json::from_str::<Value>(&word) {
                    Word::Text(n)
                } else if word.starts_with(['.', '$']) {
                    let (from, fields) = word.split_once('.').unwrap_or((&word, ""));
                    Word::Path(from.into(), fields.split('.').filter(|f| !f.is_empty()).map(str::to_owned).collect())
                } else {
                    Word::Name(word)
                });
            }
        }
    }
    out.push(now);
    if out.iter().any(Vec::is_empty) { Err(format!("template: nothing to show in {{{{{s}}}}}").into()) } else { Ok(out) }
}

type Names = Vec<(String, Value)>;

fn run(parts: &[Part], dot: &Value, names: &mut Names, out: &mut String) -> Res<()> {
    for p in parts {
        match p {
            Part::Text(t) => out.push_str(t),
            Part::Value(p) => out.push_str(&plain(&value(p, dot, names)?)),
            Part::Set(name, p) => {
                let v = value(p, dot, names)?;
                names.push((name.clone(), v));
            }
            Part::If(p, then, other, with) => {
                let (v, known) = (value(p, dot, names)?, names.len());
                if truth(&v) { run(then, if *with { &v } else { dot }, names, out)? } else { run(other, dot, names, out)? }
                names.truncate(known);
            }
            Part::Range(vars, p, then, other) => {
                let items: Vec<(Value, Value)> = match value(p, dot, names)? {
                    Value::Array(a) => a.into_iter().enumerate().map(|(i, v)| (json!(i), v)).collect(),
                    Value::Object(o) => o.into_iter().map(|(k, v)| (json!(k), v)).collect(),
                    _ => vec![],
                };
                if items.is_empty() {
                    run(other, dot, names, out)?;
                }
                for (k, v) in items {
                    let known = names.len();
                    match &vars[..] {
                        [one] => names.push((one.clone(), v.clone())),
                        [key, item] => names.extend([(key.clone(), k), (item.clone(), v.clone())]),
                        _ => {}
                    }
                    run(then, &v, names, out)?;
                    names.truncate(known);
                }
            }
        }
    }
    Ok(())
}

fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn value(pipeline: &[Vec<Word>], dot: &Value, names: &Names) -> Res<Value> {
    let mut last = None;
    for command in pipeline {
        let word = |w: &Word| -> Res<Value> {
            match w {
                Word::Text(v) => Ok(v.clone()),
                Word::Group(p) => value(p, dot, names),
                Word::Name(n) => call(n, &[]),
                Word::Path(from, fields) => {
                    let mut v = if from.is_empty() { dot } else { &names.iter().rev().find(|n| n.0 == *from).ok_or_else(|| format!("template: {from} is not known"))?.1 };
                    for f in fields {
                        // Docker's details say Id, while some templates in use say ID.
                        v = match v {
                            Value::Object(o) => match o.get(f).or_else(|| if f == "ID" { o.get("Id") } else { None }) {
                                Some(v) => v,
                                None => return Err(format!("template: there is no {f}").into()),
                            },
                            Value::Null => return Ok(Value::Null),
                            _ => return Err(format!("template: there is no {f}").into()),
                        };
                    }
                    Ok(v.clone())
                }
            }
        };
        let mut args = command[1..].iter().map(word).collect::<Res<Vec<_>>>()?;
        args.extend(last.take());
        last = Some(match &command[0] {
            Word::Name(n) => call(n, &args)?,
            // {{.Label "name"}} in a list of containers
            Word::Path(from, fields) if fields.last().is_some_and(|f| f == "Label") && args.len() == 1 => {
                let all = word(&Word::Path(from.clone(), vec!["Labels".into()]))?;
                let name = plain(&args[0]);
                json!(plain(&all).split(',').find_map(|l| l.split_once('=').filter(|l| l.0 == name).map(|l| l.1.to_owned())).unwrap_or_default())
            }
            first if args.is_empty() => word(first)?,
            _ => return Err("template: only functions take values".into()),
        });
    }
    Ok(last.unwrap_or_default())
}

fn call(name: &str, args: &[Value]) -> Res<Value> {
    let text = |i: usize| args.get(i).map(plain).unwrap_or_default();
    let same = |a: &Value, b: &Value| a == b || a.is_number() && b.is_number() && a.as_f64() == b.as_f64();
    let need = match name {
        "json" | "len" | "upper" | "lower" | "title" | "not" | "eq" | "ne" | "gt" | "lt" | "ge" | "le" | "index" | "printf" | "and" | "or" => 1,
        "join" | "split" => 2,
        "print" | "println" => 0,
        _ => return Err(format!("template: there is no function {name}").into()),
    };
    if args.len() < need {
        return Err(format!("template: {name} needs a value").into());
    }
    let order = || args[0].as_f64().zip(args.get(1).and_then(Value::as_f64)).map_or_else(|| text(0).cmp(&text(1)), |(a, b)| a.total_cmp(&b));
    Ok(match name {
        "json" => json!(args[0].to_string()),
        "len" => json!(match &args[0] {
            Value::Array(a) => a.len(),
            Value::Object(o) => o.len(),
            v => plain(v).len(),
        }),
        "upper" => json!(text(0).to_uppercase()),
        "lower" => json!(text(0).to_lowercase()),
        "title" => json!(text(0).split(' ').map(|w| w.chars().take(1).flat_map(char::to_uppercase).chain(w.chars().skip(1)).collect::<String>()).collect::<Vec<_>>().join(" ")),
        "not" => json!(!truth(&args[0])),
        "and" => args.iter().find(|a| !truth(a)).or(args.last()).cloned().unwrap_or_default(),
        "or" => args.iter().find(|a| truth(a)).or(args.last()).cloned().unwrap_or_default(),
        "eq" => json!(args[1..].iter().any(|a| same(&args[0], a))),
        "ne" => json!(!args[1..].iter().any(|a| same(&args[0], a))),
        "gt" => json!(order().is_gt()),
        "lt" => json!(order().is_lt()),
        "ge" => json!(order().is_ge()),
        "le" => json!(order().is_le()),
        "join" => json!(args[0].as_array().into_iter().flatten().map(plain).collect::<Vec<_>>().join(&text(1))),
        "split" => json!(text(0).split(&text(1)).collect::<Vec<_>>()),
        "index" => {
            let mut v = &args[0];
            for k in &args[1..] {
                v = match k.as_u64() {
                    Some(i) if v.is_array() => v.get(i as usize).ok_or("template: the list is shorter than that")?,
                    _ => v.get(plain(k)).unwrap_or(&Value::Null),
                };
            }
            // A label that is not there is an empty text, not a missing value.
            if v.is_null() && args[0].is_object() { json!("") } else { v.clone() }
        }
        "print" => json!(args.iter().map(plain).collect::<String>()),
        "println" => json!(args.iter().map(plain).collect::<Vec<_>>().join(" ") + "\n"),
        _ => json!(printf(&text(0), &args[1..])),
    })
}

fn printf(format: &str, args: &[Value]) -> String {
    let (mut out, mut args, mut chars) = (String::new(), args.iter(), format.chars().peekable());
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut how = String::new();
        while let Some(c) = chars.next_if(|c| "-+0123456789.#".contains(*c)) {
            how.push(c);
        }
        let kind = chars.next().unwrap_or('%');
        if kind == '%' {
            out.push('%');
            continue;
        }
        let Some(v) = args.next() else { continue };
        let (left, how) = how.strip_prefix('-').map_or((false, how.as_str()), |h| (true, h));
        let (wide, exact) = how.split_once('.').unwrap_or((how, ""));
        let exact = exact.parse::<usize>().ok();
        let text = match kind {
            'q' => format!("{:?}", plain(v)),
            'f' => format!("{:.*}", exact.unwrap_or(6), v.as_f64().unwrap_or(0.0)),
            'x' => v.as_u64().map_or_else(|| plain(v).bytes().map(|b| format!("{b:02x}")).collect(), |n| format!("{n:x}")),
            _ => plain(v).chars().take(exact.unwrap_or(usize::MAX)).collect(),
        };
        let (wide, zeros) = (wide.parse::<usize>().unwrap_or(0), wide.starts_with('0'));
        out += &match (left, zeros) {
            (true, _) => format!("{text:<wide$}"),
            (_, true) => format!("{text:0>wide$}"),
            _ => format!("{text:>wide$}"),
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(t: &str) -> String {
        let v = json!({ "Id": "abc", "State": { "Running": true, "ExitCode": 5 }, "Mounts": [1, 2], "Labels": { "a.b": "c" }, "Names": "x", "Nets": { "n1": { "IP": "1.2" }, "n2": { "IP": "3.4" } }, "Args": ["a", "b"] });
        Template::parse(t).and_then(|t| t.show(&v)).unwrap_or_else(|e| format!("! {e}"))
    }

    #[test]
    fn templates() {
        for (template, wanted) in [
            ("{{.State.ExitCode}} {{ .State.Running }}", "5 true"),
            ("{{len .Mounts}}{{.ID}}", "2abc"),
            ("{{json .Labels}}", r#"{"a.b":"c"}"#),
            ("{{index .Labels \"a.b\"}}|{{index .Labels \"no\"}}|{{index .Args 1}}", "c||b"),
            ("{{range .Nets}}{{.IP}} {{end}}", "1.2 3.4 "),
            ("{{range $k, $v := .Nets}}{{$k}}={{$v.IP}};{{end}}", "n1=1.2;n2=3.4;"),
            ("{{if .State.Running}}up{{else}}down{{end}}", "up"),
            ("{{if eq .State.ExitCode 0}}ok{{else if eq .State.ExitCode 5}}five{{else}}?{{end}}", "five"),
            ("{{with .State}}{{.ExitCode}}{{end}}", "5"),
            ("{{join .Args \",\"}} {{.Names | upper | printf \"%s!\"}}", "a,b X!"),
            ("{{printf \"%.2s|%4d|%-3s|\" .Id 7 \"q\"}}", "ab|   7|q  |"),
            ("{{range .Mounts}}{{.}}{{println}}{{end}}", "1\n2\n"),
            ("a {{- \" b \" -}} c", "a b c"),
            ("{{\"}}\"}}", "}}"),
            ("{{if (and .State.Running (not .Labels))}}1{{end}}", ""),
            ("{{.Args}} {{.Labels}}", "[a b] map[a.b:c]"),
        ] {
            assert_eq!(show(template), wanted, "{template}");
        }
        for bad in ["{{.Nope}}", "{{", "{{if .Id}}", "{{end}}", "{{nope .Id}}", "{{}}", "{{\"a}}", "{{(.Id}}", "{{index .Args 9}}"] {
            assert!(show(bad).starts_with("! "), "{bad}");
        }
    }

    #[test]
    fn lists() {
        let rows = [json!({ "Names": "web", "Status": "Up", "RunningFor": "1 day", "Labels": "a=b,c=d" }), json!({ "Names": "a-long-name", "Status": "Up", "RunningFor": "", "Labels": "" })];
        let columns = [("NAMES", "Names"), ("STATUS", "Status")];
        assert_eq!(list(&rows, &columns, None).unwrap(), "NAMES         STATUS\nweb           Up\na-long-name   Up\n");
        assert_eq!(list(&rows, &columns, Some("{{.Names}}/{{.Label \"c\"}}")).unwrap(), "web/d\na-long-name/\n");
        assert_eq!(list(&rows, &columns, Some("table {{.Status}}\\t{{.RunningFor}}")).unwrap(), "STATUS    RUNNING FOR\nUp        1 day\nUp        \n");
        assert_eq!(list(&[], &columns, Some("table {{.Names}}")).unwrap(), "NAMES\n");
    }
}
