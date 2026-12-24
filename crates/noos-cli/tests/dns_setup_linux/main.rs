#![cfg(target_os = "linux")]

#[path = "../dns_setup_shared/mod.rs"]
mod shared;

use shared::{
    ATTEMPT, Background, Device, FIRST, Http, Machine, Network, Node, SECOND, Serving, UNASSIGNED,
    WAIT, at, closed_without_any_bytes, curl, free_port, get, listing, loopback_listing,
    machine_lock, on_ci, run, sudo, unreachable, until_answered, until_curl, until_curl_with,
};

use shared::support::outputs::{dns_interface_listing, interface_address6};

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    net::{
        IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket,
    },
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Barrier, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const UNIT: &str = "noos-dns.service";

const TABLE: &str = "table ip noos";

const INTERFACE: &str = "noos0";

const NET: &str = "100.77.0.0/24";

const NET6: &str = "fd6e:6f6f:7300:77::/64";

fn has_interface() -> bool {
    Path::new("/sys/class/net").join(INTERFACE).exists()
}

fn uid() -> String {
    run("id", &["-u"]).1.trim().to_owned()
}

fn interface_owner() -> String {
    std::fs::read_to_string(Path::new("/sys/class/net").join(INTERFACE).join("owner"))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn routed_to_interface(family: &str, net: &str) -> bool {
    run("ip", &[family, "route", "show"])
        .1
        .lines()
        .any(|line| line.starts_with(&format!("{net} dev {INTERFACE} ")))
}

fn route_get(address: IpAddr) -> String {
    run("ip", &["route", "get", &address.to_string()]).1
}

fn v6(address: Ipv4Addr) -> IpAddr {
    IpAddr::V6(interface_address6(address))
}

fn both(address: Ipv4Addr) -> [IpAddr; 2] {
    [IpAddr::V4(address), v6(address)]
}

#[track_caller]
fn interface_is_made_for_this_user() {
    assert!(
        run("ip", &["link", "show", INTERFACE]).0,
        "`ip link show {INTERFACE}` shows it"
    );
    assert_eq!(
        interface_owner(),
        uid(),
        "{INTERFACE} belongs to the user who ran `noos dns setup`"
    );
    assert!(
        routed_to_interface("-4", NET),
        "`ip route` shows {NET} going to {INTERFACE}:\n{}",
        run("ip", &["-4", "route", "show"]).1
    );
    assert!(
        routed_to_interface("-6", NET6),
        "`ip -6 route` shows {NET6} going to {INTERFACE}:\n{}",
        run("ip", &["-6", "route", "show"]).1
    );
}

fn restart_resolved() -> bool {
    sudo(&["systemctl", "reset-failed", "systemd-resolved.service"]);
    sudo(&["systemctl", "restart", "systemd-resolved.service"]).0
}

fn sudo_works() -> bool {
    quietly_succeeds("sudo", &["-n", "true"])
}

fn resolved_running() -> bool {
    quietly_succeeds(
        "systemctl",
        &["is-active", "--quiet", "systemd-resolved.service"],
    )
}

fn quietly_succeeds(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn has_nft() -> bool {
    sudo(&["nft", "--version"]).0
}

fn ruleset() -> String {
    sudo(&["nft", "-s", "list", "ruleset"]).1
}

fn tables(ruleset: &str) -> BTreeMap<String, String> {
    let mut tables = BTreeMap::new();
    let mut current: Option<(String, String)> = None;
    for line in ruleset.lines() {
        if let Some(head) = line.strip_prefix("table ") {
            let head = format!("table {}", head.trim_end_matches('{').trim());
            current = Some((head, String::new()));
        }
        if let Some((_, text)) = current.as_mut() {
            text.push_str(line);
            text.push('\n');
        }
        if line == "}"
            && let Some((head, text)) = current.take()
        {
            tables.insert(head, text);
        }
    }
    tables
}

fn has_table() -> bool {
    tables(&ruleset()).contains_key(TABLE)
}

fn unit_property(property: &str) -> String {
    run("systemctl", &["show", "-p", property, "--value", UNIT])
        .1
        .trim()
        .to_owned()
}

fn unit_known() -> bool {
    unit_property("LoadState") != "not-found"
}

fn unit_enabled() -> (bool, String) {
    run("systemctl", &["is-enabled", UNIT])
}

fn unit_program() -> Option<PathBuf> {
    let shown = unit_property("ExecStart");
    let rest = shown.split("path=").nth(1)?;
    let path = rest.split([' ', ';']).next()?.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn looked_up(name: &str) -> Vec<Ipv4Addr> {
    let (_, shown) = run(
        "resolvectl",
        &["query", "--legend=no", "--cache=no", "-4", name],
    );
    let mut found = Vec::new();
    for line in shown.lines() {
        let line = line.split(" --").next().unwrap_or_default();
        let line = line
            .trim()
            .strip_prefix(&format!("{name}:"))
            .unwrap_or(line);
        found.extend(
            line.split_whitespace()
                .filter_map(|word| word.parse::<Ipv4Addr>().ok()),
        );
    }
    found
}

#[track_caller]
pub(crate) fn until_looked_up(name: &str, address: Ipv4Addr) {
    let deadline = Instant::now() + WAIT;
    loop {
        let found = looked_up(name);
        if found == [address] {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`resolvectl query --cache=no -4 {name}` shows {found:?}, not {address}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

fn resolvectl_addresses(shown: &str, name: &str) -> BTreeSet<IpAddr> {
    let mut found = BTreeSet::new();
    for line in shown.lines() {
        let line = line.split(" --").next().unwrap_or_default().trim();
        let line = line.strip_prefix(&format!("{name}:")).unwrap_or(line);
        found.extend(
            line.split_whitespace()
                .filter_map(|word| word.parse::<IpAddr>().ok()),
        );
    }
    found
}

#[track_caller]
fn until_resolvectl_shows_all(name: &str, addresses: &[IpAddr]) {
    let expected: BTreeSet<IpAddr> = addresses.iter().copied().collect();
    let deadline = Instant::now() + WAIT;
    loop {
        let (ok, shown) = run("resolvectl", &["query", name]);
        let first = shown.lines().next().unwrap_or_default().trim();
        if ok
            && first.starts_with(&format!("{name}: "))
            && resolvectl_addresses(&shown, name) == expected
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`resolvectl query {name}` printed:\n{shown}\nexpected it to show {expected:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[track_caller]
fn until_resolvectl_shows(name: &str, address: Ipv4Addr) {
    until_resolvectl_shows_all(name, &both(address));
}

fn getent(name: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for line in run("getent", &["ahostsv4", name]).1.lines() {
        if let Some(address) = line.split_whitespace().next()
            && !found.iter().any(|seen| seen == address)
        {
            found.push(address.to_owned());
        }
    }
    found
}

fn reaches(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, ATTEMPT).is_ok()
}

fn is_set_up() -> bool {
    unit_known()
        || has_table()
        || has_interface()
        || run("resolvectl", &["domain"])
            .1
            .split_whitespace()
            .any(|domain| domain == "~noos")
}

const IPV6_OFF: [&str; 2] = [
    "/proc/sys/net/ipv6/conf/all/disable_ipv6",
    "/proc/sys/net/ipv6/conf/default/disable_ipv6",
];

const SYSCTLS: [&str; 6] = [
    "/proc/sys/net/ipv4/conf/all/route_localnet",
    "/proc/sys/net/ipv4/conf/lo/route_localnet",
    "/proc/sys/net/ipv4/ip_forward",
    "/proc/sys/net/ipv6/conf/all/forwarding",
    IPV6_OFF[0],
    IPV6_OFF[1],
];

const TREES: [&str; 5] = [
    "/etc/systemd",
    "/run/systemd/system",
    "/run/systemd/network",
    "/run/systemd/resolved.conf.d",
    "/etc/resolv.conf",
];

const FOLDERS: [&str; 13] = [
    "/etc",
    "/bin",
    "/sbin",
    "/var/lib",
    "/opt",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/usr/local/libexec",
    "/usr/local/lib",
    "/usr/libexec",
    "/usr/lib",
    "/usr/sbin",
    "/usr/bin",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Folder {
        mode: u32,
        uid: u32,
    },
    File {
        mode: u32,
        uid: u32,
        text: Option<Vec<u8>>,
    },
    Link(PathBuf),
}

fn walk(path: &Path, into: &mut BTreeMap<PathBuf, Entry>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    let (mode, uid) = (meta.mode(), meta.uid());
    if meta.file_type().is_symlink() {
        into.insert(
            path.to_owned(),
            Entry::Link(std::fs::read_link(path).unwrap_or_default()),
        );
    } else if meta.is_dir() {
        into.insert(path.to_owned(), Entry::Folder { mode, uid });
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.filter_map(Result::ok) {
                walk(&entry.path(), into);
            }
        }
    } else {
        into.insert(
            path.to_owned(),
            Entry::File {
                mode,
                uid,
                text: std::fs::read(path).ok(),
            },
        );
    }
}

fn names(folder: &str) -> BTreeSet<String> {
    std::fs::read_dir(folder).map_or_default(|entries| {
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    })
}

fn links() -> BTreeSet<String> {
    run("ip", &["-o", "link", "show"])
        .1
        .lines()
        .filter_map(|line| line.split(':').nth(1))
        .map(|name| name.trim().split('@').next().unwrap_or_default().to_owned())
        .collect()
}

fn rules() -> Vec<(String, String)> {
    let mut found = Vec::new();
    for family in ["-4", "-6"] {
        found.extend(
            run("ip", &[family, "rule", "show"])
                .1
                .lines()
                .filter(|line| line.contains("100.77.0.") || line.contains("fd6e:6f6f:7300:77:"))
                .map(|line| (family.to_owned(), line.to_owned())),
        );
    }
    found
}

fn delete_rule(family: &str, line: &str) {
    let Some((pref, rule)) = line.split_once(':') else {
        return;
    };
    let mut args = vec!["ip", family, "rule", "delete", "pref", pref.trim()];
    args.extend(rule.split_whitespace());
    sudo(&args);
}

fn routes() -> Vec<String> {
    let mut found = Vec::new();
    for family in ["-4", "-6"] {
        found.extend(
            run("ip", &[family, "route", "show", "table", "all"])
                .1
                .lines()
                .filter(|line| {
                    line.contains("noos")
                        || line.contains("100.77.0.")
                        || line.contains("fd6e:6f6f:7300:77:")
                })
                .map(str::to_owned),
        );
    }
    found
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    ruleset: String,
    resolved: (String, String),
    links: BTreeSet<String>,
    routes: Vec<String>,
    rules: Vec<(String, String)>,
    files: BTreeMap<PathBuf, Entry>,
    folders: BTreeMap<String, BTreeSet<String>>,
    sysctls: BTreeMap<String, String>,
    unit: String,
    localhost: String,
}

impl Snapshot {
    fn had(&self, path: &Path) -> bool {
        if self.files.contains_key(path) {
            return true;
        }
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        self.folders
            .get(&*folder.to_string_lossy())
            .is_some_and(|names| names.contains(&*name.to_string_lossy()))
    }

    #[track_caller]
    fn kept(&self, before: &Snapshot) {
        let now = tables(&self.ruleset);
        assert!(
            !now.contains_key(TABLE),
            "the setup added no nftables table `ip noos`"
        );
        assert_eq!(
            now,
            tables(&before.ruleset),
            "every nftables table is as it was"
        );
        assert!(
            self.links.contains(INTERFACE),
            "the setup made the link {INTERFACE}"
        );
        assert_eq!(
            self.sysctls, before.sysctls,
            "the kernel's settings are as they were"
        );
        assert_eq!(
            self.localhost, before.localhost,
            "`localhost` resolves as before"
        );
        assert_eq!(self.unit, "loaded", "systemd has the unit {UNIT}");
        assert_eq!(
            unit_enabled(),
            (true, "enabled\n".to_owned()),
            "`systemctl is-enabled {UNIT}`"
        );
    }
}

impl Device for Snapshot {
    fn take() -> Self {
        let mut files = BTreeMap::new();
        for tree in TREES {
            walk(Path::new(tree), &mut files);
        }
        Self {
            ruleset: ruleset(),
            resolved: (
                run("resolvectl", &["dns"]).1,
                run("resolvectl", &["domain"]).1,
            ),
            links: links(),
            routes: routes(),
            rules: rules(),
            files,
            folders: FOLDERS
                .into_iter()
                .map(|folder| (folder.to_owned(), names(folder)))
                .collect(),
            sysctls: SYSCTLS
                .into_iter()
                .map(|path| {
                    (
                        path.to_owned(),
                        std::fs::read_to_string(path).unwrap_or_default(),
                    )
                })
                .collect(),
            unit: unit_property("LoadState"),
            localhost: run("getent", &["ahosts", "localhost"]).1,
        }
    }

    fn restore(&self) {
        clean(self);
    }

    fn machine() -> Option<Machine<Self>> {
        let held = machine_lock();

        let missing = if !sudo_works() {
            Some("sudo without a password")
        } else if !resolved_running() {
            Some("systemd-resolved running")
        } else if !has_nft() {
            Some("nft installed")
        } else if !Path::new("/dev/net/tun").exists() {
            Some("/dev/net/tun")
        } else {
            None
        };
        if let Some(missing) = missing {
            assert!(
                !on_ci(),
                "CI's Linux runners need {missing}, which these tests need"
            );
            eprintln!("skipped: these tests change the device, and need {missing}");
            return None;
        }
        if is_set_up() {
            assert!(
                !on_ci(),
                "this device has something `noos dns setup` sets up already, which these tests \
                 would take away: they refuse to run on it"
            );
            eprintln!(
                "skipped: this device has something `noos dns setup` sets up already, which \
                 these tests would take away"
            );
            return None;
        }

        Some(Machine::keep(Snapshot::take(), held))
    }
}

fn clean(before: &Snapshot) {
    if unit_known() || has_table() || has_interface() {
        sudo(&[env!("CARGO_BIN_EXE_noos"), "dns", "remove", "--apply"]);
    }
    if before.unit == "not-found" && unit_known() {
        let fragment = unit_property("FragmentPath");
        sudo(&["systemctl", "disable", "--now", UNIT]);
        if !fragment.is_empty() {
            sudo(&["rm", "-f", &fragment]);
        }
        sudo(&["systemctl", "daemon-reload"]);
        sudo(&["systemctl", "reset-failed", UNIT]);
    }
    let had = tables(&before.ruleset);
    for head in tables(&ruleset()).into_keys() {
        if !had.contains_key(&head) && head.contains("noos") {
            let args: Vec<&str> = head.split_whitespace().collect();
            let mut command = vec!["nft", "delete"];
            command.extend(args);
            sudo(&command);
        }
    }
    let now = Snapshot::take();
    for path in now.files.keys() {
        if !before.files.contains_key(path) && path.to_string_lossy().contains("noos") {
            sudo(&["rm", "-rf", &path.to_string_lossy()]);
        }
    }
    for (path, entry) in &before.files {
        if let Entry::File {
            mode,
            text: Some(text),
            ..
        } = entry
            && now.files.get(path) != Some(entry)
        {
            let copy = tempfile::NamedTempFile::new().expect("a file to put back");
            std::fs::write(copy.path(), text).expect("write what the file said");
            let path = path.to_string_lossy();
            sudo(&["cp", &copy.path().to_string_lossy(), &path]);
            sudo(&["chmod", &format!("{:o}", mode & 0o7777), &path]);
        }
    }
    for (folder, names) in &now.folders {
        for name in names {
            if name.contains("noos") && !before.folders[folder].contains(name) {
                sudo(&["rm", "-rf", &format!("{folder}/{name}")]);
            }
        }
    }
    for link in &now.links {
        if link.contains("noos") && !before.links.contains(link) {
            sudo(&["ip", "link", "delete", link]);
        }
    }
    for (family, line) in &now.rules {
        if !before.rules.contains(&(family.clone(), line.clone())) {
            delete_rule(family, line);
        }
    }
    for (path, value) in &before.sysctls {
        if now.sysctls.get(path) != Some(value) {
            sudo(&["sh", "-c", "printf '%s' \"$1\" > \"$2\"", "sh", value, path]);
        }
    }
    if Snapshot::take().resolved != before.resolved || now.files != before.files {
        restart_resolved();
    }
}

fn free_low_port() -> u16 {
    (1..1024)
        .find(|port| {
            TcpStream::connect_timeout(&at(Ipv4Addr::LOCALHOST, *port), ATTEMPT)
                .is_err_and(|err| err.kind() == std::io::ErrorKind::ConnectionRefused)
        })
        .expect("a port below 1024 that nothing listens on")
}

pub(crate) fn other_ports() -> Vec<u16> {
    vec![80, 1, 22, 443, 8080, 40_000, 65535, free_port()]
}

#[test]
fn setup_reaches_a_service_on_this_node_by_name_at_any_port() {
    shared::reaches_a_service_on_this_node::<Snapshot>(|| {
        assert_eq!(getent("next.reno.noos"), [FIRST.to_string()]);
        interface_is_made_for_this_user();
    });
}

#[test]
fn setup_makes_noos0_for_the_user_with_the_routes_of_every_address_a_name_resolves_to() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let (_net, _server, _expected) = shared::next_is_set_up("next on noos0");
    interface_is_made_for_this_user();
    Snapshot::take().kept(&machine.before);
    until_resolvectl_shows("next.reno.noos", FIRST);
    for address in [FIRST, Ipv4Addr::new(100, 77, 0, 254)]
        .into_iter()
        .flat_map(both)
    {
        let shown = route_get(address);
        assert!(
            shown.contains(&format!(" dev {INTERFACE} ")),
            "`ip route get {address}` shows it going to {INTERFACE}: {shown}"
        );
    }
    until_curl("http://next.reno.noos/", "next on noos0");
}

#[test]
fn programs_that_use_only_ipv4_or_only_ipv6_reach_a_service_by_name_at_any_port() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let (_net, server, _expected) = shared::next_is_set_up("next over either");
    until_resolvectl_shows("next.reno.noos", FIRST);
    for family in ["-4", "-6"] {
        until_curl_with(&[family], "http://next.reno.noos/", "next over either");
        for port in [server.port].into_iter().chain(other_ports()) {
            until_curl_with(
                &[family],
                &format!("http://next.reno.noos:{port}/"),
                "next over either",
            );
        }
    }
    for port in [server.port, 22, 443] {
        until_answered(SocketAddr::new(v6(FIRST), port), "next over either");
    }
}

#[test]
fn setup_reaches_a_service_on_a_member_by_name_at_any_port() {
    shared::reaches_a_service_on_a_member::<Snapshot>();
}

#[test]
fn setup_reaches_next_exposed_at_3000_by_name_and_resolvectl_shows_it() {
    let Some((_machine, net, server)) = shared::next_at_3000::<Snapshot>() else {
        return;
    };
    shared::next_at_3000_is_listed(&net.this);
    until_resolvectl_shows("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "next at 3000");
    until_curl("http://next.reno.noos:3000/", "next at 3000");
    for port in other_ports() {
        until_curl(&format!("http://next.reno.noos:{port}/"), "next at 3000");
    }

    assert!(restart_resolved(), "restart systemd-resolved");
    until_resolvectl_shows("next.reno.noos", FIRST);
    until_looked_up("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "next at 3000");
    drop(server);
}

struct Namespace {
    name: &'static str,
    host: Ipv4Addr,
    host6: Ipv6Addr,
}

impl Namespace {
    fn add(name: &'static str, link: &str, subnet: u8) -> Self {
        let namespace = Self {
            name,
            host: Ipv4Addr::new(10, 77, subnet, 1),
            host6: Ipv6Addr::new(0xfd00, 0x77, u16::from(subnet), 0, 0, 0, 0, 1),
        };
        let (inside, inside6) = (
            Ipv4Addr::new(10, 77, subnet, 2),
            Ipv6Addr::new(0xfd00, 0x77, u16::from(subnet), 0, 0, 0, 0, 2),
        );
        let (host, host6) = (
            format!("{}/30", namespace.host),
            format!("{}/64", namespace.host6),
        );
        let (inside, inside6) = (format!("{inside}/30"), format!("{inside6}/64"));
        for args in [
            &["ip", "netns", "add", name][..],
            &[
                "ip", "link", "add", link, "type", "veth", "peer", "name", "eth0", "netns", name,
            ],
            &["ip", "address", "add", &host, "dev", link],
            &["ip", "-6", "address", "add", &host6, "dev", link, "nodad"],
            &["ip", "link", "set", link, "up"],
        ] {
            assert!(sudo(args).0, "`sudo {}`", args.join(" "));
        }
        for args in [
            &["ip", "link", "set", "lo", "up"][..],
            &["ip", "link", "set", "eth0", "up"],
            &["ip", "address", "add", &inside, "dev", "eth0"],
            &[
                "ip", "-6", "address", "add", &inside6, "dev", "eth0", "nodad",
            ],
        ] {
            assert!(namespace.run(args).0, "`{}` in {name}", args.join(" "));
        }
        namespace
    }

    fn inside(&self, args: &[&str]) -> Vec<String> {
        ["sudo", "-n", "ip", "netns", "exec", self.name]
            .into_iter()
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect()
    }

    fn run(&self, args: &[&str]) -> (bool, String) {
        let all = self.inside(args);
        run(
            &all[0],
            &all[1..].iter().map(String::as_str).collect::<Vec<_>>(),
        )
    }

    fn as_this_user(&self) -> Vec<String> {
        self.inside(&["sudo", "-n", "-u", &format!("#{}", uid()), "env"])
    }
}

impl Namespace {
    fn end_its_programs(&self) {
        let (_, pids) = sudo(&["ip", "netns", "pids", self.name]);
        for pid in pids.split_whitespace() {
            sudo(&["kill", "-9", pid]);
        }
    }
}

impl Drop for Namespace {
    fn drop(&mut self) {
        self.end_its_programs();
        sudo(&["ip", "netns", "delete", self.name]);
    }
}

const SERVERS_ON_22_AND_3000: &str = r#"
import socket, threading

def listen(port):
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("127.0.0.1", port))
    server.listen(64)
    return server

def ssh(client):
    client.sendall(b"SSH-2.0-noos_test_sshd_on_22\r\n")
    client.recv(256)
    client.close()

def http(client):
    head = b""
    while b"\r\n\r\n" not in head:
        more = client.recv(4096)
        if not more:
            break
        head += more
    body = b"next at 3000 in the namespace"
    client.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n" % len(body) + body)
    client.close()

def accept(server, answer):
    while True:
        client, _ = server.accept()
        threading.Thread(target=answer, args=(client,), daemon=True).start()

servers = [(listen(22), ssh), (listen(3000), http)]
print("ready", flush=True)
threading.Thread(target=accept, args=servers[1], daemon=True).start()
accept(*servers[0])
"#;

struct Servers<'a> {
    namespace: &'a Namespace,
    child: std::process::Child,
}

impl Drop for Servers<'_> {
    fn drop(&mut self) {
        self.namespace.end_its_programs();
        let _ = self.child.wait();
    }
}

fn servers_on_22_and_3000(namespace: &Namespace) -> Servers<'_> {
    let all = namespace.inside(&["python3", "-c", SERVERS_ON_22_AND_3000]);
    let mut child = Command::new(&all[0])
        .args(&all[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the servers on ports 22 and 3000");
    let mut ready = [0; 6];
    child
        .stdout
        .take()
        .expect("their output")
        .read_exact(&mut ready)
        .expect("the servers say they are ready");
    assert_eq!(&ready, b"ready\n");
    Servers { namespace, child }
}

fn has_python() -> bool {
    let found = quietly_succeeds("python3", &["--version"]);
    assert!(
        found || !on_ci(),
        "CI's Linux runners need python3, which this test needs"
    );
    if !found {
        eprintln!("skipped: this test needs python3");
    }
    found
}

#[track_caller]
fn until_ssh_reaches(name: &str, banner: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let output = Command::new("ssh")
            .args([
                "-v",
                "-F",
                "/dev/null",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
                "-o",
                "GlobalKnownHostsFile=/dev/null",
                "-o",
                "ConnectTimeout=2",
                name,
                "true",
            ])
            .stdin(Stdio::null())
            .output()
            .expect("run ssh");
        let said = String::from_utf8_lossy(&output.stderr);
        let connecting = both(FIRST)
            .into_iter()
            .any(|address| said.contains(&format!("Connecting to {name} [{address}] port 22.")));
        if connecting && said.contains(&format!("remote software version {banner}")) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`ssh {name}` didn't reach the server at {FIRST} or {} port 22:\n{said}",
            v6(FIRST)
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn ssh_reaches_the_ssh_server_of_a_service_by_name() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    if !has_python() {
        return;
    }
    let namespace = Namespace::add("noos-test-ssh", "noos-ssh0", 98);
    let _servers = servers_on_22_and_3000(&namespace);
    let this = Node::new();
    let mut member = Node::new();
    member.wrap = namespace.as_this_user();
    this.invite(&member);
    this.quiet(&["net", "name", "reno"]);
    let net = Network { this, member };
    net.member.quiet(&["expose", "ssh", "tcp:127.0.0.1:22"]);

    net.this.setup();

    net.this
        .until_dns(&listing(&net.this.server(), &[("ssh", FIRST, 22, true)]));
    net.member.quiet(&["expose", "next", "tcp:127.0.0.1:3000"]);
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", SECOND, 3000, true), ("ssh", FIRST, 22, true)],
    ));
    until_ssh_reaches("ssh.reno.noos", "noos_test_sshd_on_22");
    let label = "next at 3000 in the namespace";
    until_curl("http://next.reno.noos/", label);
    until_curl("http://next.reno.noos:3000/", label);
    for port in other_ports() {
        until_curl(&format!("http://next.reno.noos:{port}/"), label);
    }
}

#[track_caller]
fn forwarded_reaches_nothing(namespace: &Namespace, url: &str) {
    let (reached, said) = namespace.run(&["curl", "-sS", "--max-time", "2", url]);
    assert!(
        !reached,
        "`curl {url}` forwarded from another network reached a service: {said:?}"
    );
}

struct Forwarding {
    namespace: Namespace,
    server: Http,
    net: Network,
}

impl Forwarding {
    fn start(name: &'static str, link: &str, subnet: u8) -> Self {
        let namespace = Namespace::add(name, link, subnet);
        let (net, server, _expected) = shared::next_is_set_up("next for this device alone");
        for args in [
            &["sysctl", "-qw", "net.ipv4.ip_forward=1"][..],
            &["sysctl", "-qw", "net.ipv6.conf.all.forwarding=1"],
        ] {
            assert!(sudo(args).0, "`sudo {}`", args.join(" "));
        }
        let (host, host6) = (namespace.host.to_string(), namespace.host6.to_string());
        for args in [
            &["ip", "route", "add", NET, "via", &host][..],
            &["ip", "-6", "route", "add", NET6, "via", &host6],
        ] {
            assert!(
                namespace.run(args).0,
                "`{}` in the other network",
                args.join(" ")
            );
        }
        Self {
            namespace,
            server,
            net,
        }
    }

    #[track_caller]
    fn reaches_nothing(&self) {
        for address in [FIRST.to_string(), format!("[{}]", v6(FIRST))] {
            for port in [80, self.server.port, 22] {
                forwarded_reaches_nothing(&self.namespace, &format!("http://{address}:{port}/"));
            }
        }
    }

    #[track_caller]
    fn local_clients_reach_next(&self) {
        let label = "next for this device alone";
        let (host, host6) = (
            self.namespace.host.to_string(),
            self.namespace.host6.to_string(),
        );
        until_curl("http://next.reno.noos/", label);
        until_curl_with(&["-6"], "http://next.reno.noos/", label);
        until_curl_with(&["--interface", &host], "http://next.reno.noos/", label);
        until_curl_with(
            &["-6", "--interface", &host6],
            "http://next.reno.noos/",
            label,
        );
    }
}

#[test]
fn connections_forwarded_from_another_network_reach_no_service() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let forwarding = Forwarding::start("noos-test-fwd", "noos-fwd0", 97);
    forwarding.local_clients_reach_next();

    forwarding.reaches_nothing();

    forwarding.local_clients_reach_next();
}

const MASQUERADE: &str = "noos_test_masquerade";

const TUNNEL: &str = "noos-wg0";

const TUNNEL_TABLE: &str = "51820";

struct FullTunnel;

impl FullTunnel {
    fn up() -> Self {
        for args in [
            &["ip", "link", "add", TUNNEL, "type", "dummy"][..],
            &["ip", "link", "set", TUNNEL, "up"],
        ] {
            assert!(sudo(args).0, "`sudo {}`", args.join(" "));
        }
        for family in ["-4", "-6"] {
            for args in [
                &[
                    "ip",
                    family,
                    "route",
                    "add",
                    "default",
                    "dev",
                    TUNNEL,
                    "table",
                    TUNNEL_TABLE,
                ][..],
                &[
                    "ip",
                    family,
                    "rule",
                    "add",
                    "not",
                    "fwmark",
                    TUNNEL_TABLE,
                    "table",
                    TUNNEL_TABLE,
                ],
                &[
                    "ip",
                    family,
                    "rule",
                    "add",
                    "table",
                    "main",
                    "suppress_prefixlength",
                    "0",
                ],
            ] {
                assert!(sudo(args).0, "`sudo {}`", args.join(" "));
            }
        }
        FullTunnel
    }
}

impl Drop for FullTunnel {
    fn drop(&mut self) {
        for family in ["-4", "-6"] {
            sudo(&[
                "ip",
                family,
                "rule",
                "delete",
                "table",
                "main",
                "suppress_prefixlength",
                "0",
            ]);
            sudo(&[
                "ip",
                family,
                "rule",
                "delete",
                "not",
                "fwmark",
                TUNNEL_TABLE,
                "table",
                TUNNEL_TABLE,
            ]);
        }
        sudo(&["ip", "link", "delete", TUNNEL]);
    }
}

const LAN: &str = "noos-lan0";

struct Lan;

impl Lan {
    fn add() -> Self {
        for args in [
            &["ip", "link", "add", LAN, "type", "dummy"][..],
            &["ip", "link", "set", LAN, "up"],
            &["ip", "address", "add", "10.77.95.1/24", "dev", LAN],
            &[
                "ip",
                "-6",
                "address",
                "add",
                "fd00:77:95::1/64",
                "dev",
                LAN,
                "nodad",
            ],
            &["ip", "route", "add", "100.77.0.200/32", "dev", LAN],
            &[
                "ip",
                "-6",
                "route",
                "add",
                "fd6e:6f6f:7300:77::c8/128",
                "dev",
                LAN,
            ],
        ] {
            assert!(sudo(args).0, "`sudo {}`", args.join(" "));
        }
        Lan
    }
}

impl Drop for Lan {
    fn drop(&mut self) {
        sudo(&["ip", "link", "delete", LAN]);
    }
}

#[track_caller]
fn goes_through(address: &str, link: &str) {
    let address: IpAddr = address.parse().expect("an address");
    let shown = route_get(address);
    assert!(
        shown.contains(&format!(" dev {link} ")),
        "`ip route get {address}` shows it going through {link}: {shown}"
    );
}

#[track_caller]
fn routes_go_where_they_did(forwarding: &Forwarding, tunnel_up: bool) {
    for address in [
        "10.77.95.5",
        "fd00:77:95::5",
        "100.77.0.200",
        "fd6e:6f6f:7300:77::c8",
    ] {
        goes_through(address, LAN);
    }
    if tunnel_up {
        for address in ["192.0.2.1", "2001:db8::1"] {
            goes_through(address, TUNNEL);
        }
    }
    forwarding.local_clients_reach_next();
    forwarding.reaches_nothing();
}

#[test]
fn connections_forwarded_and_masqueraded_from_another_network_reach_no_service() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let forwarding = Forwarding::start("noos-test-nat", "noos-nat0", 96);
    for family in ["ip", "ip6"] {
        let source = if family == "ip" {
            "10.77.96.0/30"
        } else {
            "fd00:77:96::/64"
        };
        let saddr = format!("{family} saddr {source} masquerade");
        for args in [
            vec!["nft", "add", "table", family, MASQUERADE],
            vec![
                "nft",
                "add",
                "chain",
                family,
                MASQUERADE,
                "postrouting",
                "{ type nat hook postrouting priority srcnat; }",
            ],
            vec![
                "nft",
                "add",
                "rule",
                family,
                MASQUERADE,
                "postrouting",
                &saddr,
            ],
        ] {
            assert!(sudo(&args).0, "`sudo {}`", args.join(" "));
        }
    }
    forwarding.local_clients_reach_next();

    forwarding.reaches_nothing();
    forwarding.local_clients_reach_next();

    let _lan = Lan::add();
    routes_go_where_they_did(&forwarding, false);

    let tunnel = FullTunnel::up();
    routes_go_where_they_did(&forwarding, true);
    forwarding.net.this.setup();
    routes_go_where_they_did(&forwarding, true);

    sudo(&["systemctl", "stop", UNIT]);
    sudo(&["ip", "link", "delete", INTERFACE]);
    for (family, line) in rules() {
        delete_rule(&family, &line);
    }
    drop(tunnel);
    let _tunnel = FullTunnel::up();
    assert!(sudo(&["systemctl", "start", UNIT]).0, "the unit runs");
    interface_is_made_for_this_user();
    routes_go_where_they_did(&forwarding, true);
    forwarding.net.this.setup();
    routes_go_where_they_did(&forwarding, true);
    for family in ["ip", "ip6"] {
        sudo(&["nft", "delete", "table", family, MASQUERADE]);
    }
}

#[test]
fn a_service_at_a_port_below_1024_is_listening_after_setup() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let net = Network::start();
    let low = free_low_port();
    net.this
        .quiet(&["expose", "low", &format!("tcp:127.0.0.1:{low}")]);

    net.this.setup();

    net.this
        .until_dns(&listing(&net.this.server(), &[("low", FIRST, low, true)]));
    for port in [low].into_iter().chain(other_ports()) {
        closed_without_any_bytes(at(FIRST, port));
        closed_without_any_bytes(SocketAddr::new(v6(FIRST), port));
    }
}

