//! Where a node keeps its state and how it reaches other nodes.

use std::{
    ffi::OsString,
    fmt,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

use crate::{Error, Result, TcpAddress};

/// Environment variable naming a node's data directory.
///
/// Unset means the OS default from [`Config::from_env`].
pub const ENV_HOME: &str = "NOOS_HOME";

/// Environment variable selecting a node's network mode.
///
/// `local` means [`NetworkMode::LocalOnly`]; unset means [`NetworkMode::N0`]. Anything
/// else is an error, so a typo cannot silently change how a node reaches other nodes.
pub const ENV_NETWORK: &str = "NOOS_NETWORK";

/// Environment variable naming the loopback TCP address a node also serves its 9P file tree on.
///
/// `<HOST>:<PORT>`, with `<HOST>` `127.0.0.1`, `[::1]` or `localhost` and `<PORT>` 1 to 65535.
/// Unset (or empty) serves the tree on no TCP address. Anything else is an error, so a typo
/// can't put the tree somewhere else.
pub const ENV_9P_ADDRESS: &str = "NOOS_9P_ADDRESS";

/// Environment variable naming the loopback address and port a node answers DNS queries on, over
/// UDP and TCP, while `noos dns` is on.
///
/// `<HOST>:<PORT>`, as [`ENV_9P_ADDRESS`] takes it: `<HOST>` `127.0.0.1`, `[::1]` or `localhost`
/// and `<PORT>` 1 to 65535. Read when the node starts: [`Config::dns_address`]. Unset (or empty)
/// is `127.0.0.1:53` on Windows and `127.0.0.1:5380` elsewhere, and anything else is
/// [`Error::InvalidDnsAddress`]. See the `dns` module.
pub const ENV_DNS_ADDRESS: &str = "NOOS_DNS_ADDRESS";

/// Environment variable naming a directory a node reads its system files inside, for tests.
///
/// With it set, a node that reads its hardware or measures its usage reads `/proc/cpuinfo` as
/// `$NOOS_TEST_ROOT/proc/cpuinfo`, and so on for every file under `/proc` and `/sys` it
/// reads, so a test can give a node the machine it wants. It exists only for tests.
pub const ENV_TEST_ROOT: &str = "NOOS_TEST_ROOT";

/// Environment variable naming a file a node writes the key exchange of each of its connections
/// to, for tests.
///
/// With it set, a node appends one line to that file for every connection it makes or takes,
/// once its handshake is done: the connection's ALPN, a space, and the key exchange it agreed its
/// keys with, such as `noos/member/2 X25519MLKEM768`. It exists only for tests, which check with
/// it that every connection, whatever it carries, agreed its keys the same way.
pub const ENV_TEST_KEY_EXCHANGES: &str = "NOOS_TEST_KEY_EXCHANGES";

/// Environment variable setting how long a run started through a node's file tree keeps its
/// directory once its command ended and none of its files is open, in whole seconds, for tests.
///
/// [`Config::run_keep`] is [`DEFAULT_RUN_KEEP`], 60 seconds, without it. It exists only for tests,
/// which would otherwise wait a minute to see a run's directory go.
pub const ENV_TEST_RUN_KEEP: &str = "NOOS_TEST_RUN_KEEP";

/// Environment variable naming the hostname a node takes its name from as it starts, instead of
/// the machine's, for tests.
///
/// [`Config::test_hostname`] is `None` without it, and the node reads the machine's hostname. It
/// exists only for tests, which give each node a hostname of their choosing, so the name it has
/// until its owner sets or clears one is known.
pub const ENV_TEST_HOSTNAME: &str = "NOOS_TEST_HOSTNAME";

/// Environment variable naming the IPv4 loopback address a node counts the addresses it serves the
/// network's services on up from, instead of [`DEFAULT_DNS_ADDRESSES`], for tests.
///
/// Read when the node starts: [`Config::dns_addresses`]. Unset (or empty) is
/// [`DEFAULT_DNS_ADDRESSES`], and anything but an IPv4 loopback address, such as `::1`, is
/// [`Error::InvalidDnsAddresses`]. It exists only for tests: macOS has only `127.0.0.1` until more
/// loopback addresses are added, so the tests there start from it.
pub const ENV_TEST_DNS_ADDRESSES: &str = "NOOS_TEST_DNS_ADDRESSES";

/// The address a node counts the addresses it serves the network's services on up from, `127.77.0.1`:
/// what [`Config::dns_addresses`] starts at. See the `dns` module.
pub const DEFAULT_DNS_ADDRESSES: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

/// How long a run started through a node's file tree keeps its directory once its command ended
/// and none of its files is open: what [`Config::run_keep`] starts at.
pub const DEFAULT_RUN_KEEP: Duration = Duration::from_secs(60);

/// The value of [`ENV_NETWORK`] that means [`NetworkMode::LocalOnly`].
pub const NETWORK_LOCAL: &str = "local";

/// How long an invite code a node issued stays redeemable.
///
/// What [`Config::invite_ttl`] starts at. Nothing reads it from the environment: it is
/// the node's own setting rather than something each command decides, and only a test has
/// a reason to want a shorter one.
pub const DEFAULT_INVITE_TTL: Duration = Duration::from_secs(10 * 60);

/// How long a node waits for one member to take an announcement about a join.
///
/// What [`Config::announce_timeout`] starts at. Nothing reads it from the environment, for
/// the same reason a code's lifetime is not read from it: it belongs to the node doing the
/// announcing, not to whichever command caused the join.
///
/// It is what bounds a join on a member that is offline or stuck. Without it the join waits
/// for iroh to give up on a dial, which is far longer than any member should cost, and a
/// network with one unreachable member would make every join slow.
///
/// [`Config::announce_timeout`]: crate::Config::announce_timeout
pub const DEFAULT_ANNOUNCE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a node allows one join to take.
///
/// What [`Config::join_limit`] starts at. Nothing reads it from the environment: like a
/// code's lifetime and an announcement limit, it belongs to the node doing the work.
///
/// It covers the *whole* join — getting an address the inviter can dial, dialling the
/// inviter, and waiting for its answer — rather than giving each step the limit to itself,
/// which would bound every wait but not the join. A join that runs out of it is answered
/// with an error, on the same socket the join was asked over, which is what keeps
/// `noos join` from reporting a failure while its own node is still dialling.
///
/// It has to stay below [`JOIN_REQUEST_TIMEOUT`](crate::JOIN_REQUEST_TIMEOUT), the time the
/// client allows a join: the node gives up first, so the failure a person reads names the
/// thing that actually gave up.
///
/// [`Config::join_limit`]: crate::Config::join_limit
pub const DEFAULT_JOIN_LIMIT: Duration = Duration::from_secs(30);

/// How long a node allows one ping to take.
///
/// What [`Config::ping_limit`] starts at. Nothing reads it from the environment: like a code's
/// lifetime, an announcement limit and a join limit, it belongs to the node doing the work.
///
/// It bounds the dial and the answer together, which is what makes "that member is not there"
/// and "that member is not answering" both end on the node's own terms rather than whenever
/// iroh gives up on a connection. It is shorter than [`DEFAULT_JOIN_LIMIT`] because a ping is
/// one question to one member that is already trusted, with no code to redeem and no network to
/// tell about.
///
/// It has to stay below [`PING_REQUEST_TIMEOUT`](crate::PING_REQUEST_TIMEOUT), the time the
/// client allows a ping, so that a ping which fails is reported as the node giving up on it
/// rather than as a command that stopped listening.
///
/// [`Config::ping_limit`]: crate::Config::ping_limit
/// [`DEFAULT_JOIN_LIMIT`]: crate::DEFAULT_JOIN_LIMIT
pub const DEFAULT_PING_LIMIT: Duration = Duration::from_secs(10);

/// What [`Config::idle_limit`] starts at: how long a member connection this node is not using is
/// still held.
///
/// Long enough that two commands a second apart, or a `noos net` after a `noos ping`, see the
/// connection that produced what they report, and short enough that a node is not carrying
/// connections to members it stopped talking to.
///
/// [`Config::idle_limit`]: crate::Config::idle_limit
pub const DEFAULT_IDLE_LIMIT: Duration = Duration::from_secs(30);

/// Which operating system's rules a [`Config`] follows.
///
/// The rules are where a node keeps its data when `NOOS_HOME` is unset, how a path in
/// `NOOS_HOME` is written, and what the local socket the CLI talks to is. They are a value
/// rather than only a `cfg`, so the rules of every platform can be checked on any of them:
/// [`Config::from_vars_on`] takes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Linux, and any Unix that is not macOS: XDG directories and a Unix domain socket.
    Linux,
    /// macOS: `~/Library/Application Support` and a Unix domain socket.
    MacOs,
    /// Windows: `%LOCALAPPDATA%`, Windows paths, and a named pipe.
    Windows,
}

