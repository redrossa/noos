//! Tests for the DNS query listeners: what answers while DNS is on, and what becomes of the
//! listeners and the connections they took when a node stops and another starts in the same
//! runtime.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream, UdpSocket},
    time::{Duration, Instant},
};

use crate::common::{TestNode, bounded, temp_config};

/// How long one probe waits for an answer while waiting for a listener to appear.
const PROBE: Duration = Duration::from_millis(250);

/// How long the "nothing answers" check waits: a listener still ending answers nothing, and a
/// listener that is gone refuses the connection, so an answer that comes at all comes at once.
const QUIET: Duration = Duration::from_millis(500);

/// A port nothing listens on over TCP and UDP on 127.0.0.1, for the node's DNS address: it is
/// bound, released, and the node binds it again.
fn free_port() -> u16 {
    loop {
        let probe = TcpListener::bind("127.0.0.1:0").expect("probe a free port");
        let port = probe.local_addr().expect("the probe's address").port();
        drop(probe);
        if UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

/// The query for `example.com`, as type A, as a lookup sends one: an answer to it says a
/// listener is there, whatever the node answers.
fn query() -> Vec<u8> {
    let mut bytes = vec![
        0x12, 0x34, // the ID, which an answer copies
        0x01, 0x00, // RD set
        0x00, 0x01, // one question
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // no records
    ];
    bytes.push(7);
    bytes.extend_from_slice(b"example");
    bytes.push(3);
    bytes.extend_from_slice(b"com");
    bytes.push(0);
    bytes.extend_from_slice(&1u16.to_be_bytes()); // type A
    bytes.extend_from_slice(&1u16.to_be_bytes()); // class IN
    bytes
}

/// Whether a query to `server` over UDP gets an answer within `timeout`.
fn udp_answers(server: SocketAddr, timeout: Duration) -> bool {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind the query socket");
    socket.connect(server).expect("connect to the node");
    socket
        .set_read_timeout(Some(timeout))
        .expect("a read timeout");
    socket.send(&query()).expect("send the query");
    let mut buffer = [0; 64];
    matches!(socket.recv(&mut buffer), Ok(len) if len >= 12)
}

/// Whether a query to `server` over TCP gets an answer within `timeout`: an answer starts with
/// its two-byte length, which a refused connection, one closed, or one left waiting doesn't
/// give.
fn tcp_answers(server: SocketAddr, timeout: Duration) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&server, timeout) else {
        return false;
    };
    stream
        .set_read_timeout(Some(timeout))
        .expect("a read timeout");
    let bytes = query();
    let mut framed = (bytes.len() as u16).to_be_bytes().to_vec();
    framed.extend_from_slice(&bytes);
    if stream.write_all(&framed).is_err() {
        return false;
    }
    let mut len = [0; 2];
    stream.read_exact(&mut len).is_ok()
}

/// Until a query to `server` gets an answer over UDP and TCP, within ten seconds: the node's
/// listeners bind within a second of DNS being on, and this waits for that and for a restarted
/// node's bind.
async fn until_answers(server: SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if udp_answers(server, PROBE) && tcp_answers(server, PROBE) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the node doesn't answer on {server} within ten seconds");
}

/// When a node stops and another starts in the same runtime, the DNS query port is the old
/// node's no longer: the listeners and the connections they took end with the node, so the new
/// one binds the port and answers, and when it turns DNS off, nothing answers there — though
/// the choice on disk kept it on until then, and a listener of the old node still running with
/// the old node's state would answer.
#[tokio::test(flavor = "multi_thread")]
async fn dns_listeners_end_with_the_node_and_the_port_is_free_for_the_next() {
    bounded(async {
        let port = free_port();
        let (mut config, dir) = temp_config();
        config.dns_address = format!("127.0.0.1:{port}").parse().expect("a DNS address");
        let server: SocketAddr = format!("127.0.0.1:{port}").parse().expect("an address");
        let first = TestNode::spawn_in(config, dir).await;

        // DNS on, and the node answers there.
        let mut client = first.client().await;
        client.set_dns(true).await.expect("turn DNS on");
        until_answers(server).await;

        // The node stops, and another starts in the same runtime and data directory: the old
        // listeners ended with the node, so the new one binds the port — `answering` says it
        // did, not an old listener answering in its place.
        let second = first.stop().await.start().await;
        let dns = second
            .client()
            .await
            .dns()
            .await
            .expect("the new node's DNS");
        assert!(
            dns.answering,
            "the new node answers on the port the old node left"
        );

        // DNS off on the new node, and nothing answers there, over UDP and over TCP.
        let mut client = second.client().await;
        client.set_dns(false).await.expect("turn DNS off");
        assert!(
            !udp_answers(server, QUIET),
            "something answers over UDP while DNS is off"
        );
        assert!(
            !tcp_answers(server, QUIET),
            "something answers over TCP while DNS is off"
        );
    })
    .await
}
