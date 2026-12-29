//! `cr8 mcp`: lets AI tools drive Cr8 over MCP (JSON-RPC, one message per line on stdin and stdout).
//! Few tools with short plain-text answers, so an agent spends its context on the work and not on JSON.
use crate::{Res, http::*, insight};
use http_body_util::BodyExt;
use hyper::Method;
use serde_json::{Value, json};
use std::{
    io::Write,
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, BufReader};

const LIMIT: usize = 12_000;

fn tools() -> Value {
    let id = json!({ "type": "string", "description": "Container name or id" });
    let tool = |name: &str, about: &str, props: Value, required: Value, read_only: bool| json!({ "name": name, "description": about, "inputSchema": { "type": "object", "properties": props, "required": required }, "annotations": { "readOnlyHint": read_only, "destructiveHint": !read_only } });
    json!([
        tool("overview", "All containers with state, health, ports and time to ready. Start here.", json!({}), json!([]), true),
        tool("logs", "Newest log lines of a container, optionally only lines containing some text.", json!({ "container": id, "lines": { "type": "integer", "description": "Default 50" }, "contains": { "type": "string", "description": "Case-insensitive filter over the last 5000 lines" } }), json!(["container"]), true),
        tool("why_slow", "Explains where a container's startup time went and what to change.", json!({ "container": id }), json!(["container"]), true),
        tool("start_and_wait", "Starts (or restarts) a container and returns once it is healthy, or with the log if it fails. Use this instead of polling.", json!({ "container": id, "restart": { "type": "boolean" }, "timeout_seconds": { "type": "integer", "description": "Default 60" } }), json!(["container"]), false),
        tool("cr8", "Runs any cr8 command, which are the same as docker's, and returns its output, e.g. [\"compose\",\"up\",\"-d\"]. No shell, no interactive commands.", json!({ "args": { "type": "array", "items": { "type": "string" } }, "directory": { "type": "string", "description": "Working folder, for compose and build" }, "timeout_seconds": { "type": "integer", "description": "Default 300" } }), json!(["args"]), false),
        tool("disk", "Lists what can be deleted to free space. Deletes nothing.", json!({}), json!([]), true),
        tool("port", "Says what is using or blocking a TCP port on this computer.", json!({ "port": { "type": "integer" } }), json!(["port"]), true),
    ])
}

pub async fn serve() -> Res<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut calls = tokio::task::JoinSet::new();
    while let Some(line) = lines.next_line().await? {
        while calls.try_join_next().is_some() {}
        if !line.trim().is_empty() {
            // Calls run side by side, so one slow wait does not block the others.
            calls.spawn(async move {
                if let Some(answer) = answer(&line).await {
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "{answer}").and_then(|()| out.flush());
                }
            });
        }
    }
    while calls.join_next().await.is_some() {}
    Ok(())
}

async fn answer(line: &str) -> Option<Value> {
    let Ok(msg) = serde_json::from_str::<Value>(line) else {
        return Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "not valid JSON" } }));
    };
    let id = msg.get("id")?.clone(); // no id: a notification, which gets no answer
    let params = &msg["params"];
    let result = match msg["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "cr8", "version": env!("CARGO_PKG_VERSION") },
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let (text, failed) = match run(params["name"].as_str().unwrap_or(""), &params["arguments"]).await {
                Ok(t) => (t, false),
                Err(e) => (e.to_string(), true),
            };
            json!({ "content": [{ "type": "text", "text": shorten(&text) }], "isError": failed })
        }
        other => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("unknown method {other}") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// Keeps the start and the end, where errors usually are.
fn shorten(s: &str) -> String {
    if s.len() <= LIMIT {
        return s.trim_end().into();
    }
    let (head, tail) = (s.floor_char_boundary(LIMIT / 4), s.ceil_char_boundary(s.len() - LIMIT * 3 / 4));
    format!("{}\n[... {} bytes left out ...]\n{}", &s[..head], tail - head, s[tail..].trim_end())
}

