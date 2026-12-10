//! How pull requests stand, as each Server that reaches them last read them: their checks, their review and whether
//! they merge, whichever surface shows them — a pull request an issue names, one a Session links.
//!
//! A surface says which it shows with [`PullRequestStatuses::read`] as it reads what names them, and not as it draws:
//! one ask is made for each such reading, and how long what it answers stands is the Server's to say, which keeps it
//! and asks its Forge again only once it has lapsed. What was read is shown until it is read again, and an older answer
//! never takes a newer one's place.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use shaman_protocol::{
    ForgeErrorKind, Outlook, PullRequestChecksState, PullRequestRef, PullRequestSnapshot,
    PullRequestStatuses as ReadStatuses,
};

use crate::status::StatusRole;

/// How many pull requests' statuses are held to be shown again.
const STATUSES_KEPT: usize = 512;

/// One ask of the Server `origin` names: how each of `pull_requests` stands (`POST /v1/pull-requests/statuses`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PullRequestStatusesAsk {
    /// Which ask this is, the later the higher, which its answer carries back.
    pub id: u64,
    pub origin: Outlook,
    pub pull_requests: Vec<PullRequestRef>,
}

/// What the ask numbered `id` came to, or the Server's words where it came to nothing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PullRequestStatusesAnswer {
    pub id: u64,
    pub result: Result<ReadStatuses, String>,
}

#[derive(Clone, Debug)]
struct Held {
    /// The ask that answered it.
    read: u64,
    snapshot: PullRequestSnapshot,
}

/// The statuses held, and what is being asked of them.
#[derive(Clone, Debug, Default)]
pub struct PullRequestStatuses {
    asked: u64,
    asks: Vec<PullRequestStatusesAsk>,
    pending: BTreeMap<u64, (Outlook, BTreeSet<PullRequestRef>)>,
    held: HashMap<(Outlook, PullRequestRef), Held>,
}

impl PullRequestStatuses {
    /// Asks `origin`'s Server how each of `pull_requests` stands, unless it is already being asked of them all.
    pub fn read(
        &mut self,
        origin: &Outlook,
        pull_requests: impl IntoIterator<Item = PullRequestRef>,
    ) {
        let wanted = pull_requests
            .into_iter()
            .filter_map(|pull_request| pull_request.normalized())
            .collect::<BTreeSet<_>>();
        let under_way = self
            .pending
            .values()
            .any(|(asked, of)| asked == origin && wanted.is_subset(of));
        if wanted.is_empty() || under_way {
            return;
        }
        self.asked += 1;
        self.asks.push(PullRequestStatusesAsk {
            id: self.asked,
            origin: origin.clone(),
            pull_requests: wanted.iter().cloned().collect(),
        });
        self.pending.insert(self.asked, (origin.clone(), wanted));
    }

    pub fn take_asks(&mut self) -> Vec<PullRequestStatusesAsk> {
        std::mem::take(&mut self.asks)
    }

    /// Takes in what a Server answered. What was last read of a pull request stands through whatever kept it from being
    /// read again — its Server not answering, one too old to be asked among them, or its Forge not just then — and goes
    /// only once its Forge says there is no such pull request.
    pub fn take_answer(&mut self, answer: PullRequestStatusesAnswer) {
        let Some((origin, asked)) = self.pending.remove(&answer.id) else {
            return;
        };
        let Ok(read) = answer.result else {
            return;
        };
        for status in read.statuses {
            let Some(pull_request) = status
                .pull_request
                .normalized()
                .filter(|pull_request| asked.contains(pull_request))
            else {
                continue;
            };
            let at = (origin.clone(), pull_request);
            if self.held.get(&at).is_some_and(|held| held.read > answer.id) {
                continue;
            }
            match status.snapshot {
                Some(snapshot) => {
                    self.held.insert(
                        at,
                        Held {
                            read: answer.id,
                            snapshot,
                        },
                    );
                }
                None => {
                    if status.problem.as_deref() == Some(&ForgeErrorKind::NotFound) {
                        self.held.remove(&at);
                    }
                }
            }
        }
        while self.held.len() > STATUSES_KEPT {
            let Some(oldest) = self
                .held
                .iter()
                .min_by_key(|(at, held)| (held.read, (*at).clone()))
                .map(|(at, _)| at.clone())
            else {
                return;
            };
            self.held.remove(&oldest);
        }
    }

