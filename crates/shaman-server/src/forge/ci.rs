//! The checks of a pull request's head commit, for an Agent (ADR-0112): the
//! end of the log of each that failed, or of one named; and failed ones run
//! again.
//!
//! A GitHub Actions job's log is served from storage, at a URL the host
//! signs: it is followed once, with no credential, to nowhere but HTTPS and no
//! private network ([`Forge::client_for_log`]), and the URL is never told. A
//! log gone, or of a check another service runs, is told instead by what the
//! check reported of itself.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
};

use futures_util::StreamExt as _;
use reqwest::{Method, Url};
use serde_json::Value;

use super::{
    ApiRequest, Forge, ForgeError, ForgeHost, Priority,
    hygiene::{clean_block, clean_line, clean_url},
    pr_watch::{
        CheckRun, CheckStatus, WatchedCheck,
        reads::{WatchRead, host_of},
    },
    pull_request_reading::{NAME_CHARS, check_name, held_in},
    transport::{SignedUrl, refusal_of, unavailable},
};
use crate::protocol::{ForgeErrorKind, PullRequestCiLog, PullRequestCiLogs, PullRequestRef};

/// How many failed checks' logs are read where none is named.
const MOST_CHECKS: usize = 5;
/// How many lines of a log are told where its asker does not say, and the
/// most told.
pub(crate) const TAIL_LINES: u32 = 200;
pub(crate) const MOST_TAIL_LINES: u32 = 2000;
/// The most characters of a log told.
pub(crate) const LOG_CHARS: usize = 32_000;
/// The most of a log downloaded: of one larger, its end.
const LOG_BYTES: u64 = 16 * 1024 * 1024;
/// The most of a log's end that is cleaned to be told.
const CLEANED_BYTES: usize = 1024 * 1024;
/// How many annotations stand in for a log.
const ANNOTATIONS: usize = 50;

/// Why the checks of a pull request were not read, or not run again.
#[derive(Debug)]
pub(crate) enum CiRefusal {
    /// No check is named as asked: the names there are.
    NoSuchCheck {
        asked: String,
        names: Vec<String>,
    },
    /// There is nothing to run again, as this says.
    Nothing(String),
    Forge(ForgeError),
}

impl From<ForgeError> for CiRefusal {
    fn from(error: ForgeError) -> Self {
        Self::Forge(error)
    }
}

/// What running checks again came to.
#[derive(Debug)]
pub(crate) struct Rerun {
    /// The checks asked to run again.
    pub(crate) started: Vec<String>,
    /// Each that was not, and why.
    pub(crate) refused: Vec<(String, String)>,
}

/// A log as it was downloaded.
struct Log {
    text: String,
    /// Whether only its end was.
    cut: bool,
}

/// The check `asked` names among `checks`: by the name it is told by, or
/// else by that name in any case where one alone has it.
fn named<'a>(checks: &'a [WatchedCheck], asked: &str) -> Result<&'a WatchedCheck, CiRefusal> {
    let asked = clean_line(asked, NAME_CHARS);
    if let Some(check) = checks.iter().find(|check| check_name(check) == asked) {
        return Ok(check);
    }
    let alike = checks
        .iter()
        .filter(|check| check_name(check).eq_ignore_ascii_case(&asked))
        .collect::<Vec<_>>();
    if let [one] = alike[..] {
        return Ok(one);
    }
    Err(CiRefusal::NoSuchCheck {
        asked,
        names: checks.iter().map(check_name).collect(),
    })
}

/// Whether a line of a log begins with the moment GitHub stamps each with,
/// and what follows it.
fn unstamped(line: &str) -> &str {
    match line.split_once(' ') {
        Some((stamp, rest))
            if stamp.len() >= 20
                && stamp.ends_with('Z')
                && stamp.as_bytes()[4] == b'-'
                && stamp.as_bytes()[10] == b'T' =>
        {
            rest
        }
        _ => line,
    }
}

/// The last [`CLEANED_BYTES`] of `log` from the beginning of a line, and
/// whether there was more before it: cleaning costs what it reads, and no
/// more than that could be told. No line is begun partway, whose start might
/// have said that the rest is a credential.
fn end_of(log: &str) -> (&str, bool) {
    if log.len() <= CLEANED_BYTES {
        return (log, false);
    }
    let end = &log[log.ceil_char_boundary(log.len() - CLEANED_BYTES)..];
    (end.split_once('\n').map_or("", |(_, whole)| whole), true)
}

