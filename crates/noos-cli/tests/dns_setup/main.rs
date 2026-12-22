#![cfg(target_os = "macos")]

#[path = "../dns_setup_shared/mod.rs"]
mod shared;

mod after_setup;
mod lo0_skipped;

mod late_macos;

use shared::{
    ATTEMPT, Background, Device, FIRST, Http, Machine, Network, Node, Refusal, Serving, SudoStub,
    WAIT, answer_http, at, free_port, get, listing, machine_lock, needs_rights, on_ci, run, sudo,
    unreachable, until_answered, until_curl,
};

use shared::support::outputs::quiet_success;

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{ErrorKind, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

const LABEL: &str = "com.github.redrossa.noos.loopback";

const RESOLVER: &str = "/etc/resolver/noos";

const LAUNCH_DAEMONS: &str = "/Library/LaunchDaemons/";

const NOOS_JOBS: &str = "com.github.redrossa.noos";

const HELPER: &str = "/Library/PrivilegedHelperTools/com.github.redrossa.noos.loopback";

const STATE_DIR: &str = "/Library/Application Support/noos";

const ANCHOR: &str = "com.apple/noos";

const LAST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 254);

const SECOND: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 2);

const COUNTED: &str = "ifconfig lo0 | grep -c 'inet 127.77.0.'";

fn added() -> BTreeSet<Ipv4Addr> {
    (u32::from(FIRST)..=u32::from(LAST))
        .map(Ipv4Addr::from)
        .collect()
}

fn is_noos(address: Ipv4Addr) -> bool {
    address.octets()[..2] == [127, 77]
}

fn loopback() -> BTreeSet<Ipv4Addr> {
    run("ifconfig", &["lo0"])
        .1
        .lines()
        .filter_map(|line| line.trim().strip_prefix("inet "))
        .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .collect()
}

fn setup_lines() -> Vec<String> {
    run("ifconfig", &["lo0"])
        .1
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("inet 127.77.0."))
        .map(str::to_owned)
        .collect()
}

#[track_caller]
fn no_setup_addresses_on_lo0(when: &str) {
    let counted = run("/bin/sh", &["-c", COUNTED]).1;
    assert_eq!(
        counted,
        "0\n",
        "{when}, `{COUNTED}` printed {counted:?}; lo0 has {:?}",
        setup_lines()
    );
}

#[track_caller]
fn refused(addr: SocketAddr) {
    match TcpStream::connect_timeout(&addr, WAIT) {
        Err(err) if err.kind() == ErrorKind::ConnectionRefused => {}
        other => panic!("a connection to {addr} is refused at once, not {other:?}"),
    }
}

#[track_caller]
fn set_up_then(node: &Node, check: impl FnOnce()) {
    let args = ["dns", "setup"];
    let output = node.output(&args);
    check();
    assert_eq!(quiet_success(output, &args), "", "`noos dns setup` printed");
}

#[track_caller]
fn set_up_adding_no_addresses(node: &Node) {
    set_up_then(node, || no_setup_addresses_on_lo0("after `noos dns setup`"));
}

#[track_caller]
fn set_up_keeping(node: &Node, theirs: &[String]) {
    set_up_then(node, || {
        assert_eq!(setup_lines(), theirs, "after `noos dns setup`");
    });
}

fn add_to_lo0(addresses: &[Ipv4Addr]) {
    let added: Vec<String> = addresses
        .iter()
        .map(|address| format!("ifconfig lo0 alias {address}"))
        .collect();
    assert!(
        sudo(&["/bin/sh", "-c", &added.join(" && ")]).0,
        "add {} addresses to lo0",
        addresses.len()
    );
}

fn job_settled(shown: &str) -> bool {
    noos_cli::job_ran(shown)
}

fn job() -> Option<String> {
    let (ok, shown) = sudo(&["launchctl", "print", &format!("system/{LABEL}")]);
    ok.then_some(shown)
}

fn job_path() -> Option<PathBuf> {
    job()?
        .lines()
        .find_map(|line| line.trim().strip_prefix("path = ").map(PathBuf::from))
}

fn noos_resolver() -> Option<BTreeMap<String, String>> {
    noos_cli::noos_resolver_in(&run("scutil", &["--dns"]).1)
}

fn looked_up(name: &str) -> Vec<String> {
    run("dscacheutil", &["-q", "host", "-a", "name", name])
        .1
        .lines()
        .filter_map(|line| line.trim().strip_prefix("ip_address:"))
        .map(|address| address.trim().to_owned())
        .collect()
}

#[track_caller]
pub(crate) fn until_looked_up(name: &str, address: Ipv4Addr) {
    let expected = vec![address.to_string()];
    let deadline = Instant::now() + WAIT;
    loop {
        let found = looked_up(name);
        if found == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`dscacheutil -q host -a name {name}` shows {found:?}, not {expected:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[track_caller]
fn not_reached(addr: SocketAddr, label: &str) {
    assert_ne!(
        get(addr).as_deref(),
        Ok(label),
        "a connection to {addr} reaches {label:?}"
    );
}

fn is_set_up() -> bool {
    Path::new(RESOLVER).exists()
        || job().is_some()
        || loopback().into_iter().any(is_noos)
        || !noos_files().is_empty()
}

fn noos_files() -> BTreeSet<PathBuf> {
    [
        PathBuf::from(format!("{LAUNCH_DAEMONS}{LABEL}.plist")),
        PathBuf::from(HELPER),
    ]
    .into_iter()
    .chain(
        [
            "dns-setup.state",
            "dns-setup.lock",
            "dns-setup-port",
            "dns-setup-first-port",
            "resolver-noos",
        ]
        .into_iter()
        .map(|file| Path::new(STATE_DIR).join(file)),
    )
    .filter(|path| path.exists())
    .collect()
}

fn noos_jobs() -> BTreeSet<String> {
    let loaded = sudo(&["launchctl", "list"]).1;
    let labels = loaded
        .lines()
        .filter_map(|line| line.split_whitespace().nth(2))
        .filter(|label| label.starts_with(NOOS_JOBS))
        .map(|label| format!("job {label}"));
    let plists = std::fs::read_dir(LAUNCH_DAEMONS)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|file| file.starts_with(NOOS_JOBS))
        .map(|file| format!("plist {LAUNCH_DAEMONS}{file}"));
    labels.chain(plists).collect()
}

fn pf_status() -> String {
    sudo(&["pfctl", "-s", "info"])
        .1
        .lines()
        .find_map(|line| line.strip_prefix("Status:"))
        .and_then(|status| status.split_whitespace().next())
        .unwrap_or("unknown")
        .to_owned()
}

fn clean(before: &Snapshot) {
    let state = Path::new(STATE_DIR).join("dns-setup.state");
    if state.exists() && !before.noos_files.contains(&state) {
        sudo(&[env!("CARGO_BIN_EXE_noos"), "dns", "remove", "--apply"]);
    }
    if before.job.is_none() {
        let plist = job_path();
        sudo(&["launchctl", "bootout", &format!("system/{LABEL}")]);
        if let Some(plist) = plist {
            sudo(&["rm", "-f", &plist.to_string_lossy()]);
        }
    }
    for left in noos_jobs().difference(&before.jobs) {
        if let Some(label) = left.strip_prefix("job ") {
            sudo(&["launchctl", "bootout", &format!("system/{label}")]);
        }
    }
    for left in noos_jobs().difference(&before.jobs) {
        if let Some(plist) = left.strip_prefix("plist ") {
            sudo(&["rm", "-f", plist]);
        }
    }
    for file in noos_files() {
        if !before.noos_files.contains(&file) {
            sudo(&["rm", "-f", &file.to_string_lossy()]);
        }
    }
    if !before.resolvers.contains("noos") {
        sudo(&["rm", "-f", RESOLVER]);
    }
    for address in loopback() {
        if is_noos(address) && !before.loopback.contains(&address) {
            sudo(&["ifconfig", "lo0", "-alias", &address.to_string()]);
        }
    }
    for anchor in pf_anchors() {
        if !before.rules.contains_key(&anchor)
            && pf_rules(&anchor)
                .iter()
                .any(|rule| rule.contains("127.77."))
        {
            sudo(&["pfctl", "-a", &anchor, "-F", "all"]);
        }
    }
    sudo(&["dscacheutil", "-flushcache"]);
    sudo(&["killall", "-HUP", "mDNSResponder"]);
}

fn pf_anchors() -> Vec<String> {
    let mut anchors = vec![String::new()];
    anchors.extend(
        sudo(&["pfctl", "-s", "Anchors", "-v"])
            .1
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned),
    );
    anchors
}

fn pf_rules(anchor: &str) -> Vec<String> {
    let mut rules = Vec::new();
    for kind in ["nat", "rules"] {
        let mut args = vec!["pfctl"];
        if !anchor.is_empty() {
            args.extend(["-a", anchor]);
        }
        args.extend(["-s", kind]);
        rules.extend(
            sudo(&args)
                .1
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| format!("{kind}: {line}")),
        );
    }
    rules
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    pf_conf: String,
    pf_status: String,
    rules: BTreeMap<String, Vec<String>>,
    app_firewall: Vec<String>,
    resolvers: BTreeSet<String>,
    loopback: BTreeSet<Ipv4Addr>,
    job: Option<PathBuf>,
    jobs: BTreeSet<String>,
    noos_files: BTreeSet<PathBuf>,
    pf_skip: Vec<String>,
    localhost: String,
}

