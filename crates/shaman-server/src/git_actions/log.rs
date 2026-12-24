//! What a stacked git action has told of itself, kept in memory so whoever
//! follows it — or comes back to it — hears all of it in order. Every phase
//! and hook is kept; of what the hooks wrote, the last [`OUTPUT_LINES`] lines
//! and [`OUTPUT_BYTES`] bytes are, older lines let go of as new ones come. A
//! follower too slow to hear a line before it goes misses that line and
//! nothing else, and holds the action up never.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use tokio::sync::watch;

use crate::{
    clock::ServerClock,
    protocol::{GitActionEvent, GitActionEventKind},
};

/// How many lines hooks wrote are kept.
pub(crate) const OUTPUT_LINES: usize = 512;
/// How many bytes of them are.
pub(crate) const OUTPUT_BYTES: usize = 256 * 1024;

pub(crate) struct ActionLog {
    kept: Mutex<Told>,
    /// The number of the last event told, for a follower to wait on.
    last: watch::Sender<u64>,
    clock: ServerClock,
}

#[derive(Default)]
struct Told {
    events: VecDeque<GitActionEvent>,
    last: u64,
    output_lines: usize,
    output_bytes: usize,
    ended: bool,
}

/// How many bytes `event` counts against what is kept of hooks' output, where
/// it is any.
fn output_bytes(event: &GitActionEventKind) -> Option<usize> {
    match event {
        GitActionEventKind::HookOutput { text, .. } => Some(text.len()),
        _ => None,
    }
}

impl ActionLog {
    pub(crate) fn new(clock: ServerClock) -> Arc<Self> {
        Arc::new(Self {
            kept: Mutex::default(),
            last: watch::Sender::new(0),
            clock,
        })
    }

    fn kept(&self) -> MutexGuard<'_, Told> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells `event`, unless the action has told its last.
    pub(crate) fn tell(&self, event: GitActionEventKind) {
        let last = {
            let mut kept = self.kept();
            if kept.ended {
                return;
            }
            kept.last += 1;
            kept.ended = event.ends();
            if let Some(bytes) = output_bytes(&event) {
                kept.output_lines += 1;
                kept.output_bytes += bytes;
            }
            let seq = kept.last;
            kept.events.push_back(GitActionEvent {
                seq,
                at: self.clock.now(),
                event,
            });
            while kept.output_lines > OUTPUT_LINES || kept.output_bytes > OUTPUT_BYTES {
                let oldest = kept
                    .events
                    .iter()
                    .enumerate()
                    .find_map(|(at, kept)| Some((at, output_bytes(&kept.event)?)));
                let Some((at, bytes)) = oldest else { break };
                kept.events.remove(at);
                kept.output_lines -= 1;
                kept.output_bytes -= bytes;
            }
            seq
        };
        self.last.send_replace(last);
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.kept().ended
    }

    /// Everything still kept past the event numbered `after`, and whatever is
    /// told from then on.
    pub(crate) fn follow(self: &Arc<Self>, after: u64) -> Follower {
        Follower {
            told: self.last.subscribe(),
            log: self.clone(),
            after,
            heard: VecDeque::new(),
        }
    }
}

/// One follower of an action's events.
pub(crate) struct Follower {
    log: Arc<ActionLog>,
    told: watch::Receiver<u64>,
    after: u64,
    heard: VecDeque<GitActionEvent>,
}

impl Follower {
    /// The next event, or none once the action's last has been heard.
    pub(crate) async fn next(&mut self) -> Option<GitActionEvent> {
        loop {
            if let Some(event) = self.heard.pop_front() {
                self.after = event.seq;
                return Some(event);
            }
            self.told.borrow_and_update();
            let ended = {
                let kept = self.log.kept();
                let from = kept.events.partition_point(|event| event.seq <= self.after);
                self.heard.extend(kept.events.range(from..).cloned());
                kept.ended
            };
            if self.heard.is_empty() && (ended || self.told.changed().await.is_err()) {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{GitActionOutcome, GitActionPhase, GitHookStream};

    fn line(text: impl Into<String>) -> GitActionEventKind {
        GitActionEventKind::HookOutput {
            stream: GitHookStream::Stderr,
            text: text.into(),
        }
    }

    fn phase(phase: GitActionPhase) -> GitActionEventKind {
        GitActionEventKind::PhaseStarted { phase }
    }

    fn ended() -> GitActionEventKind {
        GitActionEventKind::ActionFinished {
            outcome: Box::new(GitActionOutcome {
                branch: None,
                commit: None,
                push: None,
                pr: None,
                failed_phase: None,
                error: None,
            }),
        }
    }

    async fn heard(log: &Arc<ActionLog>, after: u64) -> Vec<GitActionEvent> {
        let mut follower = log.follow(after);
        let mut heard = Vec::new();
        while let Some(event) = follower.next().await {
            heard.push(event);
        }
        heard
    }

    #[tokio::test]
    async fn the_oldest_output_goes_first_and_every_phase_stays() {
        let log = ActionLog::new(ServerClock::default());
        log.tell(phase(GitActionPhase::Commit));
        for number in 0..OUTPUT_LINES + 10 {
            log.tell(line(number.to_string()));
        }
        log.tell(phase(GitActionPhase::Push));
        log.tell(ended());
        log.tell(line("told after the last"));

        let events = heard(&log, 0).await;
        assert_eq!(events.len(), OUTPUT_LINES + 3);
        assert_eq!(events[0].event, phase(GitActionPhase::Commit));
        assert_eq!(events[0].seq, 1);
        assert_eq!(events[1].event, line("10"));
        assert_eq!(events[1].seq, 12, "what was let go of leaves its number");
        assert!(events.last().unwrap().event.ends());
        assert!(log.has_ended());
        let last = events.last().unwrap().seq;
        assert_eq!(heard(&log, last - 1).await.len(), 1);
        assert_eq!(heard(&log, last).await, []);
    }

    #[tokio::test]
    async fn output_is_held_to_its_bytes_however_few_its_lines() {
        let log = ActionLog::new(ServerClock::default());
        for _ in 0..40 {
            log.tell(line("x".repeat(8 * 1024)));
        }
        log.tell(ended());
        let events = heard(&log, 0).await;
        assert_eq!(events.len(), OUTPUT_BYTES / (8 * 1024) + 1);
    }

    #[tokio::test]
    async fn a_follower_hears_what_is_told_as_it_waits() {
        let log = ActionLog::new(ServerClock::default());
        let mut follower = log.follow(0);
        let telling = log.clone();
        let heard = tokio::spawn(async move {
            let first = follower.next().await.unwrap();
            telling.tell(ended());
            (first, follower.next().await.unwrap(), follower.next().await)
        });
        tokio::task::yield_now().await;
        log.tell(line("one"));
        let (first, last, after) = heard.await.unwrap();
        assert_eq!(first.event, line("one"));
        assert!(last.event.ends());
        assert_eq!(after, None);
    }
}
