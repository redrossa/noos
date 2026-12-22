use std::{collections::BTreeSet, net::Ipv4Addr};

use noos_node::{Lo0Changes, lo0_changes, pf_skips_lo0};

const SKIPPED: &str = "lo0 (skip)\n";

const NOT_SKIPPED: &str = "lo0\n";

const EVERY_INTERFACE: &str = "ALL\nXHC14\nanpi0\nen0\nen1\ngif0\nlo0\nstf0\nutun0\nutun1\n";

fn setup(n: u8) -> Ipv4Addr {
    Ipv4Addr::new(127, 77, 0, n)
}

fn set(addresses: &[Ipv4Addr]) -> BTreeSet<Ipv4Addr> {
    addresses.iter().copied().collect()
}

fn changes(add: &[Ipv4Addr], remove: &[Ipv4Addr]) -> Lo0Changes {
    Lo0Changes {
        add: set(add),
        remove: set(remove),
    }
}

#[test]
fn pf_skips_lo0_when_its_interfaces_show_lo0_skipped() {
    assert!(pf_skips_lo0(SKIPPED));
    assert!(pf_skips_lo0("  lo0 (skip)  \n"));
    assert!(pf_skips_lo0(
        &EVERY_INTERFACE.replace("\nlo0\n", "\nlo0 (skip)\n")
    ));
}

#[test]
fn pf_does_not_skip_lo0_when_lo0_is_shown_without_skip_or_not_at_all() {
    for shown in [
        NOT_SKIPPED,
        EVERY_INTERFACE,
        &EVERY_INTERFACE.replace("\nen0\n", "\nen0 (skip)\n"),
        "lo1 (skip)\nlo0\n",
        "lo0\n(skip)\n",
        "lo (skip)\n",
        "lo00 (skip)\n",
        "",
        "pfctl: /dev/pf: Permission denied\n",
    ] {
        assert!(!pf_skips_lo0(shown), "{shown:?}");
    }
}

#[test]
fn while_pf_skips_lo0_each_served_setup_address_missing_from_lo0_is_added() {
    let on_lo0 = set(&[Ipv4Addr::LOCALHOST]);
    assert_eq!(
        lo0_changes(true, &on_lo0, &set(&[setup(1), setup(2)]), &set(&[])),
        changes(&[setup(1), setup(2)], &[])
    );
}

#[test]
fn while_pf_skips_lo0_an_added_address_no_name_is_served_on_is_taken_away() {
    let on_lo0 = set(&[Ipv4Addr::LOCALHOST, setup(1), setup(2), setup(200)]);
    assert_eq!(
        lo0_changes(
            true,
            &on_lo0,
            &set(&[setup(2), setup(3)]),
            &set(&[setup(1), setup(2)])
        ),
        changes(&[setup(3)], &[setup(1)]),
        "127.77.0.200 is another program's"
    );
}

#[test]
fn while_lo0_matches_the_served_names_nothing_changes() {
    let served = set(&[setup(1), setup(2), setup(3), setup(4), setup(5)]);
    let mut on_lo0 = served.clone();
    on_lo0.insert(Ipv4Addr::LOCALHOST);
    assert_eq!(
        lo0_changes(true, &on_lo0, &served, &served),
        Lo0Changes::default()
    );
}

#[test]
fn while_pf_does_not_skip_lo0_every_address_the_setup_added_is_taken_away() {
    let on_lo0 = set(&[Ipv4Addr::LOCALHOST, setup(1), setup(2), setup(200)]);
    let served = set(&[setup(1), setup(2)]);
    assert_eq!(
        lo0_changes(false, &on_lo0, &served, &served),
        changes(&[], &[setup(1), setup(2)])
    );
    assert_eq!(
        lo0_changes(false, &set(&[Ipv4Addr::LOCALHOST]), &served, &set(&[])),
        Lo0Changes::default(),
        "nothing is added"
    );
}

#[test]
fn an_address_the_setup_did_not_add_is_never_taken_away() {
    let theirs = set(&[Ipv4Addr::LOCALHOST, setup(9), setup(200)]);
    for (skipped, served) in [
        (true, set(&[setup(9)])),
        (true, set(&[])),
        (false, set(&[setup(9)])),
        (false, set(&[])),
    ] {
        assert_eq!(
            lo0_changes(skipped, &theirs, &served, &set(&[])),
            Lo0Changes::default(),
            "skipped {skipped}, served {served:?}"
        );
    }
}

#[test]
fn an_address_outside_the_setup_addresses_is_never_added() {
    let outside = set(&[
        Ipv4Addr::LOCALHOST,
        setup(0),
        setup(255),
        Ipv4Addr::new(127, 77, 1, 1),
        Ipv4Addr::new(127, 78, 0, 1),
    ]);
    assert_eq!(
        lo0_changes(true, &set(&[]), &outside, &set(&[])),
        Lo0Changes::default()
    );
}

#[test]
fn an_added_address_taken_from_lo0_is_added_again_while_it_is_served() {
    let added = set(&[setup(4)]);
    assert_eq!(
        lo0_changes(true, &set(&[]), &added, &added),
        changes(&[setup(4)], &[])
    );
    assert_eq!(
        lo0_changes(true, &set(&[]), &set(&[]), &added),
        Lo0Changes::default(),
        "no longer on lo0, so nothing to take away"
    );
}
