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
//! `noos dns setup` asks for administrator rights with one `sudo`, the one first on `PATH`, before
//! it starts a node or writes anything of its own, so a refusal changes nothing. `sudo` prompts on
//! the terminal as it does; what it says on stderr, such as `Sorry, try again.`, is left out, as
//! is any output of the commands it runs. Under it runs this same program as root, `noos dns
//! setup --apply <NAMESERVER> <PORT>`, the machine work:
//!
//! 1. it keeps what it needs to undo the setup in `/Library/Application Support/noos`: the
//!    `127.77.0.x` addresses `lo0` had already, a copy of a `/etc/resolver/noos` that was there
//!    already, the firewall's enable reference the setup holds, and the port it picks, the first
//!    from [`DNS_SETUP_FIRST_PORT`] that no program listens on, on any address, which it keeps
//!    bound itself, without listening, until step 5;
//! 2. it writes `/etc/resolver/noos`, with the numeric address the node answers DNS queries on,
//!    `127.0.0.1` for `localhost` and `::1` for `[::1]`;
//! 3. it adds `127.77.0.1` to `127.77.0.254` to `lo0`, and loads the firewall rules for their
//!    ports, holding pf on with an enable reference of its own;
//! 4. it copies itself to `/Library/PrivilegedHelperTools/com.github.redrossa.noos.loopback`,
//!    owned by root, and installs the launchd job `com.github.redrossa.noos.loopback`, which runs
//!    that copy's `dns setup --boot` at every boot to add the addresses and load the rules again;
//! 5. it checks that a connection to a port of a setup address reaches it at the port it picked,
//!    then writes that port in [`DNS_SETUP_PORT_FILE`] for the node, and checks that the system
//!    shows the resolver it wrote.
//!
//! Then `noos dns setup` starts the node when none is running and turns DNS on. `noos dns remove`
//! does the same in reverse, puts back what was there before, and turns DNS off; on a Mac that
//! isn't set up it does nothing at all, not even asking for administrator rights.
//!
//! The machine work reports how it ended on its stdout, as one line the user's command reads:
//! that it's done, or the error of the step that failed, with what is left and what to run to
//! recover. A `sudo` that fails without such a line, by exiting non-zero or being killed, is a
//! refusal of administrator rights.
//!
//! # The firewall rules
//!
//! Service ports change at runtime while the rules are fixed at boot. So the rules send a
//! connection to any TCP port on `127.77.0.N` to the same address at the port the setup picked,
//! where the node listens for the name with that address while DNS is on, serving it as a
//! connection to the name's own port. Those addresses are the `noos dns` range's, so no other
//! program's listener on `127.0.0.1` gets them; and the port is one no program listened on, on
//! any address, when the setup ran, so a program listening on every address at a port, such as a
//! system service of root's that the node couldn't listen beside, gets none of them either.
//!
//! The rules go in a pf anchor of their own, `com.apple/noos`, which the main ruleset
//! `/etc/pf.conf` loads evaluates through `nat-anchor "com.apple/*"` and `rdr-anchor
//! "com.apple/*"`, so every other rule stays as it was. pf is held on with `pfctl -E`, whose
//! reference is kept and released with `pfctl -X`: pf goes off again only when no one else holds
//! it on.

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

use tokio::{
    runtime::Runtime,
    signal::unix::{SignalKind, signal},
};

use noos_node::{
    DNS_SETUP_FIRST_ADDRESS, DNS_SETUP_FIRST_PORT, DNS_SETUP_JOB, DNS_SETUP_LAST_ADDRESS,
    DNS_SETUP_LAST_PORT, DNS_SETUP_PLIST, DNS_SETUP_PORT_FILE, DnsAddress,
};

/// Makes the machine work fail at the step it names, `resolver`, `addresses`, `firewall`, `job`
/// or `check` for `noos dns setup`, and `resolver` or `addresses` for `noos dns remove`, as if that
/// step's system tool had failed; `pf-show` makes every reading of the firewall's rules fail, for
/// either; `redirect` makes the setup's rules send the ports where nothing listens, for its check
/// to catch. Only for tests, which can't make a system tool fail otherwise.
/// `sudo` passes it on as `sudo NOOS_TEST_DNS_SETUP_FAIL=<step> ...`.
pub const ENV_TEST_DNS_SETUP_FAIL: &str = "NOOS_TEST_DNS_SETUP_FAIL";

/// Makes the machine work take its value for the boot it runs in, rather than what `sysctl
/// kern.bootsessionuuid` shows, so a test can act as if the Mac had restarted. Only for tests.
/// `sudo` passes it on as [`ENV_TEST_DNS_SETUP_FAIL`] is.
pub const ENV_TEST_DNS_SETUP_BOOT: &str = "NOOS_TEST_DNS_SETUP_BOOT";

