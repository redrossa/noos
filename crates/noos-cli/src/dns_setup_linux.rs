use std::{
    io,
    net::IpAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tokio::runtime::Runtime;

use noos_node::{
    DNS_INTERFACE, DNS_INTERFACE_NET, DNS_INTERFACE_NET_PREFIX, DNS_INTERFACE_NET6,
    DNS_INTERFACE_NET6_PREFIX, DNS_SETUP_LINUX_INTERFACE_FILE, DNS_SETUP_LINUX_PORT_FILE,
    DNS_SETUP_UNIT, DNS_SETUP_UNIT_FILE, DnsAddress,
};

use crate::dns_setup_shared::{
    Failure, SETTLE_LIMIT, StateLines, Step, checked, exit_if_boot_failed, fail_point,
    install_as_root, lock_at, read_state, remove_file, report, write_with_mode,
};

pub const ENV_TEST_DNS_SETUP_SYSTEM: &str = "NOOS_TEST_DNS_SETUP_SYSTEM";

const LINK: &str = DNS_INTERFACE;
const OLD_LINK: &str = "noos-dns";
const MTU: &str = "65535";
const RESOLVER_ADDRESS: &str = "127.77.255.255/32";
const INTERFACE_FILE: &str = DNS_SETUP_LINUX_INTERFACE_FILE;
const RULE_GUARD: &str = "0";
const RULE_PAST_GUARD: &str = "1";
const RULES_BEFORE_MAIN: [&str; 3] = ["32763", "32764", "32765"];

const STATE_DIR: &str = "/var/lib/noos";
const STATE_FILE: &str = "/var/lib/noos/dns-setup.state";
const PORT_FILE: &str = DNS_SETUP_LINUX_PORT_FILE;
const LOCK_FILE: &str = "/var/lib/noos/dns-setup.lock";

const HELPER: &str = "/usr/local/libexec/noos-dns";

const UNIT: &str = DNS_SETUP_UNIT;
const UNIT_FILE: &str = DNS_SETUP_UNIT_FILE;
const UNIT_WANTS: &str = "/etc/systemd/system/multi-user.target.wants/noos-dns.service";

const SYSTEMCTL: &str = "/usr/bin/systemctl";
const NFT: &str = "/usr/sbin/nft";
const RESOLVECTL: &str = "/usr/bin/resolvectl";

fn ip() -> &'static str {
    ["/usr/sbin/ip", "/usr/bin/ip", "/sbin/ip", "/bin/ip"]
        .into_iter()
        .find(|path| Path::new(path).exists())
        .unwrap_or("/usr/sbin/ip")
}

pub const THIS: &str = "this device";

pub(crate) const SETUP_LEFT: &str =
    "this device is left partly set up; run `noos dns remove` to undo it";

const REMOVE_LEFT: &str =
    "this device is left partly set up; run `noos dns remove` again to finish";

pub fn is_set_up() -> bool {
    Path::new(STATE_FILE).exists() || Path::new(UNIT_FILE).exists()
}

pub fn setup(runtime: &Runtime, address: &DnsAddress) -> io::Result<()> {
    crate::dns_setup_shared::setup_inner(runtime, address, INTERFACE_FILE, SETUP_LEFT, None)
}

pub use crate::dns_setup_shared::remove;

pub fn check_system() -> io::Result<()> {
    let (resolved, nft) = what_the_system_has()?;
    if !resolved {
        return Err(io::Error::other("noos dns setup needs systemd-resolved"));
    }
    if !nft {
        return Err(io::Error::other("noos dns setup needs nftables"));
    }
    Ok(())
}

fn what_the_system_has() -> io::Result<(bool, bool)> {
    let standing_in = std::env::var(ENV_TEST_DNS_SETUP_SYSTEM)
        .ok()
        .filter(|value| !value.is_empty());
    let Some(value) = standing_in else {
        return Ok((resolved_running(), nft_installed()));
    };
    parse_system(&value).map_or_else(
        || {
            Err(io::Error::other(format!(
                "{ENV_TEST_DNS_SETUP_SYSTEM} is '{value}'; it takes systemd-resolved, nftables, \
                 both separated by a comma, or none"
            )))
        },
        Ok,
    )
}