#[test]
fn each_address_goes_to_its_own_service_at_any_port() {
    shared::each_address_goes_to_its_own_service::<Snapshot>(true);
}

#[test]
fn addresses_above_127_77_0_254_are_reached_at_any_port() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let (last, above) = (
        Ipv4Addr::new(127, 77, 0, 254),
        Ipv4Addr::new(127, 77, 0, 255),
    );
    let net = Network::start_with(|node| node.env("NOOS_TEST_DNS_ADDRESSES", "127.77.0.254"));
    let (at_last, at_above) = (Http::serve("at .254"), Http::serve("at .255"));
    net.this.quiet(&["expose", "last", &at_last.tcp()]);
    net.this.quiet(&["dns", "on"]);
    net.this.until_dns(&loopback_listing(
        &net.this.server(),
        &[("last", last, at_last.port, true)],
    ));
    net.this.quiet(&["expose", "above", &at_above.tcp()]);
    net.this.until_dns(&loopback_listing(
        &net.this.server(),
        &[
            ("above", above, at_above.port, true),
            ("last", last, at_last.port, true),
        ],
    ));

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[
            ("above", SECOND, at_above.port, true),
            ("last", FIRST, at_last.port, true),
        ],
    ));
    until_looked_up("above.reno.noos", SECOND);
    until_curl("http://above.reno.noos/", "at .255");
    for port in [at_last.port, at_above.port]
        .into_iter()
        .chain(other_ports())
    {
        until_answered(at(FIRST, port), "at .254");
        until_answered(at(SECOND, port), "at .255");
        until_answered(SocketAddr::new(v6(SECOND), port), "at .255");
    }
}