impl Snapshot {
    #[track_caller]
    fn kept(&self, before: &Snapshot) {
        assert_eq!(self.pf_conf, before.pf_conf, "/etc/pf.conf is as it was");
        for (anchor, rules) in &before.rules {
            let now = self.rules.get(anchor).cloned().unwrap_or_default();
            let mut left = now.iter();
            assert!(
                rules.iter().all(|rule| left.any(|kept| kept == rule)),
                "the rules of the pf anchor {anchor:?} were:\n{}\nand are now:\n{}",
                rules.join("\n"),
                now.join("\n"),
            );
        }
        assert_eq!(
            self.app_firewall, before.app_firewall,
            "the application firewall's settings are as they were"
        );
        let mut resolvers = before.resolvers.clone();
        resolvers.insert("noos".to_owned());
        assert_eq!(self.resolvers, resolvers, "the files in /etc/resolver");
        assert_eq!(
            self.loopback, before.loopback,
            "the addresses of lo0 are as they were"
        );
        assert!(self.job.is_some(), "launchd has the job {LABEL}");
        assert_eq!(
            self.localhost, before.localhost,
            "`localhost` resolves as before"
        );
    }
}

impl Device for Snapshot {
    fn take() -> Self {
        let pf_status = pf_status();
        let firewall = "/usr/libexec/ApplicationFirewall/socketfilterfw";
        Self {
            pf_conf: std::fs::read_to_string("/etc/pf.conf").unwrap_or_default(),
            pf_status,
            rules: pf_anchors()
                .into_iter()
                .map(|anchor| {
                    let rules = pf_rules(&anchor);
                    (anchor, rules)
                })
                .filter(|(_, rules)| !rules.is_empty())
                .collect(),
            app_firewall: ["--getglobalstate", "--getblockall", "--getstealthmode"]
                .into_iter()
                .map(|setting| run(firewall, &[setting]).1)
                .collect(),
            resolvers: std::fs::read_dir("/etc/resolver").map_or_else(
                |_| BTreeSet::new(),
                |entries| {
                    entries
                        .filter_map(Result::ok)
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .collect()
                },
            ),
            loopback: loopback(),
            job: job().map(|_| job_path().unwrap_or_default()),
            jobs: noos_jobs(),
            noos_files: noos_files(),
            pf_skip: lo0_skipped::skipped_interfaces(),
            localhost: run("dscacheutil", &["-q", "host", "-a", "name", "localhost"]).1,
        }
    }

    fn restore(&self) {
        clean(self);
    }

    fn machine() -> Option<Machine<Self>> {
        let held = machine_lock();

        if !sudo(&["true"]).0 {
            assert!(
                !on_ci(),
                "CI's macOS runners have sudo without a password, which these tests need"
            );
            eprintln!("skipped: these tests change the Mac, and need sudo without a password");
            return None;
        }
        if is_set_up() {
            assert!(
                !on_ci(),
                "this Mac has something `noos dns setup` sets up already, which these tests \
                 would take away: they refuse to run on it"
            );
            eprintln!(
                "skipped: this Mac has something `noos dns setup` sets up already, which these \
                 tests would take away"
            );
            return None;
        }

        Some(Machine::keep(Snapshot::take(), held))
    }
}

pub(crate) fn other_ports() -> Vec<u16> {
    vec![80, 1, 22, 443, 8080, 65535, free_port()]
}

#[track_caller]
fn removed_and_the_mac_is_as_it_was(this: &Node, machine: &Machine<Snapshot>) {
    this.quiet(&["dns", "remove"]);
    assert_eq!(this.dns(), "off\n");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

#[track_caller]
fn resolver_is(theirs: &str, message: &str) {
    assert_eq!(
        std::fs::read_to_string(RESOLVER).ok().as_deref(),
        Some(theirs),
        "{message}"
    );
}

#[track_caller]
fn their_resolver() -> String {
    let theirs = "nameserver 127.0.0.53\nport 53\n";
    assert!(sudo(&["mkdir", "-p", "/etc/resolver"]).0);
    assert!(
        sudo(&[
            "sh",
            "-c",
            &format!("printf '{}' > {RESOLVER}", theirs.replace('\n', "\\n"))
        ])
        .0,
        "write {RESOLVER}"
    );
    theirs.to_owned()
}

#[test]
fn setup_reaches_a_service_on_this_node_by_name_at_any_port() {
    shared::reaches_a_service_on_this_node::<Snapshot>(|| {});
}

#[test]
fn setup_reaches_a_service_on_a_member_by_name_at_any_port() {
    shared::reaches_a_service_on_a_member::<Snapshot>();
}

#[test]
fn each_address_goes_to_its_own_service_at_any_port() {
    shared::each_address_goes_to_its_own_service::<Snapshot>(false);
}

#[test]
fn a_connection_no_node_accepts_is_closed_without_any_bytes_at_any_port() {
    shared::a_connection_no_node_accepts_is_closed_without_any_bytes::<Snapshot>(|_other| {});
}

#[test]
fn setup_returns_once_its_job_ran() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let net = Network::start();

    net.this.setup();

    let shown = job().expect("launchd has the job");
    assert!(
        job_settled(&shown),
        "the job ran and ended before the setup returned: {shown}"
    );
}

