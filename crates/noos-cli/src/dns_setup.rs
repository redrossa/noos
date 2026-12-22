use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use tokio::runtime::Runtime;

use noos_node::{
    Client, Config, DNS_SETUP_FIRST_ADDRESS, DNS_SETUP_FIRST_PORT, DNS_SETUP_FIRST_PORT_FILE,
    DNS_SETUP_JOB, DNS_SETUP_LAST_ADDRESS, DNS_SETUP_PLIST, DNS_SETUP_PORT_FILE, DnsAddress,
    absolute_path, dns_setup_port, lo0_changes, pf_skips_lo0,
};

use crate::dns_setup_shared::{
    ENV_TEST_DNS_SETUP_BOOT, Failure, SETTLE_LIMIT, StateLines, Step, checked, checked_stderr,
    exit_if_boot_failed, fail_point, fails, feed, install_as_root, lock_at, pick_ports, read_state,
    remove_file, report, write_with_mode,
};

const RESOLVER: &str = "/etc/resolver/noos";

const HELPER: &str = "/Library/PrivilegedHelperTools/com.github.redrossa.noos.loopback";

const WATCH_JOB: &str = "com.github.redrossa.noos.loopback-watch";

const WATCH_PLIST: &str = "/Library/LaunchDaemons/com.github.redrossa.noos.loopback-watch.plist";

const WATCH_INTERVAL: Duration = Duration::from_secs(1);

const PF_CONF: &str = "/etc/pf.conf";

const ANCHOR: &str = "com.apple/noos";

const ANCHOR_HOOKS: [&str; 2] = ["nat-anchor \"com.apple/*\"", "rdr-anchor \"com.apple/*\""];

const SETUP_NET: &str = "127.77.0.0/24";

const STATE_DIR: &str = "/Library/Application Support/noos";

const IFCONFIG: &str = "/sbin/ifconfig";
const PFCTL: &str = "/sbin/pfctl";
const LAUNCHCTL: &str = "/bin/launchctl";
const DSCACHEUTIL: &str = "/usr/bin/dscacheutil";
const KILLALL: &str = "/usr/bin/killall";
const SCUTIL: &str = "/usr/sbin/scutil";
const SYSCTL: &str = "/usr/sbin/sysctl";

const BOOT_LIMIT: Duration = Duration::from_secs(60);

pub use crate::dns_setup_shared::ENV_TEST_DNS_SETUP_WAIT;

const LOOKUP_LIMIT: Duration = Duration::from_secs(180);

fn lookup_wait() -> io::Result<Duration> {
    let Some(value) = std::env::var_os(ENV_TEST_DNS_SETUP_WAIT).filter(|value| !value.is_empty())
    else {
        return Ok(LOOKUP_LIMIT);
    };
    let value = value.to_string_lossy();
    value.parse::<u64>().map(Duration::from_secs).map_err(|_| {
        io::Error::other(format!(
            "{ENV_TEST_DNS_SETUP_WAIT} is '{value}'; it takes a whole number of seconds"
        ))
    })
}

fn until_lookups_sent(nameserver: IpAddr, port: u16, wait: Duration) -> io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    let probe_port = socket.local_addr()?.port();
    let mut domain = String::from("noos-check-");
    for byte in nonce() {
        use std::fmt::Write as _;
        let _ = write!(domain, "{byte:02x}");
    }
    let probe = Path::new(RESOLVER)
        .parent()
        .expect("a path with a parent")
        .join(&domain);
    let result = (|| {
        write_resolver_at(&probe, IpAddr::V4(Ipv4Addr::LOCALHOST), probe_port)?;
        flush();
        answer_lookups(&socket, wait, &format!("check.{domain}"))
            .map_err(|()| lookups_not_sent(nameserver, port))
    })();
    let removed = remove_file(&probe);
    result.and(removed)
}

