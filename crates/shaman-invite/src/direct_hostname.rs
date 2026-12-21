//! Shared hostname and manual direct-endpoint model, parser, canonical keying,
//! and staged offer/display projection (ADR-0119, #506).
//!
//! Staged behind internal interfaces for the Phase 1 invite (`#1172`), live
//! update (`#507`), UI/CLI/settings controls (`#1176`), and coordinated
//! cutover (`#1177`) integrations. Active pairing wire types and floor `147`
//! remain unchanged until cutover.
//!
//! Core invariants:
//! - Accepts single-label names, ordinary DNS names, `.local` names, absolute
//!   names (trailing `.`), and internationalized domain names via UTS #46 IDNA.
//! - Preserves exact display spelling (case and Unicode) for previews, `/serve`,
//!   CLI output, thin-client display, and stored remotes, while keying and
//!   comparing by lowercased canonical ASCII form (preserving trailing `.` for
//!   absolute DNS lookup semantics) plus effective ports.
//! - Validates label syntax and DNS lengths (1–63 bytes per label, <= 253 ASCII
//!   bytes excluding optional trailing root dot) AFTER IDNA conversion.
//! - Rejects URLs, credentials, paths, queries, fragments, control/bidi spoofing
//!   characters, invalid ports (`0` or `> 65535` or leading zeros), IP literals
//!   in name fields, and disguised IPs (decimal integers, hex, octal, shorthand
//!   dotted IPv4, fullwidth digits, numeric TLDs).
//! - Separates listener-following bare names (`HOST`) from explicitly forwarded
//!   endpoints (`HOST:PORT` or manual IP:PORT). An explicit external TCP port is
//!   TCP-only unless an external UDP port is also given; a manual endpoint never
//!   infers UDP forwarding.
//! - Distinguishes persistent (`Persistent` / `Automatic`) from invite-only
//!   (`InviteOnly` / `Manual`) provenance: rejects duplicates within the same
//!   provenance, preserves manual provenance independently on overlap, and
//!   deduplicates by canonical key when building a dial plan.
//! - Emits zero direct ways while the Serving listener is closed (including
//!   manual IPs and explicit `HOST:PORT` extras), while still allowing
//!   relay-only or WSL-only offers.
//! - Never turns a suggested machine display name into a dialable way.

use shaman_identity::Fingerprint;

pub use shaman_protocol::direct_hostname::{
    DirectEndpointKey, DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectPorts,
    EndpointParseError, HostnameKey, HostnamePortMode, HostnameProvenance, HostnameSpec,
    IpEndpointKey, IpProvenance, MAX_DIRECT_HOSTNAMES, MAX_DNS_LABEL_BYTES,
    MAX_DNS_NAME_ASCII_BYTES, MAX_HOSTNAME_INPUT_BYTES, MAX_RELAYS, MAX_WSL_WAYS, ManualEndpoint,
    ManualIpEndpoint, StagedDirectWay, StagedOffer, StagedOfferError, StagedOfferInput, StagedWay,
    StagedWayDisplay, deduplicate_for_dialling,
};

use crate::invite_v2::shown_invite_hostname;

/// Staged preview of an Invite keeping the suggested machine name strictly
/// display-only and separate from dialable ways (ADR-0119, #506).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedInvitePreview {
    /// Sanitised display-only suggested machine name. Never used as a dial
    /// target or resolved via DNS.
    pub suggested_name: String,
    /// Full 32-byte serving identity pin.
    pub server_pin: Fingerprint,
    /// Offered ways in display form, preserving hostname spelling.
    pub ways: Vec<StagedWayDisplay>,
    /// Underlying staged ways that may be dialled (never includes
    /// `suggested_name`).
    dial_ways: Vec<StagedWay>,
}

impl StagedInvitePreview {
    /// Builds a staged preview from an untrusted `raw_suggested_name`, the
    /// serving pin, and an explicit [`StagedOffer`].
    ///
    /// Even if `raw_suggested_name` happens to be a valid DNS name (for example
    /// `workstation.example`), it is kept strictly in `suggested_name` and is
    /// never added to `dial_ways`.
    pub fn from_offer(
        raw_suggested_name: &str,
        server_pin: Fingerprint,
        offer: &StagedOffer,
    ) -> Self {
        Self::from_ways(raw_suggested_name, server_pin, &offer.ways)
    }

