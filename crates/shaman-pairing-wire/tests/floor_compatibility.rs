//! Focused compatibility, floor-manifest, omitted-field, unknown-kind, and
//! release-baseline regression tests (Spec #1168, Issue #1169, ADR-0078).
//!
//! Uses synthetic, zero-secret fixtures exclusively (RFC 5737 documentation
//! addresses, `.example.com` hosts, and deterministic dummy pins/tokens).

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
};

use serde_json::json;
use shaman_pairing::{
    Behind, DirectListenerOffer, EnrollmentRequest, EnrollmentResponse, PairingHealth,
    PairingUpdate, TransportSupport,
    discovery::DiscoverySecret,
    invite_v2::{
        IdentityPin, InviteErrorKind, InviteToken, InviteV2, NEWER_INVITE_WAYS_MESSAGE,
        OLD_INVITE_MESSAGE, decode_invite_v2_binary, encode_invite_v2_binary, parse_invite_v2,
    },
};
use shaman_pairing_wire::{
    FLOOR_MANIFEST_FILE, PENDING_CUTOVER_REVISION, PinnedFloorBuild,
    baselines::{
        BASELINE_SCHEMA_VERSION, DuplicateDependencyAudit, MIB, RelayLoadBaselineSnapshot,
        ReleaseArtifactSizes, SizeBaselineSnapshot, compare_relay_load_baselines,
        compare_size_baselines, render_relay_load_comparison_markdown,
        render_size_comparison_markdown, scan_public_safe_text,
    },
    load_floor_manifest, pin_cutover_revision, rebind_floor, validate_floor_manifest,
    written_floor_manifest,
};
use shaman_protocol::{
    Activity, ApprovalOutcome, ApprovalSubject, CreateSessionRequest, PROTOCOL_FLOOR,
    PROTOCOL_VERSION, PeerCapability, PostureCeiling, RemoteHealth, RemoteStatus,
    SessionCatalogChange, SessionChange, SessionError, SessionErrorCode, SessionListing,
    TranscriptItem, UnreachableReason, Way,
};

fn synthetic_workspace_path() -> String {
    if cfg!(windows) {
        "C:/synthetic-workspace".to_owned()
    } else {
        "/synthetic-workspace".to_owned()
    }
}

// ---------------------------------------------------------------------------
// 1. Pinned floor manifest & cutover rebinding
// ---------------------------------------------------------------------------

#[test]
fn committed_floor_manifest_matches_current_floor_and_is_reproducible() {
    let manifest =
        load_floor_manifest(Path::new(FLOOR_MANIFEST_FILE)).expect("pairing-floor.json loads");
    validate_floor_manifest(&manifest, PROTOCOL_FLOOR, PROTOCOL_VERSION)
        .expect("pairing-floor.json is valid for current PROTOCOL_FLOOR / PROTOCOL_VERSION");
    assert_eq!(manifest.current_floor.protocol_floor, PROTOCOL_FLOOR);
    assert!(manifest.current_floor.protocol_version >= PROTOCOL_FLOOR);
    assert!(manifest.current_floor.protocol_version <= PROTOCOL_VERSION);
    assert!(
        manifest
            .current_floor
            .build_command
            .iter()
            .any(|arg| arg == "--locked"),
        "pinned build command must lock dependencies"
    );
    // Formatting is canonical so future rebinds produce minimal diffs.
    let raw = std::fs::read_to_string(FLOOR_MANIFEST_FILE).expect("read manifest");
    assert_eq!(raw.replace("\r\n", "\n"), written_floor_manifest(&manifest));
}

#[test]
fn rebind_floor_retains_preceding_build_and_supports_pending_cutover_pinning() {
    let loaded =
        load_floor_manifest(Path::new(FLOOR_MANIFEST_FILE)).expect("pairing-floor.json loads");
    // If the committed manifest is currently in a pending-cutover ("HEAD") state,
    // verify pinning it first so the outgoing floor has a concrete 40-hex SHA
    // before exercising a subsequent floor cutover rebind.
    let current = if loaded.current_floor.revision == PENDING_CUTOVER_REVISION {
        pin_cutover_revision(
            &loaded,
            "dddddddddddddddddddddddddddddddddddddddd".to_owned(),
            None,
        )
        .expect("pinning committed pending-cutover manifest succeeds")
    } else {
        loaded
    };
    let next_num = current.current_floor.protocol_version + 1;

    // 1. Concrete commit SHA rebind shifts outgoing floor into preceding_floor.
    let next_floor = PinnedFloorBuild {
        protocol_floor: next_num,
        protocol_version: next_num,
        package_version: "0.6.0".to_owned(),
        revision: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        toolchain: current.current_floor.toolchain.clone(),
        cargo_lock_sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            .to_owned(),
        build_command: current.current_floor.build_command.clone(),
        notes: format!("Synthetic cutover floor {next_num}"),
    };

    let rebound = rebind_floor(&current, next_floor.clone()).expect("cutover rebind succeeds");
    assert_eq!(rebound.current_floor, next_floor);
    assert_eq!(rebound.preceding_floor, Some(current.current_floor.clone()));
    validate_floor_manifest(&rebound, next_num, next_num)
        .expect("rebound manifest validates against raised floor");

    // 2. Cutover PR workflow: pending-cutover ("HEAD") is allowed when preceding_floor
    //    is retained, then pinned to the merged 40-hex commit SHA via pin_cutover_revision.
    let mut pending = next_floor.clone();
    pending.revision = PENDING_CUTOVER_REVISION.to_owned();
    let pending_manifest =
        rebind_floor(&current, pending).expect("pending-cutover rebind succeeds during PR");
    validate_floor_manifest(&pending_manifest, next_num, next_num)
        .expect("pending-cutover manifest validates during PR");

    let pinned = pin_cutover_revision(
        &pending_manifest,
        "cccccccccccccccccccccccccccccccccccccccc".to_owned(),
        None,
    )
    .expect("pinning merged cutover SHA succeeds");
    assert_eq!(
        pinned.current_floor.revision,
        "cccccccccccccccccccccccccccccccccccccccc"
    );
    assert_eq!(pinned.preceding_floor, Some(current.current_floor.clone()));

    // "HEAD" is forbidden when no preceding_floor exists.
    let mut stray_head = current.clone();
    stray_head.preceding_floor = None;
    stray_head.current_floor.revision = PENDING_CUTOVER_REVISION.to_owned();
    assert!(
        validate_floor_manifest(&stray_head, PROTOCOL_FLOOR, PROTOCOL_VERSION).is_err(),
        "HEAD must be rejected outside an active cutover retaining preceding_floor"
    );

    // Rebinding to the same or lower floor is rejected.
    let mut bad_floor = next_floor.clone();
    bad_floor.protocol_floor = current.current_floor.protocol_floor;
    bad_floor.protocol_version = current.current_floor.protocol_floor;
    assert!(rebind_floor(&current, bad_floor).is_err());

    // Dropping `--locked` is rejected.
    let mut unlocked = next_floor;
    unlocked.build_command.retain(|arg| arg != "--locked");
    assert!(rebind_floor(&current, unlocked).is_err());
}

// ---------------------------------------------------------------------------
// 2. Omitted optional fields and extra future fields on pairing & session wire
// ---------------------------------------------------------------------------

