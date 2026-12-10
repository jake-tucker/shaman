use shaman_protocol::{ForgeErrorKind, IssueErrorKind, SessionTimestamp};

use super::*;

const NOW: SessionTimestamp = SessionTimestamp(1_000_000);

fn local(host: Option<&str>) -> GuidanceContext<'_> {
    GuidanceContext::local(host, NOW)
}

fn studio(host: Option<&str>) -> GuidanceContext<'_> {
    GuidanceContext::remote("studio", host, NOW)
}

fn limited(after_ms: Option<u64>, secondary: bool) -> ForgeErrorKind {
    ForgeErrorKind::RateLimited {
        retry_at: after_ms.map(|after| SessionTimestamp(NOW.0 + after)),
        secondary,
    }
}

#[test]
fn a_host_not_signed_in_here_offers_integrations_settings_or_gh_auth_login() {
    let guidance = ForgeErrorKind::NotConfigured.guidance(&local(Some("github.com")));
    assert_eq!(guidance.message, "GitHub isn't signed in on this machine");
    assert_eq!(
        guidance.action,
        Some(GuidanceAction::OpenIntegrationsSettings)
    );
    assert_eq!(
        guidance.action.unwrap().label(),
        "Open Integrations settings"
    );
    assert_eq!(
        guidance.action.unwrap().command(),
        SemanticCommandId::SettingsIntegrationsOpen
    );
    assert_eq!(
        guidance.alternative.as_deref(),
        Some("or run gh auth login")
    );
    assert_eq!(guidance.presentation, GuidancePresentation::Blocking);
    assert_eq!(guidance.role, StatusRole::Warning);

    // Another host is named, and gh is told which.
    let guidance = ForgeErrorKind::NotConfigured.guidance(&local(Some("ghe.example.com")));
    assert_eq!(
        guidance.message,
        "GitHub at ghe.example.com isn't signed in on this machine"
    );
    assert_eq!(
        guidance.alternative.as_deref(),
        Some("or run gh auth login --hostname ghe.example.com")
    );
}

#[test]
fn a_refused_sign_in_here_says_so_and_offers_the_same_fixes() {
    let guidance = ForgeErrorKind::Unauthenticated.guidance(&local(None));
    assert_eq!(
        guidance.message,
        "GitHub refused the sign-in on this machine — it may have expired or been revoked"
    );
    assert_eq!(
        guidance.action,
        Some(GuidanceAction::OpenIntegrationsSettings)
    );
    assert_eq!(
        guidance.alternative.as_deref(),
        Some("or run gh auth login")
    );
}

#[test]
fn a_remote_not_signed_in_is_named_and_fixed_there_never_here() {
    let guidance = ForgeErrorKind::NotConfigured.guidance(&studio(Some("github.com")));
    assert_eq!(
        guidance.message,
        "GitHub isn't signed in on studio — sign in with gh or add a token in studio's settings"
    );
    assert_eq!(
        guidance.action, None,
        "a remote's settings are not this one's"
    );
    assert_eq!(guidance.alternative, None);

    // A sign-in GitHub refused there is fixed the same way, and said so.
    let guidance = ForgeErrorKind::Unauthenticated.guidance(&studio(None));
    assert_eq!(
        guidance.message,
        "GitHub isn't signed in on studio — sign in with gh or add a token in studio's settings"
    );
    assert_eq!(guidance.action, None);
}

#[test]
fn a_read_only_issue_is_badged_and_explained_without_offering_a_change() {
    let guarded = MutationGuard::ReadOnly;
    assert_eq!(
        guarded.badge(),
        Some("Read-only · outside local workspaces")
    );
    let guidance = guarded.guidance(&local(None));
    assert_eq!(
        guidance.message,
        "This issue is outside your local workspaces, so it can be read here but not changed"
    );
    assert_eq!(guidance.presentation, GuidancePresentation::Badge);
    assert_eq!(guidance.role, StatusRole::Info);
    assert_eq!(guidance.action, None);
}

