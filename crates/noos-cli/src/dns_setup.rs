//! What `noos dns setup` and `noos dns remove` change on a Mac, and how.
//!
//! # The problem
//!
//! `noos dns` serves the network's services on `127.77.0.x` addresses, but a Mac has only
//! `127.0.0.1` until more loopback addresses are added, and a program reaches a service at the
//! port the service is exposed at. Reaching a service by name, at any port, in any program, needs
//! the Mac itself set up: the lookups of `.noos` names sent to where the node answers DNS queries,
//! the addresses on `lo0`, and the connections to any port of them reaching the node, now and at
//! every boot.
//!
//! # What the commands do
//!
//! `noos dns setup` starts the node when none is running, then asks for administrator rights with
//! one `sudo`, the one first on `PATH`, on the terminal, so it prompts as it does, and the `sudo`
//! runs this same program as root: `noos dns setup --apply`, which keeps the firewall's state as
//! it is, writes `/etc/resolver/noos`, adds `127.77.0.1` to `127.77.0.254` to `lo0`, sets the
//! firewall rule for their ports, installs the launchd job `com.github.redrossa.noos.loopback`
//! from a plist in `/Library/LaunchDaemons` with `RunAtLoad`, which runs `noos dns setup --boot`
//! at every boot, and clears the DNS cache. Then `noos dns setup` turns DNS on. `noos dns remove`
//! does the same in reverse, and turns DNS off.
//!
//! The rule for the ports is fixed at boot while service ports change at runtime: it sends every
//! TCP port on `127.77.0.N` to `127.0.0.1` at `DNS_SETUP_PROXY_PORT_BASE` plus `N`, and the node
//! listens on those ports while DNS is on, serving a connection it takes there as a connection to
//! the port of the name with that address. The rules go in a pf anchor of their own,
//! `com.apple/noos`, which the main ruleset `/etc/pf.conf` loads evaluates, so every rule there
//! was stays as it was, and `noos dns remove` empties that anchor and puts pf on or off as it was
//! back.
//!
//! A `sudo` that is refused, one that exits non-zero or is killed, fails the command with `noos
//! dns <action> needs administrator rights`, changing nothing: the machine work runs only under a
//! `sudo` that succeeded. When a step of the machine work fails, it says what failed on stderr and
//! exits 1, so the `sudo` that ran it shows what went wrong; the command reports the refusal of
//! administrator rights the same way, since `sudo`'s own exit says no more than that.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use noos_node::{
    DNS_SETUP_FIRST_ADDRESS, DNS_SETUP_LAST_ADDRESS, DNS_SETUP_PROXY_PORT_BASE, DnsAddress,
};

/// The launchd job that sets the loopback addresses and the rule for their ports up at every
/// boot.
const LABEL: &str = "com.github.redrossa.noos.loopback";

/// Where `noos dns setup` sends the lookups of names ending in `.noos`.
const RESOLVER: &str = "/etc/resolver/noos";

/// The folder launchd starts the system's jobs from at every boot.
const LAUNCH_DAEMONS: &str = "/Library/LaunchDaemons";

/// The firewall's settings at boot.
const PF_CONF: &str = "/etc/pf.conf";

/// The pf anchor the rules for the ports are in. The main ruleset `/etc/pf.conf` loads evaluates
/// the translation rules of every anchor in `com.apple`, through [`NAT_ANCHOR`] and
/// [`RDR_ANCHOR`].
const ANCHOR: &str = "com.apple/noos";

/// The rule of the main ruleset that evaluates [`ANCHOR`]'s `rdr` rules, as `pfctl -s nat` shows
/// it.
const RDR_ANCHOR: &str = "rdr-anchor \"com.apple/*\"";

/// The rule of the main ruleset that evaluates [`ANCHOR`]'s `nat` rules, as `pfctl -s nat` shows
/// it.
const NAT_ANCHOR: &str = "nat-anchor \"com.apple/*\"";