#[test]
fn pairing_payloads_tolerate_omitted_optional_and_extra_future_fields() {
    // Minimal PairingHealth (omitting `host`, `capabilities`, `posture_ceiling`) + future transport features.
    let health: PairingHealth = serde_json::from_value(json!({
        "protocol_version": PROTOCOL_FLOOR,
        "transport_support": ["h3", "future-carrier"],
        "future_extension": { "nested": true }
    }))
    .expect("minimal PairingHealth with unknown future fields deserializes");
    assert_eq!(health.protocol_version, PROTOCOL_FLOOR);
    assert!(health.host.is_none());
    assert!(health.grant.capabilities.is_none());
    assert!(health.grant.posture_ceiling.is_none());
    assert_eq!(health.transport_support, TransportSupport::empty());

    // Minimal PairingUpdate (omitting `offer`, `discovery_secret`, and grant fields) + future fields & transports.
    let updates: PairingUpdate = serde_json::from_value(json!({
        "direct": {
            "state": "open",
            "addresses": [{ "ip": "192.0.2.10", "tcp": 7777 }],
            "hostnames": [{ "host": "workstation.example.com", "tcp": 7777 }]
        },
        "relays": ["https://relay.example.com"],
        "transport_support": ["h3", "future-carrier"],
        "future_extension": true
    }))
    .expect("minimal PairingUpdate with unknown future fields deserializes");
    assert_eq!(updates.relays, vec!["https://relay.example.com"]);
    assert!(updates.offer.is_none());
    assert!(updates.grant.capabilities.is_none());
    assert!(updates.discovery_secret.is_none());
    assert_eq!(updates.transport_support, TransportSupport::empty());

    // Minimal EnrollmentResponse (Prepare omits discovery_secret; Commit includes valid 43-char base64url secret).
    let prepare_resp: EnrollmentResponse = serde_json::from_value(json!({
        "hostname": "synthetic-server",
        "protocol_version": PROTOCOL_FLOOR,
        "future_extension": "ignored"
    }))
    .expect(
        "EnrollmentResponse tolerates omitted grant/discovery_secret and unknown future fields",
    );
    assert_eq!(prepare_resp.hostname, "synthetic-server");
    assert_eq!(prepare_resp.protocol_version, PROTOCOL_FLOOR);
    assert!(prepare_resp.discovery_secret.is_none());

    let synthetic_secret = DiscoverySecret::from_bytes([0xAA; 32]);
    let commit_resp: EnrollmentResponse = serde_json::from_value(json!({
        "hostname": "synthetic-server",
        "protocol_version": PROTOCOL_FLOOR,
        "discovery_secret": synthetic_secret.to_base64url(),
        "future_extension": "ignored"
    }))
    .expect("Commit EnrollmentResponse parses valid base64url discovery_secret");
    assert_eq!(commit_resp.discovery_secret, Some(synthetic_secret));

    // Minimal EnrollmentRequest (Prepare omits `hostname` and `offer`) + future field.
    let prepare: EnrollmentRequest = serde_json::from_value(json!({
        "protocol_version": PROTOCOL_FLOOR,
        "phase": "prepare",
        "future_nonce": 42
    }))
    .expect("EnrollmentRequest tolerates omitted hostname/offer and unknown fields");
    assert!(prepare.hostname.is_none());
    assert!(prepare.offer.is_none());

    // Minimal CreateSessionRequest omits optional session_id, approval_posture, linked issues/PRs.
    let workspace = synthetic_workspace_path();
    let create: CreateSessionRequest = serde_json::from_value(json!({
        "agent_selection": null,
        "execution_directory": { "path": workspace },
        "prompt": {
            "id": "00000000-0000-4000-8000-000000000001",
            "text": "hello synthetic",
            "skill_invocations": []
        }
    }))
    .expect("CreateSessionRequest tolerates omitted optional fields");
    assert!(create.session_id.is_none());
    assert!(create.approval_posture.is_none());
    assert!(create.linked_issues.is_empty());
    assert!(create.linked_pull_requests.is_empty());
}

// ---------------------------------------------------------------------------
// 3. Unknown kinds, fallbacks, binary invite unknown ways, and refusal copy
// ---------------------------------------------------------------------------

#[test]
fn wire_enums_fall_back_cleanly_on_invented_future_kinds() {
    let direct_offer: DirectListenerOffer = serde_json::from_value(json!({
        "state": "future_listener_state",
        "opaque": true
    }))
    .expect("unknown DirectListenerOffer falls back to Unknown");
    assert_eq!(direct_offer, DirectListenerOffer::Unknown);

    let activity: Activity = serde_json::from_value(json!({
        "kind": "future_quantum_tool",
        "id": "00000000-0000-4000-8000-000000000002",
        "turn_id": "00000000-0000-4000-8000-000000000004",
        "status": "running"
    }))
    .expect("unknown Activity falls back to Unknown placeholder");
    assert!(matches!(
        activity,
        Activity::Unknown { ref kind, .. } if kind == "future_quantum_tool"
    ));

    let change: SessionChange = serde_json::from_value(json!({
        "type": "future_stream_event",
        "payload": { "x": 1 }
    }))
    .expect("unknown SessionChange falls back to Unknown");
    assert!(matches!(change, SessionChange::Unknown));

    let catalog_change: SessionCatalogChange = serde_json::from_value(json!({
        "type": "future_catalog_event",
        "extra": true
    }))
    .expect("unknown SessionCatalogChange falls back to Unknown");
    assert!(matches!(catalog_change, SessionCatalogChange::Unknown));

    let err: SessionError = serde_json::from_value(json!({
        "code": "future_error_code",
        "message": "Synthetic future refusal message"
    }))
    .expect("unknown SessionErrorCode falls back to Other");
    assert_eq!(err.code, SessionErrorCode::Other);
    assert_eq!(err.message, "Synthetic future refusal message");

    let remote_health: RemoteHealth = serde_json::from_value(json!({
        "protocol_version": null,
        "status": "future_remote_status",
        "unreachable": { "reason": "future_unreachable_reason", "extra": 9 }
    }))
    .expect("unknown RemoteStatus and UnreachableReason fall back cleanly");
    assert_eq!(remote_health.status, RemoteStatus::Unavailable);
    assert_eq!(remote_health.unreachable, Some(UnreachableReason::Unknown));

    let outcome: ApprovalOutcome =
        serde_json::from_value(json!("future_outcome")).expect("unknown ApprovalOutcome");
    assert_eq!(outcome, ApprovalOutcome::Unknown);

    let subject: ApprovalSubject = serde_json::from_value(json!({
        "kind": "future_subject",
        "detail": "synthetic"
    }))
    .expect("unknown ApprovalSubject");
    assert!(matches!(subject, ApprovalSubject::Unknown));

    let capability: PeerCapability =
        serde_json::from_value(json!("future:capability")).expect("unknown PeerCapability");
    assert_eq!(capability, PeerCapability::Unknown);

    let ceiling: PostureCeiling =
        serde_json::from_value(json!("future_ceiling")).expect("unknown PostureCeiling");
    assert_eq!(ceiling, PostureCeiling::Unknown);

    // SessionListing passes over entries whose readability this build does not know.
    let listing: SessionListing = serde_json::from_value(json!([
        {
            "readability": "future_readability_variant",
            "id": "00000000-0000-4000-8000-000000000003"
        }
    ]))
    .expect("SessionListing passes over unknown readability items");
    assert!(listing.0.is_empty());

    let item: TranscriptItem = serde_json::from_value(json!({
        "type": "future_transcript_item",
        "opaque": [1, 2, 3]
    }))
    .expect("unknown TranscriptItem falls back to Unknown");
    assert_eq!(item, TranscriptItem::Unknown);
}

