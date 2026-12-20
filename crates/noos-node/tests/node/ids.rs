//! Node IDs, network IDs and invites: what `Display` prints must parse back to the same
//! value, and garbage must be rejected with the matching [`noos_node::Error`].

use noos_node::{Error, Invite, NetworkId, NodeId};

use crate::common::{NOT_A_KEY_HEX, OTHER_HEX, SECRET, STRANGER_HEX, invite_for, sample_addr};

/// Garbage that must never parse as a node ID.
const BAD_NODE_IDS: &[&str] = &[
    "",
    "abc123",
    "not-a-node-id",
    // 64 hex characters, but not a valid ed25519 public key.
    NOT_A_KEY_HEX,
];

/// Garbage that must never parse as an invite.
fn bad_invites() -> Vec<String> {
    let valid: NodeId = STRANGER_HEX.parse().expect("valid node id");
    let valid = invite_for(valid, sample_addr(), SECRET).to_string();
    vec![
        String::new(),
        "hello".to_owned(),
        // Right kind, no body.
        "noos1".to_owned(),
        // Right kind, body too short to hold a secret.
        "noos1aaaa".to_owned(),
        // A real iroh endpoint ticket: a different kind of ticket.
        "endpointaaaaaaaa".to_owned(),
        // A valid invite with its body mangled.
        format!("noos1{}", &valid[5..valid.len() - 4]),
    ]
}

#[test]
fn node_id_round_trips_through_display() {
    let id: NodeId = STRANGER_HEX.parse().expect("parse a node id");
    let printed = id.to_string();
    assert_eq!(printed, STRANGER_HEX, "Display prints the hex form");
    assert_eq!(printed.parse::<NodeId>().expect("re-parse"), id);
}

#[test]
fn node_ids_compare_by_key_bytes() {
    let a: NodeId = STRANGER_HEX.parse().expect("parse a node id");
    let b: NodeId = OTHER_HEX.parse().expect("parse another node id");

    assert_ne!(a, b);
    // Ordering is the key bytes, which is what sorts members in `noos net`.
    assert_eq!(a.cmp(&b), a.as_ref().cmp(b.as_ref()));
}

#[test]
fn node_id_rejects_garbage() {
    for input in BAD_NODE_IDS {
        let err = input
            .parse::<NodeId>()
            .expect_err("`{input}` should not parse as a node id");
        match err {
            Error::InvalidNodeId { input: got, .. } => assert_eq!(got, *input),
            other => panic!("expected InvalidNodeId for `{input}`, got {other:?}"),
        }
    }
}

#[test]
fn invite_round_trips_through_display() {
    let invite = invite_for(
        STRANGER_HEX.parse().expect("valid node id"),
        sample_addr(),
        SECRET,
    );
    let printed = invite.to_string();
    assert!(printed.starts_with("noos1"), "kind prefix: {printed}");
    assert_eq!(printed.parse::<Invite>().expect("re-parse"), invite);
}

#[test]
fn invite_carries_the_node_to_dial_and_the_secret() {
    let node: NodeId = STRANGER_HEX.parse().expect("valid node id");
    let invite = invite_for(node, sample_addr(), SECRET);
    assert_eq!(invite.node_id(), node);
    assert_eq!(invite.secret(), &SECRET);
    assert_eq!(invite.ip_addrs().collect::<Vec<_>>(), [sample_addr()]);

    // The same invite read back from its string form still holds both.
    let parsed: Invite = invite.to_string().parse().expect("re-parse");
    assert_eq!(parsed.node_id(), node);
    assert_eq!(parsed.secret(), &SECRET);
}