/// The last `lines` lines of `log`, cleaned, within [`LOG_CHARS`], and
/// whether there was more before them.
fn tail(log: &str, lines: usize) -> (String, bool) {
    let (log, cut) = end_of(log);
    let clean = clean_block(log);
    let all = clean.lines().map(unstamped).collect::<Vec<_>>();
    let from = all.len().saturating_sub(lines);
    let told = all[from..].join("\n");
    let characters = told.chars().count();
    if characters <= LOG_CHARS {
        return (told, cut || from > 0);
    }
    (told.chars().skip(characters - LOG_CHARS).collect(), true)
}

/// Whether a log of `host`'s may be at `url`, where the host sent its asker:
/// over HTTPS, with no user, and for a host GitHub runs, where GitHub keeps
/// its logs.
fn keeps_logs(host: &ForgeHost, url: &Url) -> bool {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(named) = url.host_str() else {
        return false;
    };
    !host.is_github_cloud()
        || [
            ".githubusercontent.com",
            ".blob.core.windows.net",
            ".ghe.com",
        ]
        .iter()
        .any(|suffix| named.ends_with(suffix))
}

/// Whether `url` is on `host` itself.
fn is_itself(host: &ForgeHost, url: &Url) -> bool {
    Url::parse(&format!("https://{}", host.as_str())).is_ok_and(|own| {
        own.host_str() == url.host_str()
            && own.port_or_known_default() == url.port_or_known_default()
    })
}

/// Whether `address` is one anybody on the internet reaches: none of this
/// machine's, nor of any network it stands in, however it is written.
fn is_public(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(address) => {
            let [first, second, third, _] = address.octets();
            !(address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_multicast()
                || address.is_documentation()
                || first == 0
                || first >= 240
                // Carriers', benchmarks', and protocols' own.
                || (first == 100 && (64..128).contains(&second))
                || (first == 198 && (18..20).contains(&second))
                || (first == 192 && second == 0 && third == 0))
        }
        IpAddr::V6(address) => {
            let segments = address.segments();
            let within = |high: u16, low: u16| {
                let [a, b] = high.to_be_bytes();
                let [c, d] = low.to_be_bytes();
                is_public(IpAddr::V4([a, b, c, d].into()))
            };
            match segments {
                // An IPv4 address a gateway reaches, or a tunnel.
                [0x64, 0xff9b, 0, 0, 0, 0, high, low] | [0x2002, high, low, ..] => {
                    within(high, low)
                }
                // Of what is left, the one range handed out to be reached.
                _ => segments[0] & 0xe000 == 0x2000 && segments[0..2] != [0x2001, 0xdb8],
            }
        }
    }
}

impl Forge {
    /// The end of the log of the check of `pull_request` named `check`, or of
    /// each that failed.
    pub(crate) async fn ci_logs(
        &self,
        pull_request: &PullRequestRef,
        check: Option<&str>,
        tail_lines: Option<u32>,
        priority: Priority,
    ) -> Result<PullRequestCiLogs, CiRefusal> {
        let host = host_of(pull_request)?;
        let (read, _) = self.looked_at(pull_request, "", priority).await?;
        // Asked of the repository by the name it goes by now, since REST
        // sends whoever asks by an old one elsewhere.
        let repository = held_in(&read.detail);
        let checks = &read.watched.checks;
        let mut chosen = match check {
            Some(check) => vec![named(checks, check)?],
            None => {
                let mut failed = checks
                    .iter()
                    .filter(|check| check.failed())
                    .collect::<Vec<_>>();
                // One cancelled rarely says why: those that failed first.
                failed.sort_by_key(|check| check.status != CheckStatus::Failure);
                failed
            }
        };
        let omitted = chosen.len().saturating_sub(MOST_CHECKS) as u64;
        chosen.truncate(MOST_CHECKS);
        let lines = tail_lines.unwrap_or(TAIL_LINES).clamp(1, MOST_TAIL_LINES) as usize;
        let checks = futures_util::future::join_all(
            chosen
                .into_iter()
                .map(|check| self.log_of(&host, &repository, check, lines, priority)),
        )
        .await;
        Ok(PullRequestCiLogs {
            pull_request: read.detail.pull_request.clone(),
            url: read.detail.pull_request.page(),
            head_sha: read.detail.head_sha.clone(),
            checks,
            omitted,
        })
    }

