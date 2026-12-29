//! Works out how a project without a Dockerfile is built and started, by looking at its files the way a person would.
//! `cr8 github run` uses it by itself, and `cr8 init` writes what it finds into the project.
use super::{args, terminal::{self, say}, *};
use crate::Res;
use serde_json::Value;
use std::{io::IsTerminal, path::{Path, PathBuf}};

/// One program of a project, which becomes one service.
pub struct App {
    pub name: String,
    /// Below the project's folder. Empty: that folder itself.
    pub dir: String,
    /// "Node.js", for people.
    pub what: &'static str,
    /// Nothing: it has its own.
    pub dockerfile: Option<String>,
    needs: Vec<&'static Helper>,
}

pub struct Plan {
    pub apps: Vec<App>,
}

/// A database that a program needs beside it, and how the program is told where it is.
struct Helper {
    name: &'static str,
    title: &'static str,
    /// Libraries that speak to it.
    signs: &'static [&'static str],
    image: &'static str,
    data: &'static str,
    /// What it wants to know itself.
    own: &'static [(&'static str, &'static str)],
    health: &'static str,
    env: &'static [(&'static str, &'static str)],
}

// The password is no secret: these databases can only be reached by the project's own containers.
static HELPERS: [Helper; 4] = [
    Helper {
        name: "postgres", title: "PostgreSQL", signs: &["\"pg\"", "\"postgres\"", "psycopg", "asyncpg", "lib/pq", "jackc/pgx", "tokio-postgres", "org.postgresql", "\"pg-promise\""],
        image: "postgres:17-alpine", data: "/var/lib/postgresql/data", own: &[("POSTGRES_USER", "cr8"), ("POSTGRES_PASSWORD", "cr8"), ("POSTGRES_DB", "app")], health: "pg_isready -U cr8 -d app",
        env: &[("DATABASE_URL", "postgresql://cr8:cr8@postgres:5432/app"), ("POSTGRES_URL", "postgresql://cr8:cr8@postgres:5432/app"), ("POSTGRES_HOST", "postgres"), ("POSTGRES_USER", "cr8"), ("POSTGRES_PASSWORD", "cr8"), ("POSTGRES_DB", "app"), ("PGHOST", "postgres"), ("PGUSER", "cr8"), ("PGPASSWORD", "cr8"), ("PGDATABASE", "app"), ("DB_HOST", "postgres"), ("DB_PORT", "5432"), ("DB_USER", "cr8"), ("DB_PASSWORD", "cr8"), ("DB_NAME", "app")],
    },
    Helper {
        name: "mysql", title: "MySQL", signs: &["\"mysql\"", "\"mysql2\"", "pymysql", "mysqlclient", "mysql-connector", "go-sql-driver/mysql"],
        image: "mysql:8.4", data: "/var/lib/mysql", own: &[("MYSQL_USER", "cr8"), ("MYSQL_PASSWORD", "cr8"), ("MYSQL_DATABASE", "app"), ("MYSQL_ROOT_PASSWORD", "cr8")], health: "mysqladmin ping -h 127.0.0.1 -ucr8 -pcr8",
        env: &[("DATABASE_URL", "mysql://cr8:cr8@mysql:3306/app"), ("MYSQL_URL", "mysql://cr8:cr8@mysql:3306/app"), ("MYSQL_HOST", "mysql"), ("MYSQL_USER", "cr8"), ("MYSQL_PASSWORD", "cr8"), ("MYSQL_DATABASE", "app"), ("DB_HOST", "mysql"), ("DB_PORT", "3306"), ("DB_USER", "cr8"), ("DB_PASSWORD", "cr8"), ("DB_NAME", "app")],
    },
    Helper {
        name: "mongo", title: "MongoDB", signs: &["\"mongoose\"", "\"mongodb\"", "pymongo", "mongoengine", "go.mongodb.org"], image: "mongo:8", data: "/data/db", own: &[], health: "mongosh --quiet --eval 'db.runCommand({ping:1}).ok'",
        env: &[("MONGO_URL", "mongodb://mongo:27017/app"), ("MONGO_URI", "mongodb://mongo:27017/app"), ("MONGODB_URI", "mongodb://mongo:27017/app"), ("MONGODB_URL", "mongodb://mongo:27017/app")],
    },
    Helper {
        name: "redis", title: "Redis", signs: &["\"redis\"", "\"ioredis\"", "\"bullmq\"", "redis-py", "\nredis", "go-redis"], image: "redis:8-alpine", data: "/data", own: &[], health: "redis-cli ping",
        env: &[("REDIS_URL", "redis://redis:6379"), ("REDIS_HOST", "redis"), ("REDIS_PORT", "6379")],
    },
];

const SKIPPED: [&str; 18] = ["node_modules", "vendor", "target", "build", "dist", "test", "tests", "example", "examples", "samples", "docs", "doc", "android", "ios", "venv", "__pycache__", "tools", "scripts"];
/// What a project of another kind has in its main folder. The folders below it are then not worth a look.
const OTHER: [&str; 5] = ["CMakeLists.txt", "platformio.ini", "Cargo.toml", "settings.gradle", "settings.gradle.kts"];
/// Folders where a project without anything to build keeps its web page.
const PAGES: [&str; 4] = ["public", "site", "www", "src"];

/// More programs than that are a collection of examples, and not one project.
pub const MOST: usize = 6;

// ---- by the names of the files ----