fn parse_system(value: &str) -> Option<(bool, bool)> {
    if value == "none" {
        return Some((false, false));
    }
    let (mut resolved, mut nft) = (false, false);
    for part in value.split(',') {
        match part {
            "systemd-resolved" if !resolved => resolved = true,
            "nftables" if !nft => nft = true,
            _ => return None,
        }
    }
    Some((resolved, nft))
}

fn quiet_status(program: &str, args: &[&str]) -> io::Result<std::process::ExitStatus> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
}

fn resolved_running() -> bool {
    quiet_status(
        "systemctl",
        &["is-active", "--quiet", "systemd-resolved.service"],
    )
    .is_ok_and(|status| status.success())
}

fn nft_installed() -> bool {
    ["nft", "/usr/sbin/nft", "/sbin/nft"]
        .iter()
        .any(|nft| quiet_status(nft, &["--version"]).is_ok_and(|status| status.success()))
}

pub(crate) fn apply_work(nameserver: IpAddr, port: u16) -> Result<(), Failure> {
    let had_state_dir = Path::new(STATE_DIR).exists();
    let lock = lock().at(false)?;
    let kept = State::read().at(false)?;
    if kept.is_none() {
        let theirs = if table_exists().at(false)? {
            Some(
                "the nftables table ip noos has rules noos dns setup didn't load, which it won't \
                 replace",
            )
        } else if link_exists_named(OLD_LINK).at(false)? {
            Some(
                "the network link noos-dns is there, which noos dns setup didn't make and won't \
                 replace",
            )
        } else if link_exists().at(false)? {
            Some(
                "the network link noos0 is there, which noos dns setup didn't make and won't \
                 replace",
            )
        } else {
            None
        };
        if let Some(theirs) = theirs {
            remove_lock(lock, !had_state_dir);
            return Err(io::Error::other(theirs)).at(false);
        }
    }

    let owner = setup_owner().at(false)?;
    let ipv6 = ipv6_enabled();
    let mut state = if let Some(state) = kept {
        state
    } else {
        let state = State {
            made_state_dir: !had_state_dir,
            ..State::default()
        };
        state.write().at(true)?;
        state
    };

    fail_point("resolver").at(true)?;
    let server = server_text(nameserver, port);
    state.server = Some(server.clone());
    state.owner = Some(owner);
    state.ipv6 = Some(ipv6);
    state.port = None;
    state.write().at(true)?;
    set_up_interface(&server, owner, ipv6).at(true)?;
    write_interface_file(ipv6).at(true)?;
    let _carrier = hold_interface().at(true)?;
    until_resolved_routes(&server).at(true)?;

    fail_point("firewall").at(true)?;
    if table_exists().at(true)? {
        checked(NFT, &["delete", "table", "ip", "noos"]).at(true)?;
    }
    if link_exists_named(OLD_LINK).at(true)? {
        checked(ip(), &["link", "delete", OLD_LINK]).at(true)?;
    }

    fail_point("unit").at(true)?;
    install_helper(&mut state).at(true)?;
    write_unit(&mut state).at(true)?;
    checked(SYSTEMCTL, &["daemon-reload"]).at(true)?;
    checked(SYSTEMCTL, &["enable", UNIT]).at(true)?;
    wait_for_interface_attachment();

    remove_file(Path::new(PORT_FILE)).at(true)?;
    drop(lock);
    Ok(())
}

pub fn boot() {
    let result = (|| {
        if !Path::new(STATE_FILE).exists() {
            return Ok(());
        }
        let _lock = lock()?;
        let state = State::read()?.unwrap_or_default();
        let server = state
            .server
            .ok_or_else(|| io::Error::other(format!("{STATE_FILE} has no DNS server")))?;
        let owner = match state.owner {
            Some(owner) => owner,
            None => setup_owner().unwrap_or(0),
        };
        let ipv6 = state.ipv6.unwrap_or_else(ipv6_enabled);
        if table_exists()? {
            checked(NFT, &["delete", "table", "ip", "noos"])?;
        }
        if link_exists_named(OLD_LINK)? {
            checked(ip(), &["link", "delete", OLD_LINK])?;
        }
        set_up_interface(&server, owner, ipv6)?;
        write_interface_file(ipv6)?;
        let _carrier = hold_interface()?;
        until_resolved_routes(&server)?;
        wait_for_interface_attachment();
        remove_file(Path::new(PORT_FILE))
    })();
    exit_if_boot_failed(result);
}

