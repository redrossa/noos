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
    socket::tcp::{self, State},
    time::Instant,
    wire::{HardwareAddress, IpAddress, IpCidr, IpProtocol, Ipv4Packet, Ipv6Packet, TcpPacket},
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
        let opening = name.clone();
        Self::spawn(name, move || open_tun(&opening), store, sender)
    }

    fn spawn<P: Packets + 'static>(
        name: String,
        open: impl FnOnce() -> io::Result<P> + Send + 'static,
        store: Arc<DnsStore>,
        sender: UnboundedSender<Connection>,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let listening = Arc::new(AtomicBool::new(false));
        let (stopping, telling) = (stop.clone(), listening.clone());
        let join = thread::Builder::new()
            .name("noos-dns-interface".to_owned())
            .spawn(move || run(open, &store, &sender, &stopping, &telling))?;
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
    }
}

impl Drop for InterfaceTask {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run<P: Packets + 'static>(
    open: impl FnOnce() -> io::Result<P>,
    store: &DnsStore,
    sender: &UnboundedSender<Connection>,
    stop: &AtomicBool,
    listening: &AtomicBool,
) {
    if let Ok(packets) = open() {
        let mut relay = Relay::new(packets, |client, service| {
            opened_here(&tcp_tables(), client, service)
        });
        listening.store(true, Ordering::SeqCst);
        while !stop.load(Ordering::SeqCst) {
            match relay.step(store, sender) {
                Ok(true) => {}
                Ok(false) => thread::sleep(relay.idle()),
                Err(_) => break,
            }
        }
    }
    listening.store(false, Ordering::SeqCst);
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
    if !std::path::Path::new("/sys/class/net").join(name).exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("the interface {name} does not exist"),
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

struct Pending {
    handle: SocketHandle,
    stream: Option<TcpStream>,
    passed_end_on: bool,
    read_end: bool,
    failed: bool,
}

impl Pending {
    fn new(handle: SocketHandle) -> Self {
        Self {
            handle,
            stream: None,
            passed_end_on: false,
            read_end: false,
            failed: false,
        }
    }
}

pub(crate) fn opened_sockets(text: &str) -> Vec<(SocketAddr, SocketAddr)> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace().skip(1);
            Some((table_address(words.next()?)?, table_address(words.next()?)?))
        })
        .collect()
}

fn table_address(text: &str) -> Option<SocketAddr> {
    let (address, port) = text.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let words = (0..address.len())
        .step_by(8)
        .map(|at| {
            address
                .get(at..at + 8)
                .and_then(|word| u32::from_str_radix(word, 16).ok())
                .map(u32::to_ne_bytes)
        })
        .collect::<Option<Vec<[u8; 4]>>>()?;
    let address = match words.as_slice() {
        [word] => IpAddr::V4(Ipv4Addr::from(*word)),
        [_, _, _, _] => {
            let bytes: [u8; 16] = words.concat().try_into().ok()?;
            let address = std::net::Ipv6Addr::from(bytes);
            address
                .to_ipv4_mapped()
                .map_or(IpAddr::V6(address), IpAddr::V4)
        }
        _ => return None,
    };
    Some(SocketAddr::new(address, port))
}

pub(crate) fn opened_here(tables: &str, client: SocketAddr, service: SocketAddr) -> bool {
    !service.ip().is_unspecified() && opened_sockets(tables).contains(&(client, service))
}

fn tcp_tables() -> String {
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .into_iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect()
}

pub(crate) struct Relay<P> {
    device: TunDevice<P>,
    local: Box<dyn FnMut(SocketAddr, SocketAddr) -> bool>,
    interface: Interface,
    sockets: SocketSet<'static>,
    pending: BTreeMap<Tuple, Pending>,
    buffer: Vec<u8>,
}

impl<P: Packets + 'static> Relay<P> {
    pub(crate) fn new(
        packets: P,
        local: impl FnMut(SocketAddr, SocketAddr) -> bool + 'static,
    ) -> Self {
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
            local: Box::new(local),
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
        let local = &mut *self.local;
        self.device.incoming.retain(|packet| {
            syn_tuple(packet).is_none_or(|tuple| {
                local(
                    SocketAddr::new(tuple.source, tuple.source_port),
                    SocketAddr::new(tuple.destination, tuple.destination_port),
                )
            })
        });
        add_listeners(
            store,
            &self.device.incoming,
            &mut self.sockets,
            &mut self.pending,
        );
        self.interface
            .poll(Instant::now(), &mut self.device, &mut self.sockets);
        work |= self.device.flush()?;
        remove_closed(&mut self.sockets, &mut self.pending);
        attach(
            store,
            sender,
            &mut *self.local,
            &mut self.sockets,
            &mut self.pending,
        );
        for connection in self.pending.values_mut() {
            let socket = self.sockets.get_mut::<tcp::Socket>(connection.handle);
            work |= pump(socket, connection, &mut self.buffer);
            if connection.failed {
                socket.abort();
            }
        }
        Ok(work)
    }

    pub(crate) fn idle(&self) -> Duration {
        if self.pending.is_empty() { IDLE } else { BUSY }
    }
}

