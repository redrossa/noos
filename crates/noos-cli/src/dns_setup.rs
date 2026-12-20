use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write as _},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tokio::runtime::Runtime;

use noos_node::{
    DNS_SETUP_FIRST_ADDRESS, DNS_SETUP_FIRST_PORT, DNS_SETUP_JOB, DNS_SETUP_LAST_ADDRESS,
    DNS_SETUP_PLIST, DNS_SETUP_PORT_FILE, DnsAddress,
};

use crate::dns_setup_shared::{
    ENV_TEST_DNS_SETUP_BOOT, Failure, SETTLE_LIMIT, Step, checked, fail_point, failed, fails,
    pick_port, remove_file, report, run, sudo,
};

const RESOLVER: &str = "/etc/resolver/noos";

const HELPER: &str = "/Library/PrivilegedHelperTools/com.github.redrossa.noos.loopback";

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

const SETUP_LEFT: &str = "this Mac is left partly set up; run `noos dns remove` to undo it";

const REMOVE_LEFT: &str = "this Mac is left partly set up; run `noos dns remove` again to finish";

pub fn is_set_up() -> bool {
    state_path().exists() || Path::new(DNS_SETUP_PLIST).exists()
}

pub fn setup(runtime: &Runtime, address: &DnsAddress) -> io::Result<()> {
    let at = address
        .socket_addrs()
        .into_iter()
        .next()
        .expect("a DnsAddress stands for an address");
    let nameserver = at.ip().to_string();
    let port = at.port().to_string();
    run(
        runtime,
        sudo(&["dns", "setup", "--apply", &nameserver, &port])?,
        "setup",
    )?;
    match std::fs::read_to_string(DNS_SETUP_PORT_FILE) {
        Ok(text) if text.trim().parse::<u16>().is_ok() => Ok(()),
        Ok(text) => Err(io::Error::other(format!(
            "{DNS_SETUP_PORT_FILE} has no port: {:?}; {SETUP_LEFT}",
            text.trim()
        ))),
        Err(err) => Err(io::Error::other(format!(
            "{DNS_SETUP_PORT_FILE}: {err}; {SETUP_LEFT}"
        ))),
    }
}

pub fn remove(runtime: &Runtime) -> io::Result<()> {
    run(runtime, sudo(&["dns", "remove", "--apply"])?, "remove")
}

pub fn apply(nameserver: Option<&str>, port: Option<u16>) {
    report(&apply_work(nameserver, port), SETUP_LEFT);
}

fn apply_work(nameserver: Option<&str>, port: Option<u16>) -> Result<(), Failure> {
    let (Some(nameserver), Some(port)) = (nameserver, port) else {
        return Err(io::Error::other(
            "noos dns setup --apply takes a nameserver and a port",
        ))
        .at(false);
    };
    let nameserver: IpAddr = nameserver
        .parse()
        .map_err(|_| io::Error::other(format!("{nameserver} is not a numeric address")))
        .at(false)?;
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

    let (setup_port, held) = pick_port().at(true)?;
    state.port = Some(setup_port);
    state.write().at(true)?;

    fail_point("resolver").at(true)?;
    write_resolver(nameserver, port).at(true)?;
    loopback(&mut state, false).at(true)?;
    fail_point("job").at(true)?;
    install_helper().at(true)?;
    install_job().at(true)?;
    fail_point("check").at(true)?;
    check_redirect(held, setup_port).at(true)?;
    write_port_file(setup_port).at(true)?;
    flush();
    until_resolver(|resolver| {
        resolver.is_some_and(|resolver| {
            resolver.get("nameserver[0]").map(String::as_str) == Some(&nameserver.to_string())
                && resolver.get("port").map(String::as_str) == Some(&port.to_string())
        })
    })
    .map_err(|()| {
        io::Error::other(format!(
            "the system doesn't send lookups of .noos names to {nameserver} port {port}, which \
             {RESOLVER} says"
        ))
    })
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
    if let Err(err) = result {
        eprintln!("noos: noos dns setup --boot: {err}");
        std::process::exit(1);
    }
}

pub fn undo() {
    report(&undo_work(), REMOVE_LEFT);
}

fn undo_work() -> Result<(), Failure> {
    if !state_path().exists() && !Path::new(DNS_SETUP_PLIST).exists() && !job_loaded() {
        return Ok(());
    }
    let lock = lock().at(false)?;
    let state = State::read().at(false)?;
    bootout_job().at(true)?;
    remove_file(Path::new(DNS_SETUP_PLIST)).at(true)?;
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
    add_addresses()?;
    fail_point("firewall")?;
    load_rules(state, at_boot)
}