fn answer_lookups(socket: &UdpSocket, wait: Duration, name: &str) -> Result<(), ()> {
    let started = Instant::now();
    let (done_tx, done_rx) = mpsc::channel();
    let mut asking = false;
    let mut query = vec![0; 65_535];
    loop {
        let elapsed = started.elapsed();
        if elapsed >= wait {
            return Err(());
        }
        if done_rx.try_recv().is_ok() {
            asking = false;
        }
        if !asking {
            asking = true;
            let done = done_tx.clone();
            let host = format!("{name}:80");
            drop(thread::spawn(move || {
                let _ = host.to_socket_addrs();
                let _ = done.send(());
            }));
        }
        let left = wait.saturating_sub(elapsed);
        socket
            .set_read_timeout(Some(left.min(Duration::from_millis(200))))
            .map_err(|_| ())?;
        match socket.recv_from(&mut query) {
            Ok((read, peer)) if asks_for(&query[..read], name) => {
                query[2..4].copy_from_slice(&[0x81, 0x83]);
                return socket
                    .send_to(&query[..read], peer)
                    .map(|_| ())
                    .map_err(|_| ());
            }
            Ok(_) => {}
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut => {}
            Err(_) => return Err(()),
        }
    }
}

fn asks_for(query: &[u8], name: &str) -> bool {
    let mut labels = Vec::new();
    let mut at = 12;
    loop {
        let Some(&len) = query.get(at) else {
            return false;
        };
        let len = usize::from(len);
        if len == 0 {
            break;
        }
        let Some(label) = query.get(at + 1..at + 1 + len) else {
            return false;
        };
        labels.push(String::from_utf8_lossy(label).to_ascii_lowercase());
        at += 1 + len;
    }
    query.len() >= 12 && labels.join(".") == name
}

fn lookups_not_sent(nameserver: IpAddr, port: u16) -> io::Error {
    io::Error::other(format!(
        "the system doesn't send lookups of .noos names to {nameserver} port {port}, which \
         {RESOLVER} says"
    ))
}

pub const THIS: &str = "this Mac";

pub(crate) const SETUP_LEFT: &str =
    "this Mac is left partly set up; run `noos dns remove` to undo it";

const REMOVE_LEFT: &str = "this Mac is left partly set up; run `noos dns remove` again to finish";

pub fn is_set_up() -> bool {
    state_path().exists() || Path::new(DNS_SETUP_PLIST).exists() || Path::new(WATCH_PLIST).exists()
}

pub fn setup(runtime: &Runtime, address: &DnsAddress, home: &Path) -> io::Result<()> {
    let home = absolute_path(home)?;
    crate::dns_setup_shared::setup_with_home(
        runtime,
        address,
        DNS_SETUP_FIRST_PORT_FILE,
        SETUP_LEFT,
        &home,
    )
}

pub use crate::dns_setup_shared::remove;

pub(crate) fn apply_work(
    nameserver: IpAddr,
    port: u16,
    home: Option<&Path>,
) -> Result<(), Failure> {
    let wait = lookup_wait().at(false)?;
    let lock = lock().at(false)?;
    let kept = State::read().at(false)?;
    if !kept.as_ref().is_some_and(|state| state.owns_anchor)
        && let Err(err) = refuse_their_anchor()
    {
        if kept.is_none() {
            remove_lock(lock);
        }
        return Err(err).at(false);
    }

    let mut state = if let Some(state) = kept {
        state
    } else {
        let state = State::now().at(false)?;
        state.write().at(true)?;
        state
    };

    if let Some(home) = home {
        state.home = Some(home.to_string_lossy().into_owned());
        state.write().at(true)?;
    }

    let (setup_port, held) = pick_ports(setup_port_count()).at(true)?;
    state.port = Some(setup_port);
    state.write().at(true)?;

    fail_point("resolver").at(true)?;
    write_resolver(nameserver, port).at(true)?;
    loopback(&mut state, false).at(true)?;
    fail_point("job").at(true)?;
    install_helper().at(true)?;
    install_job().at(true)?;
    install_watch_job().at(true)?;
    fail_point("check").at(true)?;
    if !lo0_skipped().at(true)? {
        check_redirect(held, setup_port).at(true)?;
    }
    write_port_file(setup_port).at(true)?;
    flush();
    until_lookups_sent(nameserver, port, wait).at(true)?;
    until_resolver(|resolver| {
        resolver.is_some_and(|resolver| {
            resolver.get("nameserver[0]").map(String::as_str) == Some(&nameserver.to_string())
                && resolver.get("port").map(String::as_str) == Some(&port.to_string())
        })
    })
    .map_err(|()| lookups_not_sent(nameserver, port))
    .at(true)?;
    drop(lock);
    until_job_ran().at(true)
}

