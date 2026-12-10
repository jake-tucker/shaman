//! Why a Server refused to promote a queued Prompt to steer ("Steer now"), in
//! the words a reader is shown beneath the queue it stays in.
//!
//! A Server carries a promotion out as the admission of a steer made at that
//! moment, with the checks an admission makes, so a promotion that fails one
//! is refused under the answer the admission would give: a Skill its
//! Provider takes in no steer, a Worktree recreated under a working Agent.
//! Those are said in the Server's words, as a refused admission is. The
//! refusals only a promotion meets are said in the Client's own.

use shaman_protocol::{SessionError, SessionErrorCode};

/// What the composer line says of `refusal`, the Server's answer to a
/// promotion this Client asked for. The Prompt stays queued whatever it
/// says.
pub fn promotion_refusal_text(refusal: &SessionError) -> String {
    match refusal.code {
        SessionErrorCode::CompactionInProgress => {
            "A compaction is running and takes no steer; the prompt stays queued".to_owned()
        }
        SessionErrorCode::PromptNotPending => {
            "That prompt is no longer waiting, so there is nothing to steer with".to_owned()
        }
        SessionErrorCode::PromptNotFound => "That prompt is no longer in this session".to_owned(),
        // Refused as its admission as a steer would be, so said as a refused
        // admission is.
        _ => refusal.message.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(code: SessionErrorCode, message: &str) -> SessionError {
        SessionError {
            issue: None,
            git_action: None,
            code,
            message: message.to_owned(),
            unreachable: None,
            identity_problem: None,
            forge: None,
        }
    }

    #[test]
    fn a_refusal_only_a_promotion_meets_is_said_in_the_clients_own_words() {
        for (code, words) in [
            (
                SessionErrorCode::CompactionInProgress,
                "A compaction is running",
            ),
            (SessionErrorCode::PromptNotPending, "no longer waiting"),
            (
                SessionErrorCode::PromptNotFound,
                "no longer in this session",
            ),
        ] {
            let said = promotion_refusal_text(&refused(
                code,
                "A Compaction is running, and its Turn takes no steer",
            ));
            assert!(said.contains(words), "{code:?}: {said}");
            assert!(
                !["Compaction", "Turn", "Prompt", "Session"]
                    .iter()
                    .any(|term| said.contains(term)),
                "a reader is shown no capitalised domain term: {said}"
            );
        }
    }

    #[test]
    fn a_refusal_an_admission_would_give_is_said_as_a_refused_admission_is() {
        for code in [
            SessionErrorCode::InvalidSkillInvocation,
            SessionErrorCode::InvalidWorkspace,
        ] {
            let message = "Claude does not support Skill Invocations for Steer Prompts; \
                           queue this Prompt instead";
            assert_eq!(promotion_refusal_text(&refused(code, message)), message);
        }
    }
}