    /// Builds a staged preview directly from sanitized staged ways while
    /// keeping `raw_suggested_name` display-only and never adding it to
    /// `dial_ways`.
    pub fn from_ways(
        raw_suggested_name: &str,
        server_pin: Fingerprint,
        ways: &[StagedWay],
    ) -> Self {
        Self {
            suggested_name: shown_invite_hostname(raw_suggested_name, &server_pin),
            server_pin,
            ways: ways.iter().map(StagedWayDisplay::from_way).collect(),
            dial_ways: deduplicate_for_dialling(ways),
        }
    }

    /// Dialable ways carried by this preview (never derived from
    /// `suggested_name`).
    pub fn dial_ways(&self) -> &[StagedWay] {
        &self.dial_ways
    }
}

#[cfg(test)]
mod tests {
    use std::{net::SocketAddr, num::NonZeroU16};

    use super::*;
    use shaman_protocol::{DirectAddressPolicy, DirectAddressRejection, MAX_DIRECT_ADDRESSES};

    #[test]
    fn parses_single_label_idna_local_and_absolute_names_preserving_spelling() {
        let cases = [
            // (input, expected_display, expected_ascii, is_single, is_local, is_abs)
            (
                "workstation",
                "workstation",
                "workstation",
                true,
                false,
                false,
            ),
            ("Mac-Mini", "Mac-Mini", "mac-mini", true, false, false),
            ("42box", "42box", "42box", true, false, false),
            ("0xhost", "0xhost", "0xhost", true, false, false),
            (
                "workstation.",
                "workstation.",
                "workstation.",
                true,
                false,
                true,
            ),
            (
                "Workstation.Local",
                "Workstation.Local",
                "workstation.local",
                false,
                true,
                false,
            ),
            (
                "workstation.local.",
                "workstation.local.",
                "workstation.local.",
                false,
                true,
                true,
            ),
            (
                "Box.Example.COM",
                "Box.Example.COM",
                "box.example.com",
                false,
                false,
                false,
            ),
            (
                "Box.Example.COM.",
                "Box.Example.COM.",
                "box.example.com.",
                false,
                false,
                true,
            ),
            (
                "Büro.Example",
                "Büro.Example",
                "xn--bro-hoa.example",
                false,
                false,
                false,
            ),
            (
                "Büro.Example.",
                "Büro.Example.",
                "xn--bro-hoa.example.",
                false,
                false,
                true,
            ),
            (
                "日本語.example",
                "日本語.example",
                "xn--wgv71a119e.example",
                false,
                false,
                false,
            ),
            (
                "127.0.0.1.example",
                "127.0.0.1.example",
                "127.0.0.1.example",
                false,
                false,
                false,
            ),
        ];

        for (input, display, ascii, single, local, abs) in cases {
            let parsed = DirectHostname::parse(input)
                .unwrap_or_else(|err| panic!("expected {input:?} to parse: {err}"));
            assert_eq!(parsed.display(), display, "display for {input:?}");
            assert_eq!(parsed.canonical_ascii(), ascii, "ascii for {input:?}");
            assert_eq!(parsed.lookup_name(), ascii, "lookup_name for {input:?}");
            assert_eq!(parsed.is_single_label(), single, "single for {input:?}");
            assert_eq!(parsed.is_local(), local, "local for {input:?}");
            assert_eq!(parsed.is_absolute(), abs, "absolute for {input:?}");

            // JSON round-trip preserves exact spelling and restores canonical ASCII.
            let json = serde_json::to_string(&parsed).unwrap();
            let round_tripped: DirectHostname = serde_json::from_str(&json).unwrap();
            assert_eq!(round_tripped, parsed, "serde round-trip for {input:?}");
        }
    }