#[test]
fn invite_v2_skips_unknown_way_records_and_guides_without_version_or_floor_words() {
    let invite = InviteV2 {
        serving_pin: IdentityPin::from_bytes([0x11; 32]),
        token: InviteToken::from_bytes([0x22; 32]),
        hostname: "synthetic-host".to_owned(),
        ways: vec![Way::Direct(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
            8443,
        ))],
    };

    // Append a well-framed unknown future way record (type 10 = future dual-port IPv4, len 8).
    let mut with_unknown = encode_invite_v2_binary(&invite).expect("encode known invite");
    with_unknown.push(10);
    with_unknown.push(8);
    with_unknown.extend_from_slice(&[192, 0, 2, 10, 0x20, 0xFB, 0x20, 0xFB]);

    let decoded = decode_invite_v2_binary(&with_unknown)
        .expect("known way survives alongside an unknown future way record");
    assert_eq!(decoded, invite);

    // An invite containing ONLY unknown way records must ask to update here without mentioning
    // "version" or "floor".
    let mut unknown_only = Vec::new();
    unknown_only.extend_from_slice(&[0x11; 32]);
    unknown_only.extend_from_slice(&[0x22; 32]);
    unknown_only.push(b"synthetic-host".len() as u8);
    unknown_only.extend_from_slice(b"synthetic-host");
    unknown_only.push(99); // unknown way type
    unknown_only.push(4);
    unknown_only.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
    let err = decode_invite_v2_binary(&unknown_only).expect_err("unknown-only ways are refused");
    assert_eq!(err.kind(), InviteErrorKind::NewerVersion);
    assert_eq!(err.message(), NEWER_INVITE_WAYS_MESSAGE);
    assert_no_version_or_floor_words(err.message());

    // Legacy shaman-v1- invite asks to update the other machine without mentioning version/floor.
    let legacy_err = parse_invite_v2("shaman-v1-AAAA").expect_err("v1 invite is refused");
    assert_eq!(legacy_err.kind(), InviteErrorKind::OlderVersion);
    assert_eq!(legacy_err.message(), OLD_INVITE_MESSAGE);
    assert_no_version_or_floor_words(legacy_err.message());

    // Bidirectional floor refusal messages name the side to update and never say version/floor.
    for behind in [Behind::Peer, Behind::Server] {
        for refusal in [behind.refusal(), behind.pairing_refused()] {
            assert_no_version_or_floor_words(&refusal.message);
            assert!(
                refusal.message.contains("update Shaman"),
                "refusal must name the side to update: {}",
                refusal.message
            );
        }
    }
}

fn assert_no_version_or_floor_words(message: &str) {
    let lower = message.to_ascii_lowercase();
    assert!(
        !lower.contains("version") && !lower.contains("floor"),
        "user-facing update guidance must never mention 'version' or 'floor': {message:?}"
    );
}

// ---------------------------------------------------------------------------
// 4. Release size & relay load baseline comparisons and public-safety scanner
// ---------------------------------------------------------------------------

#[test]
fn size_comparison_tracks_all_four_artifacts_separately_and_enforces_budgets() {
    let base = SizeBaselineSnapshot {
        schema_version: BASELINE_SCHEMA_VERSION,
        phase: "pre-phase-1".to_owned(),
        revision: "33d0338ef66215d7b90d179646e6ec5d3c789571".to_owned(),
        toolchain: "1.99.1".to_owned(),
        target: "aarch64-apple-darwin".to_owned(),
        profile: "dist".to_owned(),
        ios_target: Some("aarch64-apple-ios".to_owned()),
        ios_core_profile: Some("size".to_owned()),
        environment_category: "macOS aarch64".to_owned(),
        recorded_date_utc: "2026-12-15".to_owned(),
        artifacts: ReleaseArtifactSizes {
            shaman_stripped_bytes: Some(40 * MIB),
            shaman_relay_stripped_bytes: Some(10 * MIB),
            ios_rust_archive_bytes: Some(30 * MIB),
            ios_linked_executable_bytes: Some(12 * MIB),
        },
        duplicate_dependencies: DuplicateDependencyAudit {
            duplicate_crate_families: 5,
            families: vec!["syn".to_owned()],
        },
    };

    // Within budget across all 4 artifacts.
    let mut within = base.clone();
    within.phase = "phase-1".to_owned();
    within.revision = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned();
    within.artifacts.shaman_stripped_bytes = Some(42 * MIB);
    within.artifacts.shaman_relay_stripped_bytes = Some(11 * MIB);
    within.artifacts.ios_rust_archive_bytes = Some(33 * MIB);
    within.artifacts.ios_linked_executable_bytes = Some(14 * MIB);
    let ok_report = compare_size_baselines(&base, &within).expect("like-for-like comparison");
    assert!(ok_report.all_within_budget);
    assert!(ok_report.missing_artifacts.is_empty());
    assert_eq!(ok_report.rows.len(), 4);
    let md = render_size_comparison_markdown(&ok_report);
    assert!(md.contains("shaman (stripped)"));
    assert!(md.contains("shaman-relay (stripped)"));
    assert!(md.contains("libshaman_thin_client.a"));
    assert!(md.contains("Shaman.app/Shaman"));

    // Over budget on linked iOS executable (+4 MiB > 3 MiB target).
    let mut over = within.clone();
    over.artifacts.ios_linked_executable_bytes = Some(16 * MIB);
    let over_report = compare_size_baselines(&base, &over).expect("comparison computes");
    assert!(!over_report.all_within_budget);
    assert_eq!(over_report.rows[3].within_budget, Some(false));

    // Missing an artifact present in the baseline fails all_within_budget.
    let mut missing_ios = within.clone();
    missing_ios.artifacts.ios_linked_executable_bytes = None;
    let missing_report = compare_size_baselines(&base, &missing_ios).expect("comparison computes");
    assert!(!missing_report.all_within_budget);
    assert_eq!(
        missing_report.missing_artifacts,
        vec!["Shaman.app/Shaman (linked iOS executable)".to_owned()]
    );
    assert!(render_size_comparison_markdown(&missing_report).contains("MISSING IN CANDIDATE"));

    // Mismatched target, profile, or environment category is refused (like-for-like only).
    let mut wrong_target = within.clone();
    wrong_target.target = "x86_64-unknown-linux-gnu".to_owned();
    assert!(compare_size_baselines(&base, &wrong_target).is_err());

    let mut wrong_profile = within.clone();
    wrong_profile.profile = "release".to_owned();
    assert!(compare_size_baselines(&base, &wrong_profile).is_err());

    let mut wrong_env = within;
    wrong_env.environment_category = "Linux x86_64".to_owned();
    assert!(compare_size_baselines(&base, &wrong_env).is_err());
}