/// What a folder seems to be, from the names in it. This is all there is to go by before a repository is cloned.
pub fn guess(names: &[&str]) -> Option<&'static str> {
    let has = |n: &str| names.contains(&n);
    let any = |list: &[&str]| list.iter().any(|n| has(n));
    if has("package.json") {
        Some("Node.js")
    } else if any(&["requirements.txt", "pyproject.toml", "Pipfile", "manage.py", "app.py", "main.py"]) {
        Some("Python")
    } else if has("go.mod") {
        Some("Go")
    } else if has("Cargo.toml") && has("src") {
        Some("Rust")
    } else if any(&["composer.json", "index.php"]) {
        Some("PHP")
    } else if has("pom.xml") || (any(&["build.gradle", "build.gradle.kts"]) && has("src")) {
        Some("Java")
    } else if has("index.html") {
        Some("a web page")
    } else if names.iter().any(|n| n.ends_with(".py")) {
        Some("Python") // nothing but scripts
    } else {
        None
    }
}

/// Whether a folder below the main one can hold a program of its own.
pub fn worth_a_look(root: &[&str], dir: &str) -> bool {
    !dir.starts_with('.') && !SKIPPED.contains(&dir.to_lowercase().as_str()) && !OTHER.iter().any(|o| root.contains(o))
}

/// The same for a folder below the main one, where a lone page or script is more often a part of something else.
pub fn guess_below(dir: &str, names: &[&str]) -> Option<&'static str> {
    if names.contains(&"Dockerfile") {
        return Some("a Dockerfile");
    }
    guess(names).filter(|w| match *w {
        "a web page" => PAGES.contains(&dir),
        "Python" => ["requirements.txt", "pyproject.toml", "Pipfile", "manage.py"].iter().any(|n| names.contains(n)),
        "Rust" => false,
        _ => true,
    })
}

// ---- by what is in them ----

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = dir.read_dir().into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    out.sort();
    out
}

/// The program's own source, up to a size that nobody writes by hand.
fn source(dir: &Path, ends: &[&str], depth: usize, out: &mut Vec<(PathBuf, String)>) {
    for n in names(dir) {
        let p = dir.join(&n);
        let Ok(m) = p.symlink_metadata() else { continue };
        if m.is_dir() && depth > 0 && !n.starts_with('.') && !SKIPPED.contains(&n.as_str()) {
            source(&p, ends, depth - 1, out);
        } else if m.is_file() && m.len() < 300_000 && out.len() < 400 && p.extension().is_some_and(|e| ends.iter().any(|x| e == *x)) {
            out.push((p.clone(), read(&p)));
        }
    }
}

/// The port that a program listens on when nobody tells it another one.
fn port_in(text: &str) -> Option<u16> {
    // Everyone puts the spaces somewhere else.
    let text: String = text.to_lowercase().split([' ', '\t']).collect();
    for sign in ["listen(", "port||", "port??", "port',", "port\",", "port')or", "port\")or", "port=", "port:", "0.0.0.0:", "0.0.0.0',", "0.0.0.0\",", "127.0.0.1:", "127.0.0.1',", "127.0.0.1\",", "localhost:", "(\":", "addr:\":"] {
        for (at, _) in text.match_indices(sign) {
            let digits: String = text[at + sign.len()..].trim_start_matches(['"', '\'']).chars().take_while(char::is_ascii_digit).collect();
            if let Ok(p) = digits.parse::<u16>()
                && (p == 80 || p >= 1024)
                && ![5432, 6379, 3306, 27017].contains(&p)
            {
                return Some(p);
            }
        }
    }
    None
}

fn port_of(files: &[(PathBuf, String)]) -> Option<u16> {
    files.iter().find_map(|f| port_in(&f.1))
}