/// Where `noos dns setup` sends the lookups of names ending in `.noos`.
const RESOLVER: &str = "/etc/resolver/noos";

/// The copy of this program the launchd job runs at every boot, owned by root.
const HELPER: &str = "/Library/PrivilegedHelperTools/com.github.redrossa.noos.loopback";

/// The firewall's settings at boot.
const PF_CONF: &str = "/etc/pf.conf";

/// The pf anchor the rules for the ports are in: see the module's documentation.
const ANCHOR: &str = "com.apple/noos";

/// The rules of the main ruleset that evaluate [`ANCHOR`]'s, as `pfctl -s nat` shows them.
const ANCHOR_HOOKS: [&str; 2] = ["nat-anchor \"com.apple/*\"", "rdr-anchor \"com.apple/*\""];

/// The addresses the `nat` rule of [`ANCHOR`] covers, the setup addresses among them.
const SETUP_NET: &str = "127.77.0.0/24";

/// The folder the state the setup keeps is in, for `noos dns remove` to undo it.
const STATE_DIR: &str = "/Library/Application Support/noos";

/// The system's tools, at their own paths, so nothing on `PATH` stands in for them as root.
const IFCONFIG: &str = "/sbin/ifconfig";
const PFCTL: &str = "/sbin/pfctl";
const LAUNCHCTL: &str = "/bin/launchctl";
const DSCACHEUTIL: &str = "/usr/bin/dscacheutil";
const KILLALL: &str = "/usr/bin/killall";
const SCUTIL: &str = "/usr/sbin/scutil";
const SYSCTL: &str = "/usr/sbin/sysctl";

/// How long the machine work waits for the system's resolver to show what it left of it, and for
/// a connection through the rules to arrive.
const SETTLE_LIMIT: Duration = Duration::from_secs(10);

/// How long the work at boot waits for the main ruleset to have [`ANCHOR_HOOKS`], which macOS
/// loads from `/etc/pf.conf` as it boots.
const BOOT_LIMIT: Duration = Duration::from_secs(60);

/// What starts the line the machine work reports how it ended with, on its stdout.
const REPORT: &str = "noos-dns-machine-work: ";

/// What a failed setup leaves, and what to run.
const SETUP_LEFT: &str = "this Mac is left partly set up; run `noos dns remove` to undo it";

/// What a failed removal leaves, and what to run.
const REMOVE_LEFT: &str = "this Mac is left partly set up; run `noos dns remove` again to finish";

// --- What the user's commands run ----------------------------------------------------------------

/// Whether this Mac is set up, as far as a user can tell: the state the setup keeps, or the plist
/// of its job, is there.
pub fn is_set_up() -> bool {
    state_path().exists() || Path::new(DNS_SETUP_PLIST).exists()
}

/// `noos dns setup`'s machine work, through one `sudo`, with `/etc/resolver/noos` sending lookups
/// to `address`, the address the node answers DNS queries on: its first numeric address, as the
/// node listens there first.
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

/// `noos dns remove`'s machine work, through one `sudo`.
pub fn remove(runtime: &Runtime) -> io::Result<()> {
    run(runtime, sudo(&["dns", "remove", "--apply"])?, "remove")
}

/// `sudo`, the one first on `PATH`, running this same program with `args`.
fn sudo(args: &[&str]) -> io::Result<Command> {
    let exe = std::env::current_exe()?;
    let mut command = Command::new("sudo");
    for key in [ENV_TEST_DNS_SETUP_FAIL, ENV_TEST_DNS_SETUP_BOOT] {
        if let Some(value) = std::env::var_os(key).filter(|value| !value.is_empty()) {
            command.arg(format!("{key}={}", value.to_string_lossy()));
        }
    }
    command.arg(exe).args(args);
    Ok(command)
}

/// Run `command`, a `sudo`, with the terminal for its prompt, and read how the machine work under
/// it ended: done, the error it reported, or, when it reported nothing, a refusal of
/// administrator rights. What `sudo` says on stderr is left out.
///
/// Ctrl+C at `sudo`'s prompt interrupts every process in the terminal's foreground group, this
/// one too: `sudo` takes it as a cancel and exits, while this one, which would end at once by
/// default, keeps waiting for it, so it can report the refusal. From here on, an interrupt
/// reaches this process only as a notice it doesn't act on.
fn run(runtime: &Runtime, mut command: Command, action: &str) -> io::Result<()> {
    let _interrupts = {
        let _entered = runtime.enter();
        signal(SignalKind::interrupt())?
    };
    let output = command
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let reported = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(REPORT));
    match reported {
        Some("done") if output.status.success() => Ok(()),
        Some(report) if report.starts_with("error: ") => Err(io::Error::other(
            report.trim_start_matches("error: ").to_owned(),
        )),
        _ => Err(io::Error::other(format!(
            "noos dns {action} needs administrator rights"
        ))),
    }
}