pub fn undo() {
    report(&undo_work(), REMOVE_LEFT);
}

fn undo_work() -> Result<(), Failure> {
    if !is_set_up() {
        return Ok(());
    }
    let lock = lock().at(false)?;
    let state = State::read().at(false)?;
    let _ = checked(SYSTEMCTL, &["disable", "--now", UNIT]);
    if Path::new(UNIT_WANTS).exists() {
        remove_file(Path::new(UNIT_WANTS)).at(true)?;
    }
    remove_file(Path::new(UNIT_FILE)).at(true)?;
    checked(SYSTEMCTL, &["daemon-reload"]).at(true)?;
    remove_file(Path::new(HELPER)).at(true)?;
    if table_exists().at(true)? {
        checked(NFT, &["delete", "table", "ip", "noos"]).at(true)?;
    }
    if link_exists().at(true)? {
        checked(ip(), &["link", "delete", LINK]).at(true)?;
    }
    remove_rules(
        "-4",
        &format!("{DNS_INTERFACE_NET}/{DNS_INTERFACE_NET_PREFIX}"),
    );
    remove_rules(
        "-6",
        &format!("{DNS_INTERFACE_NET6}/{DNS_INTERFACE_NET6_PREFIX}"),
    );
    if link_exists_named(OLD_LINK).at(true)? {
        checked(ip(), &["link", "delete", OLD_LINK]).at(true)?;
    }
    until_resolved_stops_routing().at(true)?;
    remove_file(Path::new(INTERFACE_FILE)).at(true)?;
    remove_file(Path::new(PORT_FILE)).at(true)?;
    remove_file(Path::new(STATE_FILE)).at(true)?;
    remove_file(Path::new(LOCK_FILE)).at(true)?;
    drop(lock);
    if state.as_ref().is_some_and(|state| state.made_state_dir) {
        let _ = std::fs::remove_dir(STATE_DIR);
    }
    if state.as_ref().is_some_and(|state| state.made_helper_dir) {
        let _ = std::fs::remove_dir(helper_dir());
    }
    if state.as_ref().is_some_and(|state| state.made_unit_dir) {
        let _ = std::fs::remove_dir(unit_dir());
    }
    Ok(())
}

#[derive(Debug, Default)]
struct State {
    port: Option<u16>,
    server: Option<String>,
    owner: Option<u32>,
    ipv6: Option<bool>,
    made_state_dir: bool,
    made_helper_dir: bool,
    made_unit_dir: bool,
}

impl State {
    fn read() -> io::Result<Option<State>> {
        read_state(Path::new(STATE_FILE), State::from_text)
    }

    fn write(&self) -> io::Result<()> {
        make_state_dir()?;
        write_with_mode(Path::new(STATE_FILE), &self.to_text(), 0o600)
    }

    fn to_text(&self) -> String {
        use std::fmt::Write as _;
        let mut text = String::new();
        if let Some(port) = self.port {
            let _ = writeln!(text, "port {port}");
        }
        if let Some(server) = &self.server {
            let _ = writeln!(text, "server {server}");
        }
        if let Some(owner) = self.owner {
            let _ = writeln!(text, "owner {owner}");
        }
        if let Some(ipv6) = self.ipv6 {
            let _ = writeln!(text, "ipv6 {}", u8::from(ipv6));
        }
        for (made, name) in [
            (self.made_state_dir, "state-dir"),
            (self.made_helper_dir, "helper-dir"),
            (self.made_unit_dir, "unit-dir"),
        ] {
            if made {
                let _ = writeln!(text, "made {name}");
            }
        }
        text
    }
}

