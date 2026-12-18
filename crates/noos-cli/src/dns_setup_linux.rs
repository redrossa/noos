//! What `noos dns setup` and `noos dns remove` change on a Linux device, and how.
//!
//! # The problem
//!
//! `noos dns` serves the network's services on `127.77.0.x` addresses. A Linux device has them
//! all on its loopback already, but a program reaches a service at the port the service is
//! exposed at, and a lookup of a name ending in `.noos` goes wherever the system's resolver
//! sends it. Reaching a service by name, at any port, in any program, needs the device itself set
//! up: systemd-resolved sending the lookups of `.noos` names to where the node answers DNS
//! queries, the connections to any TCP port on a name's address reaching the node, now and at
//! every boot.
//!
//! # What the commands do
//!
//! `noos dns setup` first checks what the system has, before it starts a node or asks for
//! anything: systemd-resolved running, and `nft` installed, systemd-resolved first. Then it asks
//! for administrator rights with one `sudo`, the one first on `PATH`, so a refusal changes
//! nothing. `sudo` prompts on the terminal as it does; what it says on stderr, such as `Sorry, try
//! again.`, is left out, as is any output of the commands it runs. Under it runs this same
//! program as root, `noos dns setup --apply <NAMESERVER> <PORT>`, the machine work:
//!
//! 1. it keeps what it needs to undo the setup in `/var/lib/noos`: which folders it made, and
//!    the port it picks, the first from [`DNS_SETUP_FIRST_PORT`] that no program listens on, on
//!    any address, which it keeps bound itself, without listening, until the work is done;
//! 2. it writes `/etc/systemd/resolved.conf.d/noos.conf`, sending every lookup of a name ending
//!    in `.noos` to the numeric address the node answers DNS queries on, `127.0.0.1` for
//!    `localhost` and `[::1]` for `[::1]`, at its port, and restarts systemd-resolved, so the
//!    rule is kept across a restart of it and across a boot;
//! 3. it loads the nftables table `ip noos`, whose rule sends a connection to any TCP port on
//!    `127.77.0.0/16`, the range the `noos dns` addresses count in, to the same address at the
//!    port the setup picked, where the node listens for the name with that address while DNS is
//!    on, serving it as a connection to the name's own port;
//! 4. it copies itself to `/usr/local/libexec/noos-dns`, owned by root, and installs the systemd
//!    unit `noos-dns.service`, enabled, which runs that copy's `dns setup --boot` at every boot
//!    to load the table again.
//!
//! Then `noos dns setup` starts the node when none is running and turns DNS on. `noos dns remove`
//! does the same in reverse, and turns DNS off; on a device that isn't set up it does nothing at
//! all, not even asking for administrator rights.
//!
//! The machine work reports how it ended on its stdout, as one line the user's command reads:
//! that it's done, or the error of the step that failed, with what is left and what to run to
//! recover. A `sudo` that fails without such a line, by exiting non-zero or being killed, is a
//! refusal of administrator rights. The machinery is the Mac's and the Linux's alike, in the
//! `dns_setup_shared` module.
//!
//! # The firewall rule
//!
//! Service ports change at runtime while the rule is fixed at boot. So the rule sends a
//! connection to any TCP port on a `127.77.0.x` address to the same address at the port the
//! setup picked, where the node listens for the name with that address while DNS is on. Those
//! addresses are the `noos dns` range's, and a Linux device has them all on its loopback, so any
//! name in the range is reached at any port; and the port is one no program listened on, on any
//! address, when the setup ran, so a program listening on every address at a port, such as a
//! system service of root's that the node couldn't listen beside, gets none of them either.
//!
//! The rule goes in an nftables table of its own, `ip noos`, so every other table, Docker's
//! among them, stays as it was, and so do the kernel's settings `route_localnet` and
//! `ip_forward`: a Linux device has the whole `127.0.0.0/8` on its loopback, so the setup adds
//! no address and turns nothing on.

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

/// Stands in for what the system has, for tests only: a comma-separated list of
/// `systemd-resolved` and `nftables`, in any order, or `none` for neither. Empty, it behaves as
/// unset, and the system itself is checked. Only for tests, which can't take a system's
/// systemd-resolved or `nft` away otherwise.
pub const ENV_TEST_DNS_SETUP_SYSTEM: &str = "NOOS_TEST_DNS_SETUP_SYSTEM";