// --- The machine work, as root --------------------------------------------------------------------

/// Report how the machine work ended, on stdout, for the user's command, and end with exit 1 when
/// it failed. `left` says what a failure after a change leaves, and what to run.
fn report(result: Result<(), Failure>, left: &str) {
    let line = match &result {
        Ok(()) => format!("{REPORT}done"),
        Err(Failure { error, changed }) if *changed => format!("{REPORT}error: {error}; {left}"),
        Err(Failure { error, .. }) => format!("{REPORT}error: {error}"),
    };
    let mut stdout = io::stdout();
    let _ = writeln!(stdout, "{}", line.replace('\n', " "));
    let _ = stdout.flush();
    if result.is_err() {
        std::process::exit(1);
    }
}

/// A step of the machine work that failed, and whether anything was changed before it.
struct Failure {
    error: io::Error,
    changed: bool,
}

/// Mark `result` as a failure after a change, or before any.
trait Step<T> {
    fn at(self, changed: bool) -> Result<T, Failure>;
}

impl<T> Step<T> for io::Result<T> {
    fn at(self, changed: bool) -> Result<T, Failure> {
        self.map_err(|error| Failure { error, changed })
    }
}

/// Fail as `step`'s system tool would, when [`ENV_TEST_DNS_SETUP_FAIL`] names it.
fn fail_point(step: &str) -> io::Result<()> {
    if fails(step) {
        Err(io::Error::other(format!(
            "the {step} step failed, as {ENV_TEST_DNS_SETUP_FAIL} asks"
        )))
    } else {
        Ok(())
    }
}

/// Whether [`ENV_TEST_DNS_SETUP_FAIL`] names `step`, for tests only.
fn fails(step: &str) -> bool {
    std::env::var(ENV_TEST_DNS_SETUP_FAIL).is_ok_and(|named| named == step)
}

/// `noos dns setup --apply <NAMESERVER> <PORT>`: set the Mac up, as the module says.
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
    // Rules another program loaded into the anchor stay as they are: the setup doesn't start, and
    // on a Mac that wasn't set up, it leaves nothing, not even its lock file.
    if !kept.as_ref().is_some_and(|state| state.owns_anchor)
        && let Err(err) = refuse_their_anchor()
    {
        if kept.is_none() {
            remove_lock(lock);
        }
        return Err(err).at(false);
    }

    // What undoes the setup is kept before anything changes, so `noos dns remove` can undo a
    // setup that fails halfway. A setup over a setup keeps what the first one kept.
    let mut state = match kept {
        Some(state) => state,
        None => {
            let state = State::now().at(false)?;
            state.write().at(true)?;
            state
        }
    };

    // The port the rules send the connections to, held until the check, so nothing else takes it
    // before then.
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
    // Only now does the node listen there: until the check let go of the port, nothing else could.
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
    // Loading the job ran it, and its run waits on the lock: the setup returns once that run has
    // ended, so nothing of it changes the Mac afterwards, such as adding back an address taken away
    // after the setup.
    drop(lock);
    until_job_ran().at(true)
}