    /// What is told of `check`'s log, whatever could be read of it.
    async fn log_of(
        &self,
        host: &ForgeHost,
        repository: &str,
        check: &WatchedCheck,
        lines: usize,
        priority: Priority,
    ) -> PullRequestCiLog {
        let mut told = PullRequestCiLog {
            name: check_name(check),
            url: check.url.as_deref().and_then(clean_url),
            log: None,
            truncated: false,
            detail: None,
        };
        let Some(run) = check.run else {
            told.detail = Some(
                "Another service reports this check, and GitHub keeps no log of it; its page is \
                 at its URL."
                    .to_owned(),
            );
            return told;
        };
        let mut why = "It is no GitHub Actions job, so this is what the check reported of itself.";
        if run.workflow_run.is_some() {
            match self.job_log(host, repository, run.id, priority).await {
                Ok(log) => {
                    let (text, cut) = tail(&log.text, lines);
                    told.truncated = cut || log.cut;
                    told.log = Some(text);
                    return told;
                }
                Err(error) if error.kind == ForgeErrorKind::NotFound => {
                    if check.status == CheckStatus::Pending {
                        told.detail = Some(
                            "It has not finished, and its log can be read once it has.".to_owned(),
                        );
                        return told;
                    }
                    why = "Its log has expired or was deleted, so this is what the check \
                           reported of itself.";
                }
                Err(error) => {
                    tracing::info!(%host, "a check's log could not be read: {error}");
                    why = "Its log could not be read just now, so this is what the check \
                           reported of itself.";
                }
            }
        }
        match self.reported(host, repository, run, priority).await {
            Ok(text) if !text.is_empty() => {
                let (text, cut) = tail(&text, lines);
                told.log = Some(text);
                told.truncated = cut;
                told.detail = Some(why.to_owned());
            }
            Ok(_) => {
                told.detail = Some(
                    "Its log could not be read, and the check reported nothing of itself."
                        .to_owned(),
                );
            }
            Err(error) => told.detail = Some(format!("Its log could not be read: {error}.")),
        }
        told
    }

    /// Tail of a standalone workflow job, with the same credential and log
    /// handling as checks read through a pull request.
    pub(crate) async fn workflow_job_log(
        &self,
        host: &ForgeHost,
        repository: &str,
        job: u64,
        lines: usize,
        priority: Priority,
    ) -> Result<(String, bool), ForgeError> {
        let log = self.job_log(host, repository, job, priority).await?;
        let (text, cut) = tail(&log.text, lines);
        Ok((text, cut || log.cut))
    }

    /// The log of the Actions job `job`, or its end where it is longer than
    /// [`LOG_BYTES`].
    async fn job_log(
        &self,
        host: &ForgeHost,
        repository: &str,
        job: u64,
        priority: Priority,
    ) -> Result<Log, ForgeError> {
        let answer = self
            .call(
                ApiRequest::get(
                    host.clone(),
                    &format!("/repos/{repository}/actions/jobs/{job}/logs"),
                )
                .priority(priority)
                .long(),
            )
            .await?;
        match &answer.redirect {
            Some(signed) => self.stored_log(host, signed).await,
            None if answer.status == 200 => Ok(Log {
                text: String::from_utf8_lossy(&answer.body).into_owned(),
                cut: false,
            }),
            None => Err(ForgeError::new(
                ForgeErrorKind::UpstreamUnavailable,
                format!("{host} answered the log with status {}", answer.status),
            )),
        }
    }

