//! Where a node's state comes from before it runs: `NOOS_HOME` and `NOOS_NETWORK`.
//!
//! [`noos_node::Config::from_vars`] is [`noos_node::Config::from_env`] with the
//! variable lookup supplied by the caller, so these tests never touch the process
//! environment they share with every other test.

use std::path::PathBuf;

use noos_node::{Config, ENV_HOME, ENV_NETWORK, Error, NetworkMode};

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

    assert!(matches!(err, Error::MissingDataDir), "{err:?}");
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