#[test]
fn a_connection_no_node_accepts_is_closed_without_any_bytes_at_any_port() {
    shared::a_connection_no_node_accepts_is_closed_without_any_bytes::<Snapshot>(|other| {
        closed_without_any_bytes(SocketAddr::new(v6(FIRST), other));
        unreachable(SocketAddr::new(v6(UNASSIGNED), other));
    });
}

#[test]
fn setup_is_kept_by_the_system() {
    let Some((_machine, net, kept)) = shared::kept_running::<Snapshot>("kept by the system") else {
        return;
    };
    assert_eq!(
        unit_enabled(),
        (true, "enabled\n".to_owned()),
        "`systemctl is-enabled {UNIT}`"
    );
    let program = unit_program().expect("the unit runs a program");
    let meta = std::fs::metadata(&program)
        .unwrap_or_else(|err| panic!("{} is there: {err}", program.display()));
    assert_eq!(meta.uid(), 0, "{} is root's", program.display());
    assert_eq!(
        meta.permissions().mode() & 0o022,
        0,
        "only root can write to {}",
        program.display()
    );

    assert!(restart_resolved(), "restart systemd-resolved");
    until_looked_up("kept.reno.noos", FIRST);
    let gone = free_port();
    sudo(&["systemctl", "stop", UNIT]);
    sudo(&["ip", "link", "delete", INTERFACE]);
    assert!(!has_interface(), "the test took {INTERFACE} away");
    assert!(!routed_to_interface("-4", NET), "its route went with it");
    unreachable(at(FIRST, gone));
    assert!(sudo(&["systemctl", "start", UNIT]).0, "the unit runs");
    interface_is_made_for_this_user();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("kept", FIRST, kept.port, true)],
    ));
    until_looked_up("kept.reno.noos", FIRST);
    for port in [kept.port, gone].into_iter().chain(other_ports()) {
        until_curl(
            &format!("http://kept.reno.noos:{port}/"),
            "kept by the system",
        );
    }
}

