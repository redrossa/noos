//! The fake `Environment` keys a Windows installer case in `Iex` mode starts with, as `reg.exe`
//! makes them.
//!
//! `checksum_matches_ignoring_case_and_what_follows_it` failed by chance on Windows: its setup
//! made these keys with PowerShell's `New-Item`, whose registry provider lists the keys around the
//! one it makes, and failed with `No more data is available` when another case deleted its own key
//! under `HKCU\Software` in the middle of that list. The keys are now made with `reg.exe`, which
//! opens and creates them by their full names. Which keys and values that is doesn't depend on the
//! platform, so it is planned here and checked everywhere; the Windows module runs the plan.

/// One fake key: its full name, as `reg.exe` takes it, and its `Path` value, if any, as
/// `(type, data)`, with types such as `REG_EXPAND_SZ`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct FakeKey {
    pub(super) name: String,
    pub(super) path: Option<(&'static str, String)>,
}

impl FakeKey {
    /// The arguments of the `reg` run that makes this key, with its `Path` value when it has one,
    /// by the key's full name, overwriting without asking.
    pub(super) fn add_args(&self) -> Vec<String> {
        let mut args = vec!["add".to_owned(), self.name.clone()];
        if let Some((kind, data)) = &self.path {
            args.extend(["/v", "Path", "/t", kind].map(str::to_owned));
            args.extend(["/d".to_owned(), data.clone()]);
        }
        args.push("/f".to_owned());
        args
    }

    /// The arguments of the `reg` run that deletes this key and everything under it, by the key's
    /// full name, without asking.
    pub(super) fn delete_args(&self) -> Vec<String> {
        vec!["delete".to_owned(), self.name.clone(), "/f".to_owned()]
    }

    /// The arguments of the `reg` run that follows [`FakeKey::add_args`] for a key with no `Path`
    /// value, if any. `reg add` without a value name gives the key it makes an empty `(Default)`
    /// value, which a key `New-Item` made doesn't have, so it deletes that value, by the key's full
    /// name, without asking. A key with a `Path` value has no `(Default)` value and needs no run.
    pub(super) fn clear_args(&self) -> Option<Vec<String>> {
        self.path.is_none().then(|| {
            vec![
                "delete".to_owned(),
                self.name.clone(),
                "/ve".to_owned(),
                "/f".to_owned(),
            ]
        })
    }
}

/// The fake user and machine keys under `registry`, a key named the way PowerShell names it
/// (`HKCU:\Software\...`): `<registry>\User` and then `<registry>\Machine`, named the way
/// `reg.exe` does (`HKCU\Software\...`).
///
/// Each holds a `Path` value when `user_path` or `machine_path` is set. The user's is of kind
/// `user_kind` (`ExpandString`, a `REG_EXPAND_SZ`, or `String`, a `REG_SZ`), `ExpandString` when
/// that is unset, and the machine's is an `ExpandString`. Values are kept as given, with `%...%`
/// not expanded, and may be empty. Panics on any other kind.
pub(super) fn fake_keys(
    registry: &str,
    user_path: Option<&str>,
    user_kind: Option<&str>,
    machine_path: Option<&str>,
) -> [FakeKey; 2] {
    let user_kind = match user_kind.unwrap_or("ExpandString") {
        "ExpandString" => "REG_EXPAND_SZ",
        "String" => "REG_SZ",
        kind => panic!("no fake user PATH of kind {kind}"),
    };
    let registry = registry.replace("HKCU:", "HKCU");
    let key = |name: &str, path: Option<&str>, kind| FakeKey {
        name: format!(r"{registry}\{name}"),
        path: path.map(|data| (kind, data.to_owned())),
    };
    [
        key("User", user_path, user_kind),
        key("Machine", machine_path, "REG_EXPAND_SZ"),
    ]
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|&a| a.to_owned()).collect()
}

