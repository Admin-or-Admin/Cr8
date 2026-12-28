//! Finding Docker's command line tools, which every engine for macOS puts somewhere else.
use crate::platform::home;
use std::path::{Path, PathBuf};

/// Programs started from the Dock, or by an editor or AI tool, do not get the PATH of the terminal.
pub fn path() -> String {
    let now = std::env::var("PATH").unwrap_or_default();
    format!("{now}:/opt/homebrew/bin:/usr/local/bin:{}/.orbstack/bin:/Applications/Docker.app/Contents/Resources/bin", home())
}

/// Homebrew puts Docker's plugins where `docker` does not look. They also work as programs of their own.
/// None when `docker` finds the plugin itself, or when it is not installed.
fn plugin(name: &str) -> Option<PathBuf> {
    let own = [&format!("{}/.docker", home()), "/usr/local/lib/docker", "/usr/local/libexec/docker"];
    if own.iter().any(|d| Path::new(d).join("cli-plugins").join(name).exists()) {
        return None;
    }
    Some(Path::new("/opt/homebrew/lib/docker/cli-plugins").join(name)).filter(|p| p.exists())
}

/// The program and arguments for a docker command that needs a plugin `docker` cannot find.
pub fn plugin_command(args: &[String]) -> Option<(PathBuf, Vec<String>)> {
    let (name, rest) = as_plugin(args)?;
    Some((plugin(name)?, rest))
}

fn as_plugin(args: &[String]) -> Option<(&'static str, Vec<String>)> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (name, skip, build) = match words[..] {
        ["compose", ..] => ("docker-compose", 1, false),
        ["buildx", ..] => ("docker-buildx", 1, false),
        ["build", ..] => ("docker-buildx", 1, true),
        ["image" | "builder", "build", ..] => ("docker-buildx", 2, true),
        _ => return None,
    };
    let build = build.then(|| "build".to_owned());
    Some((name, build.into_iter().chain(args[skip..].iter().cloned()).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_arguments() {
        let run = |line: &str| as_plugin(&line.split(' ').map(str::to_owned).collect::<Vec<_>>()).map(|(name, args)| format!("{name} {}", args.join(" ")));
        assert_eq!(run("compose -f x up").unwrap(), "docker-compose -f x up");
        assert_eq!(run("build -t a .").unwrap(), "docker-buildx build -t a .");
        assert_eq!(run("image build .").unwrap(), "docker-buildx build .");
        assert_eq!(run("buildx ls").unwrap(), "docker-buildx ls");
        assert!(run("image ls").is_none() && run("ps").is_none());
    }
}