async fn run(tool: &str, a: &Value) -> Res<String> {
    let container = || a["container"].as_str().filter(|c| !c.is_empty()).map(enc).ok_or("container is missing");
    match tool {
        "overview" => overview().await,
        "logs" => {
            let want = a["lines"].as_u64().unwrap_or(50) as usize;
            let needle = a["contains"].as_str().unwrap_or("").to_lowercase();
            let text = logs(&container()?, if needle.is_empty() { want } else { 5000 }).await?;
            let hits: Vec<_> = text.lines().filter(|l| l.to_lowercase().contains(&needle)).collect();
            Ok(if hits.is_empty() { "No matching log lines.".into() } else { hits[hits.len().saturating_sub(want)..].join("\n") })
        }
        "why_slow" => Ok(insight::why(a["container"].as_str().ok_or("container is missing")?).await?.text()),
        "start_and_wait" => start_and_wait(&container()?, a["restart"] == true, a["timeout_seconds"].as_u64().unwrap_or(60)).await,
        "cr8" => {
            let args: Vec<String> = serde_json::from_value(a["args"].clone()).map_err(|_| "args must be a list of strings")?;
            let mut cmd = tokio::process::Command::new(crate::me()?);
            cmd.args(&args);
            if let Some(dir) = a["directory"].as_str() {
                cmd.current_dir(dir);
            }
            cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
            crate::platform::hide_window(&mut cmd);
            let limit = a["timeout_seconds"].as_u64().unwrap_or(300);
            let out = tokio::time::timeout(Duration::from_secs(limit), cmd.output()).await.map_err(|_| format!("stopped after {limit} seconds"))??;
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            match out.status.success() {
                true if text.trim().is_empty() => Ok("Done.".into()),
                true => Ok(text),
                false => Err(format!("{text}\n{}", out.status).into()),
            }
        }
        "disk" => Ok(format!("{}\nTo delete, use the cr8 tool, e.g. [\"rm\",NAME] or [\"rmi\",NAME]. Volumes hold user data: ask first.", insight::junk_text(&insight::find_junk(true, true).await?))),
        "port" => crate::port_report(&a["port"].to_string()).await,
        _ => Err(format!("unknown tool {tool:?}").into()),
    }
}

async fn overview() -> Res<String> {
    let (list, ready) = tokio::join!(get("/containers/json?all=1"), insight::ready_times());
    let mut out = String::new();
    for c in list?.as_array().into_iter().flatten() {
        let mut ports: Vec<_> = c["Ports"].as_array().into_iter().flatten().filter_map(|p| Some(format!("{}->{}", p["PublicPort"].as_u64()?, p["PrivatePort"]))).collect();
        ports.sort();
        ports.dedup();
        let ready = c["Id"].as_str().and_then(|id| ready.get(id)).map_or(String::new(), |ms| format!(" | ready in {:.1} s", *ms as f64 / 1000.0));
        out += &format!("{} | {} | {} | {}{ready}\n", c["Names"][0].as_str().unwrap_or("").trim_start_matches('/'), c["Image"].as_str().unwrap_or(""), c["Status"].as_str().unwrap_or(""), if ports.is_empty() { "no ports".into() } else { ports.join(" ") });
    }
    Ok(if out.is_empty() { "No containers.".into() } else { out })
}

async fn logs(id: &str, lines: usize) -> Res<String> {
    let tty = get(&format!("/containers/{id}/json")).await?["Config"]["Tty"] == true;
    let raw = call(Method::GET, &format!("/containers/{id}/logs?stdout=1&stderr=1&tail={lines}"), empty()).await?.into_body().collect().await?.to_bytes();
    Ok(insight::log_text(&raw, tty))
}

async fn start_and_wait(id: &str, restart: bool, timeout: u64) -> Res<String> {
    let t0 = Instant::now();
    post(&format!("/containers/{id}/{}", if restart { "restart" } else { "start" }), Value::Null).await?;
    loop {
        let s = get(&format!("/containers/{id}/json")).await?["State"].clone();
        let took = t0.elapsed().as_secs_f64();
        match s["Health"]["Status"].as_str() {
            _ if s["Running"] != true => return Err(format!("It stopped with exit code {}. Last log lines:\n{}", s["ExitCode"], logs(id, 30).await?).into()),
            Some("healthy") => return Ok(format!("Healthy after {took:.1} s.")),
            Some("unhealthy") => return Err(format!("Unhealthy after {took:.1} s. Last log lines:\n{}", logs(id, 30).await?).into()),
            None | Some("none") if took > 1.0 => return Ok("Running. It has no health check, so Cr8 cannot tell when it is ready.".into()),
            _ if took > timeout as f64 => return Err(format!("Still starting after {timeout} s. Last log lines:\n{}", logs(id, 30).await?).into()),
            _ => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol() {
        crate::runtime().block_on(async {
            let r = answer(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#).await.unwrap();
            assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
            assert!(answer(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await.is_none());
            assert_eq!(answer("{").await.unwrap()["error"]["code"], -32700);
            assert_eq!(answer(r#"{"id":2,"method":"nope"}"#).await.unwrap()["error"]["code"], -32601);
            let r = answer(r#"{"id":3,"method":"tools/call","params":{"name":"logs","arguments":{}}}"#).await.unwrap();
            assert_eq!(r["result"]["isError"], true);
        });
    }

    #[test]
    fn long_output_keeps_both_ends() {
        let s = format!("start{}end", "ü".repeat(LIMIT));
        let short = shorten(&s);
        assert!(short.starts_with("start") && short.ends_with("end") && short.len() < LIMIT + 100);
    }
}