fn plist_value(path: &Path, key: &str) -> String {
    sudo(&[
        "plutil",
        "-extract",
        key,
        "raw",
        "-o",
        "-",
        &path.to_string_lossy(),
    ])
    .1
    .trim()
    .to_owned()
}

#[test]
fn setup_is_kept_by_macos() {
    let Some((_machine, net, server)) = shared::kept_running::<Snapshot>("kept by macos") else {
        return;
    };
    assert!(Path::new(RESOLVER).is_file(), "{RESOLVER} is there");
    let resolver = noos_resolver().expect("the system has a resolver for .noos");
    assert_eq!(
        resolver.get("nameserver[0]").map(String::as_str),
        Some("127.0.0.1"),
        "the resolver for .noos: {resolver:?}"
    );
    assert_eq!(
        resolver.get("port"),
        Some(&net.this.dns_port().to_string()),
        "the resolver for .noos: {resolver:?}"
    );

    no_setup_addresses_on_lo0("after the setup");
    let rules = pf_rules(ANCHOR);
    assert!(
        !rules.is_empty(),
        "the setup loaded the rules for the ports"
    );

    assert!(job().is_some(), "`launchctl print system/{LABEL}` shows it");
    let plist = job_path().expect("launchd says where the job's plist is");
    assert!(
        plist.starts_with(LAUNCH_DAEMONS) && plist.is_file(),
        "the job's plist, {}, is in {LAUNCH_DAEMONS}",
        plist.display()
    );
    assert_eq!(
        plist_value(&plist, "RunAtLoad"),
        "true",
        "launchd runs the job at every boot"
    );

    assert_eq!(
        plist_value(&plist, "ProgramArguments.0"),
        HELPER,
        "the job runs {HELPER}"
    );
    let helper = std::fs::metadata(HELPER).expect("the job's program is there");
    assert_eq!(
        std::os::unix::fs::MetadataExt::uid(&helper),
        0,
        "{HELPER} is root's"
    );
    assert_eq!(
        helper.permissions().mode() & 0o022,
        0,
        "only root can write to {HELPER}"
    );

    sudo(&["pfctl", "-a", ANCHOR, "-F", "nat"]);
    assert!(
        pf_rules(ANCHOR).is_empty(),
        "the test took the rules for the ports away"
    );
    assert!(
        sudo(&["launchctl", "kickstart", "-k", &format!("system/{LABEL}")]).0,
        "launchd runs the job"
    );
    let deadline = Instant::now() + WAIT;
    loop {
        let now = pf_rules(ANCHOR);
        if now == rules {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the job loaded the rules for the ports again; they were:\n{}\nand are:\n{}",
            rules.join("\n"),
            now.join("\n")
        );
        thread::sleep(Duration::from_millis(100));
    }
    no_setup_addresses_on_lo0("after the job ran");
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("kept", FIRST, server.port, true)],
    ));
    for port in [server.port].into_iter().chain(other_ports()) {
        until_curl(&format!("http://kept.reno.noos:{port}/"), "kept by macos");
    }
}

#[test]
fn setup_leaves_the_firewall_and_other_loopback_connections_alone() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let (_net, server, other) = shared::alone_is_set_up();
    Snapshot::take().kept(&machine.before);

    let localhost = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port));
    assert_eq!(get(localhost).as_deref(), Ok("the server itself"));
    let elsewhere = SocketAddr::from((Ipv4Addr::LOCALHOST, other.port));
    assert_eq!(get(elsewhere).as_deref(), Ok("another server"));
    shared::a_listener_takes_a_connection(Ipv4Addr::LOCALHOST);
}

#[test]
fn setup_again_points_lookups_where_the_node_answers_now() {
    let Some((machine, mut net, first)) = shared::first_is_served_twice::<Snapshot>() else {
        return;
    };
    until_curl("http://first.reno.noos/", "before the restart");

    net.this.stop();
    let port = free_port();
    net.this.answer_on(port);
    net.this.setup();

    let resolver = noos_resolver().expect("the system has a resolver for .noos");
    assert_eq!(
        resolver.get("port"),
        Some(&port.to_string()),
        "the resolver for .noos: {resolver:?}"
    );
    let second = Http::serve("after the restart");
    net.this.quiet(&["expose", "second", &second.tcp()]);
    net.this.until_dns(&listing(
        &net.this.server(),
        &[
            ("first", FIRST, first.port, true),
            ("second", Ipv4Addr::new(127, 77, 0, 2), second.port, true),
        ],
    ));
    until_looked_up("second.reno.noos", Ipv4Addr::new(127, 77, 0, 2));
    until_curl("http://second.reno.noos/", "after the restart");
    Snapshot::take().kept(&machine.before);
}

#[test]
fn setup_while_the_node_cannot_answer_points_lookups_there_all_the_same() {
    shared::while_the_node_cannot_answer_points_lookups_there_all_the_same::<Snapshot>(|held| {
        let resolver = noos_resolver().expect("the system has a resolver for .noos");
        assert_eq!(
            resolver.get("port"),
            Some(&held.to_string()),
            "the resolver for .noos: {resolver:?}"
        );
    });
}

#[test]
fn remove_undoes_everything_setup_did() {
    let Some((machine, net, gone)) = shared::gone_exposed::<Snapshot>() else {
        return;
    };
    net.this.setup();
    until_curl("http://gone.reno.noos/", "before the remove");
    let plist = job_path().expect("launchd says where the job's plist is");

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(net.this.dns(), "off\n");
    assert!(!Path::new(RESOLVER).exists(), "{RESOLVER} is gone");
    assert!(
        noos_resolver().is_none(),
        "the system has no resolver for .noos"
    );
    assert!(job().is_none(), "launchd has no job {LABEL}");
    assert!(!plist.exists(), "{} is gone", plist.display());
    assert!(!Path::new(HELPER).exists(), "{HELPER} is gone");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
    for port in [gone.port].into_iter().chain(other_ports()) {
        unreachable(at(FIRST, port));
    }
}

#[test]
fn remove_on_a_mac_that_is_not_set_up_changes_nothing() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let net = Network::start();
    removed_and_the_mac_is_as_it_was(&net.this, &machine);
}

#[test]
fn setup_without_administrator_rights_changes_nothing() {
    shared::setup_without_administrator_rights_changes_nothing::<Snapshot>("the Mac is as it was");
}

#[test]
fn remove_without_administrator_rights_changes_nothing() {
    shared::remove_without_administrator_rights_changes_nothing::<Snapshot>(
        "the Mac is still set up",
        false,
        clean,
    );
}

