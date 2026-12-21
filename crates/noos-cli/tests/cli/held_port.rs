use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket},
};

use noos_cli::testing::{HeldPort, Transport};

use crate::tcp::{PORT_COUNT, loopback_ips, next_port};

const BOTH: [Transport; 2] = [Transport::Udp, Transport::Tcp];

fn v4_only() -> Vec<IpAddr> {
    vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]
}

fn addresses_of(port: u16, ips: &[IpAddr]) -> Vec<(Transport, SocketAddr)> {
    let mut addresses: Vec<_> = BOTH
        .iter()
        .flat_map(|transport| {
            ips.iter()
                .map(move |ip| (*transport, SocketAddr::new(*ip, port)))
        })
        .collect();
    sorted(&mut addresses);
    addresses
}

fn sorted(addresses: &mut [(Transport, SocketAddr)]) {
    addresses.sort_by_key(|(transport, addr)| (*transport == Transport::Tcp, *addr));
}

fn held_addresses(held: &HeldPort) -> Vec<(Transport, SocketAddr)> {
    let mut addresses = held.addresses();
    sorted(&mut addresses);
    addresses
}

#[derive(Default)]
struct Sockets {
    udp: HashMap<SocketAddr, UdpSocket>,
    tcp: HashMap<SocketAddr, TcpListener>,
}

impl Sockets {
    fn bind_all(port: u16, ips: &[IpAddr]) -> Option<Self> {
        let mut sockets = Self::default();
        for ip in ips {
            let addr = SocketAddr::new(*ip, port);
            sockets.udp.insert(addr, UdpSocket::bind(addr).ok()?);
            sockets.tcp.insert(addr, TcpListener::bind(addr).ok()?);
        }
        Some(sockets)
    }

    fn take(&mut self, transport: Transport, addr: SocketAddr) -> Option<Kept> {
        match transport {
            Transport::Udp => self.udp.remove(&addr).map(Kept::Udp),
            Transport::Tcp => self.tcp.remove(&addr).map(Kept::Tcp),
        }
    }
}

#[derive(Debug)]
enum Kept {
    Udp(UdpSocket),
    Tcp(TcpListener),
}

struct Ports {
    candidates: Vec<u16>,
    free: RefCell<Sockets>,
    kept: RefCell<Vec<Kept>>,
    binds: RefCell<Vec<(Transport, SocketAddr)>>,
    refusal: io::ErrorKind,
}

impl Ports {
    fn reserve(count: usize, ips: &[IpAddr]) -> Self {
        let mut ports = Vec::new();
        let mut free = Sockets::default();
        while ports.len() < count {
            let port = next_port();
            if let Some(sockets) = Sockets::bind_all(port, ips) {
                ports.push(port);
                free.udp.extend(sockets.udp);
                free.tcp.extend(sockets.tcp);
            }
        }
        Self {
            candidates: ports,
            free: RefCell::new(free),
            kept: RefCell::new(Vec::new()),
            binds: RefCell::new(Vec::new()),
            refusal: io::ErrorKind::AddrInUse,
        }
    }

    fn take_away(&self, transport: Transport, addr: SocketAddr) {
        let socket = self
            .free
            .borrow_mut()
            .take(transport, addr)
            .expect("a socket the test holds");
        self.kept.borrow_mut().push(socket);
    }

    fn bind(&self, transport: Transport, addr: SocketAddr) -> io::Result<Kept> {
        self.binds.borrow_mut().push((transport, addr));
        self.free
            .borrow_mut()
            .take(transport, addr)
            .ok_or_else(|| io::Error::new(self.refusal, format!("{transport:?} {addr} is taken")))
    }

    fn hold(&self, candidates: &[u16], ips: &[IpAddr]) -> Option<HeldPort> {
        HeldPort::hold_with(
            candidates.iter().copied(),
            ips,
            |addr| match self.bind(Transport::Udp, addr)? {
                Kept::Udp(socket) => Ok(socket),
                Kept::Tcp(_) => unreachable!("a UDP address holds a UDP socket"),
            },
            |addr| match self.bind(Transport::Tcp, addr)? {
                Kept::Tcp(socket) => Ok(socket),
                Kept::Udp(_) => unreachable!("a TCP address holds a TCP socket"),
            },
        )
    }

    fn binds(&self) -> Vec<(Transport, SocketAddr)> {
        self.binds.borrow().clone()
    }
}

fn assert_bound_once_each(binds: &[(Transport, SocketAddr)]) {
    for (at, bind) in binds.iter().enumerate() {
        assert!(
            !binds[..at].contains(bind),
            "{bind:?} was bound again, after its first socket was let go of: {binds:?}"
        );
    }
}

#[test]
fn a_port_is_held_by_the_sockets_that_found_it_free() {
    let ips = loopback_ips();
    let ports = Ports::reserve(1, &ips);
    let port = ports.candidates[0];

    let held = ports
        .hold(&[port], &ips)
        .expect("the port binds once on each address");

    assert_eq!(held.port(), port);
    assert_eq!(held_addresses(&held), addresses_of(port, &ips));
    let mut binds = ports.binds();
    assert_bound_once_each(&binds);
    sorted(&mut binds);
    assert_eq!(
        binds,
        addresses_of(port, &ips),
        "each address is bound once"
    );
}

