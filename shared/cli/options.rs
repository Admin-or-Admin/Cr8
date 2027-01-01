//! The two fields of the window that take what one would type after `cr8 run`: its options, and the command.
//! They are read here and not in the window, so that both always understand the same.
use super::{args::{self, known}, compose::file::split_as, containers::{RUN, Run}, *};

/// Which of Cr8's own engines do something with an option.
const BOTH: &str = "linux windows";
const LINUX: &str = "linux";
const NONE: &str = "";

/// Only for somebody who sits in front of a terminal.
const TERMINAL: [&str; 6] = ["attach", "cidfile", "detach", "detach-keys", "quiet", "sig-proxy"];

type About = (&'static str, &'static str, &'static str, &'static str);

/// Name, an example of its value, what it does, and which engines do it.
const ABOUT: &[(&str, &[About])] = &[
    ("General", &[
        ("interactive", "", "Keeps the input open. Together with -t, as -it, a shell such as sh or bash keeps running", BOTH),
        ("tty", "", "Gives the program a terminal, for colours and shells", BOTH),
        ("rm", "", "Deletes the container when it ends", BOTH),
        ("name", "web", "The container's name", BOTH),
        ("restart", "on-failure:3", "Starts it again when it ends: no, always, unless-stopped, or on-failure with a number of tries", BOTH),
        ("env", "KEY=value", "Sets a variable", BOTH),
        ("env-file", "/path/to/.env", "Reads variables from a file", BOTH),
        ("label", "key=value", "Adds a label", BOTH),
        ("label-file", "/path/to/labels", "Reads labels from a file", BOTH),
        ("pull", "always", "When to download the image: missing, always or never", BOTH),
        ("platform", "linux/arm64", "Uses the image for this system and processor", BOTH),
    ]),
    ("The program", &[
        ("entrypoint", "/bin/sh", "Runs this instead of the image's own start program. The command goes to it", BOTH),
        ("workdir", "/app", "The folder it starts in", BOTH),
        ("user", "1000:1000", "The user, and on Linux the group, that it runs as", BOTH),
        ("group-add", "audio", "Adds the user to one more group", LINUX),
        ("init", "", "Puts a small program first that cleans up after ended processes", LINUX),
        ("stop-signal", "SIGINT", "What asks the program to stop", BOTH),
        ("stop-timeout", "30", "Seconds to wait for that before it is ended by force", BOTH),
    ]),
    ("Files", &[
        ("volume", "/here:/there:ro", "Shares a folder or volume. :ro at the end means read only", BOTH),
        ("mount", "type=bind,src=/here,dst=/there", "The same, written out: type is bind, volume or tmpfs", BOTH),
        ("volumes-from", "other", "Uses the folders and volumes of another container", BOTH),
        ("tmpfs", "/run:size=64m", "A folder in memory, empty at each start", LINUX),
        ("read-only", "", "The container cannot change its own files, only those in volumes", LINUX),
        ("shm-size", "256m", "Room in /dev/shm, which browsers and databases need", LINUX),
    ]),
    ("Network", &[
        ("publish", "8080:80", "Opens a port: here, then in the container. Other computers can connect too, unless it starts with 127.0.0.1:", BOTH),
        ("publish-all", "", "Opens every port the image names, each on any free port", BOTH),
        ("expose", "80", "Names a port without opening it", BOTH),
        ("network", "my-network", "Connects it to a network. Also host, none or container:NAME", BOTH),
        ("network-alias", "db", "One more name for it on that network", BOTH),
        ("ip", "172.30.0.10", "A fixed address on that network", LINUX),
        ("ip6", "2001:db8::10", "A fixed IPv6 address on that network", NONE),
        ("mac-address", "92:d0:c6:0a:29:33", "A fixed hardware address", NONE),
        ("hostname", "web", "The computer name that it sees", BOTH),
        ("domainname", "example.com", "The domain that goes with that name", NONE),
        ("add-host", "api:10.0.0.5", "Adds a name and its address to /etc/hosts", LINUX),
        ("dns", "1.1.1.1", "Asks this name server", LINUX),
        ("dns-search", "example.com", "Completes short names with this domain", LINUX),
        ("dns-option", "ndots:1", "A setting for looking up names", LINUX),
        ("link", "db:database", "The old way to reach another container by name. A network is better", NONE),
    ]),
    ("Memory and processors", &[
        ("memory", "512m", "The most memory it may use", BOTH),
        ("memory-reservation", "256m", "The memory it keeps when there is little left", LINUX),
        ("memory-swap", "1g", "Memory and swap together. -1 means no limit", LINUX),
        ("cpus", "1.5", "How many processors it may use", BOTH),
        ("cpu-shares", "512", "Its share when all are busy. 1024 is normal", LINUX),
        ("cpu-period", "100000", "The time that --cpu-quota counts for, in microseconds", LINUX),
        ("cpu-quota", "50000", "Processor time in each period, in microseconds", LINUX),
        ("cpuset-cpus", "0-3", "Only these processors", LINUX),
        ("cpuset-mems", "0", "Only the memory of these nodes, on large servers", LINUX),
        ("pids-limit", "200", "The most processes it may have", LINUX),
        ("ulimit", "nofile=1024:2048", "A limit for each process, such as open files", LINUX),
        ("oom-score-adj", "500", "How early Linux ends it when memory runs out, from -1000 to 1000", LINUX),
        ("oom-kill-disable", "", "Does not end it when it reaches its memory limit", NONE),
        ("blkio-weight", "500", "Its share of the disk, from 10 to 1000", NONE),
        ("gpus", "all", "Gives it graphics cards: all, or how many", NONE),
    ]),
    ("Health check", &[
        ("health-cmd", "'curl -f localhost'", "A command that fails when the container is not well", BOTH),
        ("health-interval", "30s", "The time between two checks", BOTH),
        ("health-timeout", "5s", "How long a check may take", BOTH),
        ("health-retries", "3", "How many checks must fail in a row", BOTH),
        ("health-start-period", "1m", "Failed checks do not count this long after the start", BOTH),
        ("health-start-interval", "1s", "The time between two checks during that period", BOTH),
        ("no-healthcheck", "", "Turns off the image's own check", BOTH),
    ]),
    ("Rights", &[
        ("privileged", "", "Gives it nearly all rights on the system. Only for images you trust", LINUX),
        ("cap-add", "NET_ADMIN", "Gives it one more right", LINUX),
        ("cap-drop", "ALL", "Takes a right away", LINUX),
        ("security-opt", "no-new-privileges", "A security setting", LINUX),
        ("device", "/dev/dri", "Lets it use a device of the system", LINUX),
        ("sysctl", "net.core.somaxconn=1024", "A kernel setting, only for this container", LINUX),
    ]),
    ("Separation and logs", &[
        ("pid", "host", "Sees the processes of the system, or with container:NAME those of another container", LINUX),
        ("ipc", "host", "Shares memory with the programs of the system", LINUX),
        ("uts", "host", "Uses the system's own computer name", LINUX),
        ("userns", "host", "Which user numbers it uses", NONE),
        ("cgroupns", "private", "Whether it sees its own control group or the system's: private or host", LINUX),
        ("cgroup-parent", "my.slice", "The control group that its own goes into", NONE),
        ("isolation", "process", "How Windows keeps it apart: process or hyperv", "windows"),
        ("runtime", "runc", "The program that starts containers", NONE),
        ("log-driver", "json-file", "Where the log goes", NONE),
        ("log-opt", "max-size=10m", "A setting for the log", NONE),
    ]),
];