#[test]
fn a_refused_change_is_said_inline_where_it_was_made() {
    for (guard, here, there) in [
        (
            MutationGuard::SilentWriteRejected,
            "GitHub didn't make the change — the account signed in on this machine may not change this",
            "GitHub at ghe.example.com didn't make the change — the account signed in on studio may not change this",
        ),
        (
            MutationGuard::ReopenRequired,
            "Reopen the issue before changing this",
            "Reopen the issue before changing this",
        ),
        (
            MutationGuard::UnsupportedRichTextEdit,
            "This has formatting that can't be edited here without losing it — edit it on GitHub instead",
            "This has formatting that can't be edited here without losing it — edit it on GitHub at ghe.example.com instead",
        ),
        (
            MutationGuard::AmbiguousTransition,
            "More than one status matches — choose which one to move it to",
            "More than one status matches — choose which one to move it to",
        ),
        (
            MutationGuard::InvalidInput,
            "GitHub can't take this as it is — check what's filled in and try again",
            "GitHub at ghe.example.com can't take this as it is — check what's filled in and try again",
        ),
        (
            MutationGuard::AudienceNotAllowed,
            "Comments on this issue can't be written for that audience — choose another",
            "Comments on this issue can't be written for that audience — choose another",
        ),
    ] {
        let guidance = guard.guidance(&local(Some("github.com")));
        assert_eq!(guidance.message, here, "{guard:?}");
        assert_eq!(
            guidance.presentation,
            GuidancePresentation::Inline,
            "{guard:?}"
        );
        assert_eq!(guidance.action, None, "{guard:?}");
        assert_eq!(guard.badge(), None, "{guard:?}");
        assert_eq!(
            guard.guidance(&studio(Some("ghe.example.com"))).message,
            there,
            "{guard:?}"
        );
    }
}

#[test]
fn a_disabled_host_is_named_with_where_to_turn_it_on() {
    let guidance = ForgeErrorKind::HostDisabled.guidance(&local(Some("ghe.example.com")));
    assert_eq!(
        guidance.message,
        "ghe.example.com is turned off on this machine"
    );
    assert_eq!(
        guidance.action,
        Some(GuidanceAction::OpenIntegrationsSettings)
    );
    assert_eq!(guidance.alternative, None);

    let guidance = ForgeErrorKind::HostDisabled.guidance(&studio(Some("github.com")));
    assert_eq!(
        guidance.message,
        "github.com is turned off on studio — turn it on in studio's settings"
    );
    assert_eq!(guidance.action, None);
}

#[test]
fn a_rate_limit_is_a_strip_counting_down_to_when_it_resumes() {
    let guidance = limited(Some(4 * 60_000), false).guidance(&local(None));
    assert_eq!(
        guidance.message,
        "GitHub rate limit reached — resuming in 4m"
    );
    assert_eq!(guidance.presentation, GuidancePresentation::Strip);
    assert_eq!(guidance.role, StatusRole::Warning);
    assert_eq!(guidance.resumes_at, Some(SessionTimestamp(NOW.0 + 240_000)));
    assert_eq!(guidance.action, None);
    assert_eq!(guidance.cached_cue, None, "nothing was read to show");

    let guidance = limited(Some(90_000), true).guidance(&local(None));
    assert_eq!(
        guidance.message,
        "GitHub secondary rate limit — try again in 2m"
    );

    // The countdown counts down as it is read again.
    let later = GuidanceContext::local(None, SessionTimestamp(NOW.0 + 200_000));
    assert_eq!(
        limited(Some(4 * 60_000), false).guidance(&later).message,
        "GitHub rate limit reached — resuming in 40s"
    );
    let past = GuidanceContext::local(None, SessionTimestamp(NOW.0 + 300_000));
    assert_eq!(
        limited(Some(4 * 60_000), false).guidance(&past).message,
        "GitHub rate limit reached — resuming now"
    );
    assert_eq!(
        limited(None, false).guidance(&local(None)).message,
        "GitHub rate limit reached — resuming shortly"
    );
}

#[test]
fn a_rate_limit_over_what_was_read_says_cached_data_is_shown() {
    let guidance = limited(Some(60_000), false).guidance(&local(None).with_cached(true));
    assert_eq!(guidance.cached_cue, Some("Showing cached data"));
    assert_eq!(guidance.presentation, GuidancePresentation::Strip);

    let guidance = limited(Some(60_000), true).guidance(&studio(None).with_cached(true));
    assert_eq!(
        guidance.message,
        "GitHub secondary rate limit on studio — try again in 1m"
    );
    assert_eq!(guidance.cached_cue, Some("Showing cached data"));
}

