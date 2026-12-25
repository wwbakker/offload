//! What Tailscale knows: which machines there are, and who a caller is.

use std::{
    collections::HashMap,
    env,
    net::{IpAddr, SocketAddr},
    process::Command,
};

use serde::Deserialize;

/// Names the program to ask, instead of `tailscale`.
pub const TAILSCALE_VARIABLE: &str = "OFFLOAD_TAILSCALE";
/// Where it is on macOS, when it is not among the commands.
const MACOS_APP: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

/// This machine's network, as it is now.
#[derive(Debug, PartialEq)]
pub struct Tailnet {
    pub name: String,
    pub addresses: Vec<IpAddr>,
    /// None for a machine with a tag.
    pub owner: Option<u64>,
    pub peers: Vec<Peer>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Peer {
    pub name: String,
    pub address: IpAddr,
    /// Of the same person as this machine.
    pub is_own: bool,
}

/// Who calls.
#[derive(Debug, Clone, PartialEq)]
pub struct Who {
    pub machine: String,
    /// The person's login name, or the tags of a machine that is nobody's.
    pub names: Vec<String>,
    pub owner: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: String,
    #[serde(rename = "Self")]
    own: Node,
    peer: Option<HashMap<String, Node>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Node {
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "OS", default)]
    system: String,
    #[serde(rename = "UserID")]
    user: u64,
    #[serde(rename = "TailscaleIPs", default)]
    addresses: Option<Vec<IpAddr>>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    online: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WhoIs {
    node: CallingNode,
    user_profile: Profile,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CallingNode {
    name: String,
    user: u64,
    #[serde(default)]
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Profile {
    login_name: String,
}

/// The network as it is now, or nothing where there is none.
pub fn read() -> Option<Tailnet> {
    parse_status(&ask(&["status", "--json"])?)
}

pub fn who_is(caller: SocketAddr) -> Option<Who> {
    parse_who(&ask(&["whois", "--json", &caller.to_string()])?)
}

fn ask(args: &[&str]) -> Option<Vec<u8>> {
    let programs = env::var(TAILSCALE_VARIABLE)
        .map_or_else(|_| vec!["tailscale".to_owned(), MACOS_APP.to_owned()], |one| vec![one]);
    let output = programs.iter().find_map(|program| {
        // The app on macOS is told by this that it is asked something, and not to open.
        Command::new(program).args(args).env("TAILSCALE_BE_CLI", "1").output().ok()
    })?;
    output.status.success().then_some(output.stdout)
}

fn parse_status(json: &[u8]) -> Option<Tailnet> {
    let status: Status = serde_json::from_slice(json).ok()?;
    if status.backend_state != "Running" {
        return None;
    }
    let owner = owner_of(status.own.user, status.own.tags.as_deref());
    let takes_jobs = |node: &Node| node.online && ["linux", "macOS"].contains(&node.system.as_str());
    let mut peers: Vec<Peer> = status
        .peer
        .unwrap_or_default()
        .into_values()
        .filter(takes_jobs)
        .filter_map(|node| {
            Some(Peer {
                name: short(&node.dns_name),
                address: *node.addresses.as_ref()?.first()?,
                is_own: owner.is_some() && owner_of(node.user, node.tags.as_deref()) == owner,
            })
        })
        .collect();
    peers.sort_by(|one, other| one.name.cmp(&other.name));
    let addresses = status.own.addresses.unwrap_or_default();
    Some(Tailnet { name: short(&status.own.dns_name), addresses, owner, peers })
}

fn parse_who(json: &[u8]) -> Option<Who> {
    let who: WhoIs = serde_json::from_slice(json).ok()?;
    let owner = owner_of(who.node.user, who.node.tags.as_deref());
    let names = match who.node.tags {
        Some(tags) if !tags.is_empty() => tags,
        _ => vec![who.user_profile.login_name],
    };
    Some(Who { machine: short(&who.node.name), names, owner })
}

/// A machine with a tag is nobody's, whoever added it.
fn owner_of(user: u64, tags: Option<&[String]>) -> Option<u64> {
    tags.is_none_or(<[String]>::is_empty).then_some(user)
}

/// What a machine is called within its network. That is one name only once, unlike the name it has itself.
fn short(dns_name: &str) -> String {
    dns_name.split('.').next().unwrap_or(dns_name).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_machines_that_are_there_are_known_and_whose_they_are() {
        let status = br#"{"BackendState": "Running",
            "Self": {"DNSName": "desk.x.ts.net.", "OS": "linux", "UserID": 1, "TailscaleIPs": ["100.1.1.1", "fd7a::1"]},
            "Peer": {
                "a": {"DNSName": "mac.x.ts.net.", "OS": "macOS", "UserID": 1, "TailscaleIPs": ["100.1.1.2"], "Online": true},
                "b": {"DNSName": "off.x.ts.net.", "OS": "linux", "UserID": 1, "TailscaleIPs": ["100.1.1.3"], "Online": false},
                "c": {"DNSName": "phone.x.ts.net.", "OS": "iOS", "UserID": 1, "TailscaleIPs": ["100.1.1.4"], "Online": true},
                "d": {"DNSName": "tagged.x.ts.net.", "OS": "linux", "UserID": 1, "Tags": ["tag:s"], "TailscaleIPs": ["100.1.1.5"], "Online": true},
                "e": {"DNSName": "friend.y.ts.net.", "OS": "linux", "UserID": 2, "TailscaleIPs": ["100.1.1.6"], "Online": true}}}"#;
        let net = parse_status(status).unwrap();
        assert_eq!((net.name.as_str(), net.owner, net.addresses.len()), ("desk", Some(1), 2));
        let peers: Vec<(&str, bool)> =
            net.peers.iter().map(|peer| (peer.name.as_str(), peer.is_own)).collect();
        assert_eq!(peers, [("friend", false), ("mac", true), ("tagged", false)]);
    }

    #[test]
    fn two_machines_with_a_tag_are_not_of_the_same_person() {
        let node =
            r#""UserID": 1, "Tags": ["tag:s"], "OS": "linux", "Online": true, "TailscaleIPs": ["100.1.1.1"]"#;
        let status = format!(
            r#"{{"BackendState": "Running", "Self": {{"DNSName": "a.", {node}}}, "Peer": {{"b": {{"DNSName": "b.", {node}}}}}}}"#
        );
        let net = parse_status(status.as_bytes()).unwrap();
        assert_eq!((net.owner, net.peers[0].is_own), (None, false));
    }

    #[test]
    fn a_caller_is_a_person_or_a_tag() {
        let who = |tags: &str| {
            let json = format!(
                r#"{{"Node": {{"Name": "mac.x.ts.net.", "User": 1, "Tags": {tags}}}, "UserProfile": {{"LoginName": "me@example.com"}}}}"#
            );
            parse_who(json.as_bytes()).unwrap()
        };
        let person = Who { machine: "mac".into(), names: vec!["me@example.com".into()], owner: Some(1) };
        assert_eq!(who("null"), person);
        assert_eq!(who(r#"["tag:ci"]"#), Who { names: vec!["tag:ci".into()], owner: None, ..person });
    }

    #[test]
    fn a_network_that_is_off_is_none() {
        assert_eq!(
            parse_status(br#"{"BackendState": "Stopped", "Self": {"DNSName": "", "UserID": 0}}"#),
            None
        );
        assert_eq!(parse_status(b"not json"), None);
    }
}
