//! The verification pipeline an installed Shaman runs over a release's manifest, end to end: signing, the keys a
//! build trusts through a rotation and a failover, verify-before-parse, the body caps, and what a parsed manifest is
//! held to.

use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
use shaman_release_manifest::{
    ArchiveKind, Artifact, Artifacts, EMBEDDED_PUBLIC_KEYS, FileRef, InvalidDocument,
    MAX_MANIFEST_BYTES, MAX_SIGNATURES_BYTES, Manifest, RelativeFilename, ReleaseTrack,
    RequestedRelease, Sha256, SignatureEntry, SignatureEnvelope, SigningKey, TrustedKey,
    VerifyError, Version, sign_manifest, to_document, verify_manifest, verify_signatures,
};

const RUNNING: Version = Version::new(0, 5, 0);

fn key() -> SigningKey {
    SigningKey::generate().unwrap().0
}

fn artifact(filename: &str, archive: ArchiveKind) -> Artifact {
    Artifact {
        file: FileRef {
            filename: RelativeFilename::new(filename).unwrap(),
            sha256: Sha256::of(filename.as_bytes()),
            size: 1234,
        },
        archive,
    }
}

fn manifest(version: &str) -> Manifest {
    let version: Version = version.parse().unwrap();
    let tag = version.tag();
    let bare = BTreeMap::from([(
        "aarch64-apple-darwin".to_owned(),
        artifact(
            &format!("shaman-{tag}-aarch64-apple-darwin.tar.gz"),
            ArchiveKind::TarGz,
        ),
    )]);
    let desktop = BTreeMap::from([(
        "aarch64-apple-darwin".to_owned(),
        artifact(
            &format!("shaman-desktop-{tag}-aarch64-apple-darwin.zip"),
            ArchiveKind::Zip,
        ),
    )]);
    Manifest {
        schema_version: 1,
        product: "shaman".to_owned(),
        track: "stable".to_owned(),
        version,
        tag: tag.clone(),
        published_at: "2026-12-04T15:00:00Z".to_owned(),
        minimum_updater_version: None,
        release_url: format!("https://github.com/jake-tucker/shaman/releases/tag/{tag}"),
        release_notes: FileRef {
            filename: RelativeFilename::new("release-notes.json").unwrap(),
            sha256: Sha256::of(b"notes"),
            size: 5,
        },
        artifacts: Artifacts { bare, desktop },
    }
}

/// Verifies as an updater of version [`RUNNING`] does, having asked for the stable release `tag`.
fn verify_release(
    manifest: &[u8],
    signatures: &[u8],
    trusted: &[TrustedKey],
    tag: &str,
) -> Result<Manifest, VerifyError> {
    let requested = RequestedRelease {
        track: ReleaseTrack::Stable,
        tag,
    };
    verify_manifest(manifest, signatures, trusted, &requested, RUNNING)
}

fn trust(keys: &[&SigningKey]) -> Vec<TrustedKey> {
    keys.iter().map(|key| key.trusted_key()).collect()
}

/// `manifest.json.sig` for `bytes`, signed by each of `keys`.
fn sign(bytes: &[u8], keys: &[&SigningKey]) -> Vec<u8> {
    let envelope = SignatureEnvelope {
        schema_version: 1,
        signatures: keys.iter().map(|key| key.sign(bytes)).collect(),
    };
    to_document(&envelope)
}

#[test]
fn a_signed_manifest_verifies_and_reads_back_as_written() {
    let primary = key();
    let backup = key();
    let written = manifest("0.5.3");
    let bytes = to_document(&written);
    let signatures = sign_manifest(&bytes, std::slice::from_ref(&primary)).unwrap();
    let trusted = trust(&[&primary, &backup]);

    let verified = verify_signatures(&bytes, &signatures, &trusted).unwrap();
    assert_eq!(verified.signed_by(), [primary.key_id()]);
    let read = verify_release(&bytes, &signatures, &trusted, "v0.5.3").unwrap();
    assert_eq!(read, written);
}