struct TheirTable {
    name: String,
}

impl TheirTable {
    fn load(port: u16) -> Self {
        let name = format!("theirs_{}", std::process::id());
        let rules = format!(
            "table ip {name} {{\n\tchain output {{\n\t\ttype nat hook output priority -100;\n\t\t\
             ip daddr 127.78.0.1 tcp dport 9 dnat to 127.0.0.1:{port}\n\t}}\n}}\n"
        );
        let mut nft = Command::new("sudo")
            .args(["-n", "nft", "-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("run nft");
        nft.stdin
            .take()
            .expect("a piped stdin")
            .write_all(rules.as_bytes())
            .expect("send nft the rules");
        assert!(
            nft.wait().expect("wait for nft").success(),
            "load their table"
        );
        Self { name }
    }
}

impl Drop for TheirTable {
    fn drop(&mut self) {
        sudo(&["nft", "delete", "table", "ip", &self.name]);
    }
}

#[test]
fn setup_leaves_the_firewall_and_other_loopback_connections_alone() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let theirs_server = Http::serve("their rule's server");
    let theirs = TheirTable::load(theirs_server.port);
    let before = Snapshot::take();
    until_answered(at(Ipv4Addr::new(127, 78, 0, 1), 9), "their rule's server");
    let (net, server, other) = shared::alone_is_set_up();
    Snapshot::take().kept(&before);
    assert!(
        tables(&ruleset()).contains_key(&format!("table ip {}", theirs.name)),
        "their table is there"
    );
    until_answered(at(Ipv4Addr::new(127, 78, 0, 1), 9), "their rule's server");

    assert_eq!(
        get(at(Ipv4Addr::LOCALHOST, server.port)).as_deref(),
        Ok("the server itself")
    );
    assert_eq!(
        get(at(Ipv4Addr::LOCALHOST, other.port)).as_deref(),
        Ok("another server")
    );
    for address in [Ipv4Addr::LOCALHOST, Ipv4Addr::new(127, 0, 0, 2)] {
        shared::a_listener_takes_a_connection(address);
    }

    net.this.quiet(&["dns", "remove"]);
    until_answered(at(Ipv4Addr::new(127, 78, 0, 1), 9), "their rule's server");
    assert_eq!(Snapshot::take(), before, "the device is as it was");
}

#[test]
fn names_not_ending_in_noos_resolve_as_before() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let host = run("hostname", &[]).1.trim().to_owned();
    let local: Vec<(String, Vec<String>)> = ["localhost", host.as_str()]
        .into_iter()
        .map(|name| (name.to_owned(), getent(name)))
        .filter(|(_, found)| !found.is_empty())
        .collect();
    let internet = !getent("github.com").is_empty();
    let (_net, _server) = shared::next_served("http://next.reno.noos/");
    for (name, found) in &local {
        assert_eq!(&getent(name), found, "{name} resolves as before");
    }
    if internet {
        let deadline = Instant::now() + WAIT;
        while getent("github.com").is_empty() {
            assert!(Instant::now() < deadline, "github.com resolves as before");
            thread::sleep(Duration::from_millis(200));
        }
    } else {
        assert!(!on_ci(), "CI's runners resolve github.com");
    }
}