    /// What a log of `host`'s at `url` is fetched with; none where `url` is
    /// nowhere this Server goes for one.
    ///
    /// GitHub keeps its own where [`keeps_logs`] says. Any other host says for
    /// itself where its logs are, and whoever runs it, or answers for it, could
    /// have this Server ask anything it reaches and be told the answer. So past
    /// the host itself it goes to the public internet alone, judged by the
    /// addresses the name has and not by the name, and dials those very
    /// addresses, so none is swapped between. An answer that sends it on again
    /// is not followed, and no credential goes with any of it.
    async fn client_for_log(
        &self,
        host: &ForgeHost,
        url: &Url,
    ) -> Result<Option<reqwest::Client>, ForgeError> {
        let named = url.host_str().unwrap_or_default();
        if host.is_github_cloud() || is_itself(host, url) || self.stands_in_for(url) {
            return Ok(Some(self.client().await?.clone()));
        }
        let port = url.port_or_known_default().unwrap_or(443);
        let bare = named.trim_start_matches('[').trim_end_matches(']');
        let addresses = tokio::time::timeout(
            self.inner.access.timings.request_timeout,
            tokio::net::lookup_host((bare, port)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .map(|addresses| addresses.collect::<Vec<_>>())
        .unwrap_or_default();
        if addresses.is_empty() || !addresses.iter().all(|address| is_public(address.ip())) {
            return Ok(None);
        }
        let name = bare.to_owned();
        Ok(Some(
            self.client_with(move |builder| reaching_only(builder, &name, &addresses))
                .await?,
        ))
    }

    async fn stored_log(&self, host: &ForgeHost, signed: &SignedUrl) -> Result<Log, ForgeError> {
        let elsewhere = || {
            ForgeError::new(
                ForgeErrorKind::UpstreamUnavailable,
                format!("{host} keeps the log somewhere this server does not follow it to"),
            )
        };
        let url = Url::parse(&signed.0).map_err(|_| elsewhere())?;
        if !keeps_logs(host, &url) {
            return Err(elsewhere());
        }
        let client = self
            .client_for_log(host, &url)
            .await?
            .ok_or_else(elsewhere)?;
        let url = self.physical(url.as_str())?;
        let fetch = async {
            let mut length = None;
            loop {
                let mut request = client
                    .get(url.clone())
                    .header("accept-encoding", "identity")
                    .header("user-agent", "shaman");
                if let Some(length) = length {
                    request = request.header("range", format!("bytes={}-", length - LOG_BYTES));
                }
                let response = request.send().await.map_err(|error| unavailable(&error))?;
                let status = response.status().as_u16();
                if !(200..300).contains(&status) {
                    return Err(
                        refusal_of(status, "where the log is kept").unwrap_or_else(|| {
                            ForgeError::new(
                                ForgeErrorKind::UpstreamUnavailable,
                                format!("where the log is kept answered with status {status}"),
                            )
                        }),
                    );
                }
                let long = response
                    .content_length()
                    .filter(|length| *length > LOG_BYTES);
                if length.is_none() && long.is_some() {
                    // Its end is what says what failed.
                    length = long;
                    continue;
                }
                return last_of(response, length.is_some() && status == 206).await;
            }
        };
        tokio::time::timeout(self.inner.access.timings.long_request_timeout, fetch)
            .await
            .unwrap_or_else(|_| {
                Err(ForgeError::new(
                    ForgeErrorKind::UpstreamUnavailable,
                    "the log took too long to download",
                ))
            })
    }

    /// What the check run `run` reported of itself: its title, its summary
    /// and text, and what it annotated.
    async fn reported(
        &self,
        host: &ForgeHost,
        repository: &str,
        run: CheckRun,
        priority: Priority,
    ) -> Result<String, ForgeError> {
        let path = format!("/repos/{repository}/check-runs/{}", run.id);
        let get = |path: &str| self.call(ApiRequest::get(host.clone(), path).priority(priority));
        let annotations_path = format!("{path}/annotations?per_page={ANNOTATIONS}");
        let (check, annotations) = tokio::join!(get(&path), get(&annotations_path));
        let check: Value = check?.json()?;
        let mut said = ["title", "summary", "text"]
            .iter()
            .filter_map(|field| check["output"][field].as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let annotations: Value = annotations
            .and_then(|answer| answer.json())
            .unwrap_or_default();
        said.extend(annotations.as_array().into_iter().flatten().map(|one| {
            let place = match (one["path"].as_str(), one["start_line"].as_u64()) {
                (Some(path), Some(line)) => format!("{path}:{line}: "),
                (Some(path), None) => format!("{path}: "),
                _ => String::new(),
            };
            format!(
                "{place}{}: {}",
                one["annotation_level"].as_str().unwrap_or("notice"),
                one["message"].as_str().unwrap_or_default()
            )
        }));
        Ok(said.join("\n"))
    }

    /// Has the checks `names` name run again — or every one that failed,
    /// where it names none — of `read`, a pull request in `repository`: the
    /// failed jobs of a workflow run together where every one of them is
    /// asked for, and otherwise each by itself.
    pub(crate) async fn rerun_checks(
        &self,
        host: &ForgeHost,
        repository: &str,
        read: &WatchRead,
        names: &[String],
        priority: Priority,
    ) -> Result<Rerun, CiRefusal> {
        let checks = &read.watched.checks;
        let failed = checks
            .iter()
            .filter(|check| check.failed())
            .collect::<Vec<_>>();
        let chosen = if names.is_empty() {
            failed.clone()
        } else {
            names
                .iter()
                .map(|name| named(checks, name))
                .collect::<Result<Vec<_>, _>>()?
        };
        if chosen.is_empty() {
            return Err(CiRefusal::Nothing(
                "no check of the pull request's head commit has failed".to_owned(),
            ));
        }
        let mut rerun = Rerun {
            started: Vec::new(),
            refused: Vec::new(),
        };
        // Each workflow run, and the jobs of it asked for.
        let mut runs = BTreeMap::<u64, BTreeMap<u64, String>>::new();
        for check in &chosen {
            let name = check_name(check);
            match check.run {
                _ if check.status == CheckStatus::Pending => {
                    rerun.refused.push((name, "it is running now".to_owned()));
                }
                Some(CheckRun {
                    id,
                    workflow_run: Some(run),
                }) => {
                    runs.entry(run).or_default().insert(id, name);
                }
                _ => rerun.refused.push((
                    name,
                    "it is no GitHub Actions job, so only the service that reports it can run it \
                     again"
                        .to_owned(),
                )),
            }
        }
        for (run, jobs) in runs {
            let failed_jobs = failed
                .iter()
                .filter_map(|check| check.run)
                .filter(|check| check.workflow_run == Some(run))
                .map(|check| check.id)
                .collect::<BTreeSet<_>>();
            let whole = !failed_jobs.is_empty() && failed_jobs.iter().eq(jobs.keys());
            let asks = if whole {
                vec![(
                    format!("/repos/{repository}/actions/runs/{run}/rerun-failed-jobs"),
                    jobs.into_values().collect::<Vec<_>>(),
                )]
            } else {
                jobs.into_iter()
                    .map(|(job, name)| {
                        (
                            format!("/repos/{repository}/actions/jobs/{job}/rerun"),
                            vec![name],
                        )
                    })
                    .collect()
            };
            for (path, names) in asks {
                let answer = self
                    .call(
                        ApiRequest::send(host.clone(), Method::POST, &path, None)
                            .priority(priority),
                    )
                    .await;
                let why = match answer {
                    Ok(answer) if (200..300).contains(&answer.status) => {
                        rerun.started.extend(names);
                        continue;
                    }
                    Ok(answer) => super::pull_request_writes::said(&answer),
                    Err(error) => error.message,
                };
                rerun
                    .refused
                    .extend(names.into_iter().map(|name| (name, why.clone())));
            }
        }
        Ok(rerun)
    }
}

/// The last [`LOG_BYTES`] of `response`, holding little more of it than that
/// at once, from the beginning of a line where any of it was left out; `cut`
/// where it is the end of a longer log already.
async fn last_of(response: reqwest::Response, mut cut: bool) -> Result<Log, ForgeError> {
    let most = usize::try_from(LOG_BYTES).expect("a log's bound fits a usize");
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk.map_err(|error| unavailable(&error))?);
        if body.len() > most + most / 4 {
            body.drain(..body.len() - most);
            cut = true;
        }
    }
    if body.len() > most {
        body.drain(..body.len() - most);
        cut = true;
    }
    if cut {
        let line = body.iter().position(|byte| *byte == b'\n');
        body.drain(..line.map_or(body.len(), |line| line + 1));
    }
    Ok(Log {
        text: String::from_utf8_lossy(&body).into_owned(),
        cut,
    })
}

/// `builder`, whose client reaches `name` at `addresses` and no other. A proxy
/// would be handed the name and look it up for itself, wherever that leads, so
/// none is used, whatever the system says: where a network lets nothing out but
/// by one, a log kept elsewhere than its host is not read.
fn reaching_only(
    builder: reqwest::ClientBuilder,
    name: &str,
    addresses: &[std::net::SocketAddr],
) -> reqwest::ClientBuilder {
    builder.no_proxy().resolve_to_addrs(name, addresses)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logs_end_is_told_by_lines_and_then_by_characters() {
        let log = (1..=10)
            .map(|line| format!("2026-12-01T00:00:00.1234567Z line {line}\n"))
            .collect::<String>();
        assert_eq!(
            tail(&log, 2),
            ("line 9\nline 10".to_owned(), true),
            "without the moment each was stamped with"
        );
        assert_eq!(tail("one\ntwo", 2), ("one\ntwo".to_owned(), false));
        let (long, cut) = tail(&"é".repeat(LOG_CHARS + 5), 1);
        assert_eq!((long.chars().count(), cut), (LOG_CHARS, true));
        let leaking = "token ghp_0123456789abcdefghijABCDEFGHIJ012345\u{1b}[31m end";
        assert_eq!(tail(leaking, 5).0, "token [credential withheld] end");
        // A log cut partway through a line tells nothing of that line.
        let token = "ghp_0123456789abcdefghijABCDEFGHIJ012345";
        let split = format!("{token}{}\nthe end", "x".repeat(CLEANED_BYTES - 20));
        assert_eq!(tail(&split, 5), ("the end".to_owned(), true));
    }

    #[test]
    fn a_log_is_followed_only_where_its_host_keeps_logs() {
        let github = ForgeHost::github();
        let own = ForgeHost::parse("ghe.example.test").unwrap();
        for (host, url, followed) in [
            (
                &github,
                "https://productionresults.blob.core.windows.net/x?sig=1",
                true,
            ),
            (
                &github,
                "https://results-receiver.actions.githubusercontent.com/x",
                true,
            ),
            (&github, "https://evil.example/x", false),
            (&github, "http://a.blob.core.windows.net/x", false),
            (&github, "https://u:p@a.blob.core.windows.net/x", false),
            (&own, "https://storage.example.test/x", true),
            (&own, "http://storage.example.test/x", false),
        ] {
            assert_eq!(
                keeps_logs(host, &Url::parse(url).unwrap()),
                followed,
                "{url}"
            );
        }
    }

    /// Only what anybody on the internet reaches is public, however an address
    /// is written.
    #[test]
    fn an_address_of_this_network_is_public_in_no_spelling() {
        for private in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::a00:1",
            "2002:a00:1::",
            "2001:db8::1",
        ] {
            assert!(!is_public(private.parse().unwrap()), "{private}");
        }
        for public in ["140.82.112.3", "2606:50c0:8000::153", "64:ff9b::8c52:7003"] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
    }