/// The addresses the `nat` rule of [`ANCHOR`] covers, the setup addresses among them.
const SETUP_NET: &str = "127.77.0.0/24";

/// The folder the state the setup keeps is in, for `noos dns remove` to put the firewall back.
const STATE_DIR: &str = "/Library/Application Support/noos";

/// How long `flush` waits for the system's resolver to show what the setup left of it.
const FLUSH_LIMIT: Duration = Duration::from_secs(10);

// --- What the user's commands run ----------------------------------------------------------------

/// `noos dns setup`, the user's command: ask for administrator rights with one `sudo`, which runs
/// this same program's `--apply` as root, with the nameserver and port of `/etc/resolver/noos`
/// from `address`, the address the node answers DNS queries on.
pub fn setup(address: &DnsAddress) -> io::Result<()> {
    let text = address.to_string();
    let (nameserver, port) = text
        .rsplit_once(':')
        .expect("a DnsAddress is <HOST>:<PORT>");
    let mut command = sudo(&["dns", "setup", "--apply"])?;
    command.arg(nameserver).arg(port);
    run(&mut command, "setup")
}

/// `noos dns remove`, the user's command: ask for administrator rights with one `sudo`, which
/// runs this same program's `--apply` as root.
pub fn remove() -> io::Result<()> {
    run(&mut sudo(&["dns", "remove", "--apply"])?, "remove")
}

/// `sudo`, the one first on `PATH`, with `args`, on the terminal, so it prompts as it does.
fn sudo(args: &[&str]) -> io::Result<Command> {
    let exe = std::env::current_exe()?;
    let mut command = Command::new("sudo");
    command.arg(exe).args(args);
    Ok(command)
}

/// Run `command` and wait for it, with the terminal, so `sudo` prompts as it does. A `sudo` that
/// fails, by exiting non-zero or being killed, is a refusal of administrator rights, whatever
/// the machine work under it ended up doing.
fn run(command: &mut Command, action: &str) -> io::Result<()> {
    let status = command.status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "noos dns {action} needs administrator rights"
        )));
    }
    Ok(())
}

// --- The machine work, as root --------------------------------------------------------------------

/// `noos dns setup --boot`: the work the launchd job runs at every boot, and nothing else: the
/// loopback addresses and the firewall rule for their ports.
///
/// A step that fails ends the program with exit 1, after what failed is said on stderr, for the
/// command to report a refusal of administrator rights, which is what a failure of the machine
/// work looks like to the `sudo` that ran it.
pub fn boot() {
    if let Err(err) = loopback() {
        eprintln!("noos dns setup --boot: {err}");
        std::process::exit(1);
    }
}

/// `noos dns setup --apply [NAMESERVER] [PORT]`: set the Mac up now, with the nameserver and
/// port of `/etc/resolver/noos` when both are given, which is what the user's command passes.
pub fn apply(nameserver: Option<&str>, port: Option<u16>) {
    if let Err(err) = apply_work(nameserver, port) {
        eprintln!("noos dns setup: {err}");
        std::process::exit(1);
    }
}

fn apply_work(nameserver: Option<&str>, port: Option<u16>) -> io::Result<()> {
    // The firewall's state as it is now, before anything changes it, and only when the Mac isn't
    // set up yet: a setup over a setup keeps the state the first one kept, which is the state
    // before both.
    record_pf_state()?;
    if let (Some(nameserver), Some(port)) = (nameserver, port) {
        write_resolver(nameserver, port)?;
    }
    loopback()?;
    install_job()?;
    check_redirect()?;
    flush(
        nameserver
            .zip(port)
            .map(|(nameserver, port)| Expectation::At(nameserver.to_owned(), port)),
    );
    Ok(())
}

