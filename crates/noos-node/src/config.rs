use std::{
    collections::BTreeSet,
    ffi::OsString,
    fmt,
    net::Ipv4Addr,
    ops::Deref,
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

use crate::{Error, Result, TcpAddress, TestHold, TestIdle};

pub const ENV_HOME: &str = "NOOS_HOME";

pub const ENV_NETWORK: &str = "NOOS_NETWORK";

pub const ENV_9P_ADDRESS: &str = "NOOS_9P_ADDRESS";

pub const ENV_DNS_ADDRESS: &str = "NOOS_DNS_ADDRESS";

pub const ENV_TEST_ROOT: &str = "NOOS_TEST_ROOT";

pub const ENV_TEST_KEY_EXCHANGES: &str = "NOOS_TEST_KEY_EXCHANGES";

pub const ENV_TEST_RUN_KEEP: &str = "NOOS_TEST_RUN_KEEP";

pub const ENV_TEST_HOSTNAME: &str = "NOOS_TEST_HOSTNAME";

pub const ENV_TEST_DNS_ADDRESSES: &str = "NOOS_TEST_DNS_ADDRESSES";

pub const ENV_TEST_NETWORK_NAME_HOLD: &str = "NOOS_TEST_NETWORK_NAME_HOLD";

pub const DEFAULT_DNS_ADDRESSES: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

pub const DEFAULT_RUN_KEEP: Duration = Duration::from_secs(60);

pub const NETWORK_LOCAL: &str = "local";

pub const DEFAULT_INVITE_TTL: Duration = Duration::from_mins(10);

pub const DEFAULT_ANNOUNCE_TIMEOUT: Duration = Duration::from_secs(5);

pub const DEFAULT_JOIN_LIMIT: Duration = Duration::from_secs(30);

pub const DEFAULT_PING_LIMIT: Duration = Duration::from_secs(10);

pub const DEFAULT_IDLE_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    pub const CURRENT: Platform = if cfg!(windows) {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::MacOs
    } else {
        Platform::Linux
    };

    #[must_use]
    pub fn default_dir_vars(self) -> &'static str {
        match self {
            Platform::Linux | Platform::MacOs => "XDG_DATA_HOME or HOME",
            Platform::Windows => "LOCALAPPDATA",
        }
    }

    fn data_dir(self, text: &str) -> PathBuf {
        match self {
            Platform::Linux | Platform::MacOs => PathBuf::from(text),
            Platform::Windows => {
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

fn clean_windows_path(text: &str) -> String {
    if text.starts_with(r"\\?\") || text.starts_with(r"\\.\") {
        return text.to_owned();
    }
    let text = text.replace('/', r"\");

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

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkMode {
    #[default]
    N0,
    LocalOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Shared {
    Hardware,
    Removals,
    Usage,
    Sockets,
    Services,
    Runs,
    Names,
    NetworkName,
    ExposureTimes,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub socket_path: PathBuf,
    pub network: NetworkMode,
    pub invite_ttl: Duration,
    pub announce_timeout: Duration,
    pub join_limit: Duration,
    pub ping_limit: Duration,
    pub idle_limit: Duration,
    pub test_root: Option<PathBuf>,
    pub tool_path: Option<OsString>,
    pub withheld: BTreeSet<Shared>,
    pub bind_port: Option<u16>,
    pub post_quantum: bool,
    pub key_exchange_log: Option<PathBuf>,
    pub run_keep: Duration,
    pub tree_address: Option<TreeAddress>,
    pub test_hostname: Option<String>,
    pub test_exposed_at: Option<u64>,
    pub test_names_answer_hold: Option<TestHold>,
    pub test_names_message_hold: Option<TestHold>,
    pub test_names_idle: Option<TestIdle>,
    pub dns_addresses: Ipv4Addr,
    pub dns_address: DnsAddress,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalTcp {
    text: String,
    tcp: TcpAddress,
}

impl LocalTcp {
    fn parse(value: &str) -> Option<LocalTcp> {
        if !["127.0.0.1:", "[::1]:", "localhost:"]
            .iter()
            .any(|host| value.starts_with(host))
        {
            return None;
        }
        let tcp = format!("tcp:{value}").parse().ok()?;
        Some(LocalTcp {
            text: value.to_owned(),
            tcp,
        })
    }
}

impl fmt::Display for LocalTcp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsAddress(LocalTcp);

impl FromStr for DnsAddress {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        LocalTcp::parse(value)
            .map(DnsAddress)
            .ok_or_else(|| Error::InvalidDnsAddress {
                value: value.to_owned(),
            })
    }
}

impl Deref for DnsAddress {
    type Target = TcpAddress;

    fn deref(&self) -> &TcpAddress {
        &self.0.tcp
    }
}

impl DnsAddress {
    #[must_use]
    pub fn default_on(platform: Platform) -> DnsAddress {
        let text = match platform {
            Platform::Windows => "127.0.0.1:53",
            Platform::Linux | Platform::MacOs => "127.0.0.1:5380",
        };
        text.parse().expect("a DNS address")
    }
}

impl Default for DnsAddress {
    fn default() -> Self {
        DnsAddress::default_on(Platform::CURRENT)
    }
}

impl fmt::Display for DnsAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeAddress(LocalTcp);

impl FromStr for TreeAddress {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        LocalTcp::parse(value)
            .map(TreeAddress)
            .ok_or_else(|| Error::InvalidTreeAddress {
                value: value.to_owned(),
            })
    }
}

impl Deref for TreeAddress {
    type Target = TcpAddress;

    fn deref(&self) -> &TcpAddress {
        &self.0.tcp
    }
}

impl fmt::Display for TreeAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Config {
    #[must_use]
    pub fn shares(&self, shared: Shared) -> bool {
        !self.withheld.contains(&shared)
    }

    pub fn withhold(&mut self, shared: Shared) {
        self.withheld.insert(shared);
    }

    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self::new_on(Platform::CURRENT, data_dir.into())
    }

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
            withheld: BTreeSet::new(),
            bind_port: None,
            post_quantum: true,
            key_exchange_log: None,
            tree_address: None,
            run_keep: DEFAULT_RUN_KEEP,
            test_hostname: None,
            test_exposed_at: None,
            test_names_answer_hold: None,
            test_names_message_hold: None,
            test_names_idle: None,
            dns_addresses: DEFAULT_DNS_ADDRESSES,
            dns_address: DnsAddress::default_on(platform),
        }
    }

    pub fn from_env() -> Result<Config> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Config> {
        Self::from_vars_on(Platform::CURRENT, var)
    }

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
            run_keep,
            tree_address,
            test_hostname,
            dns_addresses,
            dns_address,
            ..Config::new_on(platform, data_dir)
        })
    }

    #[must_use]
    pub fn secret_key_path(&self) -> PathBuf {
        self.data_dir.join("secret.key")
    }

    #[must_use]
    pub fn network_path(&self) -> PathBuf {
        self.data_dir.join("network.json")
    }

    #[must_use]
    pub fn resources_path(&self) -> PathBuf {
        self.data_dir.join("resources.json")
    }

    #[must_use]
    pub fn exposed_path(&self) -> PathBuf {
        self.data_dir.join("exposed.json")
    }

    #[must_use]
    pub fn services_path(&self) -> PathBuf {
        self.data_dir.join("services.json")
    }

    #[must_use]
    pub fn dns_path(&self) -> PathBuf {
        self.data_dir.join("dns.json")
    }

    #[must_use]
    pub fn accept_runs_path(&self) -> PathBuf {
        self.data_dir.join("accept-runs.json")
    }

    #[must_use]
    pub fn name_path(&self) -> PathBuf {
        self.data_dir.join("name.json")
    }

    #[must_use]
    pub fn runs_log_path(&self) -> PathBuf {
        self.data_dir.join("runs.log")
    }

    #[must_use]
    pub fn runs_path(&self) -> PathBuf {
        self.data_dir.join("runs")
    }

    #[must_use]
    pub fn tree_path(&self) -> PathBuf {
        self.data_dir.join("noos.9p")
    }

    #[must_use]
    pub fn tree_token_path(&self) -> PathBuf {
        self.data_dir.join("9p-token")
    }

    pub fn create_data_dir(&self) -> Result<()> {
        create_data_dir(&self.data_dir)
    }

    #[must_use]
    pub fn log_path(&self) -> PathBuf {
        self.data_dir.join("node.log")
    }

    pub fn open_log(&self) -> Result<std::fs::File> {
        crate::fs::open_log(&self.log_path())
    }

    pub fn open_private_log(&self) -> Result<std::fs::File> {
        crate::fs::open_private_append(&self.log_path())
    }

    #[must_use]
    pub fn lock_path(&self) -> PathBuf {
        self.data_dir.join("node.lock")
    }
}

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
    let rel: &str = if platform == Platform::MacOs {
        "Library/Application Support/noos"
    } else {
        ".local/share/noos"
    };
    Ok(PathBuf::from(home).join(rel))
}