#[test]
fn every_other_kind_is_a_plain_sentence_naming_where_it_happened() {
    for (kind, here, there) in [
        (
            ForgeErrorKind::Forbidden,
            "GitHub won't let the account signed in on this machine do that",
            "GitHub won't let the account signed in on studio do that",
        ),
        (
            ForgeErrorKind::NotFound,
            "GitHub has nothing there, or doesn't show it to the account signed in on this \
             machine",
            "GitHub has nothing there, or doesn't show it to the account signed in on studio",
        ),
        (
            ForgeErrorKind::UnsupportedHostFeature,
            "GitHub doesn't offer this — an older GitHub Enterprise Server may not",
            "GitHub doesn't offer this — an older GitHub Enterprise Server may not",
        ),
        (
            ForgeErrorKind::UpstreamUnavailable,
            "GitHub isn't answering — try again shortly",
            "GitHub isn't answering — try again shortly",
        ),
        (
            ForgeErrorKind::Unknown,
            "GitHub couldn't do that, for a reason this app doesn't recognise — update Shaman \
             on this machine",
            "GitHub couldn't do that, for a reason this app doesn't recognise — update Shaman \
             on this machine",
        ),
    ] {
        let guidance = kind.guidance(&local(None));
        assert_eq!(guidance.message, here, "{kind:?}");
        assert_eq!(guidance.action, None, "{kind:?}");
        assert_eq!(guidance.role, StatusRole::Error, "{kind:?}");
        assert_eq!(kind.guidance(&studio(None)).message, there, "{kind:?}");
    }
}

#[test]
fn an_unanswering_host_over_what_was_read_steps_aside_for_it() {
    let guidance = ForgeErrorKind::UpstreamUnavailable.guidance(&local(None).with_cached(true));
    assert_eq!(guidance.presentation, GuidancePresentation::Strip);
    assert_eq!(guidance.cached_cue, Some("Showing cached data"));
    let guidance = ForgeErrorKind::UpstreamUnavailable.guidance(&local(None));
    assert_eq!(guidance.presentation, GuidancePresentation::Blocking);
    assert_eq!(guidance.cached_cue, None);
}

/// What an issue tracker's Forge said is worded as the Forge's own error is,
/// and what only a tracker refuses as the guard it is.
#[test]
fn an_issues_error_is_worded_as_its_forges_or_as_the_guard_it_is() {
    let retry_at = Some(SessionTimestamp(NOW.0 + 60_000));
    let forges = [
        (IssueErrorKind::NotConfigured, ForgeErrorKind::NotConfigured),
        (IssueErrorKind::HostDisabled, ForgeErrorKind::HostDisabled),
        (
            IssueErrorKind::Unauthenticated,
            ForgeErrorKind::Unauthenticated,
        ),
        (IssueErrorKind::Forbidden, ForgeErrorKind::Forbidden),
        (
            IssueErrorKind::RateLimited {
                retry_at,
                secondary: true,
            },
            ForgeErrorKind::RateLimited {
                retry_at,
                secondary: true,
            },
        ),
        (IssueErrorKind::NotFound, ForgeErrorKind::NotFound),
        (
            IssueErrorKind::UnsupportedFeature,
            ForgeErrorKind::UnsupportedHostFeature,
        ),
        (
            IssueErrorKind::UpstreamUnavailable,
            ForgeErrorKind::UpstreamUnavailable,
        ),
        (IssueErrorKind::Unknown, ForgeErrorKind::Unknown),
    ];
    let guards = [
        (IssueErrorKind::ReadOnly, MutationGuard::ReadOnly),
        (
            IssueErrorKind::SilentWriteRejected,
            MutationGuard::SilentWriteRejected,
        ),
        (
            IssueErrorKind::ReopenRequired,
            MutationGuard::ReopenRequired,
        ),
        (
            IssueErrorKind::UnsupportedRichTextEdit,
            MutationGuard::UnsupportedRichTextEdit,
        ),
        (
            IssueErrorKind::AmbiguousTransition {
                candidates: vec!["Done".into(), "Shipped".into()],
            },
            MutationGuard::AmbiguousTransition,
        ),
        (IssueErrorKind::InvalidInput, MutationGuard::InvalidInput),
        (
            IssueErrorKind::AudienceNotAllowed,
            MutationGuard::AudienceNotAllowed,
        ),
    ];
    for context in [
        local(Some("github.com")).with_cached(true),
        studio(Some("ghe.example.com")),
    ] {
        for (issue, forge) in &forges {
            assert_eq!(
                issue.guidance(&context),
                forge.guidance(&context),
                "{issue:?}"
            );
            assert_eq!(MutationGuard::of_issue(issue), None, "{issue:?}");
        }
        for (issue, guard) in &guards {
            assert_eq!(
                issue.guidance(&context),
                guard.guidance(&context),
                "{issue:?}"
            );
            assert_eq!(MutationGuard::of_issue(issue), Some(*guard), "{issue:?}");
        }
    }
}