/// Every option that makes sense in the window, for its help.
pub fn list() -> Value {
    let line = |group: &str, (name, value, about, on): &About| {
        let k = known(RUN).find(|k| k.name == *name)?;
        let short = if k.short.is_empty() { String::new() } else { format!("-{}, ", k.short) };
        let value = if value.is_empty() { String::new() } else { format!(" {value}") };
        Some(json!({ "Group": group, "Option": format!("{short}--{name}{value}"), "About": about, "Engines": on }))
    };
    ABOUT.iter().flat_map(|(group, all)| all.iter().filter_map(move |a| line(group, a))).collect()
}

/// Makes one request out of the options and the command as they were typed, and what the other fields of the window say:
/// { Options, Command, Name, Os, Body }.
pub fn combine(typed: &Value) -> Res<Value> {
    let windows = typed["Os"] == "windows";
    // In Windows paths, \ is not there to protect the next character.
    let options = split_as(&text(&typed["Options"]), !cfg!(windows))?.into_iter().map(at_home).collect::<Vec<_>>();
    let command = split_as(&text(&typed["Command"]), !windows)?;
    let a = args::read("run", &options, RUN, false).map_err(|e| if e.to_string().starts_with(HELP) { "Press ? to see all options.".into() } else { crate::Error::from(e.to_string().replace(". See: cr8 run --help", ". Press ? to see all of them.")) })?;
    if let Some(w) = a.rest.first() {
        return Err(format!("{w:?} does not belong to an option. The image and the command have their own fields").into());
    }
    if let Some(o) = TERMINAL.iter().find(|o| !["detach", "quiet"].contains(*o) && a.get(o).is_some()) {
        return Err(format!("--{o} is only for a terminal").into());
    }
    let image = text(&typed["Body"]["Image"]);
    let all: Vec<String> = options.into_iter().chain(["--detach".into(), "--".into(), image]).chain(command).collect();
    let r = Run::read("run", &all)?;
    let name = text(&typed["Name"]);
    if !name.is_empty() && !r.name.is_empty() && name != r.name {
        return Err(format!("the container has two names, {name} and {}", r.name).into());
    }
    if !["missing", "always", "never"].contains(&r.pull.as_str()) {
        return Err(format!("--pull is missing, always or never, not {:?}", r.pull).into());
    }
    let mut body = r.body;
    let mut fields = typed["Body"].clone();
    // "Never" is what the window says when nobody chose anything.
    if fields["HostConfig"]["RestartPolicy"]["Name"] == "no" && a.get("restart").is_some() {
        fields["HostConfig"]["RestartPolicy"] = Value::Null;
    }
    let key = |e: &Value| text(e).split('=').next().unwrap_or("").to_owned();
    let set: Vec<String> = fields["Env"].as_array().into_iter().flatten().map(key).collect();
    if let Some(env) = body["Env"].as_array_mut() {
        env.retain(|e| !set.contains(&key(e)));
    }
    add(&mut body, fields);
    Ok(json!({ "Body": body, "Name": if name.is_empty() { r.name } else { name }, "Platform": r.platform, "Pull": r.pull }))
}