/// The first number in ">=18.2".
fn major(s: &str) -> Option<u32> {
    s.trim_start_matches(|c: char| !c.is_ascii_digit()).split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// A command as a Dockerfile wants it.
fn cmd(line: &str) -> String {
    format!("CMD {}\n", json!(["sh", "-c", line]))
}

fn expose(port: Option<u16>) -> String {
    port.map_or(String::new(), |p| format!("EXPOSE {p}\n"))
}

type Found = Option<(&'static str, String)>;

fn needs(package: &Value, name: &str) -> bool {
    !package["dependencies"][name].is_null() || !package["devDependencies"][name].is_null()
}

/// What a package.json is for, if that needs a screen or a phone.
pub fn not_for_containers(package: &Value) -> Option<&'static str> {
    [("electron", "a desktop program (Electron)"), ("react-native", "a phone app (React Native)"), ("expo", "a phone app (Expo)")].into_iter().find(|(n, _)| needs(package, n)).map(|(_, what)| what)
}

fn node(dir: &Path, has: &dyn Fn(&str) -> bool, helped: bool) -> Res<Found> {
    let v: Value = serde_json::from_str(&read(&dir.join("package.json"))).map_err(|e| format!("package.json cannot be read: {e}"))?;
    let dep = |n: &str| needs(&v, n);
    if let Some(what) = not_for_containers(&v) {
        return Err(format!("this is {what}, which cannot run in a container").into());
    }
    // Development servers, which show a project without a finished build. Each has its own way to be reachable from outside.
    let tools: [(&str, &str, &str, u16); 9] = [
        ("next", "next", "npx next dev -H 0.0.0.0 -p 3000", 3000), ("nuxt", "nuxt", "npx nuxt dev --host 0.0.0.0 --port 3000", 3000), ("astro", "astro", "npx astro dev --host 0.0.0.0 --port 4321", 4321),
        ("vite", "vite", "npx vite --host 0.0.0.0 --port 5173", 5173), ("react-scripts", "react-scripts", "BROWSER=none HOST=0.0.0.0 PORT=3000 npx react-scripts start", 3000), ("ng", "@angular/cli", "npx ng serve --host 0.0.0.0 --port 4200", 4200),
        ("vue-cli-service", "@vue/cli-service", "npx vue-cli-service serve --host 0.0.0.0 --port 8080", 8080), ("gatsby", "gatsby", "npx gatsby develop -H 0.0.0.0 -p 8000", 8000), ("parcel", "parcel", "npx parcel --host 0.0.0.0 --port 1234", 1234),
    ];
    // `script` is only that tool, and not also a server that someone wrote.
    let tool = |script: &str| {
        let first = script.split_whitespace().find(|w| !w.contains('=') && !["cross-env", "npx"].contains(w))?;
        tools.iter().find(|t| t.0 == first && dep(t.1) && !script.contains("&&") && !script.contains('|'))
    };
    let mut files = vec![];
    source(dir, &["js", "ts", "mjs", "cjs", "mts"], 3, &mut files);
    let (start, dev) = (v["scripts"]["start"].as_str().unwrap_or(""), v["scripts"]["dev"].as_str().unwrap_or(""));
    let own = |port: Option<u16>, line: String| (port.unwrap_or(3000), line, true);
    let main = [v["main"].as_str().unwrap_or("").trim_start_matches("./"), "server.js", "index.js", "app.js", "src/index.js", "src/server.js"].into_iter().find(|f| !f.is_empty() && dir.join(f).is_file() && [".listen(", "serve("].iter().any(|s| read(&dir.join(f)).contains(s)));
    let (port, line, server) = if let Some(t) = tool(start).or_else(|| if start.is_empty() { tool(dev) } else { None }) {
        (t.3, t.2.to_owned(), false)
    } else if !start.is_empty() {
        own(port_of(&files), "npm start".into())
    } else if let Some(f) = main {
        own(port_in(&read(&dir.join(f))).or_else(|| port_of(&files)), format!("node {f}"))
    } else if !dev.is_empty() {
        own(port_of(&files), "npm run dev".into())
    } else {
        return Ok(None);
    };
    let wanted = [".nvmrc", ".node-version"].iter().find_map(|f| major(&read(&dir.join(f)))).or_else(|| v["engines"]["node"].as_str().filter(|e| !e.contains('>') && !e.contains('*')).and_then(major)).filter(|n| (12..=24).contains(n)).unwrap_or(22);
    let mut out = format!("FROM node:{wanted}\nWORKDIR /app\n");
    let (locks, install): (&[&str], &str) = if has("pnpm-lock.yaml") {
        (&["pnpm-lock.yaml", "pnpm-workspace.yaml"], "corepack enable && pnpm install")
    } else if has("yarn.lock") {
        (&["yarn.lock", ".yarnrc.yml"], "corepack enable && yarn install")
    } else if has("bun.lock") || has("bun.lockb") {
        (&["bun.lock", "bun.lockb"], "npm install -g bun && bun install")
    } else if has("package-lock.json") {
        (&["package-lock.json"], "npm ci || npm install --legacy-peer-deps")
    } else {
        (&[], "npm install || npm install --legacy-peer-deps")
    };
    // With only these files first, a change to the source does not install everything again. Some need more than that to install.
    let alone = !["preinstall", "install", "postinstall", "prepare"].iter().any(|s| !v["scripts"][s].is_null()) && v["workspaces"].is_null() && !dep("prisma") && !dep("@prisma/client") && !has("patches") && !has("pnpm-workspace.yaml") && !has(".yarn");
    if alone {
        let list: Vec<&str> = ["package.json", ".npmrc"].iter().chain(locks).copied().filter(|f| has(f)).collect();
        out += &format!("COPY {} ./\nRUN {install}\nCOPY . .\n", list.join(" "));
    } else {
        out += &format!("COPY . .\nRUN {install}\n");
    }
    if server && !v["scripts"]["build"].is_null() {
        out += "RUN npm run build\n";
    }
    let schema = read(&dir.join("prisma/schema.prisma"));
    // Fills an empty database of ours with tables. Never someone's real one.
    let line = if schema.contains("\"sqlite\"") || (helped && !schema.is_empty()) { format!("npx prisma db push && {line}") } else { line };
    out += &format!("ENV HOST=0.0.0.0 PORT={port}\nEXPOSE {port}\n{}", cmd(&line));
    Ok(Some(("Node.js", out)))
}

fn python(dir: &Path, has: &dyn Fn(&str) -> bool, real: bool) -> Res<Found> {
    let mut files = vec![];
    source(dir, &["py"], 2, &mut files);
    let all = files.iter().map(|f| f.1.as_str()).collect::<Vec<_>>().join("\n");
    let uses = |m: &str| all.lines().any(|l| { let l = l.trim_start(); [format!("import {m}"), format!("from {m}")].iter().any(|s| l.strip_prefix(s.as_str()).is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric() || c == '_'))) });
    let mut more: Vec<&str> = vec![];
    let install = if has("requirements.txt") {
        "COPY requirements.txt ./\nRUN pip install --no-cache-dir -r requirements.txt\n".to_owned()
    } else if has("poetry.lock") {
        "COPY . .\nRUN pip install --no-cache-dir poetry && poetry config virtualenvs.create false && poetry install --no-root\n".into()
    } else if has("Pipfile") {
        "COPY . .\nRUN pip install --no-cache-dir pipenv && pipenv install --system --skip-lock\n".into()
    } else if has("pyproject.toml") {
        // Only what it needs. The program itself runs from its folder.
        "COPY pyproject.toml ./\nRUN python -c \"import tomllib; print('\\n'.join(tomllib.load(open('pyproject.toml', 'rb')).get('project', {}).get('dependencies', [])))\" > /tmp/needs.txt && pip install --no-cache-dir -r /tmp/needs.txt\n".into()
    } else {
        // Nobody wrote down what it needs, so what it imports has to do.
        more.extend([("flask", "flask"), ("fastapi", "fastapi"), ("django", "django"), ("streamlit", "streamlit"), ("gradio", "gradio"), ("dash", "dash"), ("requests", "requests"), ("numpy", "numpy"), ("pandas", "pandas"), ("matplotlib", "matplotlib"), ("sklearn", "scikit-learn"), ("scipy", "scipy"), ("PIL", "pillow"), ("cv2", "opencv-python-headless"), ("bs4", "beautifulsoup4"), ("dotenv", "python-dotenv"), ("yaml", "pyyaml"), ("aiohttp", "aiohttp"), ("httpx", "httpx"), ("sqlalchemy", "sqlalchemy"), ("flask_cors", "flask-cors"), ("flask_sqlalchemy", "flask-sqlalchemy"), ("redis", "redis"), ("psycopg2", "psycopg2-binary"), ("pymongo", "pymongo"), ("openai", "openai")].iter().filter(|m| uses(m.0)).map(|m| m.1));
        String::new()
    };
    if ["tkinter", "pygame", "PyQt5", "PyQt6", "PySide6", "turtle"].iter().any(|m| uses(m)) {
        return Err("this is a program with a window of its own, which cannot run in a container".into());
    }
    if all.contains("VideoCapture(0") {
        return Err("this program uses the camera, which a container cannot reach".into());
    }
    // The file that makes `name = Flask(`, as a module, and that name.
    let made = |class: &str| {
        files.iter().find_map(|(p, t)| {
            let name = t.lines().find_map(|l| { let (n, r) = l.split_once('=')?; (r.trim_start().trim_start_matches("fastapi.").trim_start_matches("flask.").starts_with(class) && !l.starts_with(' ')).then(|| n.split(':').next().unwrap_or(n).trim().to_owned()) })?;
            Some((p.strip_prefix(dir).ok()?.with_extension("").iter().map(|c| c.to_string_lossy()).collect::<Vec<_>>().join("."), name))
        })
    };
    let script = ["main.py", "app.py", "server.py", "run.py", "src/main.py", "src/app.py"].iter().map(|s| s.to_string()).find(|f| dir.join(f).is_file()).or_else(|| {
        let mut own = files.iter().filter(|(p, t)| p.parent() == Some(dir) && t.contains("__main__"));
        own.next().filter(|_| own.next().is_none()).and_then(|(p, _)| Some(p.file_name()?.to_string_lossy().into_owned()))
    });
    let (port, line) = if has("manage.py") {
        // Makes the tables. Not when its settings lead to a real database.
        (Some(8000), format!("{}python manage.py runserver 0.0.0.0:8000", if real { "" } else { "python manage.py migrate --noinput; " }))
    } else if let Some((module, name)) = made("FastAPI(") {
        more.push("uvicorn");
        (Some(8000), format!("python -m uvicorn {module}:{name} --host 0.0.0.0 --port 8000"))
    } else if let Some((module, _)) = made("Flask(") {
        (Some(5000), format!("python -m flask --app {module} run --host 0.0.0.0 --port 5000"))
    } else if let Some(f) = files.iter().find(|_| uses("streamlit")).and(files.iter().find(|f| f.1.contains("streamlit"))) {
        (Some(8501), format!("python -m streamlit run {} --server.address 0.0.0.0 --server.port 8501 --server.headless true", quoted(&f.0.strip_prefix(dir)?.to_string_lossy())))
    } else if let Some(f) = script {
        let f = quoted(&f);
        if uses("gradio") { (Some(7860), format!("python {f}")) } else if uses("dash") { (Some(8050), format!("python {f}")) } else { (port_of(&files).filter(|_| ["http.server", "socketserver", "aiohttp", "tornado", "bottle", "sanic", "socket", "uvicorn", "flask", "cherrypy"].iter().any(|m| uses(m))), format!("python {f}")) }
    } else {
        return Ok(None);
    };
    let wanted = Some(read(&dir.join(".python-version"))).filter(|v| v.starts_with("3.")).map(|v| v.trim().split('.').take(2).collect::<Vec<_>>().join(".")).filter(|v| v[2..].parse::<u32>().is_ok()).unwrap_or("3.12".into());
    let mut out = format!("FROM python:{wanted}\nWORKDIR /app\n{install}");
    more.sort_unstable();
    if !more.is_empty() {
        out += &format!("RUN pip install --no-cache-dir {}\n", more.join(" "));
    }
    out += &format!("COPY . .\nENV PYTHONUNBUFFERED=1 HOST=0.0.0.0 GRADIO_SERVER_NAME=0.0.0.0{}\n{}{}", port.map_or(String::new(), |p| format!(" PORT={p}")), expose(port), cmd(&line));
    Ok(Some(("Python", out)))
}