#[test]
fn the_offline_backup_alone_is_trusted_after_a_failover() {
    let primary = key();
    let backup = key();
    let bytes = to_document(&manifest("0.5.3"));
    let signatures = sign(&bytes, &[&backup]);
    verify_release(&bytes, &signatures, &trust(&[&primary, &backup]), "v0.5.3").unwrap();
}

#[test]
fn sign_manifest_signs_with_the_primary_and_the_next_key_together() {
    let keys = [key(), key()];
    let bytes = to_document(&manifest("0.5.3"));
    let signatures = sign_manifest(&bytes, &keys).unwrap();
    let verified = verify_signatures(&bytes, &signatures, &trust(&[&keys[0], &keys[1]])).unwrap();
    assert_eq!(verified.signed_by(), [keys[0].key_id(), keys[1].key_id()]);
    for key in &keys {
        verify_release(&bytes, &signatures, &trust(&[key]), "v0.5.3").unwrap();
    }
}

#[test]
fn builds_trusting_either_rotation_key_accept_a_dual_signed_manifest() {
    let old = key();
    let new = key();
    let backup = key();
    let bytes = to_document(&manifest("0.5.3"));
    let signatures = sign(&bytes, &[&old, &new]);

    // An install from before the rotation trusts the old key and the backup.
    let before = verify_signatures(&bytes, &signatures, &trust(&[&old, &backup])).unwrap();
    assert_eq!(before.signed_by(), [old.key_id()]);
    // One from during the overlap trusts all three, and both signatures verify.
    let during = verify_signatures(&bytes, &signatures, &trust(&[&old, &new, &backup])).unwrap();
    assert_eq!(during.signed_by(), [old.key_id(), new.key_id()]);
    // One from after the old key is dropped trusts the new key and the backup.
    let after = verify_signatures(&bytes, &signatures, &trust(&[&new, &backup])).unwrap();
    assert_eq!(after.signed_by(), [new.key_id()]);
}

#[test]
fn an_install_whose_keys_were_all_retired_fails_closed() {
    let old = key();
    let new = key();
    let backup = key();
    let bytes = to_document(&manifest("0.5.3"));
    // Signed once the old key has stopped signing.
    let signatures = sign(&bytes, &[&new]);
    assert_eq!(
        verify_release(&bytes, &signatures, &trust(&[&old, &backup]), "v0.5.3").unwrap_err(),
        VerifyError::NoTrustedSignature
    );
}

#[test]
fn a_signature_by_an_unknown_key_is_never_trusted() {
    let trusted = key();
    let stranger = key();
    let bytes = to_document(&manifest("0.5.3"));
    let signatures = sign(&bytes, &[&stranger]);
    assert_eq!(
        verify_release(&bytes, &signatures, &trust(&[&trusted]), "v0.5.3").unwrap_err(),
        VerifyError::NoTrustedSignature
    );
}

#[test]
fn a_signature_claiming_a_trusted_key_id_it_was_not_made_by_fails() {
    let trusted = key();
    let stranger = key();
    let bytes = to_document(&manifest("0.5.3"));
    let mut entry = stranger.sign(&bytes);
    entry.key_id = trusted.key_id();
    let signatures = to_document(&SignatureEnvelope {
        schema_version: 1,
        signatures: vec![entry],
    });
    assert_eq!(
        verify_signatures(&bytes, &signatures, &trust(&[&trusted])).unwrap_err(),
        VerifyError::NoTrustedSignature
    );
}

#[test]
fn a_build_trusts_no_key_it_does_not_embed() {
    let unembedded = key();
    let bytes = to_document(&manifest("0.5.3"));
    let signatures = sign(&bytes, &[&unembedded]);
    assert_eq!(
        verify_release(&bytes, &signatures, EMBEDDED_PUBLIC_KEYS, "v0.5.3").unwrap_err(),
        VerifyError::NoTrustedSignature
    );
}