/// `noos dns setup --boot`: the work the launchd job runs at every boot: the loopback addresses
/// and the firewall rules for their ports, on a Mac that is set up. It says what failed on stderr,
/// which launchd keeps, and exits 1.
pub fn boot() {
    let result = (|| {
        // A Mac that isn't set up has nothing to do at boot, and gets no lock file either.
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

/// `noos dns remove --apply`: undo everything `noos dns setup` did, and put back what was there
/// before it. The state the setup kept goes last, once everything else is undone, so a removal
/// that fails can be run again.
pub fn undo() {
    report(undo_work(), REMOVE_LEFT);
}

fn undo_work() -> Result<(), Failure> {
    if !state_path().exists() && !Path::new(DNS_SETUP_PLIST).exists() && !job_loaded() {
        return Ok(());
    }
    let lock = lock().at(false)?;
    let state = State::read().at(false)?;
    // The job goes first, so it doesn't run again while its work is undone.
    bootout_job().at(true)?;
    remove_file(Path::new(DNS_SETUP_PLIST)).at(true)?;
    remove_file(Path::new(DNS_SETUP_PORT_FILE)).at(true)?;
    remove_file(Path::new(HELPER)).at(true)?;
    fail_point("resolver").at(true)?;
    // A resolver put back from before the setup is the system's to show.
    let put_back = backup_path().exists();
    restore_resolver().at(true)?;
    fail_point("addresses").at(true)?;
    let had = state
        .as_ref()
        .map(|state| state.had_addresses.clone())
        .unwrap_or_default();
    remove_addresses(&had).at(true)?;
    restore_firewall(state.as_ref()).at(true)?;
    flush();
    until_resolver(|resolver| resolver.is_none() || put_back)
        .map_err(|()| io::Error::other("the system still sends lookups of .noos names to noos"))
        .at(true)?;
    remove_file(&backup_path()).at(true)?;
    remove_file(&state_path()).at(true)?;
    // The lock file goes while it is held, so whoever waits on it opens the path again.
    remove_file(&lock_path()).at(true)?;
    drop(lock);
    // The folder goes too once it's empty, as it is unless something else was put in it.
    let _ = std::fs::remove_dir(STATE_DIR);
    Ok(())
}

/// Take the lock file away while `lock` holds it, so whoever waits on it opens the path again,
/// and its folder once it's empty, on a Mac that isn't set up.
fn remove_lock(lock: std::fs::File) {
    let _ = remove_file(&lock_path());
    drop(lock);
    let _ = std::fs::remove_dir(STATE_DIR);
}

/// The work the launchd job runs at every boot, which is also what the setup does now: the
/// loopback addresses and the firewall rules for their ports. At boot, it waits for macOS to load
/// `/etc/pf.conf`.
fn loopback(state: &mut State, at_boot: bool) -> io::Result<()> {
    fail_point("addresses")?;
    add_addresses()?;
    fail_point("firewall")?;
    load_rules(state, at_boot)
}

// --- What the setup keeps ------------------------------------------------------------------------

/// What `noos dns setup` keeps to undo itself, in [`state_path`].
#[derive(Debug, Default)]
struct State {
    /// The `127.77.0.x` addresses of the setup's range `lo0` had before it, which stay.
    had_addresses: BTreeSet<Ipv4Addr>,
    /// The boot the enable reference is from, as `sysctl kern.bootsessionuuid` shows it: a reference
    /// from an earlier boot is gone.
    boot: String,
    /// The pf enable reference the setup holds, from `pfctl -E`.
    token: Option<String>,
    /// What the main ruleset was after the setup loaded `/etc/pf.conf` into it, when it had no
    /// rules before: it is emptied again when it still is that, in the same boot.
    loaded_main: Option<String>,
    /// The boot the setup loaded the main ruleset in. After a restart, the main ruleset is what
    /// macOS loaded, even when its rules are the same, so it is no longer the setup's to empty.
    main_boot: String,
    /// The port the rules send every TCP port of the setup addresses to, which the setup picked.
    port: Option<u16>,
    /// Whether the rules in [`ANCHOR`] are the setup's: it found the anchor without rules, and
    /// loads its own there. Only then does the removal take them away.
    owns_anchor: bool,
}

impl State {
    /// The state of a Mac that isn't set up yet, before anything changes, with a copy of a
    /// `/etc/resolver/noos` that is there already.
    fn now() -> io::Result<State> {
        let had_addresses = lo0_addresses()?
            .into_iter()
            .filter(in_setup_range)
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

    /// Whether the main ruleset is still the one the setup loaded: it loaded one in `boot`, the
    /// boot this is.
    fn owns_main(&self, boot: &str) -> bool {
        self.loaded_main.is_some() && !boot.is_empty() && self.main_boot == boot
    }

    /// Keep that the setup loaded the main ruleset, which is `main` now, in `boot`.
    fn loaded_main_in(&mut self, boot: &str, main: String) {
        self.loaded_main = Some(main);
        self.main_boot = boot.to_owned();
    }

    /// Forget a main ruleset the setup loaded in a boot other than `boot`: it went with that
    /// boot, and what is there now is what macOS loaded, the same rules or not. Returns whether
    /// it forgot one.
    fn forget_main_of_another_boot(&mut self, boot: &str) -> bool {
        if self.loaded_main.is_none() || self.owns_main(boot) {
            return false;
        }
        self.loaded_main = None;
        self.main_boot = String::new();
        true
    }

    /// Whether the removal, in `boot`, empties the main ruleset, which is `main` now: only when
    /// the setup loaded it in this same boot and it is still what the setup loaded.
    fn empties_main(&self, boot: &str, main: &str) -> bool {
        self.owns_main(boot) && self.loaded_main.as_deref() == Some(main)
    }

    /// The state the setup kept, or `None` when there is none.
    fn read() -> io::Result<Option<State>> {
        let text = match std::fs::read_to_string(state_path()) {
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
                "address" => {
                    if let Ok(address) = value.parse() {
                        state.had_addresses.insert(address);
                    }
                }
                "boot" => state.boot = value.to_owned(),
                "token" => state.token = Some(value.to_owned()),
                "port" => state.port = value.parse().ok(),
                "loaded-main" => state.loaded_main = Some(value.replace("\\n", "\n")),
                "main-boot" => state.main_boot = value.to_owned(),
                "anchor" => state.owns_anchor = value == "owned",
                _ => (),
            }
        }
        state
    }

    /// Keep this state, in a file that replaces the one before it at once.
    fn write(&self) -> io::Result<()> {
        let text = self.to_text();
        make_state_dir()?;
        let temp = state_path().with_extension("tmp");
        std::fs::write(&temp, text)?;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&temp, state_path())
    }

    /// This state as the text it is kept as.
    fn to_text(&self) -> String {
        let mut text = String::new();
        for address in &self.had_addresses {
            text.push_str(&format!("address {address}\n"));
        }
        text.push_str(&format!("boot {}\n", self.boot));
        if let Some(token) = &self.token {
            text.push_str(&format!("token {token}\n"));
        }
        if let Some(port) = self.port {
            text.push_str(&format!("port {port}\n"));
        }
        if self.owns_anchor {
            text.push_str("anchor owned\n");
        }
        if let Some(main) = &self.loaded_main {
            text.push_str(&format!("loaded-main {}\n", main.replace('\n', "\\n")));
            text.push_str(&format!("main-boot {}\n", self.main_boot));
        }
        text
    }
}

/// Take the lock of the machine work, waiting for whoever holds it, and hold it until the file
/// this returns is dropped.
///
/// The setup, its job at boot and the removal each read the state, change the Mac, and write the
/// state again: without the lock, the job that loading it starts runs alongside the setup, or a
/// second setup, or the removal, and one of them takes a pf enable reference the state then loses,
/// which keeps pf on for good.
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

/// Make [`STATE_DIR`], which every user may pass through and read, whatever umask the machine
/// work runs with: the node reads [`DNS_SETUP_PORT_FILE`] in it as its own user. Only root writes
/// in it, and what the setup keeps to undo itself in it is root's alone to read.
fn make_state_dir() -> io::Result<()> {
    std::fs::create_dir_all(STATE_DIR)?;
    std::fs::set_permissions(STATE_DIR, std::fs::Permissions::from_mode(0o755))
}

/// Where the lock of the machine work is.
fn lock_path() -> PathBuf {
    Path::new(STATE_DIR).join("dns-setup.lock")
}

/// Where the state the setup keeps is.
fn state_path() -> PathBuf {
    Path::new(STATE_DIR).join("dns-setup.state")
}

/// Where the copy of a `/etc/resolver/noos` that was there before the setup is.
fn backup_path() -> PathBuf {
    Path::new(STATE_DIR).join("resolver-noos")
}

// --- The loopback addresses ---------------------------------------------------------------------

/// Add the loopback addresses `noos dns setup` sets up, `127.77.0.1` to `127.77.0.254`, to `lo0`,
/// the ones `lo0` doesn't have yet.
fn add_addresses() -> io::Result<()> {
    let have = lo0_addresses()?;
    for address in setup_addresses() {
        if !have.contains(&address) {
            checked(IFCONFIG, &["lo0", "alias", &address.to_string()])?;
        }
    }
    Ok(())
}

/// Take the loopback addresses `noos dns setup` added away from `lo0`: those of its range `lo0`
/// has, but for the ones in `had`, which it had before.
fn remove_addresses(had: &BTreeSet<Ipv4Addr>) -> io::Result<()> {
    for address in lo0_addresses()?.into_iter().filter(in_setup_range) {
        if !had.contains(&address) {
            checked(IFCONFIG, &["lo0", "-alias", &address.to_string()])?;
        }
    }
    Ok(())
}

/// `127.77.0.1` to `127.77.0.254`.
fn setup_addresses() -> impl DoubleEndedIterator<Item = Ipv4Addr> {
    (u32::from(DNS_SETUP_FIRST_ADDRESS)..=u32::from(DNS_SETUP_LAST_ADDRESS)).map(Ipv4Addr::from)
}

/// Whether `address` is one `noos dns setup` adds: `127.77.0.1` to `127.77.0.254`.
fn in_setup_range(address: &Ipv4Addr) -> bool {
    (DNS_SETUP_FIRST_ADDRESS..=DNS_SETUP_LAST_ADDRESS).contains(address)
}

/// The IPv4 addresses `lo0` has, from `ifconfig lo0`.
fn lo0_addresses() -> io::Result<BTreeSet<Ipv4Addr>> {
    let shown = checked(IFCONFIG, &["lo0"])?;
    Ok(shown
        .lines()
        .filter_map(|line| line.trim().strip_prefix("inet "))
        .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .collect())
}

// --- The firewall --------------------------------------------------------------------------------

/// Load the firewall rules for the ports into [`ANCHOR`], and hold pf on, as the module says.
///
/// When the main ruleset has no rules at all, as when nothing has loaded `/etc/pf.conf` yet, the
/// setup loads it, replacing nothing, for the anchor to be evaluated; at boot, the work waits for
/// macOS to load it instead. A main ruleset with rules but without [`ANCHOR_HOOKS`] is left as it
/// is, and the setup fails.
fn load_rules(state: &mut State, at_boot: bool) -> io::Result<()> {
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

    // A program connecting to a setup address sends from that same address, so the answer that
    // comes back to it, after the redirect puts the address back as its source, is headed for a
    // setup address too, and would be redirected again when it enters `lo0`. Sending from
    // `127.0.0.1` instead keeps the answer clear of the redirect: the state of this translation
    // takes it back to the program before any rule sees it.
    let setup_port = state.port.unwrap_or(DNS_SETUP_FIRST_PORT);
    // For tests, `redirect` makes rules that send the ports where nothing listens, which the
    // setup's check of its rules must catch.
    let to_port = if fails("redirect") { 9 } else { setup_port };
    let mut rules =
        format!("nat pass on lo0 inet proto tcp from {SETUP_NET} to {SETUP_NET} -> 127.0.0.1\n");
    for address in setup_addresses() {
        rules.push_str(&format!(
            "rdr pass on lo0 inet proto tcp from any to {address} -> {address} port \
             {to_port}\n"
        ));
    }
    if !state.owns_anchor {
        refuse_their_anchor()?;
        state.owns_anchor = true;
        state.write()?;
    }
    pf_load(Some(ANCHOR), &rules)?;
    hold_pf_on(state)
}

/// Hold pf on with a new enable reference, and release the one the setup held before, when it is
/// from this boot: the setup holds one reference, whatever ran it.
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
    // The new reference is kept before the old one goes, so neither is ever lost.
    state.token = token;
    state.boot = boot;
    state.write()?;
    match old {
        Some(old) => release(&old),
        None => Ok(()),
    }
}

/// Release the pf enable reference `token`. One pf doesn't hold any more, as after `pfctl -d`,
/// which drops them all, is released already; any other failure is the error.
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

/// Put the firewall back as the setup found it: [`ANCHOR`] without rules when the rules there are
/// the setup's, the main ruleset without
/// rules when the setup loaded it in this boot and it is still what the setup loaded, and the
/// setup's enable
/// reference released, so pf goes off when no one else holds it on.
///
/// A reading of the rules that fails is the error, rather than taken for no rules: the removal
/// then keeps its state, and can be run again.
fn restore_firewall(state: Option<&State>) -> io::Result<()> {
    let Some(state) = state else {
        return Ok(());
    };
    // Rules in the anchor that the setup didn't load are another program's, and stay.
    if state.owns_anchor && !anchor_rules()?.is_empty() {
        checked(PFCTL, &["-a", ANCHOR, "-F", "nat"])?;
    }
    let boot = boot_id();
    if state.owns_main(&boot) && state.empties_main(&boot, &main_rules()?.join("\n")) {
        pf_load(None, "")?;
    }
    // A reference from an earlier boot went with it.
    if let Some(token) = &state.token
        && state.boot == boot_id()
    {
        release(token)?;
    }
    Ok(())
}

/// Whether the main ruleset has [`ANCHOR_HOOKS`].
fn has_hooks() -> io::Result<bool> {
    let nat = pf_rules(None, "nat")?;
    Ok(ANCHOR_HOOKS
        .iter()
        .all(|hook| nat.iter().any(|rule| rule.trim().starts_with(hook))))
}

/// The rules of the main ruleset, translation then filter, as `pfctl -s` shows them.
fn main_rules() -> io::Result<Vec<String>> {
    let mut rules = pf_rules(None, "nat")?;
    rules.extend(pf_rules(None, "rules")?);
    Ok(rules)
}

/// The rules of [`ANCHOR`], translation then filter: none when pf has no such anchor, as `pfctl
/// -s Anchors` shows, such as before the setup loaded its rules.
fn anchor_rules() -> io::Result<Vec<String>> {
    let anchors = pf_show(&["-s", "Anchors", "-v"])?;
    if !anchors.lines().any(|line| line.trim() == ANCHOR) {
        return Ok(Vec::new());
    }
    let mut rules = pf_rules(Some(ANCHOR), "nat")?;
    rules.extend(pf_rules(Some(ANCHOR), "rules")?);
    Ok(rules)
}

/// Fail when [`ANCHOR`] has rules, which, where the setup didn't load them, are another
/// program's: the setup would replace them.
fn refuse_their_anchor() -> io::Result<()> {
    if anchor_rules()?.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "the pf anchor {ANCHOR} has rules noos dns setup didn't load, which it won't replace"
        )))
    }
}

