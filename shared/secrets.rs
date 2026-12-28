//! Build secrets and SSH agents, handed to our engine before a build.
use crate::{Res, http::*};
use serde_json::json;
use std::collections::HashMap;

/// Takes --secret and --ssh out of a build command, because Docker's client only accepts them for BuildKit.
/// Returns the rest and what is to be handed to the engine.
fn gifts(args: &[String]) -> Res<(Vec<String>, HashMap<String, Vec<u8>>, HashMap<String, String>)> {
    let (mut rest, mut secrets, mut agents) = (vec![], HashMap::new(), HashMap::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (name, value) = a.split_once('=').map_or((a.as_str(), None), |(n, v)| (n, Some(v.to_owned())));
        if name != "--secret" && name != "--ssh" {
            rest.push(a.clone());
            continue;
        }
        let value = value.or_else(|| it.next().cloned()).ok_or(format!("{name} needs a value"))?;
        if name == "--ssh" {
            let (id, path) = value.split_once('=').map_or((value.clone(), None), |(i, p)| (i.to_owned(), Some(p.to_owned())));
            if cfg!(target_os = "macos") {
                return Err("--ssh does not work on macOS yet. Use --secret for a key".into());
            }
            let path = path.or_else(|| std::env::var("SSH_AUTH_SOCK").ok()).filter(|p| !p.is_empty()).ok_or("--ssh: no SSH agent is running (SSH_AUTH_SOCK is not set)")?;
            let path = std::path::absolute(path)?;
            if !std::os::unix::fs::FileTypeExt::is_socket(&std::fs::metadata(&path).map_err(|e| format!("--ssh {}: {e}", path.display()))?.file_type()) {
                return Err(format!("--ssh {}: only an agent's socket works, not a key file. Add the key to your agent with ssh-add and use --ssh default", path.display()).into());
            }
            agents.insert(id, path.to_string_lossy().into_owned());
            continue;
        }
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
        secrets.insert(id.into(), data);
    }
    Ok((rest, secrets, agents))
}

/// The docker command for what the user typed, with the secrets of a build already with our engine.
pub async fn docker_command(args: &[String]) -> Res<tokio::process::Command> {
    let builds = args[0] == "build" || args.len() > 1 && ["image", "builder"].contains(&args[0].as_str()) && args[1] == "build";
    // An engine that is not ours builds with BuildKit, which has its own way for secrets.
    if builds
        && crate::load_config(&[]).attach.is_empty()
        && let (rest, Some(header)) = hand_over(args).await?
    {
        let mut command = crate::docker_command(&rest);
        let more = std::env::var("DOCKER_CUSTOM_HEADERS").map(|h| format!("{h},{header}")).unwrap_or(header);
        command.env("DOCKER_CUSTOM_HEADERS", more);
        return Ok(command);
    }
    Ok(crate::docker_command(args))
}

/// Hands secrets to the engine before a build. Returns the arguments that are left, and the header that names them.
async fn hand_over(args: &[String]) -> Res<(Vec<String>, Option<String>)> {
    let (rest, secrets, agents) = gifts(args)?;
    if secrets.is_empty() && agents.is_empty() {
        return Ok((rest, None));
    }
    let body = json!({ "secrets": secrets, "agents": agents }).to_string();
    let token = json_body(call(hyper::Method::POST, "/_cr8/build-gift", full(body)).await?).await?;
    Ok((rest, Some(format!("X-Cr8-Build={}", token["token"].as_str().unwrap_or("")))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_leave_the_command() {
        let split = |s: &str| gifts(&s.split(' ').map(str::to_owned).collect::<Vec<_>>());
        let (rest, secrets, agents) = split("build --secret id=a,src=Cargo.toml -t x --secret=id=PATH .").unwrap();
        assert_eq!(rest.join(" "), "build -t x .");
        assert!(secrets["a"].starts_with(b"[package]") && !secrets["PATH"].is_empty() && agents.is_empty());
        for bad in ["build --secret", "build --secret src=x", "build --secret id=a,src=/no/such", "build --secret id=a,env=NOT_SET_ANYWHERE", "build --ssh default=/no/such"] {
            assert!(split(bad).is_err(), "{bad}");
        }
    }
}