pub fn boot() {
    let result = (|| {
        if !state_path().exists() {
            return Ok(());
        }
        let _lock = lock()?;
        match State::read()? {
            Some(mut state) => loopback(&mut state, true),
            None => Ok(()),
        }
    })();
    exit_if_boot_failed(result);
}

pub fn undo() {
    report(&undo_work(), REMOVE_LEFT);
}

fn undo_work() -> Result<(), Failure> {
    if !state_path().exists()
        && !Path::new(DNS_SETUP_PLIST).exists()
        && !Path::new(WATCH_PLIST).exists()
        && !job_loaded()
        && !daemon_loaded(WATCH_JOB)
    {
        return Ok(());
    }
    let lock = lock().at(false)?;
    let state = State::read().at(false)?;
    bootout_watch_job().at(true)?;
    remove_file(Path::new(WATCH_PLIST)).at(true)?;
    bootout_job().at(true)?;
    remove_file(Path::new(DNS_SETUP_PLIST)).at(true)?;
    remove_file(Path::new(DNS_SETUP_FIRST_PORT_FILE)).at(true)?;
    remove_file(Path::new(DNS_SETUP_PORT_FILE)).at(true)?;
    remove_file(Path::new(HELPER)).at(true)?;
    fail_point("resolver").at(true)?;
    let put_back = backup_path().exists();
    restore_resolver().at(true)?;
    fail_point("addresses").at(true)?;
    let had = state
        .as_ref()
        .map_or_default(|state| state.had_addresses.clone());
    remove_addresses(&had).at(true)?;
    restore_firewall(state.as_ref()).at(true)?;
    flush();
    until_resolver(|resolver| resolver.is_none() || put_back)
        .map_err(|()| io::Error::other("the system still sends lookups of .noos names to noos"))
        .at(true)?;
    remove_file(&backup_path()).at(true)?;
    remove_file(&state_path()).at(true)?;
    remove_file(&lock_path()).at(true)?;
    drop(lock);
    let _ = std::fs::remove_dir(STATE_DIR);
    Ok(())
}

fn remove_lock(lock: std::fs::File) {
    let _ = remove_file(&lock_path());
    drop(lock);
    let _ = std::fs::remove_dir(STATE_DIR);
}

fn loopback(state: &mut State, at_boot: bool) -> io::Result<()> {
    fail_point("addresses")?;
    let added = if lo0_skipped()? {
        state.added.clone()
    } else {
        BTreeSet::new()
    };
    remove_addresses_keeping(&state.had_addresses, &added)?;
    fail_point("firewall")?;
    load_rules(state, at_boot)
}

#[derive(Debug, Default)]
struct State {
    had_addresses: BTreeSet<Ipv4Addr>,
    added: BTreeSet<Ipv4Addr>,
    home: Option<String>,
    boot: String,
    token: Option<String>,
    loaded_main: Option<String>,
    main_boot: String,
    port: Option<u16>,
    owns_anchor: bool,
}

impl State {
    fn now() -> io::Result<State> {
        let had_addresses = lo0_addresses()?
            .into_iter()
            .filter(|address| in_setup_range(*address))
            .collect();
        make_state_dir()?;
        match std::fs::copy(RESOLVER, backup_path()) {
            Ok(_) => (),
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(io::Error::other(format!("{RESOLVER}: {err}"))),
        }
        Ok(State {
            had_addresses,
            ..State::default()
        })
    }

    fn owns_main(&self, boot: &str) -> bool {
        self.loaded_main.is_some() && !boot.is_empty() && self.main_boot == boot
    }

    fn loaded_main_in(&mut self, boot: &str, main: String) {
        self.loaded_main = Some(main);
        boot.clone_into(&mut self.main_boot);
    }

    fn forget_main_of_another_boot(&mut self, boot: &str) -> bool {
        if self.loaded_main.is_none() || self.owns_main(boot) {
            return false;
        }
        self.loaded_main = None;
        self.main_boot = String::new();
        true
    }

    fn empties_main(&self, boot: &str, main: &str) -> bool {
        self.owns_main(boot) && self.loaded_main.as_deref() == Some(main)
    }

    fn read() -> io::Result<Option<State>> {
        read_state(&state_path(), State::from_text)
    }

    fn write(&self) -> io::Result<()> {
        make_state_dir()?;
        write_with_mode(&state_path(), &self.to_text(), 0o600)
    }