/// `noos dns remove --apply`: undo everything `noos dns setup` did, the loopback addresses
/// included, and leave the firewall as the setup found it.
pub fn undo() {
    if let Err(err) = undo_work() {
        eprintln!("noos dns remove: {err}");
        std::process::exit(1);
    }
}

fn undo_work() -> io::Result<()> {
    // The job goes first, so it doesn't run again while the work undoes it.
    bootout_job();
    remove_file(Path::new(RESOLVER));
    // The state is read before it goes, for the firewall to be put back as it was.
    let pf_state = read_pf_state();
    remove_file(&state_path());
    remove_addresses()?;
    restore_firewall(pf_state.as_ref())?;
    flush(Some(Expectation::Gone));
    Ok(())
}

/// The work the launchd job runs at every boot: the loopback addresses and the firewall rule for
/// their ports, which is also what the setup does now.
fn loopback() -> io::Result<()> {
    add_addresses()?;
    load_rules()?;
    Ok(())
}

// --- The loopback addresses ---------------------------------------------------------------------

/// Add the loopback addresses `noos dns setup` sets up, `127.77.0.1` to `127.77.0.254`, to `lo0`,
/// the ones `lo0` doesn't have yet.
fn add_addresses() -> io::Result<()> {
    let have = lo0_addresses()?;
    for octet in u32::from(DNS_SETUP_FIRST_ADDRESS)..=u32::from(DNS_SETUP_LAST_ADDRESS) {
        let address = Ipv4Addr::from(octet);
        if !have.contains(&address) {
            checked("ifconfig", &["lo0", "alias", &address.to_string()])?;
        }
    }
    Ok(())
}

/// Take the loopback addresses `noos dns setup` adds away from `lo0`, the ones it has.
fn remove_addresses() -> io::Result<()> {
    for address in lo0_addresses()?.into_iter().filter(in_setup_range) {
        checked("ifconfig", &["lo0", "-alias", &address.to_string()])?;
    }
    Ok(())
}

/// Whether `address` is one `noos dns setup` adds: `127.77.0.1` to `127.77.0.254`.
fn in_setup_range(address: &Ipv4Addr) -> bool {
    DNS_SETUP_FIRST_ADDRESS <= *address && *address <= DNS_SETUP_LAST_ADDRESS
}

/// The IPv4 addresses `lo0` has, from `ifconfig lo0`.
fn lo0_addresses() -> io::Result<BTreeSet<Ipv4Addr>> {
    let (ok, shown) = tool("ifconfig", &["lo0"])?;
    if !ok {
        return Err(io::Error::other("ifconfig lo0 failed"));
    }
    Ok(shown
        .lines()
        .filter_map(|line| line.trim().strip_prefix("inet "))
        .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .collect())
}

// --- The firewall --------------------------------------------------------------------------------

/// Set the firewall rule for the ports: every TCP port on `127.77.0.1` to `127.77.0.254` reaches
/// `127.0.0.1` at `DNS_SETUP_PROXY_PORT_BASE` plus the address's last octet, and pf is on.
///
/// The rules go in an anchor of their own, [`ANCHOR`], which the main ruleset's
/// `nat-anchor "com.apple/*"` and `rdr-anchor "com.apple/*"`, from `/etc/pf.conf`, evaluate, so
/// the main ruleset and every other anchor stay as they were. They can't go after the main
/// ruleset's own rules: pf takes translation rules only before filter rules, and `/etc/pf.conf`
/// ends with a filter anchor, so `pfctl -f` refuses such a ruleset. Only when the main ruleset has no rules at all, as when
/// nothing loaded `/etc/pf.conf` yet, is it loaded with what `/etc/pf.conf` has, the rules macOS
/// loads at boot, for the anchor to be evaluated.
fn load_rules() -> io::Result<()> {
    let result = ensure_rdr_anchor().and_then(|()| {
        // A program connecting to a setup address sends from that same address, so the answer
        // that comes back to it, after the redirect puts the address back as its source, is
        // headed for a setup address too, and would be redirected again, to the node, when it
        // enters `lo0`. Sending from `127.0.0.1` instead keeps the answer clear of the redirect:
        // the state of this translation takes it back to the program before any rule sees it.
        let mut rules = format!(
            "nat pass on lo0 inet proto tcp from {SETUP_NET} to {SETUP_NET} -> 127.0.0.1\n"
        );
        for octet in u32::from(DNS_SETUP_FIRST_ADDRESS)..=u32::from(DNS_SETUP_LAST_ADDRESS) {
            let address = Ipv4Addr::from(octet);
            let port = DNS_SETUP_PROXY_PORT_BASE + u16::from(address.octets()[3]);
            rules.push_str(&format!(
                "rdr pass on lo0 inet proto tcp from any to {address} -> 127.0.0.1 port {port}\n"
            ));
        }
        load_ruleset(Some(ANCHOR), &rules)
    });
    // Whether they loaded or not, pf is turned on, so the rules take effect.
    let on = checked("pfctl", &["-E"]);
    result?;
    on
}