#[test]
fn relay_load_comparison_checks_memory_throughput_missing_data_and_like_for_like() {
    let base = RelayLoadBaselineSnapshot {
        schema_version: BASELINE_SCHEMA_VERSION,
        phase: "pre-phase-1".to_owned(),
        revision: "33d0338ef66215d7b90d179646e6ec5d3c789571".to_owned(),
        toolchain: "1.99.1".to_owned(),
        relay_protocol: "unstable-2".to_owned(),
        environment_category: "macOS aarch64".to_owned(),
        scope: "loopback-rehearsal".to_owned(),
        recorded_date_utc: "2026-12-15".to_owned(),
        configured_max_connections: 8192,
        configured_joins_per_account: 256,
        serving_machines: 4,
        active_joins: 256,
        iterations: 5,
        payload_bytes_per_iteration: 128 * MIB,
        payload_bytes_total: 640 * MIB,
        byte_throughput_mib_per_sec: 100.0,
        byte_throughput_min_mib_per_sec: 96.0,
        byte_throughput_max_mib_per_sec: 104.0,
        join_latency_p50_ms: 4.0,
        join_latency_p95_ms: 8.0,
        join_latency_p99_ms: 10.0,
        join_latency_worst_ms: 12.0,
        rss_before_bytes: Some(20 * MIB),
        rss_active_bytes: Some(84 * MIB),
        rss_delta_bytes: Some((64 * MIB) as i64),
        rss_bytes_per_active_join: Some((256 * 1024) as f64),
        process_peak_rss_bytes: Some(96 * MIB),
        cpu_user_ms: 120.0,
        cpu_system_ms: 40.0,
        open_fds_peak: Some(1200),
        relay_verifications_succeeded: 516,
        relay_verifications_shed: 0,
        endpoint_signatures: 1032,
        join_failures: 0,
    };

    let mut good = base.clone();
    good.byte_throughput_mib_per_sec = 92.0; // -8% (within -10% target)
    good.rss_bytes_per_active_join = Some((300 * 1024) as f64); // +17.2% (within +20% target)
    let report = compare_relay_load_baselines(&base, &good).expect("load comparison succeeds");
    assert!(report.all_within_budget);
    assert!(!report.memory_missing);
    assert!(render_relay_load_comparison_markdown(&report).contains("within budget"));

    let mut regressed = base.clone();
    regressed.byte_throughput_mib_per_sec = 85.0; // -15% regression
    let bad = compare_relay_load_baselines(&base, &regressed).expect("load comparison computes");
    assert!(!bad.all_within_budget);
    assert!(!bad.throughput_within_budget);

    // Missing memory data fails the budget check instead of silently passing.
    let mut missing_mem = good.clone();
    missing_mem.rss_bytes_per_active_join = None;
    let missing_report =
        compare_relay_load_baselines(&base, &missing_mem).expect("comparison computes");
    assert!(!missing_report.all_within_budget);
    assert!(missing_report.memory_missing);
    assert!(render_relay_load_comparison_markdown(&missing_report).contains("MISSING MEMORY DATA"));

    // Cross-protocol comparisons (e.g., Phase 3 `unstable-3` against pre-Phase 1
    // `unstable-2`) succeed and report both protocol labels.
    let mut next_proto = good.clone();
    next_proto.relay_protocol = "unstable-3".to_owned();
    let cross_proto =
        compare_relay_load_baselines(&base, &next_proto).expect("cross-protocol comparison passes");
    assert!(cross_proto.all_within_budget);
    assert_eq!(cross_proto.baseline_relay_protocol, "unstable-2");
    assert_eq!(cross_proto.candidate_relay_protocol, "unstable-3");
    let cross_md = render_relay_load_comparison_markdown(&cross_proto);
    assert!(
        cross_md.contains("`unstable-2` -> `unstable-3`"),
        "expected both protocol labels in markdown:\n{cross_md}"
    );

    // Mismatched environment, active joins, or workload parameters are still refused.
    let mut wrong_env = good.clone();
    wrong_env.environment_category = "Linux x86_64".to_owned();
    assert!(compare_relay_load_baselines(&base, &wrong_env).is_err());

    let mut wrong_joins = good.clone();
    wrong_joins.active_joins = 64;
    assert!(compare_relay_load_baselines(&base, &wrong_joins).is_err());

    let mut wrong_payload = good;
    wrong_payload.payload_bytes_per_iteration = 32 * MIB;
    assert!(compare_relay_load_baselines(&base, &wrong_payload).is_err());
}

#[test]
fn public_safety_scanner_flags_personal_paths_and_secrets_while_allowing_placeholders() {
    let clean = "\
# Synthetic Validation Report
Command: `cargo run --locked --example pairing_floor_harness -- --old-bin <OLD_BIN>`
Home placeholder: `/Users/<user>/shaman`
RFC 5737: `192.0.2.10:8443` and `https://relay.example.com`
Placeholder invite: `shaman-v2-<BASE32>`
Synthetic fixture: `shaman-v2-CEIRCEIRCEIR`
";
    assert!(
        scan_public_safe_text(clean).is_empty(),
        "clean template must pass public-safety scan"
    );

    let leaky = "\
Built from /Users/alice/work/shaman
Authorization: Bearer secret-live-token
shaman-v2-REALTOKENPAYLOAD12345
";
    let findings = scan_public_safe_text(leaky);
    assert_eq!(findings.len(), 3, "findings: {findings:?}");
    assert_eq!(findings[0].category, "personal_path");
    assert_eq!(findings[1].category, "credential");
    assert_eq!(findings[2].category, "invite_token");
}

#[test]
fn committed_validation_docs_baselines_template_and_fixtures_are_public_safe() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let files = [
        "docs/validation/1169-pairing-floor-and-baselines.md",
        "docs/validation/1175-ios-lan-discovery-checklist.md",
        "docs/validation/1177-phase-1-pairing-cutover.md",
        "docs/validation/phase-1-addressing-and-discovery.md",
        "docs/validation/phase-2-direct-http3.md",
        "docs/validation/templates/phase-validation-report.md",
        "docs/validation/fixtures/synthetic-floor-147.json",
        "docs/validation/fixtures/synthetic-floor-151.json",
        "docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json",
        "docs/validation/baselines/pre-phase-1-relay-load-macos-arm64.json",
        "docs/validation/baselines/phase-1-aarch64-apple-darwin.json",
        "docs/validation/baselines/phase-1-relay-load-macos-arm64.json",
        "docs/validation/baselines/phase-2-aarch64-apple-darwin.json",
        "docs/validation/baselines/phase-2-relay-load-macos-arm64.json",
    ];
    for rel in files {
        let full = repo_root.join(rel);
        let content = std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        let findings = scan_public_safe_text(&content);
        assert!(
            findings.is_empty(),
            "{rel} failed public-safety scan: {findings:?}"
        );
    }

    // Verify the committed floor-151 synthetic fixture JSON deserializes cleanly
    // through the live wire types for omitted fields, future fields, and unknown kinds.
    let fixture_raw = std::fs::read_to_string(
        repo_root.join("docs/validation/fixtures/synthetic-floor-151.json"),
    )
    .expect("read synthetic-floor-151.json");
    let fixture: serde_json::Value =
        serde_json::from_str(&fixture_raw).expect("parse synthetic-floor-151.json");
    assert_eq!(fixture["synthetic_fixture"], json!(true));
    assert_eq!(fixture["protocol_floor"], json!(PROTOCOL_FLOOR));

    let health: PairingHealth = serde_json::from_value(
        fixture["omitted_and_future_fields"]["pairing_health_minimal_with_future"].clone(),
    )
    .expect("fixture PairingHealth parses");
    assert_eq!(health.transport_support, TransportSupport::empty());
    let update: PairingUpdate = serde_json::from_value(
        fixture["omitted_and_future_fields"]["pairing_update_minimal_with_future"].clone(),
    )
    .expect("fixture PairingUpdate parses");
    assert_eq!(update.transport_support, TransportSupport::empty());
    let unknown_direct_update: PairingUpdate = serde_json::from_value(
        fixture["omitted_and_future_fields"]["pairing_update_unknown_direct_state"].clone(),
    )
    .expect("fixture PairingUpdate with unknown direct state parses");
    assert_eq!(unknown_direct_update.direct, DirectListenerOffer::Unknown);
    let enrolled: EnrollmentResponse = serde_json::from_value(
        fixture["omitted_and_future_fields"]["enrollment_response_minimal_with_future"].clone(),
    )
    .expect("fixture EnrollmentResponse parses");
    assert!(enrolled.discovery_secret.is_some());
    let unknown_offer: DirectListenerOffer =
        serde_json::from_value(fixture["unknown_kinds"]["direct_listener_offer"].clone())
            .expect("fixture unknown DirectListenerOffer parses");
    assert_eq!(unknown_offer, DirectListenerOffer::Unknown);
    let _: Activity = serde_json::from_value(fixture["unknown_kinds"]["activity"].clone())
        .expect("fixture unknown Activity parses");
    let _: SessionChange =
        serde_json::from_value(fixture["unknown_kinds"]["session_change"].clone())
            .expect("fixture unknown SessionChange parses");
    let _: SessionCatalogChange =
        serde_json::from_value(fixture["unknown_kinds"]["session_catalog_change"].clone())
            .expect("fixture unknown SessionCatalogChange parses");
    let _: SessionError = serde_json::from_value(fixture["unknown_kinds"]["session_error"].clone())
        .expect("fixture unknown SessionError parses");
    let _: RemoteHealth = serde_json::from_value(fixture["unknown_kinds"]["remote_health"].clone())
        .expect("fixture unknown RemoteHealth parses");
    let listing: SessionListing =
        serde_json::from_value(fixture["unknown_kinds"]["session_listing"].clone())
            .expect("fixture unknown SessionListing parses");
    assert!(listing.0.is_empty());
    let item: TranscriptItem =
        serde_json::from_value(fixture["unknown_kinds"]["transcript_item"].clone())
            .expect("fixture unknown TranscriptItem parses");
    assert_eq!(item, TranscriptItem::Unknown);

    // Verify committed pre-Phase 1 baseline JSON files deserialize and self-compare cleanly.
    let size_base: SizeBaselineSnapshot = serde_json::from_str(
        &std::fs::read_to_string(
            repo_root.join("docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json"),
        )
        .expect("read size baseline"),
    )
    .expect("parse size baseline");
    let size_self = compare_size_baselines(&size_base, &size_base).expect("size self-compare");
    assert!(size_self.all_within_budget);
    assert!(
        size_self
            .rows
            .iter()
            .all(|r| r.baseline_bytes.is_some() && r.delta_bytes == Some(0))
    );

    let load_base: RelayLoadBaselineSnapshot = serde_json::from_str(
        &std::fs::read_to_string(
            repo_root.join("docs/validation/baselines/pre-phase-1-relay-load-macos-arm64.json"),
        )
        .expect("read relay load baseline"),
    )
    .expect("parse relay load baseline");
    let load_self =
        compare_relay_load_baselines(&load_base, &load_base).expect("load self-compare");
    assert!(load_self.all_within_budget);
    assert_eq!(load_base.join_failures, 0);
}