#[test]
fn an_address_above_127_77_0_254_is_not_listening_on_a_mac() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let beyond = Ipv4Addr::new(127, 77, 0, 255);
    assert!(
        sudo(&["ifconfig", "lo0", "alias", &beyond.to_string()]).0,
        "add {beyond} to lo0"
    );
    let net = Network::start_with(|node| node.env("NOOS_TEST_DNS_ADDRESSES", "127.77.0.254"));
    let (last, above) = (Http::serve("the last address"), Http::serve("above it"));
    net.this.quiet(&["expose", "last", &last.tcp()]);
    net.this.quiet(&["expose", "above", &above.tcp()]);
    net.this.setup();

    let expected = listing(
        &net.this.server(),
        &[
            ("above", beyond, above.port, false),
            ("last", LAST, last.port, true),
        ],
    );
    net.this.until_dns(&expected);
    until_curl("http://last.reno.noos/", "the last address");
    for port in [last.port].into_iter().chain(other_ports()) {
        until_answered(at(LAST, port), "the last address");
    }
    for port in [above.port].into_iter().chain(other_ports()) {
        not_reached(at(beyond, port), "above it");
    }
    assert_eq!(net.this.dns(), expected);
}

#[test]
fn setup_refused_on_a_fresh_mac_starts_no_node() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    for refusal in [Refusal::WrongPassword, Refusal::Cancelled] {
        let mut node = Node::new();
        let sudo = SudoStub::new(refusal);
        sudo.put_on(&mut node);

        node.fails(&["dns", "setup"], &needs_rights("setup"));

        assert!(sudo.ran(), "{refusal:?}: `noos dns setup` asked sudo");
        assert!(
            !node.noos_home().exists(),
            "{refusal:?}: no node started, and nothing of noos's was written"
        );
        assert_eq!(
            Snapshot::take(),
            machine.before,
            "{refusal:?}: the Mac is as it was"
        );
    }
}

#[test]
fn remove_on_a_mac_that_is_not_set_up_does_nothing_at_all() {
    shared::remove_when_no_setup_was_done_changes_nothing::<Snapshot>("the Mac is as it was");
}

#[test]
fn setup_and_remove_keep_a_resolver_and_addresses_that_were_there() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let theirs = their_resolver();
    let kept = Ipv4Addr::new(127, 77, 0, 9);
    assert!(sudo(&["ifconfig", "lo0", "alias", &kept.to_string()]).0);
    let before = Snapshot::take();

    let net = Network::start();
    let server = Http::serve("over theirs");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_curl("http://next.reno.noos/", "over theirs");
    net.this.quiet(&["dns", "remove"]);

    resolver_is(theirs.as_str(), "{RESOLVER} is as it was");
    assert!(loopback().contains(&kept), "lo0 still has {kept}");
    assert_eq!(Snapshot::take(), before, "the Mac is as it was");
}

#[test]
fn setup_and_remove_leave_pf_on_for_another_program() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let enabled = Command::new("sudo")
        .args(["-n", "pfctl", "-E"])
        .stdin(Stdio::null())
        .output()
        .expect("run pfctl -E");
    let token = String::from_utf8_lossy(&enabled.stderr)
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == "Token").then(|| value.trim().to_owned())
        })
        .expect("pfctl -E says its reference");

    let net = Network::start();
    let server = Http::serve("with another pf user");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    for _ in 0..2 {
        net.this.setup();
        net.this.setup();
        until_curl("http://next.reno.noos/", "with another pf user");
        net.this.quiet(&["dns", "remove"]);
        assert_eq!(
            pf_status(),
            "Enabled",
            "pf is still on for the other program"
        );
    }

    assert!(sudo(&["pfctl", "-X", &token]).0, "release the reference");
    assert_eq!(pf_status(), machine.before.pf_status, "pf is as it was");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

#[test]
fn setup_points_lookups_at_the_numeric_address_of_the_host() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let first = free_port();
    let mut net =
        Network::start_with(|node| node.env("NOOS_DNS_ADDRESS", &format!("localhost:{first}")));
    let server = Http::serve("by number");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();

    let resolver = noos_resolver().expect("the system has a resolver for .noos");
    assert_eq!(
        resolver.get("nameserver[0]").map(String::as_str),
        Some("127.0.0.1"),
        "{resolver:?}"
    );
    assert_eq!(
        resolver.get("port"),
        Some(&first.to_string()),
        "{resolver:?}"
    );
    until_looked_up("next.reno.noos", FIRST);

    net.this.stop();
    let second = free_port();
    net.this.env("NOOS_DNS_ADDRESS", &format!("[::1]:{second}"));
    net.this.setup();

    let resolver = noos_resolver().expect("the system has a resolver for .noos");
    assert_eq!(
        resolver.get("nameserver[0]").map(String::as_str),
        Some("::1"),
        "{resolver:?}"
    );
    assert_eq!(
        resolver.get("port"),
        Some(&second.to_string()),
        "{resolver:?}"
    );
    until_looked_up("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "by number");
}

#[test]
fn listeners_of_other_programs_on_localhost_get_none_of_the_connections() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let others: Vec<TcpListener> = [40_000, 40_001, 40_254]
        .into_iter()
        .filter_map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok())
        .collect();
    let _net = shared::listeners_reach_only_their_own_services();
    for other in &others {
        other
            .set_nonblocking(true)
            .expect("a listener that doesn't wait");
        assert!(
            other.accept().is_err(),
            "the listener on {:?} took a connection",
            other.local_addr()
        );
    }
}

#[test]
fn a_node_with_256_files_serves_with_dns_on_and_after_setup() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let net = Network::start_with(|node| node.files = Some(256));
    let server = Http::serve("few files");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    let free: Vec<u16> = (40_000..=40_254)
        .filter(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).is_ok())
        .collect();
    net.this.quiet(&["dns", "on"]);
    net.this
        .until_dns_first_line(&format!("on, answering on {}", net.this.server()));
    thread::sleep(Duration::from_secs(2));
    for port in free {
        assert!(
            TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok(),
            "something holds 127.0.0.1:{port}"
        );
    }

    net.this.setup();
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    shared::next_at_every_port(&server, "few files");
}

#[test]
fn a_failing_step_says_what_is_left_and_remove_undoes_it() {
    shared::a_failing_step_says_what_is_left::<Snapshot>("firewall", "Mac", |_| {});
}

#[test]
fn ctrl_c_at_the_prompt_is_a_refusal() {
    shared::ctrl_c_at_the_prompt_is_a_refusal::<Snapshot>(
        "the Mac is as it was",
        "the Mac is still set up",
    );
}

#[test]
fn remove_releases_pf_after_the_time_zone_changes() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let zone = TimeZone::take();
    let net = Network::start();
    let server = Http::serve("elsewhere");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_curl("http://next.reno.noos/", "elsewhere");

    zone.change();
    net.this.quiet(&["dns", "remove"]);

    assert_eq!(pf_status(), machine.before.pf_status, "pf is as it was");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

struct TimeZone {
    before: PathBuf,
}

impl TimeZone {
    fn take() -> Self {
        Self {
            before: std::fs::read_link("/etc/localtime").expect("/etc/localtime is a link"),
        }
    }