fn quoted(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c)) { s.into() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

fn go(dir: &Path) -> Found {
    let mut files = vec![];
    source(dir, &["go"], 3, &mut files);
    let mut mains: Vec<PathBuf> = files.iter().filter(|(p, t)| t.lines().any(|l| l.trim() == "package main") && !p.to_string_lossy().ends_with("_test.go")).filter_map(|(p, _)| Some(p.parent()?.strip_prefix(dir).ok()?.to_owned())).collect();
    mains.sort_by_key(|p| (p.iter().count(), !p.ends_with("server"), p.clone()));
    let main = mains.first()?.iter().map(|c| c.to_string_lossy()).collect::<Vec<_>>().join("/");
    let port = port_of(&files);
    let env = port.map_or(String::new(), |p| format!("ENV PORT={p}\n"));
    Some(("Go", format!("FROM golang:1-alpine AS build\nWORKDIR /src\nCOPY . .\nENV CGO_ENABLED=0\nRUN go build -o /program {}\n\nFROM alpine:3.25\nRUN apk add --no-cache ca-certificates tzdata\nWORKDIR /app\nCOPY . .\nCOPY --from=build /program /usr/local/bin/program\n{env}{}CMD [\"program\"]\n", quoted(&format!("./{main}")), expose(port))))
}

fn rust(dir: &Path) -> Found {
    if !dir.join("src/main.rs").is_file() {
        return None;
    }
    let mut files = vec![];
    source(&dir.join("src"), &["rs"], 3, &mut files);
    let port = port_of(&files).or_else(|| files.iter().find_map(|f| { let at = f.1.find("[0, 0, 0, 0], ")?; major(&f.1[at + 14..])?.try_into().ok() }));
    Some(("Rust", format!("FROM rust:1 AS build\nWORKDIR /src\nCOPY . .\nRUN cargo install --path . --root /out\n\nFROM debian:stable-slim\nRUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3t64 && rm -rf /var/lib/apt/lists/*\nWORKDIR /app\nCOPY . .\nCOPY --from=build /out/bin/ /usr/local/bin/\n{}CMD [\"sh\", \"-c\", \"exec $(ls /usr/local/bin/* | head -n 1)\"]\n", expose(port))))
}

fn php(dir: &Path, has: &dyn Fn(&str) -> bool) -> Found {
    let web = ["public", "web", "htdocs", ""].into_iter().find(|d| dir.join(d).join("index.php").is_file())?;
    let packages = if has("composer.json") { "COPY --from=composer:2 /usr/bin/composer /usr/bin/composer\nRUN apt-get update && apt-get install -y --no-install-recommends git unzip && composer install --no-interaction --ignore-platform-reqs\n" } else { "" };
    Some(("PHP", format!("FROM php:8.4-cli\nRUN docker-php-ext-install pdo_mysql mysqli\nWORKDIR /app\nCOPY . .\n{packages}EXPOSE 8000\nCMD [\"php\", \"-S\", \"0.0.0.0:8000\", \"-t\", {}]\n", json!(if web.is_empty() { "." } else { web }))))
}

fn java(dir: &Path, has: &dyn Fn(&str) -> bool) -> Res<Found> {
    let maven = has("pom.xml");
    let text = read(&dir.join(if maven { "pom.xml" } else if has("build.gradle") { "build.gradle" } else { "build.gradle.kts" }));
    if text.contains("com.android") {
        return Err("this is an Android app, which cannot run in a container".into());
    }
    if !text.contains("spring-boot") {
        return Ok(None);
    }
    let (image, build, jar) = if maven { ("maven:3-eclipse-temurin-21", "mvn -q -DskipTests package", "target") } else { ("gradle:8-jdk21", "gradle bootJar --no-daemon", "build/libs") };
    let mut files = vec![];
    source(&dir.join("src"), &["properties", "yml", "yaml"], 4, &mut files);
    let port = port_of(&files).unwrap_or(8080);
    Ok(Some(("Java", format!("FROM {image} AS build\nWORKDIR /src\nCOPY . .\nRUN {build} && cp $(ls {jar}/*.jar | grep -v plain | head -n 1) /app.jar\n\nFROM eclipse-temurin:21-jre\nCOPY --from=build /app.jar /app.jar\nEXPOSE {port}\nCMD [\"java\", \"-jar\", \"/app.jar\"]\n"))))
}

/// The Dockerfile for one folder. An error says why it can never run.
fn folder(dir: &Path, helped: bool, real: bool) -> Res<Found> {
    let names = names(dir);
    let has = |n: &str| names.iter().any(|x| x == n);
    // Heroku and others read this file: a line with "web:" says how to start it.
    let web = read(&dir.join("Procfile")).lines().find_map(|l| l.strip_prefix("web:").map(|c| c.trim().to_owned())).filter(|c| !c.is_empty());
    let found = match guess(&names.iter().map(String::as_str).collect::<Vec<_>>()) {
        Some("Node.js") => node(dir, &has, helped)?,
        Some("Go") => go(dir),
        Some("Rust") => rust(dir),
        Some("PHP") => php(dir, &has),
        Some("Java") => java(dir, &has)?,
        Some("Python") => python(dir, &has, real)?,
        _ => None,
    };
    if let (Some((what @ ("Node.js" | "Python"), text)), Some(web)) = (&found, &web) {
        let port = text.lines().find_map(|l| l.strip_prefix("EXPOSE ")?.parse().ok()).unwrap_or(8000);
        let kept: String = text.lines().filter(|l| !l.starts_with("CMD ") && !l.starts_with("EXPOSE ")).map(|l| format!("{l}\n")).collect();
        return Ok(Some((what, format!("{kept}ENV PORT={port}\nEXPOSE {port}\n{}", cmd(web)))));
    }
    if found.is_some() {
        return Ok(found);
    }
    let other = OTHER.iter().any(|o| has(o));
    let page = [""].into_iter().chain(PAGES).filter(|d| d.is_empty() || !other).find(|d| dir.join(d).join("index.html").is_file());
    Ok(page.map(|d| ("a web page", format!("FROM nginx:alpine\nCOPY {} /usr/share/nginx/html/\nEXPOSE 80\n", if d.is_empty() { "." } else { d }))))
}

/// Settings in .env that lead somewhere else than this computer: somebody has set that up, and it is what counts.
fn set_up(dir: &Path, names: &[(&str, &str)]) -> bool {
    read(&dir.join(".env")).lines().filter_map(|l| l.trim().trim_start_matches("export ").split_once('=')).any(|(k, v)| {
        let v = v.trim().trim_matches(['"', '\'']);
        names.iter().any(|n| n.0 == k.trim() && (n.0.ends_with("HOST") || n.0.ends_with("URL") || n.0.ends_with("URI"))) && !v.is_empty() && !["localhost", "127.0.0.1", "example"].iter().any(|h| v.contains(h))
    })
}

fn helpers(dir: &Path) -> Vec<&'static Helper> {
    // A line break in front, so that the first name in a list is found like all others.
    let lists: String = ["package.json", "requirements.txt", "pyproject.toml", "Pipfile", "go.mod", "Cargo.toml", "pom.xml", "build.gradle", "build.gradle.kts"].iter().map(|f| format!("\n{}", read(&dir.join(f)))).collect::<String>().to_lowercase();
    HELPERS.iter().filter(|h| h.signs.iter().any(|s| lists.contains(s)) && !set_up(dir, h.env)).collect()
}