    /// A host that sends whoever asks for a log somewhere only this Server
    /// reaches is not followed there; on itself, and on the internet, it is.
    #[tokio::test]
    async fn a_hosts_log_is_followed_to_no_private_network() {
        let directory = tempfile::tempdir().unwrap();
        let forge = Forge::new(
            crate::forge::ForgeAccess::default(),
            crate::clock::ServerClock::default(),
            directory.path(),
            Default::default,
        );
        let own = ForgeHost::parse("ghe.example.test").unwrap();
        for (url, followed) in [
            ("https://127.0.0.1/log", false),
            ("https://localhost/log", false),
            ("https://[::1]:8443/log", false),
            ("https://169.254.169.254/latest/meta-data", false),
            ("https://192.168.0.10/log", false),
            ("https://[::ffff:10.0.0.1]/log", false),
            ("https://ghe.example.test:8443/log", false),
            ("https://ghe.example.test/log", true),
            ("https://140.82.112.3/log", true),
        ] {
            let client = forge
                .client_for_log(&own, &Url::parse(url).unwrap())
                .await
                .unwrap();
            assert_eq!(client.is_some(), followed, "{url}");
        }
    }

    /// Serves whatever asks at the address it answers with `said`.
    async fn saying(said: &'static str) -> std::net::SocketAddr {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.read(&mut [0; 4096]).await;
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{said}",
                    said.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        address
    }

    /// A proxy looks a name up for itself, so one the system names is handed
    /// none that was found to be public here.
    #[tokio::test]
    async fn a_log_kept_elsewhere_is_fetched_past_any_proxy() {
        let kept = saying("the log").await;
        let proxy = saying("the proxy's").await;
        let proxied = reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            .proxy(reqwest::Proxy::all(format!("http://{proxy}")).unwrap());
        let client = reaching_only(proxied, "logs.example.test", &[kept])
            .build()
            .unwrap();
        let url = format!("http://logs.example.test:{}/log", kept.port());
        let said = client.get(url).send().await.unwrap().text().await.unwrap();
        assert_eq!(said, "the log");
    }
}
