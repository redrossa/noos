//! Where a node's state comes from before it runs: `NOOS_HOME`, `NOOS_NETWORK`,
//! `NOOS_9P_ADDRESS` and `NOOS_DNS_ADDRESS`.
//!
//! [`noos_node::Config::from_vars`] is [`noos_node::Config::from_env`] with the
//! variable lookup supplied by the caller, so these tests never touch the process
//! environment they share with every other test.

use std::path::PathBuf;

use std::time::Duration;

use std::net::Ipv4Addr;

use noos_node::{
    Config, DEFAULT_DNS_ADDRESSES, DEFAULT_RUN_KEEP, DnsAddress, ENV_9P_ADDRESS, ENV_DNS_ADDRESS,
    ENV_HOME, ENV_NETWORK, ENV_TEST_DNS_ADDRESSES, ENV_TEST_HOSTNAME, ENV_TEST_RUN_KEEP, Error,
    NetworkMode, Platform,
};

/// A variable lookup over a fixed set of variables.
///
/// A variable set to `""` is present but empty, which is how a real environment can
/// spell "unset".
fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let owned: Vec<(String, String)> = pairs
        .iter()
        .map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect();

    move |name: &str| {
        owned
            .iter()
            .find(|(got, _)| got == name)
            .map(|(_, value)| value.clone())
    }
}

// Unix paths, joined the way this platform joins them.
#[cfg(unix)]
#[test]
fn noos_home_sets_the_data_dir() {
    let config = Config::from_vars(vars(&[
        (ENV_HOME, "/srv/noos-home"),
        (ENV_NETWORK, "local"),
    ]))
    .expect("NOOS_HOME names the data directory");

    assert_eq!(config.data_dir, PathBuf::from("/srv/noos-home"));
    assert_eq!(config.network, NetworkMode::LocalOnly);

    // Everything the node keeps lives under it.
    assert_eq!(
        config.socket_path,
        PathBuf::from("/srv/noos-home/noos.sock")
    );
    assert_eq!(
        config.secret_key_path(),
        PathBuf::from("/srv/noos-home/secret.key")
    );
    assert_eq!(
        config.network_path(),
        PathBuf::from("/srv/noos-home/network.json")
    );
}

// Unix paths, joined the way this platform joins them.
#[cfg(unix)]
#[test]
fn xdg_data_home_is_the_default_when_noos_home_is_unset() {
    let config = Config::from_vars(vars(&[
        (ENV_HOME, ""),
        ("XDG_DATA_HOME", "/srv/data"),
        ("HOME", "/home/tester"),
    ]))
    .expect("an empty NOOS_HOME counts as unset");

    assert_eq!(config.data_dir, PathBuf::from("/srv/data/noos"));
}

// Unix paths, joined the way this platform joins them.
#[cfg(unix)]
#[test]
fn home_dir_is_the_default_when_neither_xdg_nor_noos_home_is_set() {
    let config =
        Config::from_vars(vars(&[("HOME", "/home/tester")])).expect("HOME is the last default");

    // The usual per-user data location for this OS.
    let expected = if cfg!(target_os = "macos") {
        "/home/tester/Library/Application Support/noos"
    } else {
        "/home/tester/.local/share/noos"
    };
    assert_eq!(config.data_dir, PathBuf::from(expected));
}

#[test]
fn no_home_dir_at_all_is_reported() {
    let err =
        Config::from_vars(vars(&[])).expect_err("nothing here says where state may be written");

    assert!(matches!(err, Error::MissingDataDir { .. }), "{err:?}");
}

#[test]
fn network_mode_local_is_local_only() {
    let config = Config::from_vars(vars(&[
        (ENV_HOME, "/srv/noos-home"),
        (ENV_NETWORK, "local"),
    ]))
    .expect("NOOS_NETWORK=local");

    assert_eq!(config.network, NetworkMode::LocalOnly);
}

#[test]
fn network_mode_unset_is_n0() {
    let cases: [&[(&str, &str)]; 2] = [
        &[(ENV_HOME, "/srv/noos-home")],
        &[(ENV_HOME, "/srv/noos-home"), (ENV_NETWORK, "")],
    ];
    for pairs in cases {
        let config = Config::from_vars(vars(pairs)).expect("unset NOOS_NETWORK");
        assert_eq!(config.network, NetworkMode::N0, "{pairs:?}");
    }
}