/// Everything that can run in a project: its main folder, or else the folders in it.
pub fn look(dir: &Path) -> Res<Option<Plan>> {
    let mut apps = vec![];
    let real = |d: &Path| HELPERS.iter().any(|h| set_up(d, h.env));
    let mut problem = None;
    let here = helpers(dir);
    match folder(dir, !here.is_empty(), real(dir)) {
        Ok(Some((what, text))) => {
            apps.push(App { name: "app".into(), dir: String::new(), what, dockerfile: Some(text), needs: here });
        }
        Ok(None) => {
            let root = names(dir);
            let root: Vec<&str> = root.iter().map(String::as_str).collect();
            for n in root.iter().filter(|n| dir.join(n).is_dir() && worth_a_look(&root, n)) {
                let sub = dir.join(n);
                let inside = names(&sub);
                let inside: Vec<&str> = inside.iter().map(String::as_str).collect();
                let near = helpers(&sub);
                let (what, dockerfile) = match guess_below(n, &inside) {
                    None => continue,
                    Some("a Dockerfile") => ("a Dockerfile", None),
                    Some(_) => match folder(&sub, !near.is_empty(), real(&sub)) {
                        Ok(Some((what, text))) => (what, Some(text)),
                        Ok(None) => continue,
                        Err(e) => {
                            problem = Some(e);
                            continue;
                        }
                    },
                };
                let name: String = n.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
                apps.push(App { name: name.trim_matches('-').to_owned(), dir: n.to_string(), what, dockerfile, needs: near });
            }
        }
        Err(e) => problem = Some(e),
    }
    if apps.is_empty() || apps.len() > MOST {
        return problem.map_or(Ok(None), Err);
    }
    Ok(Some(Plan { apps }))
}