    #[test]
    fn rejects_urls_credentials_paths_invalid_labels_lengths_ports_and_disguised_ips() {
        let invalid_hostnames = [
            // Empty / whitespace / control / bidi
            ("", EndpointParseError::Empty),
            ("   ", EndpointParseError::Empty),
            (
                "host name.example",
                EndpointParseError::WhitespaceNotAllowed,
            ),
            ("host\t.example", EndpointParseError::WhitespaceNotAllowed),
            (
                "host\u{202e}.example",
                EndpointParseError::ControlOrBidiCharacter,
            ),
            (
                "host\u{200b}.example",
                EndpointParseError::ControlOrBidiCharacter,
            ),
            (
                "host\u{0000}.example",
                EndpointParseError::ControlOrBidiCharacter,
            ),
            // URLs, credentials, paths, queries, fragments
            ("https://box.example", EndpointParseError::UrlNotAllowed),
            ("http://box.example", EndpointParseError::UrlNotAllowed),
            ("shaman://box.example", EndpointParseError::UrlNotAllowed),
            (
                "user@box.example",
                EndpointParseError::CredentialsNotAllowed,
            ),
            (
                "user:pass@box.example",
                EndpointParseError::CredentialsNotAllowed,
            ),
            ("box.example/path", EndpointParseError::PathNotAllowed),
            ("box.example?a=1", EndpointParseError::PathNotAllowed),
            ("box.example#frag", EndpointParseError::PathNotAllowed),
            ("box.example\\path", EndpointParseError::PathNotAllowed),
            // Syntax / invalid labels
            (".", EndpointParseError::InvalidHostname),
            ("..", EndpointParseError::InvalidHostname),
            (".box.example", EndpointParseError::InvalidHostname),
            ("box..example", EndpointParseError::InvalidHostname),
            ("box.example..", EndpointParseError::InvalidHostname),
            ("-box.example", EndpointParseError::InvalidHostname),
            ("box-.example", EndpointParseError::InvalidHostname),
            ("bad_label.example", EndpointParseError::InvalidHostname),
            ("xn---.example", EndpointParseError::InvalidHostname),
            ("box%20.example", EndpointParseError::InvalidHostname),
            // IP literals & disguised IPs (ASCII + fullwidth + trailing dot)
            ("192.168.1.20", EndpointParseError::IpLiteralNotAllowed),
            ("192.168.1.20.", EndpointParseError::IpLiteralNotAllowed),
            ("127.0.0.1", EndpointParseError::IpLiteralNotAllowed),
            ("::1", EndpointParseError::IpLiteralNotAllowed),
            ("[::1]", EndpointParseError::IpLiteralNotAllowed),
            ("2001:db8::1", EndpointParseError::IpLiteralNotAllowed),
            ("[2001:db8::1]", EndpointParseError::IpLiteralNotAllowed),
            ("fe80::1%en0", EndpointParseError::IpLiteralNotAllowed),
            ("2130706433", EndpointParseError::IpLiteralNotAllowed),
            ("2130706433.", EndpointParseError::IpLiteralNotAllowed),
            ("0", EndpointParseError::IpLiteralNotAllowed),
            ("0x7f000001", EndpointParseError::IpLiteralNotAllowed),
            ("0X7F000001", EndpointParseError::IpLiteralNotAllowed),
            ("0x7f000001.", EndpointParseError::IpLiteralNotAllowed),
            ("0x7f.0.0.1", EndpointParseError::IpLiteralNotAllowed),
            ("0x7f.0x0.0x0.0x1", EndpointParseError::IpLiteralNotAllowed),
            ("0177.0.0.1", EndpointParseError::IpLiteralNotAllowed),
            ("017700000001", EndpointParseError::IpLiteralNotAllowed),
            ("127.1", EndpointParseError::IpLiteralNotAllowed),
            ("127.0.1", EndpointParseError::IpLiteralNotAllowed),
            ("127.1.", EndpointParseError::IpLiteralNotAllowed),
            ("host.123", EndpointParseError::IpLiteralNotAllowed),
            (
                "１２７．０．０．１",
                EndpointParseError::IpLiteralNotAllowed,
            ),
            (
                "０ｘ７ｆ０００００１",
                EndpointParseError::IpLiteralNotAllowed,
            ),
        ];

        for (input, expected) in invalid_hostnames {
            assert_eq!(
                DirectHostname::parse(input),
                Err(expected.clone()),
                "DirectHostname::parse({input:?}) should fail with {expected:?}"
            );
        }

        // Exact DNS label and total length limits AFTER IDNA conversion:
        let label_63 = "a".repeat(63);
        let label_64 = "a".repeat(64);
        assert!(DirectHostname::parse(&label_63).is_ok());
        assert_eq!(
            DirectHostname::parse(&label_64),
            Err(EndpointParseError::LabelTooLong)
        );

        // 253 ASCII bytes without trailing dot (63 + 1 + 63 + 1 + 63 + 1 + 61 = 253) succeeds,
        // and with trailing root dot (254 bytes) also succeeds; 254 without dot fails with TooLong.
        let max_253 = format!(
            "{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61)
        );
        assert_eq!(max_253.len(), 253);
        assert!(DirectHostname::parse(&max_253).is_ok());
        assert!(DirectHostname::parse(&format!("{max_253}.")).is_ok());
        let over_254 = format!(
            "{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(62)
        );
        assert_eq!(over_254.len(), 254);
        assert_eq!(
            DirectHostname::parse(&over_254),
            Err(EndpointParseError::TooLong)
        );

        // An IDNA label that fits in UTF-8 characters (< 63 chars) but expands
        // past 63 ASCII bytes after punycode conversion must be rejected with
        // LabelTooLong.
        let long_idn = format!("{}.example", "ü".repeat(60));
        assert_eq!(
            DirectHostname::parse(&long_idn),
            Err(EndpointParseError::LabelTooLong)
        );

        // HostnameSpec port validation:
        for bad_spec in [
            "box.example:",
            "box.example:0",
            "box.example:07777",
            "box.example:+7777",
            "box.example:-1",
            "box.example:65536",
            "box.example:99999",
            "box.example:abc",
            "box.example:7777:8888",
            "192.168.1.20:7777",
            "[2001:db8::1]:7777",
            "2130706433:7777",
            "0x7f000001:7777",
            "https://box.example:7777",
        ] {
            assert!(
                HostnameSpec::parse(bad_spec).is_err(),
                "HostnameSpec::parse({bad_spec:?}) must fail"
            );
        }
    }

