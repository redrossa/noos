use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream, UdpSocket},
    sync::atomic::{AtomicU16, Ordering},
    time::{Duration, Instant},
};

use crate::common::{TestNode, bounded, temp_config};

const PROBE: Duration = Duration::from_millis(250);

const QUIET: Duration = Duration::from_millis(500);

fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    const FIRST: u16 = 20_000;
    const COUNT: u16 = 12_000;

    let start = u16::try_from(std::process::id() & u32::from(u16::MAX)).expect("16 bits") % COUNT;
    loop {
        let port = FIRST + (start + NEXT.fetch_add(1, Ordering::SeqCst)) % COUNT;
        let free = TcpListener::bind(("127.0.0.1", port)).is_ok()
            && UdpSocket::bind(("127.0.0.1", port)).is_ok();
        if free {
            return port;
        }
    }
}

const ID: [u8; 2] = [0x12, 0x34];

fn is_answer(message: &[u8]) -> bool {
    message.len() >= 12 && message[..2] == ID && message[2] & 0x80 != 0
}

fn query() -> Vec<u8> {
    let mut bytes = vec![
        ID[0], ID[1], 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    bytes.push(7);
    bytes.extend_from_slice(b"example");
    bytes.push(3);
    bytes.extend_from_slice(b"com");
    bytes.push(0);
    bytes.extend_from_slice(&1u16.to_be_bytes());
    bytes.extend_from_slice(&1u16.to_be_bytes());
    bytes
}

fn udp_answers(server: SocketAddr, timeout: Duration) -> bool {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind the query socket");
    socket.connect(server).expect("connect to the node");
    socket
        .set_read_timeout(Some(timeout))
        .expect("a read timeout");
    socket.send(&query()).expect("send the query");
    let mut buffer = [0; 512];
    matches!(socket.recv(&mut buffer), Ok(len) if is_answer(&buffer[..len]))
}

fn tcp_answers(server: SocketAddr, timeout: Duration) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&server, timeout) else {
        return false;
    };
    stream
        .set_read_timeout(Some(timeout))
        .expect("a read timeout");
    let bytes = query();
    let length = u16::try_from(bytes.len()).expect("a query under 64 KiB");
    let mut framed = length.to_be_bytes().to_vec();
    framed.extend_from_slice(&bytes);
    if stream.write_all(&framed).is_err() {
        return false;
    }
    let mut len = [0; 2];
    if stream.read_exact(&mut len).is_err() {
        return false;
    }
    let mut message = vec![0; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut message).is_ok() && is_answer(&message)
}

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

#[tokio::test(flavor = "multi_thread")]
async fn dns_listeners_end_with_the_node_and_the_port_is_free_for_the_next() {
    bounded(async {
        let port = free_port();
        let (mut config, dir) = temp_config();
        config.dns_address = format!("127.0.0.1:{port}").parse().expect("a DNS address");
        let server: SocketAddr = format!("127.0.0.1:{port}").parse().expect("an address");
        let first = TestNode::spawn_in(config, dir).await;

        let mut client = first.client().await;
        client.set_dns(true).await.expect("turn DNS on");
        until_answers(server).await;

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
    .await;
}
