//! DNS lookups of the network's services by name: while `noos dns` is on, the node answers DNS
//! queries over UDP and TCP on `127.0.0.1:53` on Windows and `127.0.0.1:5380` elsewhere, or on the
//! loopback address and port in `NOOS_DNS_ADDRESS`, and a query of type A for
//! `<SERVICE>.<NETWORK>.noos` is answered with the address `noos dns` shows for `<SERVICE>`.
//!
//! This node is the `noos` binary's; the members are nodes inside the test ([`Inviter`],
//! [`Member`]). The queries are DNS messages of the test's own ([`Message`]), sent over UDP, and
//! over TCP with the two-byte length before each message, as RFC 1035 has them. Every lookup a test
//! expects is made over both, and both must give the same answer. Every address is a TCP or UDP
//! address on loopback, so the tests run on Linux, macOS and Windows alike.
//!
//! Each node answers on `127.0.0.1` at a port of its own ([`dns_port`]), so that no two tests'
//! nodes take the same one; only [`the_default_address_is_port_53_on_windows_and_5380_elsewhere`]
//! uses the default.
//!
//! A name in a DNS message is a list of labels; the final `.` a person writes, as in
//! `web.reno.noos.`, is how the empty root label at its end is written, so `web.reno.noos` and
//! `web.reno.noos.` are the same query on the wire. The tests ask both all the same.
//!
//! Choices the issue leaves open, made here:
//!
//! - Every answer copies the query's ID, its question as asked, letters' case included, and its
//!   RD (recursion desired) bit, and has QR set, opcode 0, TC, RA and the Z bits clear, and no
//!   records in the authority or additional sections. An answer for a name ending in `.noos` has
//!   AA (authoritative answer) set, the A record's name being the question's as asked; a `REFUSED`
//!   one doesn't.
//! - `noos`, alone, doesn't end in `.noos`, so it is `REFUSED`, like the root name.
//! - A name `NOOS_DNS_ADDRESS` names more than one address for, `localhost`, is answered on each,
//!   127.0.0.1 and, where this machine has it, `::1`.
//! - When the node can listen on only some of what it answers on, such as on TCP but not UDP, or
//!   on `::1` but not 127.0.0.1, it answers on those, and `noos dns` says `not answering` until it
//!   listens on all of them.
//! - A port in use doesn't stop the node from starting, unlike `NOOS_9P_ADDRESS`'s: `noos dns` says
//!   `not answering` until it is free.
//! - An invalid `NOOS_DNS_ADDRESS` fails every command, as an invalid `NOOS_9P_ADDRESS` does, also
//!   while DNS is off and when a node is already running.

use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    process::Output,
    sync::atomic::{AtomicU16, Ordering},
    thread,
    time::{Duration, Instant},
};

use noos_node::ENV_DNS_ADDRESS;
use tempfile::TempDir;

use crate::common::{Inviter, Noos, node_running};
use crate::services::{Member, services};
use crate::tcp::{free_port, has_ipv6, v4, v6};

/// How long a test waits for something the node does within 10 seconds, and for an answer.
const WAIT: Duration = Duration::from_secs(10);

/// How long one attempt of a lookup that is retried may take, a fraction of [`WAIT`]: a query
/// lost before the node listens, which the system may not report, costs little, and the next
/// attempt follows, until the deadline passes.
const PROBE: Duration = Duration::from_secs(1);

/// What a command prints for a value of `NOOS_DNS_ADDRESS` it doesn't take.
fn invalid(value: &str) -> String {
    format!(
        "noos: NOOS_DNS_ADDRESS is '{value}'; it takes a loopback address such as 127.0.0.1:5380\n"
    )
}

// Record types, from RFC 1035 and the RFCs that added the others.
const A: u16 = 1;
const NS: u16 = 2;
const CNAME: u16 = 5;
const SOA: u16 = 6;
const MX: u16 = 15;
const TXT: u16 = 16;
const AAAA: u16 = 28;
const SRV: u16 = 33;
const HTTPS: u16 = 65;
const ANY: u16 = 255;

/// The class every query here asks in: the Internet.
const IN: u16 = 1;

// The header's flags.
const QR: u16 = 0x8000;
const AA: u16 = 0x0400;
const RD: u16 = 0x0100;

// Response codes.
const NOERROR: u16 = 0;
const NXDOMAIN: u16 = 3;
const REFUSED: u16 = 5;

/// A port nothing listens on right now, over TCP and UDP, on 127.0.0.1 and, where this machine
/// has it, on `::1`: where a test's node answers DNS queries.
pub(crate) fn dns_port() -> u16 {
    loop {
        let port = free_port();
        let free =
            UdpSocket::bind(v4(port)).is_ok() && (!has_ipv6() || UdpSocket::bind(v6(port)).is_ok());
        if free {
            return port;
        }
    }
}

/// Have `run`'s node answer DNS queries on `127.0.0.1` at a [`dns_port`] of its own, and return
/// that address as `noos dns` shows it.
pub(crate) fn answer_on_a_port_of_its_own(run: &mut Noos) -> String {
    let address = format!("127.0.0.1:{}", dns_port());
    run.env(ENV_DNS_ADDRESS, &address);
    address
}

/// The `NOOS_DNS_ADDRESS` `run` gives its node, as `noos dns` shows it.
pub(crate) fn dns_at(run: &Noos) -> String {
    run.std_command()
        .get_envs()
        .find(|(key, _)| *key == ENV_DNS_ADDRESS)
        .and_then(|(_, value)| value)
        .and_then(|value| value.to_str())
        .map(str::to_owned)
        .expect("the run has a NOOS_DNS_ADDRESS")
}