const ORDINARY: Ipv4Addr = Ipv4Addr::new(127, 78, 9, 9);

const DROP_INS: &str = "/etc/systemd/resolved.conf.d";

const READ_DROP_INS: [&str; 5] = [
    DROP_INS,
    "/run/systemd/resolved.conf.d",
    "/usr/local/lib/systemd/resolved.conf.d",
    "/usr/lib/systemd/resolved.conf.d",
    "/lib/systemd/resolved.conf.d",
];

const EMPTY_DNS: &str = "[Resolve]\nDNS=\n";

fn drop_in_names() -> Vec<String> {
    let mut all = BTreeSet::new();
    for folder in READ_DROP_INS {
        all.extend(names(folder));
    }
    all.into_iter().collect()
}

struct DropIn {
    path: PathBuf,
    made_dir: bool,
}

impl DropIn {
    fn write(name: &str, text: &str) -> Self {
        let made_dir = !Path::new(DROP_INS).exists();
        assert!(sudo(&["mkdir", "-p", DROP_INS]).0, "make {DROP_INS}");
        let drop_in = Self {
            path: Path::new(DROP_INS).join(name),
            made_dir,
        };
        let settings = tempfile::NamedTempFile::new().expect("a file for the settings");
        std::fs::write(settings.path(), text).expect("write the settings");
        let path = drop_in.path.to_string_lossy().into_owned();
        assert!(sudo(&["cp", &settings.path().to_string_lossy(), &path]).0);
        assert!(sudo(&["chmod", "644", &path]).0);
        drop_in
    }
}

impl Drop for DropIn {
    fn drop(&mut self) {
        sudo(&["rm", "-f", &self.path.to_string_lossy()]);
        if self.made_dir {
            sudo(&["rmdir", DROP_INS]);
        }
        restart_resolved();
    }
}

struct GlobalDns {
    port: u16,
    drop_in: Option<DropIn>,
    _background: Background,
}

impl GlobalDns {
    fn serve() -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, free_port())).expect("a DNS socket");
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("a DNS socket that can be stopped");
        let port = socket.local_addr().expect("its address").port();
        let background = Background::spawn(move |stopping| {
            let mut query = [0; 1500];
            while !Background::stopped(&stopping) {
                if let Ok((len, from)) = socket.recv_from(&mut query)
                    && let Some(answer) = global_answer(&query[..len])
                {
                    let _ = socket.send_to(&answer, from);
                }
            }
        });
        Self {
            port,
            drop_in: None,
            _background: background,
        }
    }

    fn start() -> Self {
        let mut global = Self::serve();
        global.point_resolved_at_it(&noos_cli::resolved_conf::drop_in_after(&drop_in_names()));
        global
    }

    fn server(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn point_resolved_at_it(&mut self, name: &str) {
        self.drop_in = Some(DropIn::write(
            name,
            &format!("[Resolve]\nDNS={}\nDomains=~example\n", self.server()),
        ));
        assert!(restart_resolved(), "restart systemd-resolved");
        let files: Vec<String> = names(DROP_INS).into_iter().collect();
        if let Some(missing) = noos_cli::resolved_conf::global_dns_missing(
            &self.server(),
            &run("resolvectl", &["dns"]).1,
            &files,
        ) {
            panic!("{missing}");
        }
        until_looked_up("ordinary.example", ORDINARY);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Resolved {
    drop_ins: BTreeMap<PathBuf, Entry>,
    running: bool,
    global: (String, String),
}

impl Resolved {
    fn take() -> Self {
        let mut drop_ins = BTreeMap::new();
        walk(Path::new(DROP_INS), &mut drop_ins);
        let global = |args: &[&str]| {
            run("resolvectl", args)
                .1
                .lines()
                .find(|line| line.starts_with("Global:"))
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            drop_ins,
            running: resolved_running(),
            global: (global(&["dns"]), global(&["domain"])),
        }
    }
}

fn global_answer(query: &[u8]) -> Option<Vec<u8>> {
    if query.len() < 12 || query[2] & 0x80 != 0 || query[4..6] != [0, 1] {
        return None;
    }
    let mut at = 12;
    let mut labels = Vec::new();
    loop {
        let len = usize::from(*query.get(at)?);
        at += 1;
        if len == 0 {
            break;
        }
        labels.push(String::from_utf8_lossy(query.get(at..at + len)?).to_ascii_lowercase());
        at += len;
    }
    let question = query.get(12..at + 4)?;
    let qtype = u16::from_be_bytes([query[at], query[at + 1]]);
    let known = labels == ["ordinary", "example"];
    let answers = u8::from(known && qtype == 1);
    let rcode = if known { 0 } else { 3 };
    let mut answer = vec![
        query[0],
        query[1],
        0x80 | (query[2] & 0x79),
        0x80 | rcode,
        0,
        1,
        0,
        answers,
        0,
        0,
        0,
        0,
    ];
    answer.extend_from_slice(question);
    if answers == 1 {
        answer.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 5, 0, 4]);
        answer.extend_from_slice(&ORDINARY.octets());
    }
    Some(answer)
}

fn sends_noos_names_past(global: GlobalDns) -> Network {
    let net = Network::start();
    let server = Http::serve("next");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    assert_eq!(
        looked_up("next.reno.noos"),
        Vec::<Ipv4Addr>::new(),
        "the global DNS server knows no .noos name"
    );

    net.this.setup();

    for restart in [false, true] {
        if restart {
            assert!(restart_resolved(), "restart systemd-resolved");
        }
        until_looked_up("next.reno.noos", FIRST);
        until_resolvectl_shows("next.reno.noos", FIRST);
        until_curl("http://next.reno.noos/", "next");
        until_looked_up("ordinary.example", ORDINARY);
    }
    drop(global);
    net
}

#[test]
fn setup_sends_noos_names_to_the_node_past_a_global_dns_server() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    sends_noos_names_past(GlobalDns::start());
}

fn past_a_later_drop_in_that_empties_dns(name: &str) {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let empty = DropIn::write(name, EMPTY_DNS);
    assert!(restart_resolved(), "restart systemd-resolved");
    let before = Resolved::take();

    let net = sends_noos_names_past(GlobalDns::start());
    net.this.quiet(&["dns", "remove"]);

    assert_eq!(
        Resolved::take(),
        before,
        "{DROP_INS} holds what it held before, and systemd-resolved runs with it"
    );
    drop(empty);
}

#[test]
fn setup_sends_noos_names_past_a_global_dns_server_and_a_90_drop_in_that_empties_dns() {
    past_a_later_drop_in_that_empties_dns("90-noos-test-empty-dns.conf");
}

#[test]
fn setup_sends_noos_names_past_a_global_dns_server_and_a_drop_in_after_99_that_empties_dns() {
    past_a_later_drop_in_that_empties_dns("zz-noos-test-empty-dns.conf");
}

#[test]
fn the_global_dns_server_leaves_the_drop_ins_and_systemd_resolved_as_they_were() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let before = Resolved::take();
    let global = GlobalDns::start();
    assert_ne!(
        Resolved::take(),
        before,
        "the global DNS server has a drop-in"
    );
    drop(global);
    assert_eq!(
        Resolved::take(),
        before,
        "{DROP_INS} holds what it held before, and systemd-resolved runs with it"
    );
}

