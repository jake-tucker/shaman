//! How a Server keeps within a Forge Host's rate limits (ADR-0109): a
//! quota per `(host, resource, token)` read from what the host last said of
//! it, a tenth of which only a person's own requests may spend, and a pause
//! across the whole host once it refuses for its limit, which only a person's
//! own requests may pass.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use reqwest::header::HeaderMap;

use super::{
    TokenScope,
    held::{after, lock},
};
use crate::{
    clock::ServerClock,
    protocol::{ForgeKind, SessionTimestamp},
};

/// The share of a quota kept for a person's own requests: background work
/// stops once less than this much of it is left.
pub const RESERVE_RATIO: f64 = 0.1;

/// Who a request to a Forge Host is made for, which decides how much of the
/// host's rate limit it may spend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Priority {
    /// A person, through a Client: a read they are waiting on, or any
    /// mutation. It may spend the reserve, and goes ahead even while the host
    /// is paused, since the person asked.
    Interactive,
    /// An Agent, through a Broker Tool. It may spend the reserve, but waits
    /// out a pause.
    Broker,
    /// Background polling, Watches and status sweeps. It neither spends the
    /// reserve nor passes a pause.
    Background,
}

impl Priority {
    /// Whether the request may spend the share of a quota kept for people.
    pub fn allow_reserve(self) -> bool {
        matches!(self, Self::Interactive | Self::Broker)
    }

    /// Whether the request goes ahead while the host is paused.
    pub fn allow_paused(self) -> bool {
        matches!(self, Self::Interactive)
    }
}

/// What a host said of one of its rate limits on its last answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Quota {
    pub(crate) limit: u64,
    pub(crate) remaining: u64,
    pub(crate) reset_at: SessionTimestamp,
}

impl Quota {
    /// The quota `headers` report, and its resource, where they report one.
    pub(crate) fn from_headers(headers: &HeaderMap) -> Option<(String, Self)> {
        let number = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok();
        let resource = headers
            .get("x-ratelimit-resource")?
            .to_str()
            .ok()?
            .trim()
            .to_owned();
        let limit = number("x-ratelimit-limit").filter(|limit| *limit > 0)?;
        let remaining = number("x-ratelimit-remaining")?;
        let reset = number("x-ratelimit-reset")?;
        Some((
            resource,
            Self {
                limit,
                remaining,
                reset_at: SessionTimestamp(reset.saturating_mul(1000)),
            },
        ))
    }
}

/// The quotas each host last reported, per `(host, resource, token)`.
/// Nothing is ever taken off one here: a `304` spends nothing, and a
/// request that never reached the host spent nothing, so what the host last
/// said stands until it says otherwise.
#[derive(Default)]
pub(crate) struct QuotaTracker {
    quotas: Mutex<HashMap<QuotaKey, Quota>>,
}

/// One rate limit of one host for one token: the token's scope, which names
/// its host, and the resource — `core`, `graphql`, `search` — limited.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct QuotaKey {
    scope: TokenScope,
    resource: String,
}

impl QuotaKey {
    fn new(scope: &TokenScope, resource: &str) -> Self {
        Self {
            scope: scope.clone(),
            resource: resource.to_owned(),
        }
    }
}

impl QuotaTracker {
    /// Takes what a host reported of `resource` for the token `scope`. A
    /// report of an earlier window than the one held is stale and passed
    /// over; any other replaces it, more remaining or less, as GitHub's
    /// regional edges may say either.
    pub(crate) fn observe(&self, scope: &TokenScope, resource: &str, quota: Quota) {
        let key = QuotaKey::new(scope, resource);
        let mut quotas = lock(&self.quotas);
        if quotas
            .get(&key)
            .is_some_and(|held| quota.reset_at < held.reset_at)
        {
            return;
        }
        quotas.insert(key, quota);
    }

    /// Whether a request of `priority` may spend `resource` of a host for
    /// the token `scope` now; where not, when the quota resets.
    pub(crate) fn admit(
        &self,
        scope: &TokenScope,
        resource: &str,
        priority: Priority,
        now: SessionTimestamp,
    ) -> Result<(), SessionTimestamp> {
        let Some(quota) = lock(&self.quotas)
            .get(&QuotaKey::new(scope, resource))
            .copied()
        else {
            return Ok(());
        };
        if quota.reset_at <= now {
            return Ok(());
        }
        let floor = if priority.allow_reserve() {
            1.0
        } else {
            quota.limit as f64 * RESERVE_RATIO
        };
        if (quota.remaining as f64) < floor {
            Err(quota.reset_at)
        } else {
            Ok(())
        }
    }
}