    #[test]
    fn canonical_key_matches_case_and_idna_while_preserving_absolute_and_ports() {
        let p7777 = DirectPorts::from_tcp(7777).unwrap();
        let p8443 = DirectPorts::from_tcp(8443).unwrap();
        let dual_7777 = DirectPorts::from_dual(7777, 7777).unwrap();

        let unicode = DirectHostname::parse("Büro.Example").unwrap();
        let upper = DirectHostname::parse("BÜRO.EXAMPLE").unwrap();
        let punycode = DirectHostname::parse("xn--bro-hoa.example").unwrap();
        let absolute = DirectHostname::parse("Büro.Example.").unwrap();

        assert_eq!(
            HostnameKey::new(&unicode, p7777),
            HostnameKey::new(&upper, p7777)
        );
        assert_eq!(
            HostnameKey::new(&unicode, p7777),
            HostnameKey::new(&punycode, p7777)
        );
        // Preserves preserved spelling separately on each DirectHostname.
        assert_eq!(unicode.display(), "Büro.Example");
        assert_eq!(punycode.display(), "xn--bro-hoa.example");

        // Absolute vs relative keep distinct lookup semantics & keys.
        assert_ne!(
            HostnameKey::new(&unicode, p7777),
            HostnameKey::new(&absolute, p7777)
        );
        assert_eq!(absolute.lookup_name(), "xn--bro-hoa.example.");
        assert_eq!(absolute.proxy_match_host(), "xn--bro-hoa.example");

        // Effective TCP and UDP ports are part of the canonical key.
        assert_ne!(
            HostnameKey::new(&unicode, p7777),
            HostnameKey::new(&unicode, p8443)
        );
        assert_ne!(
            HostnameKey::new(&unicode, p7777),
            HostnameKey::new(&unicode, dual_7777)
        );
    }