#[test]
fn a_global_dns_server_that_systemd_resolved_drops_fails_at_once_naming_the_drop_ins() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let empty = DropIn::write("90-noos-test-empty-dns.conf", EMPTY_DNS);
    let mut files = names(DROP_INS);
    files.insert("00-noos-test-global.conf".to_owned());
    let mut global = GlobalDns::serve();

    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        global.point_resolved_at_it("00-noos-test-global.conf");
    }));

    let message = failed.expect_err("the test's setup fails");
    let message = message
        .downcast_ref::<String>()
        .expect("a message that says why");
    assert_eq!(
        *message,
        format!(
            "`resolvectl dns` shows no {} among the global DNS servers; {DROP_INS} holds {}",
            global.server(),
            files.into_iter().collect::<Vec<_>>().join(", ")
        )
    );
    drop(global);
    drop(empty);
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

#[test]
fn the_global_drop_in_is_named_99_when_that_sorts_after_every_other() {
    for names in [
        vec![],
        vec!["00-noos-test-global.conf"],
        vec!["90-egress-proxy.conf", "50-a.conf"],
        vec!["99-noos-test-global.con", "1.conf"],
    ] {
        assert_eq!(
            noos_cli::resolved_conf::drop_in_after(&strings(&names)),
            "99-noos-test-global.conf",
            "the drop-in after {names:?}"
        );
    }
}

#[test]
fn the_global_drop_in_is_named_after_the_last_drop_in_by_bytes() {
    for (names, expected) in [
        (
            vec!["zz-noos-test-empty-dns.conf", "90-egress-proxy.conf"],
            "zz-noos-test-empty-dns.conf-noos-test-global.conf",
        ),
        (
            vec!["99-noos-test-global.conf"],
            "99-noos-test-global.conf-noos-test-global.conf",
        ),
        (
            vec!["a.conf", "Z.conf", "99-z.conf"],
            "a.conf-noos-test-global.conf",
        ),
        (vec!["Z.conf", "50-a.conf"], "Z.conf-noos-test-global.conf"),
        (vec!["~b", "zz.conf"], "~b-noos-test-global.conf"),
    ] {
        assert_eq!(
            noos_cli::resolved_conf::drop_in_after(&strings(&names)),
            expected,
            "the drop-in after {names:?}"
        );
    }
}

#[test]
fn a_global_dns_server_that_resolvectl_lists_is_not_missing() {
    for shown in [
        "Global: 127.0.0.1:5380\nLink 2 (eth0): 10.0.0.1\n",
        "Link 2 (eth0): 10.0.0.1\nGlobal: 10.0.0.53 127.0.0.1:5380 ::1\n",
        "Global: 127.0.0.1:5380",
    ] {
        assert_eq!(
            noos_cli::resolved_conf::global_dns_missing(
                "127.0.0.1:5380",
                shown,
                &strings(&["99-noos-test-global.conf"])
            ),
            None,
            "`resolvectl dns` shows:\n{shown}"
        );
    }
}

#[test]
fn a_global_dns_server_that_resolvectl_does_not_list_is_missing() {
    for shown in [
        "Global:\nLink 2 (eth0): 10.0.0.1\n",
        "Global:\nLink 2 (eth0): 127.0.0.1:5380\n",
        "Global: 127.0.0.1:53800 127.0.0.1\n",
        "Global: 127.0.0.1:538\n",
        "Link 2 (eth0): 127.0.0.1:5380\n",
        "",
    ] {
        assert_eq!(
            noos_cli::resolved_conf::global_dns_missing(
                "127.0.0.1:5380",
                shown,
                &strings(&[
                    "90-egress-proxy.conf",
                    "00-noos-test-global.conf",
                    "50-a.conf"
                ])
            )
            .as_deref(),
            Some(
                "`resolvectl dns` shows no 127.0.0.1:5380 among the global DNS servers; \
                 /etc/systemd/resolved.conf.d holds 00-noos-test-global.conf, 50-a.conf, \
                 90-egress-proxy.conf"
            ),
            "`resolvectl dns` shows:\n{shown}"
        );
    }
    assert_eq!(
        noos_cli::resolved_conf::global_dns_missing(
            "127.0.0.1:1053",
            "Global:\n",
            &strings(&["b.conf", "A.conf"])
        )
        .as_deref(),
        Some(
            "`resolvectl dns` shows no 127.0.0.1:1053 among the global DNS servers; \
             /etc/systemd/resolved.conf.d holds A.conf, b.conf"
        )
    );
}

#[test]
fn setup_again_points_lookups_where_the_node_answers_now() {
    let Some((machine, mut net, first)) = shared::first_is_served_twice::<Snapshot>() else {
        return;
    };
    until_looked_up("first.reno.noos", FIRST);
    until_curl("http://first.reno.noos/", "before the restart");

    net.this.stop();
    net.this.answer_on(free_port());
    net.this.setup();

    let second = Http::serve("after the restart");
    net.this.quiet(&["expose", "second", &second.tcp()]);
    let address = SECOND;
    net.this.until_dns(&listing(
        &net.this.server(),
        &[
            ("first", FIRST, first.port, true),
            ("second", address, second.port, true),
        ],
    ));
    until_looked_up("second.reno.noos", address);
    until_looked_up("first.reno.noos", FIRST);
    until_curl("http://second.reno.noos/", "after the restart");
    Snapshot::take().kept(&machine.before);
}

#[test]
fn setup_while_the_node_cannot_answer_points_lookups_there_all_the_same() {
    shared::while_the_node_cannot_answer_points_lookups_there_all_the_same::<Snapshot>(|_held| {});
}

#[test]
fn setup_points_lookups_at_the_numeric_address_of_the_host() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let mut net = Network::start_with(|node| {
        node.env("NOOS_DNS_ADDRESS", &format!("localhost:{}", free_port()));
    });
    let server = Http::serve("by number");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_looked_up("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "by number");

    if UdpSocket::bind("[::1]:0").is_err() {
        assert!(!on_ci(), "CI's runners have IPv6 on their loopback");
        return;
    }
    net.this.stop();
    net.this
        .env("NOOS_DNS_ADDRESS", &format!("[::1]:{}", free_port()));
    net.this.setup();
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    until_looked_up("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "by number");
}

#[test]
fn setup_with_a_restrictive_umask_reaches_a_service_at_any_port() {
    shared::setup_with_a_restrictive_umask_reaches_a_service::<Snapshot>(|| {});
}

struct Sink {
    port: u16,
    got: Arc<Mutex<Vec<u8>>>,
    taken: Arc<AtomicUsize>,
    _background: Background,
}

impl Sink {
    fn first_free(ip: Ipv4Addr, from: u16) -> Self {
        (from..=40_999)
            .find_map(|port| Self::on(at(ip, port)).ok())
            .unwrap_or_else(|| panic!("a port on {ip} from {from} to 40999 that is free"))
    }

    fn on(addr: SocketAddr) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        listener
            .set_nonblocking(true)
            .expect("a listener that can be stopped");
        let got = Arc::new(Mutex::new(Vec::new()));
        let keeping = Arc::clone(&got);
        let taken = Arc::new(AtomicUsize::new(0));
        let counting = Arc::clone(&taken);
        let background = Background::spawn(move |stopping| {
            while !Background::stopped(&stopping) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        counting.fetch_add(1, Ordering::SeqCst);
                        let keeping = Arc::clone(&keeping);
                        thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(WAIT));
                            let mut bytes = Vec::new();
                            let _ = stream.read_to_end(&mut bytes);
                            keeping
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .extend(bytes);
                        });
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        Ok(Self {
            port: addr.port(),
            got,
            taken,
            _background: background,
        })
    }

    fn taken(&self) -> usize {
        self.taken.load(Ordering::SeqCst)
    }

    fn got(&self) -> Vec<u8> {
        self.got
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[test]
fn setup_sends_the_ports_where_no_other_program_listens() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let theirs = Sink::first_free(Ipv4Addr::UNSPECIFIED, 40_000);
    let (_net, server, _expected) = shared::next_is_set_up("not theirs");
    shared::next_at_every_port(&server, "not theirs");
    assert_eq!(theirs.got(), b"", "the other program was sent nothing");
}

#[test]
fn listeners_of_other_programs_on_localhost_get_none_of_the_connections() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let mut others = vec![Sink::first_free(Ipv4Addr::LOCALHOST, 40_000)];
    others.push(Sink::first_free(Ipv4Addr::LOCALHOST, others[0].port + 1));
    others.push(Sink::first_free(
        Ipv4Addr::LOCALHOST,
        40_254.max(others[1].port + 1),
    ));
    let _net = shared::listeners_reach_only_their_own_services();
    for other in &others {
        assert_eq!(other.got(), b"", "a listener on 127.0.0.1 was sent nothing");
    }
}

#[test]
fn remove_undoes_everything_setup_did() {
    let Some((machine, net, gone)) = shared::gone_exposed::<Snapshot>() else {
        return;
    };
    let ports: Vec<u16> = [gone.port].into_iter().chain(other_ports()).collect();
    let reached: Vec<bool> = ports.iter().map(|port| reaches(at(FIRST, *port))).collect();
    assert!(
        !reached[0],
        "nothing reaches the service's own port before the setup"
    );
    net.this.setup();
    until_curl("http://gone.reno.noos/", "before the remove");
    let program = unit_program().expect("the unit runs a program");

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(net.this.dns(), "off\n");
    assert!(!has_table(), "there is no nftables table `ip noos`");
    assert!(
        !run("ip", &["link", "show", INTERFACE]).0,
        "`ip link show {INTERFACE}` fails"
    );
    assert!(!routed_to_interface("-4", NET), "`ip route` has no {NET}");
    assert!(
        !routed_to_interface("-6", NET6),
        "`ip -6 route` has no {NET6}"
    );
    assert_eq!(routes(), machine.before.routes, "no route of noos is left");
    assert_eq!(
        unit_property("LoadState"),
        "not-found",
        "systemd has no {UNIT}"
    );
    assert!(!unit_enabled().0, "`systemctl is-enabled {UNIT}` fails");
    assert_eq!(
        program.exists(),
        machine.before.had(&program),
        "{} is there only if it was before the setup",
        program.display()
    );
    assert_eq!(
        looked_up("gone.reno.noos"),
        Vec::<Ipv4Addr>::new(),
        "nothing resolves the name"
    );
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
    for (port, reached) in ports.into_iter().zip(reached) {
        if reached {
            assert!(
                reaches(at(FIRST, port)),
                "a connection to {FIRST}:{port} is made, as before the setup"
            );
        } else {
            unreachable(at(FIRST, port));
        }
    }
}