    fn to_text(&self) -> String {
        use std::fmt::Write as _;
        let mut text = String::new();
        for address in &self.had_addresses {
            let _ = writeln!(text, "address {address}");
        }
        for address in &self.added {
            let _ = writeln!(text, "added {address}");
        }
        if let Some(home) = &self.home {
            let _ = writeln!(text, "home {}", home.replace('\n', "\\n"));
        }
        let _ = writeln!(text, "boot {}", self.boot);
        if let Some(token) = &self.token {
            let _ = writeln!(text, "token {token}");
        }
        if let Some(port) = self.port {
            let _ = writeln!(text, "port {port}");
        }
        if self.owns_anchor {
            text.push_str("anchor owned\n");
        }
        if let Some(main) = &self.loaded_main {
            let _ = writeln!(text, "loaded-main {}", main.replace('\n', "\\n"));
            let _ = writeln!(text, "main-boot {}", self.main_boot);
        }
        text
    }
}

impl StateLines for State {
    fn take(&mut self, key: &str, value: &str) {
        match key {
            "address" => {
                if let Ok(address) = value.parse() {
                    self.had_addresses.insert(address);
                }
            }
            "added" => {
                if let Ok(address) = value.parse() {
                    self.added.insert(address);
                }
            }
            "home" => self.home = Some(value.replace("\\n", "\n")),
            "boot" => value.clone_into(&mut self.boot),
            "token" => self.token = Some(value.to_owned()),
            "port" => self.port = value.parse().ok(),
            "loaded-main" => self.loaded_main = Some(value.replace("\\n", "\n")),
            "main-boot" => value.clone_into(&mut self.main_boot),
            "anchor" => self.owns_anchor = value == "owned",
            _ => (),
        }
    }
}

fn lock() -> io::Result<std::fs::File> {
    lock_at(&lock_path(), make_state_dir)
}

fn make_state_dir() -> io::Result<()> {
    std::fs::create_dir_all(STATE_DIR)?;
    std::fs::set_permissions(STATE_DIR, std::fs::Permissions::from_mode(0o755))
}

fn lock_path() -> PathBuf {
    Path::new(STATE_DIR).join("dns-setup.lock")
}

fn state_path() -> PathBuf {
    Path::new(STATE_DIR).join("dns-setup.state")
}

fn backup_path() -> PathBuf {
    Path::new(STATE_DIR).join("resolver-noos")
}

fn remove_addresses(had: &BTreeSet<Ipv4Addr>) -> io::Result<()> {
    remove_addresses_keeping(had, &BTreeSet::new())
}

fn remove_addresses_keeping(
    had: &BTreeSet<Ipv4Addr>,
    added: &BTreeSet<Ipv4Addr>,
) -> io::Result<()> {
    for address in lo0_addresses()?
        .into_iter()
        .filter(|address| in_setup_range(*address))
    {
        if !had.contains(&address) && !added.contains(&address) {
            checked(IFCONFIG, &["lo0", "-alias", &address.to_string()])?;
        }
    }
    Ok(())
}

fn setup_addresses() -> impl DoubleEndedIterator<Item = Ipv4Addr> {
    (u32::from(DNS_SETUP_FIRST_ADDRESS)..=u32::from(DNS_SETUP_LAST_ADDRESS)).map(Ipv4Addr::from)
}

fn setup_port_count() -> u16 {
    u16::try_from(setup_addresses().count()).expect("254 setup addresses")
}

fn in_setup_range(address: Ipv4Addr) -> bool {
    (DNS_SETUP_FIRST_ADDRESS..=DNS_SETUP_LAST_ADDRESS).contains(&address)
}

fn lo0_addresses() -> io::Result<BTreeSet<Ipv4Addr>> {
    let shown = checked(IFCONFIG, &["lo0"])?;
    Ok(shown
        .lines()
        .filter_map(|line| line.trim().strip_prefix("inet "))
        .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .collect())
}

fn lo0_skipped() -> io::Result<bool> {
    Ok(pf_skips_lo0(&pf_show(&[
        "-s",
        "Interfaces",
        "-i",
        "lo0",
        "-v",
    ])?))
}

pub fn watch(runtime: &Runtime) -> ! {
    loop {
        if let Err(err) = watch_once(runtime) {
            eprintln!("noos: noos dns setup --watch: {err}");
        }
        thread::sleep(WATCH_INTERVAL);
    }
}