/// A pause on a host: how many times running it was paused, by which
/// generation of pause, and until when.
#[derive(Clone, Copy, Debug)]
struct PauseEntry {
    attempt: u32,
    generation: u64,
    retry_at: SessionTimestamp,
}

impl Default for PauseEntry {
    fn default() -> Self {
        Self {
            attempt: 0,
            generation: 0,
            retry_at: SessionTimestamp(0),
        }
    }
}

/// The lease a request holds on a host's pause as it is sent: the
/// generation of pause it saw, which decides what its answer may do to the
/// pause once it comes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Lease(u64);

/// Pauses per `(forge, host, token)`, across every resource of the host: once
/// a host refuses for its rate limit, nothing more but a person's own
/// requests is asked of it until the pause ends.
///
/// Requests sent at once all hold the lease of the pause they saw. The first
/// refusal among them pauses the host and moves its generation on; a refusal
/// still holding the old lease only lengthens that pause, never doubles its
/// backoff again, and a success still holding it cannot lift it.
pub(crate) struct PauseBoard {
    entries: Mutex<HashMap<(ForgeKind, TokenScope), PauseEntry>>,
    clock: ServerClock,
    shortest: Duration,
    longest: Duration,
}

impl PauseBoard {
    pub(crate) fn new(clock: ServerClock, shortest: Duration, longest: Duration) -> Self {
        Self {
            entries: Mutex::default(),
            clock,
            shortest,
            longest,
        }
    }

    /// The lease a request of `priority` holds, or when the pause it may not
    /// pass ends.
    pub(crate) fn check(
        &self,
        kind: ForgeKind,
        scope: &TokenScope,
        priority: Priority,
    ) -> Result<Lease, SessionTimestamp> {
        let now = self.clock.now();
        let key = (kind, scope.clone());
        let entry = lock(&self.entries).get(&key).copied().unwrap_or_default();
        if entry.retry_at > now && !priority.allow_paused() {
            return Err(entry.retry_at);
        }
        Ok(Lease(entry.generation))
    }

    /// Until when the host is paused for the token `scope`, where it is now.
    pub(crate) fn paused_until(
        &self,
        kind: ForgeKind,
        scope: &TokenScope,
    ) -> Option<SessionTimestamp> {
        let now = self.clock.now();
        let key = (kind, scope.clone());
        lock(&self.entries)
            .get(&key)
            .map(|entry| entry.retry_at)
            .filter(|retry_at| *retry_at > now)
    }

    /// Pauses the host after a refusal for its rate limit, answered to a
    /// request holding `lease`: until `retry_at`, where the host said when,
    /// and otherwise for a backoff doubling from the shortest pause to the
    /// longest with each refusal running. Answers when the pause ends.
    pub(crate) fn record_rate_limit(
        &self,
        kind: ForgeKind,
        scope: &TokenScope,
        lease: Lease,
        retry_at: Option<SessionTimestamp>,
    ) -> SessionTimestamp {
        let now = self.clock.now();
        let key = (kind, scope.clone());
        let mut entries = lock(&self.entries);
        let previous = entries.get(&key).copied().unwrap_or_default();
        let said = retry_at.filter(|at| *at > now);
        if previous.generation > lease.0 {
            // A request sent alongside already paused the host: this one
            // only lengthens that pause where its host said so.
            let mut entry = previous;
            if let Some(said) = said
                && said > entry.retry_at
            {
                entry.retry_at = said;
            }
            entries.insert(key, entry);
            return entry.retry_at;
        }
        let attempt = previous.attempt.saturating_add(1);
        let proposed = said.unwrap_or_else(|| {
            let backoff = self
                .shortest
                .saturating_mul(1u32.checked_shl(attempt - 1).unwrap_or(u32::MAX))
                .min(self.longest);
            after(now, backoff)
        });
        let retry_at = if previous.retry_at > now {
            proposed.max(previous.retry_at)
        } else {
            proposed
        };
        let entry = PauseEntry {
            attempt,
            generation: previous.generation.max(lease.0) + 1,
            retry_at,
        };
        entries.insert(key, entry);
        retry_at
    }

