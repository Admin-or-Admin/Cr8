//! `cr8 device`: USB devices, graphics cards and others that Cr8 takes in and shares among containers.
use super::{args, format, terminal::{self, say}, *};
use crate::Res;
use hyper::Method;

const USAGE: &str = "Usage: cr8 device [COMMAND]

  cr8 device                          the devices Cr8 has, who uses them, and what else is plugged in
  add DEVICE [--name NAME]            Cr8 takes it in. DEVICE is an ID from the list, or a path like /dev/ttyS0
  connect NAME CONTAINER...           gives it to containers, as many as you like, also while they run
  disconnect NAME CONTAINER...        takes it away again
  rm NAME                             takes it from all of them and lets go of it. A drive can be unplugged after that

  In a container the device is at /dev/cr8/NAME, and also where it is on this computer. The files of a drive are at /media/NAME.
  A graphics card comes with what NVIDIA's driver needs. For all cards from the start: cr8 run --gpus all
  After it was unplugged and plugged in again, the containers have it back by themselves.";

pub async fn main(args: &[String]) -> Res<u8> {
    if cfg!(windows) {
        return Err("Cr8 cannot hand devices to containers on Windows yet".into());
    }
    let (name, rest) = args.split_first().map_or(("ls", args), |(n, r)| (n.as_str(), r));
    let path = |name: &str| format!("/_cr8/devices/{}", enc(name));
    match name {
        "ls" | "list" => {
            let a = args::read("device ls", rest, &[",json"], true)?;
            let v = get("/_cr8/devices").await?;
            if a.on("json") {
                terminal::show(1, format!("{v:#}\n").as_bytes());
                return Ok(0);
            }
            show(&v)
        }
        "add" => {
            let a = args::read("device add", rest, &[",name="], true)?;
            let [id] = &a.rest[..] else { return Err("which device? See: cr8 device".into()) };
            let v = json_body(call(Method::POST, &format!("/_cr8/devices?id={}&name={}", enc(id), enc(a.get("name").unwrap_or(""))), empty()).await?).await?;
            let n = text(&v["Name"]);
            say(&format!("Cr8 has it, as {n}. To give it to a container: cr8 device connect {n} CONTAINER"));
            Ok(0)
        }
        "connect" | "disconnect" => {
            let a = args::read(&format!("device {name}"), rest, &[], true)?;
            let [device, containers @ ..] = &a.rest[..] else { return Err("which device? See: cr8 device".into()) };
            if containers.is_empty() {
                return Err("which container? See: cr8 device".into());
            }
            for c in containers {
                call(Method::POST, &format!("{}/{name}?container={}", path(device), enc(c)), empty()).await?;
                say(&if name == "connect" { format!("{c} has {device}") } else { format!("{c} no longer has {device}") });
            }
            Ok(0)
        }
        "rm" | "remove" => {
            let a = args::read("device rm", rest, &[], true)?;
            if a.rest.is_empty() {
                return Err("which device? See: cr8 device".into());
            }
            for n in &a.rest {
                call(Method::DELETE, &path(n), empty()).await?;
                say(&format!("Cr8 let go of {n}"));
            }
            Ok(0)
        }
        "help" | "-h" | "--help" => {
            say(USAGE);
            Ok(0)
        }
        _ => Err(format!("there is no command {name:?}. See: cr8 device --help").into()),
    }
}

fn show(v: &Value) -> Res<u8> {
    let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    let (mut mine, free) = (list("Devices"), list("Free"));
    for d in &mut mine {
        let users: Vec<String> = d["Containers"].as_array().into_iter().flatten().map(|c| text(&c["Name"])).collect();
        d["Users"] = json!(if users.is_empty() { "-".into() } else { users.join(", ") });
        d["State"] = json!(if d["Here"] == true { "plugged in" } else { "unplugged" });
    }
    if !mine.is_empty() {
        terminal::show(1, format::list(&mine, &[("NAME", "Name"), ("DEVICE", "Title"), ("KIND", "Kind"), ("STATE", "State"), ("CONTAINERS", "Users")], None)?.as_bytes());
    }
    if !free.is_empty() {
        let space = if mine.is_empty() { "" } else { "\n" };
        let all = format::list(&free, &[("ID", "Id"), ("DEVICE", "Title"), ("KIND", "Kind")], None)?;
        terminal::show(1, format!("{space}Plugged in. To share one: cr8 device add ID\n\n{all}").as_bytes());
    }
    if mine.is_empty() && free.is_empty() {
        say(if v["SerialOnly"] == true { "No serial port is plugged in. On a Mac, containers can get serial ports, but no other USB devices" } else { "No USB device is plugged in, and there is no graphics card. Others can be added by their path, see: cr8 device --help" });
    }
    Ok(0)
}