/// How long [`check_redirect`] tries to reach the node through the rule for the ports.
const CHECK_LIMIT: Duration = Duration::from_secs(5);

/// Check that a connection to a port of the last setup address reaches `127.0.0.1` at its port
/// for the node, which this listens on itself when the node doesn't yet. When it doesn't within
/// [`CHECK_LIMIT`], the error says so, with what pf shows of the rules, what is left, and what to
/// run to undo it: a setup whose ports reach nothing isn't a setup that worked.
fn check_redirect() -> io::Result<()> {
    let port = DNS_SETUP_PROXY_PORT_BASE + u16::from(DNS_SETUP_LAST_ADDRESS.octets()[3]);
    // Held for as long as the check runs; when the node holds the port, it takes the connection.
    let _listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port));
    let target = std::net::SocketAddr::from((DNS_SETUP_LAST_ADDRESS, 9));
    let deadline = Instant::now() + CHECK_LIMIT;
    let error = loop {
        match std::net::TcpStream::connect_timeout(&target, Duration::from_secs(1)) {
            Ok(_) => return Ok(()),
            Err(err) if Instant::now() >= deadline => break err,
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    };
    Err(io::Error::other(format!(
        "a connection to {target} doesn't reach 127.0.0.1:{port} ({error}); this Mac is left set \
         up, run `noos dns remove` to undo it; {}",
        pf_report()
    )))
}

/// What pf shows of the rule for the ports, on one line: its status, the main ruleset's
/// translation rules and anchors, and the rule for the last setup address with its counts.
fn pf_report() -> String {
    let last = DNS_SETUP_LAST_ADDRESS.to_string();
    let shown = |args: &[&str]| -> Vec<String> {
        tool("pfctl", args)
            .map(|(_, shown)| {
                shown
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let main = shown(&["-v", "-s", "nat"]);
    let anchors = shown(&["-s", "Anchors", "-v"]);
    let rules = shown(&["-a", ANCHOR, "-v", "-s", "nat"]);
    let rule: Vec<String> = rules
        .iter()
        .position(|line| line.contains(&format!("to {last} ")))
        .map(|at| rules[at..rules.len().min(at + 2)].to_vec())
        .unwrap_or_default();
    format!(
        "pf status {}; main nat: {}; anchors: {}; {} rules in {ANCHOR}: {}",
        pf_status(),
        main.join(" | "),
        anchors.join(" "),
        rules.iter().filter(|line| line.starts_with("rdr")).count(),
        rule.join(" | ")
    )
}

/// Make sure the main ruleset evaluates [`ANCHOR`]'s translation rules: it has
/// `nat-anchor "com.apple/*"` and `rdr-anchor "com.apple/*"`, or, when it has no rules at all, it
/// gets `/etc/pf.conf`'s.
fn ensure_rdr_anchor() -> io::Result<()> {
    if has_rdr_anchor() {
        return Ok(());
    }
    if !pf_rules(None, "nat").is_empty() || !pf_rules(None, "rules").is_empty() {
        return Err(io::Error::other(format!(
            "the firewall's main ruleset has no {NAT_ANCHOR} and {RDR_ANCHOR}, which the rules \
             for the ports need"
        )));
    }
    let conf = std::fs::read_to_string(PF_CONF)
        .map_err(|err| io::Error::other(format!("{PF_CONF}: {err}")))?;
    load_ruleset(None, &conf)?;
    if has_rdr_anchor() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{PF_CONF} has no {NAT_ANCHOR} and {RDR_ANCHOR}, which the rules for the ports need"
        )))
    }
}