/// Load `rules` as the ruleset of `anchor`, or of the main ruleset for `None`, from stdin.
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

/// The rules of `anchor`, or of the main ruleset for `None`, of the kind `pfctl -s` shows them
/// under, `nat` or `rules`, one line each. A pfctl that can't show them is the error: no rules
/// are only what it shows.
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

/// What `pfctl <args>` shows of the firewall, or its error.
fn pf_show(args: &[&str]) -> io::Result<String> {
    fail_point("pf-show")?;
    checked(PFCTL, args)
}

/// This boot, as `sysctl -n kern.bootsessionuuid` shows it, which no change of the clock or the
/// time zone changes, or empty when it can't.
fn boot_id() -> String {
    if let Some(boot) = std::env::var(ENV_TEST_DNS_SETUP_BOOT)
        .ok()
        .filter(|boot| !boot.is_empty())
    {
        return boot;
    }
    checked(SYSCTL, &["-n", "kern.bootsessionuuid"])
        .map(|shown| shown.trim().to_owned())
        .unwrap_or_default()
}

/// Pick the port the rules send every TCP port of the setup addresses to: the first from
/// [`DNS_SETUP_FIRST_PORT`] to [`DNS_SETUP_LAST_PORT`] this can bind on every address without
/// `SO_REUSEADDR`, which no program listens on then, on any address. It returns the bound socket
/// too, which holds the port until the check is done with it. That socket doesn't listen, so no
/// program can connect to it.
///
/// The port the node listens on for an earlier setup isn't free, so a setup run again picks
/// another, and the node moves to it once [`DNS_SETUP_PORT_FILE`] says so.
fn pick_port() -> io::Result<(u16, tokio::net::TcpSocket)> {
    for port in DNS_SETUP_FIRST_PORT..=DNS_SETUP_LAST_PORT {
        // A socket of its own, rather than `TcpListener::bind`, which sets `SO_REUSEADDR`: with
        // it, macOS lets a socket on every address share the port with one on an address.
        let socket = tokio::net::TcpSocket::new_v4()?;
        socket.set_reuseaddr(false)?;
        if socket
            .bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
            .is_ok()
        {
            return Ok((port, socket));
        }
    }
    Err(io::Error::other(format!(
        "every port from {DNS_SETUP_FIRST_PORT} to {DNS_SETUP_LAST_PORT} has a program listening \
         on it, and the connections to the setup addresses need one that doesn't"
    )))
}