#[test]
fn a_state_folder_that_was_there_stays_as_it_was() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let folder = Path::new("/var/lib/noos");
    assert!(sudo(&["mkdir", "-m", "711", "/var/lib/noos"]).0);
    let (net, _server) = shared::next_served("http://next.reno.noos:1/");
    let mode = |path: &Path| {
        std::fs::metadata(path)
            .map(|meta| meta.mode() & 0o7777)
            .ok()
    };
    assert_eq!(
        mode(folder),
        Some(0o711),
        "its permissions are as they were"
    );

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(mode(folder), Some(0o711), "it is there, as it was");
    assert_eq!(
        sudo(&["ls", "-A", "/var/lib/noos"]),
        (true, String::new()),
        "the setup's files are gone from it"
    );
    sudo(&["rmdir", "/var/lib/noos"]);
}

#[test]
fn remove_on_a_device_that_is_not_set_up_does_nothing_at_all() {
    shared::remove_when_no_setup_was_done_changes_nothing::<Snapshot>("the device is as it was");
}

#[test]
fn setup_without_administrator_rights_changes_nothing() {
    shared::setup_without_administrator_rights_changes_nothing::<Snapshot>(
        "the device is as it was",
    );
}

#[test]
fn remove_without_administrator_rights_changes_nothing() {
    shared::remove_without_administrator_rights_changes_nothing::<Snapshot>(
        "the device is still set up",
        true,
        clean,
    );
}

#[test]
fn ctrl_c_at_the_prompt_is_a_refusal() {
    shared::ctrl_c_at_the_prompt_is_a_refusal::<Snapshot>(
        "the device is as it was",
        "the device is still set up",
    );
}

#[test]
fn a_failing_step_says_what_is_left_and_remove_undoes_it() {
    shared::a_failing_step_says_what_is_left::<Snapshot>("unit", "device", |node| {
        assert_eq!(node.dns(), "off\n");
    });
}

#[test]
fn setup_whose_node_cannot_start_says_so_and_runs_again() {
    shared::setup_whose_node_cannot_start::<Snapshot>("device", || {
        assert_eq!(
            unit_enabled(),
            (true, "enabled\n".to_owned()),
            "the device is set up"
        );
    });
}

#[test]
fn remove_whose_node_cannot_start_says_so_and_runs_again() {
    shared::remove_whose_node_cannot_start::<Snapshot>("device", || {
        assert!(!unit_known(), "the device's setup is undone");
    });
}

const PEER: &str = "noos-peer0";

const PEER_TABLE: &str = "5277";

struct Peer;

impl Peer {
    fn add() -> Self {
        let peer = Peer;
        for args in [
            &["ip", "link", "add", PEER, "type", "dummy"][..],
            &["ip", "link", "set", PEER, "up"],
            &["ip", "address", "add", "100.77.0.1/32", "dev", PEER],
            &["ip", "route", "add", "100.77.0.2/32", "dev", PEER],
            &[
                "ip",
                "route",
                "add",
                "100.77.0.3/32",
                "dev",
                PEER,
                "table",
                PEER_TABLE,
            ],
            &["ip", "rule", "add", "pref", PEER_TABLE, "table", PEER_TABLE],
        ] {
            assert!(sudo(args).0, "`sudo {}`", args.join(" "));
        }
        peer
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        sudo(&["ip", "rule", "delete", "pref", PEER_TABLE]);
        sudo(&["ip", "link", "delete", PEER]);
    }
}

#[test]
fn no_name_takes_an_address_another_interface_has_a_more_specific_route_for() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let peer = Peer::add();
    let theirs: Vec<IpAddr> = (1..=3)
        .map(|n| IpAddr::V4(Ipv4Addr::new(100, 77, 0, n)))
        .collect();
    let routed: Vec<String> = theirs.iter().map(|address| route_get(*address)).collect();
    let their_listener =
        TcpListener::bind((Ipv4Addr::new(100, 77, 0, 1), 0)).expect("listen on the peer's address");
    let net = Network::start();
    let (a, b) = (
        Http::serve("a past the peer"),
        Http::serve("b past the peer"),
    );
    net.this.quiet(&["expose", "a", &a.tcp()]);

    net.this.setup();

    let (fourth, fifth) = (Ipv4Addr::new(100, 77, 0, 4), Ipv4Addr::new(100, 77, 0, 5));
    net.this
        .until_dns(&listing(&net.this.server(), &[("a", fourth, a.port, true)]));
    net.this.quiet(&["expose", "b", &b.tcp()]);
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("a", fourth, a.port, true), ("b", fifth, b.port, true)],
    ));
    until_resolvectl_shows("a.reno.noos", fourth);
    until_resolvectl_shows("b.reno.noos", fifth);
    for port in [a.port].into_iter().chain(other_ports()) {
        until_curl(&format!("http://a.reno.noos:{port}/"), "a past the peer");
    }
    until_curl("http://b.reno.noos/", "b past the peer");
    for (address, shown) in theirs.into_iter().zip(routed) {
        assert_eq!(
            route_get(address),
            shown,
            "connections to {address} still go where they did"
        );
    }
    let theirs = their_listener.local_addr().expect("its address");
    let _client = TcpStream::connect_timeout(&theirs, WAIT)
        .unwrap_or_else(|err| panic!("a connection to {theirs} is made: {err}"));
    their_listener
        .accept()
        .expect("the program on the peer's address takes the connection");
    drop(peer);
}

const LATER_PEER: &str = "noos-peer1";

struct LaterPeer {
    link: &'static str,
}

impl LaterPeer {
    fn add() -> Self {
        let peer = LaterPeer { link: LATER_PEER };
        for args in [
            &["ip", "link", "add", peer.link, "type", "dummy"][..],
            &["ip", "link", "set", peer.link, "up"],
        ] {
            assert!(sudo(args).0, "`sudo {}`", args.join(" "));
        }
        peer
    }

    fn route(&self, address: Ipv4Addr) {
        let net = format!("{address}/32");
        let args = ["ip", "route", "add", &net, "dev", self.link];
        assert!(sudo(&args).0, "`sudo {}`", args.join(" "));
    }
}

impl Drop for LaterPeer {
    fn drop(&mut self) {
        sudo(&["ip", "link", "delete", self.link]);
    }
}

#[track_caller]
fn moved_to(net: &Network, server: &Http, address: Ipv4Addr) {
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("a", address, server.port, true)],
    ));
    sudo(&["resolvectl", "flush-caches"]);
    until_looked_up("a.reno.noos", address);
    until_resolvectl_shows("a.reno.noos", address);
    until_curl("http://a.reno.noos/", "a moves");
    until_curl_with(&["-6"], "http://a.reno.noos/", "a moves");
}

#[test]
fn a_name_leaves_an_address_another_interface_takes_a_route_for_later() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let net = Network::start();
    let a = Http::serve("a moves");
    net.this.quiet(&["expose", "a", &a.tcp()]);
    net.this.setup();
    moved_to(&net, &a, FIRST);
    let peer = LaterPeer::add();

    peer.route(FIRST);

    moved_to(&net, &a, SECOND);
    assert!(
        route_get(IpAddr::V4(FIRST)).contains(&format!(" dev {LATER_PEER} ")),
        "connections to {FIRST} still go to {LATER_PEER}"
    );

    net.this.stop();
    let third = Ipv4Addr::new(100, 77, 0, 3);
    peer.route(SECOND);
    net.this.quiet(&["start"]);

    moved_to(&net, &a, third);
    for address in [FIRST, SECOND] {
        assert!(
            route_get(IpAddr::V4(address)).contains(&format!(" dev {LATER_PEER} ")),
            "connections to {address} still go to {LATER_PEER}"
        );
    }
}

const DOWNLOAD: u64 = 100 * 1024 * 1024;

const BLOCK: u64 = 65_521;

fn block() -> Vec<u8> {
    (0..BLOCK)
        .map(|at| at.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_be_bytes()[0])
        .collect()
}

struct Download {
    port: u16,
    _serving: Serving,
}

impl Download {
    fn serve() -> Self {
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, free_port())).expect("listen for the download");
        let port = listener.local_addr().expect("its address").port();
        let block = Arc::new(block());
        let serving = Serving::start(listener, move |mut stream| {
            let block = Arc::clone(&block);
            thread::spawn(move || {
                let mut left = DOWNLOAD;
                while left > 0 {
                    let len = left.min(BLOCK);
                    let bytes = &block[..usize::try_from(len).expect("a block's length")];
                    if stream.write_all(bytes).is_err() {
                        return;
                    }
                    left -= len;
                }
            });
            true
        });
        Self {
            port,
            _serving: serving,
        }
    }

    fn tcp(&self) -> String {
        format!("tcp:127.0.0.1:{}", self.port)
    }
}

