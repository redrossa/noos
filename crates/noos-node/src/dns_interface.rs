use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    phy::{Device, DeviceCapabilities, Medium, RxToken as PhyRxToken, TxToken as PhyTxToken},
    socket::tcp::{self, RecvError, State},
    time::Instant,
    wire::{HardwareAddress, IpAddress, IpCidr, Ipv4Packet, Ipv6Packet, TcpPacket},
};
use tokio::sync::mpsc::UnboundedSender;
use tun_rs::DeviceBuilder;

use crate::{
    DNS_INTERFACE_NET, DNS_INTERFACE_NET_PREFIX, DNS_INTERFACE_NET6, DNS_INTERFACE_NET6_PREFIX,
    SocketName, dnsd::DnsStore,
};

const BUFFER: usize = 65_536;
const MTU: usize = 65_535;
const WINDOW: usize = 1 << 20;
const MAX_PENDING: usize = 256;
const IDLE: Duration = Duration::from_millis(10);
const BUSY: Duration = Duration::from_millis(1);

#[derive(Debug)]
pub(crate) struct Connection {
    pub(crate) name: SocketName,
    pub(crate) stream: TcpStream,
}

#[derive(Debug)]
pub(crate) struct InterfaceTask {
    pub(crate) name: String,
    stop: Arc<AtomicBool>,
    listening: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl InterfaceTask {
    pub(crate) fn start(
        name: String,
        store: Arc<DnsStore>,
        sender: UnboundedSender<Connection>,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let listening = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread_listening = listening.clone();
        let thread_name = name.clone();
        let join = thread::Builder::new()
            .name("noos-dns-interface".to_owned())
            .spawn(move || {
                run(
                    &thread_name,
                    &store,
                    &sender,
                    &thread_stop,
                    &thread_listening,
                );
            })?;
        Ok(Self {
            name,
            stop,
            listening,
            join: Some(join),
        })
    }

    pub(crate) fn listening(&self) -> bool {
        self.listening.load(Ordering::SeqCst)
    }

    pub(crate) fn finished(&self) -> bool {
        self.join
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
    }

    pub(crate) fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        self.listening.store(false, Ordering::SeqCst);
    }
}

impl Drop for InterfaceTask {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) trait Packets {
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<usize>;
    fn send(&mut self, packet: &[u8]) -> io::Result<usize>;
}

impl Packets for tun_rs::SyncDevice {
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        tun_rs::SyncDevice::recv(self, buffer)
    }

    fn send(&mut self, packet: &[u8]) -> io::Result<usize> {
        tun_rs::SyncDevice::send(self, packet)
    }
}

fn open_tun(name: &str) -> io::Result<tun_rs::SyncDevice> {
    let sysfs = std::path::Path::new("/sys/class/net").join(name);
    if !sysfs.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("TUN interface {name} does not exist"),
        ));
    }
    let tun = DeviceBuilder::new()
        .name(name)
        .inherit_enable_state()
        .build_sync()?;
    tun.set_nonblocking(true)?;
    Ok(tun)
}

struct TunDevice<P> {
    tun: P,
    incoming: VecDeque<Vec<u8>>,
    outgoing: VecDeque<Vec<u8>>,
}

impl<P: Packets> TunDevice<P> {
    fn new(tun: P) -> Self {
        Self {
            tun,
            incoming: VecDeque::new(),
            outgoing: VecDeque::new(),
        }
    }

    fn read(&mut self, buffer: &mut [u8]) -> io::Result<bool> {
        let mut read = false;
        loop {
            match self.tun.recv(buffer) {
                Ok(0) => return Ok(read),
                Ok(size) => {
                    self.incoming.push_back(buffer[..size].to_vec());
                    read = true;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(read),
                Err(error) => return Err(error),
            }
        }
    }

    fn flush(&mut self) -> io::Result<bool> {
        let mut written = false;
        while let Some(packet) = self.outgoing.front() {
            match self.tun.send(packet) {
                Ok(_) => {
                    self.outgoing.pop_front();
                    written = true;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(written)
    }
}

impl<P: Packets + 'static> Device for TunDevice<P> {
    type RxToken<'a> = RxToken;
    type TxToken<'a> = TxToken<'a>;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        self.incoming.pop_front().map(|buffer| {
            let rx = RxToken { buffer };
            let tx = TxToken {
                queue: &mut self.outgoing,
            };
            (rx, tx)
        })
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        Some(TxToken {
            queue: &mut self.outgoing,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ip;
        capabilities.max_transmission_unit = MTU;
        capabilities
    }
}

struct RxToken {
    buffer: Vec<u8>,
}

impl PhyRxToken for RxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.buffer)
    }
}

struct TxToken<'a> {
    queue: &'a mut VecDeque<Vec<u8>>,
}

