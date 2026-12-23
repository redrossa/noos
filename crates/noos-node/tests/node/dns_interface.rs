use std::{
    cell::RefCell,
    collections::BTreeSet,
    net::{Ipv4Addr, Ipv6Addr},
};

use noos_node::{
    DNS_INTERFACE, DNS_INTERFACE_NET, DNS_INTERFACE_NET_PREFIX, DNS_INTERFACE_NET6,
    DNS_INTERFACE_NET6_PREFIX, DNS_SETUP_LINUX_INTERFACE_FILE, dns_interface_address,
    dns_interface_address6,
};

fn on_interface(n: u8) -> Ipv4Addr {
    Ipv4Addr::new(100, 77, 0, n)
}

fn set(numbers: impl IntoIterator<Item = u8>) -> BTreeSet<Ipv4Addr> {
    numbers.into_iter().map(on_interface).collect()
}

fn nowhere_else(_: Ipv4Addr) -> bool {
    false
}

#[test]
fn the_interface_is_noos0_with_100_77_0_0_24_and_fd6e_6f6f_7300_77_64() {
    assert_eq!(DNS_INTERFACE, "noos0");
    assert_eq!(
        (DNS_INTERFACE_NET, DNS_INTERFACE_NET_PREFIX),
        (on_interface(0), 24)
    );
    assert_eq!(
        (DNS_INTERFACE_NET6, DNS_INTERFACE_NET6_PREFIX),
        ("fd6e:6f6f:7300:77::".parse().expect("an IPv6 address"), 64)
    );
    assert_eq!(
        DNS_SETUP_LINUX_INTERFACE_FILE,
        "/var/lib/noos/dns-setup-interface"
    );
}

#[test]
fn the_first_name_takes_100_77_0_1() {
    assert_eq!(
        dns_interface_address(&BTreeSet::new(), nowhere_else),
        Some(on_interface(1))
    );
}

#[test]
fn a_new_name_takes_the_lowest_address_that_is_not_taken() {
    assert_eq!(
        dns_interface_address(&set([1, 2, 4]), nowhere_else),
        Some(on_interface(3))
    );
    assert_eq!(
        dns_interface_address(&set(1..=9), nowhere_else),
        Some(on_interface(10))
    );
    assert_eq!(
        dns_interface_address(
            &[Ipv4Addr::new(127, 77, 0, 1), Ipv4Addr::new(100, 78, 0, 1)].into(),
            nowhere_else
        ),
        Some(on_interface(1)),
        "addresses outside the range take none of it"
    );
}

#[test]
fn a_new_name_passes_over_addresses_another_interface_has_a_route_for() {
    let routed = set([1, 2, 5]);
    assert_eq!(
        dns_interface_address(&BTreeSet::new(), |address| routed.contains(&address)),
        Some(on_interface(3))
    );
    assert_eq!(
        dns_interface_address(&set([3, 4]), |address| routed.contains(&address)),
        Some(on_interface(6))
    );
}

#[test]
fn the_range_ends_at_100_77_0_254() {
    assert_eq!(
        dns_interface_address(&set(1..=253), nowhere_else),
        Some(on_interface(254))
    );
    assert_eq!(dns_interface_address(&set(1..=254), nowhere_else), None);
    assert_eq!(
        dns_interface_address(&set(1..=253), |address| address == on_interface(254)),
        None
    );
    assert_eq!(
        dns_interface_address(&BTreeSet::new(), |_| true),
        None,
        "every address is routed elsewhere"
    );
}

#[test]
fn routes_are_asked_about_only_for_addresses_in_the_range() {
    let asked = RefCell::new(Vec::new());
    let found = dns_interface_address(&set(1..=200), |address| {
        asked.borrow_mut().push(address);
        address != on_interface(254)
    });
    assert_eq!(found, Some(on_interface(254)));
    let asked = asked.into_inner();
    assert!(
        asked
            .iter()
            .all(|address| (1..=254).map(on_interface).any(|ours| ours == *address)),
        "asked about {asked:?}"
    );
    assert!(asked.contains(&on_interface(254)), "asked about {asked:?}");
}

#[test]
fn each_interface_address_goes_with_the_ipv6_address_of_its_last_byte() {
    for (n, expected) in [
        (1, "fd6e:6f6f:7300:77::1"),
        (2, "fd6e:6f6f:7300:77::2"),
        (10, "fd6e:6f6f:7300:77::a"),
        (200, "fd6e:6f6f:7300:77::c8"),
        (254, "fd6e:6f6f:7300:77::fe"),
    ] {
        let expected: Ipv6Addr = expected.parse().expect("an IPv6 address");
        assert_eq!(
            dns_interface_address6(on_interface(n)),
            Some(expected),
            "100.77.0.{n}"
        );
    }
}

#[test]
fn an_address_outside_the_interface_range_has_no_ipv6_address() {
    for address in [
        on_interface(0),
        on_interface(255),
        Ipv4Addr::new(100, 77, 1, 1),
        Ipv4Addr::new(100, 78, 0, 1),
        Ipv4Addr::new(127, 77, 0, 1),
        Ipv4Addr::LOCALHOST,
    ] {
        assert_eq!(dns_interface_address6(address), None, "{address}");
    }
}