impl Platform {
    /// The platform this build runs on.
    pub const CURRENT: Platform = if cfg!(windows) {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::MacOs
    } else {
        Platform::Linux
    };

    /// The variables this platform's default data directory comes from, as the message for
    /// [`Error::MissingDataDir`] names them.
    ///
    /// [`Error::MissingDataDir`]: crate::Error::MissingDataDir
    pub fn default_dir_vars(self) -> &'static str {
        match self {
            Platform::Linux | Platform::MacOs => "XDG_DATA_HOME or HOME",
            Platform::Windows => "LOCALAPPDATA",
        }
    }

    /// A data directory as this platform writes it, from the text a variable holds.
    ///
    /// Unix paths are taken as they are. A Windows path gets backslashes, loses its `.` and
    /// `..` parts and any trailing separator, and is made absolute when this build runs on
    /// Windows, so a message that names it names the folder the way Windows does.
    fn data_dir(self, text: &str) -> PathBuf {
        match self {
            Platform::Linux | Platform::MacOs => PathBuf::from(text),
            Platform::Windows => {
                // Only Windows can say what a relative Windows path is relative to.
                #[cfg(windows)]
                let absolute = std::path::absolute(text)
                    .ok()
                    .and_then(|path| path.into_os_string().into_string().ok());
                #[cfg(windows)]
                let text = absolute.as_deref().unwrap_or(text);

                PathBuf::from(clean_windows_path(text))
            }
        }
    }

    /// The local socket a node in `data_dir` serves.
    ///
    /// `<data_dir>/noos.sock` on Unix. Windows has named pipes instead, which live in one
    /// namespace of their own rather than in a folder, so a node's pipe is named after its
    /// data directory: `\\.\pipe\noos-<hash>`, from the directory's path with case ignored,
    /// the way Windows compares paths.
    fn socket_path(self, data_dir: &Path) -> PathBuf {
        match self {
            Platform::Linux | Platform::MacOs => data_dir.join("noos.sock"),
            Platform::Windows => {
                let dir = clean_windows_path(&data_dir.to_string_lossy()).to_lowercase();
                PathBuf::from(format!(r"\\.\pipe\noos-{:016x}", fnv1a(dir.as_bytes())))
            }
        }
    }
}