/// The folder the systemd-resolved settings the setup keeps are in, and the settings themselves:
/// every lookup of a name ending in `.noos` goes to the node's DNS address, in a file systemd
/// reads at every start, so the rule is kept across a restart of systemd-resolved and a boot.
const DROPIN_DIR: &str = "/etc/systemd/resolved.conf.d";
const DROPIN: &str = "/etc/systemd/resolved.conf.d/noos.conf";

/// The folder the state the setup keeps is in, for `noos dns remove` to undo it: the state
/// itself, the port the node reads, and the lock of the machine work.
const STATE_DIR: &str = "/var/lib/noos";
const STATE_FILE: &str = "/var/lib/noos/dns-setup.state";
const PORT_FILE: &str = DNS_SETUP_LINUX_PORT_FILE;
const LOCK_FILE: &str = "/var/lib/noos/dns-setup.lock";

/// The copy of this program the unit runs at every boot, owned by root.
const HELPER: &str = "/usr/local/libexec/noos-dns";

/// The systemd unit that loads the table at every boot, and its file.
const UNIT: &str = DNS_SETUP_UNIT;
const UNIT_FILE: &str = DNS_SETUP_UNIT_FILE;
/// The file `systemctl enable` makes for the unit, which the removal takes away with it.
const UNIT_WANTS: &str = "/etc/systemd/system/multi-user.target.wants/noos-dns.service";

/// The system's tools, at their own paths, so nothing on `PATH` stands in for them as root.
const SYSTEMCTL: &str = "/usr/bin/systemctl";
const NFT: &str = "/usr/sbin/nft";
const RESOLVECTL: &str = "/usr/bin/resolvectl";

/// The addresses the rule for the ports covers: the `noos dns` range's, `127.77.0.1` to
/// `127.77.255.254`, the whole `127.77` block, which a Linux device has on its loopback already.
const SETUP_NET: &str = "127.77.0.0/16";

/// What a failed setup leaves, and what to run.
const SETUP_LEFT: &str = "this device is left partly set up; run `noos dns remove` to undo it";

/// What a failed removal leaves, and what to run.
const REMOVE_LEFT: &str =
    "this device is left partly set up; run `noos dns remove` again to finish";

// --- What the user's commands run ----------------------------------------------------------------

/// Whether this device is set up, as far as a user can tell: the state the setup keeps, the unit,
/// or the systemd-resolved settings is there. The nftables table isn't checked: reading it needs
/// root, and the files are enough to tell.
pub fn is_set_up() -> bool {
    Path::new(STATE_FILE).exists() || Path::new(UNIT_FILE).exists() || Path::new(DROPIN).exists()
}

/// `noos dns setup`'s machine work, through one `sudo`, with `/etc/systemd/resolved.conf.d`
/// sending the lookups of `.noos` names to `address`, the address the node answers DNS queries
/// on: its first numeric address, as the node listens there first.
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
    // The node reads the port the rules send the connections to as this user, whatever umask
    // the machine work ran with: a port it can't read is one it never listens on.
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

/// `noos dns remove`'s machine work, through one `sudo`.
pub fn remove(runtime: &Runtime) -> io::Result<()> {
    run(runtime, sudo(&["dns", "remove", "--apply"])?, "remove")
}

// --- What the system has -------------------------------------------------------------------------

/// Whether `noos dns setup` can set the device up: systemd-resolved running, and `nft`
/// installed, checked in that order, as the issue lists them.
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

/// What the system has, as `(systemd-resolved, nftables)`: [`ENV_TEST_DNS_SETUP_SYSTEM`] when
/// it stands in for the system, and the system itself otherwise. An empty variable is as if it
/// were unset.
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

/// What a value of [`ENV_TEST_DNS_SETUP_SYSTEM`] takes: `systemd-resolved` and `nftables`, each
/// at most once, in any order, or `none` for neither.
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

/// Whether systemd-resolved is running, as `systemctl is-active` shows it.
fn resolved_running() -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", "systemd-resolved.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether `nft` is installed: `nft --version` runs, from `PATH` or from where a root's tool
/// usually is, as an ordinary user's `PATH` may not have it.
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

// --- The machine work, as root --------------------------------------------------------------------

