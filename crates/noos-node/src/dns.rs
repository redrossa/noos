use std::{collections::BTreeSet, net::Ipv4Addr};

use crate::{DnsAddress, SocketName};

pub const DNS_SETUP_FIRST_ADDRESS: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

pub const DNS_SETUP_LAST_ADDRESS: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 254);

pub const DNS_SETUP_FIRST_PORT: u16 = 40_000;

pub const DNS_SETUP_LAST_PORT: u16 = 40_999;

pub const DNS_SETUP_PORT_FILE: &str = "/Library/Application Support/noos/dns-setup-port";

pub const DNS_SETUP_FIRST_PORT_FILE: &str =
    "/Library/Application Support/noos/dns-setup-first-port";

pub const DNS_SETUP_UNIT: &str = "noos-dns.service";

pub const DNS_SETUP_UNIT_FILE: &str = "/etc/systemd/system/noos-dns.service";

pub const DNS_SETUP_LINUX_PORT_FILE: &str = "/var/lib/noos/dns-setup-port";

pub const DNS_SETUP_JOB: &str = "com.github.redrossa.noos.loopback";

pub const DNS_SETUP_PLIST: &str = "/Library/LaunchDaemons/com.github.redrossa.noos.loopback.plist";

#[must_use]
pub fn dns_setup_port(first: u16, address: Ipv4Addr) -> Option<u16> {
    if !(DNS_SETUP_FIRST_ADDRESS..=DNS_SETUP_LAST_ADDRESS).contains(&address) {
        return None;
    }
    let offset = u32::from(address) - u32::from(DNS_SETUP_FIRST_ADDRESS);
    u16::try_from(u32::from(first) + offset).ok()
}

#[must_use]
pub fn pf_skips_lo0(shown: &str) -> bool {
    shown.lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some("lo0") && words.any(|word| word == "(skip)")
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lo0Changes {
    pub add: BTreeSet<Ipv4Addr>,
    pub remove: BTreeSet<Ipv4Addr>,
}

#[must_use]
pub fn lo0_changes(
    skipped: bool,
    on_lo0: &BTreeSet<Ipv4Addr>,
    served: &BTreeSet<Ipv4Addr>,
    added: &BTreeSet<Ipv4Addr>,
) -> Lo0Changes {
    let in_range =
        |address: &Ipv4Addr| (DNS_SETUP_FIRST_ADDRESS..=DNS_SETUP_LAST_ADDRESS).contains(address);
    let add = if skipped {
        served
            .iter()
            .filter(|address| in_range(address) && !on_lo0.contains(*address))
            .copied()
            .collect()
    } else {
        BTreeSet::new()
    };
    let remove = added
        .iter()
        .filter(|address| {
            in_range(address)
                && on_lo0.contains(*address)
                && (!skipped || !served.contains(*address))
        })
        .copied()
        .collect();
    Lo0Changes { add, remove }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dns {
    pub on: bool,
    pub address: DnsAddress,
    pub answering: bool,
    pub services: Vec<DnsService>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsService {
    pub name: SocketName,
    pub address: Ipv4Addr,
    pub port: u16,
    pub listening: bool,
}