impl PhyTxToken for TxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buffer = vec![0; len];
        let result = f(&mut buffer);
        self.queue.push_back(buffer);
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Tuple {
    source: IpAddr,
    source_port: u16,
    destination: IpAddr,
    destination_port: u16,
}

#[derive(Default)]
struct Ends {
    client: bool,
    remote: bool,
    remote_passed_on: bool,
}

struct Pending {
    handle: SocketHandle,
    client: Option<TcpStream>,
    to_stack: Vec<u8>,
    to_client: Vec<u8>,
    ended: Ends,
    failed: bool,
}

impl Pending {
    fn new(handle: SocketHandle) -> Self {
        Self {
            handle,
            client: None,
            to_stack: Vec::new(),
            to_client: Vec::new(),
            ended: Ends::default(),
            failed: false,
        }
    }
}

fn run(
    name: &str,
    store: &DnsStore,
    sender: &UnboundedSender<Connection>,
    stop: &AtomicBool,
    listening: &AtomicBool,
) {
    if serve_interface(name, store, sender, stop, listening).is_err() {
        stop.store(true, Ordering::SeqCst);
    }
    listening.store(false, Ordering::SeqCst);
}

fn serve_interface(
    name: &str,
    store: &DnsStore,
    sender: &UnboundedSender<Connection>,
    stop: &AtomicBool,
    listening: &AtomicBool,
) -> io::Result<()> {
    let mut relay = Relay::new(open_tun(name)?);
    listening.store(true, Ordering::SeqCst);
    while !stop.load(Ordering::SeqCst) {
        if !relay.step(store, sender)? {
            thread::sleep(relay.idle());
        }
    }
    Ok(())
}

pub(crate) struct Relay<P> {
    device: TunDevice<P>,
    interface: Interface,
    sockets: SocketSet<'static>,
    pending: BTreeMap<Tuple, Pending>,
    buffer: Vec<u8>,
}

impl<P: Packets + 'static> Relay<P> {
    pub(crate) fn new(packets: P) -> Self {
        let mut device = TunDevice::new(packets);
        let mut interface = Interface::new(
            Config::new(HardwareAddress::Ip),
            &mut device,
            Instant::now(),
        );
        interface.set_any_ip(true);
        interface.update_ip_addrs(|addresses| {
            let _ = addresses.push(IpCidr::new(
                IpAddress::from(DNS_INTERFACE_NET),
                DNS_INTERFACE_NET_PREFIX,
            ));
            let _ = addresses.push(IpCidr::new(
                IpAddress::from(DNS_INTERFACE_NET6),
                DNS_INTERFACE_NET6_PREFIX,
            ));
        });
        Self {
            device,
            interface,
            sockets: SocketSet::new(Vec::new()),
            pending: BTreeMap::new(),
            buffer: vec![0; BUFFER],
        }
    }

    pub(crate) fn step(
        &mut self,
        store: &DnsStore,
        sender: &UnboundedSender<Connection>,
    ) -> io::Result<bool> {
        let mut work = self.device.read(&mut self.buffer)?;
        add_listeners(
            store,
            &self.device.incoming,
            &mut self.sockets,
            &mut self.pending,
        );
        self.interface
            .poll(Instant::now(), &mut self.device, &mut self.sockets);
        work |= self.device.flush()?;
        attach(store, sender, &mut self.sockets, &mut self.pending);
        for connection in self.pending.values_mut() {
            let socket = self.sockets.get_mut::<tcp::Socket>(connection.handle);
            work |= pump(socket, connection, &mut self.buffer);
            if connection.failed {
                socket.abort();
            }
        }
        remove_closed(&mut self.sockets, &mut self.pending);
        Ok(work)
    }

    pub(crate) fn idle(&self) -> Duration {
        if self.pending.is_empty() { IDLE } else { BUSY }
    }
}

fn remove_closed(sockets: &mut SocketSet<'_>, pending: &mut BTreeMap<Tuple, Pending>) {
    pending.retain(|_, connection| {
        let socket = sockets.get::<tcp::Socket>(connection.handle);
        let closed =
            socket.state() == State::Closed || (connection.client.is_some() && !socket.is_active());
        if closed {
            sockets.remove(connection.handle);
        }
        !closed
    });
}