#[test]
fn an_unrecognized_network_mode_is_reported() {
    // Everything but `local`, including the mode that unset already means.
    for value in ["n0", "N0", "LOCAL", "local-only", "lan", "none"] {
        let err = Config::from_vars(vars(&[(ENV_HOME, "/srv/noos-home"), (ENV_NETWORK, value)]))
            .expect_err("{value} is not a network mode");

        match err {
            Error::InvalidNetworkMode { value: got } => assert_eq!(got, value),
            other => panic!("expected InvalidNetworkMode for {value:?}, got {other:?}"),
        }
    }
}

/// `NOOS_9P_ADDRESS` takes `<HOST>:<PORT>` with a loopback host, shown as it was given, and
/// unset or empty is no address.
#[test]
fn a_tree_address_is_a_loopback_host_and_port() {
    for (value, addrs) in [
        ("127.0.0.1:5640", &["127.0.0.1:5640"][..]),
        ("[::1]:1", &["[::1]:1"]),
        ("localhost:65535", &["127.0.0.1:65535", "[::1]:65535"]),
    ] {
        let config = Config::from_vars(vars(&[
            (ENV_HOME, "/srv/noos-home"),
            (ENV_9P_ADDRESS, value),
        ]))
        .expect("a loopback address");
        let address = config.tree_address.expect("an address");
        assert_eq!(address.to_string(), value);
        let expected: Vec<std::net::SocketAddr> =
            addrs.iter().map(|addr| addr.parse().unwrap()).collect();
        assert_eq!(address.socket_addrs(), expected);
    }

    for pairs in [
        &[(ENV_HOME, "/srv/noos-home")][..],
        &[(ENV_HOME, "/srv/noos-home"), (ENV_9P_ADDRESS, "")],
    ] {
        let config = Config::from_vars(vars(pairs)).expect("no address");
        assert_eq!(config.tree_address, None, "{pairs:?}");
    }
}

/// Anything else is reported with the value, in the words every command prints.
#[test]
fn an_invalid_tree_address_is_reported() {
    for value in [
        "127.0.0.1:0",
        "127.0.0.1:05640",
        "0.0.0.0:5640",
        "[0:0::1]:5640",
        "tcp:127.0.0.1:5640",
        "localhost:5640/",
        " localhost:5640",
    ] {
        let err = Config::from_vars(vars(&[
            (ENV_HOME, "/srv/noos-home"),
            (ENV_9P_ADDRESS, value),
        ]))
        .expect_err("not a tree address");
        assert_eq!(
            err.to_string(),
            format!(
                "NOOS_9P_ADDRESS is '{value}'; it takes a loopback address such as 127.0.0.1:5640"
            )
        );
        match err {
            Error::InvalidTreeAddress { value: got } => assert_eq!(got, value),
            other => panic!("expected InvalidTreeAddress for {value:?}, got {other:?}"),
        }
    }
}

/// The address a node on `platform` answers DNS queries on without `NOOS_DNS_ADDRESS`:
/// `127.0.0.1:53` on Windows, which sends lookups to port 53 only, and `127.0.0.1:5380` elsewhere.
fn default_text(platform: Platform) -> &'static str {
    match platform {
        Platform::Windows => "127.0.0.1:53",
        Platform::Linux | Platform::MacOs => "127.0.0.1:5380",
    }
}