    #[test]
    fn listener_following_rebinds_while_explicit_forwarding_stays_tcp_only_unless_udp_given() {
        let bare = HostnameSpec::parse("home.example").unwrap();
        assert_eq!(bare.port_mode, HostnamePortMode::FollowListener);

        // Closed listener yields no effective port for a bare name.
        assert_eq!(bare.resolve_effective(None), None);

        // Listener opens on TCP 7777 (Phase 1 TCP-only), then rebinds to 9001,
        // then in Phase 2 opens TCP 9001 + UDP 9002: bare name follows each.
        let tcp_7777 = DirectPorts::from_tcp(7777).unwrap();
        let tcp_9001 = DirectPorts::from_tcp(9001).unwrap();
        let dual_9001 = DirectPorts::from_dual(9001, 9002).unwrap();
        assert_eq!(bare.resolve_effective(Some(tcp_7777)), Some(tcp_7777));
        assert_eq!(bare.resolve_effective(Some(tcp_9001)), Some(tcp_9001));
        assert_eq!(bare.resolve_effective(Some(dual_9001)), Some(dual_9001));

        // Explicit external TCP port NEVER follows listener rebinds and NEVER
        // infers UDP forwarding even when the listener has UDP open.
        let forwarded = HostnameSpec::parse("edge.example:443").unwrap();
        assert_eq!(
            forwarded.resolve_effective(Some(dual_9001)),
            Some(DirectPorts::from_tcp(443).unwrap())
        );
        assert!(
            !forwarded
                .resolve_effective(Some(dual_9001))
                .unwrap()
                .has_udp()
        );

        // Only explicit UDP supplies UDP on a forwarded hostname.
        let forwarded_dual = forwarded
            .with_explicit_udp(NonZeroU16::new(8443).unwrap())
            .unwrap();
        assert_eq!(
            forwarded_dual.resolve_effective(Some(dual_9001)),
            Some(DirectPorts::from_dual(443, 8443).unwrap())
        );

        // Manual IP endpoint never infers UDP forwarding unless explicit.
        let manual_ip =
            ManualIpEndpoint::parse("198.51.100.10:443", DirectAddressPolicy::STANDARD).unwrap();
        assert_eq!(manual_ip.ports, DirectPorts::from_tcp(443).unwrap());
        assert!(!manual_ip.ports.has_udp());
        let manual_ip_dual = manual_ip.with_explicit_udp(NonZeroU16::new(443).unwrap());
        assert_eq!(
            manual_ip_dual.ports,
            DirectPorts::from_dual(443, 443).unwrap()
        );
    }

    #[test]
    fn manual_endpoint_parses_eligible_ips_and_hostnames_while_rejecting_disguised_ips() {
        let policy = DirectAddressPolicy::STANDARD;
        assert!(matches!(
            ManualEndpoint::parse("198.51.100.10:443", policy),
            Ok(ManualEndpoint::Ip(ep)) if ep.tcp_socket_addr() == "198.51.100.10:443".parse().unwrap()
        ));
        assert!(matches!(
            ManualEndpoint::parse("[::ffff:198.51.100.10]:443", policy),
            Ok(ManualEndpoint::Ip(ep)) if ep.tcp_socket_addr() == "198.51.100.10:443".parse().unwrap()
        ));
        assert!(matches!(
            ManualEndpoint::parse("[2001:db8::1]:8443", policy),
            Ok(ManualEndpoint::Ip(ep)) if ep.tcp_socket_addr() == "[2001:db8::1]:8443".parse().unwrap()
        ));
        assert!(matches!(
            ManualEndpoint::parse("Büro.Example:7777", policy),
            Ok(ManualEndpoint::Hostname(spec)) if spec.host.display() == "Büro.Example"
        ));

        // Bare IP without port requires an explicit port.
        assert_eq!(
            ManualEndpoint::parse("198.51.100.10", policy),
            Err(EndpointParseError::MissingPortForIp)
        );
        assert_eq!(
            ManualEndpoint::parse("[2001:db8::1]", policy),
            Err(EndpointParseError::MissingPortForIp)
        );

        // Ineligible IPs (link-local, loopback, scoped) fail with IneligibleAddress.
        assert_eq!(
            ManualEndpoint::parse("169.254.1.2:7777", policy),
            Err(EndpointParseError::IneligibleAddress(
                DirectAddressRejection::LinkLocal
            ))
        );
        assert_eq!(
            ManualEndpoint::parse("[fe80::1%en0]:7777", policy),
            Err(EndpointParseError::IneligibleAddress(
                DirectAddressRejection::InterfaceScope
            ))
        );
        assert_eq!(
            ManualEndpoint::parse("127.0.0.1:7777", policy),
            Err(EndpointParseError::IneligibleAddress(
                DirectAddressRejection::Loopback
            ))
        );

        // Disguised IPs must NEVER parse as either IP or Hostname.
        for disguised in [
            "2130706433:7777",
            "0x7f000001:7777",
            "0177.0.0.1:7777",
            "127.1:7777",
            "１２７．０．０．１:7777",
        ] {
            assert!(
                ManualEndpoint::parse(disguised, policy).is_err(),
                "{disguised:?} must be rejected"
            );
        }
    }