#[test]
fn a_manifest_changed_after_signing_fails() {
    let primary = key();
    let mut bytes = to_document(&manifest("0.5.3"));
    let signatures = sign(&bytes, &[&primary]);
    let at = bytes.iter().position(|&byte| byte == b'3').unwrap();
    bytes[at] = b'4';
    assert_eq!(
        verify_signatures(&bytes, &signatures, &trust(&[&primary])).unwrap_err(),
        VerifyError::NoTrustedSignature
    );
}

/// A key and its signing half, made with `ring` alone, for signing other than `SigningKey` signs.
fn raw_pair() -> (Ed25519KeyPair, SigningKey) {
    let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    (
        Ed25519KeyPair::from_pkcs8(document.as_ref()).unwrap(),
        SigningKey::from_pkcs8(document.as_ref()).unwrap(),
    )
}

fn envelope_of(key: &SigningKey, signature: &[u8]) -> Vec<u8> {
    to_document(&SignatureEnvelope {
        schema_version: 1,
        signatures: vec![SignatureEntry {
            key_id: key.key_id(),
            ed25519: STANDARD.encode(signature),
        }],
    })
}

#[test]
fn a_signature_over_the_bare_manifest_or_another_domain_fails() {
    let (pair, key) = raw_pair();
    let bytes = to_document(&manifest("0.5.3"));
    let trusted = trust(&[&key]);

    let bare = pair.sign(&bytes);
    assert_eq!(
        verify_signatures(&bytes, &envelope_of(&key, bare.as_ref()), &trusted).unwrap_err(),
        VerifyError::NoTrustedSignature
    );

    let mut pointer = b"shaman-track-pointer-v1\n".to_vec();
    pointer.extend_from_slice(&bytes);
    let replayed = pair.sign(&pointer);
    assert_eq!(
        verify_signatures(&bytes, &envelope_of(&key, replayed.as_ref()), &trusted).unwrap_err(),
        VerifyError::NoTrustedSignature
    );

    let mut domain = b"shaman-release-manifest-v1\n".to_vec();
    domain.extend_from_slice(&bytes);
    let right = pair.sign(&domain);
    verify_signatures(&bytes, &envelope_of(&key, right.as_ref()), &trusted).unwrap();
}

#[test]
fn malformed_json_is_never_parsed_before_a_trusted_signature_verifies() {
    let trusted = key();
    let stranger = key();
    let bytes = b"{ this is not json".to_vec();

    // Unsigned by a trusted key, it is refused for that alone, before anything reads it.
    assert_eq!(
        verify_release(
            &bytes,
            &sign(&bytes, &[&stranger]),
            &trust(&[&trusted]),
            "v0.5.3"
        )
        .unwrap_err(),
        VerifyError::NoTrustedSignature
    );
    // Signed by one, it is read, and refused as malformed.
    assert!(matches!(
        verify_release(
            &bytes,
            &sign(&bytes, &[&trusted]),
            &trust(&[&trusted]),
            "v0.5.3"
        )
        .unwrap_err(),
        VerifyError::MalformedManifest(_)
    ));
}

#[test]
fn each_body_is_held_to_its_cap_before_anything_decodes_it() {
    let primary = key();
    let trusted = trust(&[&primary]);

    let oversized = vec![b' '; MAX_MANIFEST_BYTES + 1];
    assert_eq!(
        verify_signatures(&oversized, b"not even json", &trusted).unwrap_err(),
        VerifyError::ManifestTooLarge {
            size: MAX_MANIFEST_BYTES + 1
        }
    );

    let bytes = to_document(&manifest("0.5.3"));
    let oversized = vec![b' '; MAX_SIGNATURES_BYTES + 1];
    assert_eq!(
        verify_signatures(&bytes, &oversized, &trusted).unwrap_err(),
        VerifyError::SignaturesTooLarge {
            size: MAX_SIGNATURES_BYTES + 1
        }
    );

    // A manifest of exactly the cap is read.
    let mut padded = to_document(&manifest("0.5.3"));
    padded.resize(MAX_MANIFEST_BYTES, b' ');
    let signatures = sign(&padded, &[&primary]);
    verify_release(&padded, &signatures, &trusted, "v0.5.3").unwrap();
}

