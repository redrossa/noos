use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream, UdpSocket},
    time::{Duration, Instant},
};

use crate::common::{TestNode, bounded, temp_config};
use crate::kinds::free_port;

const PROBE: Duration = Duration::from_millis(250);

const QUIET: Duration = Duration::from_millis(500);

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

#[cfg(unix)]
mod setup_serving {
    use std::{
        io::{ErrorKind, Read},
        net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
        path::Path,
        thread,
        time::{Duration, Instant},
    };

    use noos_node::{Client, SocketName};

    use crate::common::{TestNode, temp_config};
    use crate::kinds::free_port;

    pub const LABEL: &str = "web through noos";

    fn place(root: &Path, path: &str, text: &str) {
        let path = root.join(path.trim_start_matches('/'));
        std::fs::create_dir_all(path.parent().expect("a path with a parent"))
            .expect("make the folder");
        std::fs::write(path, text).expect("write the file");
    }

    fn serve_label() -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind the service");
        let port = listener.local_addr().expect("the service's address").port();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let _ = std::io::Write::write_all(&mut stream, LABEL.as_bytes());
            }
        });
        port
    }

    fn got(addr: SocketAddr) -> std::io::Result<String> {
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(1))?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut text = String::new();
        stream.read_to_string(&mut text)?;
        Ok(text)
    }

    async fn until(addr: SocketAddr, done: impl Fn(&std::io::Result<String>) -> bool, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let now = got(addr);
            if done(&now) {
                return;
            }
            assert!(Instant::now() < deadline, "{addr} {what}; it gave {now:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub async fn reached(addr: SocketAddr) {
        until(
            addr,
            |now| now.as_deref().ok() == Some(LABEL),
            "reaches the service",
        )
        .await;
    }

    pub async fn refused(addr: SocketAddr) {
        until(
            addr,
            |now| matches!(now, Err(err) if err.kind() == ErrorKind::ConnectionRefused),
            "refuses connections",
        )
        .await;
    }

    pub async fn listed_listening(node: &TestNode) -> Vec<(Ipv4Addr, u16, bool)> {
        let dns = node.client().await.dns().await.expect("the node's DNS");
        dns.services
            .into_iter()
            .map(|service| (service.address, service.port, service.listening))
            .collect()
    }

    pub struct Web {
        pub node: TestNode,
        pub client: Client,
        pub name: SocketName,
        pub port: u16,
    }

    pub async fn web_served_under(setup: &[(&str, String)], named: Ipv4Addr) -> Web {
        let port = serve_label();
        let (mut config, dir) = temp_config();
        let root = dir.path().join("root");
        for (path, text) in setup {
            place(&root, path, text);
        }
        config.test_root = Some(root);
        config.dns_addresses = named;
        config.dns_address = format!("127.0.0.1:{}", free_port())
            .parse()
            .expect("a DNS address");
        let node = TestNode::spawn_in(config, dir).await;
        let mut client = node.client().await;
        let name: SocketName = "web".parse().expect("a name");
        client
            .expose_tcp(
                &name,
                &format!("tcp:127.0.0.1:{port}").parse().expect("an address"),
            )
            .await
            .expect("expose web");
        client.set_dns(true).await.expect("turn DNS on");
        Web {
            node,
            client,
            name,
            port,
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_setup {
    use std::{
        net::{Ipv4Addr, SocketAddr},
        time::Duration,
    };

    use noos_node::{DNS_SETUP_LINUX_PORT_FILE, DNS_SETUP_UNIT_FILE};

    use super::setup_serving::{listed_listening, reached, refused, web_served_under};
    use crate::common::bounded;
    use crate::kinds::free_port;

    const NAMED: Ipv4Addr = Ipv4Addr::new(127, 77, 42, 1);

    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_is_served_at_its_port_and_the_setup_port_until_it_is_gone() {
        bounded(async {
            let setup_port = free_port();
            let mut web = web_served_under(
                &[
                    (DNS_SETUP_UNIT_FILE, String::new()),
                    (DNS_SETUP_LINUX_PORT_FILE, format!("{setup_port}\n")),
                ],
                NAMED,
            )
            .await;
            let service = web.port;

            reached(SocketAddr::from((NAMED, service))).await;
            reached(SocketAddr::from((NAMED, setup_port))).await;
            for _ in 0..30 {
                assert_eq!(
                    listed_listening(&web.node).await,
                    [(NAMED, service, true)],
                    "the node lists web as listening"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            reached(SocketAddr::from((NAMED, setup_port))).await;

            web.client.unexpose(&web.name).await.expect("unexpose web");
            refused(SocketAddr::from((NAMED, service))).await;
            refused(SocketAddr::from((NAMED, setup_port))).await;
        })
        .await;
    }
}

#[cfg(target_os = "macos")]
mod mac_setup {
    use std::{
        net::{Ipv4Addr, SocketAddr, TcpListener},
        path::Path,
        process::{Command, Stdio},
    };

    use noos_node::{DNS_SETUP_FIRST_PORT_FILE, DNS_SETUP_PLIST, dns_setup_port};

    use super::setup_serving::{listed_listening, reached, refused, web_served_under};
    use crate::common::bounded;

    const NAMED: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 250);

    const OFFSET: u16 = 249;

    fn sudo(args: &[&str]) -> bool {
        Command::new("sudo")
            .arg("-n")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|output| output.status.success())
    }

    fn on_lo0(address: Ipv4Addr) -> bool {
        let shown = Command::new("/sbin/ifconfig")
            .arg("lo0")
            .output()
            .expect("run ifconfig lo0");
        String::from_utf8_lossy(&shown.stdout)
            .lines()
            .any(|line| line.trim().starts_with(&format!("inet {address} ")))
    }

    fn on_ci() -> bool {
        std::env::var_os("CI").is_some_and(|value| !value.is_empty())
    }

    struct Alias(Ipv4Addr);

    impl Alias {
        fn add(address: Ipv4Addr) -> Option<Alias> {
            let refused = if !sudo(&["true"]) {
                Some("it adds an address to lo0, which needs sudo without a password")
            } else if Path::new(DNS_SETUP_PLIST).exists() {
                Some("this Mac has a noos dns setup, whose rules would take its connections")
            } else if on_lo0(address) {
                Some("lo0 has the address it adds already")
            } else {
                None
            };
            if let Some(reason) = refused {
                assert!(!on_ci(), "on CI's macOS runners: {reason}");
                eprintln!("skipped: {reason}");
                return None;
            }
            assert!(
                sudo(&["/sbin/ifconfig", "lo0", "alias", &address.to_string()]),
                "add {address} to lo0"
            );
            Some(Alias(address))
        }
    }

    impl Drop for Alias {
        fn drop(&mut self) {
            sudo(&["/sbin/ifconfig", "lo0", "-alias", &self.0.to_string()]);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_whose_setup_address_is_on_lo0_is_served_there_at_its_port_and_on_localhost() {
        let Some(_alias) = Alias::add(NAMED) else {
            return;
        };
        bounded(async {
            let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .and_then(|listener| listener.local_addr())
                .expect("find a free port on localhost")
                .port();
            let first = proxy - OFFSET;
            assert_eq!(dns_setup_port(first, NAMED), Some(proxy));
            let mut web = web_served_under(
                &[
                    (DNS_SETUP_PLIST, String::new()),
                    (DNS_SETUP_FIRST_PORT_FILE, format!("{first}\n")),
                ],
                NAMED,
            )
            .await;
            let service = web.port;

            reached(SocketAddr::from((NAMED, service))).await;
            reached(SocketAddr::from((Ipv4Addr::LOCALHOST, proxy))).await;
            assert_eq!(
                listed_listening(&web.node).await,
                [(NAMED, service, true)],
                "the node lists web as listening"
            );

            web.client.unexpose(&web.name).await.expect("unexpose web");
            refused(SocketAddr::from((NAMED, service))).await;
            refused(SocketAddr::from((Ipv4Addr::LOCALHOST, proxy))).await;
        })
        .await;
    }
}