/// One question of a DNS message.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Question {
    /// The name, its labels joined by `.`, letters' case kept, with no final `.`: the root is
    /// empty.
    name: String,
    qtype: u16,
    class: u16,
}

/// One record of a DNS message.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    /// As [`Question::name`].
    name: String,
    rtype: u16,
    class: u16,
    ttl: u32,
    data: Vec<u8>,
}

/// A DNS message, as RFC 1035 lays it out.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Message {
    id: u16,
    /// The header's second 16 bits: QR, opcode, AA, TC, RD, RA, Z and the response code.
    flags: u16,
    questions: Vec<Question>,
    answers: Vec<Record>,
    authorities: Vec<Record>,
    additionals: Vec<Record>,
}

/// A query for `name`, as a person writes it, of type `qtype`, with RD set when `rd`.
fn query(name: &str, qtype: u16, rd: bool) -> Message {
    static NEXT_ID: AtomicU16 = AtomicU16::new(0x4e00);
    Message {
        id: NEXT_ID.fetch_add(1, Ordering::SeqCst),
        flags: if rd { RD } else { 0 },
        questions: vec![Question {
            name: name.strip_suffix('.').unwrap_or(name).to_owned(),
            qtype,
            class: IN,
        }],
        answers: Vec::new(),
        authorities: Vec::new(),
        additionals: Vec::new(),
    }
}

/// `name` in the wire's form: each label after its length, then the empty root label.
fn encode_name(name: &str, bytes: &mut Vec<u8>) {
    if !name.is_empty() {
        for label in name.split('.') {
            bytes.push(u8::try_from(label.len()).expect("a label of at most 63 bytes"));
            bytes.extend_from_slice(label.as_bytes());
        }
    }
    bytes.push(0);
}

/// `message` as bytes, with no compression.
fn encode(message: &Message) -> Vec<u8> {
    let mut bytes = Vec::new();
    for value in [
        message.id,
        message.flags,
        u16::try_from(message.questions.len()).expect("a length that fits"),
        u16::try_from(message.answers.len()).expect("a length that fits"),
        u16::try_from(message.authorities.len()).expect("a length that fits"),
        u16::try_from(message.additionals.len()).expect("a length that fits"),
    ] {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    for question in &message.questions {
        encode_name(&question.name, &mut bytes);
        bytes.extend_from_slice(&question.qtype.to_be_bytes());
        bytes.extend_from_slice(&question.class.to_be_bytes());
    }
    assert!(
        message.answers.is_empty() && message.authorities.is_empty(),
        "a query has no records"
    );
    assert!(message.additionals.is_empty(), "a query has no records");
    bytes
}

/// Reads a DNS message, compression pointers and all.
struct Decoder<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Decoder<'_> {
    fn take(&mut self, count: usize) -> Result<&[u8], String> {
        let end = self.at + count;
        let taken = self
            .bytes
            .get(self.at..end)
            .ok_or_else(|| format!("the message ends at byte {}", self.bytes.len()))?;
        self.at = end;
        Ok(taken)
    }

    fn u16(&mut self) -> Result<u16, String> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// The name at the current position, following pointers, at most 255 bytes of it.
    fn name(&mut self) -> Result<String, String> {
        let mut labels: Vec<String> = Vec::new();
        let mut at = self.at;
        let mut jumped = false;
        let mut length = 0;
        loop {
            let len = *self.bytes.get(at).ok_or("a name runs past the message")? as usize;
            if len & 0xc0 == 0xc0 {
                let low = *self
                    .bytes
                    .get(at + 1)
                    .ok_or("a pointer runs past the message")?;
                if !jumped {
                    self.at = at + 2;
                    jumped = true;
                }
                let target = ((len & 0x3f) << 8) | low as usize;
                if target >= at {
                    return Err(format!("a pointer at byte {at} doesn't point back"));
                }
                at = target;
                continue;
            }
            if len & 0xc0 != 0 {
                return Err(format!("a label at byte {at} has an unknown type"));
            }
            length += len + 1;
            if length > 255 {
                return Err("a name is over 255 bytes".to_owned());
            }
            if len == 0 {
                if !jumped {
                    self.at = at + 1;
                }
                return Ok(labels.join("."));
            }
            let label = self
                .bytes
                .get(at + 1..at + 1 + len)
                .ok_or("a label runs past the message")?;
            labels.push(String::from_utf8(label.to_vec()).map_err(|err| err.to_string())?);
            at += 1 + len;
        }
    }

    fn record(&mut self) -> Result<Record, String> {
        let name = self.name()?;
        let rtype = self.u16()?;
        let class = self.u16()?;
        let ttl = self.u32()?;
        let len = self.u16()? as usize;
        let data = self.take(len)?.to_vec();
        Ok(Record {
            name,
            rtype,
            class,
            ttl,
            data,
        })
    }
}