/// A node answers DNS queries on `127.0.0.1:53` on Windows and on `127.0.0.1:5380` elsewhere,
/// unless `NOOS_DNS_ADDRESS` says otherwise, and empty is unset. [`DnsAddress::default`] is the
/// address of the platform this build runs on, [`DnsAddress::default_on`] any platform's, and a
/// config takes its platform's: [`Config::new`] this build's, [`Config::from_vars_on`] the one it
/// is given. The variable takes `<HOST>:<PORT>` with a loopback host, as `NOOS_9P_ADDRESS` does,
/// on every platform alike, shown as it was given: `localhost` stays `localhost`, and stands for
/// 127.0.0.1, then `::1`.
#[test]
fn the_dns_address_is_port_53_on_windows_and_5380_elsewhere_unless_the_variable_says() {
    assert_eq!(ENV_DNS_ADDRESS, "NOOS_DNS_ADDRESS");
    for platform in [Platform::Linux, Platform::MacOs, Platform::Windows] {
        let text = default_text(platform);
        let default = DnsAddress::default_on(platform);
        assert_eq!(default.to_string(), text, "{platform:?}");
        assert_eq!(
            default.socket_addrs(),
            [text.parse::<std::net::SocketAddr>().unwrap()],
            "{platform:?}"
        );
        assert_eq!(text.parse::<DnsAddress>().ok(), Some(default.clone()));

        let home = match platform {
            Platform::Windows => r"C:\noos-home",
            Platform::Linux | Platform::MacOs => "/srv/noos-home",
        };
        for pairs in [
            &[(ENV_HOME, home)][..],
            &[(ENV_HOME, home), (ENV_DNS_ADDRESS, "")],
        ] {
            let config = Config::from_vars_on(platform, vars(pairs)).expect("no address given");
            assert_eq!(config.dns_address, default, "{platform:?}, {pairs:?}");
        }
        let config = Config::from_vars_on(
            platform,
            vars(&[(ENV_HOME, home), (ENV_DNS_ADDRESS, "127.0.0.1:5380")]),
        )
        .expect("a loopback address");
        assert_eq!(
            config.dns_address.to_string(),
            "127.0.0.1:5380",
            "{platform:?}: the variable wins"
        );
    }

    let default = DnsAddress::default();
    assert_eq!(default, DnsAddress::default_on(Platform::CURRENT));
    assert_eq!(default.to_string(), default_text(Platform::CURRENT));
    assert_eq!(Config::new("/srv/noos-home").dns_address, default);
    for pairs in [
        &[(ENV_HOME, "/srv/noos-home")][..],
        &[(ENV_HOME, "/srv/noos-home"), (ENV_DNS_ADDRESS, "")],
    ] {
        let config = Config::from_vars(vars(pairs)).expect("no address given");
        assert_eq!(config.dns_address, default, "{pairs:?}");
    }

    for (value, addrs) in [
        ("127.0.0.1:53", &["127.0.0.1:53"][..]),
        ("127.0.0.1:5380", &["127.0.0.1:5380"]),
        ("[::1]:1", &["[::1]:1"]),
        ("localhost:65535", &["127.0.0.1:65535", "[::1]:65535"]),
    ] {
        let config = Config::from_vars(vars(&[
            (ENV_HOME, "/srv/noos-home"),
            (ENV_DNS_ADDRESS, value),
        ]))
        .expect("a loopback address");
        assert_eq!(config.dns_address.to_string(), value);
        let expected: Vec<std::net::SocketAddr> =
            addrs.iter().map(|addr| addr.parse().unwrap()).collect();
        assert_eq!(config.dns_address.socket_addrs(), expected, "{value}");
        assert_eq!(value.parse::<DnsAddress>().ok(), Some(config.dns_address));
    }
}

/// Any other `NOOS_DNS_ADDRESS` is reported with the value, in the words every command prints, as
/// an invalid `NOOS_9P_ADDRESS` is.
#[test]
fn an_invalid_dns_address_is_reported() {
    for value in [
        "127.0.0.1",
        "127.0.0.1:0",
        "127.0.0.1:05380",
        "127.0.0.1:65536",
        "0.0.0.0:5380",
        "127.0.0.2:5380",
        "[0:0::1]:5380",
        "LOCALHOST:5380",
        "tcp:127.0.0.1:5380",
        "localhost:5380/",
        " localhost:5380",
        "127.0.0.1:5380 ",
    ] {
        let err = Config::from_vars(vars(&[
            (ENV_HOME, "/srv/noos-home"),
            (ENV_DNS_ADDRESS, value),
        ]))
        .expect_err("not a DNS address");
        assert_eq!(
            err.to_string(),
            format!(
                "NOOS_DNS_ADDRESS is '{value}'; it takes a loopback address such as 127.0.0.1:5380"
            )
        );
        match err {
            Error::InvalidDnsAddress { value: got } => assert_eq!(got, value),
            other => panic!("expected InvalidDnsAddress for {value:?}, got {other:?}"),
        }
        match value.parse::<DnsAddress>() {
            Err(Error::InvalidDnsAddress { value: got }) => assert_eq!(got, value),
            other => panic!("expected InvalidDnsAddress for {value:?}, got {other:?}"),
        }
    }
}

