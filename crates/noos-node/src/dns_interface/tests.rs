use std::{
    net::Ipv6Addr,
    sync::{Mutex, PoisonError},
    time::Instant as Clock,
};

use tempfile::TempDir;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;

type Queue = Arc<Mutex<VecDeque<Vec<u8>>>>;

fn queue() -> Queue {
    Arc::default()
}

fn locked(queue: &Queue) -> std::sync::MutexGuard<'_, VecDeque<Vec<u8>>> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Pipe {
    inbox: Queue,
    outbox: Queue,
    refuse_sends: usize,
}

impl Pipe {
    fn new(inbox: &Queue, outbox: &Queue) -> Self {
        Self {
            inbox: inbox.clone(),
            outbox: outbox.clone(),
            refuse_sends: 0,
        }
    }
}

impl Packets for Pipe {
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let packet = locked(&self.inbox)
            .pop_front()
            .ok_or(io::ErrorKind::WouldBlock)?;
        buffer[..packet.len()].copy_from_slice(&packet);
        Ok(packet.len())
    }

    fn send(&mut self, packet: &[u8]) -> io::Result<usize> {
        if self.refuse_sends > 0 {
            self.refuse_sends -= 1;
            return Err(io::ErrorKind::WouldBlock.into());
        }
        locked(&self.outbox).push_back(packet.to_vec());
        Ok(packet.len())
    }
}

struct Broken {
    failing_read: bool,
    inbox: Option<Vec<u8>>,
}

impl Packets for Broken {
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.failing_read {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let packet = self.inbox.take().ok_or(io::ErrorKind::WouldBlock)?;
        buffer[..packet.len()].copy_from_slice(&packet);
        Ok(packet.len())
    }

    fn send(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

const CLIENT_PORT: u16 = 50_000;

fn named_store(dir: &TempDir) -> DnsStore {
    let store = DnsStore::open(dir.path().join("dns.json"), Ipv4Addr::new(127, 77, 0, 1));
    let names: Vec<SocketName> = vec!["web".parse().expect("a name")];
    store.assign(&names).expect("assign the name");
    store
        .assign_interface(&names, |_| false)
        .expect("give the name an address on the interface");
    store.set_on(true).expect("turn dns on");
    store
}

fn this_device(address: IpAddr) -> bool {
    address == IpAddr::V4(DNS_INTERFACE_NET) || address == IpAddr::V6(DNS_INTERFACE_NET6)
}

fn from_this_device(client: SocketAddr, _service: SocketAddr) -> bool {
    this_device(client.ip())
}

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
    ever_established: bool,
    to_relay: Queue,
}

impl Test {
    fn new() -> Self {
        Self::with(|_| ())
    }

    fn with(change: impl FnOnce(&mut Pipe)) -> Self {
        Self::with_local(change, from_this_device)
    }