    /// How `pull_request` stands as `origin`'s Server last read it, where it has.
    pub fn of(
        &self,
        origin: &Outlook,
        pull_request: &PullRequestRef,
    ) -> Option<&PullRequestSnapshot> {
        self.held
            .get(&(origin.clone(), pull_request.normalized()?))
            .map(|held| &held.snapshot)
    }

    /// Forgets what was read through a Server `kept` does not pick out, as one no longer paired.
    pub fn keep_origins(&mut self, kept: impl Fn(&Outlook) -> bool) {
        self.held.retain(|(origin, _), _| kept(origin));
        self.pending.retain(|_, (origin, _)| kept(origin));
    }

    /// The run carrying out what was asked ended, and with it every answer still owed. What was read stays.
    pub fn note_run_ended(&mut self) {
        self.asks.clear();
        self.pending.clear();
    }
}

/// How a pull request's checks stand, in words and the role they are said in; nothing where it has none, or where a
/// side newer than this one says something this build does not know.
pub const fn checks_words(checks: PullRequestChecksState) -> Option<(&'static str, StatusRole)> {
    match checks {
        PullRequestChecksState::Success => Some(("checks passing", StatusRole::Success)),
        PullRequestChecksState::Failure => Some(("checks failing", StatusRole::Error)),
        PullRequestChecksState::Pending => Some(("checks running", StatusRole::Warning)),
        PullRequestChecksState::None | PullRequestChecksState::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{
        ForgeKind, PullRequestMergeability, PullRequestReviewDecision, PullRequestState,
        PullRequestStatus, SessionTimestamp,
    };

    use super::*;

    fn pull_request(number: u64) -> PullRequestRef {
        PullRequestRef {
            forge: ForgeKind::GitHub,
            host: "github.com".to_owned(),
            repository: "acme/widgets".to_owned(),
            number,
        }
    }

    fn status(number: u64, checks: Option<PullRequestChecksState>) -> PullRequestStatus {
        PullRequestStatus {
            pull_request: pull_request(number),
            url: None,
            checks: None,
            problem: checks.is_none().then(|| Box::new(ForgeErrorKind::NotFound)),
            snapshot: checks.map(|checks_state| PullRequestSnapshot {
                state: PullRequestState::Open,
                is_draft: false,
                title: String::new(),
                head_branch: "topic".to_owned(),
                base_branch: "main".to_owned(),
                author: None,
                checks_state,
                review_decision: PullRequestReviewDecision::None,
                mergeability: PullRequestMergeability::Unknown,
                additions: 0,
                deletions: 0,
                changed_files: 0,
                updated_at: SessionTimestamp(1),
                synced_at: SessionTimestamp(1),
            }),
        }
    }

    fn answer(id: u64, statuses: Vec<PullRequestStatus>) -> PullRequestStatusesAnswer {
        PullRequestStatusesAnswer {
            id,
            result: Ok(ReadStatuses { statuses }),
        }
    }

    fn checks(held: &PullRequestStatuses, number: u64) -> Option<PullRequestChecksState> {
        held.of(&Outlook::Local, &pull_request(number))
            .map(|snapshot| snapshot.checks_state)
    }

    #[test]
    fn one_ask_reads_them_all_and_a_late_answer_never_takes_a_newer_ones_place() {
        let mut held = PullRequestStatuses::default();
        let mut shouted = pull_request(1);
        shouted.repository = "Acme/Widgets".to_owned();
        held.read(&Outlook::Local, [pull_request(2), shouted, pull_request(1)]);
        held.read(&Outlook::Local, [pull_request(1)]);
        let [first] = held.take_asks().try_into().expect("one ask");
        assert_eq!(first.pull_requests, [pull_request(1), pull_request(2)]);
        held.read(&Outlook::Local, [pull_request(1), pull_request(3)]);
        let [second] = held.take_asks().try_into().expect("another is asked of");
        held.take_answer(answer(
            second.id,
            vec![status(1, Some(PullRequestChecksState::Failure))],
        ));
        held.take_answer(answer(
            first.id,
            vec![
                status(1, Some(PullRequestChecksState::Pending)),
                status(2, Some(PullRequestChecksState::Success)),
                status(9, Some(PullRequestChecksState::Success)),
            ],
        ));
        assert_eq!(checks(&held, 1), Some(PullRequestChecksState::Failure));
        assert_eq!(checks(&held, 2), Some(PullRequestChecksState::Success));
        assert_eq!(checks(&held, 9), None, "nobody asked of it");
    }

    #[test]
    fn what_was_read_stands_through_a_failure_and_goes_once_it_cannot_be_read() {
        let mut held = PullRequestStatuses::default();
        let read = |held: &mut PullRequestStatuses| {
            held.read(&Outlook::Local, [pull_request(1)]);
            held.take_asks().remove(0).id
        };
        let id = read(&mut held);
        held.take_answer(answer(
            id,
            vec![status(1, Some(PullRequestChecksState::Success))],
        ));
        let id = read(&mut held);
        held.take_answer(PullRequestStatusesAnswer {
            id,
            result: Err("no such route".to_owned()),
        });
        assert_eq!(checks(&held, 1), Some(PullRequestChecksState::Success));
        // An ask the ended run owed is asked again, and its late answer is nothing.
        let owed = read(&mut held);
        held.note_run_ended();
        let id = read(&mut held);
        assert_ne!(owed, id);
        held.take_answer(answer(id, vec![status(1, None)]));
        held.take_answer(answer(
            owed,
            vec![status(1, Some(PullRequestChecksState::Success))],
        ));
        assert_eq!(checks(&held, 1), None);
    }

    #[test]
    fn one_that_could_not_be_read_just_then_is_shown_as_it_last_was() {
        let mut held = PullRequestStatuses::default();
        let reads = |held: &mut PullRequestStatuses, status| {
            held.read(&Outlook::Local, [pull_request(1)]);
            let id = held.take_asks().remove(0).id;
            held.take_answer(answer(id, vec![status]));
        };
        reads(&mut held, status(1, Some(PullRequestChecksState::Pending)));
        for problem in [
            ForgeErrorKind::UpstreamUnavailable,
            ForgeErrorKind::RateLimited {
                retry_at: None,
                secondary: false,
            },
        ] {
            let mut failed = status(1, None);
            failed.problem = Some(Box::new(problem));
            reads(&mut held, failed);
            assert_eq!(checks(&held, 1), Some(PullRequestChecksState::Pending));
        }
        // What was running is read again, and said as it came to stand.
        reads(&mut held, status(1, Some(PullRequestChecksState::Success)));
        assert_eq!(checks(&held, 1), Some(PullRequestChecksState::Success));
    }

    #[test]
    fn checks_are_said_only_where_there_are_any_this_build_knows() {
        use PullRequestChecksState as Checks;
        let words = |checks| checks_words(checks).map(|(words, _)| words);
        assert_eq!(words(Checks::Success), Some("checks passing"));
        assert_eq!(words(Checks::Failure), Some("checks failing"));
        assert_eq!(words(Checks::Pending), Some("checks running"));
        assert_eq!(words(Checks::None), None);
        assert_eq!(words(Checks::Unknown), None);
    }
}