/// A run started through the file tree keeps its directory 60 seconds by default, and as many
/// whole seconds as `NOOS_TEST_RUN_KEEP` says, for tests; empty is unset.
#[test]
fn run_keep_is_60_seconds_unless_the_test_variable_says() {
    assert_eq!(DEFAULT_RUN_KEEP, Duration::from_secs(60));
    for pairs in [
        &[(ENV_HOME, "/srv/noos-home")][..],
        &[(ENV_HOME, "/srv/noos-home"), (ENV_TEST_RUN_KEEP, "")],
    ] {
        let config = Config::from_vars(vars(pairs)).expect("no keep given");
        assert_eq!(config.run_keep, DEFAULT_RUN_KEEP, "{pairs:?}");
    }
    assert_eq!(Config::new("/srv/noos-home").run_keep, DEFAULT_RUN_KEEP);

    for (value, seconds) in [("0", 0), ("2", 2), ("3600", 3600)] {
        let config = Config::from_vars(vars(&[
            (ENV_HOME, "/srv/noos-home"),
            (ENV_TEST_RUN_KEEP, value),
        ]))
        .expect("a whole number of seconds");
        assert_eq!(config.run_keep, Duration::from_secs(seconds), "{value}");
    }
}

/// A node takes its name from the hostname `NOOS_TEST_HOSTNAME` names, as it is, for tests, and
/// from the machine's without it; empty is unset.
#[test]
fn the_test_hostname_is_the_variable_as_it_is() {
    assert_eq!(ENV_TEST_HOSTNAME, "NOOS_TEST_HOSTNAME");
    for pairs in [
        &[(ENV_HOME, "/srv/noos-home")][..],
        &[(ENV_HOME, "/srv/noos-home"), (ENV_TEST_HOSTNAME, "")],
    ] {
        let config = Config::from_vars(vars(pairs)).expect("no hostname given");
        assert_eq!(config.test_hostname, None, "{pairs:?}");
    }
    assert_eq!(Config::new("/srv/noos-home").test_hostname, None);

    for value in ["forge", "My_Laptop.local", " spaced ", "..."] {
        let config = Config::from_vars(vars(&[
            (ENV_HOME, "/srv/noos-home"),
            (ENV_TEST_HOSTNAME, value),
        ]))
        .expect("any hostname");
        assert_eq!(config.test_hostname.as_deref(), Some(value));
    }
}

/// A `NOOS_TEST_RUN_KEEP` that isn't a whole number of seconds is refused, and says what it takes.
#[test]
fn an_invalid_run_keep_is_reported() {
    for value in [
        "soon",
        "-1",
        "1.5",
        " 2",
        "2s",
        "+2",
        "99999999999999999999999",
    ] {
        let err = Config::from_vars(vars(&[
            (ENV_HOME, "/srv/noos-home"),
            (ENV_TEST_RUN_KEEP, value),
        ]))
        .expect_err("not a whole number of seconds");

        assert_eq!(
            err.to_string(),
            format!("NOOS_TEST_RUN_KEEP is '{value}'; it takes a whole number of seconds")
        );
    }
}