    fn change(&self) {
        let zone = if self.before.to_string_lossy().contains("Tokyo") {
            "/usr/share/zoneinfo/America/New_York"
        } else {
            "/usr/share/zoneinfo/Asia/Tokyo"
        };
        assert!(
            sudo(&["ln", "-sf", zone, "/etc/localtime"]).0,
            "change the time zone"
        );
    }
}

impl Drop for TimeZone {
    fn drop(&mut self) {
        sudo(&[
            "ln",
            "-sf",
            &self.before.to_string_lossy(),
            "/etc/localtime",
        ]);
    }
}

#[test]
fn setup_whose_node_cannot_start_says_so_and_runs_again() {
    shared::setup_whose_node_cannot_start::<Snapshot>("Mac", || {
        assert!(job().is_some(), "the Mac is set up");
    });
}

#[test]
fn remove_whose_node_cannot_start_says_so_and_runs_again() {
    shared::remove_whose_node_cannot_start::<Snapshot>("Mac", || {
        assert!(job().is_none(), "the Mac's setup is undone");
    });
}

#[test]
fn remove_run_again_after_a_failure_keeps_the_resolver_that_was_there() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let theirs = their_resolver();
    let before = Snapshot::take();
    let mut net = Network::start();
    let server = Http::serve("twice");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_curl("http://next.reno.noos/", "twice");

    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "addresses");
    net.this.fails(
        &["dns", "remove"],
        "noos: the addresses step failed, as NOOS_TEST_DNS_SETUP_FAIL asks; this Mac is left \
         partly set up; run `noos dns remove` again to finish\n",
    );
    resolver_is(theirs.as_str(), "{RESOLVER} is back");

    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    net.this.quiet(&["dns", "remove"]);
    resolver_is(theirs.as_str(), "{RESOLVER} is as it was");
    assert_eq!(Snapshot::take(), before, "the Mac is as it was");
}

struct RootListener {
    dir: TempDir,
    pid: String,
    sudo: std::process::Child,
}

impl RootListener {
    fn on(port: u16) -> Self {
        let dir = tempfile::tempdir().expect("a folder for the listener");
        let (pid, got) = (dir.path().join("pid"), dir.path().join("got"));
        let script = format!(
            "echo $$ > '{}'; exec nc -4 -k -l {port} > '{}'",
            pid.display(),
            got.display()
        );
        let sudo = Command::new("sudo")
            .args(["-n", "sh", "-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("run nc as root");
        let deadline = Instant::now() + WAIT;
        while TcpStream::connect_timeout(&at(Ipv4Addr::LOCALHOST, port), ATTEMPT).is_err() {
            assert!(Instant::now() < deadline, "root's nc listens at {port}");
            thread::sleep(Duration::from_millis(100));
        }
        let pid = std::fs::read_to_string(&pid)
            .expect("nc's process")
            .trim()
            .to_owned();
        Self { dir, pid, sudo }
    }

    fn got(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("got")).unwrap_or_default()
    }
}

impl Drop for RootListener {
    fn drop(&mut self) {
        sudo(&["kill", &self.pid]);
        let _ = self.sudo.wait();
    }
}

#[test]
fn setup_sends_the_ports_where_no_other_program_listens() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let theirs = RootListener::on(40_000);
    let (_net, server, _expected) = shared::next_is_set_up("not root's");
    shared::next_at_every_port(&server, "not root's");
    assert_eq!(theirs.got(), "", "root's listener was sent nothing");
}

#[test]
fn remove_that_cannot_read_the_firewall_can_run_again() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let mut net = Network::start();
    let server = Http::serve("read again");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_curl("http://next.reno.noos/", "read again");

    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "pf-show");
    net.this.fails(
        &["dns", "remove"],
        "noos: the pf-show step failed, as NOOS_TEST_DNS_SETUP_FAIL asks; this Mac is left \
         partly set up; run `noos dns remove` again to finish\n",
    );
    assert!(
        !pf_rules(ANCHOR).is_empty(),
        "the rules for the ports are still there"
    );
    assert!(
        Path::new(STATE_DIR).join("dns-setup.state").exists(),
        "what the removal needs to finish is kept"
    );

    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(net.this.dns(), "off\n");
    assert!(
        pf_rules(ANCHOR).is_empty(),
        "the rules for the ports are gone"
    );
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

#[test]
fn remove_that_cannot_keep_its_note_changes_nothing_and_runs_again() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let (net, _server, expected) = shared::next_is_set_up("noted");
    let set_up = Snapshot::take();
    let note = net.this.noos_home().join("dns-remove-pending");
    std::fs::create_dir_all(note.join("in the way")).expect("put a folder where the note goes");

    let output = net.this.output(&["dns", "remove"]);
    assert_eq!(output.status.code(), Some(1), "`noos dns remove` exit code");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    assert_eq!(net.this.dns(), expected, "`noos dns` is still on");
    assert_eq!(Snapshot::take(), set_up, "the Mac is still set up");

    std::fs::remove_dir_all(&note).expect("take the folder away");
    removed_and_the_mac_is_as_it_was(&net.this, &machine);
}

#[test]
fn remove_refused_leaves_the_data_directory_as_it_was() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let (net, _server, expected) = shared::next_is_set_up("set up by another");
    let set_up = Snapshot::take();

    for refusal in [Refusal::WrongPassword, Refusal::Cancelled] {
        shared::a_fresh_remove_starts_no_node::<Snapshot>(
            refusal,
            &set_up,
            "the Mac is still set up",
        );
    }

    for refusal in [Refusal::WrongPassword, Refusal::Cancelled] {
        let mut noted = Node::new();
        std::fs::create_dir_all(noted.noos_home()).expect("a data directory");
        let note = noted.noos_home().join("dns-remove-pending");
        std::fs::write(&note, "left before\n").expect("write the note");
        let sudo = SudoStub::new(refusal);
        sudo.put_on(&mut noted);

        noted.fails(&["dns", "remove"], &needs_rights("remove"));

        assert!(sudo.ran(), "{refusal:?}: `noos dns remove` asked sudo");
        assert_eq!(
            std::fs::read_to_string(&note).ok().as_deref(),
            Some("left before\n"),
            "{refusal:?}: the note is as it was"
        );
        assert_eq!(
            Snapshot::take(),
            set_up,
            "{refusal:?}: the Mac is still set up"
        );
    }
    assert_eq!(net.this.dns(), expected, "`noos dns` is still on");
}

const TEST_BOOT: &str = "NOOS_TEST_DNS_SETUP_BOOT";

fn is_disposable() -> bool {
    std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted")
        || std::env::var("NOOS_TEST_DISPOSABLE_MAC").as_deref() == Ok("1")
}

fn setup_token() -> String {
    let state = Path::new(STATE_DIR).join("dns-setup.state");
    sudo(&["cat", &state.to_string_lossy()])
        .1
        .lines()
        .find_map(|line| line.strip_prefix("token "))
        .map(str::to_owned)
        .expect("the setup keeps its pf enable reference")
}