/// Whether the main ruleset has `nat-anchor "com.apple/*"` and `rdr-anchor "com.apple/*"`, as
/// `pfctl -s nat` shows them.
fn has_rdr_anchor() -> bool {
    pf_rules(None, "nat")
        .iter()
        .any(|rule| rule.trim().starts_with(RDR_ANCHOR))
        && pf_rules(None, "nat")
            .iter()
            .any(|rule| rule.trim().starts_with(NAT_ANCHOR))
}

/// Load `rules` as the ruleset of `anchor`, or of the main ruleset for `None`, from a file of its
/// own that goes after it.
fn load_ruleset(anchor: Option<&str>, rules: &str) -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("noos-pf-{}.conf", std::process::id()));
    std::fs::write(&path, rules)?;
    let file = path.to_string_lossy().into_owned();
    let mut args = Vec::new();
    if let Some(anchor) = anchor {
        args.extend(["-a", anchor]);
    }
    args.extend(["-f", &file]);
    let result = checked("pfctl", &args);
    remove_file(&path);
    result
}

/// Put the firewall back as the setup found it: [`ANCHOR`] without rules, the main ruleset
/// without rules when it had none before the setup, and pf off when it was off before the setup.
fn restore_firewall(state: Option<&PfState>) -> io::Result<()> {
    if !pf_rules(Some(ANCHOR), "nat").is_empty() {
        checked("pfctl", &["-a", ANCHOR, "-F", "nat"])?;
    }
    let Some(state) = state else {
        return Ok(());
    };
    if !state.had_rules && has_rdr_anchor() {
        load_ruleset(None, "")?;
    }
    if state.status.eq_ignore_ascii_case("disabled") && pf_status().eq_ignore_ascii_case("enabled")
    {
        checked("pfctl", &["-d"])?;
    }
    Ok(())
}

/// Keep the firewall's state as it is now, when the Mac isn't set up yet, so `noos dns remove`
/// can put it back: the status `pfctl -s info` shows and whether the main ruleset had rules.
fn record_pf_state() -> io::Result<()> {
    if is_set_up() {
        return Ok(());
    }
    let state = PfState {
        status: pf_status(),
        had_rules: !pf_rules(None, "nat").is_empty() || !pf_rules(None, "rules").is_empty(),
    };
    std::fs::create_dir_all(STATE_DIR)?;
    std::fs::write(
        state_path(),
        format!(
            "{}\n{}\n",
            state.status,
            if state.had_rules { "rules" } else { "no-rules" }
        ),
    )
}

/// The state the setup kept of the firewall: the status `pfctl -s info` shows, or `unknown` when
/// it can't be read, and whether the main ruleset had rules.
struct PfState {
    status: String,
    had_rules: bool,
}

/// The state [`record_pf_state`] kept, or `None` when there is none.
fn read_pf_state() -> Option<PfState> {
    let text = std::fs::read_to_string(state_path()).ok()?;
    let mut lines = text.lines();
    let status = lines.next()?.to_owned();
    let had_rules = lines.next() == Some("rules");
    Some(PfState { status, had_rules })
}