#[test]
fn a_port_taken_on_one_address_passes_to_the_next_candidate() {
    let ips = loopback_ips();
    let ports = Ports::reserve(3, &ips);
    let [taken, free, after] = [
        ports.candidates[0],
        ports.candidates[1],
        ports.candidates[2],
    ];
    ports.take_away(Transport::Tcp, SocketAddr::new(ips[0], taken));

    let held = ports
        .hold(&[taken, free, after], &ips)
        .expect("the second candidate is free");

    assert_eq!(held.port(), free);
    assert_eq!(held_addresses(&held), addresses_of(free, &ips));
    let binds = ports.binds();
    assert_bound_once_each(&binds);
    assert!(
        binds.contains(&(Transport::Tcp, SocketAddr::new(ips[0], taken))),
        "the taken address is tried: {binds:?}"
    );
    let mut bound_free: Vec<_> = binds
        .iter()
        .copied()
        .filter(|(_, addr)| addr.port() == free)
        .collect();
    sorted(&mut bound_free);
    assert_eq!(bound_free, addresses_of(free, &ips));
    assert!(
        binds.iter().all(|(_, addr)| addr.port() != after),
        "no candidate after the held one is tried: {binds:?}"
    );
}

#[test]
fn any_error_binding_an_address_passes_over_its_port() {
    let ips = v4_only();
    let mut ports = Ports::reserve(2, &ips);
    ports.refusal = io::ErrorKind::PermissionDenied;
    let [refused, free] = [ports.candidates[0], ports.candidates[1]];
    ports.take_away(Transport::Udp, SocketAddr::new(ips[0], refused));

    let held = ports
        .hold(&[refused, free], &ips)
        .expect("the second candidate is free");

    assert_eq!(held.port(), free);
    assert_eq!(held_addresses(&held), addresses_of(free, &ips));
}

#[test]
fn no_port_is_held_when_no_candidate_is_free() {
    let ips = v4_only();
    let ports = Ports::reserve(2, &ips);
    let [first, second] = [ports.candidates[0], ports.candidates[1]];
    ports.take_away(Transport::Udp, SocketAddr::new(ips[0], first));
    ports.take_away(Transport::Tcp, SocketAddr::new(ips[0], second));

    let held = ports.hold(&[first, second], &ips);

    assert!(held.is_none(), "{held:?} is held");
    assert_bound_once_each(&ports.binds());
    assert!(
        ports.hold(&[], &ips).is_none(),
        "a port is held with no candidates"
    );
}

#[test]
fn a_kept_copy_of_a_socket_let_go_of_does_not_stop_the_port_being_held() {
    let ips = loopback_ips();
    let ports = Ports::reserve(1, &ips);
    let port = ports.candidates[0];

    let held = ports.hold(&[port], &ips);

    assert_eq!(
        held.as_ref().map(HeldPort::port),
        Some(port),
        "the port is held though each address binds only once, as when a started process keeps a \
         copy of the first socket: {:?}",
        ports.binds()
    );
}

#[test]
fn releasing_lets_go_of_one_transport_on_one_address() {
    let ips = loopback_ips();
    let ports = Ports::reserve(1, &ips);
    let port = ports.candidates[0];
    let mut held = ports.hold(&[port], &ips).expect("the port is free");
    let mut left = addresses_of(port, &ips);

    for transport in BOTH {
        for ip in &ips {
            held.release(transport, *ip);
            left.retain(|address| *address != (transport, SocketAddr::new(*ip, port)));
            assert_eq!(
                held_addresses(&held),
                left,
                "after releasing {transport:?} on {ip}"
            );
            held.release(transport, *ip);
            assert_eq!(
                held_addresses(&held),
                left,
                "after releasing {transport:?} on {ip} again"
            );
            assert_eq!(held.port(), port);
        }
    }
    assert_eq!(held_addresses(&held), Vec::new());
}

#[test]
fn a_held_port_cannot_be_bound_by_anyone_else() {
    let ips = loopback_ips();
    let candidates = RefCell::new(Vec::new());
    let next = std::iter::repeat_with(|| {
        let port = next_port();
        candidates.borrow_mut().push(port);
        port
    });

    let held = HeldPort::hold(next.take(PORT_COUNT.into()), &ips).expect("a free port");

    let port = held.port();
    assert_eq!(
        candidates.borrow().last(),
        Some(&port),
        "the port is the last candidate taken"
    );
    assert_eq!(held_addresses(&held), addresses_of(port, &ips));
    for ip in &ips {
        let addr = SocketAddr::new(*ip, port);
        assert!(UdpSocket::bind(addr).is_err(), "UDP {addr} is not held");
        assert!(TcpListener::bind(addr).is_err(), "TCP {addr} is not held");
    }
}