/// How many bytes the check's own connection sends first, which no other program can guess.
const NONCE_LEN: usize = 16;

/// Check that a connection to a port of a setup address reaches that address at `port`, which
/// `reserved`, bound on every address, holds: no other program can take it there.
///
/// The check listens on the setup address alone, and its connection sends a nonce first: a
/// connection another program makes to that address, before or during the check, is closed once
/// its first bytes aren't the nonce, so it can't pass the check for a redirect that doesn't work.
/// Each connection gets at most [`NONCE_LEN`] bytes read from it, within a second, and the whole
/// check ends within [`SETTLE_LIMIT`].
fn check_redirect(reserved: tokio::net::TcpSocket, port: u16) -> io::Result<()> {
    let address = DNS_SETUP_LAST_ADDRESS;
    // `std`'s listener sets `SO_REUSEADDR`, so it can bind the address beside `reserved`.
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
                                close_from_the_client(stream, accepted);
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

/// [`NONCE_LEN`] bytes no other program can guess, from the standard library's random hash keys.
fn nonce() -> [u8; NONCE_LEN] {
    use std::hash::{BuildHasher as _, RandomState};
    let mut nonce = [0; NONCE_LEN];
    for chunk in nonce.chunks_mut(8) {
        let random = RandomState::new().hash_one(Instant::now()).to_le_bytes();
        chunk.copy_from_slice(&random[..chunk.len()]);
    }
    nonce
}

/// Whether `accepted` sends `nonce` first: it reads no more than that, for no more than a second,
/// and not past `deadline`.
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

/// Tell the node the port the rules send the connections to, in [`DNS_SETUP_PORT_FILE`], which
/// everyone can read.
fn write_port_file(port: u16) -> io::Result<()> {
    let path = Path::new(DNS_SETUP_PORT_FILE);
    make_state_dir()?;
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, format!("{port}\n"))?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o644))?;
    std::fs::rename(&temp, path)
}