fn watch_once(runtime: &Runtime) -> io::Result<()> {
    let _lock = lock()?;
    let Some(mut state) = State::read()? else {
        return Ok(());
    };
    let skipped = lo0_skipped()?;
    let on_lo0 = lo0_addresses()?;
    let served = served_addresses(runtime, &state);
    let changes = lo0_changes(skipped, &on_lo0, &served, &state.added);
    let before = state.added.clone();
    let applied = apply_lo0_changes(&mut state, changes);
    let written = if state.added == before {
        Ok(())
    } else {
        state.write()
    };
    applied.and(written)
}

fn served_addresses(runtime: &Runtime, state: &State) -> BTreeSet<Ipv4Addr> {
    let Some(home) = state.home.as_deref() else {
        return BTreeSet::new();
    };
    let config = Config::new(PathBuf::from(home));
    let dns = runtime.block_on(async {
        let mut client = Client::connect(&config).await?;
        client.dns().await
    });
    match dns {
        Ok(dns) if dns.on => dns
            .services
            .into_iter()
            .map(|service| service.address)
            .collect(),
        _ => BTreeSet::new(),
    }
}

fn apply_lo0_changes(state: &mut State, changes: noos_node::Lo0Changes) -> io::Result<()> {
    for address in changes.remove {
        checked(IFCONFIG, &["lo0", "-alias", &address.to_string()])?;
        state.added.remove(&address);
    }
    for address in changes.add {
        checked(IFCONFIG, &["lo0", "alias", &address.to_string()])?;
        state.added.insert(address);
    }
    Ok(())
}

fn load_rules(state: &mut State, at_boot: bool) -> io::Result<()> {
    use std::fmt::Write as _;
    if state.forget_main_of_another_boot(&boot_id()) {
        state.write()?;
    }
    if !has_hooks()? {
        let deadline = Instant::now() + if at_boot { BOOT_LIMIT } else { Duration::ZERO };
        while at_boot && !has_hooks()? && Instant::now() < deadline {
            thread::sleep(Duration::from_secs(1));
        }
        if !has_hooks()? {
            if !main_rules()?.is_empty() {
                return Err(io::Error::other(format!(
                    "the firewall's main ruleset has no {} and {}, which the rules for the ports \
                     need; load {PF_CONF} with `sudo pfctl -f {PF_CONF}` and run `noos dns setup` \
                     again",
                    ANCHOR_HOOKS[0], ANCHOR_HOOKS[1]
                )));
            }
            let conf = std::fs::read_to_string(PF_CONF)
                .map_err(|err| io::Error::other(format!("{PF_CONF}: {err}")))?;
            pf_load(None, &conf)?;
            state.loaded_main_in(&boot_id(), main_rules()?.join("\n"));
            state.write()?;
            if !has_hooks()? {
                return Err(io::Error::other(format!(
                    "{PF_CONF} has no {} and {}, which the rules for the ports need",
                    ANCHOR_HOOKS[0], ANCHOR_HOOKS[1]
                )));
            }
        }
    }

    let setup_port = state.port.unwrap_or(DNS_SETUP_FIRST_PORT);
    let mut rules =
        format!("nat pass on lo0 inet proto tcp from {SETUP_NET} to {SETUP_NET} -> 127.0.0.1\n");
    for address in setup_addresses() {
        let to_port = if fails("redirect") {
            Some(9)
        } else {
            dns_setup_port(setup_port, address)
        }
        .ok_or_else(|| {
            io::Error::other(format!(
                "{address} has no port from {setup_port}, which {} holds",
                state_path().display()
            ))
        })?;
        let _ = writeln!(
            rules,
            "rdr pass on lo0 inet proto tcp from any to {address} -> 127.0.0.1 port {to_port}"
        );
    }
    if !state.owns_anchor {
        refuse_their_anchor()?;
        state.owns_anchor = true;
        state.write()?;
    }
    pf_load(Some(ANCHOR), &rules)?;
    hold_pf_on(state)
}

fn hold_pf_on(state: &mut State) -> io::Result<()> {
    let enabled = checked_stderr(PFCTL, &["-E"])?;
    let token = enabled.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == "Token").then(|| value.trim().to_owned())
    });
    let boot = boot_id();
    let old = state
        .token
        .take()
        .filter(|old| state.boot == boot && token.as_ref() != Some(old));
    state.token = token;
    state.boot = boot;
    state.write()?;
    match old {
        Some(old) => release(&old),
        None => Ok(()),
    }
}