#[test]
fn floor_151_tcp_only_reader_accepts_phase_2_dual_port_invites_health_updates_and_lan_txt() {
    use shaman_pairing::{
        DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectPorts, HostnameProvenance,
        IpProvenance, StagedDirectWay, StagedWay, TransportFeature,
        invite_v2::{
            StagedInviteV2, decode_staged_invite_v2_binary, encode_staged_invite_v2_binary,
        },
        lan_discovery::{format_discovery_txt_records, parse_discovery_txt_quic_port},
    };
    use std::num::NonZeroU16;

    // 1. Current Phase 2 server emits dual-port v2 invites with BOTH equal
    //    (tcp == udp) and unequal (tcp != udp) ports. Floor-151 TCP-only
    //    readers MUST parse the TCP ways cleanly and ignore/skip UDP fields.
    let equal_ports = DirectPorts::from_dual(7443, 7443).expect("equal dual ports");
    let unequal_ports = DirectPorts::from_dual(7443, 8443).expect("unequal dual ports");
    let phase2_invite = StagedInviteV2 {
        serving_pin: IdentityPin::from_bytes([0x33; 32]),
        token: InviteToken::from_bytes([0x44; 32]),
        hostname: "synthetic-phase2".to_owned(),
        ways: vec![
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
                ports: equal_ports,
                provenance: IpProvenance::Automatic,
            })),
            StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                host: DirectHostname::parse("studio.example").expect("valid hostname"),
                ports: unequal_ports,
                provenance: HostnameProvenance::Persistent,
                follows_listener: false,
            })),
        ],
    };
    let wire_bytes = encode_staged_invite_v2_binary(&phase2_invite).expect("encode Phase 2 invite");
    let decoded = decode_staged_invite_v2_binary(&wire_bytes).expect("decode Phase 2 invite");
    assert_eq!(decoded.ways.len(), 2);
    // Floor-151 TCP-only projection retains every TCP endpoint cleanly.
    let tcp_only_ways: Vec<Way> = decoded
        .ways
        .iter()
        .map(|way| match way {
            StagedWay::Direct(StagedDirectWay::Ip(ep)) => {
                Way::Direct(SocketAddr::new(ep.ip, ep.ports.tcp.get()))
            }
            StagedWay::Direct(StagedDirectWay::Hostname(ep)) => Way::Hostname {
                host: ep.host.display().to_owned(),
                port: ep.ports.tcp.get(),
            },
            StagedWay::Relay(r) => Way::Relay(r.clone()),
            StagedWay::Wsl { port } => Way::Wsl { port: *port },
        })
        .collect();
    assert_eq!(tcp_only_ways.len(), 2);

    // 2. PairingHealth with `direct_h3` stays within floor-151 compatibility
    //    and carries ZERO ports, discovery secrets, or candidates, and NEVER
    //    advertises unavailable relay features.
    let health = PairingHealth {
        protocol_version: PROTOCOL_VERSION,
        host: None,
        grant: Default::default(),
        transport_support: TransportSupport::from_features([TransportFeature::DirectH3]),
    };
    let health_json = serde_json::to_value(&health).expect("serialize Phase 2 health");
    let obj = health_json.as_object().expect("health JSON object");
    assert!(!obj.contains_key("port"));
    assert!(!obj.contains_key("udp"));
    assert!(!obj.contains_key("discovery_secret"));
    assert!(!obj.contains_key("candidates"));
    assert_eq!(health_json["transport_support"], json!(["direct_h3"]));

    // Unknown or unavailable relay transport features are ignored on read.
    let future_health: PairingHealth = serde_json::from_value(json!({
        "protocol_version": PROTOCOL_FLOOR,
        "transport_support": ["direct_h3", "relay_udp_future", "relay_datagrams_future"]
    }))
    .expect("floor reader parses health with unknown transport features");
    assert_eq!(
        future_health.transport_support,
        TransportSupport::from_features([TransportFeature::DirectH3])
    );

    // 3. PairingUpdate with equal and unequal UDP ports + `direct_h3` parses
    //    cleanly under floor-151 rules and skips unknown relay features.
    let update_json = json!({
        "direct": {
            "state": "open",
            "addresses": [{ "ip": "192.0.2.10", "tcp": 7443, "udp": 7443 }],
            "hostnames": [{ "host": "studio.example", "tcp": 7443, "udp": 8443 }]
        },
        "relays": ["https://relay.example.com"],
        "transport_support": ["direct_h3", "unavailable_relay_feature"]
    });
    let update: PairingUpdate =
        serde_json::from_value(update_json).expect("Phase 2 PairingUpdate parses");
    assert_eq!(
        update.transport_support,
        TransportSupport::from_features([TransportFeature::DirectH3])
    );

    // 4. LAN TXT record with `q=<port>` (including equal TCP/UDP port) parses
    //    cleanly; floor-151 TCP-only readers ignore unknown `q=` keys cleanly.
    let txt = format_discovery_txt_records(NonZeroU16::new(7443));
    let txt_refs: Vec<(&str, Option<&[u8]>)> = txt
        .iter()
        .map(|(k, v)| (k.as_str(), Some(v.as_bytes())))
        .collect();
    assert_eq!(
        parse_discovery_txt_quic_port(txt_refs),
        NonZeroU16::new(7443)
    );
}