/// A node counts the addresses it serves the network's services on up from `127.77.0.1`, and from
/// the IPv4 loopback address `NOOS_TEST_DNS_ADDRESSES` names, for tests; empty is unset.
#[test]
fn dns_addresses_start_at_127_77_0_1_unless_the_test_variable_says() {
    assert_eq!(ENV_TEST_DNS_ADDRESSES, "NOOS_TEST_DNS_ADDRESSES");
    assert_eq!(DEFAULT_DNS_ADDRESSES, Ipv4Addr::new(127, 77, 0, 1));
    assert_eq!(
        Config::new("/srv/noos-home").dns_addresses,
        DEFAULT_DNS_ADDRESSES
    );
    for pairs in [
        &[(ENV_HOME, "/srv/noos-home")][..],
        &[(ENV_HOME, "/srv/noos-home"), (ENV_TEST_DNS_ADDRESSES, "")],
    ] {
        let config = Config::from_vars(vars(pairs)).expect("no address given");
        assert_eq!(config.dns_addresses, DEFAULT_DNS_ADDRESSES, "{pairs:?}");
    }

    for (value, address) in [
        ("127.0.0.1", Ipv4Addr::new(127, 0, 0, 1)),
        ("127.77.0.254", Ipv4Addr::new(127, 77, 0, 254)),
        ("127.200.3.4", Ipv4Addr::new(127, 200, 3, 4)),
    ] {
        let config = Config::from_vars(vars(&[
            (ENV_HOME, "/srv/noos-home"),
            (ENV_TEST_DNS_ADDRESSES, value),
        ]))
        .expect("an IPv4 loopback address");
        assert_eq!(config.dns_addresses, address, "{value}");
    }
}

/// A `NOOS_TEST_DNS_ADDRESSES` that isn't an IPv4 loopback address is refused, and says what it
/// takes.
#[test]
fn an_invalid_dns_addresses_is_reported() {
    for value in [
        "localhost",
        "10.0.0.1",
        "0.0.0.0",
        "128.0.0.1",
        "127.0.0",
        "127.0.0.1.1",
        "127.0.0.256",
        "::1",
        "::ffff:127.0.0.1",
        "127.0.0.1:80",
        " 127.0.0.1",
        "127.0.0.1 ",
    ] {
        let err = Config::from_vars(vars(&[
            (ENV_HOME, "/srv/noos-home"),
            (ENV_TEST_DNS_ADDRESSES, value),
        ]))
        .expect_err("not an IPv4 loopback address");

        assert_eq!(
            err.to_string(),
            format!(
                "NOOS_TEST_DNS_ADDRESSES is '{value}'; it takes an IPv4 loopback address such as \
                 127.77.0.1"
            )
        );
        match err {
            Error::InvalidDnsAddresses { value: got } => assert_eq!(got, value),
            other => panic!("expected InvalidDnsAddresses for {value:?}, got {other:?}"),
        }
    }
}

/// Where `LOCALAPPDATA` points on a typical Windows 11 account.
const LOCAL_APP_DATA: &str = r"C:\Users\reno\AppData\Local";

/// The Linux and macOS message names the variables their defaults come from, unchanged.
#[test]
fn no_data_dir_on_unix_names_xdg_data_home_and_home() {
    for platform in [Platform::Linux, Platform::MacOs] {
        let err = Config::from_vars_on(platform, vars(&[(ENV_HOME, ""), ("LOCALAPPDATA", "")]))
            .expect_err("nothing says where state may be written");

        assert_eq!(
            err.to_string(),
            "no data directory: set NOOS_HOME, or XDG_DATA_HOME or HOME for a default",
            "{platform:?}",
        );
    }
}

/// With `NOOS_HOME` unset, a Windows node keeps its data in `%LOCALAPPDATA%\noos`.
#[test]
fn localappdata_is_the_default_on_windows() {
    let config = Config::from_vars_on(
        Platform::Windows,
        vars(&[(ENV_HOME, ""), ("LOCALAPPDATA", LOCAL_APP_DATA)]),
    )
    .expect("LOCALAPPDATA is the Windows default");

    assert_eq!(
        config.data_dir,
        PathBuf::from(r"C:\Users\reno\AppData\Local\noos")
    );
}

/// `NOOS_HOME` wins over `LOCALAPPDATA`, as it wins over the Unix defaults.
#[test]
fn noos_home_overrides_localappdata_on_windows() {
    let config = Config::from_vars_on(
        Platform::Windows,
        vars(&[(ENV_HOME, r"D:\noos"), ("LOCALAPPDATA", LOCAL_APP_DATA)]),
    )
    .expect("NOOS_HOME names the data directory");

    assert_eq!(config.data_dir, PathBuf::from(r"D:\noos"));
}