pub(crate) fn network_name_hold(var: impl Fn(&str) -> Option<String>) -> Result<Option<usize>> {
    let Some(value) = value(&var, ENV_TEST_NETWORK_NAME_HOLD) else {
        return Ok(None);
    };
    match value.parse::<usize>() {
        Ok(network) if network > 0 && value.bytes().all(|b| b.is_ascii_digit()) => {
            Ok(Some(network))
        }
        _ => Err(Error::InvalidNetworkNameHold { value }),
    }
}

fn value(var: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    var(name).filter(|v| !v.is_empty())
}

fn whole_seconds(text: &str) -> Option<Duration> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().map(Duration::from_secs)
}

#[cfg(unix)]
fn create_data_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)
        .map_err(Error::Io)
}

#[cfg(windows)]
fn create_data_dir(path: &Path) -> Result<()> {
    noos_sys::windows::create_dir(path).map_err(Error::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hold_of(value: Option<&str>) -> Result<Option<usize>> {
        network_name_hold(|name| {
            assert_eq!(name, ENV_TEST_NETWORK_NAME_HOLD);
            value.map(str::to_owned)
        })
    }

    #[test]
    fn the_network_name_hold_is_the_number_of_a_network_from_1() {
        assert_eq!(hold_of(None).expect("unset"), None);
        assert_eq!(hold_of(Some("")).expect("empty"), None);
        assert_eq!(hold_of(Some("1")).expect("one"), Some(1));
        assert_eq!(hold_of(Some("2")).expect("two"), Some(2));
        for value in ["0", "-1", "+2", " 2", "two", "1.5"] {
            let err = hold_of(Some(value)).expect_err(value);
            assert_eq!(
                err.to_string(),
                format!(
                    "NOOS_TEST_NETWORK_NAME_HOLD is '{value}'; it takes the number of a network \
                     this node has been in since it started, counted from 1"
                )
            );
        }
    }
}