    #[test]
    fn staged_offer_preserves_overlap_across_origins_dials_once_and_never_uses_suggested_name() {
        let listener_ports = DirectPorts::from_tcp(7777).unwrap();
        let offer = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(listener_ports),
            automatic_ips: vec!["192.168.1.20:7777".parse().unwrap()],
            persistent_hostnames: vec![HostnameSpec::parse("Büro.Example").unwrap()],
            omit_automatic_direct: false,
            invite_only_hostnames: vec![HostnameSpec::parse("xn--bro-hoa.example:7777").unwrap()],
            manual_ips: vec![
                ManualIpEndpoint::parse("192.168.1.20:7777", DirectAddressPolicy::STANDARD)
                    .unwrap(),
            ],
            relays: vec!["https://relay.example".to_owned()],
            wsl_port: Some(4096),
            policy: DirectAddressPolicy::STANDARD,
        })
        .unwrap();

        // Both automatic/persistent and manual/invite-only origins are preserved
        // independently in the staged offer.
        assert_eq!(offer.ways.len(), 6);

        // Dial plan puts WSL first, deduplicates the overlapping IP and
        // overlapping IDNA/punycode hostname to one dial target each, and keeps
        // the Relay.
        let dial_plan = offer.dial_plan();
        assert_eq!(dial_plan.len(), 4);
        assert!(matches!(dial_plan[0], StagedWay::Wsl { port: 4096 }));
        assert!(matches!(
            dial_plan[1],
            StagedWay::Direct(StagedDirectWay::Ip(_))
        ));
        assert!(matches!(
            dial_plan[2],
            StagedWay::Direct(StagedDirectWay::Hostname(ref ep)) if ep.host.display() == "Büro.Example"
        ));
        assert!(matches!(dial_plan[3], StagedWay::Relay(_)));

        // Suggested display name (even when it looks like a resolvable FQDN) is
        // strictly display-only and NEVER becomes a dialable way.
        let pin = Fingerprint::from_bytes([0x42; 32]);
        let preview = StagedInvitePreview::from_offer("resolvable.example", pin, &offer);
        assert_eq!(preview.suggested_name, "resolvable.example");
        assert!(
            !preview.dial_ways().iter().any(|way| {
                matches!(
                    way,
                    StagedWay::Direct(StagedDirectWay::Hostname(ep))
                        if ep.host.canonical_ascii() == "resolvable.example"
                )
            }),
            "suggested display name must never enter dial_ways"
        );
    }

    #[test]
    fn staged_offer_enforces_origin_duplicates_bounds_no_addresses_and_closed_listener() {
        let listener_ports = DirectPorts::from_tcp(7777).unwrap();

        // Duplicate within the same provenance (case/IDNA canonical match) is rejected.
        let dup = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(listener_ports),
            persistent_hostnames: vec![
                HostnameSpec::parse("Büro.Example").unwrap(),
                HostnameSpec::parse("xn--bro-hoa.example:7777").unwrap(),
            ],
            ..Default::default()
        });
        assert!(matches!(
            dup,
            Err(StagedOfferError::DuplicateWithinProvenance { .. })
        ));

        // > 16 hostnames is rejected locally without truncation.
        let too_many_hosts: Vec<HostnameSpec> = (0..=MAX_DIRECT_HOSTNAMES)
            .map(|i| HostnameSpec::parse(&format!("host-{i}.example")).unwrap())
            .collect();
        let overflow = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(listener_ports),
            persistent_hostnames: too_many_hosts,
            ..Default::default()
        });
        assert_eq!(
            overflow,
            Err(StagedOfferError::TooManyHostnames {
                count: MAX_DIRECT_HOSTNAMES + 1,
                limit: MAX_DIRECT_HOSTNAMES,
            })
        );

        // --no-addresses omits automatic IPs and persistent hostnames while
        // keeping explicit invite-only extras and relays (when listener is open).
        let omitted = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(listener_ports),
            automatic_ips: vec!["192.168.1.20:7777".parse().unwrap()],
            persistent_hostnames: vec![HostnameSpec::parse("persistent.example").unwrap()],
            omit_automatic_direct: true,
            invite_only_hostnames: vec![HostnameSpec::parse("invite-only.example").unwrap()],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(omitted.ways.len(), 1);
        assert!(matches!(
            &omitted.ways[0],
            StagedWay::Direct(StagedDirectWay::Hostname(ep))
                if ep.host.display() == "invite-only.example"
                    && ep.provenance == HostnameProvenance::InviteOnly
                    && ep.ports == listener_ports
                    && ep.follows_listener
        ));

        // Closed listener (`listener_ports: None`) advertises ZERO direct ways:
        // bare hostnames, explicit `HOST:PORT` hostnames, AND manual IPs are
        // all refused with ListenerClosedForManualDirectWays (and the message
        // never tells the user to add an explicit port).
        for closed_input in [
            StagedOfferInput {
                listener_ports: None,
                invite_only_hostnames: vec![HostnameSpec::parse("bare.example").unwrap()],
                ..Default::default()
            },
            StagedOfferInput {
                listener_ports: None,
                invite_only_hostnames: vec![HostnameSpec::parse("edge.example:443").unwrap()],
                ..Default::default()
            },
            StagedOfferInput {
                listener_ports: None,
                manual_ips: vec![
                    ManualIpEndpoint::parse("198.51.100.10:443", DirectAddressPolicy::STANDARD)
                        .unwrap(),
                ],
                ..Default::default()
            },
            StagedOfferInput {
                listener_ports: None,
                invite_only_hostnames: vec![HostnameSpec::parse("edge.example:443").unwrap()],
                relays: vec!["https://relay.example".to_owned()],
                ..Default::default()
            },
        ] {
            let err = StagedOffer::build(&closed_input).unwrap_err();
            assert_eq!(err, StagedOfferError::ListenerClosedForManualDirectWays);
            assert!(
                !err.to_string().contains("explicit port"),
                "closed-listener error must not suggest specifying an explicit port: {err}"
            );
        }

        // Closed listener with configured automatic/persistent ways withheld
        // still permits relay-only and WSL-only offers with zero direct ways.
        let closed_relay_only = StagedOffer::build(&StagedOfferInput {
            listener_ports: None,
            automatic_ips: vec!["192.168.1.20:7777".parse().unwrap()],
            persistent_hostnames: vec![HostnameSpec::parse("edge.example:443").unwrap()],
            relays: vec!["https://relay.example".to_owned()],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            closed_relay_only.ways,
            vec![StagedWay::Relay("https://relay.example".to_owned())]
        );

        let closed_wsl_only = StagedOffer::build(&StagedOfferInput {
            listener_ports: None,
            wsl_port: Some(4096),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(closed_wsl_only.ways, vec![StagedWay::Wsl { port: 4096 }]);

        // Unicode ideographic full stop (U+3002) normalizes to `.` under UTS #46
        // while preserving original display spelling and absolute semantics.
        let ideographic_abs = DirectHostname::parse("büro。example。").unwrap();
        assert_eq!(ideographic_abs.display(), "büro。example。");
        assert_eq!(ideographic_abs.canonical_ascii(), "xn--bro-hoa.example.");
        assert!(ideographic_abs.is_absolute());

        // Punycode-encoded fullwidth digits (`１２７` -> `xn--wsh6a5b`) must be
        // rejected under UTS #46 STD3 verification.
        assert!(DirectHostname::parse("xn--wsh6a5b").is_err());

        // > 64 IPs is rejected locally without truncation, and empty offer fails
        // with NoUsableWay.
        let too_many_ips: Vec<SocketAddr> = (1..=65u16)
            .map(|i| {
                format!("198.51.100.{}:{}", (i % 200) + 1, 7000 + i)
                    .parse()
                    .unwrap()
            })
            .collect();
        assert_eq!(
            StagedOffer::build(&StagedOfferInput {
                listener_ports: Some(listener_ports),
                automatic_ips: too_many_ips,
                ..Default::default()
            }),
            Err(StagedOfferError::TooManyDirectAddresses {
                count: MAX_DIRECT_ADDRESSES + 1,
                limit: MAX_DIRECT_ADDRESSES,
            })
        );
        assert_eq!(
            StagedOffer::build(&StagedOfferInput::default()),
            Err(StagedOfferError::NoUsableWay)
        );

        // Exactly MAX_RELAYS (16) relays succeeds; 17 relays fails explicitly
        // without truncating.
        let exact_relays: Vec<String> = (1..=MAX_RELAYS)
            .map(|i| format!("https://relay-{i}.example"))
            .collect();
        let ok_relays = StagedOffer::build(&StagedOfferInput {
            relays: exact_relays.clone(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(ok_relays.ways.len(), MAX_RELAYS);

        let mut too_many_relays = exact_relays;
        too_many_relays.push("https://relay-17.example".to_owned());
        assert_eq!(
            StagedOffer::build(&StagedOfferInput {
                relays: too_many_relays,
                ..Default::default()
            }),
            Err(StagedOfferError::TooManyRelays {
                count: MAX_RELAYS + 1,
                limit: MAX_RELAYS,
            })
        );
    }
}