/// The Unix variables mean nothing on Windows: without `NOOS_HOME` or `LOCALAPPDATA` there is
/// no data directory, and the message names the Windows variable.
#[test]
fn no_data_dir_on_windows_names_localappdata() {
    let cases: [&[(&str, &str)]; 3] = [
        &[],
        &[(ENV_HOME, ""), ("LOCALAPPDATA", "")],
        &[("XDG_DATA_HOME", "/srv/data"), ("HOME", "/home/tester")],
    ];
    for pairs in cases {
        let err = Config::from_vars_on(Platform::Windows, vars(pairs))
            .expect_err("nothing says where state may be written");

        assert!(matches!(err, Error::MissingDataDir { .. }), "{err:?}");
        assert_eq!(
            err.to_string(),
            "no data directory: set NOOS_HOME, or LOCALAPPDATA for a default",
            "{pairs:?}",
        );
    }
}

/// A Windows data directory is shown as a Windows path: backslashes, no `.` or `..` parts, and
/// no trailing separator except on a root.
#[test]
fn windows_data_dirs_are_windows_paths() {
    let cases = [
        (
            r"C:/Users/reno/AppData/Local/noos",
            r"C:\Users\reno\AppData\Local\noos",
        ),
        (
            r"C:\Users\reno\.\AppData\Local\noos\",
            r"C:\Users\reno\AppData\Local\noos",
        ),
        (
            r"C:\Users\reno\Desktop\..\AppData\Local\noos",
            r"C:\Users\reno\AppData\Local\noos",
        ),
        (r"C:\", r"C:\"),
        (r"C:/", r"C:\"),
        (r"\\server\share\noos\", r"\\server\share\noos"),
    ];
    for (home, shown) in cases {
        let config = Config::from_vars_on(Platform::Windows, vars(&[(ENV_HOME, home)]))
            .expect("NOOS_HOME names the data directory");

        assert_eq!(config.data_dir, PathBuf::from(shown), "{home}");
    }

    let config = Config::from_vars_on(
        Platform::Windows,
        vars(&[("LOCALAPPDATA", r"C:\Users\reno\AppData\Local\")]),
    )
    .expect("LOCALAPPDATA is the Windows default");
    assert_eq!(
        config.data_dir,
        PathBuf::from(r"C:\Users\reno\AppData\Local\noos")
    );
}

/// The messages that name a data directory name it as Windows writes it.
#[test]
fn windows_messages_show_windows_paths() {
    let config = Config::from_vars_on(Platform::Windows, vars(&[("LOCALAPPDATA", LOCAL_APP_DATA)]))
        .expect("LOCALAPPDATA is the Windows default");

    let running = Error::AlreadyRunning {
        data_dir: config.data_dir.clone(),
    };
    assert_eq!(
        running.to_string(),
        r"a node is already running in C:\Users\reno\AppData\Local\noos",
    );
}

/// A Windows node is reached on a named pipe of its own, named after its data directory.
///
/// One pipe per data directory, as there is one socket per data directory on Unix. Windows
/// paths ignore case, so two spellings of one directory are one node, and two directories are
/// two nodes.
#[test]
fn a_windows_node_is_reached_on_a_named_pipe_per_data_dir() {
    let socket = |home: &str| {
        Config::from_vars_on(Platform::Windows, vars(&[(ENV_HOME, home)]))
            .expect("NOOS_HOME names the data directory")
            .socket_path
    };

    let pipe = socket(r"C:\Users\reno\AppData\Local\noos");
    let name = pipe.to_str().expect("a pipe name is text");
    assert!(name.starts_with(r"\\.\pipe\noos-"), "{name}");
    assert!(!name[r"\\.\pipe\".len()..].contains('\\'), "{name}");

    assert_eq!(socket(r"c:/users/RENO/AppData/Local/noos/"), pipe);
    assert_ne!(socket(r"C:\Users\reno\AppData\Local\noos2"), pipe);
    assert_ne!(socket(r"D:\noos"), pipe);
}