/// What an image should not get. Secrets of the project stay out of a web page.
pub fn ignored(app: &App) -> &'static str {
    if app.what == "a web page" { ".git\n.env*\nnode_modules\nDockerfile*\ncompose.yaml\n" } else { ".git\nnode_modules\n**/node_modules\n.venv\nvenv\n__pycache__\ntarget\n.next\n" }
}

impl Plan {
    /// One that has its own Dockerfile.
    pub fn plain() -> Plan {
        Plan { apps: vec![App { name: "app".into(), dir: String::new(), what: "a Dockerfile", dockerfile: None, needs: vec![] }] }
    }

    /// The databases of all programs, each once.
    fn helpers(&self) -> Vec<&'static Helper> {
        HELPERS.iter().filter(|h| self.apps.iter().any(|a| a.needs.iter().any(|n| n.name == h.name))).collect()
    }

    /// "Node.js in server, Python in worker, with PostgreSQL"
    pub fn about(&self) -> String {
        let apps: Vec<String> = self.apps.iter().map(|a| if a.dir.is_empty() { a.what.to_owned() } else { format!("{} in {}", a.what, a.dir) }).collect();
        let with: Vec<&str> = self.helpers().iter().map(|h| h.title).collect();
        format!("{}{}", apps.join(", "), if with.is_empty() { String::new() } else { format!(", with {}", with.join(" and ")) })
    }

    /// The compose file. `place`: the project's folder, or "." when the file is in there. `dockerfile`: where an app's is, if
    /// not in its folder. `ports`: for each app, on this computer and inside.
    pub fn compose(&self, place: &str, dockerfile: impl Fn(&App) -> Option<String>, ports: &[Vec<(u16, u16)>]) -> String {
        // Text in quotes is the same in YAML as in JSON. A compose file may not use $ for itself.
        let q = |s: &str| json!(s.replace('$', "$$")).to_string();
        let mut out = "services:\n".to_owned();
        for (i, a) in self.apps.iter().enumerate() {
            let context = if a.dir.is_empty() { place.to_owned() } else { format!("{}/{}", place.trim_end_matches('/'), a.dir) };
            out += &format!("  {}:\n    build:\n      context: {}\n", a.name, q(&context));
            if let Some(f) = dockerfile(a) {
                out += &format!("      dockerfile: {}\n", q(&f));
            }
            if let Some(list) = ports.get(i).filter(|l| !l.is_empty()) {
                // Only for this computer: nobody has said that others may see it.
                out += "    ports: # on this computer only; without 127.0.0.1 also for others\n";
                list.iter().for_each(|(host, inside)| out += &format!("      - \"127.0.0.1:{host}:{inside}\"\n"));
            }
            if !a.needs.is_empty() {
                out += "    environment:\n";
                let mut seen = vec![];
                for (k, v) in a.needs.iter().flat_map(|h| h.env) {
                    if !seen.contains(k) {
                        seen.push(k);
                        out += &format!("      {k}: {}\n", q(v));
                    }
                }
                out += "    depends_on:\n";
                a.needs.iter().for_each(|h| out += &format!("      {}: {{condition: service_healthy}}\n", h.name));
            }
        }
        let helpers = self.helpers();
        for h in &helpers {
            out += &format!("  {}:\n    image: {}\n", h.name, h.image);
            if !h.own.is_empty() {
                out += "    environment:\n";
                h.own.iter().for_each(|(k, v)| out += &format!("      {k}: {v}\n"));
            }
            out += &format!("    volumes: [\"{0}:{1}\"]\n    healthcheck:\n      test: {2}\n      interval: 2s\n      retries: 60\n", h.name, h.data, json!(["CMD-SHELL", h.health]));
        }
        if !helpers.is_empty() {
            out += "volumes:\n";
            helpers.iter().for_each(|h| out += &format!("  {}:\n", h.name));
        }
        out
    }
}