fn add_listeners(
    store: &DnsStore,
    packets: &VecDeque<Vec<u8>>,
    sockets: &mut SocketSet<'_>,
    pending: &mut BTreeMap<Tuple, Pending>,
) {
    for packet in packets {
        let Some(tuple) = syn_tuple(packet) else {
            continue;
        };
        if pending.contains_key(&tuple)
            || pending.len() >= MAX_PENDING
            || store.name_at_interface(tuple.destination).is_none()
        {
            continue;
        }
        let socket = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; WINDOW]),
            tcp::SocketBuffer::new(vec![0; WINDOW]),
        );
        let handle = sockets.add(socket);
        let endpoint = SocketAddr::new(tuple.destination, tuple.destination_port);
        if sockets
            .get_mut::<tcp::Socket>(handle)
            .listen(endpoint)
            .is_err()
        {
            let _ = sockets.remove(handle);
            continue;
        }
        pending.insert(tuple, Pending::new(handle));
    }
}

macro_rules! syn_tuple_for {
    ($ip:expr) => {{
        let ip = $ip;
        if ip.next_header() != smoltcp::wire::IpProtocol::Tcp {
            return None;
        }
        let tcp = TcpPacket::new_checked(ip.payload()).ok()?;
        (tcp.syn() && !tcp.ack()).then_some(Tuple {
            source: IpAddr::from(ip.src_addr()),
            source_port: tcp.src_port(),
            destination: IpAddr::from(ip.dst_addr()),
            destination_port: tcp.dst_port(),
        })
    }};
}

fn syn_tuple(packet: &[u8]) -> Option<Tuple> {
    match packet.first()? >> 4 {
        4 => syn_tuple_for!(Ipv4Packet::new_checked(packet).ok()?),
        6 => syn_tuple_for!(Ipv6Packet::new_checked(packet).ok()?),
        _ => None,
    }
}

fn attach(
    store: &DnsStore,
    sender: &UnboundedSender<Connection>,
    sockets: &mut SocketSet<'_>,
    pending: &mut BTreeMap<Tuple, Pending>,
) {
    for (tuple, connection) in pending.iter_mut() {
        if !store.on() {
            sockets.get_mut::<tcp::Socket>(connection.handle).abort();
            continue;
        }
        if connection.client.is_some()
            || sockets.get::<tcp::Socket>(connection.handle).state() != State::Established
        {
            continue;
        }
        let Some(name) = store.name_at_interface(tuple.destination) else {
            sockets.get_mut::<tcp::Socket>(connection.handle).abort();
            continue;
        };
        let Ok((client, server)) = connection_pair() else {
            sockets.get_mut::<tcp::Socket>(connection.handle).abort();
            continue;
        };
        if sender
            .send(Connection {
                name,
                stream: server,
            })
            .is_err()
        {
            sockets.get_mut::<tcp::Socket>(connection.handle).abort();
            continue;
        }
        connection.client = Some(client);
    }
}

fn connection_pair() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let client = TcpStream::connect(listener.local_addr()?)?;
    let (server, _) = listener.accept()?;
    client.set_nonblocking(true)?;
    server.set_nonblocking(true)?;
    Ok((client, server))
}