#[derive(Debug, Default)]
struct State {
    had_addresses: BTreeSet<Ipv4Addr>,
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
        let text = match std::fs::read_to_string(state_path()) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        Ok(Some(State::from_text(&text)))
    }

    fn from_text(text: &str) -> State {
        let mut state = State::default();
        for line in text.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "address" => {
                    if let Ok(address) = value.parse() {
                        state.had_addresses.insert(address);
                    }
                }
                "boot" => value.clone_into(&mut state.boot),
                "token" => state.token = Some(value.to_owned()),
                "port" => state.port = value.parse().ok(),
                "loaded-main" => state.loaded_main = Some(value.replace("\\n", "\n")),
                "main-boot" => value.clone_into(&mut state.main_boot),
                "anchor" => state.owns_anchor = value == "owned",
                _ => (),
            }
        }
        state
    }

    fn write(&self) -> io::Result<()> {
        let text = self.to_text();
        make_state_dir()?;
        let temp = state_path().with_extension("tmp");
        std::fs::write(&temp, text)?;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&temp, state_path())
    }

    fn to_text(&self) -> String {
        use std::fmt::Write as _;
        let mut text = String::new();
        for address in &self.had_addresses {
            let _ = writeln!(text, "address {address}");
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

fn lock() -> io::Result<std::fs::File> {
    use std::os::unix::fs::MetadataExt;
    loop {
        make_state_dir()?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path())?;
        file.lock()?;
        let held = file.metadata()?;
        match std::fs::metadata(lock_path()) {
            Ok(there) if there.dev() == held.dev() && there.ino() == held.ino() => {
                return Ok(file);
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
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

fn add_addresses() -> io::Result<()> {
    let have = lo0_addresses()?;
    for address in setup_addresses() {
        if !have.contains(&address) {
            checked(IFCONFIG, &["lo0", "alias", &address.to_string()])?;
        }
    }
    Ok(())
}

fn remove_addresses(had: &BTreeSet<Ipv4Addr>) -> io::Result<()> {
    for address in lo0_addresses()?
        .into_iter()
        .filter(|address| in_setup_range(*address))
    {
        if !had.contains(&address) {
            checked(IFCONFIG, &["lo0", "-alias", &address.to_string()])?;
        }
    }
    Ok(())
}

fn setup_addresses() -> impl DoubleEndedIterator<Item = Ipv4Addr> {
    (u32::from(DNS_SETUP_FIRST_ADDRESS)..=u32::from(DNS_SETUP_LAST_ADDRESS)).map(Ipv4Addr::from)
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
    let to_port = if fails("redirect") { 9 } else { setup_port };
    let mut rules =
        format!("nat pass on lo0 inet proto tcp from {SETUP_NET} to {SETUP_NET} -> 127.0.0.1\n");
    for address in setup_addresses() {
        let _ = writeln!(
            rules,
            "rdr pass on lo0 inet proto tcp from any to {address} -> {address} port \
             {to_port}"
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
    let mut child = Command::new(PFCTL)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .expect("a piped stdin")
        .write_all(rules.as_bytes())?;
    let output = child.wait_with_output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(failed(PFCTL, &args, &output.stderr))
    }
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

fn check_redirect(reserved: tokio::net::TcpSocket, port: u16) -> io::Result<()> {
    let address = DNS_SETUP_LAST_ADDRESS;
    let listener = TcpListener::bind(SocketAddr::from((address, port)))?;
    listener.set_nonblocking(true)?;
    let nonce = nonce();
    let target = SocketAddr::from((address, 9));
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
    let path = Path::new(DNS_SETUP_PORT_FILE);
    make_state_dir()?;
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, format!("{port}\n"))?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o644))?;
    std::fs::rename(&temp, path)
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
    let dir = Path::new(RESOLVER).parent().expect("a path with a parent");
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::write(RESOLVER, format!("nameserver {nameserver}\nport {port}\n"))?;
    std::fs::set_permissions(RESOLVER, std::fs::Permissions::from_mode(0o644))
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
    let shown = checked(SCUTIL, &["--dns"]).ok()?;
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
    let temp = Path::new(HELPER).with_extension("new");
    std::fs::copy(&exe, &temp)?;
    std::os::unix::fs::chown(&temp, Some(0), Some(0))?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&temp, HELPER)
}

fn install_job() -> io::Result<()> {
    let plist = Path::new(DNS_SETUP_PLIST);
    std::fs::create_dir_all(plist.parent().expect("a path with a parent"))?;
    std::fs::write(plist, plist_text())?;
    std::os::unix::fs::chown(plist, Some(0), Some(0))?;
    std::fs::set_permissions(plist, std::fs::Permissions::from_mode(0o644))?;
    bootout_job()?;
    let path = plist.to_string_lossy();
    if checked(LAUNCHCTL, &["bootstrap", "system", &path]).is_ok() {
        return Ok(());
    }
    checked(LAUNCHCTL, &["load", "-w", &path]).map(|_| ())
}

fn bootout_job() -> io::Result<()> {
    if !job_loaded() {
        return Ok(());
    }
    let result = checked(LAUNCHCTL, &["bootout", &format!("system/{DNS_SETUP_JOB}")]);
    if job_loaded() {
        result.map(|_| ())?;
        return Err(io::Error::other(format!(
            "launchd still has the job {DNS_SETUP_JOB}"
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

fn job_ran(shown: &str) -> bool {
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
    checked(LAUNCHCTL, &["print", &format!("system/{DNS_SETUP_JOB}")]).is_ok()
}

fn plist_text() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{DNS_SETUP_JOB}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{HELPER}</string>
		<string>dns</string>
		<string>setup</string>
		<string>--boot</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
</dict>
</plist>
"#
    )
}

fn checked_stderr(program: &str, args: &[&str]) -> io::Result<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stderr).into_owned())
    } else {
        Err(failed(program, args, &output.stderr))
    }
}

#[cfg(test)]
mod tests {
    use super::State;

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
