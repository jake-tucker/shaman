//! The Ed25519 public keys a build trusts to sign a release's manifest, and how a key is named.
//!
//! `EMBEDDED_PUBLIC_KEYS` holds the `[primary, backup]` pair `scripts/release-signing-wizard.sh` provisions, with any
//! key a planned rotation brings in beside them (`docs/release-signing.md`). Until that pair is provisioned it is
//! empty, so every manifest is refused: the updater fails closed rather than trusting anything unsigned. Tests pass a
//! slice of their own keys to the verifier instead.

use std::fmt;

use ring::digest;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::hex;

/// The public keys an installed Shaman trusts a release's manifest signed by.
///
/// The wizard's last stage prints each entry to paste here. Every entry's `key_id` must be the one its public key
/// derives; a test holds the table to that.
pub static EMBEDDED_PUBLIC_KEYS: &[TrustedKey] = &[
    // primary: key_id ae89d118f83e5d80
    TrustedKey::from_hex(
        "ae89d118f83e5d80",
        "4b765cc5944dc55c63e0853174953182407760f0ff9b5b592362ce8b42bfdad5",
    ),
    // backup: key_id c080caa230c714b9
    TrustedKey::from_hex(
        "c080caa230c714b9",
        "18c123f90ee8be01d0a1fa0d0f32207ac1b8fbbe9e5d09eef0ecb7d12982c55d",
    ),
];

/// How long a `key_id` is: the first 16 lowercase hex characters, 8 bytes, of the SHA-256 of a raw public key.
pub const KEY_ID_LEN: usize = 16;

/// The name a signature gives the key it was made by: the first 16 lowercase hex characters of
/// `SHA-256(raw 32-byte public key)`, which signer and verifier derive alike.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyId([u8; KEY_ID_LEN]);

impl KeyId {
    /// The `key_id` of a raw Ed25519 public key.
    pub fn of(public_key: &[u8; 32]) -> Self {
        let digest = digest::digest(&digest::SHA256, public_key);
        let spelled = hex::encode(&digest.as_ref()[..KEY_ID_LEN / 2]);
        let mut id = [0u8; KEY_ID_LEN];
        id.copy_from_slice(spelled.as_bytes());
        Self(id)
    }

    /// A `key_id` as a signature spells it, or `None` where it is not 16 lowercase hex characters.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes: [u8; KEY_ID_LEN] = text.as_bytes().try_into().ok()?;
        hex::is_lowercase_hex(&bytes).then_some(Self(bytes))
    }

    /// The `key_id` as a signature spells it.
    pub fn as_str(&self) -> &str {
        // Only lowercase hex digits are ever held.
        std::str::from_utf8(&self.0).expect("a key_id is ASCII")
    }
}

impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for KeyId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for KeyId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "{text:?} is not a key_id of 16 lowercase hex characters"
            ))
        })
    }
}

impl fmt::Debug for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyId({})", self.as_str())
    }
}

/// An Ed25519 public key trusted to sign a release's manifest, with its `key_id`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TrustedKey {
    key_id: KeyId,
    public_key: [u8; 32],
}

impl TrustedKey {
    /// A trusted key from its `key_id` and its raw public key, each in lowercase hex, as `EMBEDDED_PUBLIC_KEYS`
    /// spells its entries. Evaluated where the table is compiled, so a malformed entry fails the build; that the
    /// `key_id` is the one the key derives is held by a test.
    pub const fn from_hex(key_id: &str, public_key: &str) -> Self {
        let key_id = key_id.as_bytes();
        assert!(
            key_id.len() == KEY_ID_LEN && hex::is_lowercase_hex(key_id),
            "a key_id is 16 lowercase hex characters"
        );
        let mut id = [0u8; KEY_ID_LEN];
        id.copy_from_slice(key_id);
        let Some(public_key) = hex::decode::<32>(public_key.as_bytes()) else {
            panic!("a public key is 64 lowercase hex characters");
        };
        Self {
            key_id: KeyId(id),
            public_key,
        }
    }

    /// A trusted key from its raw public key, deriving its `key_id`.
    pub fn from_public_key(public_key: [u8; 32]) -> Self {
        Self {
            key_id: KeyId::of(&public_key),
            public_key,
        }
    }

    /// A trusted key from its raw public key spelled in lowercase hex, as a test's configuration and
    /// `verify --trusted-key` name one, or `None` where it is not 64 lowercase hex characters.
    pub fn parse_public_key_hex(text: &str) -> Option<Self> {
        hex::decode::<32>(text.as_bytes()).map(Self::from_public_key)
    }

    pub fn key_id(&self) -> KeyId {
        self.key_id
    }

