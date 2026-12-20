//! The key exchange every connection between nodes agrees its encryption keys with.
//!
//! # The problem
//!
//! A connection's keys come from a key exchange in its TLS handshake. Until 0.1.14 that was
//! X25519 alone, which a large enough quantum computer can break. Someone who records a
//! connection's traffic today could then work out its keys and decrypt it, years later.
//!
//! # The fix
//!
//! X25519MLKEM768, from the IETF draft `draft-ietf-tls-ecdhe-mlkem`: both ends run X25519 and
//! ML-KEM-768 (FIPS 203, built to resist quantum computers) side by side, and the keys come
//! from both secrets. Breaking the connection takes breaking both.
//!
//! ```text
//! dialler (client)                         answerer (server)
//! ML-KEM key (1184) || X25519 key (32)  ->
//! X25519 key (32), on its own as well   ->  (for a node that only speaks X25519)
//!                                       <-  ML-KEM ciphertext (1088) || X25519 key (32)
//! secret = ML-KEM secret (32) || X25519 secret (32), at both ends
//! ```
//!
//! It is set once, on the endpoint's crypto provider (see [`provider`]), so every connection a
//! node makes or takes uses it, whatever it carries. Nothing per protocol can forget it.
//!
//! # Nodes on 0.1.14 or earlier
//!
//! They offer X25519, and never X25519MLKEM768. A node offers X25519MLKEM768 first and X25519
//! after it, with an X25519 key in its first message as well, so the two agree on X25519 with
//! no extra round trip, whichever of them dials. Nothing refuses that fallback.
//!
//! # A protocol the other node doesn't speak
//!
//! A dialler's first message with X25519MLKEM768 is about 1.5 KB, which takes two QUIC packets.
//! A node that refuses the ALPN of such a message, as a node on 0.1.12 refuses `noos/forward/1`,
//! sends no close for it (a limit of its QUIC stack, noq 1.5, which only closes a connection that
//! spans packets once it has validated the dialler's address), so the dialler waits out its limit
//! rather than hearing the refusal.
//!
//! rustls remembers, for each node, the key exchange its last connection to it agreed, and starts
//! the next one with only that key. For a node on 0.1.14 or earlier that is X25519, so every dial
//! after the first is the one-packet message it always was, and a refusal arrives straight away.
//! A node on this version gets X25519MLKEM768 again: it asks for it, one round trip later.
//!
//! So before a dial on a protocol an older release may not have ([`connect`]: forwarding,
//! hardware, usage and removals), a node makes sure rustls has that hint for a member it knows
//! is on an older release. A forward first reaches the member on the member protocol, which
//! every release speaks. If that reused a connection the member made, after this node restarted
//! say, this node has never dialled it, so it dials it on the member protocol and hangs up
//! straight away. [`Dialled`] keeps track of what this node has learnt.
//!
//! # Why not aws-lc-rs
//!
//! rustls's own X25519MLKEM768 comes with its aws-lc-rs provider, which builds a C library
//! with `CMake`, and NASM on Windows. This one takes X25519 from ring, which iroh already uses,
//! and ML-KEM-768 from the `ml-kem` crate, which is Rust alone, so every release target builds
//! it with the toolchain it already has.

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

/// The length of an ML-KEM-768 encapsulation key, the dialler's half of its share.
const MLKEM768_KEY_LEN: usize = 1184;

/// The length of an ML-KEM-768 ciphertext, the answerer's half of its share.
const MLKEM768_CIPHERTEXT_LEN: usize = 1088;

/// The length of an X25519 public key, the other half of either share.
const X25519_LEN: usize = 32;

/// What a share of the wrong length, or an ML-KEM key that isn't one, is.
const INVALID_KEY_SHARE: Error = Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare);

/// The key exchanges a node offers, in the order it prefers them.
///
/// With `post_quantum`, X25519MLKEM768 first, then ring's own: X25519, P-256 and P-384, the
/// fallback a node on 0.1.14 takes. Without it, ring's own alone, which is exactly what a node on
/// 0.1.14 offers: how a test stands in for one.
///
/// The provider is the endpoint's, so it also covers the HTTPS connections to relays, where the
/// same fallback applies to a server that doesn't offer X25519MLKEM768.
pub(crate) fn provider(post_quantum: bool) -> Arc<CryptoProvider> {
    let mut provider = ring::default_provider();
    if post_quantum {
        provider.kx_groups.insert(0, X25519MLKEM768);
    }
    Arc::new(provider)
}

/// The key exchange `connection` agreed its keys with, once its handshake is done.
pub(crate) fn agreed_with(connection: &Connection) -> Option<NamedGroup> {
    connection
        .handshake_data()?
        .downcast::<noq::crypto::rustls::HandshakeData>()
        .ok()?
        .negotiated_key_exchange_group
}

/// Whether `connection` agreed its keys with X25519MLKEM768.
pub(crate) fn is_post_quantum(connection: &Connection) -> bool {
    agreed_with(connection) == Some(NamedGroup::X25519MLKEM768)
}