impl StateLines for State {
    fn take(&mut self, key: &str, value: &str) {
        match key {
            "port" => self.port = value.parse().ok(),
            "server" => self.server = Some(value.to_owned()).filter(|value| !value.is_empty()),
            "owner" => self.owner = value.parse().ok(),
            "ipv6" => self.ipv6 = Some(value == "1"),
            "made" => match value {
                "state-dir" => self.made_state_dir = true,
                "helper-dir" => self.made_helper_dir = true,
                "unit-dir" => self.made_unit_dir = true,
                _ => (),
            },
            _ => (),
        }
    }
}

fn lock() -> io::Result<std::fs::File> {
    lock_at(Path::new(LOCK_FILE), make_state_dir)
}

fn remove_lock(lock: std::fs::File, made_dir: bool) {
    let _ = remove_file(Path::new(LOCK_FILE));
    drop(lock);
    if made_dir {
        let _ = std::fs::remove_dir(STATE_DIR);
    }
}

fn make_state_dir() -> io::Result<()> {
    match std::fs::create_dir(STATE_DIR) {
        Ok(()) => std::fs::set_permissions(STATE_DIR, std::fs::Permissions::from_mode(0o755)),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir_all(STATE_DIR)?;
            std::fs::set_permissions(STATE_DIR, std::fs::Permissions::from_mode(0o755))
        }
        Err(err) => Err(err),
    }
}

fn helper_dir() -> PathBuf {
    Path::new(HELPER)
        .parent()
        .expect("a path with a parent")
        .to_path_buf()
}

fn unit_dir() -> PathBuf {
    Path::new(UNIT_FILE)
        .parent()
        .expect("a path with a parent")
        .to_path_buf()
}

fn server_text(nameserver: IpAddr, port: u16) -> String {
    match nameserver {
        IpAddr::V6(nameserver) => format!("[{nameserver}]:{port}"),
        IpAddr::V4(nameserver) => format!("{nameserver}:{port}"),
    }
}

fn link_exists_named(name: &str) -> io::Result<bool> {
    quiet_status(ip(), &["link", "show", "dev", name])
        .map(|status| status.success())
        .map_err(|err| io::Error::other(format!("{}: {err}", ip())))
}

fn link_exists() -> io::Result<bool> {
    link_exists_named(LINK)
}

fn setup_owner() -> io::Result<u32> {
    let value = std::env::var("SUDO_UID")
        .or_else(|_| std::env::var("UID"))
        .map_err(|_| io::Error::other("SUDO_UID is not set"))?;
    value
        .parse()
        .map_err(|_| io::Error::other(format!("SUDO_UID is '{value}', not a user ID")))
}

fn ipv6_enabled() -> bool {
    if !Path::new("/proc/sys/net/ipv6").exists() {
        return false;
    }
    ["all", "default"].into_iter().all(|name| {
        std::fs::read_to_string(format!("/proc/sys/net/ipv6/conf/{name}/disable_ipv6"))
            .is_ok_and(|value| value.trim() != "1")
    })
}

fn interface_attached() -> bool {
    let this = std::process::id();
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return false;
    };
    processes.filter_map(Result::ok).any(|process| {
        let Ok(pid) = process.file_name().to_string_lossy().parse::<u32>() else {
            return false;
        };
        if pid == this {
            return false;
        }
        let Ok(descriptors) = std::fs::read_dir(process.path().join("fd")) else {
            return false;
        };
        descriptors.filter_map(Result::ok).any(|descriptor| {
            std::fs::read_to_string(process.path().join("fdinfo").join(descriptor.file_name()))
                .is_ok_and(|info| {
                    info.lines().any(|line| {
                        line.strip_prefix("iff:")
                            .is_some_and(|name| name.trim() == LINK)
                    })
                })
        })
    })
}

fn wait_for_interface_attachment() {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !interface_attached() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
}

fn hold_interface() -> io::Result<Option<tun_rs::SyncDevice>> {
    if interface_attached() {
        return Ok(None);
    }
    match tun_rs::DeviceBuilder::new().name(LINK).build_sync() {
        Ok(device) => {
            device.set_nonblocking(true)?;
            Ok(Some(device))
        }
        Err(_) if interface_attached() => Ok(None),
        Err(error) => Err(error),
    }
}