#[test]
fn direct_probes_require_both_a_new_enough_pairing_and_explicit_support() {
    use shaman_pairing::probes::{ProbeAnswer, ProbeOffer, VERSION, supported};
    let health: PairingHealth = serde_json::from_value(json!({
        "protocol_version": PROTOCOL_FLOOR, "transport_support": ["direct_probes", "future"]
    }))
    .unwrap();
    assert!(!supported(
        health.protocol_version,
        &health.transport_support
    ));
    assert!(supported(VERSION, &health.transport_support));
    let mut update: PairingUpdate = serde_json::from_value(json!({
        "direct":{"state":"closed"}, "relays":[]
    }))
    .unwrap();
    assert!(!supported(PROTOCOL_VERSION, &update.transport_support));
    update.transport_support = health.transport_support;
    let wire = serde_json::to_value(&update).unwrap();
    assert_eq!(wire["transport_support"], json!(["direct_probes"]));
    for key in ["attempt", "ipv4", "ipv6", "secret", "ready", "lifetime_ms"] {
        assert!(wire.get(key).is_none());
    }
    // Neither a defaulted control nor an unknown extension signals readiness.
    let request: ProbeOffer = serde_json::from_value(json!({"future":true})).unwrap();
    let answer: ProbeAnswer = serde_json::from_value(json!({"future":true})).unwrap();
    assert!(!request.ready && !answer.offer.ready);
}

#[test]
fn network_read_capability_is_additive_across_both_upgrade_orders() {
    // 1. Newer server (155) -> newer client: `network:read` round-trips cleanly
    //    over EnrollmentResponse, PairingHealth, PairingUpdate, and SessionError.
    let health: PairingHealth = serde_json::from_value(json!({
        "protocol_version": PROTOCOL_VERSION,
        "capabilities": ["sessions:read", "network:read"],
        "posture_ceiling": "routine"
    }))
    .expect("PairingHealth with network:read parses");
    let grant = health
        .grant
        .grant_spoken_at(health.protocol_version)
        .unwrap();
    assert!(grant.allows(PeerCapability::NetworkRead));
    assert!(grant.reads_network());

    let refusal: SessionError = serde_json::from_value(json!({
        "code": "peer_capability_required",
        "message": PeerCapability::NetworkRead.refusal(),
        "required_capability": "network:read"
    }))
    .expect("SessionError with network:read parses");
    assert_eq!(
        refusal.required_capability,
        Some(PeerCapability::NetworkRead)
    );

    // 2. Older server (floor..154) -> newer client: omitting `network:read`
    //    never synthesizes it; missing support stays private.
    let old_health: PairingHealth = serde_json::from_value(json!({
        "protocol_version": PROTOCOL_FLOOR,
        "capabilities": [
            "sessions:read",
            "sessions:operate",
            "filesystem:read",
            "usage:read",
            "forge:read",
            "forge:write",
            "agents:remote"
        ],
        "posture_ceiling": "unrestricted"
    }))
    .expect("pre-network:read PairingHealth parses");
    let old_grant = old_health
        .grant
        .grant_spoken_at(old_health.protocol_version)
        .unwrap();
    assert!(!old_grant.allows(PeerCapability::NetworkRead));
    assert!(!old_grant.reads_network());

    // 3. Future unknown capability alongside `network:read` is dropped cleanly
    //    by `StatedGrant::grant()` without breaking ordinary access.
    let future_enroll: EnrollmentResponse = serde_json::from_value(json!({
        "hostname": "studio",
        "protocol_version": PROTOCOL_VERSION,
        "capabilities": ["sessions:read", "network:read", "future:cap"],
        "posture_ceiling": "ask"
    }))
    .expect("EnrollmentResponse with unknown capability parses");
    let future_grant = future_enroll.grant.grant().unwrap();
    assert_eq!(
        future_grant.capabilities(),
        &[PeerCapability::SessionsRead, PeerCapability::NetworkRead]
    );
}

#[test]
fn network_sharing_wire_is_additive_across_floor_and_tolerates_future_fields() {
    use shaman_pairing::{
        NetworkSharingSyncRequest, NetworkSharingSyncResponse, PairingNetworkSharing,
    };
    use shaman_protocol::{NETWORK_SHARING_SINCE, NetworkSharingState};

    const {
        assert!(PROTOCOL_VERSION >= NETWORK_SHARING_SINCE);
        assert!(PROTOCOL_FLOOR < NETWORK_SHARING_SINCE);
    }

    // 1. Pre-156 PairingUpdate omits `network_sharing` and deserializes to None (private).
    let legacy_update: PairingUpdate = serde_json::from_value(json!({
        "direct": { "state": "closed" },
        "relays": []
    }))
    .expect("pre-sharing PairingUpdate deserializes cleanly");
    assert!(legacy_update.network_sharing.is_none());

    // 2. Current PairingUpdate with `network_sharing` + extra future fields deserializes cleanly.
    let current_update: PairingUpdate = serde_json::from_value(json!({
        "direct": { "state": "closed" },
        "relays": [],
        "network_sharing": {
            "serving_share": true,
            "serving_seq": 3,
            "ack_peer_seq": 2,
            "peer_choice_known": true,
            "future_field": "ignored"
        }
    }))
    .expect("PairingUpdate with network_sharing and future field deserializes");
    assert_eq!(
        current_update.network_sharing,
        Some(PairingNetworkSharing {
            serving_share: true,
            serving_seq: 3,
            ack_peer_seq: 2,
            peer_choice_known: true,
        })
    );

    // 3. NetworkSharingSyncRequest and NetworkSharingSyncResponse tolerate omitted optional
    //    fields and unknown future fields.
    let req: NetworkSharingSyncRequest = serde_json::from_value(json!({
        "peer_share": false,
        "peer_seq": 4,
        "future_flag": true
    }))
    .expect("NetworkSharingSyncRequest tolerates omitted ack_serving_seq and future fields");
    assert_eq!(
        req,
        NetworkSharingSyncRequest {
            peer_share: false,
            peer_seq: 4,
            ack_serving_seq: 0,
        }
    );

    let resp: NetworkSharingSyncResponse = serde_json::from_value(json!({
        "serving_share": true,
        "serving_seq": 5,
        "ack_peer_seq": 4,
        "future_note": "ok"
    }))
    .expect("NetworkSharingSyncResponse tolerates future fields");
    assert_eq!(
        resp,
        NetworkSharingSyncResponse {
            serving_share: true,
            serving_seq: 5,
            ack_peer_seq: 4,
        }
    );

    // 4. Default persisted NetworkSharingState omits itself on serialization and stays private.
    let default_state = NetworkSharingState::default();
    assert!(default_state.is_default());
    assert!(!default_state.is_confirmed_shared(false));
}