fn release(token: &str) -> io::Result<()> {
    let Err(err) = checked(PFCTL, &["-X", token]) else {
        return Ok(());
    };
    let references = checked(PFCTL, &["-s", "References"])?;
    if references.split_whitespace().any(|word| word == token) {
        Err(err)
    } else {
        Ok(())
    }
}

fn restore_firewall(state: Option<&State>) -> io::Result<()> {
    let Some(state) = state else {
        return Ok(());
    };
    if state.owns_anchor && !anchor_rules()?.is_empty() {
        checked(PFCTL, &["-a", ANCHOR, "-F", "nat"])?;
    }
    let boot = boot_id();
    if state.owns_main(&boot) && state.empties_main(&boot, &main_rules()?.join("\n")) {
        pf_load(None, "")?;
    }
    if let Some(token) = &state.token
        && state.boot == boot_id()
    {
        release(token)?;
    }
    Ok(())
}

fn has_hooks() -> io::Result<bool> {
    let nat = pf_rules(None, "nat")?;
    Ok(ANCHOR_HOOKS
        .iter()
        .all(|hook| nat.iter().any(|rule| rule.trim().starts_with(hook))))
}

fn main_rules() -> io::Result<Vec<String>> {
    let mut rules = pf_rules(None, "nat")?;
    rules.extend(pf_rules(None, "rules")?);
    Ok(rules)
}

fn anchor_rules() -> io::Result<Vec<String>> {
    let anchors = pf_show(&["-s", "Anchors", "-v"])?;
    if !anchors.lines().any(|line| line.trim() == ANCHOR) {
        return Ok(Vec::new());
    }
    let mut rules = pf_rules(Some(ANCHOR), "nat")?;
    rules.extend(pf_rules(Some(ANCHOR), "rules")?);
    Ok(rules)
}

fn refuse_their_anchor() -> io::Result<()> {
    if anchor_rules()?.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "the pf anchor {ANCHOR} has rules noos dns setup didn't load, which it won't replace"
        )))
    }
}

fn pf_load(anchor: Option<&str>, rules: &str) -> io::Result<()> {
    let mut args = Vec::new();
    if let Some(anchor) = anchor {
        args.extend(["-a", anchor]);
    }
    args.extend(["-f", "-"]);
    feed(PFCTL, &args, rules)
}

fn pf_rules(anchor: Option<&str>, kind: &str) -> io::Result<Vec<String>> {
    let mut args = Vec::new();
    if let Some(anchor) = anchor {
        args.extend(["-a", anchor]);
    }
    args.extend(["-s", kind]);
    Ok(pf_show(&args)?
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect())
}

fn pf_show(args: &[&str]) -> io::Result<String> {
    fail_point("pf-show")?;
    checked(PFCTL, args)
}

fn boot_id() -> String {
    if let Some(boot) = std::env::var(ENV_TEST_DNS_SETUP_BOOT)
        .ok()
        .filter(|boot| !boot.is_empty())
    {
        return boot;
    }
    checked(SYSCTL, &["-n", "kern.bootsessionuuid"])
        .map_or_else(|_| String::new(), |shown| shown.trim().to_owned())
}

const NONCE_LEN: usize = 16;

fn check_redirect(reserved: tokio::net::TcpSocket, first: u16) -> io::Result<()> {
    let address = Ipv4Addr::LOCALHOST;
    let port = dns_setup_port(first, DNS_SETUP_LAST_ADDRESS).ok_or_else(|| {
        io::Error::other(format!("{DNS_SETUP_LAST_ADDRESS} has no port from {first}"))
    })?;
    let listener = TcpListener::bind(SocketAddr::from((address, port)))?;
    listener.set_nonblocking(true)?;
    let nonce = nonce();
    let target = SocketAddr::from((DNS_SETUP_LAST_ADDRESS, 9));
    let deadline = Instant::now() + SETTLE_LIMIT;
    let mut last = None;
    while Instant::now() < deadline {
        match TcpStream::connect_timeout(&target, Duration::from_secs(1)) {
            Ok(mut stream) => {
                if let Err(err) = io::Write::write_all(&mut stream, &nonce) {
                    last = Some(err.to_string());
                    continue;
                }
                let taken = deadline.min(Instant::now() + Duration::from_secs(1));
                while Instant::now() < taken {
                    match listener.accept() {
                        Ok((accepted, _)) => {
                            if sent_first(&accepted, &nonce, deadline) {
                                close_from_the_client(stream, &accepted);
                                drop(accepted);
                                drop(reserved);
                                return Ok(());
                            }
                        }
                        Err(_) => thread::sleep(Duration::from_millis(20)),
                    }
                }
                last = Some("something else took it".to_owned());
            }
            Err(err) => last = Some(err.to_string()),
        }
        thread::sleep(Duration::from_millis(200));
    }
    Err(io::Error::other(format!(
        "a connection to {target} doesn't reach {address}:{port} ({})",
        last.unwrap_or_default()
    )))
}