/// `noos dns setup --apply <NAMESERVER> <PORT>`: set the device up, as the module says.
pub fn apply(nameserver: Option<&str>, port: Option<u16>) {
    report(apply_work(nameserver, port), SETUP_LEFT);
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
    // A table the setup doesn't own stays as it is: the setup doesn't start, and on a device
    // that wasn't set up, it leaves nothing, not even its lock file.
    if kept.is_none() && table_exists().at(false)? {
        remove_lock(lock);
        return Err(io::Error::other(
            "the nftables table ip noos has rules noos dns setup didn't load, which it won't \
             replace",
        ))
        .at(false);
    }

    // What undoes the setup is kept before anything changes, so `noos dns remove` can undo a
    // setup that fails halfway. A setup over a setup keeps what the first one kept.
    let mut state = match kept {
        Some(state) => state,
        None => {
            let state = State::default();
            state.write().at(true)?;
            state
        }
    };

    fail_point("resolver").at(true)?;
    write_dropin(nameserver, port, &mut state).at(true)?;
    restart_resolved().at(true)?;
    until_resolved_routes().at(true)?;

    // The port the rules send the connections to, held until the work is done, so nothing else
    // takes it before then.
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

    // Only now does the node listen there: until the work is done, nothing else could take the
    // port, and the rules already send the connections to it.
    write_port_file(setup_port).at(true)?;
    drop(held);
    drop(lock);
    Ok(())
}

/// `noos dns setup --boot`: the work the unit runs at every boot: the nftables table for the
/// ports, on a device that is set up. It says what failed on stderr, which systemd keeps, and
/// exits 1.
pub fn boot() {
    let result = (|| {
        // A device that isn't set up has nothing to do at boot, and gets no lock file either.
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
        nft_load(&table_rules(setup_port))
    })();
    if let Err(err) = result {
        eprintln!("noos: noos dns setup --boot: {err}");
        std::process::exit(1);
    }
}

/// `noos dns remove --apply`: undo everything `noos dns setup` did, and put back what was there
/// before it. The state the setup kept goes last, once everything else is undone, so a removal
/// that fails can be run again.
pub fn undo() {
    report(undo_work(), REMOVE_LEFT);
}

fn undo_work() -> Result<(), Failure> {
    if !is_set_up() {
        return Ok(());
    }
    let lock = lock().at(false)?;
    let state = State::read().at(false)?;
    // The unit goes first, so it doesn't run again while its work is undone.
    let _ = checked(SYSTEMCTL, &["disable", "--now", UNIT]);
    if Path::new(UNIT_WANTS).exists() {
        // A wants link systemd wouldn't take away goes with the unit file.
        remove_file(Path::new(UNIT_WANTS)).at(true)?;
    }
    remove_file(Path::new(UNIT_FILE)).at(true)?;
    checked(SYSTEMCTL, &["daemon-reload"]).at(true)?;
    remove_file(Path::new(HELPER)).at(true)?;
    if table_exists().at(true)? {
        checked(NFT, &["delete", "table", "ip", "noos"]).at(true)?;
    }
    remove_file(Path::new(DROPIN)).at(true)?;
    if state.as_ref().is_some_and(|state| state.made_dropin_dir) {
        let _ = std::fs::remove_dir(DROPIN_DIR);
    }
    restart_resolved().at(true)?;
    until_resolved_stops_routing().at(true)?;
    remove_file(Path::new(PORT_FILE)).at(true)?;
    // The state the setup kept goes last, once everything else is undone, so a removal that
    // fails can be run again.
    remove_file(Path::new(STATE_FILE)).at(true)?;
    // The lock file goes while it is held, so whoever waits on it opens the path again.
    remove_file(Path::new(LOCK_FILE)).at(true)?;
    drop(lock);
    // The folders go too once they're empty, as they are unless something else was put in them.
    let _ = std::fs::remove_dir(STATE_DIR);
    if state.as_ref().is_some_and(|state| state.made_helper_dir) {
        let _ = std::fs::remove_dir(helper_dir());
    }
    if state.as_ref().is_some_and(|state| state.made_unit_dir) {
        let _ = std::fs::remove_dir(unit_dir());
    }
    Ok(())
}

// --- What the setup keeps ------------------------------------------------------------------------

/// What `noos dns setup` keeps to undo itself, in [`STATE_FILE`].
#[derive(Debug, Default)]
struct State {
    /// The port the rules send every TCP port of the setup addresses to, which the setup picked.
    port: Option<u16>,
    /// The folders the setup made, which the removal takes away once they're empty: the
    /// systemd-resolved settings' folder is under one the removal must put back as it was, and
    /// the others go only when the setup made them.
    made_dropin_dir: bool,
    made_state_dir: bool,
    made_helper_dir: bool,
    made_unit_dir: bool,
}

