use std::{
    collections::HashSet,
    fs::OpenOptions,
    future::Future,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{AfterHandshakeOutcome, ConnectError, Connection, EndpointHooks, Side, VarInt},
};
use ml_kem::{
    Decapsulate, Encapsulate, Kem, KeyExport, MlKem768,
    array::Array,
    ml_kem_768::{DecapsulationKey, EncapsulationKey},
};
use rustls::{
    Error, NamedGroup, PeerMisbehaved, ProtocolVersion,
    crypto::{
        ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SharedSecret, SupportedKxGroup,
        ring,
    },
};

use crate::remote::MEMBER_ALPN;

const MLKEM768_KEY_LEN: usize = 1184;

const MLKEM768_CIPHERTEXT_LEN: usize = 1088;

const X25519_LEN: usize = 32;

const INVALID_KEY_SHARE: Error = Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare);

pub(crate) fn provider(post_quantum: bool) -> Arc<CryptoProvider> {
    let mut provider = ring::default_provider();
    if post_quantum {
        provider.kx_groups.insert(0, X25519MLKEM768);
    }
    Arc::new(provider)
}

pub(crate) fn agreed_with(connection: &Connection) -> Option<NamedGroup> {
    connection
        .handshake_data()?
        .downcast::<noq::crypto::rustls::HandshakeData>()
        .ok()?
        .negotiated_key_exchange_group
}

pub(crate) fn is_post_quantum(connection: &Connection) -> bool {
    agreed_with(connection) == Some(NamedGroup::X25519MLKEM768)
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Dialled(Arc<Mutex<Learnt>>);

#[derive(Debug, Default)]
struct Learnt {
    hinted: HashSet<EndpointId>,
    older: HashSet<EndpointId>,
}

impl Dialled {
    fn learnt(&self) -> std::sync::MutexGuard<'_, Learnt> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn first_to_older(&self, node: EndpointId) -> bool {
        let learnt = self.learnt();
        learnt.older.contains(&node) && !learnt.hinted.contains(&node)
    }
}

impl EndpointHooks for Dialled {
    fn after_handshake<'a>(
        &'a self,
        connection: &'a Connection,
    ) -> impl Future<Output = AfterHandshakeOutcome> + Send + 'a {
        let node = connection.remote_id();
        let mut learnt = self.learnt();
        if connection.side() == Side::Client {
            learnt.hinted.insert(node);
        }
        if is_post_quantum(connection) {
            learnt.older.remove(&node);
        } else {
            learnt.older.insert(node);
        }
        drop(learnt);
        async { AfterHandshakeOutcome::accept() }
    }
}

pub(crate) async fn connect(
    endpoint: &Endpoint,
    dialled: &Dialled,
    member: EndpointAddr,
    alpn: &[u8],
) -> Result<Connection, ConnectError> {
    if dialled.first_to_older(member.id)
        && let Ok(first) = endpoint.connect(member.clone(), MEMBER_ALPN).await
    {
        first.close(CLOSE_DONE, b"done");
    }
    endpoint.connect(member, alpn).await
}

const CLOSE_DONE: VarInt = VarInt::from_u32(0);

pub(crate) static X25519MLKEM768: &dyn SupportedKxGroup = &Hybrid;

#[derive(Debug)]
struct Hybrid;

impl SupportedKxGroup for Hybrid {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let x25519 = ring::kx_group::X25519.start()?;
        let (decapsulation, encapsulation) = MlKem768::generate_keypair_from_rng(&mut rand::rng());
        let share = [encapsulation.to_bytes().as_slice(), x25519.pub_key()].concat();