/// A Windows path with backslashes, without `.` or `..` parts, and without a trailing
/// separator except on a root such as `C:\`.
///
/// Done on the text, so it gives the same answer on every platform. A path Windows takes
/// verbatim (`\\?\` or `\\.\`) is left alone, because those are not normalised by Windows
/// either.
fn clean_windows_path(text: &str) -> String {
    if text.starts_with(r"\\?\") || text.starts_with(r"\\.\") {
        return text.to_owned();
    }
    let text = text.replace('/', r"\");

    // The part no `..` can climb out of: `C:\`, `\\server\share\`, `\`, `C:`, or nothing.
    let (root, rest) = if let Some(unc) = text.strip_prefix(r"\\") {
        let mut parts = unc.splitn(3, '\\');
        let server = parts.next().unwrap_or_default();
        let share = parts.next().unwrap_or_default();
        (
            format!(r"\\{server}\{share}\"),
            parts.next().unwrap_or_default().to_owned(),
        )
    } else if text.len() >= 2
        && text.as_bytes()[1] == b':'
        && text.as_bytes()[0].is_ascii_alphabetic()
    {
        let (drive, rest) = text.split_at(2);
        match rest.strip_prefix('\\') {
            Some(rest) => (format!(r"{drive}\"), rest.to_owned()),
            None => (drive.to_owned(), rest.to_owned()),
        }
    } else if let Some(rest) = text.strip_prefix('\\') {
        (r"\".to_owned(), rest.to_owned())
    } else {
        (String::new(), text.clone())
    };
    let rooted = root.ends_with('\\');

    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('\\') {
        match part {
            "" | "." => (),
            ".." => match parts.last() {
                Some(&last) if last != ".." => {
                    parts.pop();
                }
                // Above a root is the root.
                _ if rooted => (),
                _ => parts.push(".."),
            },
            part => parts.push(part),
        }
    }

    let path = root + &parts.join(r"\");
    if path.is_empty() {
        ".".to_owned()
    } else {
        path
    }
}

/// 64-bit FNV-1a: a hash that is the same in every build, which a pipe name has to be, since
/// nodes and commands from different builds have to find each other by it.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// How a node reaches other nodes.
///
/// Chooses the [iroh preset] used by [`Node::spawn`](crate::Node::spawn).
///
/// [iroh preset]: iroh::endpoint::presets
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkMode {
    /// Use n0's public relay servers and address lookup: nodes can reach each other
    /// across the internet without being on the same network.
    ///
    /// This is iroh's `presets::N0`.
    #[default]
    N0,
    /// Direct connections only: no relays and no address lookup (iroh's
    /// `presets::Minimal`). Nodes must already be reachable on the local machine
    /// or the LAN.
    ///
    /// This is what tests use, so they need neither the internet nor n0's servers.
    LocalOnly,
}

/// Settings shared by [`Node`](crate::Node) and [`Client`](crate::Client).
///
/// The CLI finds its local node through the same `Config` the daemon was started with,
/// so both agree on where the state and the socket live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Directory holding this node's state: its secret key and its network record.
    /// Created on first use.
    pub data_dir: PathBuf,
    /// The local socket the node serves, and the only thing the CLI connects to: a Unix
    /// domain socket on Unix, and a named pipe on Windows.
    pub socket_path: PathBuf,
    /// How this node reaches other nodes.
    pub network: NetworkMode,
    /// How long a code `noos invite` issued stays valid, and stays in the node's memory.
    ///
    /// [`DEFAULT_INVITE_TTL`], 10 minutes, unless a caller sets it. A test that wants an
    /// expired invite sets a short one here instead of waiting ten minutes for one.
    ///
    /// [`DEFAULT_INVITE_TTL`]: crate::DEFAULT_INVITE_TTL
    pub invite_ttl: Duration,
    /// How long this node waits for one member to take an announcement about a join, to
    /// take its leave, or to sync with it as the node starts.
    ///
    /// [`DEFAULT_ANNOUNCE_TIMEOUT`], 5 seconds, unless a caller sets it. It bounds one
    /// member, not the whole announcement: a node tells the members it has in parallel, so
    /// a network of ten unreachable members costs the same 5 seconds as one.
    ///
    /// [`DEFAULT_ANNOUNCE_TIMEOUT`]: crate::DEFAULT_ANNOUNCE_TIMEOUT
    pub announce_timeout: Duration,
    /// How long this node allows one join to take.
    ///
    /// [`DEFAULT_JOIN_LIMIT`], 30 seconds, unless a caller sets it. A test that wants a join
    /// to give up sets a short one rather than waiting half a minute for one to do it.
    ///
    /// Keep it above [`announce_timeout`](Self::announce_timeout) by enough to answer the
    /// join as well as tell the members about it: a limit that runs out during the
    /// announcements turns a join that was accepted into one reported as failed.
    ///
    /// [`DEFAULT_JOIN_LIMIT`]: crate::DEFAULT_JOIN_LIMIT
    pub join_limit: Duration,
    /// How long this node allows one ping to take.
    ///
    /// [`DEFAULT_PING_LIMIT`], 10 seconds, unless a caller sets it. It covers the dial and the
    /// answer together, so a member that is gone and a member that is stuck both end within it,
    /// and the node answers the command that asked which of them it waited out.
    ///
    /// A test that wants a ping to give up sets a short one here rather than waiting ten seconds
    /// for it to do it.
    ///
    /// [`DEFAULT_PING_LIMIT`]: crate::DEFAULT_PING_LIMIT
    pub ping_limit: Duration,
    /// How long this node holds a member connection nobody is using.
    ///
    /// [`DEFAULT_IDLE_LIMIT`], 30 seconds, unless a caller sets it. A connection is what makes a
    /// link reportable at all — a route is only something a live connection can say — so a node
    /// holds the one an answer arrived over, reuses it for the next ping or announcement to that
    /// member, and hangs up on it once nobody has used it for this long. Both sides hang up, so
    /// neither keeps a link the other has stopped reporting.
    ///
    /// A test that wants to watch a connection go away sets a short one here.
    ///
    /// [`DEFAULT_IDLE_LIMIT`]: crate::DEFAULT_IDLE_LIMIT
    pub idle_limit: Duration,
    /// The directory this node reads its system files inside, instead of `/`, when it reads
    /// its hardware as it starts: [`ENV_TEST_ROOT`], for tests. `None` reads the real ones.
    pub test_root: Option<PathBuf>,
    /// Where this node looks for the tools it reads its hardware with (`df`, `uname` and the
    /// like), as a `PATH`. `None` is this process's own `PATH` when the node starts.
    pub tool_path: Option<OsString>,
    /// Whether this node shares hardware with its members, on `noos/resources/1`.
    ///
    /// `true` unless a test turns it off, which makes the node stand in for a node on noos
    /// 0.1.0: one that neither answers nor dials that protocol, and is otherwise the same on
    /// the wire.
    pub share_hardware: bool,
    /// Whether this node shares the members removed from its network with its members, on
    /// `noos/removals/1`.
    ///
    /// `true` unless a test turns it off, which makes the node stand in for a node on noos
    /// 0.1.9: one that neither answers nor dials that protocol, so it never learns of a
    /// removal, and is otherwise the same on the wire.
    pub share_removals: bool,
    /// Whether this node shares its usage with its members, on `noos/usage/1`.
    ///
    /// `true` unless a test turns it off, which makes the node stand in for a node on noos
    /// 0.1.11 or earlier: one that neither answers nor dials that protocol, and is otherwise
    /// the same on the wire.
    pub share_usage: bool,
    /// Whether this node answers members that forward its exposed sockets, on
    /// `noos/forward/1`.
    ///
    /// `true` unless a test turns it off, which makes the node stand in for a node on noos
    /// 0.1.12 or earlier: one that doesn't answer that protocol, and is otherwise the same on
    /// the wire.
    pub share_sockets: bool,
    /// Whether this node gives the names it exposes to its members, and takes theirs, on
    /// `noos/services/1`.
    ///
    /// `true` unless a test turns it off, which makes the node stand in for a node on noos
    /// 0.1.15 or earlier: one that neither answers nor dials that protocol, and is otherwise the
    /// same on the wire. Unlike the other `share_` settings, it leaves
    /// [`post_quantum`](Self::post_quantum) on, as 0.1.15 has it.
    pub share_services: bool,
    /// Whether this node answers members that run commands on it, on `noos/run/1`.
    ///
    /// `true` unless a test turns it off, which makes the node stand in for a node on noos 0.1.15
    /// or earlier: one that doesn't answer that protocol, and is otherwise the same on the wire.
    /// Unlike the other `share_` settings, it leaves [`post_quantum`](Self::post_quantum) on,
    /// since 0.1.15 already agrees its keys with X25519MLKEM768.
    pub share_runs: bool,
    /// Whether this node has a name, gives it to its members, and takes theirs.
    ///
    /// `true` unless a test turns it off, which makes the node stand in for a node on noos 0.1.33
    /// or earlier: one that has no name, doesn't give one or take its members', and is otherwise
    /// the same on the wire. Like [`share_runs`](Self::share_runs), it leaves
    /// [`post_quantum`](Self::post_quantum) on, as 0.1.33 has it.
    pub share_names: bool,
    /// Whether this node knows its network's name, gives it to its members, and takes it from
    /// them, on a protocol of its own.
    ///
    /// `true` unless a test turns it off, which makes the node stand in for a node on noos 0.1.40
    /// or earlier: one that neither learns the network's name nor passes it on, and is otherwise
    /// the same on the wire. Like [`share_names`](Self::share_names), it leaves
    /// [`post_quantum`](Self::post_quantum) on, as 0.1.40 has it.
    pub share_network_name: bool,
    /// Whether this node gives its members when it exposed and unexposed each name, and takes
    /// theirs, so the name exposed last, wherever it was, is the one the network uses.
    ///
    /// `true` unless a test turns it off, which makes the node stand in for a node on noos 0.1.37
    /// or earlier: one that gives its names without those times, ignores the times its members
    /// give, and lists every node that exposes a name. Like [`share_runs`](Self::share_runs), it
    /// leaves [`post_quantum`](Self::post_quantum) on, as 0.1.37 has it.
    pub share_exposure_times: bool,
    /// The UDP port this node's endpoint binds, on IPv4 only.
    ///
    /// `None` unless a test sets one, which lets the system pick a port, on IPv4 and IPv6. A
    /// node's members dial it on the addresses they hold for it, so a test that stops a node
    /// and starts it again on the same port keeps it reachable by members that did not see it
    /// restart.
    pub bind_port: Option<u16>,
    /// Whether this node offers X25519MLKEM768, the post-quantum key exchange, on its
    /// connections, falling back to X25519 with a node that doesn't offer it.
    ///
    /// `true` unless a test turns it off, which makes the node stand in for a node on noos
    /// 0.1.14 or earlier: one that agrees its keys with X25519 alone, and is otherwise the same
    /// on the wire.
    ///
    /// Turning off any of the `share_` settings turns this off too: each stands in for a release
    /// from before X25519MLKEM768.
    pub post_quantum: bool,
    /// The file this node writes the key exchange of each of its connections to:
    /// [`ENV_TEST_KEY_EXCHANGES`], for tests. `None` writes nothing.
    pub key_exchange_log: Option<PathBuf>,
    /// How long a run started through this node's file tree keeps its directory once its command
    /// ended and none of its files is open: [`DEFAULT_RUN_KEEP`], or [`ENV_TEST_RUN_KEEP`] for
    /// tests.
    pub run_keep: Duration,
    /// The loopback TCP address this node also serves its 9P file tree on, from
    /// [`ENV_9P_ADDRESS`]. `None`, the default, serves it on no TCP address.
    pub tree_address: Option<TreeAddress>,
    /// The hostname this node takes its name from as it starts, instead of the machine's:
    /// [`ENV_TEST_HOSTNAME`], for tests. `None` reads the machine's hostname.
    ///
    /// Only a node whose owner hasn't set or cleared its name takes it from the hostname: see
    /// [`NodeName::from_hostname`](crate::NodeName::from_hostname).
    pub test_hostname: Option<String>,
    /// The time this node gives as when it exposed or unexposed a name, in milliseconds since the
    /// Unix epoch, instead of its clock's: for tests, which can't set the clock. `None`, the
    /// default, reads the clock.
    pub test_exposed_at: Option<u64>,
    /// The address this node counts up from to give each name in its network an address of its own
    /// on this device, for `noos dns`: [`DEFAULT_DNS_ADDRESSES`], `127.77.0.1`, or
    /// [`ENV_TEST_DNS_ADDRESSES`] for tests. See the `dns` module.
    pub dns_addresses: Ipv4Addr,
    /// The loopback address and port this node answers DNS queries on, over UDP and TCP, while
    /// `noos dns` is on: [`DnsAddress::default_on`] its platform, `127.0.0.1:53` on Windows and
    /// `127.0.0.1:5380` elsewhere, or [`ENV_DNS_ADDRESS`]. See
    /// the `dns` module.
    pub dns_address: DnsAddress,
}

/// A loopback address and port a node answers DNS queries on, as [`ENV_DNS_ADDRESS`] takes it:
/// `<HOST>:<PORT>`.
///
/// The same as a [`TreeAddress`]: `<HOST>` is `127.0.0.1`, `[::1]` or `localhost`, written just
/// so, and `<PORT>` is 1 to 65535, without leading zeros. It is shown as it was given, so
/// `localhost:5380` is shown as `localhost:5380`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsAddress {
    /// The address as it was given.
    text: String,
    /// The same address, which says what it stands for.
    tcp: TcpAddress,
}

impl FromStr for DnsAddress {
    type Err = Error;

    /// What [`TreeAddress`] takes; anything else is [`Error::InvalidDnsAddress`], with `value`
    /// as it was given.
    fn from_str(value: &str) -> Result<Self> {
        let invalid = || Error::InvalidDnsAddress {
            value: value.to_owned(),
        };
        if !["127.0.0.1:", "[::1]:", "localhost:"]
            .iter()
            .any(|host| value.starts_with(host))
        {
            return Err(invalid());
        }
        let tcp = format!("tcp:{value}").parse().map_err(|_| invalid())?;
        Ok(DnsAddress {
            text: value.to_owned(),
            tcp,
        })
    }
}

impl DnsAddress {
    /// The socket addresses it stands for, in the order to listen on them: `localhost` is
    /// 127.0.0.1, then `::1`, as for a [`TreeAddress`].
    pub fn socket_addrs(&self) -> Vec<SocketAddr> {
        self.tcp.socket_addrs()
    }

    /// Whether its host is `localhost`, which stands for more than one address.
    pub fn is_localhost(&self) -> bool {
        self.tcp.is_localhost()
    }

    /// Where a node on `platform` answers DNS queries without [`ENV_DNS_ADDRESS`]: `127.0.0.1:53`
    /// on Windows, which sends lookups to port 53 only, so `noos dns setup` can send the lookups
    /// of `.noos` names there, and `127.0.0.1:5380` on Linux and macOS, as `<HOST>:<PORT>` takes
    /// them.
    ///
    /// [`DnsAddress::default`] is this for [`Platform::CURRENT`], and a config takes its own
    /// platform's: [`Config::new`] this build's, and [`Config::from_vars_on`] the one it is given,
    /// when [`ENV_DNS_ADDRESS`] is unset or empty.
    pub fn default_on(platform: Platform) -> DnsAddress {
        let text = match platform {
            Platform::Windows => "127.0.0.1:53",
            Platform::Linux | Platform::MacOs => "127.0.0.1:5380",
        };
        text.parse().expect("a DNS address")
    }
}

impl Default for DnsAddress {
    /// Where a node on this platform answers DNS queries without [`ENV_DNS_ADDRESS`]:
    /// [`DnsAddress::default_on`] for [`Platform::CURRENT`].
    fn default() -> Self {
        DnsAddress::default_on(Platform::CURRENT)
    }
}

impl fmt::Display for DnsAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// A loopback TCP address a node serves its 9P file tree on, as [`ENV_9P_ADDRESS`] takes it:
/// `<HOST>:<PORT>`.
///
/// `<HOST>` is `127.0.0.1`, `[::1]` or `localhost`, written just so, and `<PORT>` is 1 to 65535,
/// without leading zeros, as a [`TcpAddress`]'s port. It is shown as it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeAddress {
    /// The address as it was given.
    text: String,
    /// The same address, which says what it stands for.
    tcp: TcpAddress,
}

impl FromStr for TreeAddress {
    type Err = Error;

    /// Anything else is [`Error::InvalidTreeAddress`].
    fn from_str(value: &str) -> Result<Self> {
        let invalid = || Error::InvalidTreeAddress {
            value: value.to_owned(),
        };
        if !["127.0.0.1:", "[::1]:", "localhost:"]
            .iter()
            .any(|host| value.starts_with(host))
        {
            return Err(invalid());
        }
        let tcp = format!("tcp:{value}").parse().map_err(|_| invalid())?;
        Ok(TreeAddress {
            text: value.to_owned(),
            tcp,
        })
    }
}

impl TreeAddress {
    /// The socket addresses it stands for, in the order to listen on them: `localhost` is
    /// 127.0.0.1, then `::1`.
    pub fn socket_addrs(&self) -> Vec<SocketAddr> {
        self.tcp.socket_addrs()
    }

    /// Whether its host is `localhost`, which stands for more than one address.
    pub fn is_localhost(&self) -> bool {
        self.tcp.is_localhost()
    }
}

impl fmt::Display for TreeAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl Config {
    /// A config with `data_dir` as its only setting.
    ///
    /// The socket is `<data_dir>/noos.sock` (a named pipe named after `data_dir` on Windows),
    /// the network mode is [`NetworkMode::N0`], an
    /// invite code lasts [`DEFAULT_INVITE_TTL`], a member is waited for
    /// [`DEFAULT_ANNOUNCE_TIMEOUT`], a join gets [`DEFAULT_JOIN_LIMIT`], a ping gets
    /// [`DEFAULT_PING_LIMIT`] and an unused member connection is held for [`DEFAULT_IDLE_LIMIT`].
    ///
    /// [`DEFAULT_INVITE_TTL`]: crate::DEFAULT_INVITE_TTL
    /// [`DEFAULT_ANNOUNCE_TIMEOUT`]: crate::DEFAULT_ANNOUNCE_TIMEOUT
    /// [`DEFAULT_JOIN_LIMIT`]: crate::DEFAULT_JOIN_LIMIT
    /// [`DEFAULT_PING_LIMIT`]: crate::DEFAULT_PING_LIMIT
    /// [`DEFAULT_IDLE_LIMIT`]: crate::DEFAULT_IDLE_LIMIT
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self::new_on(Platform::CURRENT, data_dir.into())
    }

    /// [`Config::new`], with `platform`'s local socket.
    fn new_on(platform: Platform, data_dir: PathBuf) -> Self {
        Self {
            socket_path: platform.socket_path(&data_dir),
            data_dir,
            network: NetworkMode::default(),
            invite_ttl: DEFAULT_INVITE_TTL,
            announce_timeout: DEFAULT_ANNOUNCE_TIMEOUT,
            join_limit: DEFAULT_JOIN_LIMIT,
            ping_limit: DEFAULT_PING_LIMIT,
            idle_limit: DEFAULT_IDLE_LIMIT,
            test_root: None,
            tool_path: None,
            share_hardware: true,
            share_removals: true,
            share_usage: true,
            share_sockets: true,
            share_services: true,
            share_runs: true,
            share_names: true,
            share_network_name: true,
            share_exposure_times: true,
            bind_port: None,
            post_quantum: true,
            key_exchange_log: None,
            tree_address: None,
            run_keep: DEFAULT_RUN_KEEP,
            test_hostname: None,
            test_exposed_at: None,
            dns_addresses: DEFAULT_DNS_ADDRESSES,
            dns_address: DnsAddress::default_on(platform),
        }
    }

    /// The config the environment describes.
    ///
    /// - [`ENV_HOME`]: the data directory. Unset (or empty) means
    ///   `$XDG_DATA_HOME/noos`, and if that is unset `$HOME/.local/share/noos`, or
    ///   `$HOME/Library/Application Support/noos` on macOS.
    /// - [`ENV_NETWORK`]: `local` for [`NetworkMode::LocalOnly`], unset for
    ///   [`NetworkMode::N0`], anything else is [`Error::InvalidNetworkMode`].
    /// - [`ENV_9P_ADDRESS`]: [`Config::tree_address`]. Unset (or empty) is `None`, and anything
    ///   but a [`TreeAddress`] is [`Error::InvalidTreeAddress`].
    /// - [`ENV_TEST_ROOT`]: [`Config::test_root`], for tests. Unset (or empty) is `None`.
    /// - [`ENV_TEST_KEY_EXCHANGES`]: [`Config::key_exchange_log`], for tests. Unset (or empty)
    ///   is `None`.
    /// - [`ENV_TEST_RUN_KEEP`]: [`Config::run_keep`] in whole seconds, for tests. Unset (or empty)
    ///   is [`DEFAULT_RUN_KEEP`], and anything else is [`Error::InvalidRunKeep`].
    /// - [`ENV_TEST_HOSTNAME`]: [`Config::test_hostname`], as it is, for tests. Unset (or empty) is
    ///   `None`.
    /// - [`ENV_TEST_DNS_ADDRESSES`]: [`Config::dns_addresses`], for tests. Unset (or empty) is
    ///   [`DEFAULT_DNS_ADDRESSES`], and anything but an IPv4 loopback address, written as four
    ///   decimal numbers such as `127.0.0.1`, is [`Error::InvalidDnsAddresses`].
    /// - [`ENV_DNS_ADDRESS`]: [`Config::dns_address`]. Unset (or empty) is
    ///   [`DnsAddress::default_on`] `platform`, `127.0.0.1:53` on Windows and `127.0.0.1:5380`
    ///   elsewhere, and anything but a [`DnsAddress`] is
    ///   [`Error::InvalidDnsAddress`].
    ///
    /// Nothing is created or checked here: it is paths and a mode only, and
    /// [`Node::spawn`](crate::Node::spawn) is what creates the directory.
    ///
    /// [`Error::InvalidNetworkMode`]: crate::Error::InvalidNetworkMode
    /// [`Error::InvalidTreeAddress`]: crate::Error::InvalidTreeAddress
    /// [`Error::InvalidRunKeep`]: crate::Error::InvalidRunKeep
    pub fn from_env() -> Result<Config> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// [`Config::from_env`], reading the environment through `var` instead of the
    /// process environment.
    ///
    /// `var(name)` returns the variable's value, or `None` when it is unset; an
    /// empty value counts as unset. [`Config::from_env`] is this with the real
    /// process environment, and calling it with your own lookup is how a test
    /// checks the rules without mutating the environment it shares with every
    /// other test.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Config> {
        Self::from_vars_on(Platform::CURRENT, var)
    }

    /// [`Config::from_vars`], following `platform`'s rules rather than this build's.
    pub fn from_vars_on(
        platform: Platform,
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<Config> {
        let data_dir = match value(&var, ENV_HOME) {
            Some(dir) => platform.data_dir(&dir),
            None => default_data_dir(platform, &var)?,
        };

        let network = match value(&var, ENV_NETWORK) {
            Some(value) if value == NETWORK_LOCAL => NetworkMode::LocalOnly,
            Some(value) => return Err(Error::InvalidNetworkMode { value }),
            None => NetworkMode::default(),
        };

        let tree_address = value(&var, ENV_9P_ADDRESS)
            .map(|value| value.parse())
            .transpose()?;

        let test_root = value(&var, ENV_TEST_ROOT).map(PathBuf::from);
        let key_exchange_log = value(&var, ENV_TEST_KEY_EXCHANGES).map(PathBuf::from);
        let test_hostname = value(&var, ENV_TEST_HOSTNAME);
        let run_keep = match value(&var, ENV_TEST_RUN_KEEP) {
            None => DEFAULT_RUN_KEEP,
            Some(value) => match whole_seconds(&value) {
                Some(keep) => keep,
                None => return Err(Error::InvalidRunKeep { value }),
            },
        };
        let dns_addresses = match value(&var, ENV_TEST_DNS_ADDRESSES) {
            None => DEFAULT_DNS_ADDRESSES,
            Some(value) => match value.parse::<Ipv4Addr>() {
                Ok(address) if address.is_loopback() => address,
                _ => return Err(Error::InvalidDnsAddresses { value }),
            },
        };
        let dns_address = match value(&var, ENV_DNS_ADDRESS) {
            None => DnsAddress::default_on(platform),
            Some(value) => value.parse()?,
        };

        Ok(Config {
            network,
            test_root,
            key_exchange_log,
            test_hostname,
            tree_address,
            run_keep,
            dns_addresses,
            dns_address,
            ..Config::new_on(platform, data_dir)
        })
    }

    /// Path of this node's ed25519 secret key, `<data_dir>/secret.key`.
    ///
    /// Written with mode `0600` (owner read/write only) so no other user on the
    /// machine can read it. Its absence means the node has not run yet.
    pub fn secret_key_path(&self) -> PathBuf {
        self.data_dir.join("secret.key")
    }

    /// Path of this node's network record, `<data_dir>/network.json`.
    ///
    /// It holds the [`NetworkId`](crate::NetworkId) this node belongs to and one entry
    /// per other member: its node ID and the addresses it was last reachable on. Those
    /// addresses are the point of the file: a member has to be dialable from what this
    /// node stored, because there is often no lookup service to ask, which is exactly
    /// [`NetworkMode::LocalOnly`].
    ///
    /// JSON, with a `version` naming the shape of the file so that a later shape — the
    /// generations and removal markers member-list merging needs — is refused by name
    /// instead of misread as an empty member list. Mode `0600`, like the secret key: it
    /// says who this node trusts.
    ///
    /// Its absence means the node is in no network, and a node does not create it until
    /// it actually has a network. [`Node::spawn`](crate::Node::spawn) reads it once, and a
    /// change to the record is written back here.
    ///
    /// [`NetworkMode::LocalOnly`]: crate::NetworkMode::LocalOnly
    /// [`Node::spawn`]: crate::Node::spawn
    pub fn network_path(&self) -> PathBuf {
        self.data_dir.join("network.json")
    }

    /// Path of the hardware this node last received from each member,
    /// `<data_dir>/resources.json`.
    ///
    /// Kept so a member that cannot be reached is still reported with the hardware it last
    /// gave, across restarts of this node. JSON, mode `0600`. Its absence means this node has
    /// received nobody's hardware.
    pub fn resources_path(&self) -> PathBuf {
        self.data_dir.join("resources.json")
    }

    /// Path of the sockets this node offers its members, `<data_dir>/exposed.json`.
    ///
    /// Each name `noos expose` gave, with the absolute path of its socket. Kept so the names
    /// survive a restart; leaving or joining a network doesn't change them. JSON, mode `0600`.
    /// Its absence means nothing is exposed.
    pub fn exposed_path(&self) -> PathBuf {
        self.data_dir.join("exposed.json")
    }

    /// Path of the names each member last gave this node, `<data_dir>/services.json`.
    ///
    /// Kept so a member that cannot be reached is still listed with the names it last gave,
    /// across restarts of this node. Names only: a member never gives the paths or addresses
    /// behind them. JSON, mode `0600`. Its absence means no member has given any.
    pub fn services_path(&self) -> PathBuf {
        self.data_dir.join("services.json")
    }

    /// Path of this node's DNS state, `<data_dir>/dns.json`.
    ///
    /// Whether this node serves the network's services on addresses of their own (`noos dns`),
    /// and each name it has learned with the address it took, so both are kept across restarts
    /// and a name keeps its address for good: see the `dns` module. JSON, mode `0600`. Its
    /// absence means DNS is off and no name has taken an address.
    pub fn dns_path(&self) -> PathBuf {
        self.data_dir.join("dns.json")
    }

    /// Path of the members this node lets run commands on it, `<data_dir>/accept-runs.json`.
    ///
    /// Each node ID `noos accept-runs add` gave, until `noos accept-runs remove` takes it out or
    /// that member leaves or is removed from the network. JSON, mode `0600`. Its absence means no
    /// member may run commands on this node.
    pub fn accept_runs_path(&self) -> PathBuf {
        self.data_dir.join("accept-runs.json")
    }

    /// Path of this node's name, `<data_dir>/name.json`.
    ///
    /// The name its owner set with `noos name <NAME>`, or the mark that its owner cleared it with
    /// `noos name --clear`, so the name stays across restarts and the hostname doesn't come back.
    /// JSON, mode `0600`. Its absence means the owner never set or cleared one, and the node takes
    /// its name from its hostname as it starts: see
    /// [`NodeName::from_hostname`](crate::NodeName::from_hostname).
    pub fn name_path(&self) -> PathBuf {
        self.data_dir.join("name.json")
    }

    /// Path of the record of the commands members ran on this node, `<data_dir>/runs.log`.
    ///
    /// One line for each run this node refused, started, or saw end. Appended to, never shortened
    /// or deleted, and readable and writable only by the user the node runs as.
    pub fn runs_log_path(&self) -> PathBuf {
        self.data_dir.join("runs.log")
    }

    /// Path of the folder that holds the copies `noos run --here` runs commands in on this node,
    /// and the changes a run on a member brings back while they come, `<data_dir>/runs`.
    ///
    /// Each copy or set of changes is a folder in it, deleted once the run is over. Readable only
    /// by the user the node runs as: mode `0700`, or an access list of that user alone on Windows.
    pub fn runs_path(&self) -> PathBuf {
        self.data_dir.join("runs")
    }

    /// Path of the socket a node on Linux or macOS serves its 9P file tree on,
    /// `<data_dir>/noos.9p`.
    ///
    /// A Unix socket, mode `0600`, there while the node runs: see the `tree` module. A node on
    /// Windows serves no tree here, only on [`tree_address`](Self::tree_address) when it has one,
    /// so nothing is ever at this path there.
    pub fn tree_path(&self) -> PathBuf {
        self.data_dir.join("noos.9p")
    }

    /// Path of the token a client attaches to the tree on a TCP address with,
    /// `<data_dir>/9p-token`.
    ///
    /// 32 lowercase hex characters and a newline, new each time a node with a tree address
    /// starts, readable only by the user the node runs as, and there only while such a node runs.
    pub fn tree_token_path(&self) -> PathBuf {
        self.data_dir.join("9p-token")
    }

    /// Create the data directory if it is not there, with mode `0700`.
    ///
    /// Only this user may read it, because it holds the node's secret key.
    /// [`Node::spawn`](crate::Node::spawn) does this itself; a caller that wants to
    /// write something into the directory first, such as the CLI writing its
    /// [`log_path`] before a daemon starts, does it here rather than inventing its own
    /// mode.
    ///
    /// [`log_path`]: Self::log_path
    /// [`Node::spawn`]: crate::Node::spawn
    pub fn create_data_dir(&self) -> Result<()> {
        create_data_dir(&self.data_dir)
    }

    /// Path of the log an auto-started daemon writes to, `<data_dir>/node.log`.
    ///
    /// A node started in the background has no terminal, so its output goes here. It
    /// is appended to, never truncated, and it is where `Error::DaemonFailedToStart`
    /// sends you.
    ///
    /// [`Error::DaemonFailedToStart`]: crate::Error::DaemonFailedToStart
    pub fn log_path(&self) -> PathBuf {
        self.data_dir.join("node.log")
    }

    /// Open [`log_path`](Self::log_path) to append to, creating it if it is not there.
    ///
    /// The data directory has to exist: [`create_data_dir`](Self::create_data_dir) first. On
    /// Windows a new log is private to this user, like the secret key, because a folder's
    /// access list there is not the data directory's own when `NOOS_HOME` names a folder
    /// other users can read.
    pub fn open_log(&self) -> Result<std::fs::File> {
        crate::fs::open_log(&self.log_path())
    }

    /// Open [`log_path`](Self::log_path) to append to, creating it if it is not there, and keep
    /// it private to the user the node runs as: mode `0600` on Linux and macOS, given that mode
    /// if the log has another, as [`runs_log_path`](Self::runs_log_path)'s is; on Windows an
    /// access list of this user alone, as [`open_log`](Self::open_log) gives a new log.
    pub fn open_private_log(&self) -> Result<std::fs::File> {
        crate::fs::open_private_append(&self.log_path())
    }

    /// Path of the lock that says which node owns this data directory,
    /// `<data_dir>/node.lock`.
    ///
    /// [`Node::spawn`](crate::Node::spawn) holds it for as long as the node runs, so a
    /// second node in the same directory fails with [`Error::AlreadyRunning`] instead
    /// of sharing one key and one socket. A live node is therefore one that holds this
    /// lock: a [`socket_path`](Self::socket_path) that exists while the lock is free is
    /// only a leftover file.
    ///
    /// [`Error::AlreadyRunning`]: crate::Error::AlreadyRunning
    pub fn lock_path(&self) -> PathBuf {
        self.data_dir.join("node.lock")
    }
}

/// The data directory to use when `NOOS_HOME` is unset.
fn default_data_dir(platform: Platform, var: &impl Fn(&str) -> Option<String>) -> Result<PathBuf> {
    let missing = Error::MissingDataDir { platform };

    if platform == Platform::Windows {
        let local = value(var, "LOCALAPPDATA").ok_or(missing)?;
        return Ok(platform.data_dir(&format!(r"{local}\noos")));
    }

    if let Some(xdg) = value(var, "XDG_DATA_HOME") {
        return Ok(PathBuf::from(xdg).join("noos"));
    }

    let home = value(var, "HOME").ok_or(missing)?;
    // XDG on Linux and the usual app-support folder on macOS.
    let rel: &str = if platform == Platform::MacOs {
        "Library/Application Support/noos"
    } else {
        ".local/share/noos"
    };
    Ok(PathBuf::from(home).join(rel))
}

/// A variable's value, with an empty value counting as unset.
fn value(var: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    var(name).filter(|v| !v.is_empty())
}

/// `text` as a whole number of seconds, in decimal digits alone, or `None`.
fn whole_seconds(text: &str) -> Option<Duration> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().map(Duration::from_secs)
}

/// Create `path` and its parents with mode `0700`: no group and no other user may read
/// what is inside.
#[cfg(unix)]
fn create_data_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)
        .map_err(Error::Io)
}

/// The same on Windows: the folder gets an access list that lets in this user only, and that
/// what is created in it inherits. See [`crate::win`].
#[cfg(windows)]
fn create_data_dir(path: &Path) -> Result<()> {
    noos_sys::windows::create_dir(path).map_err(Error::Io)
}