fn pump(socket: &mut tcp::Socket<'_>, connection: &mut Pending, buffer: &mut [u8]) -> bool {
    let Some(client) = connection.client.as_mut() else {
        return false;
    };
    let mut work = false;
    if !connection.to_client.is_empty() {
        match client.write(&connection.to_client) {
            Ok(0) => connection.ended.client = true,
            Ok(size) => {
                connection.to_client.drain(..size);
                work = true;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => connection.failed = true,
        }
    }
    if connection.to_client.is_empty() && !connection.ended.remote {
        match socket.recv_slice(buffer) {
            Ok(0) => {}
            Ok(size) => {
                connection.to_client.extend_from_slice(&buffer[..size]);
                work = true;
            }
            Err(RecvError::Finished) => connection.ended.remote = true,
            Err(_) => {}
        }
    }
    if connection.to_stack.is_empty() && !connection.ended.client && socket.send_capacity() > 0 {
        match client.read(buffer) {
            Ok(0) => connection.ended.client = true,
            Ok(size) => {
                connection.to_stack.extend_from_slice(&buffer[..size]);
                work = true;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => connection.failed = true,
        }
    }
    if !connection.to_stack.is_empty() && socket.can_send() {
        match socket.send_slice(&connection.to_stack) {
            Ok(0) => {}
            Ok(size) => {
                connection.to_stack.drain(..size);
                work = true;
            }
            Err(_) => connection.failed = true,
        }
    }
    if connection.ended.remote
        && connection.to_client.is_empty()
        && !connection.ended.remote_passed_on
    {
        let _ = client.shutdown(Shutdown::Write);
        connection.ended.remote_passed_on = true;
        work = true;
    }
    if connection.ended.client && connection.to_stack.is_empty() && socket.may_send() {
        socket.close();
        work = true;
    }
    work
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, net::Ipv6Addr, rc::Rc};

    use tempfile::TempDir;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    type Queue = Rc<RefCell<VecDeque<Vec<u8>>>>;

    struct Pipe {
        inbox: Queue,
        outbox: Queue,
    }

    impl Packets for Pipe {
        fn recv(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let packet = self
                .inbox
                .borrow_mut()
                .pop_front()
                .ok_or(io::ErrorKind::WouldBlock)?;
            buffer[..packet.len()].copy_from_slice(&packet);
            Ok(packet.len())
        }

        fn send(&mut self, packet: &[u8]) -> io::Result<usize> {
            self.outbox.borrow_mut().push_back(packet.to_vec());
            Ok(packet.len())
        }
    }

    const CLIENT_PORT: u16 = 50_000;

    struct Test {
        _dir: TempDir,
        store: DnsStore,
        relay: Relay<Pipe>,
        sender: UnboundedSender<Connection>,
        receiver: UnboundedReceiver<Connection>,
        device: TunDevice<Pipe>,
        interface: Interface,
        sockets: SocketSet<'static>,
        client: SocketHandle,
        buffer: Vec<u8>,
    }

    impl Test {
        fn new() -> Self {
            let dir = TempDir::new().expect("a temp dir");
            let store = DnsStore::open(dir.path().join("dns.json"), Ipv4Addr::new(127, 77, 0, 1));
            let names: Vec<SocketName> = vec!["web".parse().expect("a name")];
            store.assign(&names).expect("assign the name");
            store
                .assign_interface(&names, |_| false)
                .expect("give the name an address on the interface");
            store.set_on(true).expect("turn dns on");
            let (to_relay, to_client): (Queue, Queue) = Default::default();
            let relay = Relay::new(Pipe {
                inbox: to_relay.clone(),
                outbox: to_client.clone(),
            });
            let mut device = TunDevice::new(Pipe {
                inbox: to_client,
                outbox: to_relay,
            });
            let mut interface = Interface::new(
                Config::new(HardwareAddress::Ip),
                &mut device,
                Instant::now(),
            );
            interface.update_ip_addrs(|addresses| {
                let _ = addresses.push(IpCidr::new(IpAddress::from(DNS_INTERFACE_NET), 24));
                let _ = addresses.push(IpCidr::new(IpAddress::from(DNS_INTERFACE_NET6), 64));
            });
            let mut sockets = SocketSet::new(Vec::new());
            let client = sockets.add(tcp::Socket::new(
                tcp::SocketBuffer::new(vec![0; WINDOW]),
                tcp::SocketBuffer::new(vec![0; WINDOW]),
            ));
            let (sender, receiver) = unbounded_channel();
            Self {
                _dir: dir,
                store,
                relay,
                sender,
                receiver,
                device,
                interface,
                sockets,
                client,
                buffer: vec![0; BUFFER],
            }
        }

        fn connect(&mut self, address: IpAddr) {
            let socket = self.sockets.get_mut::<tcp::Socket>(self.client);
            socket
                .connect(
                    self.interface.context(),
                    (IpAddress::from(address), 4242),
                    CLIENT_PORT,
                )
                .expect("connect");
        }

        fn client(&mut self) -> &mut tcp::Socket<'static> {
            self.sockets.get_mut::<tcp::Socket>(self.client)
        }

        fn step(&mut self) {
            self.device.read(&mut self.buffer).expect("client reads");
            self.interface
                .poll(Instant::now(), &mut self.device, &mut self.sockets);
            self.device.flush().expect("client writes");
            self.relay
                .step(&self.store, &self.sender)
                .expect("the relay steps");
        }

        fn until(&mut self, mut done: impl FnMut(&mut Self) -> bool) -> bool {
            for _ in 0..2000 {
                self.step();
                if done(self) {
                    return true;
                }
                thread::sleep(Duration::from_millis(1));
            }
            false
        }

        fn connection(&mut self) -> Option<Connection> {
            let mut found = None;
            self.until(|test| {
                found = test.receiver.try_recv().ok();
                found.is_some()
            });
            found
        }

        fn received(&mut self, expected: &[u8]) -> Vec<u8> {
            let mut got = Vec::new();
            self.until(|test| {
                let socket = test.client();
                if socket.can_recv() {
                    let mut buffer = [0; 64];
                    let size = socket.recv_slice(&mut buffer).expect("receive");
                    got.extend_from_slice(&buffer[..size]);
                }
                got.len() >= expected.len()
            });
            got
        }
    }

    fn read_from(stream: &mut TcpStream, test: &mut Test, expected: &[u8]) -> Vec<u8> {
        let mut got = Vec::new();
        test.until(|_| {
            let mut buffer = [0; 64];
            match stream.read(&mut buffer) {
                Ok(size) => got.extend_from_slice(&buffer[..size]),
                Err(error) => assert_eq!(error.kind(), io::ErrorKind::WouldBlock),
            }
            got.len() >= expected.len()
        });
        got
    }

    fn v4() -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(100, 77, 0, 1))
    }

    fn v6() -> IpAddr {
        IpAddr::V6(Ipv6Addr::new(0xfd6e, 0x6f6f, 0x7300, 0x77, 0, 0, 0, 1))
    }

    #[test]
    fn a_connection_to_either_address_of_a_name_carries_bytes_both_ways() {
        for address in [v4(), v6()] {
            let mut test = Test::new();
            test.connect(address);

            let mut connection = test.connection().expect("the connection reaches the node");
            assert_eq!(connection.name.as_str(), "web", "{address}");
            assert!(test.client().may_send(), "{address}");

            test.client().send_slice(b"hello").expect("send");
            assert_eq!(
                read_from(&mut connection.stream, &mut test, b"hello"),
                b"hello",
                "{address}"
            );
            connection.stream.write_all(b"world").expect("answer");
            assert_eq!(test.received(b"world"), b"world", "{address}");
        }
    }

    #[test]
    fn the_service_closing_its_end_closes_the_connection() {
        let mut test = Test::new();
        test.connect(v4());
        let mut connection = test.connection().expect("the connection reaches the node");
        connection.stream.write_all(b"bye").expect("answer");
        drop(connection);

        assert_eq!(test.received(b"bye"), b"bye");
        assert!(
            test.until(|test| !test.client().may_recv()),
            "the client sees the end of the stream"
        );
    }

    #[test]
    fn the_client_closing_its_end_ends_the_stream_to_the_service() {
        let mut test = Test::new();
        test.connect(v6());
        let mut connection = test.connection().expect("the connection reaches the node");
        test.client().send_slice(b"last").expect("send");
        test.client().close();

        assert_eq!(
            read_from(&mut connection.stream, &mut test, b"last"),
            b"last"
        );
        let mut ended = false;
        test.until(|_| {
            let mut buffer = [0; 8];
            ended = matches!(connection.stream.read(&mut buffer), Ok(0));
            ended
        });
        assert!(ended, "the service reads the end of the stream");
    }

    #[test]
    fn a_connection_to_an_address_without_a_name_reaches_nothing() {
        let mut test = Test::new();
        test.connect(IpAddr::V4(Ipv4Addr::new(100, 77, 0, 9)));

        assert!(
            test.connection().is_none(),
            "no connection reached the node"
        );
        assert!(
            !test.client().is_open(),
            "the client's connection was refused"
        );
    }

    #[test]
    fn while_dns_is_off_a_connection_is_closed() {
        let mut test = Test::new();
        test.store.set_on(false).expect("turn dns off");
        test.connect(v4());

        assert!(
            test.connection().is_none(),
            "no connection reached the node"
        );
        assert!(
            test.until(|test| !test.client().is_open()),
            "the client's connection was closed"
        );
    }

    #[test]
    fn the_relay_waits_longer_with_no_connections() {
        let mut test = Test::new();
        assert_eq!(test.relay.idle(), Duration::from_millis(10));
        test.connect(v4());
        test.connection().expect("the connection reaches the node");
        assert_eq!(test.relay.idle(), Duration::from_millis(1));
    }
}