/// The firewall's status, the first word after `Status:` in `pfctl -s info`, or `unknown` when it
/// can't be read.
fn pf_status() -> String {
    match tool("pfctl", &["-s", "info"]) {
        Ok((_, shown)) => shown
            .lines()
            .find_map(|line| line.strip_prefix("Status:"))
            .and_then(|status| status.split_whitespace().next())
            .unwrap_or("unknown")
            .to_owned(),
        Err(_) => "unknown".to_owned(),
    }
}

/// The rules of `anchor`, or of the main ruleset for `None`, of the kind `pfctl -s` shows them under, `nat` or `rules`, as
/// `pfctl -s nat` and `pfctl -s rules` show them, one line each.
fn pf_rules(anchor: Option<&str>, kind: &str) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(anchor) = anchor {
        args.extend(["-a", anchor]);
    }
    args.extend(["-s", kind]);
    match tool("pfctl", &args) {
        Ok((_, shown)) => shown
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_owned)
            .collect(),
        Err(_) => Vec::new(),
    }
}

// --- The resolver and the DNS cache ---------------------------------------------------------------

/// Send every lookup of a name ending in `.noos` to `nameserver` at `port`, in
/// `/etc/resolver/noos`.
fn write_resolver(nameserver: &str, port: u16) -> io::Result<()> {
    let dir = Path::new(RESOLVER)
        .parent()
        .expect("a path with a parent")
        .to_path_buf();
    std::fs::create_dir_all(&dir)?;
    std::fs::write(RESOLVER, format!("nameserver {nameserver}\nport {port}\n"))
}

/// What `flush` waits for the system's resolver to show of the resolver for `.noos`.
enum Expectation {
    /// The nameserver and port the setup wrote.
    At(String, u16),
    /// None, which is what `noos dns remove` leaves.
    Gone,
}

