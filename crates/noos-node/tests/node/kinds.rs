use noos_node::{Config, Shared};

use crate::common::{TRIO_ANNOUNCE_LIMIT, TestNode, spawn_changing_config};

pub fn free_port() -> u16 {
    std::net::UdpSocket::bind(("0.0.0.0", 0))
        .and_then(|socket| socket.local_addr())
        .expect("bind a UDP socket to find a free port")
        .port()
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Kind {
    pub fixed_port: bool,
    pub old: bool,
    pub patient: bool,
}

pub const NEW: Kind = Kind {
    fixed_port: false,
    old: false,
    patient: false,
};
pub const FIXED: Kind = Kind {
    fixed_port: true,
    old: false,
    patient: false,
};
pub const OLD: Kind = Kind {
    fixed_port: false,
    old: true,
    patient: false,
};

pub async fn spawn_kind(kind: Kind, withheld_when_old: Shared) -> TestNode {
    spawn_changing_config(|config: &mut Config| {
        if !kind.patient {
            config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
        }
        if kind.fixed_port {
            config.bind_port = Some(free_port());
        }
        if kind.old {
            config.withhold(withheld_when_old);
        }
    })
    .await
}

pub async fn spawn_kinds(kinds: &[Kind], withheld_when_old: Shared) -> Vec<TestNode> {
    let mut nodes = Vec::new();
    for kind in kinds {
        nodes.push(spawn_kind(*kind, withheld_when_old).await);
    }
    nodes
}

pub fn three(mut nodes: Vec<TestNode>) -> (TestNode, TestNode, TestNode) {
    let c = nodes.pop().expect("C");
    let b = nodes.pop().expect("B");
    let a = nodes.pop().expect("A");
    (a, b, c)
}