#[test]
fn a_newer_schema_is_refused_as_such_whatever_else_it_changed() {
    let primary = key();
    let bytes = br#"{ "schema_version": 2, "entirely": ["different", "fields"] }"#.to_vec();
    let signatures = sign(&bytes, &[&primary]);
    assert_eq!(
        verify_release(&bytes, &signatures, &trust(&[&primary]), "v0.5.3").unwrap_err(),
        VerifyError::UnsupportedManifestSchema { schema_version: 2 }
    );
}

fn verify_written(written: &Manifest, tag: &str) -> Result<Manifest, VerifyError> {
    let primary = key();
    let bytes = to_document(written);
    let signatures = sign(&bytes, &[&primary]);
    verify_release(&bytes, &signatures, &trust(&[&primary]), tag)
}

#[test]
fn a_manifest_needing_a_newer_updater_is_refused_as_such() {
    let mut written = manifest("0.5.3");
    written.minimum_updater_version = Some(Version::new(0, 5, 1));
    assert_eq!(
        verify_written(&written, "v0.5.3").unwrap_err(),
        VerifyError::UpdaterTooOld {
            minimum: Version::new(0, 5, 1),
            running: RUNNING
        }
    );
    written.minimum_updater_version = Some(RUNNING);
    verify_written(&written, "v0.5.3").unwrap();
}

#[test]
fn a_manifest_for_another_tag_track_or_product_is_refused() {
    assert_eq!(
        verify_written(&manifest("0.5.3"), "v0.5.4").unwrap_err(),
        VerifyError::WrongTag {
            expected: "v0.5.4".to_owned(),
            found: "v0.5.3".to_owned()
        }
    );

    let mut nightly = manifest("0.5.3");
    nightly.track = "nightly".to_owned();
    assert_eq!(
        verify_written(&nightly, "v0.5.3").unwrap_err(),
        VerifyError::WrongTrack {
            expected: ReleaseTrack::Stable,
            found: "nightly".to_owned()
        }
    );

    let mut other = manifest("0.5.3");
    other.product = "other".to_owned();
    assert_eq!(
        verify_written(&other, "v0.5.3").unwrap_err(),
        VerifyError::InvalidManifest(InvalidDocument::WrongProduct("other".to_owned()))
    );
}

#[test]
fn a_manifest_whose_tag_does_not_name_its_version_is_refused() {
    let mut written = manifest("0.5.3");
    written.tag = "v0.5.4".to_owned();
    assert_eq!(
        verify_written(&written, "v0.5.4").unwrap_err(),
        VerifyError::InvalidManifest(InvalidDocument::TagNotVersion {
            tag: "v0.5.4".to_owned(),
            version: Version::new(0, 5, 3)
        })
    );
}

#[test]
fn a_release_no_newer_than_the_running_build_is_refused() {
    assert_eq!(
        verify_written(&manifest("0.5.0"), "v0.5.0").unwrap_err(),
        VerifyError::NotNewer {
            version: RUNNING,
            running: RUNNING
        }
    );
    assert_eq!(
        verify_written(&manifest("0.4.9"), "v0.4.9").unwrap_err(),
        VerifyError::NotNewer {
            version: Version::new(0, 4, 9),
            running: RUNNING
        }
    );
}

