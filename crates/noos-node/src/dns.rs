//! The network's services, each served on a loopback address of its own on this device
//! (`noos dns`).
//!
//! # The problem
//!
//! `noos forward <NAME>` serves one name at an address a person picks, for as long as it runs. A
//! program that wants every service in the network at one fixed address and port, wherever in the
//! network the service runs, needs the node itself to serve each name, on an address no other name
//! has, at the port the name is exposed at.
//!
//! # What a node does
//!
//! Every name this node learns, its own and the ones its members give it, as [`Client::services`]
//! lists them, takes the lowest address from [`Config::dns_addresses`] (`127.77.0.1`, or
//! `NOOS_TEST_DNS_ADDRESSES` for tests) up to `127.77.255.254` that no other name has, in the order
//! the node first learns the names, whether DNS is on or off, and whether the name has a port or
//! not. Every address in between counts: after `127.77.0.254` come `127.77.0.255` and `127.77.1.0`.
//! A name keeps its address for good, across restarts and while no node exposes it, so the node
//! keeps them in its data folder.
//!
//! While DNS is on, which it is only after `noos dns on` and until `noos dns off`, kept across
//! restarts, the node listens on `<ADDRESS>:<PORT>` for each name [`Client::services`] lists with a
//! port, within 10 seconds of it being listed or its port changing, and stops within 10 seconds of
//! it going or of `noos dns off`. Connections already open stay open. Each connection is joined to
//! the node that exposes the name, as `noos forward <NAME>` joins one, and one no node accepts is
//! closed without any bytes. An address and port it can't listen on, such as a port in use or an
//! address this device doesn't have, is tried again until it can: macOS has only `127.0.0.1` until
//! more loopback addresses are added.
//!
//! While DNS is on, the node answers DNS lookups of the names by name too, over UDP and TCP on
//! [`Config::dns_address`]'s address and port: unless `NOOS_DNS_ADDRESS` says otherwise,
//! `127.0.0.1:53` on Windows, which sends lookups to port 53 only, and `127.0.0.1:5380` elsewhere.
//! It stops answering within 10 seconds of DNS going off. A query of type A for
//! `<SERVICE>.<NETWORK>.noos`, in any letter case and with or without a final `.`, where
//! `<NETWORK>` is the network's name and `<SERVICE>` a name it lists with a port, is answered
//! with one A record: the address `noos dns` shows for the name, with a TTL of 10 seconds;
//! queries of other types for that name are answered with no records and no error. Every other
//! name ending in `.noos`, and every name ending in `.noos` while the network has no name, is
//! answered NXDOMAIN; a name that doesn't end in `.noos` is answered REFUSED. Answers follow the
//! network's name, the services and their ports. The `dnsd` module says how.
//!
//! It listens on these loopback addresses alone, so only programs on this device reach them.
//!
//! [`Client::services`]: crate::Client::services
//! [`Config::dns_addresses`]: crate::Config::dns_addresses

use std::net::Ipv4Addr;

use crate::{DnsAddress, SocketName};

/// The first loopback address `noos dns setup` adds to a Mac: `127.77.0.1`.
pub const DNS_SETUP_FIRST_ADDRESS: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

/// The last loopback address `noos dns setup` adds to a Mac: `127.77.0.254`. A name whose address
/// is above it has no port that reaches the node: the setup adds no address above it, and the
/// firewall rule for the ports reaches none. On a Mac, a node listens on no address above it, even
/// one `lo0` has for some other reason, so the name's lines in `noos dns` show `not listening`.
pub const DNS_SETUP_LAST_ADDRESS: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 254);

/// The first of the ports `noos dns setup` picks from for every TCP port of its addresses to
/// reach: see [`DNS_SETUP_PORT_FILE`].
pub const DNS_SETUP_FIRST_PORT: u16 = 40_000;

/// The last of the ports `noos dns setup` picks from: see [`DNS_SETUP_PORT_FILE`].
pub const DNS_SETUP_LAST_PORT: u16 = 40_999;

/// The file `noos dns setup` writes the port it picked in, as a number, readable by everyone.
///
/// `noos dns setup` sets a firewall rule, fixed at boot, that sends a connection to any TCP port
/// on `127.77.0.N`, `N` from 1 to 254, to the same address at one port, and while DNS is on the
/// node listens there for each name with such an address, serving a connection it takes as a
/// connection to the name's own port. Service ports change at runtime while the rule doesn't, so
/// the node takes the connections at one port of its own on each address rather than at the
/// service's own port.
///
/// That port is the first from [`DNS_SETUP_FIRST_PORT`] to [`DNS_SETUP_LAST_PORT`] that no
/// program listens on, on any address, when the setup runs: a program listening on every address
/// at a port, such as a system service of root's, would otherwise be sent the connections, and
/// could keep the node from listening there at all.
pub const DNS_SETUP_PORT_FILE: &str = "/Library/Application Support/noos/dns-setup-port";

/// The systemd unit `noos dns setup` installs on Linux: it sets the ports of the setup's
/// addresses up at every boot, by running a root-owned copy of the program that ran the setup.
pub const DNS_SETUP_UNIT: &str = "noos-dns.service";

/// The file of [`DNS_SETUP_UNIT`]: while it is there, with [`DNS_SETUP_LINUX_PORT_FILE`], the
/// device is set up, and a node listens at that file's port on the addresses of its names.
pub const DNS_SETUP_UNIT_FILE: &str = "/etc/systemd/system/noos-dns.service";

/// The file `noos dns setup` writes the port it picked in on Linux, as a number, readable by
/// everyone. It is the Linux's [`DNS_SETUP_PORT_FILE`], the Mac's.
pub const DNS_SETUP_LINUX_PORT_FILE: &str = "/var/lib/noos/dns-setup-port";

/// The launchd job `noos dns setup` installs on a Mac.
pub const DNS_SETUP_JOB: &str = "com.github.redrossa.noos.loopback";

/// The plist of [`DNS_SETUP_JOB`]: while it is there, with [`DNS_SETUP_PORT_FILE`], the Mac is
/// set up, and a node listens at that file's port on the addresses of its names.
pub const DNS_SETUP_PLIST: &str = "/Library/LaunchDaemons/com.github.redrossa.noos.loopback.plist";

/// What `noos dns` reports: whether this node serves the network's services on addresses of their
/// own, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dns {
    /// Whether DNS is on: `noos dns on` turns it on, `noos dns off` off, and it is off until
    /// turned on. Kept across restarts.
    pub on: bool,
    /// The loopback address and port the node answers DNS queries on, over UDP and TCP, while
    /// DNS is on: [`Config::dns_address`](crate::Config::dns_address), as the node read it when
    /// it started, shown as it was given.
    pub address: DnsAddress,
    /// Whether the node answers DNS queries on [`address`](Self::address) now, over both UDP and
    /// TCP, on every address its host stands for: `false` while DNS is off, and while the node
    /// can't listen on one of them, such as when the port is in use. A transport it can listen on
    /// answers all the same.
    pub answering: bool,
    /// One for each name [`Client::services`](crate::Client::services) lists with a port, in its
    /// order, ordered by name. Empty while DNS is off.
    pub services: Vec<DnsService>,
}

/// A name served on an address of its own on this device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsService {
    /// The name, as `noos services` lists it.
    pub name: SocketName,
    /// The address the name has on this device, its own for good.
    pub address: Ipv4Addr,
    /// The port the name is exposed at, as `noos services` lists it.
    pub port: u16,
    /// Whether the node listens on `address:port` now: `false` while it can't, such as when the
    /// port is in use or this device doesn't have the address.
    pub listening: bool,
}