/// What this node has learnt, since it started, about the key exchange of each node it has
/// had a connection with.
///
/// See [a protocol the other node doesn't speak](self#a-protocol-the-other-node-doesnt-speak).
#[derive(Debug, Clone, Default)]
pub(crate) struct Dialled(Arc<Mutex<Learnt>>);

#[derive(Debug, Default)]
struct Learnt {
    /// The nodes this node dialled and finished a handshake with: rustls holds a key exchange
    /// hint for each.
    hinted: HashSet<EndpointId>,
    /// The nodes whose last connection, either way, agreed something other than
    /// X25519MLKEM768: nodes on 0.1.14 or earlier.
    older: HashSet<EndpointId>,
}

impl Dialled {
    fn learnt(&self) -> std::sync::MutexGuard<'_, Learnt> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether a dial to `node` would be the first to a node known to be on an older release:
    /// one rustls would greet with the two-packet hello.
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

/// Dial `member` on `alpn`, a protocol a node on an older release may not speak.
///
/// A member known to be on an older release, from a connection it made to this node, and not
/// yet dialled by this node in this run, is first dialled on the member protocol, which every
/// release speaks, and hung up on straight away. That handshake leaves rustls with the member's
/// key exchange, X25519, so the dial on `alpn` is the one-packet hello the member can refuse.
/// See [a protocol the other node doesn't speak](self#a-protocol-the-other-node-doesnt-speak).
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

/// What the first dial in [`connect`] closes with: nothing went wrong.
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// X25519MLKEM768: ML-KEM-768 and X25519, in that order in each share and in the secret.
pub(crate) static X25519MLKEM768: &dyn SupportedKxGroup = &Hybrid;

/// [`X25519MLKEM768`]'s implementation.
#[derive(Debug)]
struct Hybrid;

impl SupportedKxGroup for Hybrid {
    /// The dialler's half: a fresh ML-KEM-768 key pair and a fresh X25519 key pair.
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

    /// The answerer's half, all at once: encapsulate to the dialler's ML-KEM key, and complete
    /// X25519 with its X25519 key.
    fn start_and_complete(&self, client_share: &[u8]) -> Result<CompletedKeyExchange, Error> {
        if client_share.len() != MLKEM768_KEY_LEN + X25519_LEN {
            return Err(INVALID_KEY_SHARE);
        }
        let (key, x25519_share) = client_share.split_at(MLKEM768_KEY_LEN);

        let key = Array::try_from(key).map_err(|_| INVALID_KEY_SHARE)?;
        // Checks the key is one: FIPS 203's modulus check on every coefficient.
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

    /// TLS 1.3 only, as the draft says: TLS 1.2 has no key share to carry it.
    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

/// The dialler's key exchange, waiting for the answerer's share.
struct Active {
    x25519: Box<dyn ActiveKeyExchange>,
    decapsulation: DecapsulationKey,
    /// The ML-KEM key, then the X25519 key: what the dialler sends.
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

    /// The X25519 half, offered on its own as well: a node on 0.1.14 takes it straight away,
    /// rather than asking for another first message.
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

/// Writes the ALPN and the key exchange of every connection a node makes or takes to a file:
/// [`Config::key_exchange_log`](crate::Config::key_exchange_log), for tests.
#[derive(Debug)]
pub(crate) struct KeyExchangeLog {
    path: PathBuf,
    /// Held while writing, so lines from connections at the same time don't mix.
    writing: Mutex<()>,
}

impl KeyExchangeLog {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            writing: Mutex::new(()),
        }
    }

    /// Append `<ALPN> <key exchange>` for `connection`. A line that can't be written is left out:
    /// the log is for tests, which notice what is missing.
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

    /// The dialler's share, the answerer's share, and the secret each end agreed.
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

        // An answerer on 0.1.14 completes X25519 alone with it.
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

    /// FIPS 203 refuses an encapsulation key with a coefficient of 3329 or more: all ones is
    /// one, 4095 in every coefficient.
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

    /// A node that refuses everything but the member protocol, as a node on an older release
    /// refuses a protocol it doesn't have.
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

    /// An endpoint on this machine offering `provider(post_quantum)`.
    async fn endpoint(post_quantum: bool, dialled: &Dialled) -> Endpoint {
        Endpoint::builder(iroh::endpoint::presets::Minimal)
            .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
            .crypto_provider(provider(post_quantum))
            .hooks(dialled.clone())
            .bind()
            .await
            .expect("bind an endpoint")
    }

    /// A node's first dial to a node on 0.1.12, which offers X25519 alone and refuses
    /// `noos/forward/1`, hears the refusal at once rather than waiting out its limit. The old
    /// node has a connection to it, as it does when it has just restarted and the member reached
    /// it first, but it has never dialled the old node itself.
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

    /// A node on this version still agrees X25519MLKEM768 on such a dial.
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