fn set_up_interface(server: &str, owner: u32, ipv6: bool) -> io::Result<()> {
    if !link_exists()? {
        let owner = owner.to_string();
        checked(
            ip(),
            &["tuntap", "add", "dev", LINK, "mode", "tun", "user", &owner],
        )?;
    }
    let disable = format!("/proc/sys/net/ipv6/conf/{LINK}/disable_ipv6");
    if Path::new(&disable).exists() {
        std::fs::write(&disable, if ipv6 { "0" } else { "1" })
            .map_err(|err| io::Error::other(format!("{disable}: {err}")))?;
    }
    checked(ip(), &["link", "set", LINK, "mtu", MTU, "up"])?;
    checked(
        ip(),
        &[
            "address",
            "replace",
            RESOLVER_ADDRESS,
            "dev",
            LINK,
            "scope",
            "site",
        ],
    )?;
    let source = DNS_INTERFACE_NET.to_string();
    checked(
        ip(),
        &[
            "address",
            "replace",
            &format!("{source}/32"),
            "dev",
            LINK,
            "scope",
            "host",
        ],
    )?;
    let net = format!("{DNS_INTERFACE_NET}/{DNS_INTERFACE_NET_PREFIX}");
    checked(
        ip(),
        &["route", "replace", &net, "dev", LINK, "src", &source],
    )?;
    if ipv6 {
        let source6 = DNS_INTERFACE_NET6.to_string();
        checked(
            ip(),
            &[
                "-6",
                "address",
                "replace",
                &format!("{source6}/128"),
                "dev",
                LINK,
                "nodad",
                "preferred_lft",
                "0",
            ],
        )?;
        let net6 = format!("{DNS_INTERFACE_NET6}/{DNS_INTERFACE_NET6_PREFIX}");
        checked(
            ip(),
            &[
                "-6", "route", "replace", &net6, "dev", LINK, "src", &source6,
            ],
        )?;
    }
    set_rules("-4", &net, &DNS_INTERFACE_NET_PREFIX.to_string())?;
    let net6 = format!("{DNS_INTERFACE_NET6}/{DNS_INTERFACE_NET6_PREFIX}");
    if ipv6 {
        set_rules("-6", &net6, &DNS_INTERFACE_NET6_PREFIX.to_string())?;
    } else {
        remove_rules("-6", &net6);
    }
    for args in [
        ["dns", LINK, server],
        ["domain", LINK, "~noos"],
        ["default-route", LINK, "false"],
        ["llmnr", LINK, "no"],
        ["mdns", LINK, "no"],
        ["dnssec", LINK, "no"],
        ["dnsovertls", LINK, "no"],
    ] {
        checked(RESOLVECTL, &args)?;
    }
    Ok(())
}

fn shown_rule(line: &str) -> Option<(&str, &str)> {
    let (pref, rest) = line.split_once(':')?;
    let rest = rest.trim();
    Some((pref.trim(), rest.strip_prefix("from all ").unwrap_or(rest)))
}

fn is_noos_rule(pref: &str, rest: &str, net: &str) -> bool {
    (pref == RULE_GUARD || pref == RULE_PAST_GUARD || RULES_BEFORE_MAIN.contains(&pref))
        && rest.starts_with(&format!("to {net} "))
}

fn noos_rules(shown: &str, net: &str) -> Vec<String> {
    shown
        .lines()
        .filter_map(shown_rule)
        .filter(|(pref, rest)| is_noos_rule(pref, rest, net))
        .map(|(pref, rest)| format!("pref {pref} {rest}"))
        .collect()
}