#[test]
fn network_topology_routes_are_additive_tolerant_and_preserve_floor() {
    use shaman_protocol::{
        DisclosedConnectivity, DisclosedDirection, NETWORK_TOPOLOGY_SINCE, NetworkTopologyEvent,
        NetworkTopologySnapshot, PROTOCOL_FLOOR, PROTOCOL_VERSION,
    };

    // Protocol version advanced additively while PROTOCOL_FLOOR stayed unchanged at 151.
    const {
        assert!(PROTOCOL_VERSION >= NETWORK_TOPOLOGY_SINCE);
        assert!(PROTOCOL_FLOOR == 151);
    }

    // Mixed releases in both directions remain mutually compatible across the
    // unchanged floor: a v157 server accepts a v156 peer, and a v156 peer
    // accepts a v157 server.
    let current = shaman_pairing::PairingProtocol::CURRENT;
    let previous = shaman_pairing::PairingProtocol {
        version: NETWORK_TOPOLOGY_SINCE - 1,
        floor: PROTOCOL_FLOOR,
    };
    assert!(current.speaks_with(previous.version));
    assert!(previous.speaks_with(current.version));
    assert!(current.judge_peer(&previous.stated()).is_ok());
    assert!(previous.judge_peer(&current.stated()).is_ok());

    // Unknown direction and connectivity kinds fall back tolerantly.
    let event: NetworkTopologyEvent = serde_json::from_value(json!({
        "seq": 7,
        "future_event_field": "ignored",
        "snapshot": {
            "reporter_fingerprint": "aa".repeat(32),
            "future_snapshot_field": 42,
            "relationships": [
                {
                    "direction": "future_direction_kind",
                    "peer_fingerprint": "bb".repeat(32),
                    "peer_name": "NAS",
                    "connectivity": "future_connectivity_kind",
                    "extra_rel_field": true
                }
            ]
        }
    }))
    .expect("NetworkTopologyEvent tolerates unknown kinds and future fields");
    assert_eq!(event.seq, 7);
    assert_eq!(event.snapshot.relationships.len(), 1);
    assert_eq!(
        event.snapshot.relationships[0].direction,
        DisclosedDirection::Unknown
    );
    assert_eq!(
        event.snapshot.relationships[0].connectivity,
        DisclosedConnectivity::Unknown
    );

    // Minimal snapshot with optional fields omitted decodes cleanly.
    let minimal: NetworkTopologySnapshot = serde_json::from_value(json!({
        "reporter_fingerprint": "cc".repeat(32)
    }))
    .expect("minimal NetworkTopologySnapshot decodes");
    assert!(minimal.reporter_name.is_none());
    assert!(minimal.relationships.is_empty());

    // v158 additive live connections, heartbeats, and withdrawals remain
    // mutually compatible with v157 across the unchanged floor.
    let v157 = shaman_pairing::PairingProtocol {
        version: shaman_protocol::NETWORK_TOPOLOGY_LIVE_CONNECTIONS_SINCE - 1,
        floor: PROTOCOL_FLOOR,
    };
    assert!(current.speaks_with(v157.version));
    assert!(v157.speaks_with(current.version));
    assert!(current.judge_peer(&v157.stated()).is_ok());
    assert!(v157.judge_peer(&current.stated()).is_ok());

    let live_event: NetworkTopologyEvent = serde_json::from_value(json!({
        "seq": 8,
        "delayed": true,
        "snapshot": {
            "reporter_fingerprint": "aa".repeat(32),
            "relationships": [
                {
                    "direction": "incoming",
                    "peer_fingerprint": "dd".repeat(32),
                    "peer_name": "iPhone",
                    "connectivity": "connected",
                    "connections": [
                        {
                            "connection_id": "conn-1",
                            "state": "future_state",
                            "primary": {
                                "path_id": "p-1",
                                "kind": "future_path_kind",
                                "reporter_leg_carrier": "future_carrier",
                                "peer_leg_carrier": "udp"
                            },
                            "backups": [
                                {
                                    "path_id": "b-1",
                                    "kind": "relay_quic",
                                    "state": "future_backup_state"
                                }
                            ],
                            "backup_evidence": "future_evidence"
                        }
                    ]
                }
            ]
        }
    }))
    .expect("v158 live connection payload tolerates unknown kinds");
    assert!(live_event.delayed);
    let conn = &live_event.snapshot.relationships[0].connections[0];
    assert_eq!(
        conn.state,
        shaman_protocol::DisclosedConnectionState::Unknown
    );
    assert_eq!(
        conn.primary.as_ref().unwrap().kind,
        shaman_protocol::DisclosedPathKind::Unknown
    );
    assert_eq!(
        conn.primary.as_ref().unwrap().reporter_leg_carrier,
        Some(shaman_protocol::DisclosedRelayLegCarrier::Unknown)
    );
    assert_eq!(
        conn.backups[0].state,
        shaman_protocol::DisclosedBackupState::Unknown
    );
    assert_eq!(
        conn.backup_evidence,
        shaman_protocol::DisclosedBackupEvidence::Incomplete
    );

    let hb: shaman_protocol::NetworkTopologyHeartbeat = serde_json::from_value(json!({
        "seq": 8,
        "delayed": true,
        "extra": 1
    }))
    .expect("heartbeat decodes tolerantly");
    assert_eq!(hb.seq, 8);
    assert!(hb.delayed);

    let wd: shaman_protocol::NetworkTopologyWithdrawn = serde_json::from_value(json!({
        "reason": "future_reason",
        "extra": true
    }))
    .expect("withdrawn decodes tolerantly");
    assert_eq!(
        wd.reason,
        shaman_protocol::NetworkTopologyWithdrawalReason::Unknown
    );

    // v159 additive latency and permitted recent changes remain mutually
    // compatible with v158 across the unchanged floor (151).
    let v158 = shaman_pairing::PairingProtocol {
        version: shaman_protocol::NETWORK_TOPOLOGY_LATENCY_AND_HISTORY_SINCE - 1,
        floor: PROTOCOL_FLOOR,
    };
    assert!(current.speaks_with(v158.version));
    assert!(v158.speaks_with(current.version));
    assert!(current.judge_peer(&v158.stated()).is_ok());
    assert!(v158.judge_peer(&current.stated()).is_ok());

    // v158 payload without `latency`, `recent_changes`, or `history_truncated`
    // decodes cleanly on v159 with None / empty / false defaults.
    assert!(conn.primary.as_ref().unwrap().latency.is_none());
    assert!(conn.backups[0].latency.is_none());
    assert!(
        live_event.snapshot.relationships[0]
            .recent_changes
            .is_empty()
    );
    assert!(!live_event.snapshot.relationships[0].history_truncated);

    // v159 payload with unknown future latency state, transition, and reason
    // falls back tolerantly.
    let v159_event: NetworkTopologyEvent = serde_json::from_value(json!({
        "seq": 9,
        "snapshot": {
            "reporter_fingerprint": "aa".repeat(32),
            "relationships": [
                {
                    "direction": "outgoing",
                    "peer_fingerprint": "ee".repeat(32),
                    "peer_name": "NAS",
                    "connectivity": "connected",
                    "connections": [
                        {
                            "connection_id": "c1",
                            "state": "active",
                            "primary": {
                                "path_id": "p1",
                                "kind": "direct_quic",
                                "latency": {
                                    "state": "future_latency_state",
                                    "smoothed_ms": 15,
                                    "sample_age_ms": 2000,
                                    "future_extra": true
                                }
                            },
                            "backups": [
                                {
                                    "path_id": "p2",
                                    "kind": "relay_quic",
                                    "state": "ready",
                                    "latency": {
                                        "state": "measured",
                                        "smoothed_ms": 42,
                                        "sample_age_ms": 5000
                                    }
                                }
                            ]
                        }
                    ],
                    "recent_changes": [
                        {
                            "event_id": "abc123",
                            "connection_id": "c1",
                            "transition": "future_transition",
                            "reason": "future_reason",
                            "elapsed_ms": 120000,
                            "future_field": "ignored"
                        }
                    ],
                    "history_truncated": true
                }
            ]
        }
    }))
    .expect("v159 latency and history payload tolerates unknown kinds");
    let rel159 = &v159_event.snapshot.relationships[0];
    assert!(rel159.history_truncated);
    assert_eq!(
        rel159.connections[0]
            .primary
            .as_ref()
            .unwrap()
            .latency
            .unwrap()
            .state,
        shaman_protocol::DisclosedLatencyState::Unknown
    );
    assert_eq!(
        rel159.connections[0].backups[0].latency.unwrap().state,
        shaman_protocol::DisclosedLatencyState::Measured
    );
    assert_eq!(
        rel159.recent_changes[0].transition,
        shaman_protocol::DisclosedTransitionKind::Unknown
    );
    assert_eq!(
        rel159.recent_changes[0].reason,
        shaman_protocol::DisclosedDiagnosticReason::Unknown
    );
    assert_eq!(rel159.recent_changes[0].repeat_count, 1);

    // v160 additive optional `correlation_id` on DisclosedConnection remains
    // mutually compatible with v159 across the unchanged floor (151; #1297).
    let v159 = shaman_pairing::PairingProtocol {
        version: shaman_protocol::NETWORK_TOPOLOGY_CORRELATION_SINCE - 1,
        floor: PROTOCOL_FLOOR,
    };
    assert!(current.speaks_with(v159.version));
    assert!(v159.speaks_with(current.version));
    assert!(current.judge_peer(&v159.stated()).is_ok());
    assert!(v159.judge_peer(&current.stated()).is_ok());

    // v159 payload omitting `correlation_id` decodes cleanly as `None` (no
    // invented correlation ID).
    assert_eq!(rel159.connections[0].correlation_id, None);
    assert_eq!(conn.correlation_id, None);

    // v160 payload carrying `correlation_id` round-trips cleanly.
    let v160_conn: shaman_protocol::DisclosedConnection = serde_json::from_value(json!({
        "connection_id": "c1",
        "correlation_id": "0123456789abcdef0123456789abcdef",
        "state": "active",
        "future_field": "ignored"
    }))
    .expect("v160 DisclosedConnection with correlation_id decodes");
    assert_eq!(
        v160_conn.correlation_id.as_deref(),
        Some("0123456789abcdef0123456789abcdef")
    );
}

