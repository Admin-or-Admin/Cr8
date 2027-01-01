//! `cr8 debug` and `cr8 shell`: a shell for every container, also for those whose image has none.
use super::{args, containers, terminal::say, *};
use crate::Res;

const USAGE: &str = "Usage: cr8 debug [OPTIONS] CONTAINER [COMMAND...]

  Opens a shell with tools beside a running container, for images that have none. It sees the container's processes and network, and
  its files are in /proc/1/root, where it starts. The container itself is not changed, unless you change its files.

      --image IMAGE     where the tools come from. Without this alpine, where `apk add` gets more of them
  -e, --env A=B         a variable for the shell

  cr8 shell CONTAINER   the container's own shell, or this one when it has none";
const TOOLS: &str = "alpine:3.25";

pub async fn debug(args: &[String]) -> Res<u8> {
    let a = args::read("debug", args, &[",image=", "e,env=", "i,interactive", "t,tty", "h,help"], false)?;
    if a.on("help") {
        say(USAGE);
        return Ok(0);
    }
    let (name, command) = a.rest.split_first().ok_or("which container? For example: cr8 debug web")?;
    beside(name, command, a.get("image").unwrap_or(TOOLS), &a.all("env")).await
}

pub async fn shell(args: &[String]) -> Res<u8> {
    let a = args::read("shell", args, &["h,help"], true)?;
    if a.on("help") {
        say(USAGE);
        return Ok(0);
    }
    let [name] = &a.rest[..] else { return Err("which container? For example: cr8 shell web".into()) };
    let c = running(name).await?;
    let own: &[&str] = if c["Platform"] == "windows" { &["cmd"] } else { &["bash", "sh"] };
    for s in own {
        let test: &[&str] = if *s == "cmd" { &["cmd", "/c", "exit"] } else { &[s, "-c", ":"] };
        if containers::feed(name, test, "", b"").await.is_ok() {
            return containers::exec(&[if at_terminal() { "-it" } else { "-i" }, name, s].map(str::to_owned)).await;
        }
    }
    eprintln!("{name} has no shell of its own, so this one is beside it. See: cr8 debug --help");
    beside(name, &[], TOOLS, &[]).await
}

fn at_terminal() -> bool {
    std::io::IsTerminal::is_terminal(&std::io::stdin()) && std::io::IsTerminal::is_terminal(&std::io::stdout())
}

async fn running(name: &str) -> Res<Value> {
    let c = get(&format!("/containers/{}/json", enc(name))).await?;
    if c["State"]["Running"] != true {
        return Err(format!("{name} is not running. What it said last: cr8 logs {name}. Its files: cr8 cp {name}:/PATH .").into());
    }
    if c["State"]["Paused"] == true {
        return Err(format!("{name} is paused. First: cr8 unpause {name}").into());
    }
    Ok(c)
}

async fn beside(name: &str, command: &[String], image: &str, env: &[String]) -> Res<u8> {
    let c = running(name).await?;
    if c["Platform"] == "windows" {
        return Err("this does not work for Windows containers".into());
    }
    if c["HostConfig"]["PidMode"] == "host" {
        return Err(format!("{name} shares the processes of the whole system, so there is no telling which files are its own").into());
    }
    let id = text(&c["Id"]);
    let mut run: Vec<String> = ["--rm", "-i", "--user", "0", "--cap-add", "SYS_PTRACE", "--label", "cr8.debug=true", "--entrypoint", ""].map(str::to_owned).into();
    if at_terminal() {
        run.push("-t".into());
    }
    if c["HostConfig"]["Privileged"] == true {
        run.push("--privileged".into()); // with fewer rights than it, looking inside is refused
    }
    for r in c["HostConfig"]["CapAdd"].as_array().into_iter().flatten() {
        run.extend(["--cap-add".into(), text(r)]);
    }
    for e in env {
        run.extend(["--env".into(), e.clone()]);
    }
    run.extend(["--pid".into(), format!("container:{id}"), "--network".into(), format!("container:{id}"), image.to_owned()]);
    if command.is_empty() {
        run.extend(["sh".into(), "-c".into(), "cd /proc/1/root || echo 'The files of this container cannot be opened'; exec sh".into()]);
    } else {
        run.extend(command.iter().cloned());
    }
    containers::run(&run).await
}
