use std::{
    io::{self, Write as _},
    net::IpAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tokio::runtime::Runtime;

use noos_node::{DNS_SETUP_LINUX_PORT_FILE, DNS_SETUP_UNIT, DNS_SETUP_UNIT_FILE, DnsAddress};

use crate::dns_setup_shared::{
    Failure, SETTLE_LIMIT, Step, checked, fail_point, failed, pick_port, remove_file, report, run,
    sudo,
};

pub const ENV_TEST_DNS_SETUP_SYSTEM: &str = "NOOS_TEST_DNS_SETUP_SYSTEM";

const LINK: &str = "noos-dns";
const LINK_ADDRESS: &str = "127.77.255.255/32";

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

const SETUP_NET: &str = "127.77.0.0/16";

const SETUP_LEFT: &str = "this device is left partly set up; run `noos dns remove` to undo it";

const REMOVE_LEFT: &str =
    "this device is left partly set up; run `noos dns remove` again to finish";

pub fn is_set_up() -> bool {
    Path::new(STATE_FILE).exists() || Path::new(UNIT_FILE).exists()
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
    match std::fs::read_to_string(PORT_FILE) {
        Ok(text) if text.trim().parse::<u16>().is_ok() => Ok(()),
        Ok(text) => Err(io::Error::other(format!(
            "{PORT_FILE} has no port: {:?}; {SETUP_LEFT}",
            text.trim()
        ))),
        Err(err) => Err(io::Error::other(format!(
            "{PORT_FILE}: {err}; {SETUP_LEFT}"
        ))),
    }
}

pub fn remove(runtime: &Runtime) -> io::Result<()> {
    run(runtime, sudo(&["dns", "remove", "--apply"])?, "remove")
}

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

fn resolved_running() -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", "systemd-resolved.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn nft_installed() -> bool {
    ["nft", "/usr/sbin/nft", "/sbin/nft"].iter().any(|nft| {
        Command::new(nft)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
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
    let had_state_dir = Path::new(STATE_DIR).exists();
    let lock = lock().at(false)?;
    let kept = State::read().at(false)?;
    if kept.is_none() {
        let theirs = if table_exists().at(false)? {
            Some(
                "the nftables table ip noos has rules noos dns setup didn't load, which it won't \
                 replace",
            )
        } else if link_exists().at(false)? {
            Some(
                "the network link noos-dns is there, which noos dns setup didn't make and won't \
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
    state.write().at(true)?;
    set_up_link(&server).at(true)?;
    until_resolved_routes(&server).at(true)?;

    fail_point("firewall").at(true)?;
    let (setup_port, held) = pick_port().at(true)?;
    if table_exists().at(true)? {
        checked(NFT, &["delete", "table", "ip", "noos"]).at(true)?;
    }
    nft_load(&table_rules(setup_port)).at(true)?;
    state.port = Some(setup_port);
    state.write().at(true)?;

    fail_point("unit").at(true)?;
    install_helper(&mut state).at(true)?;
    write_unit(&mut state).at(true)?;
    checked(SYSTEMCTL, &["daemon-reload"]).at(true)?;
    checked(SYSTEMCTL, &["enable", UNIT]).at(true)?;

    write_port_file(setup_port).at(true)?;
    drop(held);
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
        let setup_port = state
            .port
            .ok_or_else(|| io::Error::other(format!("{STATE_FILE} has no port")))?;
        if table_exists()? {
            checked(NFT, &["delete", "table", "ip", "noos"])?;
        }
        nft_load(&table_rules(setup_port))?;
        let server = state
            .server
            .ok_or_else(|| io::Error::other(format!("{STATE_FILE} has no DNS server")))?;
        set_up_link(&server)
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
    until_resolved_stops_routing().at(true)?;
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
    made_state_dir: bool,
    made_helper_dir: bool,
    made_unit_dir: bool,
}

impl State {
    fn read() -> io::Result<Option<State>> {
        let text = match std::fs::read_to_string(STATE_FILE) {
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
                "port" => state.port = value.parse().ok(),
                "server" => state.server = Some(value.to_owned()).filter(|value| !value.is_empty()),
                "made" => match value {
                    "state-dir" => state.made_state_dir = true,
                    "helper-dir" => state.made_helper_dir = true,
                    "unit-dir" => state.made_unit_dir = true,
                    _ => (),
                },
                _ => (),
            }
        }
        state
    }

    fn write(&self) -> io::Result<()> {
        let text = self.to_text();
        make_state_dir()?;
        let temp = Path::new(STATE_FILE).with_extension("tmp");
        std::fs::write(&temp, text)?;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&temp, STATE_FILE)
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

fn lock() -> io::Result<std::fs::File> {
    use std::os::unix::fs::MetadataExt;
    loop {
        make_state_dir()?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(LOCK_FILE)?;
        file.lock()?;
        let held = file.metadata()?;
        match std::fs::metadata(LOCK_FILE) {
            Ok(there) if there.dev() == held.dev() && there.ino() == held.ino() => {
                return Ok(file);
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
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

fn link_exists() -> io::Result<bool> {
    match Command::new(ip())
        .args(["link", "show", "dev", LINK])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) => Ok(status.success()),
        Err(err) => Err(io::Error::other(format!("{}: {err}", ip()))),
    }
}

fn set_up_link(server: &str) -> io::Result<()> {
    if !link_exists()? {
        checked(ip(), &["link", "add", LINK, "type", "dummy"])?;
    }
    let ipv6 = format!("/proc/sys/net/ipv6/conf/{LINK}/disable_ipv6");
    if Path::new(&ipv6).exists() {
        std::fs::write(&ipv6, "1").map_err(|err| io::Error::other(format!("{ipv6}: {err}")))?;
    }
    checked(
        ip(),
        &[
            "address",
            "replace",
            LINK_ADDRESS,
            "dev",
            LINK,
            "scope",
            "site",
        ],
    )?;
    checked(ip(), &["link", "set", LINK, "up"])?;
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
    match Command::new(NFT)
        .args(["list", "table", "ip", "noos"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) => Ok(status.success()),
        Err(err) => Err(io::Error::other(format!("{NFT}: {err}"))),
    }
}

fn table_rules(port: u16) -> String {
    format!(
        "table ip noos {{\n\tchain output {{\n\t\ttype nat hook output priority -100;\n\t\tip \
         daddr {SETUP_NET} tcp dport != {port} dnat to :{port}\n\t}}\n}}\n"
    )
}

fn nft_load(rules: &str) -> io::Result<()> {
    let mut child = Command::new(NFT)
        .args(["-f", "-"])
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
        Err(failed(NFT, &["-f", "-"], &output.stderr))
    }
}

fn install_helper(state: &mut State) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let dir = helper_dir();
    if !dir.exists() {
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
        state.made_helper_dir = true;
        state.write()?;
    }
    let temp = Path::new(HELPER).with_extension("new");
    std::fs::copy(&exe, &temp)?;
    std::os::unix::fs::chown(&temp, Some(0), Some(0))?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&temp, HELPER)
}

fn write_unit(state: &mut State) -> io::Result<()> {
    let dir = unit_dir();
    if !dir.exists() {
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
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

fn write_port_file(port: u16) -> io::Result<()> {
    let path = Path::new(PORT_FILE);
    make_state_dir()?;
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, format!("{port}\n"))?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o644))?;
    std::fs::rename(&temp, path)
}

#[cfg(test)]
mod tests {
    use super::{State, link_routes, parse_system};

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
            made_state_dir: false,
            made_helper_dir: true,
            made_unit_dir: false,
        };
        let read = State::from_text(&state.to_text());
        assert_eq!(read.port, state.port);
        assert_eq!(read.server, state.server);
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
}