/// The message `bytes` holds, all of them.
fn decode(bytes: &[u8]) -> Result<Message, String> {
    let mut decoder = Decoder { bytes, at: 0 };
    let id = decoder.u16()?;
    let flags = decoder.u16()?;
    let counts = [
        decoder.u16()?,
        decoder.u16()?,
        decoder.u16()?,
        decoder.u16()?,
    ];
    let mut questions = Vec::new();
    for _ in 0..counts[0] {
        let name = decoder.name()?;
        let qtype = decoder.u16()?;
        let class = decoder.u16()?;
        questions.push(Question { name, qtype, class });
    }
    let mut sections = [Vec::new(), Vec::new(), Vec::new()];
    for (section, count) in sections.iter_mut().zip(&counts[1..]) {
        for _ in 0..*count {
            section.push(decoder.record()?);
        }
    }
    if decoder.at != bytes.len() {
        return Err(format!(
            "{} bytes follow the message",
            bytes.len() - decoder.at
        ));
    }
    let [answers, authorities, additionals] = sections;
    Ok(Message {
        id,
        flags,
        questions,
        answers,
        authorities,
        additionals,
    })
}

/// How a query is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Udp,
    Tcp,
}

/// Both of them.
const BOTH: [Transport; 2] = [Transport::Udp, Transport::Tcp];

/// Send `message` to `server` over `transport`, and read the message that answers it, waiting up
/// to `timeout` to connect and as long for each read.
fn exchange(
    transport: Transport,
    server: SocketAddr,
    message: &Message,
    timeout: Duration,
) -> Result<Message, String> {
    let bytes = encode(message);
    let answer = match transport {
        Transport::Udp => {
            let local: SocketAddr = if server.is_ipv4() { v4(0) } else { v6(0) };
            let socket = UdpSocket::bind(local).map_err(|err| format!("bind {local}: {err}"))?;
            socket
                .connect(server)
                .map_err(|err| format!("connect to {server}: {err}"))?;
            socket
                .set_read_timeout(Some(timeout))
                .expect("a read timeout");
            socket
                .send(&bytes)
                .map_err(|err| format!("send to {server}: {err}"))?;
            let mut buffer = vec![0; 65_535];
            let len = socket
                .recv(&mut buffer)
                .map_err(|err| format!("no answer from {server} over UDP: {err}"))?;
            buffer.truncate(len);
            buffer
        }
        Transport::Tcp => {
            let mut stream = TcpStream::connect_timeout(&server, timeout)
                .map_err(|err| format!("connect to {server}: {err}"))?;
            stream
                .set_read_timeout(Some(timeout))
                .expect("a read timeout");
            let mut framed = u16::try_from(bytes.len())
                .expect("a length that fits")
                .to_be_bytes()
                .to_vec();
            framed.extend_from_slice(&bytes);
            stream
                .write_all(&framed)
                .map_err(|err| format!("send to {server}: {err}"))?;
            let mut len = [0; 2];
            stream
                .read_exact(&mut len)
                .map_err(|err| format!("no answer from {server} over TCP: {err}"))?;
            let mut buffer = vec![0; u16::from_be_bytes(len) as usize];
            stream
                .read_exact(&mut buffer)
                .map_err(|err| format!("a short answer from {server} over TCP: {err}"))?;
            buffer
        }
    };
    decode(&answer).map_err(|err| format!("{answer:?} is not a DNS message: {err}"))
}

/// What a lookup is answered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// One A record with this address and a TTL of 10 seconds, and no error.
    A(Ipv4Addr),
    /// No records and no error.
    NoRecords,
    /// `NXDOMAIN`, with no records.
    NxDomain,
    /// `REFUSED`, with no records.
    Refused,
}

/// The answer to `query` that `outcome` is: see the module's documentation.
fn expected(query: &Message, outcome: Outcome) -> Message {
    let question = query.questions[0].clone();
    let (authoritative, rcode) = match outcome {
        Outcome::A(_) | Outcome::NoRecords => (AA, NOERROR),
        Outcome::NxDomain => (AA, NXDOMAIN),
        Outcome::Refused => (0, REFUSED),
    };
    let answers = match outcome {
        Outcome::A(address) => vec![Record {
            name: question.name.clone(),
            rtype: A,
            class: IN,
            ttl: 10,
            data: address.octets().to_vec(),
        }],
        _ => Vec::new(),
    };
    Message {
        id: query.id,
        flags: QR | authoritative | (query.flags & RD) | rcode,
        questions: vec![question],
        answers,
        authorities: Vec::new(),
        additionals: Vec::new(),
    }
}

/// Look `name` up at `server`, as type `qtype`, with RD set when `rd`, over each of `transports`,
/// and say how an answer differs from `outcome`, if one does. Each exchange waits up to
/// `timeout`.
fn check(
    server: SocketAddr,
    transports: &[Transport],
    name: &str,
    qtype: u16,
    rd: bool,
    outcome: Outcome,
    timeout: Duration,
) -> Result<(), String> {
    for &transport in transports {
        let asked = query(name, qtype, rd);
        let answer = exchange(transport, server, &asked, timeout)
            .map_err(|err| format!("{name:?} type {qtype} over {transport:?}: {err}"))?;
        let expected = expected(&asked, outcome);
        if answer != expected {
            return Err(format!(
                "{name:?} type {qtype} over {transport:?} at {server}:\n\
                 answered flags {:#06x}: {answer:#?}\n\
                 expected flags {:#06x}: {expected:#?}",
                answer.flags, expected.flags
            ));
        }
    }
    Ok(())
}

/// Expect a lookup of `name` at `server`, as type `qtype`, to be answered with `outcome` now, over
/// UDP and TCP.
#[track_caller]
fn assert_lookup(server: SocketAddr, name: &str, qtype: u16, outcome: Outcome) {
    if let Err(err) = check(server, &BOTH, name, qtype, true, outcome, WAIT) {
        panic!("{err}");
    }
}