    pub fn public_key(&self) -> &[u8; 32] {
        &self.public_key
    }

    /// The raw public key in lowercase hex, as `keygen` prints it and `verify --trusted-key` takes it.
    pub fn public_key_hex(&self) -> String {
        hex::encode(&self.public_key)
    }

    /// The entry to paste into `EMBEDDED_PUBLIC_KEYS` for this key, under a comment naming its `role`.
    pub fn rust_entry(&self, role: &str) -> String {
        format!(
            "    // {role}: key_id {key_id}\n    TrustedKey::from_hex(\n        \"{key_id}\",\n        \"{public_key}\",\n    ),\n",
            key_id = self.key_id,
            public_key = self.public_key_hex(),
        )
    }
}

impl fmt::Debug for TrustedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustedKey")
            .field("key_id", &self.key_id)
            .field("public_key", &hex::encode(&self.public_key))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_id_is_the_first_sixteen_hex_characters_of_the_keys_sha256() {
        let public_key = [7u8; 32];
        let digest = digest::digest(&digest::SHA256, &public_key);
        let expected = &hex::encode(digest.as_ref())[..16];
        assert_eq!(KeyId::of(&public_key).as_str(), expected);
        assert_eq!(KeyId::parse(expected), Some(KeyId::of(&public_key)));
    }

    #[test]
    fn a_key_id_is_only_ever_sixteen_lowercase_hex_characters() {
        assert!(KeyId::parse("0123456789abcdef").is_some());
        assert!(KeyId::parse("0123456789ABCDEF").is_none());
        assert!(KeyId::parse("0123456789abcde").is_none());
        assert!(KeyId::parse("0123456789abcdef0").is_none());
        assert!(KeyId::parse("0123456789abcdeg").is_none());
    }

    #[test]
    fn every_embedded_key_id_is_the_one_its_key_derives() {
        for key in EMBEDDED_PUBLIC_KEYS {
            assert_eq!(
                key.key_id(),
                KeyId::of(key.public_key()),
                "an entry of EMBEDDED_PUBLIC_KEYS names its key by the wrong key_id: {key:?}"
            );
        }
    }

    #[test]
    fn no_embedded_key_is_listed_twice() {
        for (index, key) in EMBEDDED_PUBLIC_KEYS.iter().enumerate() {
            assert!(
                !EMBEDDED_PUBLIC_KEYS[..index]
                    .iter()
                    .any(|earlier| earlier.key_id() == key.key_id()),
                "EMBEDDED_PUBLIC_KEYS lists {} twice",
                key.key_id()
            );
        }
    }

    #[test]
    fn the_printed_entry_compiles_to_the_same_key() {
        let key = TrustedKey::from_public_key([0xab; 32]);
        let entry = key.rust_entry("primary");
        assert!(entry.contains("// primary: key_id "));
        let spelled = hex::encode(key.public_key());
        // The entry spells exactly what `from_hex` takes back.
        assert_eq!(
            TrustedKey::from_hex(key.key_id().as_str(), &spelled),
            key,
            "{entry}"
        );
        assert!(entry.contains(&format!("\"{}\"", key.key_id())));
        assert!(entry.contains(&format!("\"{spelled}\"")));
    }

    /// A table spelled as `keygen` prints its entries, evaluated where it is compiled as `EMBEDDED_PUBLIC_KEYS` is.
    static PASTED: &[TrustedKey] = &[
        // primary: key_id 1d5e6b8e45053b8b
        TrustedKey::from_hex(
            "1d5e6b8e45053b8b",
            "5c748ebd7b012087e389eb68aa32c0589b6f92c3ca4786bb49dad2263bdccec6",
        ),
    ];

    #[test]
    fn an_entry_pasted_as_printed_compiles_into_a_static_table() {
        let key = PASTED[0];
        assert_eq!(key.key_id(), KeyId::of(key.public_key()));
        // Printed for the top-level table; this one is indented a level deeper.
        let printed = key.rust_entry("primary");
        let unindented = |text: &str| text.lines().map(str::trim).collect::<Vec<_>>().join("\n");
        assert!(
            unindented(include_str!("keys.rs")).contains(&unindented(&printed)),
            "the table above is not spelled as printed:\n{printed}"
        );
    }

    #[test]
    fn a_public_key_in_hex_is_trusted_by_its_derived_key_id() {
        let spelled = "ab".repeat(32);
        let key = TrustedKey::parse_public_key_hex(&spelled).unwrap();
        assert_eq!(key.key_id(), KeyId::of(&[0xab; 32]));
        assert!(TrustedKey::parse_public_key_hex(&"AB".repeat(32)).is_none());
        assert!(TrustedKey::parse_public_key_hex("abcd").is_none());
    }
}