/// `cr8 init`: writes a Dockerfile and a compose file for a project that has none.
pub async fn init(args: &[String]) -> Res<u8> {
    let a = args::read("init", args, &[",print", "y,yes"], true)?;
    no_more(&a, 1)?;
    let dir = containers::whole_path(Path::new(a.rest.first().map_or(".", String::as_str)))?;
    if !dir.is_dir() {
        return Err(format!("{} is not a folder", dir.display()).into());
    }
    let plan = look(&dir)?.ok_or("nothing here that Cr8 knows how to build. It knows Node.js, Python, Go, Rust, PHP, Java with Spring Boot, and web pages")?;
    let mut files = vec![];
    let mut ports = vec![];
    for app in &plan.apps {
        let port: Option<u16> = app.dockerfile.as_deref().and_then(|t| t.lines().find_map(|l| l.strip_prefix("EXPOSE ")?.parse().ok()));
        ports.push(port.map(|p| (if p < 1024 { p + 8000 } else { p }, p)).into_iter().collect());
        if let Some(t) = &app.dockerfile {
            files.push((dir.join(&app.dir).join("Dockerfile"), format!("# Made by `cr8 init`. It is yours now: change what you like.\n{t}")));
            if !dir.join(&app.dir).join(".dockerignore").exists() {
                files.push((dir.join(&app.dir).join(".dockerignore"), ignored(app).to_owned()));
            }
        }
    }
    files.push((dir.join("compose.yaml"), plan.compose(".", |_| None, &ports)));
    if let Some((f, _)) = files.iter().find(|f| f.0.exists()) {
        return Err(format!("{} is there already, and Cr8 does not write over it", f.display()).into());
    }
    if ["docker-compose.yml", "docker-compose.yaml", "compose.yml"].iter().any(|f| dir.join(f).exists()) {
        return Err("this project has a compose file already. Start it with: cr8 compose up".into());
    }
    if a.on("print") || !a.on("yes") {
        say(&format!("Found {}.", plan.about()));
        files.iter().for_each(|(f, t)| say(&format!("\n---- {} ----\n{}", f.strip_prefix(&dir).unwrap_or(f).display(), t.trim_end())));
    }
    if a.on("print") {
        return Ok(0);
    }
    if !a.on("yes") {
        if !std::io::stdin().is_terminal() {
            return Err("say --yes to write these files".into());
        }
        if !terminal::ask("\nWrite these files?") {
            return Ok(1);
        }
    }
    for (f, t) in &files {
        // Never over something that appeared meanwhile.
        std::io::Write::write_all(&mut std::fs::File::create_new(f).map_err(|e| format!("{}: {e}", f.display()))?, t.as_bytes())?;
    }
    say(&format!("Wrote {}. Start it with: cr8 compose up", files.iter().map(|f| f.0.strip_prefix(&dir).unwrap_or(&f.0).display().to_string()).collect::<Vec<_>>().join(", ")));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder with these files, and what is found in it.
    fn found(name: &str, files: &[(&str, &str)]) -> Res<Option<Plan>> {
        let dir = std::env::temp_dir().join(format!("cr8-detect-{}-{name}", std::process::id()));
        // Another test changes the umask for a moment, and a folder made just then cannot be used.
        let make = || files.iter().try_for_each(|(f, t)| std::fs::create_dir_all(dir.join(f).parent().unwrap()).and_then(|()| std::fs::write(dir.join(f), t)));
        for _ in 0..100 {
            let _ = std::fs::remove_dir_all(&dir);
            if make().is_ok() {
                break;
            }
        }
        let out = look(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        out
    }

    #[test]
    fn programs() {
        for (name, files, wanted) in [
            ("express", &[("package.json", r#"{"scripts":{"start":"node server.js","build":"tsc"},"dependencies":{"express":"4"}}"#), ("server.js", "app.listen(process.env.PORT || 4000)"), ("package-lock.json", "{}")][..], &["FROM node:22", "COPY package.json package-lock.json ./", "RUN npm run build", "EXPOSE 4000", "npm start"][..]),
            ("vite", &[("package.json", r#"{"scripts":{"dev":"vite"},"devDependencies":{"vite":"6"},"engines":{"node":"20.x"}}"#), ("index.html", "")], &["FROM node:20", "EXPOSE 5173", "npx vite --host 0.0.0.0"]),
            ("bare", &[("package.json", "{}"), ("index.js", "http.createServer(f).listen(8123)")], &["EXPOSE 8123", "node index.js"]),
            ("fastapi", &[("requirements.txt", "fastapi"), ("src/api.py", "from fastapi import FastAPI\napi = FastAPI()\n")], &["-r requirements.txt", "pip install --no-cache-dir uvicorn", "uvicorn src.api:api"]),
            ("flask", &[("web.py", "from flask import Flask\nimport requests\napp = Flask(__name__)\n")], &["pip install --no-cache-dir flask requests", "flask --app web run", "EXPOSE 5000"]),
            ("django", &[("manage.py", "import django"), ("requirements.txt", "django")], &["migrate --noinput", "runserver 0.0.0.0:8000"]),
            ("procfile", &[("requirements.txt", "gunicorn"), ("app.py", "x"), ("Procfile", "worker: y\nweb: gunicorn app:x -b 0.0.0.0:$PORT\n")], &["gunicorn app:x -b 0.0.0.0:$PORT", "ENV PORT=8000"]),
            ("go", &[("go.mod", "module x"), ("cmd/server/main.go", "package main\nfunc main() { http.ListenAndServe(\":9090\", nil) }")], &["go build -o /program ./cmd/server", "EXPOSE 9090"]),
            ("rust", &[("Cargo.toml", ""), ("src/main.rs", "bind(\"0.0.0.0:7000\")")], &["cargo install", "EXPOSE 7000"]),
            ("php", &[("public/index.php", ""), ("composer.json", "{}")], &["composer install", "\"public\""]),
            ("java", &[("pom.xml", "spring-boot"), ("src/main/resources/application.properties", "server.port=8085")], &["mvn", "EXPOSE 8085"]),
            ("page", &[("index.html", "")], &["FROM nginx", "EXPOSE 80"]),
            ("library", &[("package.json", r#"{"main":"index.js"}"#), ("index.js", "module.exports = 1"), ("index.html", "")], &["FROM nginx"]),
        ] {
            let plan = found(name, files).unwrap().unwrap_or_else(|| panic!("{name}: nothing"));
            let text = plan.apps[0].dockerfile.clone().unwrap();
            for w in wanted {
                assert!(text.contains(w), "{name}: no {w:?} in\n{text}");
            }
        }
        // A script that only prints has no port.
        assert!(!found("script", &[("main.py", "print(1)")]).unwrap().unwrap().apps[0].dockerfile.as_ref().unwrap().contains("EXPOSE"));
    }

    #[test]
    fn what_cannot_run() {
        for (name, files) in [("electron", &[("package.json", r#"{"devDependencies":{"electron":"30"}}"#)][..]), ("android", &[("build.gradle", "com.android.application"), ("src/x", "")]), ("window", &[("main.py", "import tkinter")]), ("camera", &[("main.py", "cv2.VideoCapture(0)")])] {
            assert!(found(name, files).is_err_and(|e| ["cannot run in a container", "a container cannot reach"].iter().any(|w| e.to_string().contains(w))), "{name}");
        }
        assert!(found("firmware", &[("CMakeLists.txt", ""), ("web/package.json", "{\"scripts\":{\"start\":\"node x\"}}")]).unwrap().is_none());
        assert!(found("nothing", &[("README.md", "")]).unwrap().is_none());
    }

    #[test]
    fn with_a_database() {
        let server = r#"{"scripts":{"start":"node i.js"},"dependencies":{"pg":"8","redis":"5"}}"#;
        let p = found("parts", &[("server/package.json", server), ("client/package.json", r#"{"scripts":{"dev":"vite"},"devDependencies":{"vite":"6"}}"#), ("docs/index.html", ""), ("Jobs Old/Dockerfile", "")]).unwrap().unwrap();
        assert_eq!(p.about(), "a Dockerfile in Jobs Old, Node.js in client, Node.js in server, with PostgreSQL and Redis");
        let text = p.compose("/p/a$b", |a| Some(format!("/f/{}", a.name)), &[vec![], vec![(5174, 5173)], vec![]]);
        let v = compose::parsed(&text).unwrap();
        assert_eq!((v["services"]["jobs-old"]["build"]["context"].as_str(), v["services"]["client"]["ports"][0].as_str()), (Some("/p/a$$b/Jobs Old"), Some("127.0.0.1:5174:5173")));
        assert_eq!((v["services"]["server"]["environment"]["DATABASE_URL"].as_str(), v["services"]["postgres"]["volumes"][0].as_str()), (Some("postgresql://cr8:cr8@postgres:5432/app"), Some("postgres:/var/lib/postgresql/data")));
        assert!(v["services"]["client"]["environment"].is_null() && v["services"]["client"]["depends_on"].is_null());
        // Settings for this computer are a sample. Those for another one count.
        let with = |env: &str| found("env", &[("package.json", server), (".env", env)]).unwrap().unwrap().about();
        assert_eq!((with("DATABASE_URL=postgres://a@localhost/x"), with("DATABASE_URL=\"postgres://a@db.my.org/x\"")), ("Node.js, with PostgreSQL and Redis".into(), "Node.js, with Redis".into()));
    }

    #[test]
    fn ports() {
        for (text, wanted) in [("app.listen(3000)", Some(3000)), ("const port = process.env.PORT || 8080", Some(8080)), ("int(os.environ.get('PORT', 5001))", Some(5001)), ("PORT ?? '4000'", Some(4000)), ("postgres://localhost:5432", None), ("listen(server)", None), ("listen(process.env.PORT||4000)", Some(4000)), ("http.ListenAndServe(\":8081\", nil)", Some(8081)), ("port = 22", None)] {
            assert_eq!(port_in(text), wanted, "{text}");
        }
    }
}