/// Clear the system's DNS cache, so the lookups go to the resolver that is there now, and wait
/// for `scutil --dns` to show what `expect` says of the resolver for `.noos`, so the command ends
/// with what the system shows. Best effort: a cache command that fails or a resolver that doesn't
/// show up in time leaves what was done as it is.
fn flush(expect: Option<Expectation>) {
    let _ = tool("dscacheutil", &["-flushcache"]);
    let _ = tool("killall", &["-HUP", "mDNSResponder"]);
    let Some(expect) = expect else { return };
    let deadline = Instant::now() + FLUSH_LIMIT;
    loop {
        let shown = noos_resolver();
        let shown = match &expect {
            Expectation::At(nameserver, port) => shown.is_some_and(|resolver| {
                resolver
                    .get("nameserver[0]")
                    .is_some_and(|n| n == nameserver)
                    && resolver.get("port").and_then(|port| port.parse().ok()) == Some(*port)
            }),
            Expectation::Gone => shown.is_none(),
        };
        if shown || Instant::now() >= deadline {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// The settings `scutil --dns` shows for the resolver of the domain `noos`, as `(key, value)`, or
/// `None` when the system has no resolver for it.
fn noos_resolver() -> Option<BTreeMap<String, String>> {
    let (_, shown) = tool("scutil", &["--dns"]).ok()?;
    let mut blocks: Vec<BTreeMap<String, String>> = Vec::new();
    for line in shown.lines() {
        let line = line.trim();
        if line.starts_with("resolver #") {
            blocks.push(BTreeMap::new());
        } else if let (Some(block), Some((key, value))) = (blocks.last_mut(), line.split_once(':'))
        {
            block.insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    blocks
        .into_iter()
        .find(|block| block.get("domain").map(String::as_str) == Some("noos"))
}

// --- The launchd job ------------------------------------------------------------------------------

/// Install the launchd job `com.github.redrossa.noos.loopback`, which sets the addresses and the
/// rule up at every boot, and load it, which is what runs it now.
fn install_job() -> io::Result<()> {
    std::fs::create_dir_all(LAUNCH_DAEMONS)?;
    std::fs::write(plist_path(), plist()?)?;
    // A job already loaded is taken out first, so the new one loads in its place.
    let _ = tool("launchctl", &["bootout", &format!("system/{LABEL}")]);
    let path = plist_path().to_string_lossy().into_owned();
    // `bootstrap` is how launchd loads a job now; where it refuses, the older `load` does the
    // same.
    if checked("launchctl", &["bootstrap", "system", &path]).is_ok() {
        return Ok(());
    }
    checked("launchctl", &["load", "-w", &path])
}

/// Take the job out of launchd and away with its plist, wherever it is loaded from.
fn bootout_job() {
    let _ = tool("launchctl", &["bootout", &format!("system/{LABEL}")]);
    if let Some(path) = job_path() {
        remove_file(&path);
    }
    remove_file(&plist_path());
}

/// Whether launchd has the job loaded, from `launchctl print` showing it.
fn job_loaded() -> bool {
    tool("launchctl", &["print", &format!("system/{LABEL}")]).is_ok_and(|(ok, _)| ok)
}

/// The plist launchd loaded the job from, from the `path = ` line `launchctl print` shows, or
/// `None` when launchd has no such job.
fn job_path() -> Option<PathBuf> {
    let (ok, shown) = tool("launchctl", &["print", &format!("system/{LABEL}")]).ok()?;
    if !ok {
        return None;
    }
    shown
        .lines()
        .find_map(|line| line.trim().strip_prefix("path = ").map(PathBuf::from))
}

/// Whether anything `noos dns setup` sets up is there: the resolver, the job's plist, the job
/// itself loaded in launchd, or any `127.77.x.x` address on `lo0`.
fn is_set_up() -> bool {
    Path::new(RESOLVER).exists()
        || plist_path().exists()
        || job_loaded()
        || lo0_addresses().is_ok_and(|addresses| addresses.iter().any(in_noos_range))
}

/// Whether `address` is one `noos dns` gives names: `127.77.0.0/16`.
fn in_noos_range(address: &Ipv4Addr) -> bool {
    address.octets()[..2] == [127, 77]
}

/// The job's plist: the job runs this same program's `--boot` as root, and launchd runs it when
/// it loads, which is what sets the addresses and the rule up now, as `RunAtLoad` has it.
fn plist() -> io::Result<String> {
    let exe = std::env::current_exe()?;
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{}</string>
		<string>dns</string>
		<string>setup</string>
		<string>--boot</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
</dict>
</plist>
"#,
        exe.display()
    ))
}

/// Where the job's plist is.
fn plist_path() -> PathBuf {
    Path::new(LAUNCH_DAEMONS).join(format!("{LABEL}.plist"))
}

/// Where the state the setup keeps is.
fn state_path() -> PathBuf {
    Path::new(STATE_DIR).join("dns-setup.state")
}

// --- Running the system's tools --------------------------------------------------------------------

/// Run `program` with `args`, and return whether it exited 0 and its stdout. Its stdin is none
/// and its stderr is left out, so nothing the machine work runs is printed.
fn tool(program: &str, args: &[&str]) -> io::Result<(bool, String)> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

/// Run `program` with `args`, and fail when it doesn't exit 0. When it fails, the error says what
/// the tool wrote to stderr, so a step that fails is diagnosable; its output is captured, never
/// printed, so the machine work stays quiet while it runs.
fn checked(program: &str, args: &[&str]) -> io::Result<()> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    // On one line, as every error is.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    if stderr.is_empty() {
        Err(io::Error::other(format!("{program} {args:?} failed")))
    } else {
        Err(io::Error::other(format!(
            "{program} {args:?} failed: {stderr}"
        )))
    }
}

/// Remove `path`, when it is there, and say nothing when it isn't or can't go.
fn remove_file(path: &Path) {
    let _ = std::fs::remove_file(path);
}
