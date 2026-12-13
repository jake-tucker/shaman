//! Hybrid post-quantum `X25519MLKEM768` key exchange (`draft-ietf-tls-ecdhe-mlkem`,
//! code point `0x11EC`) built from `libcrux-ml-kem`'s formally verified ML-KEM-768
//! and `ring`'s classical X25519.
//!
//! Wire layout (ML-KEM-768 first, X25519 second):
//! - Client key share: `mlkem768_ek (1184 B) || x25519_pk (32 B)` = 1216 bytes
//! - Server key share: `mlkem768_ct (1088 B) || x25519_pk (32 B)` = 1120 bytes
//! - Shared secret:    `mlkem768_ss (32 B)   || x25519_ss (32 B)` = 64 bytes

use libcrux_ml_kem::{
    KEY_GENERATION_SEED_SIZE, SHARED_SECRET_SIZE,
    mlkem768::{self, MlKem768Ciphertext, MlKem768PrivateKey, MlKem768PublicKey},
};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::{
    Error, NamedGroup, PeerMisbehaved, ProtocolVersion,
    crypto::{
        ActiveKeyExchange, CompletedKeyExchange, SharedSecret, SupportedKxGroup,
        ring as rustls_ring,
    },
    ffdhe_groups::FfdheGroup,
};
use zeroize::Zeroize;

const MLKEM768_EK_LEN: usize = MlKem768PublicKey::len();
const MLKEM768_CT_LEN: usize = MlKem768Ciphertext::len();
const X25519_SHARE_LEN: usize = 32;
const CLIENT_SHARE_LEN: usize = MLKEM768_EK_LEN + X25519_SHARE_LEN;
const SERVER_SHARE_LEN: usize = MLKEM768_CT_LEN + X25519_SHARE_LEN;
const COMBINED_SECRET_LEN: usize = SHARED_SECRET_SIZE + X25519_SHARE_LEN;

const INVALID_KEY_SHARE: Error = Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare);

/// Hybrid post-quantum key exchange combining FIPS 203 ML-KEM-768 with X25519
/// (exposing the classical X25519 share for pre-cutover fallback providers).
pub(crate) static X25519MLKEM768: &dyn SupportedKxGroup = &X25519MlKem768 {
    allow_classical_component: true,
};

/// Strict hybrid post-quantum `X25519MLKEM768` key exchange with no classical
/// component fallback or retry (ADR-0115, ADR-0117).
pub(crate) static X25519MLKEM768_STRICT: &dyn SupportedKxGroup = &X25519MlKem768 {
    allow_classical_component: false,
};

#[derive(Debug)]
struct X25519MlKem768 {
    allow_classical_component: bool,
}

struct ZeroizedMlKem768PrivateKey(MlKem768PrivateKey);

impl Drop for ZeroizedMlKem768PrivateKey {
    fn drop(&mut self) {
        self.0[0..].zeroize();
    }
}

impl SupportedKxGroup for X25519MlKem768 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let classical = rustls_ring::kx_group::X25519.start()?;
        let mut seed = [0u8; KEY_GENERATION_SEED_SIZE];
        SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| Error::FailedToGetRandomBytes)?;
        let key_pair = mlkem768::generate_key_pair(seed);
        seed.zeroize();

        let (private_key, public_key) = key_pair.into_parts();
        let mut combined_pub_key = Vec::with_capacity(CLIENT_SHARE_LEN);
        combined_pub_key.extend_from_slice(public_key.as_slice());
        combined_pub_key.extend_from_slice(classical.pub_key());

        Ok(Box::new(ActiveX25519MlKem768 {
            classical,
            private_key: ZeroizedMlKem768PrivateKey(private_key),
            combined_pub_key,
            allow_classical_component: self.allow_classical_component,
        }))
    }

    fn start_and_complete(&self, client_share: &[u8]) -> Result<CompletedKeyExchange, Error> {
        if client_share.len() != CLIENT_SHARE_LEN {
            return Err(INVALID_KEY_SHARE);
        }
        let (pq_share, classical_share) = client_share.split_at(MLKEM768_EK_LEN);
        let public_key = MlKem768PublicKey::try_from(pq_share).map_err(|_| INVALID_KEY_SHARE)?;
        if !mlkem768::validate_public_key(&public_key) {
            return Err(INVALID_KEY_SHARE);
        }

        let classical = rustls_ring::kx_group::X25519.start_and_complete(classical_share)?;

        let mut randomness = [0u8; SHARED_SECRET_SIZE];
        SystemRandom::new()
            .fill(&mut randomness)
            .map_err(|_| Error::FailedToGetRandomBytes)?;
        let (ciphertext, mut pq_secret) = mlkem768::encapsulate(&public_key, randomness);
        randomness.zeroize();

        let mut pub_key = Vec::with_capacity(SERVER_SHARE_LEN);
        pub_key.extend_from_slice(ciphertext.as_slice());
        pub_key.extend_from_slice(&classical.pub_key);

        let secret = combine_secrets(&mut pq_secret, classical.secret.secret_bytes())?;

        Ok(CompletedKeyExchange {
            group: NamedGroup::X25519MLKEM768,
            pub_key,
            secret,
        })
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

struct ActiveX25519MlKem768 {
    classical: Box<dyn ActiveKeyExchange>,
    private_key: ZeroizedMlKem768PrivateKey,
    combined_pub_key: Vec<u8>,
    allow_classical_component: bool,
}

impl ActiveKeyExchange for ActiveX25519MlKem768 {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        if peer_pub_key.len() != SERVER_SHARE_LEN {
            return Err(INVALID_KEY_SHARE);
        }
        let (pq_share, classical_share) = peer_pub_key.split_at(MLKEM768_CT_LEN);
        let ciphertext = MlKem768Ciphertext::try_from(pq_share).map_err(|_| INVALID_KEY_SHARE)?;

        let classical_secret = self.classical.complete(classical_share)?;
        let mut pq_secret = mlkem768::decapsulate(&self.private_key.0, &ciphertext);

        combine_secrets(&mut pq_secret, classical_secret.secret_bytes())
    }

    /// Expose the classical X25519 share only when classical fallback is enabled;
    /// strict post-quantum providers send and accept `X25519MLKEM768` alone.
    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        self.allow_classical_component
            .then(|| (self.classical.group(), self.classical.pub_key()))
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, Error> {
        if !self.allow_classical_component {
            return Err(INVALID_KEY_SHARE);
        }
        self.classical.complete(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        &self.combined_pub_key
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

fn combine_secrets(
    pq_secret: &mut [u8; SHARED_SECRET_SIZE],
    classical_secret: &[u8],
) -> Result<SharedSecret, Error> {
    if classical_secret.len() != X25519_SHARE_LEN {
        pq_secret.zeroize();
        return Err(INVALID_KEY_SHARE);
    }
    let mut combined = [0u8; COMBINED_SECRET_LEN];
    combined[..SHARED_SECRET_SIZE].copy_from_slice(pq_secret);
    combined[SHARED_SECRET_SIZE..].copy_from_slice(classical_secret);
    pq_secret.zeroize();
    let secret = SharedSecret::from(&combined[..]);
    combined.zeroize();
    Ok(secret)
}
