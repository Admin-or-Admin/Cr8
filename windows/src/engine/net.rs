//! Container networking through Windows' Host Compute Network: one private network with address translation.
use super::{layer::check, run::take_text};
use crate::Res;
use serde_json::{Value, json};
use std::{ffi::c_void, ptr::null_mut};
use windows_sys::{
    Win32::System::HostComputeNetwork::*,
    core::{GUID, HRESULT, PWSTR},
};

/// Always the same id, so the network is found again after a restart.
const NETWORK: GUID = GUID::from_u128(0xbd0c4e5d_7a1b_4f0e_9c55_be77e2d0c4e2);

fn wide(v: &Value) -> Vec<u16> {
    v.to_string().encode_utf16().chain([0]).collect()
}

fn call(what: &str, f: impl FnOnce(*mut PWSTR) -> HRESULT) -> Res<()> {
    let mut record = null_mut();
    let hr = f(&mut record);
    let v: Value = serde_json::from_str(&take_text(record)).unwrap_or_default();
    check(what, hr).map_err(|e| match v["Error"].as_str() {
        Some(more) if !more.is_empty() => format!("{e} {more}").into(),
        _ => e,
    })
}

/// Splits a 32-digit id like the ones we give containers into the form Windows wants.
fn guid(id: &str) -> GUID {
    GUID::from_u128(u128::from_str_radix(&id[..32], 16).unwrap_or(0))
}

