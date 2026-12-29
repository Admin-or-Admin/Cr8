//! Build secrets and SSH agents, handed to our engine before a build.
use crate::{Res, http::*};
use serde_json::json;
use std::collections::HashMap;

/// "id=token,src=token.txt" as the name and what is in it.
fn secret(value: &str) -> Res<(String, Vec<u8>)> {
    let options: HashMap<&str, &str> = value.split(',').filter_map(|o| o.split_once('=')).collect();
    let id = *options.get("id").ok_or("--secret needs an id, like --secret id=token,src=token.txt")?;
    let file = options.get("src").or(options.get("source"));
    let variable = options.get("env").copied().or(file.is_none().then_some(id));
    let data = match (file, variable.and_then(std::env::var_os)) {
        (None, Some(v)) => v.into_encoded_bytes(),
        _ if options.contains_key("env") => return Err(format!("--secret id={id}: the variable {} is not set", options["env"]).into()),
        _ => std::fs::read(file.unwrap_or(&id)).map_err(|e| format!("--secret id={id}: {}: {e}", file.unwrap_or(&id)))?,
    };
    if data.len() > 500 << 10 {
        return Err(format!("--secret id={id} is larger than 500 KB").into());
    }
    Ok((id.into(), data))
}

/// "default" or "name=/path/of/agent.sock" as the name and the agent's socket.
fn agent(value: &str) -> Res<(String, String)> {
    if !cfg!(target_os = "linux") {
        return Err("--ssh only works on Linux so far. Use --secret for a key".into());
    }
    let (id, path) = value.split_once('=').map_or((value, None), |(i, p)| (i, Some(p.to_owned())));
    let path = path.or_else(|| std::env::var("SSH_AUTH_SOCK").ok()).filter(|p| !p.is_empty()).ok_or("--ssh: no SSH agent is running (SSH_AUTH_SOCK is not set)")?;
    let path = std::path::absolute(path)?;
    let info = std::fs::metadata(&path).map_err(|e| format!("--ssh {}: {e}", path.display()))?;
    if info.is_file() || info.is_dir() {
        return Err(format!("--ssh {}: only an agent's socket works, not a key file. Add the key to your agent with ssh-add and use --ssh default", path.display()).into());
    }
    Ok((id.into(), path.to_string_lossy().into_owned()))
}

/// Gives them to the engine. Returns the word that a build shows to get them.
pub async fn hand_over(secrets: &[String], agents: &[String]) -> Res<Option<String>> {
    if secrets.is_empty() && agents.is_empty() {
        return Ok(None);
    }
    let secrets = secrets.iter().map(|s| secret(s)).collect::<Res<HashMap<_, _>>>()?;
    let agents = agents.iter().map(|s| agent(s)).collect::<Res<HashMap<_, _>>>()?;
    let body = json!({ "secrets": secrets, "agents": agents }).to_string();
    let token = json_body(call(hyper::Method::POST, "/_cr8/build-gift", full(body)).await.map_err(|e| format!("this engine takes no secrets for builds: {e}"))?).await?;
    Ok(Some(token["token"].as_str().unwrap_or("").to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_read() {
        assert!(secret("id=a,src=Cargo.toml").unwrap().1.starts_with(b"[package]"));
        assert!(!secret("id=PATH").unwrap().1.is_empty());
        for wrong in ["src=x", "id=a,src=/no/such", "id=a,env=NOT_SET_ANYWHERE"] {
            assert!(secret(wrong).is_err(), "{wrong}");
        }
        assert!(agent("default=/no/such").is_err());
    }
}