#[test]
fn a_signed_manifest_naming_a_file_outside_the_release_is_refused() {
    let primary = key();
    for filename in [
        "../shaman.tar.gz",
        "/tmp/shaman.tar.gz",
        "dir\\shaman.tar.gz",
        "https://evil.example/shaman.tar.gz",
    ] {
        let mut value = serde_json::to_value(manifest("0.5.3")).unwrap();
        value["artifacts"]["bare"]["aarch64-apple-darwin"]["filename"] = filename.into();
        let bytes = to_document(&value);
        let signatures = sign(&bytes, &[&primary]);
        let error = verify_release(&bytes, &signatures, &trust(&[&primary]), "v0.5.3").unwrap_err();
        assert!(
            matches!(&error, VerifyError::MalformedManifest(reason) if reason.contains("not a relative filename")),
            "{filename}: {error:?}"
        );
    }
}

#[test]
fn a_desktop_entry_naming_the_disk_image_is_refused() {
    let mut written = manifest("0.5.3");
    written.artifacts.desktop.insert(
        "aarch64-apple-darwin".to_owned(),
        artifact(
            "shaman-desktop-v0.5.3-aarch64-apple-darwin.dmg",
            ArchiveKind::Zip,
        ),
    );
    assert!(matches!(
        verify_written(&written, "v0.5.3").unwrap_err(),
        VerifyError::InvalidManifest(InvalidDocument::ArchiveNotKind { .. })
    ));
}

#[test]
fn a_malformed_signature_envelope_is_refused() {
    let primary = key();
    let bytes = to_document(&manifest("0.5.3"));
    let trusted = trust(&[&primary]);
    let entry = primary.sign(&bytes);

    let newer = to_document(&serde_json::json!({ "schema_version": 2, "signatures": [entry] }));
    assert_eq!(
        verify_signatures(&bytes, &newer, &trusted).unwrap_err(),
        VerifyError::UnsupportedSignatureSchema(2)
    );

    let empty = to_document(&SignatureEnvelope {
        schema_version: 1,
        signatures: vec![],
    });
    assert_eq!(
        verify_signatures(&bytes, &empty, &trusted).unwrap_err(),
        VerifyError::NoSignatures
    );

    let twice = to_document(&SignatureEnvelope {
        schema_version: 1,
        signatures: vec![entry.clone(), entry.clone()],
    });
    assert!(matches!(
        verify_signatures(&bytes, &twice, &trusted).unwrap_err(),
        VerifyError::MalformedSignatures(_)
    ));

    let mut misnamed = serde_json::to_value(SignatureEnvelope {
        schema_version: 1,
        signatures: vec![entry],
    })
    .unwrap();
    misnamed["signatures"][0]["key_id"] = "NOT-A-KEY-ID".into();
    let misnamed = to_document(&misnamed);
    assert!(matches!(
        verify_signatures(&bytes, &misnamed, &trusted).unwrap_err(),
        VerifyError::MalformedSignatures(_)
    ));

    assert!(matches!(
        verify_signatures(&bytes, b"{ not json", &trusted).unwrap_err(),
        VerifyError::MalformedSignatures(_)
    ));
}

#[test]
fn a_manifest_pointing_a_reader_at_another_page_or_misdating_itself_is_refused() {
    for url in [
        "https://evil.example/jake-tucker/shaman/releases/tag/v0.5.3",
        "http://github.com/jake-tucker/shaman/releases/tag/v0.5.3",
        "https://github.com/jake-tucker/shaman/releases/tag/v0.5.2",
        "https://github.com/someone-else/shaman/releases/tag/v0.5.3",
    ] {
        let mut written = manifest("0.5.3");
        written.release_url = url.to_owned();
        assert_eq!(
            verify_written(&written, "v0.5.3").unwrap_err(),
            VerifyError::InvalidManifest(InvalidDocument::WrongReleaseUrl(url.to_owned())),
        );
    }

    let mut written = manifest("0.5.3");
    written.published_at = "yesterday".to_owned();
    assert_eq!(
        verify_written(&written, "v0.5.3").unwrap_err(),
        VerifyError::InvalidManifest(InvalidDocument::NotUtcTimestamp("yesterday".to_owned())),
    );
}