    /// Lifts the host's pause after an answer that was no refusal for its
    /// rate limit, where the request held the lease of the pause in force
    /// and it has ended: an answer to a request sent before the host was
    /// paused again lifts nothing.
    pub(crate) fn record_success(&self, kind: ForgeKind, scope: &TokenScope, lease: Lease) {
        let now = self.clock.now();
        let key = (kind, scope.clone());
        let mut entries = lock(&self.entries);
        if let Some(entry) = entries.get_mut(&key)
            && entry.generation == lease.0
            && entry.retry_at <= now
        {
            entry.attempt = 0;
            entry.retry_at = SessionTimestamp(0);
        }
    }
}

/// When a host asked to be asked again, by its `Retry-After` — seconds, or
/// an HTTP date — and otherwise by when its primary limit resets.
pub(crate) fn retry_at_from(
    headers: &HeaderMap,
    now: SessionTimestamp,
) -> Option<SessionTimestamp> {
    let header = |name: &str| headers.get(name)?.to_str().ok().map(str::trim);
    if let Some(asked) = header("retry-after") {
        if let Ok(seconds) = asked.parse::<u64>() {
            return Some(after(now, Duration::from_secs(seconds)));
        }
        if let Ok(at) = httpdate_millis(asked)
            && at > now.0
        {
            return Some(SessionTimestamp(at));
        }
    }
    header("x-ratelimit-reset")
        .and_then(|reset| reset.parse::<u64>().ok())
        .map(|reset| SessionTimestamp(reset.saturating_mul(1000)))
        .filter(|at| *at > now)
}

/// An HTTP date, `Sun, 06 Nov 1994 08:49:37 GMT`, in milliseconds since the
/// Unix epoch.
pub(super) fn httpdate_millis(text: &str) -> Result<u64, ()> {
    let format = time::macros::format_description!(
        "[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT"
    );
    let at = time::PrimitiveDateTime::parse(text, &format).map_err(drop)?;
    u64::try_from(at.assume_utc().unix_timestamp())
        .map(|seconds| seconds * 1000)
        .map_err(drop)
}

/// Whether an answer refuses for the host's rate limit, and if so whether
/// for its secondary limit — how fast, how much at once — rather than its
/// hourly one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    None,
    RateLimited { secondary: bool },
}

/// Whether an answer of `status`, with `headers` and `body`, refuses for the
/// host's rate limit: a `429`; a `403` saying its limit is spent or its abuse
/// detection was tripped — any other `403` is a refusal of permission, and
/// passes; or a GraphQL answer whose errors say its limit is spent, which
/// GitHub answers `200`.
pub(crate) fn classify(status: u16, headers: &HeaderMap, body: &[u8], graphql: bool) -> Refusal {
    let spent = headers
        .get("x-ratelimit-remaining")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|remaining| remaining.trim() == "0");
    let retry_after = headers.contains_key("retry-after");
    let text = String::from_utf8_lossy(&body[..body.len().min(64 * 1024)]).to_lowercase();
    let says_secondary = text.contains("secondary rate limit") || text.contains("abuse detection");
    let secondary = (retry_after || says_secondary) && !spent;
    if status == 429 {
        return Refusal::RateLimited {
            secondary: !spent || retry_after,
        };
    }
    if status == 403
        && (spent
            || says_secondary
            || text.contains("rate limit exceeded")
            || text.contains("api rate limit"))
    {
        return Refusal::RateLimited { secondary };
    }
    if graphql && (200..300).contains(&status) {
        let errors = serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|value| value.get("errors").cloned())
            .and_then(|errors| errors.as_array().cloned())
            .unwrap_or_default();
        let limited = errors.iter().any(|error| {
            error.get("type").and_then(|kind| kind.as_str()) == Some("RATE_LIMITED")
                || error
                    .get("message")
                    .and_then(|message| message.as_str())
                    .is_some_and(|message| {
                        let message = message.to_lowercase();
                        message.contains("rate limit exceeded")
                            || message.contains("rate limit already exceeded")
                    })
        });
        if !errors.is_empty() && (limited || spent) {
            // GraphQL's own refusal is its hourly limit's, unless it says
            // otherwise.
            return Refusal::RateLimited {
                secondary: says_secondary,
            };
        }
    }
    Refusal::None
}

