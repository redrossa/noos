use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{ConnectError, Connection, PortmapperConfig, presets},
    protocol::{ProtocolHandler, Router},
};
use noos_node::NodeId;

pub const MEMBER_ALPN: &[u8] = b"noos/member/2";

#[derive(Debug)]
pub struct Peer {
    endpoint: Endpoint,
    router: Option<Router>,
}

async fn bind_endpoint() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .portmapper_config(PortmapperConfig::Disabled)
        .bind()
        .await
        .expect("bind a test peer")
}

impl Peer {
    pub async fn bind() -> Peer {
        Peer {
            endpoint: bind_endpoint().await,
            router: None,
        }
    }

    pub async fn bind_member(handler: impl ProtocolHandler) -> Peer {
        Peer::bind_with(MEMBER_ALPN, handler).await
    }

    pub async fn bind_with(alpn: &[u8], handler: impl ProtocolHandler) -> Peer {
        let endpoint = bind_endpoint().await;
        let router = Router::builder(endpoint.clone())
            .accept(alpn, handler)
            .spawn();

        Peer {
            endpoint,
            router: Some(router),
        }
    }

    pub fn id(&self) -> NodeId {
        self.endpoint.id().into()
    }

    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    pub async fn dial(&self, node: EndpointAddr, alpn: &[u8]) -> Result<Connection, ConnectError> {
        self.endpoint.connect(node, alpn).await
    }

    pub async fn close(self) {
        if let Some(router) = self.router {
            let _ = router.shutdown().await;
        }
        self.endpoint.close().await;
    }
}

pub fn runs_log(config: &noos_node::Config) -> Vec<String> {
    match std::fs::read_to_string(config.runs_log_path()) {
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(_) => Vec::new(),
    }
}
