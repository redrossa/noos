use std::net::Ipv4Addr;

use noos_node::{DNS_SETUP_FIRST_ADDRESS, DNS_SETUP_LAST_ADDRESS, dns_setup_port};

fn setup_address(n: u8) -> Ipv4Addr {
    Ipv4Addr::new(127, 77, 0, n)
}

#[test]
fn each_setup_address_has_its_own_port_counting_from_the_first() {
    for first in [40_000, 40_255] {
        let ports: Vec<Option<u16>> = (1..=254)
            .map(|n| dns_setup_port(first, setup_address(n)))
            .collect();
        let expected: Vec<Option<u16>> = (first..=first + 253).map(Some).collect();
        assert_eq!(ports, expected, "the ports from {first}");
    }
}

#[test]
fn an_address_outside_the_setup_addresses_has_no_port() {
    assert_eq!(
        dns_setup_port(40_000, DNS_SETUP_FIRST_ADDRESS),
        Some(40_000)
    );
    assert_eq!(dns_setup_port(40_000, DNS_SETUP_LAST_ADDRESS), Some(40_253));
    for address in [
        setup_address(0),
        setup_address(255),
        Ipv4Addr::new(127, 77, 1, 1),
        Ipv4Addr::new(127, 78, 0, 1),
        Ipv4Addr::new(127, 76, 0, 1),
        Ipv4Addr::LOCALHOST,
    ] {
        assert_eq!(dns_setup_port(40_000, address), None, "{address}");
    }
}

#[test]
fn a_port_above_65535_is_none() {
    assert_eq!(dns_setup_port(65_535, setup_address(1)), Some(65_535));
    assert_eq!(dns_setup_port(65_535, setup_address(2)), None);
    assert_eq!(dns_setup_port(65_282, DNS_SETUP_LAST_ADDRESS), Some(65_535));
    assert_eq!(dns_setup_port(65_283, DNS_SETUP_LAST_ADDRESS), None);
}