fn nonce() -> [u8; NONCE_LEN] {
    use std::hash::{BuildHasher as _, RandomState};
    let mut nonce = [0; NONCE_LEN];
    for chunk in nonce.chunks_mut(8) {
        let random = RandomState::new().hash_one(Instant::now()).to_le_bytes();
        chunk.copy_from_slice(&random[..chunk.len()]);
    }
    nonce
}

fn sent_first(accepted: &TcpStream, nonce: &[u8; NONCE_LEN], deadline: Instant) -> bool {
    let until = deadline.min(Instant::now() + Duration::from_secs(1));
    if accepted.set_nonblocking(false).is_err() {
        return false;
    }
    let mut got = [0; NONCE_LEN];
    let mut len = 0;
    let mut reader = accepted;
    while len < NONCE_LEN {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || reader.set_read_timeout(Some(left)).is_err() {
            return false;
        }
        match io::Read::read(&mut reader, &mut got[len..]) {
            Ok(0) | Err(_) => return false,
            Ok(read) => len += read,
        }
    }
    &got == nonce
}

fn write_port_file(port: u16) -> io::Result<()> {
    make_state_dir()?;
    write_with_mode(
        Path::new(DNS_SETUP_FIRST_PORT_FILE),
        &format!("{port}\n"),
        0o644,
    )?;
    remove_file(Path::new(DNS_SETUP_PORT_FILE))
}