fn network() -> Res<*mut c_void> {
    // The first containers may start at the same time: only one of them creates it.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut net = null_mut();
    // SAFETY: the id is a constant and the out pointers are live locals, here and below.
    if call("", |e| unsafe { HcnOpenNetwork(&NETWORK, &mut net, e) }).is_ok() {
        return Ok(net);
    }
    // Take the first range that no network of this computer uses already.
    let mut last = None;
    for n in 0..8 {
        let (subnet, gateway) = (format!("172.{}.0.0/20", 24 + n), format!("172.{}.0.1", 24 + n));
        let settings = wide(&json!({
            "Name": "cr8", "Type": "NAT", "SchemaVersion": { "Major": 2, "Minor": 0 },
            "Ipams": [{ "Type": "Static", "Subnets": [{ "IpAddressPrefix": subnet, "Routes": [{ "NextHop": gateway, "DestinationPrefix": "0.0.0.0/0" }] }] }],
        }));
        match call("creating the container network failed", |e| unsafe { HcnCreateNetwork(&NETWORK, settings.as_ptr(), &mut net, e) }) {
            Ok(()) => return Ok(net),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap())
}

pub struct Address {
    pub ip: String,
    pub gateway: String,
    pub mac: String,
    pub prefix: u64,
}

/// A network card with an address.
fn endpoint(net: *mut c_void, id: &GUID, policies: Vec<Value>) -> Res<Address> {
    let mut end = null_mut();
    let dns: Vec<String> = dns_servers();
    let settings = wide(&json!({ "SchemaVersion": { "Major": 2, "Minor": 0 }, "HostComputeNetwork": super::layer::guid_text(&NETWORK), "Policies": policies, "Dns": { "ServerList": dns } }));
    call("connecting the container to the network failed", |e| unsafe { HcnCreateEndpoint(net, id, settings.as_ptr(), &mut end, e) })?;
    let (mut props, query) = (null_mut(), wide(&json!({ "SchemaVersion": { "Major": 2, "Minor": 0 } })));
    let read = call("reading the container's address failed", |e| unsafe { HcnQueryEndpointProperties(end, query.as_ptr(), &mut props, e) });
    // SAFETY: closed once.
    unsafe { HcnCloseEndpoint(end) };
    read?;
    let v: Value = serde_json::from_str(&take_text(props))?;
    let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
    Ok(Address { ip: text(&v["IpConfigurations"][0]["IpAddress"]), prefix: v["IpConfigurations"][0]["PrefixLength"].as_u64().unwrap_or(0), gateway: text(&v["Routes"][0]["NextHop"]), mac: text(&v["MacAddress"]).to_lowercase().replace('-', ":") })
}

/// The network card of the Linux machine: its id and address.
pub fn machine_address() -> Res<(String, Address)> {
    const CARD: GUID = GUID::from_u128(0xc8c8c8c8_3a51_4b8e_9d0c_6b1f0e7a4d22);
    disconnect_guid(&CARD);
    let net = network()?;
    let address = endpoint(net, &CARD, vec![]);
    // SAFETY: closed once.
    unsafe { HcnCloseNetwork(net) };
    Ok((super::layer::guid_text(&CARD), address?))
}

/// Connects a container. `ports` are (protocol, host address, host port, container port); host port 0 is not allowed here.
/// Returns its address; the namespace id is the first 32 digits of the container id.
pub fn connect(id: &str, ports: &[(String, String, u16, u16)]) -> Res<Address> {
    disconnect(id);
    let net = network()?;
    let policies: Vec<Value> = ports
        .iter()
        .map(|(proto, ip, host, container)| {
            let mut s = json!({ "Protocol": if proto == "udp" { 17 } else { 6 }, "InternalPort": container, "ExternalPort": host });
            if !ip.is_empty() && ip != "0.0.0.0" && ip != "::" {
                s["VIP"] = json!(ip);
            }
            json!({ "Type": "PortMapping", "Settings": s })
        })
        .collect();
    let id = guid(id);
    let result = (|| {
        let address = endpoint(net, &id, policies)?;
        let mut space = null_mut();
        let settings = wide(&json!({ "SchemaVersion": { "Major": 2, "Minor": 0 } }));
        call("creating the container's network space failed", |e| unsafe { HcnCreateNamespace(&id, settings.as_ptr(), &mut space, e) })?;
        let add = wide(&json!({ "ResourceType": "Endpoint", "RequestType": "Add", "Settings": { "EndpointId": super::layer::guid_text(&id) } }));
        let added = call("joining the network failed", |e| unsafe { HcnModifyNamespace(space, add.as_ptr(), e) });
        // SAFETY: closed once.
        unsafe { HcnCloseNamespace(space) };
        added?;
        Ok(address)
    })();
    // SAFETY: closed once.
    unsafe { HcnCloseNetwork(net) };
    if result.is_err() {
        disconnect_guid(&id);
    }
    result
}

#[link(name = "vmcompute", kind = "raw-dylib")]
unsafe extern "system" {
    fn HNSCall(method: *const u16, path: *const u16, request: *const u16, response: *mut PWSTR) -> HRESULT;
}

/// What went through the network card of a container so far. The newer HcnQueryEndpointStats leaves the numbers out.
pub fn traffic(id: &str) -> Res<Value> {
    let text = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (method, path, mut answer) = (text("GET"), text(&format!("/endpointstats/{}", namespace(id))), null_mut());
    // SAFETY: the texts are NUL-terminated and outlive the call, and the out pointer is a live local.
    let hr = unsafe { HNSCall(method.as_ptr(), path.as_ptr(), [0].as_ptr(), &mut answer) };
    let answer = take_text(answer);
    check("reading the network card failed", hr)?;
    let mut v: Value = serde_json::from_str(&answer)?;
    if v["Success"] == true { Ok(v["Output"].take()) } else { Err(format!("reading the network card failed: {}", v["Error"]).into()) }
}

pub fn namespace(id: &str) -> String {
    super::layer::guid_text(&guid(id))
}

pub fn disconnect(id: &str) {
    disconnect_guid(&guid(id));
}

fn disconnect_guid(id: &GUID) {
    // SAFETY: the id is valid; deleting what does not exist only returns an error.
    let _ = call("", |e| unsafe { HcnDeleteNamespace(id, e) });
    let _ = call("", |e| unsafe { HcnDeleteEndpoint(id, e) });
}

/// Used by `cr8 uninstall`.
pub fn remove_network() {
    // SAFETY: as above.
    let _ = call("", |e| unsafe { HcnDeleteNetwork(&NETWORK, e) });
}

/// The DNS servers this computer uses, so containers follow the same rules, like a company's own names.
pub fn dns_servers() -> Vec<String> {
    let mut found = Vec::new();
    let interfaces = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces");
    if let Ok(all) = interfaces {
        for key in all.enum_keys().flatten().filter_map(|k| all.open_subkey(k).ok()) {
            let read = |name: &str| key.get_value::<String, _>(name).unwrap_or_default();
            let (fixed, given) = (read("NameServer"), read("DhcpNameServer"));
            for ip in crate::first(&fixed, &given).split([' ', ',']).filter(|s| s.parse::<std::net::Ipv4Addr>().is_ok_and(|a| !a.is_loopback())) {
                if !found.iter().any(|f| f == ip) {
                    found.push(ip.to_owned());
                }
            }
        }
    }
    found
}