        Ok(Box::new(Active {
            x25519,
            decapsulation,
            share,
        }))
    }

    fn start_and_complete(&self, client_share: &[u8]) -> Result<CompletedKeyExchange, Error> {
        if client_share.len() != MLKEM768_KEY_LEN + X25519_LEN {
            return Err(INVALID_KEY_SHARE);
        }
        let (key, x25519_share) = client_share.split_at(MLKEM768_KEY_LEN);

        let key = Array::try_from(key).map_err(|_| INVALID_KEY_SHARE)?;
        let encapsulation = EncapsulationKey::new(&key).map_err(|_| INVALID_KEY_SHARE)?;
        let (ciphertext, mlkem_secret) = encapsulation.encapsulate_with_rng(&mut rand::rng());
        let x25519 = ring::kx_group::X25519.start_and_complete(x25519_share)?;

        Ok(CompletedKeyExchange {
            group: NamedGroup::X25519MLKEM768,
            pub_key: [ciphertext.as_slice(), &x25519.pub_key].concat(),
            secret: SharedSecret::from(
                [mlkem_secret.as_slice(), x25519.secret.secret_bytes()].concat(),
            ),
        })
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

struct Active {
    x25519: Box<dyn ActiveKeyExchange>,
    decapsulation: DecapsulationKey,
    share: Vec<u8>,
}

impl ActiveKeyExchange for Active {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        if peer_pub_key.len() != MLKEM768_CIPHERTEXT_LEN + X25519_LEN {
            return Err(INVALID_KEY_SHARE);
        }
        let (ciphertext, x25519_share) = peer_pub_key.split_at(MLKEM768_CIPHERTEXT_LEN);

        let mlkem_secret = self
            .decapsulation
            .decapsulate_slice(ciphertext)
            .map_err(|_| INVALID_KEY_SHARE)?;
        let x25519_secret = self.x25519.complete(x25519_share)?;

        Ok(SharedSecret::from(
            [mlkem_secret.as_slice(), x25519_secret.secret_bytes()].concat(),
        ))
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        Some((self.x25519.group(), self.x25519.pub_key()))
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, Error> {
        self.x25519.complete(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        &self.share
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

#[derive(Debug)]
pub(crate) struct KeyExchangeLog {
    path: PathBuf,
    writing: Mutex<()>,
}

impl KeyExchangeLog {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            writing: Mutex::new(()),
        }
    }

    fn write(&self, connection: &Connection) {
        let group = match agreed_with(connection) {
            Some(group) => format!("{group:?}"),
            None => "unknown".to_owned(),
        };
        let line = format!("{} {group}\n", String::from_utf8_lossy(connection.alpn()));

        let _writing = self
            .writing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path);
        if let Ok(mut file) = file {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

impl EndpointHooks for KeyExchangeLog {
    fn after_handshake<'a>(
        &'a self,
        connection: &'a Connection,
    ) -> impl Future<Output = AfterHandshakeOutcome> + Send + 'a {
        self.write(connection);
        async { AfterHandshakeOutcome::accept() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
        let dialler = X25519MLKEM768.start().expect("start");
        let share = dialler.pub_key().to_vec();
        let answer = X25519MLKEM768
            .start_and_complete(&share)
            .expect("the answerer completes");
        let secret = dialler
            .complete(&answer.pub_key)
            .expect("the dialler completes");

        (
            share,
            answer.pub_key,
            secret.secret_bytes().to_vec(),
            answer.secret.secret_bytes().to_vec(),
        )
    }

    #[test]
    fn both_ends_agree_the_same_secret_from_both_halves() {
        let (share, answer, dialler, answerer) = exchange();

        assert_eq!(share.len(), 1184 + 32, "an ML-KEM key, then an X25519 key");
        assert_eq!(answer.len(), 1088 + 32, "a ciphertext, then an X25519 key");
        assert_eq!(
            dialler.len(),
            32 + 32,
            "the ML-KEM secret, then the X25519 one"
        );
        assert_eq!(dialler, answerer);
    }

    #[test]
    fn each_exchange_agrees_a_secret_of_its_own() {
        let (_, _, first, _) = exchange();
        let (_, _, second, _) = exchange();

        assert_ne!(first, second);
    }

    #[test]
    fn the_x25519_half_is_x25519_on_its_own() {
        let dialler = X25519MLKEM768.start().expect("start");
        let (group, key) = dialler.hybrid_component().expect("an X25519 half");
        assert_eq!(group, NamedGroup::X25519);
        assert_eq!(key, &dialler.pub_key()[1184..], "the share's last 32 bytes");

        let answer = ring::kx_group::X25519
            .start_and_complete(key)
            .expect("X25519 alone");
        let secret = dialler
            .complete_hybrid_component(&answer.pub_key)
            .expect("the dialler completes X25519 alone");
        assert_eq!(secret.secret_bytes(), answer.secret.secret_bytes());
    }

    #[test]
    fn a_share_of_the_wrong_length_is_refused() {
        for len in [0, 32, 1184, 1184 + 31, 1184 + 33] {
            assert_eq!(
                X25519MLKEM768.start_and_complete(&vec![1; len]).err(),
                Some(INVALID_KEY_SHARE),
                "a dialler's share of {len} bytes",
            );
        }
        for len in [0, 32, 1088, 1088 + 33] {
            let dialler = X25519MLKEM768.start().expect("start");
            assert_eq!(
                dialler.complete(&vec![1; len]).err(),
                Some(INVALID_KEY_SHARE),
                "an answer of {len} bytes",
            );
        }
    }

    #[test]
    fn an_ml_kem_key_that_is_not_one_is_refused() {
        let mut share = vec![0xff; 1184];
        share.extend([9; 32]);

        assert_eq!(
            X25519MLKEM768.start_and_complete(&share).err(),
            Some(INVALID_KEY_SHARE),
        );
    }

    #[test]
    fn it_is_only_for_tls_1_3() {
        assert!(X25519MLKEM768.usable_for_version(ProtocolVersion::TLSv1_3));
        assert!(!X25519MLKEM768.usable_for_version(ProtocolVersion::TLSv1_2));
    }

    #[test]
    fn a_node_offers_x25519mlkem768_first_and_x25519_after_it() {
        let names: Vec<_> = provider(true)
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect();

        assert_eq!(
            names,
            [
                NamedGroup::X25519MLKEM768,
                NamedGroup::X25519,
                NamedGroup::secp256r1,
                NamedGroup::secp384r1,
            ],
        );
    }

    #[derive(Debug, Clone)]
    struct MemberOnly;

    impl iroh::protocol::ProtocolHandler for MemberOnly {
        fn accept(
            &self,
            _: Connection,
        ) -> impl Future<Output = Result<(), iroh::protocol::AcceptError>> + Send {
            std::future::ready(Ok(()))
        }
    }

    async fn endpoint(post_quantum: bool, dialled: &Dialled) -> Endpoint {
        Endpoint::builder(iroh::endpoint::presets::Minimal)
            .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
            .crypto_provider(provider(post_quantum))
            .hooks(dialled.clone())
            .bind()
            .await
            .expect("bind an endpoint")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_first_dial_to_an_older_node_hears_a_refused_protocol_at_once() {
        let old = iroh::protocol::Router::builder(endpoint(false, &Dialled::default()).await)
            .accept(crate::remote::MEMBER_ALPN, MemberOnly)
            .spawn();
        let dialled = Dialled::default();
        let new = iroh::protocol::Router::builder(endpoint(true, &dialled).await)
            .accept(crate::remote::MEMBER_ALPN, MemberOnly)
            .spawn();

        let inbound = old
            .endpoint()
            .connect(new.endpoint().addr(), crate::remote::MEMBER_ALPN)
            .await
            .expect("the old node reaches the new one");
        let learnt_by = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !dialled.first_to_older(old.endpoint().id()) {
            assert!(std::time::Instant::now() < learnt_by, "never learnt");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let dialled_at = std::time::Instant::now();
        let refused = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            connect(
                new.endpoint(),
                &dialled,
                old.endpoint().addr(),
                crate::forward::FORWARD_ALPN,
            ),
        )
        .await
        .expect("an answer within 5 seconds");

        assert!(refused.is_err(), "the old node doesn't speak the protocol");
        assert!(
            dialled_at.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            dialled_at.elapsed()
        );
        drop(inbound);
        new.shutdown().await.expect("stop the new node");
        old.shutdown().await.expect("stop the old node");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_first_dial_to_a_node_on_this_version_is_post_quantum() {
        let other = endpoint(true, &Dialled::default()).await;
        let router = iroh::protocol::Router::builder(other)
            .accept(crate::remote::MEMBER_ALPN, MemberOnly)
            .accept(crate::forward::FORWARD_ALPN, MemberOnly)
            .spawn();
        let dialled = Dialled::default();
        let new = endpoint(true, &dialled).await;

        let connection = connect(
            &new,
            &dialled,
            router.endpoint().addr(),
            crate::forward::FORWARD_ALPN,
        )
        .await
        .expect("the other node speaks the protocol");

        assert!(is_post_quantum(&connection));
        connection.close(0u32.into(), b"done");
        new.close().await;
        router.shutdown().await.expect("stop the other node");
    }

    #[test]
    fn a_stand_in_for_0_1_14_offers_what_that_release_does() {
        let names: Vec<_> = provider(false)
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect();
        let release: Vec<_> = ring::default_provider()
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect();

        assert_eq!(names, release);
    }
}