/// The rate-limit state a Server keeps across its Forge Hosts.
pub(crate) struct RateLimits {
    pub(crate) quotas: QuotaTracker,
    pub(crate) pauses: PauseBoard,
}

impl RateLimits {
    pub(crate) fn new(clock: ServerClock, shortest: Duration, longest: Duration) -> Arc<Self> {
        Arc::new(Self {
            quotas: QuotaTracker::default(),
            pauses: PauseBoard::new(clock, shortest, longest),
        })
    }
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderValue;

    use super::*;

    /// The scope of the token `token` on `host`.
    fn scope(host: &str, token: &str) -> TokenScope {
        TokenScope::of(&crate::forge::ForgeHost::parse(host).unwrap(), token)
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    #[test]
    fn background_work_leaves_a_tenth_of_the_quota_to_people() {
        let quotas = QuotaTracker::default();
        let now = SessionTimestamp(1_000);
        let reset_at = SessionTimestamp(10_000);
        quotas.observe(
            &scope("github.com", "s"),
            "core",
            Quota {
                limit: 5000,
                remaining: 499,
                reset_at,
            },
        );
        assert_eq!(
            quotas.admit(&scope("github.com", "s"), "core", Priority::Background, now),
            Err(reset_at)
        );
        assert_eq!(
            quotas.admit(&scope("github.com", "s"), "core", Priority::Broker, now),
            Ok(())
        );
        assert_eq!(
            quotas.admit(
                &scope("github.com", "s"),
                "core",
                Priority::Interactive,
                now
            ),
            Ok(())
        );
        // Another resource, token or host has a quota of its own.
        assert_eq!(
            quotas.admit(
                &scope("github.com", "s"),
                "graphql",
                Priority::Background,
                now
            ),
            Ok(())
        );
        assert_eq!(
            quotas.admit(&scope("github.com", "t"), "core", Priority::Background, now),
            Ok(())
        );
        // A report of an earlier window is stale.
        quotas.observe(
            &scope("github.com", "s"),
            "core",
            Quota {
                limit: 5000,
                remaining: 5000,
                reset_at: SessionTimestamp(9_000),
            },
        );
        assert!(
            quotas
                .admit(&scope("github.com", "s"), "core", Priority::Background, now)
                .is_err()
        );
        // Once the window resets, everything goes again.
        assert_eq!(
            quotas.admit(
                &scope("github.com", "s"),
                "core",
                Priority::Background,
                reset_at
            ),
            Ok(())
        );
        quotas.observe(
            &scope("github.com", "s"),
            "core",
            Quota {
                limit: 5000,
                remaining: 0,
                reset_at,
            },
        );
        assert!(
            quotas
                .admit(
                    &scope("github.com", "s"),
                    "core",
                    Priority::Interactive,
                    now
                )
                .is_err()
        );
    }

    #[test]
    fn a_pause_backs_off_once_for_refusals_sent_together() {
        let (clock, hand) = ServerClock::manual();
        let board = PauseBoard::new(
            clock.clone(),
            Duration::from_secs(30),
            Duration::from_secs(15 * 60),
        );
        let kind = ForgeKind::GitHub;
        let first = board
            .check(kind, &scope("h", "s"), Priority::Background)
            .unwrap();
        let second = board
            .check(kind, &scope("h", "s"), Priority::Background)
            .unwrap();
        let until = board.record_rate_limit(kind, &scope("h", "s"), first, None);
        assert_eq!(until.0, clock.now().0 + 30_000);
        // The second refusal of the same burst doubles nothing.
        assert_eq!(
            board.record_rate_limit(kind, &scope("h", "s"), second, None),
            until
        );
        // Its success can lift nothing.
        board.record_success(kind, &scope("h", "s"), second);
        assert_eq!(
            board.check(kind, &scope("h", "s"), Priority::Background),
            Err(until)
        );
        assert_eq!(
            board.check(kind, &scope("h", "s"), Priority::Broker),
            Err(until)
        );
        let interactive = board
            .check(kind, &scope("h", "s"), Priority::Interactive)
            .unwrap();
        // A refusal after the first doubles the backoff.
        let again = board.record_rate_limit(kind, &scope("h", "s"), interactive, None);
        assert_eq!(again.0, clock.now().0 + 60_000);
        hand.advance(Duration::from_secs(61));
        let lease = board
            .check(kind, &scope("h", "s"), Priority::Background)
            .unwrap();
        board.record_success(kind, &scope("h", "s"), lease);
        let lease = board
            .check(kind, &scope("h", "s"), Priority::Background)
            .unwrap();
        assert_eq!(
            board
                .record_rate_limit(kind, &scope("h", "s"), lease, None)
                .0,
            clock.now().0 + 30_000
        );
        // What the host says outranks the backoff.
        let said = SessionTimestamp(clock.now().0 + 5 * 60_000);
        let lease = board
            .check(kind, &scope("h", "s"), Priority::Interactive)
            .unwrap();
        assert_eq!(
            board.record_rate_limit(kind, &scope("h", "s"), lease, Some(said)),
            said
        );
        // Another token's pause is its own.
        assert!(
            board
                .check(kind, &scope("h", "t"), Priority::Background)
                .is_ok()
        );
    }

    #[test]
    fn a_backoff_is_never_longer_than_the_longest_pause() {
        let (clock, _hand) = ServerClock::manual();
        let board = PauseBoard::new(
            clock.clone(),
            Duration::from_secs(30),
            Duration::from_secs(15 * 60),
        );
        let mut until = SessionTimestamp(0);
        for _ in 0..40 {
            let lease = board
                .check(ForgeKind::GitHub, &scope("h", "s"), Priority::Interactive)
                .unwrap();
            until = board.record_rate_limit(ForgeKind::GitHub, &scope("h", "s"), lease, None);
        }
        assert_eq!(until.0, clock.now().0 + 15 * 60_000);
    }

    #[test]
    fn a_refusal_for_permission_is_no_rate_limit() {
        let forbidden = br#"{"message":"Resource not accessible by personal access token"}"#;
        assert_eq!(
            classify(
                403,
                &headers(&[("x-ratelimit-remaining", "4000")]),
                forbidden,
                false
            ),
            Refusal::None
        );
        assert_eq!(
            classify(
                403,
                &headers(&[("x-ratelimit-remaining", "0")]),
                br#"{"message":"API rate limit exceeded for user ID 1."}"#,
                false
            ),
            Refusal::RateLimited { secondary: false }
        );
        assert_eq!(
            classify(
                403,
                &headers(&[("retry-after", "60")]),
                br#"{"message":"You have exceeded a secondary rate limit."}"#,
                false
            ),
            Refusal::RateLimited { secondary: true }
        );
        assert_eq!(
            classify(
                403,
                &headers(&[]),
                br#"{"message":"You have triggered an abuse detection mechanism."}"#,
                false
            ),
            Refusal::RateLimited { secondary: true }
        );
        assert_eq!(
            classify(429, &headers(&[("retry-after", "1")]), b"{}", false),
            Refusal::RateLimited { secondary: true }
        );
        assert_eq!(
            classify(
                200,
                &headers(&[]),
                br#"{"data":null,"errors":[{"type":"RATE_LIMITED","message":"API rate limit already exceeded"}]}"#,
                true
            ),
            Refusal::RateLimited { secondary: false }
        );
        assert_eq!(
            classify(200, &headers(&[]), br#"{"data":{"viewer":{}}}"#, true),
            Refusal::None
        );
        assert_eq!(
            classify(
                200,
                &headers(&[]),
                br#"{"errors":[{"type":"NOT_FOUND","message":"Could not resolve"}]}"#,
                true
            ),
            Refusal::None
        );
    }

    #[test]
    fn a_host_says_when_to_ask_again_by_retry_after_first() {
        let now = SessionTimestamp(1_000_000);
        assert_eq!(
            retry_at_from(
                &headers(&[("retry-after", "30"), ("x-ratelimit-reset", "5000")]),
                now
            ),
            Some(SessionTimestamp(1_030_000))
        );
        assert_eq!(
            retry_at_from(&headers(&[("x-ratelimit-reset", "5000")]), now),
            Some(SessionTimestamp(5_000_000))
        );
        assert_eq!(
            retry_at_from(&headers(&[("x-ratelimit-reset", "10")]), now),
            None
        );
        assert_eq!(
            retry_at_from(
                &headers(&[("retry-after", "Wed, 21 Oct 2065 07:28:00 GMT")]),
                now
            ),
            Some(SessionTimestamp(3_023_335_680_000))
        );
    }
}