/// Close the check's connection from its client's end first, and the end this took last, once the
/// client's close arrives, waiting no more than a second for it. The end that closes first waits
/// out TIME_WAIT on its address and port, and on macOS that keeps anything else from listening
/// there: the end this took is at a setup address's port the setup picked, where the node listens
/// next for the name with that address.
fn close_from_the_client(client: TcpStream, accepted: TcpStream) {
    drop(client);
    let until = Instant::now() + Duration::from_secs(1);
    let mut reader = &accepted;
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

// --- The resolver and the DNS cache ---------------------------------------------------------------

/// Send every lookup of a name ending in `.noos` to `nameserver` at `port`, in
/// `/etc/resolver/noos`.
fn write_resolver(nameserver: IpAddr, port: u16) -> io::Result<()> {
    let dir = Path::new(RESOLVER).parent().expect("a path with a parent");
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::write(RESOLVER, format!("nameserver {nameserver}\nport {port}\n"))?;
    std::fs::set_permissions(RESOLVER, std::fs::Permissions::from_mode(0o644))
}

/// Put back the `/etc/resolver/noos` that was there before the setup, or remove the setup's.
///
/// The copy stays until the removal is done, so a removal that fails after this and is run again
/// puts it back again rather than taking it away.
fn restore_resolver() -> io::Result<()> {
    if backup_path().exists() {
        std::fs::copy(backup_path(), RESOLVER).map(|_| ())
    } else {
        remove_file(Path::new(RESOLVER))
    }
}

/// Clear the system's DNS cache, so the lookups go to the resolver that is there now.
fn flush() {
    let _ = checked(DSCACHEUTIL, &["-flushcache"]);
    let _ = checked(KILLALL, &["-HUP", "mDNSResponder"]);
}

/// Wait up to [`SETTLE_LIMIT`] for what `scutil --dns` shows of the resolver of `.noos` to be what
/// `shown` takes.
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

/// The settings `scutil --dns` shows for the resolver of the domain `noos`, as `(key, value)`, or
/// `None` when the system has no resolver for it.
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

// --- The launchd job ------------------------------------------------------------------------------

/// Copy this program to [`HELPER`], owned by root and writable by no one else, for the job to run
/// at every boot whatever happens to the program the user runs.
fn install_helper() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let dir = Path::new(HELPER).parent().expect("a path with a parent");
    std::fs::create_dir_all(dir)?;
    // A new file, renamed into place, so a copy the job is running isn't written over.
    let temp = Path::new(HELPER).with_extension("new");
    std::fs::copy(&exe, &temp)?;
    std::os::unix::fs::chown(&temp, Some(0), Some(0))?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&temp, HELPER)
}