fn downloaded(addr: SocketAddr, block: &[u8]) -> Result<u64, String> {
    let mut stream =
        TcpStream::connect_timeout(&addr, WAIT).map_err(|err| format!("connect: {err}"))?;
    stream
        .set_read_timeout(Some(WAIT))
        .map_err(|err| err.to_string())?;
    let mut buffer = vec![0; 1 << 16];
    let mut at: u64 = 0;
    loop {
        let read = match stream.read(&mut buffer) {
            Ok(read) => read,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(format!("after {at} bytes: {err}")),
        };
        if read == 0 {
            return Ok(at);
        }
        for byte in &buffer[..read] {
            let expected = block[usize::try_from(at % BLOCK).expect("an offset in the block")];
            if *byte != expected {
                return Err(format!("byte {at} is {byte}, not {expected}"));
            }
            at += 1;
        }
    }
}

#[track_caller]
fn by_name(name: &str, port: u16, address: Ipv4Addr) -> Vec<SocketAddr> {
    let expected: BTreeSet<SocketAddr> = both(address)
        .into_iter()
        .map(|ip| SocketAddr::new(ip, port))
        .collect();
    let deadline = Instant::now() + WAIT;
    loop {
        let found: BTreeSet<SocketAddr> = (name, port)
            .to_socket_addrs()
            .map_or_default(Iterator::collect);
        if found == expected {
            return found.into_iter().collect();
        }
        assert!(
            Instant::now() < deadline,
            "{name} resolves to {found:?}, not {expected:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[track_caller]
fn fifty_at_once(addr: SocketAddr, label: &str) {
    const AT_ONCE: usize = 50;
    let opened = Barrier::new(AT_ONCE);
    let got: Vec<Result<String, String>> = thread::scope(|scope| {
        let opened = &opened;
        let threads: Vec<_> = (0..AT_ONCE)
            .map(|_| {
                scope.spawn(move || {
                    opened.wait();
                    let stream = TcpStream::connect_timeout(&addr, WAIT);
                    opened.wait();
                    let mut stream = stream.map_err(|err| format!("connect: {err}"))?;
                    stream
                        .set_read_timeout(Some(WAIT))
                        .map_err(|err| err.to_string())?;
                    stream
                        .write_all(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
                        .map_err(|err| format!("send: {err}"))?;
                    let mut answer = Vec::new();
                    stream
                        .read_to_end(&mut answer)
                        .map_err(|err| format!("read: {err}"))?;
                    let answer = String::from_utf8_lossy(&answer).into_owned();
                    answer
                        .split_once("\r\n\r\n")
                        .map(|(_, body)| body.to_owned())
                        .ok_or_else(|| format!("not an HTTP answer: {answer:?}"))
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().expect("a connection's thread"))
            .collect()
    });
    for (k, got) in got.into_iter().enumerate() {
        assert_eq!(
            got.as_deref(),
            Ok(label),
            "connection {k} of {AT_ONCE} opened at once to {addr}"
        );
    }
}

#[test]
fn a_100_mib_download_by_name_arrives_whole_and_50_connections_at_once_all_reach_it() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let net = Network::start();
    let download = Download::serve();
    let many = Http::serve("one of fifty");
    net.this.quiet(&["expose", "big", &download.tcp()]);
    net.this.quiet(&["expose", "many", &many.tcp()]);

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[
            ("big", FIRST, download.port, true),
            ("many", SECOND, many.port, true),
        ],
    ));
    let block = block();
    for addr in by_name("big.reno.noos", download.port, FIRST) {
        assert_eq!(
            downloaded(addr, &block),
            Ok(DOWNLOAD),
            "the download from {addr} arrives whole and unchanged"
        );
    }
    for addr in by_name("many.reno.noos", many.port, SECOND) {
        fifty_at_once(addr, "one of fifty");
    }
}

#[test]
fn setup_again_changes_nothing_else() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let (net, _server, expected) = shared::next_is_set_up("set up twice");
    until_curl("http://next.reno.noos/", "set up twice");
    let once = Snapshot::take();

    net.this.setup();

    net.this.until_dns(&expected);
    until_curl("http://next.reno.noos/", "set up twice");
    assert_eq!(Snapshot::take(), once, "the second setup changed nothing");
    interface_is_made_for_this_user();
}

#[test]
fn while_the_node_is_stopped_a_connection_by_name_fails_and_reaches_nothing_else() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let (net, server, _expected) = shared::next_is_set_up("while running");
    until_curl("http://next.reno.noos/", "while running");
    let wildcard = Sink::first_free(Ipv4Addr::UNSPECIFIED, 40_000);
    let wildcard6 = (40_000..=40_999)
        .find_map(|port| Sink::on(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))).ok())
        .expect("a port on [::] from 40000 to 40999 that is free");

    net.this.stop();

    assert_eq!(
        curl("http://next.reno.noos/"),
        None,
        "`curl http://next.reno.noos/` fails"
    );
    for port in [server.port, wildcard.port, wildcard6.port]
        .into_iter()
        .chain(other_ports())
    {
        for address in both(FIRST) {
            unreachable(SocketAddr::new(address, port));
        }
    }
    for sink in [&wildcard, &wildcard6] {
        assert_eq!(
            sink.taken(),
            0,
            "a listener on port {} took none",
            sink.port
        );
    }
    assert!(has_interface(), "{INTERFACE} is still there");
}

#[test]
fn with_ipv6_off_setup_gives_names_only_their_ipv4_address() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    if !on_ci() {
        eprintln!(
            "skipped: it turns IPv6 off on every interface, which takes their IPv6 addresses \
             away, so it runs only on CI"
        );
        return;
    }
    let net = Network::start();
    let server = Http::serve("over IPv4 alone");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    for path in IPV6_OFF {
        assert!(
            sudo(&["sh", "-c", "printf 1 > \"$1\"", "sh", path]).0,
            "turn IPv6 off with {path}"
        );
    }

    net.this.setup();

    net.this.until_dns(&dns_interface_listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
        false,
    ));
    until_looked_up("next.reno.noos", FIRST);
    until_resolvectl_shows_all("next.reno.noos", &[IpAddr::V4(FIRST)]);
    assert!(routed_to_interface("-4", NET), "`ip route` shows {NET}");
    assert!(
        !routed_to_interface("-6", NET6),
        "`ip -6 route` has no {NET6}"
    );
    for port in [server.port].into_iter().chain(other_ports()) {
        until_curl(&format!("http://next.reno.noos:{port}/"), "over IPv4 alone");
    }
}

struct EarlierSetup;

const EARLIER_SETUP: &str = r#"set -e
exe=$1 server=$2 port=$3
state="port $port
server $server"
[ -d /var/lib/noos ] || state="$state
made state-dir"
[ -d /usr/local/libexec ] || state="$state
made helper-dir"
[ -d /etc/systemd/system ] || state="$state
made unit-dir"
mkdir -p /var/lib/noos
chmod 755 /var/lib/noos
printf '%s\n' "$state" > /var/lib/noos/dns-setup.state
chmod 600 /var/lib/noos/dns-setup.state
printf '%s\n' "$port" > /var/lib/noos/dns-setup-port
chmod 644 /var/lib/noos/dns-setup-port
ip link add noos-dns type dummy
if [ -e /proc/sys/net/ipv6/conf/noos-dns/disable_ipv6 ]; then
    printf 1 > /proc/sys/net/ipv6/conf/noos-dns/disable_ipv6
fi
ip address replace 127.77.255.255/32 dev noos-dns scope site
ip link set noos-dns up
resolvectl dns noos-dns "$server"
resolvectl domain noos-dns '~noos'
resolvectl default-route noos-dns false
resolvectl llmnr noos-dns no
resolvectl mdns noos-dns no
resolvectl dnssec noos-dns no
resolvectl dnsovertls noos-dns no
printf 'table ip noos {\n\tchain output {\n\t\ttype nat hook output priority -100;\n\t\tip daddr 127.77.0.0/16 tcp dport != %s dnat to :%s\n\t}\n}\n' "$port" "$port" | nft -f -
mkdir -p /usr/local/libexec /etc/systemd/system
cp "$exe" /usr/local/libexec/noos-dns
chmod 755 /usr/local/libexec/noos-dns
printf '[Unit]\nDescription=Reach the noos network'"'"'s services by name at any port\nAfter=network.target systemd-resolved.service\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/usr/local/libexec/noos-dns dns setup --boot\n\n[Install]\nWantedBy=multi-user.target\n' > /etc/systemd/system/noos-dns.service
chmod 644 /etc/systemd/system/noos-dns.service
systemctl daemon-reload
systemctl enable noos-dns.service
"#;

impl EarlierSetup {
    fn make(server: &str) -> Self {
        let port = (40_000..=40_999)
            .find(|port| TcpListener::bind((Ipv4Addr::UNSPECIFIED, *port)).is_ok())
            .expect("a free port from 40000 to 40999");
        assert!(
            sudo(&[
                "sh",
                "-c",
                EARLIER_SETUP,
                "sh",
                env!("CARGO_BIN_EXE_noos"),
                server,
                &port.to_string(),
            ])
            .0,
            "make the setup an earlier noos made"
        );
        assert!(has_table(), "the earlier setup has its table");
        Self
    }
}

#[test]
fn setup_on_a_device_set_up_by_an_earlier_noos_removes_its_table_and_reaches_names_through_noos0() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let net = Network::start();
    let server = Http::serve("set up again");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    let _earlier = EarlierSetup::make(&net.this.server());
    net.this.quiet(&["dns", "on"]);

    net.this.setup();

    assert!(!has_table(), "`sudo nft list ruleset` shows no noos table");
    assert_eq!(
        tables(&ruleset()),
        tables(&machine.before.ruleset),
        "every other nftables table is as it was"
    );
    assert!(
        !links().contains("noos-dns"),
        "the earlier setup's link noos-dns is gone"
    );
    interface_is_made_for_this_user();
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    until_resolvectl_shows("next.reno.noos", FIRST);
    for port in [server.port].into_iter().chain(other_ports()) {
        until_curl(&format!("http://next.reno.noos:{port}/"), "set up again");
    }

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(net.this.dns(), "off\n");
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
}