#[track_caller]
fn until_job_ran() {
    let deadline = Instant::now() + WAIT;
    loop {
        let shown = job().unwrap_or_default();
        let lines: Vec<&str> = shown.lines().map(str::trim).collect();
        if lines.contains(&"state = not running") && lines.contains(&"last exit code = 0") {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the job {LABEL} ran to its end:\n{shown}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

struct EmptyMainRules {
    rules: String,
}

impl EmptyMainRules {
    fn take() -> Self {
        let mut rules = String::new();
        for kind in ["nat", "rules"] {
            for line in sudo(&["pfctl", "-s", kind]).1.lines() {
                rules.push_str(line);
                rules.push('\n');
            }
        }
        assert!(
            sudo(&["pfctl", "-f", "/dev/null"]).0,
            "empty the main ruleset"
        );
        assert!(pf_rules("").is_empty(), "the main ruleset is empty");
        Self { rules }
    }
}

impl Drop for EmptyMainRules {
    fn drop(&mut self) {
        let file = tempfile::NamedTempFile::new().expect("a file for the rules");
        std::fs::write(file.path(), &self.rules).expect("write the rules");
        sudo(&["pfctl", "-f", &file.path().to_string_lossy()]);
    }
}

#[test]
fn remove_after_a_restart_keeps_the_main_rules_macos_loaded() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    if !is_disposable() {
        eprintln!(
            "skipped: this test empties the firewall's main ruleset, which only a Mac thrown \
             away after it may have done: set NOOS_TEST_DISPOSABLE_MAC=1 on one"
        );
        return;
    }
    let empty = EmptyMainRules::take();
    let mut net = Network::start();
    let server = Http::serve("across a restart");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_job_ran();
    until_curl("http://next.reno.noos/", "across a restart");
    let loaded = pf_rules("");
    assert!(!loaded.is_empty(), "the setup loaded {}", "/etc/pf.conf");

    assert!(sudo(&["pfctl", "-X", &setup_token()]).0);
    assert!(sudo(&["pfctl", "-f", "/etc/pf.conf"]).0);
    assert_eq!(pf_rules(""), loaded, "macOS loaded the same rules");
    net.this.env(TEST_BOOT, "after-the-restart");

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(pf_rules(""), loaded, "the main rules macOS loaded are kept");
    assert_eq!(net.this.dns(), "off\n");
    drop(empty);
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

#[test]
fn setup_with_a_restrictive_umask_reaches_a_service_at_any_port() {
    shared::setup_with_a_restrictive_umask_reaches_a_service::<Snapshot>(|| {
        sudo(&["rmdir", STATE_DIR]);
        assert!(
            !Path::new(STATE_DIR).exists(),
            "a fresh Mac has no {STATE_DIR}"
        );
    });
}

#[test]
fn setup_reaches_next_exposed_at_3000_by_name_at_any_port() {
    let Some((_machine, net, server)) = shared::next_at_3000::<Snapshot>() else {
        return;
    };
    shared::next_at_3000_is_listed(&net.this);
    until_looked_up("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "next at 3000");
    until_curl("http://next.reno.noos:3000/", "next at 3000");
    for port in other_ports() {
        until_curl(&format!("http://next.reno.noos:{port}/"), "next at 3000");
    }
    drop(server);
}

struct DnsServer {
    domain: String,
    resolver: PathBuf,
    made: Option<u64>,
    asked: Arc<AtomicUsize>,
    _background: Background,
}

impl DnsServer {
    fn serve(address: Ipv4Addr) -> Self {
        static SERVED: AtomicUsize = AtomicUsize::new(0);
        let domain = format!(
            "test{}-{}xnoos",
            std::process::id(),
            SERVED.fetch_add(1, Ordering::SeqCst)
        );
        let resolver = PathBuf::from(format!("/etc/resolver/{domain}"));
        match std::fs::symlink_metadata(&resolver) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            _ => panic!(
                "{} is there already: the test won't touch it",
                resolver.display()
            ),
        }
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, free_port())).expect("a DNS socket");
        let port = socket.local_addr().expect("its address").port();
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .expect("a socket that can be stopped");
        let asked = Arc::new(AtomicUsize::new(0));
        let counting = Arc::clone(&asked);
        let background = Background::spawn(move |stopping| {
            let mut buf = [0; 512];
            while !stopping.load(Ordering::SeqCst) {
                let Ok((len, from)) = socket.recv_from(&mut buf) else {
                    continue;
                };
                if let Some(reply) = dns_reply(&buf[..len], address) {
                    counting.fetch_add(1, Ordering::SeqCst);
                    let _ = socket.send_to(&reply, from);
                }
            }
        });
        let mut server = Self {
            domain,
            resolver,
            made: None,
            asked,
            _background: background,
        };
        assert!(sudo(&["mkdir", "-p", "/etc/resolver"]).0);
        let path = server.resolver.to_string_lossy().into_owned();
        assert!(
            sudo(&[
                "/bin/sh",
                "-c",
                "set -C && printf 'nameserver 127.0.0.1\\nport %s\\n' \"$2\" > \"$1\"",
                "sh",
                &path,
                &port.to_string(),
            ])
            .0,
            "make {path}"
        );
        let made = std::fs::symlink_metadata(&server.resolver).expect("the resolver it made");
        assert!(made.is_file(), "{path} is a file");
        server.made = Some(std::os::unix::fs::MetadataExt::ino(&made));
        server
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Drop for DnsServer {
    fn drop(&mut self) {
        if let Some(made) = self.made
            && std::fs::symlink_metadata(&self.resolver).is_ok_and(|there| {
                there.is_file() && std::os::unix::fs::MetadataExt::ino(&there) == made
            })
        {
            sudo(&["rm", "-f", &self.resolver.to_string_lossy()]);
        }
    }
}

fn dns_reply(query: &[u8], address: Ipv4Addr) -> Option<Vec<u8>> {
    if query.len() < 12 || query[4..6] != [0, 1] {
        return None;
    }
    let mut end = 12;
    loop {
        let len = usize::from(*query.get(end)?);
        end += 1 + len;
        if len == 0 {
            break;
        }
    }
    let question = query.get(12..end + 4)?;
    let is_a = question[question.len() - 4..question.len() - 2] == [0, 1];
    let mut reply = Vec::new();
    reply.extend_from_slice(&query[..2]);
    reply.extend_from_slice(&[0x81, 0x80, 0, 1, 0, u8::from(is_a), 0, 0, 0, 0]);
    reply.extend_from_slice(question);
    if is_a {
        reply.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4]);
        reply.extend_from_slice(&address.octets());
    }
    Some(reply)
}

fn flush_dns_cache() {
    sudo(&["dscacheutil", "-flushcache"]);
    sudo(&["killall", "-HUP", "mDNSResponder"]);
}

#[track_caller]
fn until_looked_up_afresh(name: &str, server: &DnsServer, address: Ipv4Addr) {
    let expected = vec![address.to_string()];
    let deadline = Instant::now() + WAIT;
    loop {
        flush_dns_cache();
        let asked = server.asked();
        let found = looked_up(name);
        if found == expected && server.asked() > asked {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`dscacheutil -q host -a name {name}` shows {found:?}, not {expected:?} from its \
             own resolver"
        );
        thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn names_not_ending_in_noos_resolve_as_before() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let address = Ipv4Addr::new(127, 0, 0, 42);
    let theirs = DnsServer::serve(address);
    let name = format!("web.{}", theirs.domain);
    until_looked_up_afresh(&name, &theirs, address);
    let (_net, _server) = shared::next_served("http://next.reno.noos/");
    until_looked_up_afresh(&name, &theirs, address);
}

const THEIR_RULE: &str =
    "rdr pass on lo0 inet proto tcp from any to 127.78.0.1 port 9 -> 127.0.0.1 port 9\n";

struct TheirRules {
    shown: Vec<String>,
}

impl TheirRules {
    fn load() -> Self {
        let mut pfctl = Command::new("sudo")
            .args(["-n", "pfctl", "-a", ANCHOR, "-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("run pfctl");
        pfctl
            .stdin
            .take()
            .expect("a piped stdin")
            .write_all(THEIR_RULE.as_bytes())
            .expect("send pfctl the rule");
        assert!(
            pfctl.wait().expect("wait for pfctl").success(),
            "load their rule"
        );
        let shown = pf_rules(ANCHOR);
        assert!(!shown.is_empty(), "{ANCHOR} has their rule");
        Self { shown }
    }
}

impl Drop for TheirRules {
    fn drop(&mut self) {
        sudo(&["pfctl", "-a", ANCHOR, "-F", "all"]);
    }
}

#[test]
fn setup_refuses_an_anchor_with_rules_it_did_not_load() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let net = Network::start();
    let theirs = TheirRules::load();
    let before = Snapshot::take();

    net.this.fails(
        &["dns", "setup"],
        &format!(
            "noos: the pf anchor {ANCHOR} has rules noos dns setup didn't load, which it won't \
             replace\n"
        ),
    );

    assert_eq!(net.this.dns(), "off\n");
    assert!(!is_set_up(), "nothing of the setup is there");
    assert_eq!(
        pf_rules(ANCHOR),
        theirs.shown,
        "their rules are as they were"
    );
    assert_eq!(Snapshot::take(), before, "the Mac is as it was");
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(
        pf_rules(ANCHOR),
        theirs.shown,
        "their rules are as they were"
    );
    assert_eq!(Snapshot::take(), before, "the Mac is as it was");
}

#[test]
fn remove_after_an_early_failure_keeps_rules_another_program_loaded() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let mut net = Network::start();
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "resolver");
    net.this.fails(
        &["dns", "setup"],
        "noos: the resolver step failed, as NOOS_TEST_DNS_SETUP_FAIL asks; this Mac is left \
         partly set up; run `noos dns remove` to undo it\n",
    );
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    let theirs = TheirRules::load();

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(
        pf_rules(ANCHOR),
        theirs.shown,
        "their rules are as they were"
    );
    assert!(!is_set_up(), "the setup is undone");
}

struct Flood {
    _background: Background,
}

impl Flood {
    fn start() -> Self {
        let background = Background::spawn(move |stopping| {
            let senders = Arc::new(AtomicUsize::new(0));
            let mut targets = vec![SocketAddr::from((LAST, 9))];
            for port in 40_000..40_010 {
                targets.push(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
                targets.push(SocketAddr::from((LAST, port)));
            }
            while !stopping.load(Ordering::SeqCst) {
                for target in &targets {
                    if senders.load(Ordering::SeqCst) >= 32 {
                        break;
                    }
                    let Ok(mut stream) =
                        TcpStream::connect_timeout(target, Duration::from_millis(50))
                    else {
                        continue;
                    };
                    senders.fetch_add(1, Ordering::SeqCst);
                    let (sending, stop) = (Arc::clone(&senders), Arc::clone(&stopping));
                    thread::spawn(move || {
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                        let bytes = [b'x'; 4096];
                        while !stop.load(Ordering::SeqCst) {
                            match stream.write(&bytes) {
                                Ok(_) => {}
                                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                                Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
                                Err(_) => break,
                            }
                        }
                        sending.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                thread::sleep(Duration::from_millis(5));
            }
        });
        Self {
            _background: background,
        }
    }
}

fn setup_while_flooded(node: &Node) -> Output {
    let flood = Flood::start();
    let mut child = node
        .command(&["dns", "setup"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run noos dns setup");
    let deadline = Instant::now() + Duration::from_secs(90);
    while child.try_wait().expect("wait for noos dns setup").is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            drop(flood);
            panic!("`noos dns setup` didn't end while another program sent to its port");
        }
        thread::sleep(Duration::from_millis(100));
    }
    drop(flood);
    child.wait_with_output().expect("noos dns setup's output")
}

#[test]
fn setup_ends_while_another_program_sends_to_its_port() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let net = Network::start();
    let server = Http::serve("checked");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    let output = setup_while_flooded(&net.this);

    assert!(
        output.status.success(),
        "`noos dns setup` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for port in [server.port].into_iter().chain(other_ports()) {
        until_curl(&format!("http://next.reno.noos:{port}/"), "checked");
    }
}

#[test]
fn setup_with_a_broken_redirect_fails_whatever_other_programs_send() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let mut net = Network::start();
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "redirect");

    let output = setup_while_flooded(&net.this);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "`noos dns setup` failed: {stderr}"
    );
    assert!(
        stderr.starts_with(&format!(
            "noos: a connection to {LAST}:9 doesn't reach 127.0.0.1:"
        )) && stderr
            .ends_with("; this Mac is left partly set up; run `noos dns remove` to undo it\n"),
        "`noos dns setup` said: {stderr}"
    );
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    net.this.quiet(&["dns", "remove"]);
}

fn two_names_set_up(a: &str, a_port: u16, b: &str, b_port: u16) -> Network {
    let net = Network::start();
    net.this.quiet(&["expose", "a", a]);
    net.this.quiet(&["dns", "on"]);
    net.this
        .until_dns(&listing(&net.this.server(), &[("a", FIRST, a_port, false)]));
    net.member.quiet(&["expose", "b", b]);

    set_up_adding_no_addresses(&net.this);

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("a", FIRST, a_port, true), ("b", SECOND, b_port, true)],
    ));
    net
}