fn guard_rules(net: &str, prefix: &str, shown: &str) -> Vec<String> {
    let mut tables = vec!["main".to_owned()];
    for (pref, rest) in shown.lines().filter_map(shown_rule) {
        if is_noos_rule(pref, rest, net) {
            continue;
        }
        let table = rest
            .split_whitespace()
            .skip_while(|word| *word != "lookup")
            .nth(1);
        if let Some(table) = table
            && table != "local"
            && !tables.iter().any(|known| known == table)
        {
            tables.push(table.to_owned());
        }
    }
    let mut rules = vec![format!(
        "pref {RULE_GUARD} to {net} iif lo goto {RULE_PAST_GUARD}"
    )];
    rules.extend(tables.iter().map(|table| {
        format!("pref {RULE_GUARD} to {net} lookup {table} suppress_prefixlength {prefix}")
    }));
    rules.push(format!("pref {RULE_GUARD} to {net} unreachable"));
    rules.push(format!("pref {RULE_PAST_GUARD} to {net} nop"));
    rules
}

fn set_rules(family: &str, net: &str, prefix: &str) -> io::Result<()> {
    let shown = checked(ip(), &[family, "rule", "show"])?;
    let wanted = guard_rules(net, prefix, &shown);
    if noos_rules(&shown, net) == wanted {
        return Ok(());
    }
    remove_rules(family, net);
    let (past_guard, guard) = wanted.split_last().expect("the guard has rules");
    for rule in std::iter::once(past_guard).chain(guard) {
        let mut args = vec![family, "rule", "add"];
        args.extend(rule.split_whitespace());
        checked(ip(), &args)?;
    }
    Ok(())
}

fn remove_rules(family: &str, net: &str) {
    let Ok(shown) = checked(ip(), &[family, "rule", "show"]) else {
        return;
    };
    for rule in noos_rules(&shown, net) {
        let mut args = vec![family, "rule", "delete"];
        args.extend(rule.split_whitespace());
        let _ = quiet_status(ip(), &args);
    }
}

fn write_interface_file(ipv6: bool) -> io::Result<()> {
    make_state_dir()?;
    let route6 = if ipv6 {
        format!("route {DNS_INTERFACE_NET6}/{DNS_INTERFACE_NET6_PREFIX}\n")
    } else {
        String::new()
    };
    let text =
        format!("interface {LINK}\nroute {DNS_INTERFACE_NET}/{DNS_INTERFACE_NET_PREFIX}\n{route6}");
    write_with_mode(Path::new(INTERFACE_FILE), &text, 0o644)
}

fn until_resolved_routes(server: &str) -> io::Result<()> {
    until_resolved(
        &["status", LINK],
        |shown| link_routes(shown, server),
        format!("the system doesn't send lookups of .noos names to the node at {server}"),
    )
}

fn link_routes(shown: &str, server: &str) -> bool {
    let field = |name: &str| {
        shown.lines().find_map(|line| {
            line.trim()
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix(':'))
                .map(|value| value.split_whitespace().collect::<Vec<_>>())
        })
    };
    field("Current Scopes").is_some_and(|scopes| scopes.contains(&"DNS"))
        && field("DNS Servers").is_some_and(|servers| servers.contains(&server))
        && field("DNS Domain").is_some_and(|domains| domains.contains(&"~noos"))
}

fn until_resolved_stops_routing() -> io::Result<()> {
    until_resolved(
        &["domain"],
        |domains| !domains.split_whitespace().any(|domain| domain == "~noos"),
        "the system still sends lookups of .noos names to noos".to_owned(),
    )
}

fn until_resolved(args: &[&str], shown: impl Fn(&str) -> bool, then: String) -> io::Result<()> {
    let deadline = Instant::now() + SETTLE_LIMIT;
    loop {
        let text = checked(RESOLVECTL, args).unwrap_or_default();
        if shown(&text) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(then));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn table_exists() -> io::Result<bool> {
    quiet_status(NFT, &["list", "table", "ip", "noos"])
        .map(|status| status.success())
        .map_err(|err| io::Error::other(format!("{NFT}: {err}")))
}

fn install_helper(state: &mut State) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    if made_dir(&helper_dir())? {
        state.made_helper_dir = true;
        state.write()?;
    }
    install_as_root(&exe, HELPER)
}

fn made_dir(dir: &Path) -> io::Result<bool> {
    if dir.exists() {
        return Ok(false);
    }
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))?;
    Ok(true)
}