#[test]
fn network_topology_v161_connection_details_are_additive_and_tolerant() {
    assert_eq!(PROTOCOL_FLOOR, 151);
    const { assert!(PROTOCOL_VERSION >= shaman_protocol::NETWORK_TOPOLOGY_DETAILS_SINCE) };
    assert_eq!(shaman_protocol::NETWORK_TOPOLOGY_DETAILS_SINCE, 161);

    let wire = shaman_pairing_wire::pairing_wire();
    let api_routes = wire["api"].as_object().expect("api routes");
    assert!(
        api_routes.contains_key("POST /v1/network/topology/connection-details"),
        "v161 connection details route must be registered in pairing wire schema"
    );

    // An older v160 DisclosedConnection without `detail_ref` and v160 heartbeat
    // without `detail_refs` still decode cleanly.
    let v160_conn: shaman_protocol::DisclosedConnection = serde_json::from_value(json!({
        "connection_id": "c1",
        "correlation_id": "0123456789abcdef0123456789abcdef",
        "state": "active"
    }))
    .expect("v160 DisclosedConnection without detail_ref decodes");
    assert_eq!(v160_conn.detail_ref, None);

    let v160_hb: shaman_protocol::NetworkTopologyHeartbeat = serde_json::from_value(json!({
        "seq": 3,
        "delayed": false
    }))
    .expect("v160 NetworkTopologyHeartbeat without detail_refs decodes");
    assert!(v160_hb.detail_refs.is_empty());

    // A future DisclosedConnectionDetail with unknown enum kinds and extra fields
    // decodes tolerantly without losing known data.
    let detail: shaman_protocol::DisclosedConnectionDetail = serde_json::from_value(json!({
        "reporter_fingerprint": "aa".repeat(32),
        "direction": "outgoing",
        "peer_fingerprint": "bb".repeat(32),
        "peer_name": "NAS",
        "connection_id": "c1",
        "state": "active",
        "primary": {
            "path_id": "primary",
            "kind": "relay_quic",
            "reporter_leg_carrier": "udp",
            "peer_leg_carrier": "future_leg",
            "latency_state": "future_latency",
            "extra_path": 1
        },
        "addresses": [
            {
                "kind": "future_addr_kind",
                "value": "192.0.2.10:4433",
                "source": "future_source"
            }
        ],
        "interfaces": [
            {
                "interface_name": "en0",
                "kind": "future_iface"
            }
        ],
        "observations": [
            {
                "kind": "future_obs",
                "attribution": "Reported by Studio",
                "value": "Observed"
            }
        ],
        "future_top_level": true
    }))
    .expect("v160 DisclosedConnectionDetail tolerates unknown kinds");
    assert_eq!(
        detail.primary.as_ref().unwrap().latency_state,
        shaman_protocol::DisclosedLatencyState::Unknown
    );
    assert_eq!(
        detail.addresses[0].kind,
        shaman_protocol::DisclosedAddressKind::Unknown
    );
    assert_eq!(
        detail.addresses[0].source,
        shaman_protocol::DisclosedAddressSource::Unknown
    );
    assert_eq!(
        detail.interfaces[0].kind,
        shaman_protocol::DisclosedInterfaceKind::Unknown
    );
    assert_eq!(
        detail.observations[0].kind,
        shaman_protocol::DisclosedObservationKind::Unknown
    );
}

#[test]
fn v162_enrollment_sharing_review_fields_are_additive_with_floor() {
    use shaman_pairing::{EnrollmentPhase, EnrollmentRequest, EnrollmentResponse};

    // A floor-era (v151) EnrollmentRequest without any v162 fields deserializes cleanly.
    let floor_req: EnrollmentRequest = serde_json::from_value(serde_json::json!({
        "protocol_version": 151,
        "phase": "prepare"
    }))
    .expect("floor EnrollmentRequest deserializes on v162");
    assert_eq!(floor_req.phase, EnrollmentPhase::Prepare);
    assert!(!floor_req.network_sharing_reviewed);
    assert!(!floor_req.retained_identity);
    assert_eq!(floor_req.network_sharing, None);
    assert_eq!(floor_req.network_sharing_seq, None);
    assert_eq!(floor_req.acked_serving_share, None);
    assert_eq!(floor_req.offer_network_read, None);
    assert_eq!(floor_req.offer_network_sharing, None);

    // A floor-era (v151) EnrollmentResponse without serving_share or network_sharing
    // deserializes cleanly on v162 with both omitted (stays private).
    let floor_resp: EnrollmentResponse = serde_json::from_value(serde_json::json!({
        "hostname": "legacy-studio",
        "protocol_version": 151
    }))
    .expect("floor EnrollmentResponse deserializes on v162");
    assert_eq!(floor_resp.serving_share, None);
    assert!(!floor_resp.server_retained_identity);
    assert_eq!(floor_resp.network_sharing, None);

    // A v162 Prepare response carries serving_share and omits discovery_secret and network_sharing.
    let v162_prepare = EnrollmentResponse::prepare_with_sharing(
        "studio".to_owned(),
        shaman_protocol::PROTOCOL_VERSION,
        shaman_protocol::PeerGrantPreset::Operate.grant().into(),
        Some(true),
        false,
    );
    let encoded = serde_json::to_value(&v162_prepare).expect("serialize v162 Prepare");
    assert_eq!(encoded["serving_share"], serde_json::json!(true));
    assert!(encoded.get("discovery_secret").is_none());
    assert!(encoded.get("network_sharing").is_none());
}