    fn with_local(
        change: impl FnOnce(&mut Pipe),
        local: impl FnMut(SocketAddr, SocketAddr) -> bool + 'static,
    ) -> Self {
        let dir = TempDir::new().expect("a temp dir");
        let store = named_store(&dir);
        let (to_relay, to_client) = (queue(), queue());
        let mut relay_pipe = Pipe::new(&to_relay, &to_client);
        change(&mut relay_pipe);
        let relay = Relay::new(relay_pipe, local);
        let mut device = TunDevice::new(Pipe::new(&to_client, &to_relay));
        let sent = to_relay.clone();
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
            ever_established: false,
            to_relay: sent,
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

    fn step_client(&mut self) {
        self.device.read(&mut self.buffer).expect("client reads");
        self.interface
            .poll(Instant::now(), &mut self.device, &mut self.sockets);
        self.device.flush().expect("client writes");
        self.ever_established |= self.client().state() == State::Established;
    }

    fn step(&mut self) -> bool {
        self.step_client();
        self.relay
            .step(&self.store, &self.sender)
            .expect("the relay steps")
    }

    fn until(&mut self, mut done: impl FnMut(&mut Self) -> bool) -> bool {
        let deadline = Clock::now() + Duration::from_secs(20);
        while Clock::now() < deadline {
            self.step();
            if done(self) {
                return true;
            }
            thread::sleep(Duration::from_micros(200));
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

    fn connected(&mut self, address: IpAddr) -> TcpStream {
        self.connect(address);
        let connection = self.connection().expect("the connection reaches the node");
        assert_eq!(connection.name.as_str(), "web");
        connection.stream
    }

    fn received(&mut self, len: usize) -> Vec<u8> {
        let mut got = Vec::new();
        self.until(|test| {
            let socket = test.client();
            while socket.can_recv() {
                let mut buffer = [0; 4096];
                let size = socket.recv_slice(&mut buffer).expect("receive");
                got.extend_from_slice(&buffer[..size]);
            }
            got.len() >= len
        });
        got
    }

    fn settled(&mut self) {
        let mut quiet = 0;
        self.until(|test| {
            test.step_client();
            quiet = if test.step() { 0 } else { quiet + 1 };
            quiet > 20
        });
    }
}

fn take(stream: &mut TcpStream, got: &mut Vec<u8>) -> bool {
    let mut buffer = vec![0; 65_536];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return true,
            Ok(size) => got.extend_from_slice(&buffer[..size]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return false,
            Err(error) => panic!("reading from the node's end: {error}"),
        }
    }
}

fn read_from(stream: &mut TcpStream, test: &mut Test, len: usize) -> Vec<u8> {
    let mut got = Vec::new();
    test.until(|_| take(stream, &mut got) || got.len() >= len);
    got
}

fn write_in_background(stream: &TcpStream, bytes: Vec<u8>) -> thread::JoinHandle<()> {
    let mut stream = stream.try_clone().expect("a second handle");
    thread::spawn(move || {
        let mut at = 0;
        while at < bytes.len() {
            match stream.write(&bytes[at..]) {
                Ok(size) => at += size,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_micros(100));
                }
                Err(error) => panic!("writing to the client: {error}"),
            }
        }
    })
}

fn v4() -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(100, 77, 0, 1))
}

fn v6() -> IpAddr {
    IpAddr::V6(Ipv6Addr::new(0xfd6e, 0x6f6f, 0x7300, 0x77, 0, 0, 0, 1))
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|at| u8::try_from(at % 251).expect("a byte"))
        .collect()
}

#[test]
fn a_connection_to_either_address_of_a_name_carries_bytes_both_ways() {
    for address in [v4(), v6()] {
        let mut test = Test::new();
        let mut stream = test.connected(address);

        test.client().send_slice(b"hello").expect("send");
        assert_eq!(read_from(&mut stream, &mut test, 5), b"hello", "{address}");
        stream.write_all(b"world").expect("answer");
        assert_eq!(test.received(5), b"world", "{address}");
    }
}

#[test]
fn megabytes_cross_both_ways_whole_and_in_order() {
    let mut test = Test::new();
    let mut stream = test.connected(v4());
    let up = pattern(3 << 20);
    let mut sent = 0;
    let mut got = Vec::new();
    test.until(|test| {
        if sent < up.len() {
            sent += test.client().send_slice(&up[sent..]).expect("send");
        }
        take(&mut stream, &mut got);
        got.len() >= up.len()
    });
    assert!(
        got == up,
        "the node got {} of {} bytes in order",
        got.len(),
        up.len()
    );

    let down = pattern(3 << 20);
    let writer = write_in_background(&stream, down.clone());
    assert!(
        test.received(down.len()) == down,
        "the client got it all in order"
    );
    writer.join().expect("the writer");
}

#[test]
fn a_node_end_that_reads_late_still_gets_everything() {
    let mut test = Test::new();
    let mut stream = test.connected(v6());
    let up = pattern(8 << 20);
    let mut sent = 0;
    let sending = Clock::now() + Duration::from_secs(1);
    test.until(|test| {
        sent += test.client().send_slice(&up[sent..]).expect("send");
        Clock::now() > sending
    });
    let mut got = Vec::new();
    test.until(|test| {
        sent += test.client().send_slice(&up[sent..]).expect("send");
        take(&mut stream, &mut got);
        got.len() >= up.len()
    });
    assert!(
        got == up,
        "the node got {} of {} bytes in order",
        got.len(),
        up.len()
    );
}

