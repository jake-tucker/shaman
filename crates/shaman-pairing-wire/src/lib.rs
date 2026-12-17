//! The schema of the Pairing wire, and the check that holds it to
//! compatibility (ADR-0078).
//!
//! Everything a Peer may ask of a Serving Server, the pairing ceremony
//! included, is described from its types in [`pairing_wire`] and written down
//! in `pairing-wire.json` beside this crate: each route by what it takes and
//! answers, each header by how its value is spelled, and each type by both
//! what its reader requires and what its writer always writes. The Serving
//! side's tests hold the routes it names to exactly those the Server's route
//! table serves a Peer, and its listener carries a Peer's request on only to
//! a route that table serves, so no route escapes the schema.
//!
//! CI writes the schema again and fails where the file is stale, and judges
//! it against the schema the change started from: a removal, a rename, a
//! retype, a newly required field, a field a writer may now leave out, or a
//! dropped or changed default fails unless `PROTOCOL_FLOOR` rises to the
//! change's version with it, and any change to the wire fails unless
//! `PROTOCOL_VERSION` moves. Every enum an answer carries, of however many
//! kinds, must take a fallback for a kind its reader does not know and say
//! so by `x-unknown-kinds = "tolerated"`, or stand in a list marked
//! `x-unknown-kinds = "passed-over"` whose reader skips such an item, so a
//! new kind never breaks an older reader. Each mark is proved: a test reads a
//! kind no build knows through every marked type (see `fallbacks.rs`).
//! Headers say which side sends them and whether a reader requires them, so
//! a newly required header fails as a newly required field does.
//!
//! What it cannot see:
//!
//! - A field whose meaning changed while its shape did not; review and the
//!   cross-version test catch those.
//! - The parts of the ceremony that are not JSON: canonical post-quantum
//!   identities and fingerprints, RFC 9925 unsigned TLS leaves (including the
//!   `0xFE45` private-use composite signature scheme), binary `shaman-v2-`
//!   Invites, the Invite's token as the common name of the leaf a redeemer
//!   presents, and ADR-0118's binary `shaman-interactive/1` frames. Binary
//!   compatibility fixtures in `tests/binary_fixtures.rs` hold those alongside
//!   this schema (ADR-0117).
//!
//! The wire types derive their schemas behind the `schema` feature of
//! `shaman-protocol` and `shaman-pairing`, which only this crate turns on,
//! so neither the Server nor a thin Client builds them.

pub mod baselines;
mod compare;
pub mod floor;
mod schema;

pub use compare::{
    Change, ChangeKind, INVENTED_KIND, Numbers, PASSED_OVER, TOLERATED, TOLERATES_UNKNOWN_KINDS,
    Verdict, intolerance, invented_kinds, judge,
};
pub use floor::{
    FLOOR_MANIFEST_FILE, FLOOR_MANIFEST_SCHEMA_VERSION, FloorManifestError,
    PENDING_CUTOVER_REVISION, PairingFloorManifest, PinnedFloorBuild, load_floor_manifest,
    parse_floor_manifest, pin_cutover_revision, rebind_floor, validate_floor_manifest,
    validate_pinned_build, validate_pinned_build_in_slot, written_floor_manifest,
};
pub use schema::{HeaderEncoding, HeaderSent, RouteSchema, WireSchema, written};
#[cfg(test)]
mod fallbacks;
mod pairing;

pub use pairing::{SCHEMA_FILE, pairing_wire};

#[cfg(test)]
mod tests {
    use super::*;

    /// CI runs this on every platform, so a change to a type that crosses a
    /// Pairing fails until its schema is written again and committed with it.
    #[test]
    fn the_committed_schema_is_what_the_types_describe() {
        let committed = std::fs::read_to_string(SCHEMA_FILE).expect("the schema is committed");
        assert!(
            committed.replace("\r\n", "\n") == written(&pairing_wire()),
            "{SCHEMA_FILE} is stale: write it again with \
             `cargo run -p shaman-pairing-wire -- write` and commit it"
        );
    }

    /// The floor rose to 151 at the deliberate Phase 1 dynamic direct
    /// addressing and LAN discovery cutover (Spec #1168, ADRs 0119–0120, #1177,
    /// predecessor 147), replacing `GET /v1/pairing/offered-relays`
    /// (`OfferedRelays`) with `GET /v1/pairing/updates` (`PairingUpdate`),
    /// adding `discovery_secret` on Commit and `transport_support` on
    /// `PairingHealth`, and activating live direct ways and LAN discovery.
    /// Additive compatibility in both directions resumes from this floor.
    /// Raising it again requires a recorded decision.
    #[test]
    fn the_floor_stands_where_phase_one_direct_addressing_raised_it() {
        use shaman_protocol::{PROTOCOL_FLOOR, PROTOCOL_VERSION};

        assert_eq!(PROTOCOL_FLOOR, 151);
        const { assert!(PROTOCOL_VERSION >= PROTOCOL_FLOOR) };
        let committed: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(SCHEMA_FILE).expect("the schema is committed"),
        )
        .expect("the schema reads");
        assert_eq!(committed["protocol_version"], PROTOCOL_VERSION);
        assert_eq!(committed["protocol_floor"], PROTOCOL_FLOOR);
    }

    #[test]
    fn the_schema_is_built_the_same_every_time() {
        assert_eq!(written(&pairing_wire()), written(&pairing_wire()));
    }

    #[test]
    fn the_schema_judged_against_itself_has_nothing_to_say() {
        let wire = pairing_wire();
        let verdict = judge(&wire, &wire).unwrap();
        assert!(verdict.changes.is_empty(), "{}", verdict.report());
        assert!(verdict.passes(), "{}", verdict.report());
    }
}