fn remove_closed(sockets: &mut SocketSet<'_>, pending: &mut BTreeMap<Tuple, Pending>) {
    pending.retain(|_, connection| {
        let socket = sockets.get::<tcp::Socket>(connection.handle);
        let open = socket.is_active() || (connection.stream.is_none() && socket.is_listening());
        if !open {
            sockets.remove(connection.handle);
        }
        open
    });
}

fn add_listeners(
    store: &DnsStore,
    packets: &VecDeque<Vec<u8>>,
    sockets: &mut SocketSet<'_>,
    pending: &mut BTreeMap<Tuple, Pending>,
) {
    for tuple in packets.iter().filter_map(|packet| syn_tuple(packet)) {
        if !store.on()
            || pending.len() >= MAX_PENDING
            || pending.contains_key(&tuple)
            || store.name_at_interface(tuple.destination).is_none()
        {
            continue;
        }
        let mut socket = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; WINDOW]),
            tcp::SocketBuffer::new(vec![0; WINDOW]),
        );
        if socket
            .listen(SocketAddr::new(tuple.destination, tuple.destination_port))
            .is_ok()
        {
            pending.insert(tuple, Pending::new(sockets.add(socket)));
        }
    }
}

fn syn_tuple(packet: &[u8]) -> Option<Tuple> {
    let (source, destination, protocol, payload) = match packet.first()? >> 4 {
        4 => {
            let ip = Ipv4Packet::new_checked(packet).ok()?;
            (
                IpAddr::V4(ip.src_addr()),
                IpAddr::V4(ip.dst_addr()),
                ip.next_header(),
                ip.payload(),
            )
        }
        6 => {
            let ip = Ipv6Packet::new_checked(packet).ok()?;
            (
                IpAddr::V6(ip.src_addr()),
                IpAddr::V6(ip.dst_addr()),
                ip.next_header(),
                ip.payload(),
            )
        }
        _ => return None,
    };
    let tcp = TcpPacket::new_checked(payload).ok()?;
    (protocol == IpProtocol::Tcp && tcp.syn() && !tcp.ack()).then_some(Tuple {
        source,
        source_port: tcp.src_port(),
        destination,
        destination_port: tcp.dst_port(),
    })
}

fn attach(
    store: &DnsStore,
    sender: &UnboundedSender<Connection>,
    local: &mut dyn FnMut(SocketAddr, SocketAddr) -> bool,
    sockets: &mut SocketSet<'_>,
    pending: &mut BTreeMap<Tuple, Pending>,
) {
    for connection in pending.values_mut() {
        let socket = sockets.get_mut::<tcp::Socket>(connection.handle);
        if !store.on() {
            socket.abort();
            continue;
        }
        if connection.stream.is_some()
            || !matches!(socket.state(), State::Established | State::CloseWait)
        {
            continue;
        }
        let allowed = socket
            .remote_endpoint()
            .zip(socket.local_endpoint())
            .is_some_and(|(remote, at)| {
                local(
                    SocketAddr::new(remote.addr.into(), remote.port),
                    SocketAddr::new(at.addr.into(), at.port),
                )
            });
        let handed = socket
            .local_endpoint()
            .filter(|_| allowed)
            .and_then(|at| store.name_at_interface(at.addr.into()))
            .and_then(|name| hand_over(sender, name));
        match handed {
            Some(stream) => connection.stream = Some(stream),
            None => socket.abort(),
        }
    }
}

fn hand_over(sender: &UnboundedSender<Connection>, name: SocketName) -> Option<TcpStream> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let ours = TcpStream::connect(listener.local_addr().ok()?).ok()?;
    let (theirs, _) = listener.accept().ok()?;
    ours.set_nonblocking(true).ok()?;
    theirs.set_nonblocking(true).ok()?;
    sender
        .send(Connection {
            name,
            stream: theirs,
        })
        .ok()?;
    Some(ours)
}

fn pump(socket: &mut tcp::Socket<'_>, connection: &mut Pending, buffer: &mut [u8]) -> bool {
    let Some(stream) = connection.stream.as_mut() else {
        return false;
    };
    let mut work = false;
    if socket.can_recv() {
        match socket.recv(|data| match stream.write(data) {
            Ok(size) => (size, Ok(())),
            Err(error) => (0, Err(error)),
        }) {
            Ok(Ok(())) => work = true,
            Ok(Err(error)) if error.kind() == io::ErrorKind::WouldBlock => {}
            _ => connection.failed = true,
        }
    } else if !socket.may_recv() && !connection.passed_end_on {
        connection.passed_end_on = true;
        if stream.shutdown(Shutdown::Write).is_err() {
            connection.failed = true;
        }
        work = true;
    }
    let room = socket.send_capacity() - socket.send_queue();
    if !connection.read_end && room > 0 {
        let limit = room.min(buffer.len());
        match stream.read(&mut buffer[..limit]) {
            Ok(0) => {
                connection.read_end = true;
                socket.close();
                work = true;
            }
            Ok(size) => {
                if socket.send_slice(&buffer[..size]).is_err() {
                    connection.failed = true;
                }
                work = true;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => connection.failed = true,
        }
    }
    work
}

#[cfg(test)]
mod tests;