/// What was filled in wrongly is the Server's to say, since the kind of error
/// does not; every other error is worded here whatever the Server said.
#[test]
fn what_to_put_right_is_told_in_the_servers_words_where_it_said() {
    let context = local(Some("github.com"));
    let told =
        |error: &IssueErrorKind, said: &str| error.guidance(&context.with_said(said)).message;
    assert_eq!(
        told(&IssueErrorKind::InvalidInput, "an issue needs a title"),
        "An issue needs a title"
    );
    let generic = IssueErrorKind::InvalidInput.guidance(&context).message;
    assert_eq!(told(&IssueErrorKind::InvalidInput, "  "), generic);
    assert_eq!(
        told(&IssueErrorKind::ReadOnly, "acme/widgets#7 has moved"),
        IssueErrorKind::ReadOnly.guidance(&context).message
    );
}

/// No guidance shows a status code, says "version", or capitalises a domain
/// term mid-sentence.
#[test]
fn guidance_is_plain_sentence_case_english() {
    let kinds = [
        ForgeErrorKind::NotConfigured,
        ForgeErrorKind::HostDisabled,
        ForgeErrorKind::Unauthenticated,
        ForgeErrorKind::Forbidden,
        limited(Some(1_000), false),
        limited(None, true),
        ForgeErrorKind::NotFound,
        ForgeErrorKind::UnsupportedHostFeature,
        ForgeErrorKind::UpstreamUnavailable,
        ForgeErrorKind::Unknown,
    ];
    let guards = [
        MutationGuard::ReadOnly,
        MutationGuard::SilentWriteRejected,
        MutationGuard::ReopenRequired,
        MutationGuard::UnsupportedRichTextEdit,
        MutationGuard::AmbiguousTransition,
        MutationGuard::InvalidInput,
        MutationGuard::AudienceNotAllowed,
    ];
    let errors = kinds
        .iter()
        .map(|kind| kind as &dyn ErrorGuidance)
        .chain(guards.iter().map(|guard| guard as &dyn ErrorGuidance));
    for kind in errors {
        for context in [local(Some("github.com")), studio(Some("ghe.example.com"))] {
            let guidance = kind.guidance(&context);
            let words = [
                Some(guidance.message.as_str()),
                guidance.alternative.as_deref(),
            ];
            for text in words.into_iter().flatten() {
                assert!(
                    text.chars()
                        .next()
                        .is_some_and(|first| !first.is_lowercase())
                        || text.starts_with("or ")
                        || text.starts_with("github.com")
                        || text.starts_with("ghe."),
                    "{text}"
                );
                for forbidden in [
                    "HTTP",
                    "401",
                    "403",
                    "404",
                    "429",
                    "version",
                    "Session",
                    "Workspace",
                    "Remote",
                    "Forge",
                ] {
                    assert!(!text.contains(forbidden), "{forbidden:?} in {text:?}");
                }
            }
        }
    }
}

#[test]
fn a_countdown_rounds_up_to_the_coarsest_unit_that_says_something() {
    for (millis, said) in [
        (0, "1s"),
        (1, "1s"),
        (45_000, "45s"),
        (59_001, "1m"),
        (60_000, "1m"),
        (61_000, "2m"),
        (4 * 60_000, "4m"),
        (60 * 60_000, "1h"),
        (65 * 60_000, "1h 5m"),
    ] {
        assert_eq!(countdown(millis), said, "{millis}");
    }
}