#[test]
fn invite_debug_redacts_the_secret() {
    use std::fmt::Write as _;
    let invite = invite_for(
        STRANGER_HEX.parse().expect("valid node id"),
        sample_addr(),
        SECRET,
    );
    let debug = format!("{invite:?}");
    let secret_hex: String = SECRET.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    });

    // The secret as an array of bytes, which is what a derived Debug prints.
    assert!(
        !debug.contains(&format!("{:?}", SECRET.as_slice())),
        "Debug printed the secret bytes: {debug}"
    );
    assert!(
        !debug.contains(&secret_hex),
        "Debug printed the secret as hex: {debug}"
    );
    // The ticket string holds the secret, so printing it is the same leak.
    assert!(
        !debug.contains(&invite.to_string()),
        "Debug printed the invite string: {debug}"
    );
    assert!(
        debug.contains("<redacted>"),
        "secret must be redacted: {debug}"
    );
    // The address is not a secret: an invite is useless without it.
    assert!(
        debug.contains(&sample_addr().to_string()),
        "endpoint address must be shown: {debug}"
    );
}

#[test]
fn invite_rejects_garbage() {
    for input in bad_invites() {
        let err = input
            .parse::<Invite>()
            .expect_err("`{input}` should not parse as an invite");
        assert!(
            matches!(err, Error::InvalidInvite { .. }),
            "{input}: {err:?}"
        );
    }
}

/// A network ID made from known bytes, so its printed form is known too.
fn sample_network_id() -> NetworkId {
    NetworkId::from_bytes([0x42; NetworkId::LEN])
}

/// Garbage that must never parse as a network ID.
const BAD_NET_IDS: &[&str] = &[
    "",
    "abc123",
    "not-a-network-id",
    // The right length, but not hex.
    "zgzgzgzgzgzgzgzgzgzgzgzgzgzg",
    // Fifteen bytes of hex: one short.
    "424242424242424242424242424242",
    // A node ID is 64 hex characters: a different kind of ID entirely.
    STRANGER_HEX,
];

#[test]
fn network_id_round_trips_through_display() {
    let id = sample_network_id();
    let printed = id.to_string();

    assert_eq!(printed, "42".repeat(NetworkId::LEN), "lowercase hex");
    assert_eq!(printed.parse::<NetworkId>().expect("re-parse"), id);
    // Hex in either case parses to the same ID.
    assert_eq!(
        printed
            .to_uppercase()
            .parse::<NetworkId>()
            .expect("re-parse"),
        id
    );
}

#[test]
fn network_id_rejects_garbage() {
    for input in BAD_NET_IDS {
        let err = input
            .parse::<NetworkId>()
            .expect_err("`{input}` should not parse as a network id");
        match err {
            Error::InvalidNetworkId { input: got } => assert_eq!(got, *input),
            other => panic!("expected InvalidNetworkId for `{input}`, got {other:?}"),
        }
    }
}

#[test]
fn network_id_short_form_is_for_reading_only() {
    let id = sample_network_id();
    let short = id.fmt_short();

    assert_eq!(short, "42424242", "a prefix of the printed ID");
    // The short form is not an ID: too short to parse, so it cannot be mistaken for
    // one in an argument.
    assert!(
        short.parse::<NetworkId>().is_err(),
        "{short} is too short to parse"
    );
}

/// A new network gets a new ID every time its first invite is accepted.
#[test]
fn a_generated_network_id_is_new_each_time() {
    let mut ids: Vec<NetworkId> = (0..20).map(|_| NetworkId::generate()).collect();

    for id in &ids {
        assert_eq!(
            id.to_string().len(),
            NetworkId::LEN * 2,
            "a generated ID prints as a full network ID: {id}",
        );
        assert_eq!(
            id.to_string().parse::<NetworkId>().expect("re-parse"),
            *id,
            "and what it prints parses back to it",
        );
    }

    // Distinct: reusing one network's ID would merge two networks' member lists.
    ids.sort();
    let count = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), count, "no two generated IDs were the same");
}

#[test]
fn network_ids_are_distinct_and_sortable() {
    let a = NetworkId::from_bytes([1; NetworkId::LEN]);
    let b = NetworkId::from_bytes([2; NetworkId::LEN]);

    assert_ne!(a, b, "two networks are told apart by their ID");
    // Ordering is the ID bytes, the same rule `noos net` sorts members by.
    assert_eq!(a.cmp(&b), a.as_bytes().cmp(b.as_bytes()));
}