impl State {
    /// The state the setup kept, or `None` when there is none.
    fn read() -> io::Result<Option<State>> {
        let text = match std::fs::read_to_string(STATE_FILE) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        Ok(Some(State::from_text(&text)))
    }

    /// The state kept as `text`, which [`State::to_text`] makes.
    fn from_text(text: &str) -> State {
        let mut state = State::default();
        for line in text.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "port" => state.port = value.parse().ok(),
                "made" => match value {
                    "dropin-dir" => state.made_dropin_dir = true,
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

    /// Keep this state, in a file that replaces the one before it at once.
    fn write(&self) -> io::Result<()> {
        let text = self.to_text();
        make_state_dir()?;
        let temp = Path::new(STATE_FILE).with_extension("tmp");
        std::fs::write(&temp, text)?;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&temp, STATE_FILE)
    }

    /// This state as the text it is kept as.
    fn to_text(&self) -> String {
        let mut text = String::new();
        if let Some(port) = self.port {
            text.push_str(&format!("port {port}\n"));
        }
        for (made, name) in [
            (self.made_dropin_dir, "dropin-dir"),
            (self.made_state_dir, "state-dir"),
            (self.made_helper_dir, "helper-dir"),
            (self.made_unit_dir, "unit-dir"),
        ] {
            if made {
                text.push_str(&format!("made {name}\n"));
            }
        }
        text
    }
}

/// Take the lock of the machine work, waiting for whoever holds it, and hold it until the file
/// this returns is dropped. The setup, the unit at boot and the removal each read the state,
/// change the device, and write the state again, so they take the lock one at a time, as on a
/// Mac.
///
/// The removal deletes the lock file while it holds it. One who waited on that file then holds a
/// file no one else can find, so it opens the one at the path again until the file it holds is
/// that one.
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

/// Take the lock file away while `lock` holds it, so whoever waits on it opens the path again.
fn remove_lock(lock: std::fs::File) {
    let _ = remove_file(Path::new(LOCK_FILE));
    drop(lock);
    let _ = std::fs::remove_dir(STATE_DIR);
}

/// Make [`STATE_DIR`], which every user may pass through and read, whatever umask the machine
/// work runs with: the node reads [`PORT_FILE`] in it as its own user. Only root writes in it,
/// and what the setup keeps to undo itself in it is root's alone to read.
fn make_state_dir() -> io::Result<()> {
    std::fs::create_dir_all(STATE_DIR)?;
    std::fs::set_permissions(STATE_DIR, std::fs::Permissions::from_mode(0o755))
}

/// The folder the copy of the program the unit runs is in.
fn helper_dir() -> PathBuf {
    Path::new(HELPER)
        .parent()
        .expect("a path with a parent")
        .to_path_buf()
}

/// The folder of [`UNIT_FILE`].
fn unit_dir() -> PathBuf {
    Path::new(UNIT_FILE)
        .parent()
        .expect("a path with a parent")
        .to_path_buf()
}

// --- systemd-resolved ------------------------------------------------------------------------------

/// Send every lookup of a name ending in `.noos` to `nameserver` at `port`, in
/// `/etc/systemd/resolved.conf.d/noos.conf`.
fn write_dropin(nameserver: IpAddr, port: u16, state: &mut State) -> io::Result<()> {
    let dir = Path::new(DROPIN_DIR);
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))?;
        state.made_dropin_dir = true;
        state.write()?;
    }
    let server = match nameserver {
        IpAddr::V6(nameserver) => format!("[{nameserver}]:{port}"),
        IpAddr::V4(nameserver) => format!("{nameserver}:{port}"),
    };
    std::fs::write(DROPIN, format!("[Resolve]\nDNS={server}\nDomains=~noos\n"))?;
    std::fs::set_permissions(DROPIN, std::fs::Permissions::from_mode(0o644))
}

/// Read the settings again, so the lookups go to the node now, and at every start from here.
///
/// A restart the system's start rate limit refuses — after many restarts in quick succession, as
/// when setups and removals run one after another — leaves systemd-resolved stopped and failed,
/// since the restart's stop ran before the start was refused. Reset the failed state and start it
/// again, as systemd's own error says to, so the settings are read either way.
fn restart_resolved() -> io::Result<()> {
    if checked(SYSTEMCTL, &["restart", "systemd-resolved.service"]).is_ok() {
        return Ok(());
    }
    checked(SYSTEMCTL, &["reset-failed", "systemd-resolved.service"])?;
    checked(SYSTEMCTL, &["start", "systemd-resolved.service"]).map(|_| ())
}