fn close_from_the_client(client: TcpStream, accepted: &TcpStream) {
    drop(client);
    let until = Instant::now() + Duration::from_secs(1);
    let mut reader = accepted;
    let mut rest = [0; 64];
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || reader.set_read_timeout(Some(left)).is_err() {
            return;
        }
        match io::Read::read(&mut reader, &mut rest) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

fn write_resolver(nameserver: IpAddr, port: u16) -> io::Result<()> {
    write_resolver_at(Path::new(RESOLVER), nameserver, port)
}

fn write_resolver_at(path: &Path, nameserver: IpAddr, port: u16) -> io::Result<()> {
    let dir = path.parent().expect("a path with a parent");
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::write(path, format!("nameserver {nameserver}\nport {port}\n"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
}

fn restore_resolver() -> io::Result<()> {
    if backup_path().exists() {
        std::fs::copy(backup_path(), RESOLVER).map(|_| ())
    } else {
        remove_file(Path::new(RESOLVER))
    }
}

fn flush() {
    let _ = checked(DSCACHEUTIL, &["-flushcache"]);
    let _ = checked(KILLALL, &["-HUP", "mDNSResponder"]);
}

fn until_resolver(shown: impl Fn(Option<&BTreeMap<String, String>>) -> bool) -> Result<(), ()> {
    let deadline = Instant::now() + SETTLE_LIMIT;
    loop {
        if shown(noos_resolver().as_ref()) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn noos_resolver() -> Option<BTreeMap<String, String>> {
    noos_resolver_in(&checked(SCUTIL, &["--dns"]).ok()?)
}

#[must_use]
pub fn noos_resolver_in(shown: &str) -> Option<BTreeMap<String, String>> {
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

fn install_helper() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let dir = Path::new(HELPER).parent().expect("a path with a parent");
    std::fs::create_dir_all(dir)?;
    install_as_root(&exe, HELPER)
}

fn install_job() -> io::Result<()> {
    install_daemon(DNS_SETUP_JOB, DNS_SETUP_PLIST, "--boot", false)
}

fn install_watch_job() -> io::Result<()> {
    install_daemon(WATCH_JOB, WATCH_PLIST, "--watch", true)
}

fn install_daemon(label: &str, plist: &str, action: &str, keep_alive: bool) -> io::Result<()> {
    let path = Path::new(plist);
    std::fs::create_dir_all(path.parent().expect("a path with a parent"))?;
    std::fs::write(path, daemon_plist_text(label, action, keep_alive))?;
    std::os::unix::fs::chown(path, Some(0), Some(0))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))?;
    bootout_daemon(label)?;
    let path = path.to_string_lossy();
    if checked(LAUNCHCTL, &["bootstrap", "system", &path]).is_ok() {
        return Ok(());
    }
    checked(LAUNCHCTL, &["load", "-w", &path]).map(|_| ())
}

fn bootout_job() -> io::Result<()> {
    bootout_daemon(DNS_SETUP_JOB)
}

fn bootout_watch_job() -> io::Result<()> {
    bootout_daemon(WATCH_JOB)
}

fn bootout_daemon(label: &str) -> io::Result<()> {
    if !daemon_loaded(label) {
        return Ok(());
    }
    let result = checked(LAUNCHCTL, &["bootout", &format!("system/{label}")]);
    if daemon_loaded(label) {
        result.map(|_| ())?;
        return Err(io::Error::other(format!(
            "launchd still has the job {label}"
        )));
    }
    Ok(())
}

fn until_job_ran() -> io::Result<()> {
    let deadline = Instant::now() + BOOT_LIMIT + SETTLE_LIMIT;
    loop {
        let shown = checked(LAUNCHCTL, &["print", &format!("system/{DNS_SETUP_JOB}")])?;
        if job_ran(&shown) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(format!(
                "the job {DNS_SETUP_JOB} didn't end its run"
            )));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[must_use]
pub fn job_ran(shown: &str) -> bool {
    let field = |name: &str| {
        shown
            .lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix(" = "))
            .map(str::trim)
    };
    field("state") == Some("not running")
        && field("runs").and_then(|runs| runs.parse::<u32>().ok()) >= Some(1)
}

fn job_loaded() -> bool {
    daemon_loaded(DNS_SETUP_JOB)
}

fn daemon_loaded(label: &str) -> bool {
    checked(LAUNCHCTL, &["print", &format!("system/{label}")]).is_ok()
}

fn daemon_plist_text(label: &str, action: &str, keep_alive: bool) -> String {
    let keep_alive = if keep_alive {
        "\t<key>KeepAlive</key>\n\t<true/>\n"
    } else {
        ""
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{HELPER}</string>
		<string>dns</string>
		<string>setup</string>
		<string>{action}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
{keep_alive}</dict>
</plist>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::State;
    use crate::dns_setup_shared::StateLines;

    const MAIN: &str = "nat-anchor \"com.apple/*\" all\nrdr-anchor \"com.apple/*\" all";

    fn loaded_before() -> State {
        let mut state = State::default();
        state.loaded_main_in("before", MAIN.to_owned());
        State::from_text(&state.to_text())
    }

    #[test]
    fn the_removal_empties_the_main_rules_the_setup_loaded_in_the_same_boot() {
        assert!(loaded_before().empties_main("before", MAIN));
    }

    #[test]
    fn the_removal_keeps_main_rules_that_changed_since_the_setup_loaded_them() {
        assert!(!loaded_before().empties_main("before", "anchor \"theirs\" all"));
    }

    #[test]
    fn the_removal_after_a_restart_keeps_the_same_main_rules_macos_loaded() {
        assert!(!loaded_before().empties_main("after", MAIN));
    }

    #[test]
    fn a_setup_or_boot_job_after_a_restart_forgets_the_main_rules_of_the_boot_before() {
        let mut state = loaded_before();
        assert!(!state.forget_main_of_another_boot("before"), "same boot");
        assert!(state.forget_main_of_another_boot("after"));
        let state = State::from_text(&state.to_text());
        assert!(!state.empties_main("after", MAIN));
        assert!(!state.empties_main("before", MAIN));
    }

    #[test]
    fn a_boot_that_cannot_be_told_owns_no_main_rules() {
        let mut state = State::default();
        state.loaded_main_in("", MAIN.to_owned());
        assert!(!state.empties_main("", MAIN));
    }

    #[test]
    fn a_setup_without_loaded_main_rules_empties_none() {
        assert!(!State::default().empties_main("before", ""));
    }
}
