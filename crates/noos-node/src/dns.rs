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

/// Whether `pfctl -s Interfaces -i lo0 -v`, as `shown`, says pf skips lo0: a line whose
/// first word is `lo0` and which has the word `(skip)`. Anything else, including empty or
/// unreadable text, is `false`.
#[must_use]
pub fn pf_skips_lo0(shown: &str) -> bool {
    let _ = shown;
    todo!()
}

/// The aliases a Mac setup adds to and takes from lo0, so lo0 has the setup address of each
/// name the node serves while pf skips lo0, and none of them while it doesn't.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lo0Changes {
    pub add: BTreeSet<Ipv4Addr>,
    pub remove: BTreeSet<Ipv4Addr>,
}

/// What to change on lo0, from whether pf skips it, the addresses on it now, the addresses of
/// the names the node serves, and the addresses the setup added to it before.
///
/// While pf skips lo0, `add` is each served address from `DNS_SETUP_FIRST_ADDRESS` to
/// `DNS_SETUP_LAST_ADDRESS` that isn't on lo0; otherwise it is empty. `remove` is each address
/// the setup added that is still on lo0 and, while pf skips lo0, isn't served. An address the
/// setup didn't add is never removed, and one outside the setup addresses never added.
#[must_use]
pub fn lo0_changes(
    skipped: bool,
    on_lo0: &BTreeSet<Ipv4Addr>,
    served: &BTreeSet<Ipv4Addr>,
    added: &BTreeSet<Ipv4Addr>,
) -> Lo0Changes {
    let _ = (skipped, on_lo0, served, added);
    todo!()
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