/// Install the launchd job, which adds the addresses and loads the rules at every boot, and load
/// it, which runs it now.
fn install_job() -> io::Result<()> {
    let plist = Path::new(DNS_SETUP_PLIST);
    std::fs::create_dir_all(plist.parent().expect("a path with a parent"))?;
    std::fs::write(plist, plist_text())?;
    std::os::unix::fs::chown(plist, Some(0), Some(0))?;
    std::fs::set_permissions(plist, std::fs::Permissions::from_mode(0o644))?;
    // A job already loaded is taken out first, so the new one loads in its place.
    bootout_job()?;
    let path = plist.to_string_lossy();
    // `bootstrap` is how launchd loads a job now; where it refuses, the older `load` does the
    // same.
    if checked(LAUNCHCTL, &["bootstrap", "system", &path]).is_ok() {
        return Ok(());
    }
    checked(LAUNCHCTL, &["load", "-w", &path]).map(|_| ())
}

/// Take the job out of launchd, when it is loaded.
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

/// Wait until launchd's job has run at least once and isn't running, as `launchctl print` shows.
fn until_job_ran() -> io::Result<()> {
    // The run waits for the main ruleset as a boot's does, which the setup loaded already.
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

/// Whether `launchctl print`'s output shows a job that has run and isn't running now.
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

/// Whether launchd has the job loaded, from `launchctl print` showing it.
fn job_loaded() -> bool {
    checked(LAUNCHCTL, &["print", &format!("system/{DNS_SETUP_JOB}")]).is_ok()
}

/// The job's plist: launchd runs [`HELPER`]'s `dns setup --boot` as root when it loads the job,
/// which is at every boot, as `RunAtLoad` has it.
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

// --- Running the system's tools --------------------------------------------------------------------

/// Run `program` with `args` and return its stdout, or fail, saying what it said on stderr, when
/// it doesn't exit 0. Nothing it says is printed.
fn checked(program: &str, args: &[&str]) -> io::Result<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(failed(program, args, &output.stderr))
    }
}

/// [`checked`], returning what `program` said on stderr, where `pfctl -E` says its reference.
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

/// The error of `program` with `args` failing, with what it said on stderr, on one line.
fn failed(program: &str, args: &[&str], stderr: &[u8]) -> io::Error {
    let stderr = String::from_utf8_lossy(stderr);
    let said = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    let command = std::iter::once(program)
        .chain(args.iter().copied())
        .collect::<Vec<_>>()
        .join(" ");
    if said.is_empty() {
        io::Error::other(format!("`{command}` failed"))
    } else {
        io::Error::other(format!("`{command}` failed: {said}"))
    }
}

/// Remove `path`; one that isn't there is removed already.
fn remove_file(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io::Error::other(format!("{}: {err}", path.display()))),
    }
}

#[cfg(test)]
mod tests {
    use super::State;

    /// The main ruleset `/etc/pf.conf` gives, as `pfctl -s` shows it.
    const MAIN: &str = "nat-anchor \"com.apple/*\" all\nrdr-anchor \"com.apple/*\" all";

    /// The state of a setup that loaded [`MAIN`] in the boot `before`, as kept and read again.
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