fn write_unit(state: &mut State) -> io::Result<()> {
    if made_dir(&unit_dir())? {
        state.made_unit_dir = true;
        state.write()?;
    }
    std::fs::write(UNIT_FILE, unit_text())?;
    std::os::unix::fs::chown(UNIT_FILE, Some(0), Some(0))?;
    std::fs::set_permissions(UNIT_FILE, std::fs::Permissions::from_mode(0o644))
}

fn unit_text() -> String {
    format!(
        "[Unit]
Description=Reach the noos network's services by name at any port
After=network.target systemd-resolved.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart={HELPER} dns setup --boot

[Install]
WantedBy=multi-user.target
"
    )
}

#[cfg(test)]
mod tests {
    use super::{State, guard_rules, link_routes, noos_rules, parse_system};
    use crate::dns_setup_shared::StateLines;

    #[test]
    fn the_system_variable_takes_the_two_in_any_order_and_none() {
        assert_eq!(parse_system("none"), Some((false, false)));
        assert_eq!(parse_system("systemd-resolved"), Some((true, false)));
        assert_eq!(parse_system("nftables"), Some((false, true)));
        assert_eq!(
            parse_system("systemd-resolved,nftables"),
            Some((true, true))
        );
        assert_eq!(
            parse_system("nftables,systemd-resolved"),
            Some((true, true))
        );
    }

    #[test]
    fn the_system_variable_refuses_what_is_not_them() {
        for value in [
            "",
            "systemd",
            "nftables,iptables",
            "nftables;systemd-resolved",
            "none,systemd-resolved",
            "systemd-resolved,systemd-resolved",
            "nftables,",
            ",nftables",
        ] {
            assert_eq!(parse_system(value), None, "{value:?}");
        }
    }

    #[test]
    fn the_state_keeps_the_port_and_the_folders_it_made() {
        let state = State {
            port: Some(40_023),
            server: Some("127.0.0.1:5353".to_owned()),
            owner: Some(1000),
            ipv6: Some(true),
            made_state_dir: false,
            made_helper_dir: true,
            made_unit_dir: false,
        };
        let read = State::from_text(&state.to_text());
        assert_eq!(read.port, state.port);
        assert_eq!(read.server, state.server);
        assert_eq!(read.owner, state.owner);
        assert_eq!(read.ipv6, state.ipv6);
        assert_eq!(read.made_state_dir, state.made_state_dir);
        assert_eq!(read.made_helper_dir, state.made_helper_dir);
        assert_eq!(read.made_unit_dir, state.made_unit_dir);
    }

    #[test]
    fn the_link_routes_only_with_a_dns_scope_the_server_and_the_domain() {
        let routing = "Link 7 (noos-dns)
    Current Scopes: DNS
         Protocols: -DefaultRoute -LLMNR -mDNS -DNSOverTLS DNSSEC=no/unsupported
       DNS Servers: 127.0.0.1:5353
        DNS Domain: ~noos
";
        assert!(link_routes(routing, "127.0.0.1:5353"));
        assert!(!link_routes(routing, "127.0.0.1:5354"));
        assert!(!link_routes(
            &routing.replace("Current Scopes: DNS", "Current Scopes: none"),
            "127.0.0.1:5353"
        ));
        assert!(!link_routes(
            &routing.replace("~noos", "~other"),
            "127.0.0.1:5353"
        ));
        assert!(!link_routes("", "127.0.0.1:5353"));
    }

    const SHOWN: &str = "0:\tfrom all lookup local\n\
        5210:\tfrom all fwmark 0x80000/0xff0000 lookup main\n\
        5230:\tfrom all fwmark 0x80000/0xff0000 lookup default\n\
        5250:\tfrom all fwmark 0x80000/0xff0000 unreachable\n\
        5270:\tfrom all lookup 52\n\
        32766:\tfrom all lookup main\n\
        32767:\tfrom all lookup default\n";