/// Wait up to [`SETTLE_LIMIT`] for systemd-resolved to route the names ending in `.noos` to the
/// node, as `resolvectl domain` shows it.
fn until_resolved_routes() -> io::Result<()> {
    until_resolved(
        |domains| domains.split_whitespace().any(|domain| domain == "~noos"),
        format!("the system doesn't send lookups of .noos names to the node, which {DROPIN} says"),
    )
}

/// Wait up to [`SETTLE_LIMIT`] for systemd-resolved to route the names ending in `.noos` no
/// longer, as `resolvectl domain` shows it.
fn until_resolved_stops_routing() -> io::Result<()> {
    until_resolved(
        |domains| !domains.split_whitespace().any(|domain| domain == "~noos"),
        "the system still sends lookups of .noos names to noos".to_owned(),
    )
}

/// Wait up to [`SETTLE_LIMIT`] for what `resolvectl domain` shows to be what `shown` takes, and
/// fail with `then` when it never is. A reading that fails, such as while systemd-resolved is
/// restarting, is not yet: the wait goes on until the deadline.
fn until_resolved(shown: impl Fn(&str) -> bool, then: String) -> io::Result<()> {
    let deadline = Instant::now() + SETTLE_LIMIT;
    loop {
        let domains = domains_of_resolved().unwrap_or_default();
        if shown(&domains) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(then));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// The domains systemd-resolved routes, as `resolvectl domain` shows them.
fn domains_of_resolved() -> io::Result<String> {
    checked(RESOLVECTL, &["domain"])
}

// --- The firewall --------------------------------------------------------------------------------

/// Whether the nftables table `ip noos` is there.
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

/// The rules of the table `ip noos`: a connection to any TCP port on the `noos dns` addresses,
/// but the port the setup picked itself, goes to the same address at that port, where the node
/// listens for the name with that address while DNS is on.
fn table_rules(port: u16) -> String {
    format!(
        "table ip noos {{\n\tchain output {{\n\t\ttype nat hook output priority -100;\n\t\tip \
         daddr {SETUP_NET} tcp dport != {port} dnat to :{port}\n\t}}\n}}\n"
    )
}

/// Load `rules` as the ruleset of a file, from stdin, the way `nft -f` takes them.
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

// --- The unit ------------------------------------------------------------------------------------

/// Copy this program to [`HELPER`], owned by root and writable by no one else, for the unit to
/// run at every boot whatever happens to the program the user runs.
fn install_helper(state: &mut State) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let dir = helper_dir();
    if !dir.exists() {
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
        state.made_helper_dir = true;
        state.write()?;
    }
    // A new file, renamed into place, so a copy the unit is running isn't written over.
    let temp = Path::new(HELPER).with_extension("new");
    std::fs::copy(&exe, &temp)?;
    std::os::unix::fs::chown(&temp, Some(0), Some(0))?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&temp, HELPER)
}

/// Install the unit, which loads the table at every boot, and make systemd have it. Enabling it
/// is what `systemctl is-enabled` shows as `enabled`; the setup has loaded the table itself by
/// now, so there is no need to start the unit.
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

/// The unit's file: systemd runs [`HELPER`]'s `dns setup --boot` as root at every boot, as
/// `WantedBy` has it.
fn unit_text() -> String {
    format!(
        "[Unit]
Description=Reach the noos network's services by name at any port
After=network.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart={HELPER} dns setup --boot

[Install]
WantedBy=multi-user.target
"
    )
}

/// Tell the node the port the rules send the connections to, in [`PORT_FILE`], which everyone
/// can read.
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
    use super::{State, parse_system};

    /// A value of `NOOS_TEST_DNS_SETUP_SYSTEM` it takes, and what it takes it for.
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

    /// A value of `NOOS_TEST_DNS_SETUP_SYSTEM` it doesn't take.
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

    /// The state the setup keeps, as kept and read again.
    #[test]
    fn the_state_keeps_the_port_and_the_folders_it_made() {
        let state = State {
            port: Some(40_023),
            made_dropin_dir: true,
            made_state_dir: false,
            made_helper_dir: true,
            made_unit_dir: false,
        };
        let read = State::from_text(&state.to_text());
        assert_eq!(read.port, state.port);
        assert_eq!(read.made_dropin_dir, state.made_dropin_dir);
        assert_eq!(read.made_state_dir, state.made_state_dir);
        assert_eq!(read.made_helper_dir, state.made_helper_dir);
        assert_eq!(read.made_unit_dir, state.made_unit_dir);
    }
}