#[test]
fn fake_keys_are_named_as_reg_names_them() {
    let [user, machine] = fake_keys(r"HKCU:\Software\noos-test-1", None, None, None);
    assert_eq!(user.name, r"HKCU\Software\noos-test-1\User");
    assert_eq!(machine.name, r"HKCU\Software\noos-test-1\Machine");
    assert_eq!(
        user.delete_args(),
        args(&["delete", r"HKCU\Software\noos-test-1\User", "/f"]),
        "only the key itself is deleted, by its full name"
    );
    assert_eq!(
        machine.delete_args(),
        args(&["delete", r"HKCU\Software\noos-test-1\Machine", "/f"])
    );
}

#[test]
fn fake_keys_hold_the_paths_as_given() {
    let registry = r"HKCU:\Software\noos-test-2";
    assert_eq!(
        fake_keys(
            registry,
            Some(r"%USERPROFILE%\bin"),
            None,
            Some(r"C:\Windows")
        ),
        [
            FakeKey {
                name: r"HKCU\Software\noos-test-2\User".to_owned(),
                path: Some(("REG_EXPAND_SZ", r"%USERPROFILE%\bin".to_owned())),
            },
            FakeKey {
                name: r"HKCU\Software\noos-test-2\Machine".to_owned(),
                path: Some(("REG_EXPAND_SZ", r"C:\Windows".to_owned())),
            },
        ],
        "the user's PATH of the default kind, not expanded"
    );
    let [user, machine] = fake_keys(
        registry,
        Some(r"C:\tools;%NOOS_TEST_ROOT%\bin"),
        Some("String"),
        Some(""),
    );
    assert_eq!(
        user.path,
        Some(("REG_SZ", r"C:\tools;%NOOS_TEST_ROOT%\bin".to_owned())),
        "a user's PATH of kind String"
    );
    assert_eq!(
        machine.path,
        Some(("REG_EXPAND_SZ", String::new())),
        "an empty machine PATH"
    );
    let [user, machine] = fake_keys(registry, Some(""), Some("ExpandString"), None);
    assert_eq!(user.path, Some(("REG_EXPAND_SZ", String::new())));
    assert_eq!(machine.path, None, "a machine key with no PATH");
    let [user, _] = fake_keys(registry, None, Some("String"), None);
    assert_eq!(user.path, None, "a user key with no PATH");
}

#[test]
fn fake_keys_are_made_by_name_with_their_paths() {
    let [user, machine] = fake_keys(
        r"HKCU:\Software\noos-test-3",
        Some(r"C:\a b;%X%"),
        Some("String"),
        None,
    );
    assert_eq!(
        user.add_args(),
        args(&[
            "add",
            r"HKCU\Software\noos-test-3\User",
            "/v",
            "Path",
            "/t",
            "REG_SZ",
            "/d",
            r"C:\a b;%X%",
            "/f",
        ])
    );
    assert_eq!(
        machine.add_args(),
        args(&["add", r"HKCU\Software\noos-test-3\Machine", "/f"]),
        "a key with no PATH is made with no value but reg's (Default)"
    );
}

#[test]
fn fake_keys_with_no_path_lose_the_default_value_reg_gives_them() {
    let [user, machine] = fake_keys(r"HKCU:\Software\noos-test-5", None, None, Some(""));
    assert_eq!(
        user.clear_args(),
        Some(args(&[
            "delete",
            r"HKCU\Software\noos-test-5\User",
            "/ve",
            "/f"
        ])),
        "a key with no PATH loses its (Default) value"
    );
    assert_eq!(
        machine.clear_args(),
        None,
        "a key with a PATH, even an empty one, has no (Default) value to lose"
    );
}

#[test]
#[should_panic(expected = "Binary")]
fn fake_keys_refuse_other_kinds() {
    fake_keys(
        r"HKCU:\Software\noos-test-4",
        Some("x"),
        Some("Binary"),
        None,
    );
}