#[track_caller]
fn a_and_b_at(ports: impl IntoIterator<Item = u16>, a: &str, b: &str) {
    for port in ports.into_iter().chain(other_ports()) {
        until_curl(&format!("http://a.reno.noos:{port}/"), a);
        until_curl(&format!("http://b.reno.noos:{port}/"), b);
    }
}

#[test]
fn setup_adds_no_addresses_to_lo0_while_names_are_served() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    no_setup_addresses_on_lo0("before the setup");
    let (a, b) = (Http::serve("a on this node"), Http::serve("b on a member"));

    let net = two_names_set_up(&a.tcp(), a.port, &b.tcp(), b.port);

    a_and_b_at([a.port, b.port], "a on this node", "b on a member");
    no_setup_addresses_on_lo0("while a and b are served");

    set_up_adding_no_addresses(&net.this);
    a_and_b_at([a.port, b.port], "a on this node", "b on a member");
    no_setup_addresses_on_lo0("while a and b are still served");
}

#[test]
fn two_names_on_the_same_port_reach_their_own_services() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let a = Http::serve("a on this node");
    let b = TcpListener::bind((Ipv6Addr::LOCALHOST, a.port))
        .unwrap_or_else(|err| panic!("bind [::1]:{}: {err}", a.port));
    let _b = Serving::start(b, |stream| {
        thread::spawn(move || answer_http(stream, "b on a member"));
        true
    });

    let _net = two_names_set_up(&a.tcp(), a.port, &format!("tcp:[::1]:{}", a.port), a.port);

    a_and_b_at([a.port], "a on this node", "b on a member");
    for port in [a.port].into_iter().chain(other_ports()) {
        until_answered(at(FIRST, port), "a on this node");
        until_answered(at(SECOND, port), "b on a member");
    }
    no_setup_addresses_on_lo0("while a and b are served on the same port");
}

