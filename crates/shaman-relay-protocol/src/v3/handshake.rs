//! Each step consumes the preceding one. The endpoint supplies its configured
//! address independently. The relay supplies its own address and opening header.
use super::*;
use shaman_identity::{IdentitySigner, SignContext, SignError};

pub struct Opening<'a> {
    signer: &'a IdentitySigner,
    address: &'a str,
    offer: bool,
}

#[derive(Debug)]
pub enum OpeningError {
    Refused(Refusal),
    Unexpected,
    Sign(SignError),
}

impl<'a> Opening<'a> {
    pub fn start(
        signer: &'a IdentitySigner,
        address: &'a str,
        offer: bool,
    ) -> (Self, ServerMessage) {
        (
            Self {
                signer,
                address,
                offer,
            },
            ServerMessage::Hello {
                versions: SPOKEN.to_vec(),
                identity: Bytes(signer.identity().as_bytes().to_vec()),
                packets: offer,
            },
        )
    }

    pub async fn answer(
        self,
        challenge: &RelayMessage,
        context: &SignContext,
    ) -> Result<(AwaitProven, ServerMessage), OpeningError> {
        let RelayMessage::Challenge {
            version,
            relay,
            nonce,
        } = challenge
        else {
            return Err(unexpected(challenge));
        };
        if relay != self.address {
            return Err(OpeningError::Unexpected);
        }
        let message = proof_message(*version, relay, &nonce.0, self.signer.identity())
            .map_err(|_| OpeningError::Unexpected)?;
        let signature = self
            .signer
            .submit_with_context(message, context)
            .map_err(OpeningError::Sign)?
            .await
            .map_err(OpeningError::Sign)?;
        Ok((
            AwaitProven(Control::new(
                self.signer.fingerprint(),
                self.offer,
                relay,
                Side::Server,
            )),
            ServerMessage::Proof {
                signature: Bytes(signature),
            },
        ))
    }
}

fn unexpected(message: &RelayMessage) -> OpeningError {
    match message {
        RelayMessage::Refused { refusal, .. } => OpeningError::Refused(refusal.clone()),
        _ => OpeningError::Unexpected,
    }
}

pub struct AwaitProven(Control);

impl AwaitProven {
    pub fn finish(mut self, reply: &RelayMessage) -> Result<Control, OpeningError> {
        let RelayMessage::Proven { login, packets } = reply else {
            return Err(unexpected(reply));
        };
        if *packets && !self.0.packets {
            return Err(OpeningError::Unexpected);
        }
        self.0.packets = *packets;
        self.0.logged_in = login.is_some();
        Ok(self.0)
    }
}

pub struct Challenge {
    verified: Verified,
    transcript: Vec<u8>,
}

impl Challenge {
    pub fn issue(
        address: &str,
        header: Option<&str>,
        hello: &ServerMessage,
        enabled: bool,
    ) -> Result<(Self, RelayMessage), Refusal> {
        let ServerMessage::Hello {
            versions,
            identity,
            packets,
        } = hello
        else {
            return Err(Refusal::Unexpected);
        };
        crate::agree(versions, SPOKEN).map_err(|behind| Refusal::VersionNotSupported {
            versions: SPOKEN.to_vec(),
            behind,
        })?;
        let identity = v2::decode_identity(&identity.0).map_err(|_| Refusal::UnsupportedKey)?;
        if header.and_then(|h| Fingerprint::from_hex(h).ok()) != Some(identity.fingerprint()) {
            return Err(Refusal::Unexpected);
        }
        let nonce = random_bytes::<{ crate::NONCE_LEN }>()?;
        let transcript =
            proof_message(VERSION, address, &nonce, &identity).map_err(|_| Refusal::Unexpected)?;
        let control = Control::new(
            identity.fingerprint(),
            enabled && *packets,
            address,
            Side::Relay,
        );
        Ok((
            Self {
                verified: Verified { identity, control },
                transcript,
            },
            RelayMessage::Challenge {
                version: VERSION,
                relay: address.into(),
                nonce: Bytes(nonce.to_vec()),
            },
        ))
    }

    /// Reject malformed frames before reserving a verification worker.
    /// This checks only the frame and the signing algorithm's size bounds.
    pub fn check_proof<'a>(&self, proof: &'a ServerMessage) -> Result<&'a [u8], Refusal> {
        let ServerMessage::Proof { signature } = proof else {
            return Err(Refusal::Unexpected);
        };
        let identity = &self.verified.identity;
        v2::check_signature_bounds(identity, &signature.0).map_err(|_| Refusal::WrongProof)?;
        Ok(&signature.0)
    }

    /// Run on the relay's bounded verification worker.
    pub fn verify(self, proof: &ServerMessage) -> Result<Verified, Refusal> {
        let signature = self.check_proof(proof)?;
        self.verified
            .identity
            .verify(&self.transcript, signature)
            .map_err(|_| Refusal::WrongProof)?;
        Ok(self.verified)
    }
}

pub struct Verified {
    identity: CanonicalIdentity,
    control: Control,
}

impl Verified {
    pub fn identity(&self) -> &CanonicalIdentity {
        &self.identity
    }

    /// Supply the current standing result for this verified identity.
    pub fn proven(mut self, login: Option<Account>) -> (Control, RelayMessage) {
        self.control.logged_in = login.is_some();
        let packets = self.control.packets;
        (self.control, RelayMessage::Proven { login, packets })
    }
}
