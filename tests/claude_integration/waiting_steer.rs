//! A steer its Provider has not taken when the Turn it was to steer settles
//! (#811, ADR 0087) cannot be held waiting under a scripted Claude, so none
//! of the cases in [`crate::support::waiting_steer`] runs here; the Codex and
//! Copilot suites run every one, and the store's own tests hold the rule with
//! no Provider at all (`src/sessions/waiting_steers_tests.rs`). What a
//! scripted Claude cannot reach, read from the adapter:
//!
//! - **A steer its Provider refused.** The adapter records a steer delivered
//!   as soon as it is written to the running loop's stdin (`steer_turn` in
//!   `src/provider/claude/session.rs`), so nothing the CLI later says of it
//!   refuses it. The adapter itself refuses one only where it binds a Skill
//!   Invocation, which admission and promotion already refuse a steer to
//!   Claude; where its stdin write fails, which is the connection lost; and
//!   where no loop is running, which while Shaman's Turn works is only the
//!   instant between the CLI's `result` and Shaman reading it, a race no
//!   script holds open. So the refused, several-waiting, refused-again,
//!   interrupted, lost-connection and taken-back cases have nothing to wait.
//! - **A steer waiting through a Provider's start.** The adapter's start
//!   writes the Prompt to the loop's stdin and asks the CLI nothing it must
//!   answer, but for a change of permission mode, so no start is left
//!   unanswered for a steer to be sent beneath it: one sent as the Turn
//!   begins is written at once, and stands in that Turn as any steer does.