/// No shell comes before the window that would know what ~ is.
fn at_home(word: String) -> String {
    match (word.strip_prefix('~'), std::env::home_dir()) {
        (Some(rest), Some(home)) if rest.starts_with(['/', '\\']) => format!("{}{rest}", home.display()),
        _ => word,
    }
}

/// Adds one request to another. Lists get longer, and where both say something else, the second one counts.
fn add(to: &mut Value, from: Value) {
    match (to, from) {
        (_, Value::Null) => {}
        (Value::Object(to), Value::Object(from)) => from.into_iter().for_each(|(k, v)| add(to.entry(k).or_insert(Value::Null), v)),
        (Value::Array(to), Value::Array(from)) => for v in from {
            if !to.contains(&v) {
                to.push(v);
            }
        },
        (to, from) => *to = from,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(options: &str, command: &str) -> Res<Value> {
        combine(&json!({ "Options": options, "Command": command, "Name": "web", "Os": "linux", "Body": {
            "Image": "alpine", "Env": ["A=field"], "Labels": { "x": "1" }, "ExposedPorts": { "80/tcp": {} },
            "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "8080" }] }, "Binds": ["data:/data"], "RestartPolicy": { "Name": "no" } },
        } }))
    }

    #[test]
    fn every_option_is_explained() {
        for k in known(RUN).filter(|k| k.long == k.name) {
            let times = ABOUT.iter().flat_map(|g| g.1).filter(|a| a.0 == k.name).inspect(|a| assert_eq!(a.1.is_empty(), !k.value, "{}", k.name)).count();
            assert_eq!(times, !TERMINAL.contains(&k.name) as usize, "{}", k.name);
        }
        assert_eq!(list().as_array().unwrap().len(), ABOUT.iter().map(|g| g.1.len()).sum::<usize>());
        assert_eq!(list()[0]["Option"], "-i, --interactive");
    }

    #[test]
    fn typed_fields() {
        let r = typed("-it -e A=option -e 'B=two words' -p 81:81 -v ~/x:/x --restart always --pull never --platform linux/arm64", r#"sh -c "echo \"hi\" && sleep 5""#).unwrap();
        let (b, h) = (&r["Body"], &r["Body"]["HostConfig"]);
        assert_eq!((&b["Tty"], &b["OpenStdin"], &b["StdinOnce"], &b["Image"]), (&json!(true), &json!(true), &json!(false), &json!("alpine")));
        assert_eq!(b["Cmd"], json!(["sh", "-c", "echo \"hi\" && sleep 5"]));
        assert_eq!((&b["Env"], &b["Labels"]), (&json!(["B=two words", "A=field"]), &json!({ "x": "1" })));
        assert_eq!((h["PortBindings"].as_object().unwrap().len(), h["Binds"].as_array().unwrap().len(), &h["RestartPolicy"]["Name"]), (2, 2, &json!("always")));
        assert!(!h["Binds"][0].as_str().unwrap().starts_with('~'));
        assert_eq!((&r["Name"], &r["Pull"], &r["Platform"]), (&json!("web"), &json!("never"), &json!("linux/arm64")));
        assert!(typed("", "").unwrap()["Body"]["Cmd"].is_null());
        // What looks like an option belongs to the command.
        assert_eq!(typed("", "--help").unwrap()["Body"]["Cmd"], json!(["--help"]));
        for wrong in ["--nope", "nginx", "-it nginx", "--memory", "-e 'A", "--name other", "--cidfile x", "--pull often", "--help"] {
            assert!(typed(wrong, "").is_err(), "{wrong}");
        }
    }
}