#[test]
fn the_node_closing_its_end_closes_the_connection_and_frees_it() {
    let mut test = Test::new();
    let mut stream = test.connected(v4());
    stream.write_all(b"bye").expect("answer");
    drop(stream);

    assert_eq!(test.received(3), b"bye");
    assert!(
        test.until(|test| !test.client().may_recv()),
        "the client sees the end of the stream"
    );
    test.client().close();
    assert!(
        test.until(|test| test.relay.idle() == IDLE),
        "the relay frees the connection"
    );
}

#[test]
fn the_client_closing_its_end_ends_the_stream_to_the_node() {
    let mut test = Test::new();
    let mut stream = test.connected(v6());
    test.client().send_slice(b"last").expect("send");
    test.client().close();

    let mut got = Vec::new();
    assert!(
        test.until(|_| take(&mut stream, &mut got)),
        "the node sees the end of the stream"
    );
    assert_eq!(got, b"last");
    stream
        .write_all(b"after")
        .expect("the node may still answer");
    assert_eq!(test.received(5), b"after");
}

fn node_drops_its_end_unread() -> Test {
    let mut test = Test::new();
    let stream = test.connected(v4());
    test.client().send_slice(b"unread").expect("send");
    test.settled();
    drop(stream);
    test
}

fn client_sends_more(test: &mut Test) {
    for _ in 0..3 {
        let _ = test.client().send_slice(b"more");
        test.settled();
    }
}

fn reset(test: &mut Test) -> bool {
    test.until(|test| test.client().state() == State::Closed)
}

#[test]
fn the_node_dropping_its_end_unread_resets_the_connection() {
    let mut test = node_drops_its_end_unread();
    client_sends_more(&mut test);

    assert!(reset(&mut test), "the client's connection is reset");
}

#[test]
fn a_connection_to_an_address_without_a_name_reaches_nothing() {
    let mut test = Test::new();
    test.connect(IpAddr::V4(Ipv4Addr::new(100, 77, 0, 9)));

    assert!(
        test.connection().is_none(),
        "no connection reached the node"
    );
    assert!(!test.ever_established, "the client was never connected");
    assert!(
        !test.client().is_open(),
        "the client's connection was refused"
    );
}

fn closed_before_reaching_the_node(test: &mut Test) {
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
fn while_dns_is_off_a_connection_is_closed() {
    let mut test = Test::new();
    test.store.set_on(false).expect("turn dns off");
    test.connect(v4());

    closed_before_reaching_the_node(&mut test);
    assert!(!test.ever_established, "the client was never connected");
}

#[test]
fn turning_dns_off_closes_a_connection_that_was_made() {
    let mut test = Test::new();
    let _stream = test.connected(v4());
    test.store.set_on(false).expect("turn dns off");

    assert!(
        test.until(|test| test.client().state() == State::Closed),
        "the client's connection was reset"
    );
}

#[test]
fn the_relay_waits_longer_with_no_connections() {
    let mut test = Test::new();
    assert_eq!(test.relay.idle(), Duration::from_millis(10));
    let _stream = test.connected(v4());
    assert_eq!(test.relay.idle(), Duration::from_millis(1));
}

#[test]
fn a_step_says_whether_it_did_anything() {
    let mut test = Test::new();
    assert!(!test.step(), "nothing to do");
    test.connect(v4());
    test.step_client();
    assert!(
        test.relay.step(&test.store, &test.sender).expect("step"),
        "it answered the client"
    );
    let mut stream = test.connection().expect("the connection reaches the node");
    test.settled();

    stream.stream.write_all(b"news").expect("answer");
    thread::sleep(Duration::from_millis(20));
    assert!(
        test.relay.step(&test.store, &test.sender).expect("step"),
        "it took the node's bytes"
    );
}

#[test]
fn a_packet_that_is_not_tcp_is_read_but_answers_nothing() {
    let dir = TempDir::new().expect("a temp dir");
    let store = named_store(&dir);
    let (sender, _receiver) = unbounded_channel();
    let (to_relay, to_client) = (queue(), queue());
    let mut relay = Relay::new(Pipe::new(&to_relay, &to_client), from_this_device);
    locked(&to_relay).push_back(vec![
        0x45, 0, 0, 20, 0, 0, 0, 0, 64, 17, 0, 0, 100, 77, 0, 0, 100, 77, 0, 1,
    ]);

    assert!(
        relay.step(&store, &sender).expect("step"),
        "it read the packet"
    );
    assert!(locked(&to_client).is_empty(), "it answered nothing");
}

#[test]
fn a_packet_the_interface_cannot_take_yet_is_sent_later() {
    let mut test = Test::with(|pipe| pipe.refuse_sends = 3);
    let mut stream = test.connected(v4());
    stream.write_all(b"late").expect("answer");
    assert_eq!(test.received(4), b"late");
}

#[test]
fn the_interface_failing_fails_the_step() {
    let mut test = Test::new();
    test.connect(v4());
    test.step_client();
    let syn = locked(&test.to_relay)
        .pop_front()
        .expect("the client's SYN");
    for failing_read in [true, false] {
        let mut relay = Relay::new(
            Broken {
                failing_read,
                inbox: Some(syn.clone()),
            },
            from_this_device,
        );
        assert_eq!(
            relay
                .step(&test.store, &test.sender)
                .map_err(|error| error.kind()),
            Err(io::ErrorKind::BrokenPipe),
            "reading fails: {failing_read}"
        );
    }
}

fn task<P: Packets + 'static>(
    open: impl FnOnce() -> io::Result<P> + Send + 'static,
) -> (TempDir, InterfaceTask) {
    let dir = TempDir::new().expect("a temp dir");
    let store = Arc::new(named_store(&dir));
    let (sender, _receiver) = unbounded_channel();
    let task =
        InterfaceTask::spawn("noos-test0".to_owned(), open, store, sender).expect("start the task");
    (dir, task)
}