/// Wait up to 10 seconds for a lookup of `name` at `server`, as type `qtype`, to be answered with
/// `outcome` over each of `transports`, and fail with how the last answer differed if it never is.
/// Each attempt waits up to [`PROBE`] or the time left, whichever is less, so a query lost before
/// the node listens is asked again within the 10 seconds.
#[track_caller]
fn until_lookup_over(
    server: SocketAddr,
    transports: &[Transport],
    name: &str,
    qtype: u16,
    outcome: Outcome,
) {
    let deadline = Instant::now() + WAIT;
    let mut last = String::from("no answer yet");
    loop {
        let now = Instant::now();
        assert!(now < deadline, "within {WAIT:?}: {last}");
        let timeout = PROBE.min(deadline.saturating_duration_since(now));
        match check(server, transports, name, qtype, true, outcome, timeout) {
            Ok(()) => return,
            Err(err) => last = err,
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// [`until_lookup_over`] UDP and TCP.
#[track_caller]
fn until_lookup(server: SocketAddr, name: &str, qtype: u16, outcome: Outcome) {
    until_lookup_over(server, &BOTH, name, qtype, outcome);
}

/// Whether nothing answers at `server`: a test can bind its UDP port, and nothing accepts a TCP
/// connection there.
fn answers_nothing(server: SocketAddr) -> bool {
    UdpSocket::bind(server).is_ok() && TcpStream::connect_timeout(&server, WAIT).is_err()
}

/// Wait up to 10 seconds for nothing to answer at `server`.
#[track_caller]
fn until_answers_nothing(server: SocketAddr) {
    let deadline = Instant::now() + WAIT;
    while !answers_nothing(server) {
        assert!(
            Instant::now() < deadline,
            "something still answers at {server}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// What `noos <args>` exited with, printed and said.
fn run(noos: &mut Noos, args: &[&str]) -> Output {
    noos.reset_args()
        .args(args)
        .output()
        .expect("run the noos binary")
}

/// Run `noos <args>` and expect it to exit 0 and say nothing on stderr. Returns its stdout.
#[track_caller]
fn stdout_of(noos: &mut Noos, args: &[&str]) -> String {
    let output = run(noos, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "`noos {}` failed: {stderr}",
        args.join(" ")
    );
    assert_eq!(stderr, "", "`noos {}` said something", args.join(" "));
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

/// Run `noos <args>` and expect it to exit 0 and print nothing anywhere.
#[track_caller]
fn quiet(noos: &mut Noos, args: &[&str]) {
    assert_eq!(
        stdout_of(noos, args),
        "",
        "`noos {}` printed",
        args.join(" ")
    );
}

/// Run `noos <args>`, which must exit within a minute, as a node that fails to start does rather
/// than run: its exit code, stdout and stderr.
fn run_to_exit(noos: &mut Noos, args: &[&str]) -> (Option<i32>, String, String) {
    let mut running = noos.reset_args().args(args).spawn();
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = running.try_wait() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "`noos {}` is still running",
            args.join(" ")
        );
        thread::sleep(Duration::from_millis(50));
    };
    (status.code(), running.stdout_text(), running.stderr_text())
}

/// The first line `noos dns` prints, without its newline.
fn first_line(noos: &mut Noos) -> String {
    stdout_of(noos, &["dns"])
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// Wait up to 10 seconds for `noos dns` to print `expected` as its first line.
#[track_caller]
fn until_first_line(noos: &mut Noos, expected: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let shown = first_line(noos);
        if shown == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`noos dns` printed {shown:?} first, not {expected:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// The address `noos dns` shows for `name`, or `None` when it has no line for it.
fn shown_address(noos: &mut Noos, name: &str) -> Option<Ipv4Addr> {
    stdout_of(noos, &["dns"]).lines().skip(1).find_map(|line| {
        let mut columns = line.split_whitespace();
        if columns.next() != Some(name) {
            return None;
        }
        let address = columns.next().expect("an address and port");
        let (address, _port) = address.rsplit_once(':').expect("<ADDRESS>:<PORT>");
        Some(address.parse().expect("an IPv4 address"))
    })
}

/// Wait up to 10 seconds for `noos dns` to have a line for `name`, and return the address it shows.
#[track_caller]
fn until_listed(noos: &mut Noos, name: &str) -> Ipv4Addr {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(address) = shown_address(noos, name) {
            return address;
        }
        assert!(
            Instant::now() < deadline,
            "`noos dns` has no line for {name}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// Wait up to 10 seconds for `noos dns` to have no line for `name`.
#[track_caller]
fn until_unlisted(noos: &mut Noos, name: &str) {
    let deadline = Instant::now() + WAIT;
    while shown_address(noos, name).is_some() {
        assert!(
            Instant::now() < deadline,
            "`noos dns` still has a line for {name}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// Wait up to 10 seconds for `noos services` to list `name` with no port.
#[track_caller]
fn until_listed_without_a_port(noos: &mut Noos, name: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let listed = services(noos);
        let found = listed.lines().any(|line| {
            let mut columns = line.split_whitespace();
            columns.next() == Some(name) && columns.next() == Some("-")
        });
        if found {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`noos services` doesn't list {name} with no port:\n{listed}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// Wait up to 10 seconds for `noos net name` to print `expected`.
#[track_caller]
fn until_network_name(noos: &mut Noos, expected: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let shown = stdout_of(noos, &["net", "name"]);
        if shown == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`noos net name` printed {shown:?}, not {expected:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// `tcp:127.0.0.1:<port>`, at a port nothing listens on: an address to expose a name at. Lookups
/// never connect to it.
fn somewhere() -> String {
    format!("tcp:127.0.0.1:{}", free_port())
}

/// This node, run by the `noos` binary, in a network with an inviter, answering DNS queries on
/// `127.0.0.1` at a [`dns_port`] of its own, with DNS on, and answering.
///
/// Its fields go in the order they stop: this node before its `NOOS_HOME`.
struct Joined {
    run: Noos,
    _home: TempDir,
    inviter: Inviter,
    /// Where it answers DNS queries.
    server: SocketAddr,
}

impl Joined {
    /// The network has no name.
    fn start() -> Self {
        let inviter = Inviter::spawn();
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut run = Noos::in_dir(&home);
        let shown = answer_on_a_port_of_its_own(&mut run);
        quiet(&mut run, &["join", &inviter.invite().to_string()]);
        quiet(&mut run, &["dns", "on"]);
        until_first_line(&mut run, &format!("on, answering on {shown}"));
        Self {
            run,
            _home: home,
            inviter,
            server: shown.parse().expect("a socket address"),
        }
    }

    /// The network is named `reno`, by this node.
    fn named() -> Self {
        let mut joined = Self::start();
        quiet(&mut joined.run, &["net", "name", "reno"]);
        joined
    }
}

/// A lookup of type A for `<SERVICE>.<NETWORK>.noos` is answered, over UDP and TCP, with one A
/// record: the address `noos dns` shows for the service, with a TTL of 10 seconds. That holds for
/// this node's services and for a member's alike. The answer copies the query's RD bit, set or
/// not.
#[test]
fn a_services_name_is_answered_with_its_address() {
    let mut nodes = Joined::named();
    quiet(&mut nodes.run, &["expose", "web", &somewhere()]);
    quiet(&mut nodes.run, &["expose", "api", &somewhere()]);
    nodes.inviter.node().expose_tcp("db", &somewhere());

    let web = until_listed(&mut nodes.run, "web");
    let api = until_listed(&mut nodes.run, "api");
    let db = until_listed(&mut nodes.run, "db");
    assert_ne!(web, api);

    until_lookup(nodes.server, "web.reno.noos", A, Outcome::A(web));
    until_lookup(nodes.server, "api.reno.noos", A, Outcome::A(api));
    until_lookup(nodes.server, "db.reno.noos", A, Outcome::A(db));

    for (name, outcome) in [
        ("web.reno.noos", Outcome::A(web)),
        ("other.reno.noos", Outcome::NxDomain),
        ("example.com", Outcome::Refused),
    ] {
        if let Err(err) = check(nodes.server, &BOTH, name, A, false, outcome, WAIT) {
            panic!("with RD clear: {err}");
        }
    }
}

/// A name is looked up in any letter case, and with or without a final `.`: the answer's
/// question and A record have the name as it was asked.
#[test]
fn a_name_in_any_case_and_with_a_final_dot_is_answered() {
    let mut nodes = Joined::named();
    quiet(&mut nodes.run, &["expose", "web", &somewhere()]);
    let web = until_listed(&mut nodes.run, "web");
    until_lookup(nodes.server, "web.reno.noos", A, Outcome::A(web));

    for name in [
        "web.reno.noos.",
        "WEB.RENO.NOOS",
        "WEB.RENO.NOOS.",
        "Web.Reno.Noos",
        "wEb.rEnO.nOoS.",
        "web.RENO.noos",
    ] {
        assert_lookup(nodes.server, name, A, Outcome::A(web));
        assert_lookup(nodes.server, name, AAAA, Outcome::NoRecords);
    }
    for name in ["OTHER.RENO.NOOS", "web.Granite.Noos."] {
        assert_lookup(nodes.server, name, A, Outcome::NxDomain);
    }
    for name in ["EXAMPLE.COM.", "Web.Reno"] {
        assert_lookup(nodes.server, name, A, Outcome::Refused);
    }
}

/// A query of any other type for a service's name is answered with no records and no error.
#[test]
fn other_types_for_a_services_name_have_no_records() {
    let mut nodes = Joined::named();
    quiet(&mut nodes.run, &["expose", "web", &somewhere()]);
    let web = until_listed(&mut nodes.run, "web");
    until_lookup(nodes.server, "web.reno.noos", A, Outcome::A(web));

    for qtype in [NS, CNAME, SOA, MX, TXT, AAAA, SRV, HTTPS, ANY] {
        assert_lookup(nodes.server, "web.reno.noos", qtype, Outcome::NoRecords);
        assert_lookup(nodes.server, "Web.Reno.Noos.", qtype, Outcome::NoRecords);
    }
}

/// Every other name ending in `.noos` is `NXDOMAIN`, whatever its type: a name `noos dns` doesn't
/// list, one under another network's name, the network's own name, and names with more or fewer
/// labels.
#[test]
fn other_names_ending_in_noos_are_nxdomain() {
    let mut nodes = Joined::named();
    quiet(&mut nodes.run, &["expose", "web", &somewhere()]);
    let web = until_listed(&mut nodes.run, "web");
    until_lookup(nodes.server, "web.reno.noos", A, Outcome::A(web));

    for name in [
        "db.reno.noos",
        "web.granite.noos",
        "web.basalt.noos.",
        "reno.noos",
        "web.noos",
        "x.web.reno.noos",
        "web.reno.reno.noos",
        "web-reno.noos",
        "web_1.reno.noos",
        "reno.web.noos",
    ] {
        for qtype in [A, AAAA, TXT] {
            assert_lookup(nodes.server, name, qtype, Outcome::NxDomain);
        }
    }
}

/// A name that doesn't end in `.noos` is `REFUSED`, whatever its type: `noos` alone and the root
/// name included.
#[test]
fn names_not_ending_in_noos_are_refused() {
    let mut nodes = Joined::named();
    quiet(&mut nodes.run, &["expose", "web", &somewhere()]);
    let web = until_listed(&mut nodes.run, "web");
    until_lookup(nodes.server, "web.reno.noos", A, Outcome::A(web));

    for name in [
        "example.com",
        "example.com.",
        "web.reno.noos.example",
        "web.reno",
        "web.renonoos",
        "noos.example",
        "web",
        "noos",
        "",
        ".",
    ] {
        for qtype in [A, AAAA, MX] {
            assert_lookup(nodes.server, name, qtype, Outcome::Refused);
        }
    }
}

/// While the network has no name, every name ending in `.noos` is `NXDOMAIN`, and the others are
/// still `REFUSED`.
#[test]
fn a_network_with_no_name_has_no_names_under_noos() {
    let mut nodes = Joined::start();
    quiet(&mut nodes.run, &["expose", "web", &somewhere()]);
    until_listed(&mut nodes.run, "web");

    for name in ["web.reno.noos", "web.noos", "reno.noos", "WEB.RENO.NOOS."] {
        for qtype in [A, AAAA] {
            assert_lookup(nodes.server, name, qtype, Outcome::NxDomain);
        }
    }
    assert_lookup(nodes.server, "example.com", A, Outcome::Refused);
}

/// A node in no network has no network's name, so it too answers every name ending in `.noos`
/// with `NXDOMAIN`, though it lists its own services.
#[test]
fn a_node_in_no_network_has_no_names_under_noos() {
    let mut run = Noos::new();
    let shown = answer_on_a_port_of_its_own(&mut run);
    let server: SocketAddr = shown.parse().expect("a socket address");
    quiet(&mut run, &["expose", "web", &somewhere()]);
    quiet(&mut run, &["dns", "on"]);
    until_first_line(&mut run, &format!("on, answering on {shown}"));
    until_listed(&mut run, "web");

    for name in ["web.reno.noos", "web.noos", "WEB.RENO.NOOS."] {
        assert_lookup(server, name, A, Outcome::NxDomain);
    }
    assert_lookup(server, "example.com", A, Outcome::Refused);
}

/// Within 10 seconds of the network's name changing, by this node or a member, lookups give the
/// new name's answers, and the old name's are `NXDOMAIN`; once the name is cleared, all are.
#[test]
fn lookups_follow_the_networks_name() {
    let mut nodes = Joined::named();
    quiet(&mut nodes.run, &["expose", "web", &somewhere()]);
    let web = until_listed(&mut nodes.run, "web");
    until_lookup(nodes.server, "web.reno.noos", A, Outcome::A(web));

    quiet(&mut nodes.run, &["net", "name", "granite"]);
    until_lookup(nodes.server, "web.granite.noos", A, Outcome::A(web));
    until_lookup(nodes.server, "web.reno.noos", A, Outcome::NxDomain);

    nodes.inviter.node().set_network_name(Some("basalt"));
    until_network_name(&mut nodes.run, "basalt\n");
    until_lookup(nodes.server, "web.basalt.noos", A, Outcome::A(web));
    until_lookup(nodes.server, "web.granite.noos", A, Outcome::NxDomain);

    quiet(&mut nodes.run, &["net", "name", "--clear"]);
    until_lookup(nodes.server, "web.basalt.noos", A, Outcome::NxDomain);
    assert_lookup(nodes.server, "web.noos", A, Outcome::NxDomain);
}

/// Within 10 seconds of a service being exposed or unexposed, here or on a member, lookups give
/// the new answer. A name kept with no port, as only a member on the previous release gives, has
/// no line in `noos dns` and is `NXDOMAIN`, until it has a port.
#[test]
fn lookups_follow_the_services_and_their_ports() {
    let mut nodes = Joined::named();

    quiet(&mut nodes.run, &["expose", "api", &somewhere()]);
    let api = until_listed(&mut nodes.run, "api");
    until_lookup(nodes.server, "api.reno.noos", A, Outcome::A(api));
    quiet(&mut nodes.run, &["unexpose", "api"]);
    until_lookup(nodes.server, "api.reno.noos", A, Outcome::NxDomain);
    assert_lookup(nodes.server, "api.reno.noos", AAAA, Outcome::NxDomain);

    nodes.inviter.node().expose_tcp("db", &somewhere());
    let db = until_listed(&mut nodes.run, "db");
    until_lookup(nodes.server, "db.reno.noos", A, Outcome::A(db));
    nodes.inviter.node().unexpose("db");
    until_unlisted(&mut nodes.run, "db");
    until_lookup(nodes.server, "db.reno.noos", A, Outcome::NxDomain);

    let old = Member::join_with(&nodes.inviter, |config| {
        config.withhold(noos_node::Shared::ExposureTimes);
    });
    old.node.expose_tcp("old", &somewhere());
    until_listed_without_a_port(&mut nodes.run, "old");
    assert_eq!(shown_address(&mut nodes.run, "old"), None);
    assert_lookup(nodes.server, "old.reno.noos", A, Outcome::NxDomain);

    nodes.inviter.node().expose_tcp("old", &somewhere());
    let listed = until_listed(&mut nodes.run, "old");
    until_lookup(nodes.server, "old.reno.noos", A, Outcome::A(listed));
}

/// With `NOOS_DNS_ADDRESS` at `127.0.0.1`, `[::1]` or `localhost`, `noos dns` prints `on,
/// answering on <ADDRESS>:<PORT>` first, the address as it was given, and the node answers there,
/// on every address the host stands for, over UDP and TCP.
#[test]
fn the_node_answers_on_each_loopback_host() {
    let mut hosts = vec![("127.0.0.1", vec![v4 as fn(u16) -> SocketAddr])];
    if has_ipv6() {
        hosts.push(("[::1]", vec![v6]));
        hosts.push(("localhost", vec![v4, v6]));
    } else {
        hosts.push(("localhost", vec![v4]));
    }

    for (host, addrs) in hosts {
        let port = dns_port();
        let mut run = Noos::new();
        run.env(ENV_DNS_ADDRESS, format!("{host}:{port}"));
        quiet(&mut run, &["dns", "on"]);
        until_first_line(&mut run, &format!("on, answering on {host}:{port}"));

        for addr in &addrs {
            assert_lookup(addr(port), "example.com", A, Outcome::Refused);
            assert_lookup(addr(port), "web.reno.noos", A, Outcome::NxDomain);
        }

        quiet(&mut run, &["stop"]);
        for addr in &addrs {
            until_answers_nothing(addr(port));
        }
    }
}

/// The port a node answers DNS queries on without `NOOS_DNS_ADDRESS`, on `127.0.0.1`: 53 on
/// Windows, which sends lookups to port 53 only, and 5380 elsewhere.
const DEFAULT_PORT: u16 = if cfg!(windows) { 53 } else { 5380 };

/// Without `NOOS_DNS_ADDRESS`, or with it empty, the node answers on `127.0.0.1:53` on Windows,
/// and on `127.0.0.1:5380` elsewhere.
///
/// The one test that uses that port. Something else on this machine may hold it, such as the
/// owner's own node: then the test node can't listen there, and the test checks that `noos dns`
/// says so, at the default address, rather than that it answers.
#[test]
fn the_default_address_is_port_53_on_windows_and_5380_elsewhere() {
    let server = v4(DEFAULT_PORT);
    let shown = format!("127.0.0.1:{DEFAULT_PORT}");
    for empty in [false, true] {
        let free = default_port_is_free();
        let mut run = Noos::new();
        if empty {
            run.env(ENV_DNS_ADDRESS, "");
        }
        quiet(&mut run, &["dns", "on"]);
        if !free {
            until_first_line(&mut run, &format!("on, not answering on {shown}"));
            quiet(&mut run, &["stop"]);
            continue;
        }
        until_first_line(&mut run, &format!("on, answering on {shown}"));
        assert_lookup(server, "example.com", A, Outcome::Refused);

        quiet(&mut run, &["stop"]);
        until_answers_nothing(server);
    }
}

/// Whether a test can listen on the default address, [`DEFAULT_PORT`] on `127.0.0.1`, over both
/// UDP and TCP right now.
fn default_port_is_free() -> bool {
    let server = v4(DEFAULT_PORT);
    UdpSocket::bind(server).is_ok() && TcpListener::bind(server).is_ok()
}

/// The node reads `NOOS_DNS_ADDRESS` when it starts: a command run with another value talks to
/// the node as it is, and the node answers on the new one once it starts again.
#[test]
fn the_address_is_the_one_the_node_started_with() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let (first, second) = (dns_port(), dns_port());
    let mut started = Noos::in_dir(&home);
    started.env(ENV_DNS_ADDRESS, format!("127.0.0.1:{first}"));
    let mut other = Noos::in_dir(&home);
    other.env(ENV_DNS_ADDRESS, format!("127.0.0.1:{second}"));
    let mut plain = Noos::in_dir(&home);

    quiet(&mut started, &["dns", "on"]);
    let on_first = format!("on, answering on 127.0.0.1:{first}");
    until_first_line(&mut started, &on_first);
    assert_eq!(first_line(&mut other), on_first);
    assert_eq!(first_line(&mut plain), on_first);
    assert_lookup(v4(first), "example.com", A, Outcome::Refused);
    assert!(answers_nothing(v4(second)), "the node answers at {second}");

    quiet(&mut other, &["stop"]);
    until_first_line(&mut other, &format!("on, answering on 127.0.0.1:{second}"));
    assert_lookup(v4(second), "example.com", A, Outcome::Refused);
    until_answers_nothing(v4(first));
}

/// Until `noos dns on`, nothing answers at the address, and within 10 seconds of `noos dns off`,
/// nothing does again; `noos dns` prints `off` alone.
#[test]
fn while_off_nothing_answers() {
    let mut run = Noos::new();
    let shown = answer_on_a_port_of_its_own(&mut run);
    let server: SocketAddr = shown.parse().expect("a socket address");

    assert_eq!(stdout_of(&mut run, &["dns"]), "off\n");
    assert!(answers_nothing(server), "something answers while off");

    quiet(&mut run, &["dns", "on"]);
    until_first_line(&mut run, &format!("on, answering on {shown}"));
    assert_lookup(server, "example.com", A, Outcome::Refused);

    quiet(&mut run, &["dns", "off"]);
    assert_eq!(stdout_of(&mut run, &["dns"]), "off\n");
    until_answers_nothing(server);

    quiet(&mut run, &["stop"]);
    assert_eq!(stdout_of(&mut run, &["dns"]), "off\n");
    assert!(answers_nothing(server), "something answers after a restart");
}

/// While something else holds the port, over UDP and TCP, `noos dns` prints
/// `on, not answering on <ADDRESS>:<PORT>` first, and the node runs all the same, `noos start` included; within 10
/// seconds of the port being free, it answers there. For `localhost`, 127.0.0.1 held is enough,
/// and the node answers on `::1` meanwhile.
#[test]
fn a_port_in_use_is_not_answering_until_it_is_free() {
    for host in ["127.0.0.1", "localhost"] {
        let port = dns_port();
        let held_udp = UdpSocket::bind(v4(port)).expect("hold the UDP port");
        let held_tcp = TcpListener::bind(v4(port)).expect("hold the TCP port");
        let mut run = Noos::new();
        run.env(ENV_DNS_ADDRESS, format!("{host}:{port}"));

        quiet(&mut run, &["start"]);
        quiet(&mut run, &["dns", "on"]);
        until_first_line(&mut run, &format!("on, not answering on {host}:{port}"));
        assert!(node_running(run.config()), "the node runs");
        if host == "localhost" && has_ipv6() {
            until_lookup(v6(port), "example.com", A, Outcome::Refused);
        }

        drop(held_udp);
        drop(held_tcp);
        until_first_line(&mut run, &format!("on, answering on {host}:{port}"));
        assert_lookup(v4(port), "example.com", A, Outcome::Refused);
    }
}

/// When only one of UDP and TCP can be listened on, the node answers on that one, and `noos dns`
/// prints `on, not answering on <ADDRESS>:<PORT>` until it can listen on both.
#[test]
fn one_transport_in_use_still_answers_on_the_other() {
    for held in BOTH {
        let port = dns_port();
        let held_udp =
            (held == Transport::Udp).then(|| UdpSocket::bind(v4(port)).expect("hold the UDP port"));
        let held_tcp = (held == Transport::Tcp)
            .then(|| TcpListener::bind(v4(port)).expect("hold the TCP port"));
        let free = if held == Transport::Udp {
            Transport::Tcp
        } else {
            Transport::Udp
        };
        let mut run = Noos::new();
        run.env(ENV_DNS_ADDRESS, format!("127.0.0.1:{port}"));

        quiet(&mut run, &["dns", "on"]);
        until_lookup_over(v4(port), &[free], "example.com", A, Outcome::Refused);
        assert_eq!(
            first_line(&mut run),
            format!("on, not answering on 127.0.0.1:{port}"),
            "with {held:?} held"
        );

        drop(held_udp);
        drop(held_tcp);
        until_first_line(&mut run, &format!("on, answering on 127.0.0.1:{port}"));
        assert_lookup(v4(port), "example.com", A, Outcome::Refused);
    }
}

/// Any other `NOOS_DNS_ADDRESS` fails every command that would start the node, with the same line
/// as an invalid `NOOS_9P_ADDRESS`, exit 1, and starts none; as it does with a node running.
#[test]
fn an_invalid_address_starts_no_node() {
    let values = [
        "127.0.0.1",
        "127.0.0.1:",
        ":5380",
        "localhost",
        "5380",
        "127.0.0.1:0",
        "127.0.0.1:65536",
        "127.0.0.1:05380",
        "127.0.0.1:-1",
        "127.0.0.1:+5380",
        "127.0.0.1:abc",
        "0.0.0.0:5380",
        "127.0.0.2:5380",
        "127.77.0.1:53",
        "192.168.1.1:5380",
        "[::]:5380",
        "[0:0::1]:5380",
        "::1:5380",
        "[::1]5380",
        "example.com:5380",
        "LOCALHOST:5380",
        "tcp:127.0.0.1:5380",
        "udp:127.0.0.1:5380",
        "127.0.0.1:5380/dns",
        " 127.0.0.1:5380",
        "127.0.0.1:5380 ",
        "127.0.0.1:5380\n",
    ];

    for value in values {
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut noos = Noos::in_dir(&home);
        noos.env(ENV_DNS_ADDRESS, value);

        for args in [
            &["start"][..],
            &["start", "--foreground"],
            &["invite"],
            &["dns"],
            &["dns", "on"],
        ] {
            let (code, stdout, stderr) = run_to_exit(&mut noos, args);
            assert_eq!(
                stderr,
                invalid(value),
                "`noos {}` with {value:?}",
                args.join(" ")
            );
            assert_eq!(code, Some(1), "{value:?}");
            assert_eq!(stdout, "", "{value:?}");
            assert!(!node_running(noos.config()), "a node started on {value:?}");
        }

        let mut plain = Noos::in_dir(&home);
        assert_eq!(stdout_of(&mut plain, &["status"]), "not running\n");
    }

    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut plain = Noos::in_dir(&home);
    answer_on_a_port_of_its_own(&mut plain);
    quiet(&mut plain, &["start"]);
    let mut noos = Noos::in_dir(&home);
    noos.env(ENV_DNS_ADDRESS, "0.0.0.0:5380");
    for args in [&["dns"][..], &["dns", "on"]] {
        let (code, stdout, stderr) = run_to_exit(&mut noos, args);
        assert_eq!(stderr, invalid("0.0.0.0:5380"), "`noos {}`", args.join(" "));
        assert_eq!(code, Some(1));
        assert_eq!(stdout, "");
    }
    assert!(node_running(plain.config()), "the node still runs");
    assert_eq!(stdout_of(&mut plain, &["dns"]), "off\n");
}
