use std::time::Duration;

use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};

use crate::{Hardware, Invite, NetworkId, Route, Usage};

pub(crate) const PROTOCOL_VERSION: u32 = 19;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Request {
    Hello,
    Shutdown,
    Invite,
    Network,
    Join {
        secret: [u8; Invite::SECRET_LEN],
        inviter: EndpointAddr,
    },
    Ping {
        node: [u8; 32],
    },
    Leave,
    Resources,
    Remove {
        node: [u8; 32],
    },
    Usage,
    Expose {
        name: String,
        path: String,
    },
    Unexpose {
        name: String,
    },
    Exposed,
    Forward {
        node: [u8; 32],
        name: String,
    },
    ExposeTcp {
        name: String,
        address: String,
    },
    PingWithKeyExchange {
        node: [u8; 32],
    },
    Services,
    AcceptRuns,
    AcceptRunsAdd {
        node: [u8; 32],
    },
    AcceptRunsRemove {
        node: [u8; 32],
    },
    Run {
        node: [u8; 32],
        command: Vec<Vec<u8>>,
    },
    RunHere {
        node: [u8; 32],
        command: Vec<Vec<u8>>,
        ignore: Vec<u8>,
    },
    Connect {
        node: [u8; 32],
        name: String,
    },
    Names,
    SetName {
        name: Option<String>,
    },
    Dns,
    SetDns {
        on: bool,
    },
    NetworkName,
    SetNetworkName {
        name: Option<String>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum RunInput {
    Stdin(Vec<u8>),
    StdinEnd,
    Item(crate::folder::Item),
    Stop,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum RunOutput {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Exited(i32),
    Lost,
    StdinCredit(u32),
    Item(crate::folder::Item),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ConnectInput {
    Bytes(Vec<u8>),
    End,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ConnectOutput {
    Bytes(Vec<u8>),
    Closed,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Reply {
    Hello {
        node: [u8; 32],
        protocol: u32,
    },
    Shutdown,
    Invite {
        ticket: String,
    },
    Network {
        network: Option<[u8; NetworkId::LEN]>,
        members: Vec<ReportedMember>,
    },
    Joined,
    Pong {
        rtt: Duration,
        route: Route,
    },
    Failed(Failure),
    Left,
    Resources {
        hardware: Hardware,
        members: Vec<ReportedHardware>,
    },
    Removed,
    Usage {
        usage: Usage,
        members: Vec<ReportedUsage>,
    },
    Exposed,
    Unexposed,
    Sockets {
        sockets: Vec<ReportedSocket>,
    },
    Forwarding,
    PongWithKeyExchange {
        rtt: Duration,
        route: Route,
        post_quantum: bool,
    },
    Services {
        services: Vec<ReportedService>,
    },
    AcceptedRuns {
        nodes: Vec<[u8; 32]>,
    },
    AcceptRunsChanged,
    Running,
    SendCopy,
    RunningHere {
        run: [u8; 8],
    },
    Names {
        nodes: Vec<ReportedNode>,
    },
    NameSet,
    Dns {
        on: bool,
        address: String,
        answering: bool,
        services: Vec<ReportedDnsService>,
    },
    DnsSet,
    NetworkName {
        name: Option<String>,
    },
    NetworkNameSet,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedDnsService {
    pub(crate) name: String,
    pub(crate) address: [u8; 4],
    pub(crate) address6: Option<[u8; 16]>,
    pub(crate) port: u16,
    pub(crate) listening: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedNode {
    pub(crate) node: [u8; 32],
    pub(crate) name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedService {
    pub(crate) name: String,
    pub(crate) port: Option<u16>,
    pub(crate) nodes: Vec<[u8; 32]>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedSocket {
    pub(crate) name: String,
    pub(crate) path: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedUsage {
    pub(crate) node: [u8; 32],
    pub(crate) usage: Usage,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedHardware {
    pub(crate) node: [u8; 32],
    pub(crate) hardware: Option<Hardware>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedMember {
    pub(crate) node: [u8; 32],
    pub(crate) route: Option<Route>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Failure {
    AlreadyInNetwork { network: [u8; NetworkId::LEN] },
    Rejected { node: [u8; 32], reason: String },
    Unreachable { node: [u8; 32], reason: String },
    Timeout { after: Duration },
    Io { message: String },
    NotMember { node: [u8; 32] },
    NotInNetwork,
    RemoveSelf,
    Removed { node: [u8; 32] },
    InsideDataDir { path: String },
    NotExposed { name: String },
    DoesNotExpose { node: [u8; 32], name: String },
    CouldNotConnect { node: [u8; 32], name: String },
    DoesNotAcceptRuns { node: [u8; 32] },
    CouldNotStart { node: [u8; 32] },
    NotAllowedToRun { node: [u8; 32] },
}

impl Failure {
    pub(crate) fn unreachable(node: [u8; 32], reason: &str) -> Failure {
        Failure::Unreachable {
            node,
            reason: reason.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_requests_noos_stop_sends_keep_their_bytes() {
        let bytes = |message: &Request| postcard::to_allocvec(message).expect("encodes");

        assert_eq!(bytes(&Request::Hello), [0]);
        assert_eq!(bytes(&Request::Shutdown), [1]);
    }

    #[test]
    fn the_replies_noos_stop_reads_keep_their_bytes() {
        let bytes = |message: &Reply| postcard::to_allocvec(message).expect("encodes");

        let hello = bytes(&Reply::Hello {
            node: [7; 32],
            protocol: 1,
        });
        let mut expected = vec![0];
        expected.extend([7; 32]);
        expected.push(1);
        assert_eq!(
            hello, expected,
            "variant 0, the 32 key bytes, then a varint"
        );

        assert_eq!(bytes(&Reply::Shutdown), [1]);
    }

    #[test]
    fn the_ping_and_pong_of_protocol_10_keep_their_bytes() {
        let request = postcard::to_allocvec(&Request::Ping { node: [7; 32] }).expect("encodes");
        let mut expected = vec![5];
        expected.extend([7; 32]);
        assert_eq!(request, expected, "variant 5, then the 32 key bytes");

        let pong = postcard::to_allocvec(&Reply::Pong {
            rtt: Duration::from_millis(1),
            route: Route::Relayed,
        })
        .expect("encodes");
        assert_eq!(
            pong,
            [5, 0, 0xc0, 0x84, 0x3d, 1],
            "variant 5, the seconds and nanoseconds, then the route",
        );
    }
}
