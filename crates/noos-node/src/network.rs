use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{NetworkId, NodeId};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Network {
    pub network: Option<NetworkId>,
    pub members: Vec<Member>,
}

impl Network {
    #[must_use]
    pub fn is_member(&self, node: NodeId) -> bool {
        self.members.iter().any(|member| member.node == node)
    }

    #[must_use]
    pub fn member(&self, node: NodeId) -> Option<&Member> {
        self.members.iter().find(|member| member.node == node)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub node: NodeId,
    pub connection: Option<Route>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Route {
    Direct,
    Relayed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pong {
    pub rtt: Duration,
    pub route: Route,
    pub post_quantum: bool,
}