fn unused_addresses() -> [Ipv4Addr; 4] {
    [
        SECOND,
        Ipv4Addr::new(127, 77, 0, 100),
        Ipv4Addr::new(127, 77, 0, 200),
        LAST,
    ]
}

#[test]
fn a_connection_to_a_setup_address_no_name_uses_is_refused_at_once() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let (_net, server, _expected) =
        shared::next_is_set_up_by("next alone", set_up_adding_no_addresses);
    shared::next_at_every_port(&server, "next alone");

    for address in unused_addresses() {
        for port in [server.port].into_iter().chain(other_ports()) {
            refused(at(address, port));
        }
    }
    no_setup_addresses_on_lo0("while next is served");
}

#[test]
fn ports_in_use_on_localhost_get_no_connection_meant_for_an_unused_address() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let held: Vec<TcpListener> = (40_000..=40_099)
        .filter_map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok())
        .collect();
    for listener in &held {
        listener
            .set_nonblocking(true)
            .expect("a listener that doesn't wait");
    }

    let (_net, server, _expected) =
        shared::next_is_set_up_by("next beside the held ports", set_up_adding_no_addresses);
    shared::next_at_every_port(&server, "next beside the held ports");

    for address in unused_addresses() {
        for port in [server.port, 40_000, 40_099]
            .into_iter()
            .chain(other_ports())
        {
            refused(at(address, port));
        }
    }
    for listener in &held {
        assert!(
            matches!(listener.accept(), Err(err) if err.kind() == ErrorKind::WouldBlock),
            "the listener on {:?} took a connection",
            listener.local_addr()
        );
    }
    no_setup_addresses_on_lo0("while next is served");
}

fn redirects() -> BTreeMap<Ipv4Addr, u16> {
    let mut sent = BTreeMap::new();
    for rule in sudo(&["pfctl", "-a", ANCHOR, "-s", "nat"])
        .1
        .lines()
        .map(str::trim)
        .filter(|rule| rule.starts_with("rdr "))
    {
        let words: Vec<&str> = rule.split_whitespace().collect();
        let arrow = words
            .iter()
            .position(|word| *word == "->")
            .unwrap_or_else(|| panic!("the rule {rule:?} redirects"));
        let to = words[..arrow]
            .iter()
            .rposition(|word| *word == "to")
            .unwrap_or_else(|| panic!("the rule {rule:?} names where it is to"));
        let address: Ipv4Addr = words[to + 1]
            .parse()
            .unwrap_or_else(|_| panic!("the rule {rule:?} is to one address"));
        let port = match words[arrow + 1..] {
            ["127.0.0.1", "port", port] => port.parse::<u16>().ok(),
            _ => None,
        }
        .unwrap_or_else(|| panic!("the rule {rule:?} sends to one port on 127.0.0.1"));
        assert!(
            sent.insert(address, port).is_none(),
            "{address} has one rule"
        );
    }
    sent
}

fn listeners_on(port: u16) -> Vec<String> {
    run(
        "lsof",
        &["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fcn"],
    )
    .1
    .lines()
    .filter(|line| !line.starts_with('p') && !line.starts_with('f'))
    .map(str::to_owned)
    .collect()
}

#[test]
fn the_anchor_sends_each_setup_address_to_its_own_port_on_localhost() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let (_net, server, _expected) =
        shared::next_is_set_up_by("next at its own port", set_up_adding_no_addresses);

    let sent = redirects();

    assert_eq!(
        sent.keys().copied().collect::<BTreeSet<_>>(),
        added(),
        "the addresses the anchor {ANCHOR} sends on"
    );
    let ports: BTreeSet<u16> = sent.values().copied().collect();
    assert_eq!(ports.len(), sent.len(), "each address has its own port");
    let port = sent[&FIRST];
    assert_eq!(
        listeners_on(port),
        ["cnoos", &format!("n127.0.0.1:{port}")],
        "the program listening on port {port}"
    );
    shared::next_at_every_port(&server, "next at its own port");
    no_setup_addresses_on_lo0("while next is served");
}

#[test]
fn setup_keeps_exactly_the_addresses_lo0_had_in_the_range() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    add_to_lo0(&[Ipv4Addr::new(127, 77, 0, 9), Ipv4Addr::new(127, 77, 0, 200)]);
    let theirs = setup_lines();
    assert_eq!(theirs.len(), 2, "lo0 has their addresses: {theirs:?}");

    let (net, server, _expected) =
        shared::next_is_set_up_by("next beside theirs", |node| set_up_keeping(node, &theirs));
    shared::next_at_every_port(&server, "next beside theirs");
    assert_eq!(setup_lines(), theirs, "while next is served");

    set_up_keeping(&net.this, &theirs);
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(setup_lines(), theirs, "after `noos dns remove`");
}

pub(crate) const UPGRADED: &str = "after the upgrade";

pub(crate) fn older_setup() -> (Snapshot, Vec<String>) {
    let kept = Ipv4Addr::new(127, 77, 0, 9);
    add_to_lo0(&[kept]);
    let before = Snapshot::take();
    let theirs = setup_lines();
    let older: Vec<Ipv4Addr> = added().into_iter().filter(|a| *a != kept).collect();
    add_to_lo0(&older);
    assert!(sudo(&["mkdir", "-p", STATE_DIR]).0, "make {STATE_DIR}");
    let state = Path::new(STATE_DIR).join("dns-setup.state");
    assert!(
        sudo(&[
            "/bin/sh",
            "-c",
            "umask 077 && printf 'address %s\\nboot \\nport 40000\\nanchor owned\\n' \"$2\" > \"$1\"",
            "sh",
            &state.to_string_lossy(),
            &kept.to_string(),
        ])
        .0,
        "write the older setup's {}",
        state.display()
    );
    (before, theirs)
}

pub(crate) fn upgraded(net: &Network, server: &Http, theirs: &[String], before: &Snapshot) {
    shared::next_at_every_port(server, UPGRADED);
    assert_eq!(setup_lines(), theirs, "while next is served");

    net.this.quiet(&["dns", "remove"]);
    assert_eq!(setup_lines(), theirs, "after `noos dns remove`");
    assert_eq!(Snapshot::take(), *before, "the Mac is as it was");
}

#[test]
fn setup_over_an_older_setup_takes_away_only_the_addresses_it_added() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let (before, theirs) = older_setup();

    let (net, server, _expected) =
        shared::next_is_set_up_by(UPGRADED, |node| set_up_keeping(node, &theirs));
    upgraded(&net, &server, &theirs, &before);
}