fn soon(done: impl Fn() -> bool) -> bool {
    let deadline = Clock::now() + Duration::from_secs(5);
    while Clock::now() < deadline {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn a_task_listens_until_it_is_stopped() {
    let (to_relay, to_client) = (queue(), queue());
    let pipe = Pipe::new(&to_relay, &to_client);
    let (_dir, mut task) = task(move || Ok(pipe));

    assert!(soon(|| task.listening()), "the task listens");
    assert!(!task.finished(), "the task runs");
    task.stop();
    assert!(task.finished(), "the task ended");
    assert!(!task.listening(), "the task no longer listens");
    assert_eq!(
        Arc::strong_count(&to_relay),
        1,
        "the task let the interface go"
    );
}

#[test]
fn dropping_a_task_stops_it() {
    let (to_relay, to_client) = (queue(), queue());
    let pipe = Pipe::new(&to_relay, &to_client);
    let (_dir, task) = task(move || Ok(pipe));
    assert!(soon(|| task.listening()), "the task listens");

    drop(task);

    assert_eq!(
        Arc::strong_count(&to_relay),
        1,
        "the task let the interface go"
    );
}

#[test]
fn a_task_that_cannot_open_the_interface_ends_without_listening() {
    let (_dir, task) = task(|| -> io::Result<Pipe> { Err(io::ErrorKind::PermissionDenied.into()) });

    assert!(soon(|| task.finished()), "the task ended");
    assert!(!task.listening(), "the task never listened");
}

#[test]
fn a_task_whose_interface_fails_ends() {
    let (_dir, task) = task(|| {
        Ok(Broken {
            failing_read: true,
            inbox: None,
        })
    });

    assert!(soon(|| task.finished()), "the task ended");
    assert!(!task.listening(), "the task no longer listens");
}

#[test]
fn an_interface_that_is_not_there_is_not_opened() {
    let Err(error) = open_tun("noos-absent9") else {
        panic!("noos-absent9 was opened");
    };

    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert_eq!(
        error.to_string(),
        "the interface noos-absent9 does not exist"
    );
}

#[test]
fn a_client_that_reads_late_still_gets_everything() {
    let mut test = Test::new();
    let stream = test.connected(v4());
    let down = pattern(4 << 20);
    let writer = write_in_background(&stream, down.clone());
    let waiting = Clock::now() + Duration::from_secs(1);
    test.until(|_| Clock::now() > waiting);

    assert!(
        test.received(down.len()) == down,
        "the client got it all in order"
    );
    writer.join().expect("the writer");
}

#[test]
fn the_node_resetting_its_end_resets_the_connection() {
    let mut test = node_drops_its_end_unread();

    assert!(reset(&mut test), "the client's connection is reset");
}

#[test]
fn bytes_the_client_sends_after_the_node_closed_its_end_reset_the_connection() {
    let mut test = Test::new();
    let stream = test.connected(v6());
    drop(stream);
    assert!(
        test.until(|test| !test.client().may_recv()),
        "the client sees the end of the stream"
    );
    client_sends_more(&mut test);

    assert!(reset(&mut test), "the client's connection is reset");
}

#[test]
fn a_connection_the_node_cannot_take_is_closed_and_freed() {
    let mut test = Test::new();
    test.sender = unbounded_channel().0;
    test.connect(v4());

    assert!(
        test.until(|test| !test.client().is_open()),
        "the client's connection was closed"
    );
    assert!(
        test.until(|test| test.relay.idle() == IDLE),
        "the relay frees the connection"
    );
}

fn client_syn(test: &mut Test) -> Vec<u8> {
    test.connect(v4());
    test.step_client();
    locked(&test.to_relay)
        .pop_front()
        .expect("the client's SYN")
}

fn with_flags(mut packet: Vec<u8>, syn: bool, ack: bool, rst: bool) -> Vec<u8> {
    let mut ip = Ipv4Packet::new_unchecked(&mut packet);
    let (source, destination) = (
        IpAddress::from(ip.src_addr()),
        IpAddress::from(ip.dst_addr()),
    );
    let mut tcp = TcpPacket::new_unchecked(ip.payload_mut());
    tcp.set_syn(syn);
    tcp.set_ack(ack);
    tcp.set_rst(rst);
    tcp.fill_checksum(&source, &destination);
    packet
}

fn sockets(test: &Test) -> usize {
    test.relay.sockets.iter().count()
}

#[test]
fn a_syn_that_comes_twice_takes_one_socket() {
    let mut test = Test::new();
    let syn = client_syn(&mut test);
    locked(&test.to_relay).extend([syn.clone(), syn]);

    test.relay.step(&test.store, &test.sender).expect("step");

    assert_eq!(sockets(&test), 1);
    assert_eq!(test.relay.pending.len(), 1);
}

#[test]
fn a_tcp_packet_that_does_not_open_a_connection_takes_no_socket() {
    let mut test = Test::new();
    let syn = client_syn(&mut test);
    for (ack, rst) in [(true, false), (false, true), (true, true)] {
        locked(&test.to_relay).push_back(with_flags(syn.clone(), false, ack, rst));
        test.relay.step(&test.store, &test.sender).expect("step");

        assert_eq!(sockets(&test), 0, "ack {ack}, rst {rst}");
        assert_eq!(test.relay.idle(), IDLE, "ack {ack}, rst {rst}");
    }
    locked(&test.to_relay).push_back(with_flags(syn, true, true, false));
    test.relay.step(&test.store, &test.sender).expect("step");
    assert_eq!(sockets(&test), 0, "a SYN-ACK takes no socket");
}

#[test]
fn a_pump_says_whether_it_moved_anything() {
    let mut test = Test::new();
    let mut stream = test.connected(v4());
    test.settled();
    let pumped = |test: &mut Test| {
        let relay = &mut test.relay;
        let connection = relay.pending.values_mut().next().expect("the connection");
        let socket = relay.sockets.get_mut::<tcp::Socket>(connection.handle);
        pump(socket, connection, &mut relay.buffer)
    };
    assert!(!pumped(&mut test), "nothing to move");

    test.client().send_slice(b"up").expect("send");
    test.step_client();
    test.relay
        .device
        .read(&mut test.relay.buffer)
        .expect("read");
    test.relay.interface.poll(
        Instant::now(),
        &mut test.relay.device,
        &mut test.relay.sockets,
    );
    assert!(pumped(&mut test), "it moved the client's bytes to the node");
    assert!(!pumped(&mut test), "nothing more to move");
    assert_eq!(read_from(&mut stream, &mut test, 2), b"up");
}

fn from_source(mut packet: Vec<u8>, source: Ipv4Addr) -> Vec<u8> {
    let mut ip = Ipv4Packet::new_unchecked(&mut packet);
    ip.set_src_addr(source);
    ip.fill_checksum();
    let destination = IpAddress::from(ip.dst_addr());
    let mut tcp = TcpPacket::new_unchecked(ip.payload_mut());
    tcp.fill_checksum(&IpAddress::from(source), &destination);
    packet
}

#[test]
fn a_connection_from_an_address_that_is_not_this_devices_reaches_nothing() {
    for address in [v4(), v6()] {
        let mut test = Test::with_local(|_| (), |_, _| false);
        test.connect(address);

        assert!(
            test.connection().is_none(),
            "no connection reached the node: {address}"
        );
        assert!(!test.ever_established, "the client was never connected");
        assert_eq!(
            test.client().state(),
            State::SynSent,
            "nothing answered the client: {address}"
        );
        assert_eq!(sockets(&test), 0, "{address}");
    }
}

#[test]
fn a_syn_forwarded_from_another_device_takes_no_socket() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let asking = asked.clone();
    let mut test = Test::with_local(
        |_| (),
        move |client: SocketAddr, _: SocketAddr| {
            let address = client.ip();
            asking
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(address);
            this_device(address)
        },
    );
    let syn = client_syn(&mut test);
    let forwarded = Ipv4Addr::new(10, 9, 9, 2);
    locked(&test.to_relay).push_back(from_source(syn.clone(), forwarded));

    test.relay.step(&test.store, &test.sender).expect("step");

    assert_eq!(sockets(&test), 0, "the forwarded SYN took no socket");
    assert!(test.relay.pending.is_empty());
    assert!(
        test.receiver.try_recv().is_err(),
        "nothing reached the node"
    );

    locked(&test.to_relay).push_back(syn);
    test.relay.step(&test.store, &test.sender).expect("step");
    assert_eq!(sockets(&test), 1, "the device's own SYN takes a socket");
    assert_eq!(
        *asked.lock().unwrap_or_else(PoisonError::into_inner),
        [IpAddr::V4(forwarded), IpAddr::V4(DNS_INTERFACE_NET)]
    );
}

#[test]
fn a_client_that_writes_and_closes_before_the_node_takes_it_is_still_served() {
    for address in [v4(), v6()] {
        let mut test = Test::new();
        test.connect(address);
        test.step_client();
        test.relay.step(&test.store, &test.sender).expect("step");
        test.step_client();
        assert_eq!(test.client().state(), State::Established, "{address}");
        test.client().send_slice(b"request").expect("send");
        test.client().close();
        for _ in 0..3 {
            test.step_client();
        }
        assert!(
            locked(&test.to_relay).len() >= 2,
            "the ACK, the request and the FIN wait for the relay together: {address}"
        );

        let mut stream = test
            .connection()
            .unwrap_or_else(|| panic!("the connection reaches the node: {address}"))
            .stream;
        let mut got = Vec::new();
        assert!(
            test.until(|_| take(&mut stream, &mut got)),
            "the node sees the end of the stream: {address}"
        );
        assert_eq!(got, b"request", "{address}");
        stream.write_all(b"answer").expect("answer");
        assert_eq!(test.received(6), b"answer", "{address}");
    }
}

#[test]
fn local_addresses_are_read_from_the_local_route_table() {
    let nets = local_nets(
        "local 10.9.9.9 dev uplink0 proto kernel scope host src 10.9.9.9 \n\
         local 127.0.0.0/8 dev lo proto kernel scope host src 127.0.0.1 \n\
         100.77.0.0 dev noos0 proto kernel scope host src 100.77.0.0 \n\
         local ::1 dev lo proto kernel metric 0 pref medium\n\
         local fd6e:6f6f:7300:77:: dev noos0 proto kernel metric 0 pref medium\n\
         broadcast 10.9.9.255 dev uplink0 proto kernel scope link src 10.9.9.9\n\
         local not-an-address dev eth0\n\
         local 10.0.0.0/33 dev eth0\n",
    );
    assert_eq!(
        nets,
        [
            ("10.9.9.9".parse().expect("an address"), 32),
            ("127.0.0.0".parse().expect("an address"), 8),
            ("100.77.0.0".parse().expect("an address"), 32),
            ("::1".parse().expect("an address"), 128),
            ("fd6e:6f6f:7300:77::".parse().expect("an address"), 128),
        ]
    );
}

#[test]
fn an_address_is_local_when_a_local_route_covers_it() {
    let mut local = LocalAddresses::new(
        || {
            "local 10.9.9.9 dev uplink0\nlocal 127.0.0.0/8 dev lo\nlocal fd6e:6f6f:7300:77:: dev noos0\n"
            .to_owned()
        },
        Duration::from_secs(3600),
    );
    for address in [
        "10.9.9.9",
        "127.0.0.1",
        "127.255.0.3",
        "fd6e:6f6f:7300:77::",
    ] {
        assert!(local.has(address.parse().expect("an address")), "{address}");
    }
    for address in [
        "10.9.9.2",
        "10.9.9.8",
        "128.0.0.1",
        "100.77.0.0",
        "fd6e:6f6f:7300:77::1",
        "::ffff:10.9.9.9",
    ] {
        assert!(
            !local.has(address.parse().expect("an address")),
            "{address}"
        );
    }
}

#[test]
fn local_addresses_are_read_again_only_after_a_while() {
    let reads = Arc::new(Mutex::new(0));
    let counting = reads.clone();
    let mut texts = vec!["local 10.9.9.3 dev eth0\n", ""].into_iter();
    let read = move || {
        *counting.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        texts.next().unwrap_or_default().to_owned()
    };
    let count = || *reads.lock().unwrap_or_else(PoisonError::into_inner);

    let mut slow = LocalAddresses::new(read, Duration::from_secs(3600));
    assert!(slow.has("10.9.9.3".parse().expect("an address")));
    assert_eq!(count(), 1, "the first question reads the table");
    assert!(!slow.has("10.9.9.4".parse().expect("an address")));
    assert_eq!(count(), 1, "an unknown address soon after reads nothing");

    let mut texts = vec!["", "local 10.9.9.4 dev eth0\n"].into_iter();
    let mut quick = LocalAddresses::new(
        move || texts.next().unwrap_or_default().to_owned(),
        Duration::ZERO,
    );
    assert!(!quick.has("10.9.9.4".parse().expect("an address")));
    assert!(
        quick.has("10.9.9.4".parse().expect("an address")),
        "an address added since is found once the table is read again"
    );
}

fn destinations(queue: &Queue) -> Vec<IpAddr> {
    locked(queue)
        .iter()
        .filter_map(|packet| Ipv4Packet::new_checked(packet.as_slice()).ok())
        .map(|ip| IpAddr::V4(ip.dst_addr()))
        .collect()
}

#[test]
fn a_forwarded_syn_before_a_local_one_in_one_batch_takes_nothing_from_it() {
    let mut test = Test::new();
    let syn = client_syn(&mut test);
    let forwarded = Ipv4Addr::new(10, 9, 9, 2);
    locked(&test.to_relay).extend([from_source(syn.clone(), forwarded), syn]);
    let to_client = test.relay.device.tun.outbox.clone();

    test.relay.step(&test.store, &test.sender).expect("step");

    let answered = destinations(&to_client);
    assert!(
        !answered.contains(&IpAddr::V4(forwarded)),
        "nothing was sent to the forwarded client: {answered:?}"
    );
    assert_eq!(
        answered,
        [IpAddr::V4(DNS_INTERFACE_NET)],
        "the local client is answered"
    );
    assert_eq!(sockets(&test), 1);
    let mut stream = test
        .connection()
        .expect("the local client's connection reaches the node")
        .stream;
    assert!(test.ever_established, "the local client is connected");
    test.client().send_slice(b"mine").expect("send");
    assert_eq!(read_from(&mut stream, &mut test, 4), b"mine");
}

#[test]
fn a_connection_whose_client_is_no_longer_allowed_when_it_opens_is_not_handed_over() {
    let calls = Arc::new(Mutex::new(0));
    let counting = calls.clone();
    let mut test = Test::with_local(
        |_| (),
        move |client: SocketAddr, _: SocketAddr| {
            let address = client.ip();
            let mut calls = counting.lock().unwrap_or_else(PoisonError::into_inner);
            *calls += 1;
            *calls == 1 && this_device(address)
        },
    );
    test.connect(v4());

    closed_before_reaching_the_node(&mut test);
    assert!(
        *calls.lock().unwrap_or_else(PoisonError::into_inner) >= 2,
        "the client was checked again before the node took it"
    );
}

#[test]
fn a_local_address_that_goes_away_is_not_trusted_once_the_table_is_read_again() {
    let mut texts = vec!["local 10.9.9.4 dev eth0\n", ""].into_iter();
    let mut local = LocalAddresses::new(
        move || texts.next().unwrap_or_default().to_owned(),
        Duration::ZERO,
    );
    assert!(local.has("10.9.9.4".parse().expect("an address")));
    assert!(
        !local.has("10.9.9.4".parse().expect("an address")),
        "an address another device took since is not this device's"
    );
}

const TCP: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 18797 1 0000000000000000 100 0 0 10 0
   1: 00004D64:C350 01004D64:0050 02 00000001:00000000 01:00000064 00000002  1000        0 0 1 0000000000000000 100 0 0 10 -1
   2: 1604A8C0:CD98 6E00C8C0:0050 01 00000000:00000000 02:000003F7 00000000     0        0 22930 2 0000000000000000 33 4 30 10 -1
";

const TCP6: &str = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000000000000:0016 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 18797 1 0000000000000000 100 0 0 10 0
   1: 6F6F6EFD770000730000000000000000:C351 6F6F6EFD770000730000000001000000:01BB 02 00000001:00000000 01:00000064 00000002  1000        0 0 1 0000000000000000 100 0 0 10 -1
   2: 0000000000000000FFFF00001604A8C0:C352 0000000000000000FFFF000001004D64:0016 02 00000001:00000000 01:00000064 00000002  1000        0 0 1 0000000000000000 100 0 0 10 -1
   3: not-a-socket
";

fn at(text: &str) -> SocketAddr {
    text.parse().expect("a socket address")
}

#[test]
fn the_sockets_of_this_device_are_read_from_its_tcp_tables() {
    assert_eq!(
        opened_sockets(TCP),
        [
            (at("0.0.0.0:22"), at("0.0.0.0:0")),
            (at("100.77.0.0:50000"), at("100.77.0.1:80")),
            (at("192.168.4.22:52632"), at("192.168.0.110:80")),
        ]
    );
    assert_eq!(
        opened_sockets(TCP6),
        [
            (at("[::]:22"), at("[::]:0")),
            (
                at("[fd6e:6f6f:7300:77::]:50001"),
                at("[fd6e:6f6f:7300:77::1]:443")
            ),
            (at("192.168.4.22:50002"), at("100.77.0.1:22")),
        ],
        "an IPv6 socket's IPv4 connection is read as IPv4"
    );
}

#[test]
fn a_connection_was_opened_here_only_when_a_socket_of_this_device_has_its_ends() {
    let tables = format!("{TCP}{TCP6}");
    for (client, service) in [
        ("100.77.0.0:50000", "100.77.0.1:80"),
        ("[fd6e:6f6f:7300:77::]:50001", "[fd6e:6f6f:7300:77::1]:443"),
        ("192.168.4.22:50002", "100.77.0.1:22"),
    ] {
        assert!(
            opened_here(&tables, at(client), at(service)),
            "{client} to {service}"
        );
    }
    for (client, service) in [
        ("100.77.0.0:50001", "100.77.0.1:80"),
        ("100.77.0.0:50000", "100.77.0.1:81"),
        ("100.77.0.0:50000", "100.77.0.2:80"),
        ("192.168.4.22:50000", "100.77.0.1:80"),
        ("10.9.9.2:50000", "100.77.0.1:80"),
        ("0.0.0.0:22", "0.0.0.0:0"),
    ] {
        assert!(
            !opened_here(&tables, at(client), at(service)),
            "{client} to {service}: a device address alone is not enough"
        );
    }
}
