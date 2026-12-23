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
const MAX_PENDING: usize = 256;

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

struct TunDevice {
    tun: tun_rs::SyncDevice,
    incoming: VecDeque<Vec<u8>>,
    outgoing: VecDeque<Vec<u8>>,
}

impl TunDevice {
    fn open(name: &str) -> io::Result<Self> {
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
        if !std::fs::read_to_string(sysfs.join("owner")).is_ok_and(|value| value.trim() != "-1") {
            return Err(io::Error::other(format!(
                "TUN interface {name} has no persistent owner"
            )));
        }
        tun.set_nonblocking(true)?;
        Ok(Self {
            tun,
            incoming: VecDeque::new(),
            outgoing: VecDeque::new(),
        })
    }

    fn read(&mut self) -> io::Result<bool> {
        let mut buffer = vec![0; BUFFER];
        let mut read = false;
        loop {
            match self.tun.recv(&mut buffer) {
                Ok(0) => break,
                Ok(size) => {
                    self.incoming.push_back(buffer[..size].to_vec());
                    read = true;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(read)
    }

    fn flush(&mut self) -> io::Result<bool> {
        let mut written = false;
        while let Some(packet) = self.outgoing.front_mut() {
            match self.tun.send(packet) {
                Ok(0) => break,
                Ok(size) => {
                    let sent = size.min(packet.len());
                    packet.drain(..sent);
                    written = true;
                    if packet.is_empty() {
                        self.outgoing.pop_front();
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(written)
    }
}

impl Device for TunDevice {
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
        capabilities.max_transmission_unit = BUFFER;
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
    let mut device = TunDevice::open(name)?;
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
    let mut sockets = SocketSet::new(Vec::new());
    let mut pending = BTreeMap::<Tuple, Pending>::new();
    let mut buffer = vec![0; BUFFER];
    listening.store(true, Ordering::SeqCst);
    while !stop.load(Ordering::SeqCst) {
        let mut work = device.read()?;
        add_listeners(store, &device.incoming, &mut sockets, &mut pending);
        interface.poll(Instant::now(), &mut device, &mut sockets);
        work |= device.flush()?;
        attach(store, sender, &mut sockets, &mut pending);
        for connection in pending.values_mut() {
            let socket = sockets.get_mut::<tcp::Socket>(connection.handle);
            work |= pump(socket, connection, &mut buffer);
            if connection.failed {
                socket.abort();
            }
        }
        remove_closed(&mut sockets, &mut pending);
        if !work {
            thread::sleep(Duration::from_millis(1));
        }
    }
    Ok(())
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
            tcp::SocketBuffer::new(vec![0; BUFFER]),
            tcp::SocketBuffer::new(vec![0; BUFFER]),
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