    #[test]
    fn the_guard_comes_first_and_looks_up_every_table_the_rules_use() {
        assert_eq!(
            guard_rules("100.77.0.0/24", "24", SHOWN),
            [
                "pref 0 to 100.77.0.0/24 iif lo goto 1",
                "pref 0 to 100.77.0.0/24 lookup main suppress_prefixlength 24",
                "pref 0 to 100.77.0.0/24 lookup default suppress_prefixlength 24",
                "pref 0 to 100.77.0.0/24 lookup 52 suppress_prefixlength 24",
                "pref 0 to 100.77.0.0/24 unreachable",
                "pref 1 to 100.77.0.0/24 nop",
            ]
        );
        assert_eq!(
            guard_rules(
                "fd6e:6f6f:7300:77::/64",
                "64",
                "0:\tfrom all lookup local\n"
            ),
            [
                "pref 0 to fd6e:6f6f:7300:77::/64 iif lo goto 1",
                "pref 0 to fd6e:6f6f:7300:77::/64 lookup main suppress_prefixlength 64",
                "pref 0 to fd6e:6f6f:7300:77::/64 unreachable",
                "pref 1 to fd6e:6f6f:7300:77::/64 nop",
            ],
            "main is looked up even when no rule names it"
        );
    }

    #[test]
    fn the_guard_does_not_look_up_its_own_tables_twice() {
        let shown = format!(
            "0:\tfrom all lookup local\n\
             0:\tfrom all to 100.77.0.0/24 iif lo goto 1\n\
             0:\tfrom all to 100.77.0.0/24 lookup main suppress_prefixlength 24\n\
             0:\tfrom all to 100.77.0.0/24 lookup 52 suppress_prefixlength 24\n\
             0:\tfrom all to 100.77.0.0/24 unreachable\n\
             0:\tfrom all lookup main suppress_prefixlength 0\n\
             0:\tfrom all not fwmark 0xca6c lookup 51820\n\
             1:\tfrom all to 100.77.0.0/24 nop\n{}",
            &SHOWN[SHOWN.find("5210").expect("a rule")..]
        );
        assert_eq!(
            guard_rules("100.77.0.0/24", "24", &shown),
            [
                "pref 0 to 100.77.0.0/24 iif lo goto 1",
                "pref 0 to 100.77.0.0/24 lookup main suppress_prefixlength 24",
                "pref 0 to 100.77.0.0/24 lookup 51820 suppress_prefixlength 24",
                "pref 0 to 100.77.0.0/24 lookup default suppress_prefixlength 24",
                "pref 0 to 100.77.0.0/24 lookup 52 suppress_prefixlength 24",
                "pref 0 to 100.77.0.0/24 unreachable",
                "pref 1 to 100.77.0.0/24 nop",
            ]
        );
        assert_eq!(
            noos_rules(&shown, "100.77.0.0/24"),
            [
                "pref 0 to 100.77.0.0/24 iif lo goto 1",
                "pref 0 to 100.77.0.0/24 lookup main suppress_prefixlength 24",
                "pref 0 to 100.77.0.0/24 lookup 52 suppress_prefixlength 24",
                "pref 0 to 100.77.0.0/24 unreachable",
                "pref 1 to 100.77.0.0/24 nop",
            ]
        );
    }

    #[test]
    fn rules_of_noos_are_told_apart_by_their_range_and_priority() {
        let shown = "0:\tfrom all lookup local\n\
            0:\tfrom all to 100.77.0.0/24 unreachable\n\
            0:\tfrom all to 100.77.1.0/24 unreachable\n\
            5:\tfrom all to 100.77.0.0/24 lookup 7\n\
            1:\tfrom all to 100.77.0.0/24 nop\n\
            32763:\tfrom all to 100.77.0.0/24 iif lo lookup main\n";
        assert_eq!(
            noos_rules(shown, "100.77.0.0/24"),
            [
                "pref 0 to 100.77.0.0/24 unreachable",
                "pref 1 to 100.77.0.0/24 nop",
                "pref 32763 to 100.77.0.0/24 iif lo lookup main",
            ],
            "the guard's rules and those an earlier noos put before main"
        );
        assert_eq!(noos_rules("", "100.77.0.0/24"), Vec::<String>::new());
    }
}
