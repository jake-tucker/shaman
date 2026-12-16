# Notify the delegating agent when a brokered subagent goes quiet

A deadlocked test can keep a turn open indefinitely, so the Subagent Report that would wake the delegating agent under ADR-0035 may never come. After five minutes without observable output by default, Shaman sends a Subagent Inactivity Notice. A quiet build can look just like a deadlock, so the agent decides whether to investigate, wait or stop the work. A process that keeps printing output can escape notice.

Follow ADR-0035's delivery rules across providers for local and remote brokered subagents at every depth. Wake the agent that delegated the work into a continuation if idle, or steer its active turn where supported. An ancestor other than the original parent may have resumed the subagent and be the one expecting its result. Native subagents remain under their provider's supervision.

## When to notify

Measure silence from the start of the open turn or its latest observable output, using the same evidence Shaman already records for the turn. Repeat once per interval while silence continues and give the total time quiet. Suspend the clock during known waits for an approval, a questionnaire or the subagent's own subagents. Start a fresh interval when the wait clears. Each delegating agent supervises its own work so one quiet leaf need not wake the whole tree.

An open `wait_subagents` call with no other activity is a known wait. A provider can run a native subagent alongside a command. An active native subagent alone gives Shaman no evidence that the caller is blocked waiting for it.

The Orchestration setting `broker.subagentInactivityTimeout` defaults to five minutes. A delegating agent expecting a long silent command can override it with `inactivity_timeout_seconds` on `spawn_subagent` or `send_to_subagent` and can adjust it during work without sending the subagent a message.

## What the agent learns

Identify the subagent and give elapsed time, time since output, the current command and how long it has run, and a short excerpt of the latest output where available. Give the same information through `read_subagent`. Describe the current activity. Apply existing redaction rules and include at most 500 characters of the command and the last 500 characters of available output. Exclude reasoning content.

Teach agents through the broker instructions to investigate silence, allow longer intervals for expected delays and consider intervening when repeated notices show no progress. The agent can inspect, steer, stop or allow more time.

## Who sets the interval

The user can turn notices off with `off`. Agents can choose a finite interval of at least 60 seconds. An override follows the work through its continuations. A resume takes the default unless given its own override, and queued work starts its clock only when it begins.

Supplying just the target and interval to `send_to_subagent` starts a fresh countdown without delivering a message, steering or resuming the subagent. Show the effective interval in `read_subagent`. Changing the default restarts countdowns using it immediately. Explicit overrides stand unless the user disables notices altogether.

## Avoiding redundant wakes

Combine notices due together for one agent and recheck them just before delivery. Drop obsolete notices when output resumes, work ends or a known wait begins. Never queue a history of missed intervals. Like Subagent Reports, notices add nothing to the transcript.

A blocked `wait_subagents` can return early with a notice, distinct from settlement or timeout. The work continues and the ordinary report is still owed.

Under ADR-0035 a continuation normally reports upstream on settlement. If A delegates to B and B delegates to C, each notice about C could otherwise wake both B and A. Suppress B's report only when its continuation succeeded solely to consider the notice and the underlying work continues. Preserve ordinary completion and failure reports.

## When the delegating agent has lost its provider process

A brokered subagent can outlive the delegating agent's provider process. Waiting for the next prompt could leave the work unsupervised indefinitely. For a due notice, try to resume the delegating agent from its stored conversation where supported. If unavailable, retain only the latest relevant notice for the next turn. Server restart follows ADR-0029. Rebuild supervision from surviving live work without persisting timers.

## Keep one countdown across connection changes

ADR-0095 left a delegating agent waiting silently through a broken connection. Restarting the countdown on every reconnect could do the same on a flaky connection. Keep the deadline across both loss and restoration of contact. If the remote is unreachable when a notice is due, say how long contact has been lost and that progress is unknown. The work stays open.

On reconnect, reconcile the remote's current state before delivery. If the work settled, discard the notice and deliver the ordinary report. If output occurred during the outage, calculate inactivity from the latest output. Otherwise keep the existing countdown, respecting known waits. Never replay missed notices.

For example, if output stops at noon, the connection drops at 12:04 and returns at 12:04:30 with no further output, the default notice is still due at 12:05. Output at 12:04:15 discovered on reconnect would instead move it to 12:09:15.

Extend the brokered reading and event routes additively under ADR-0078, preserving the pairing floor. Limit progress details to the owning peer's delegated work under its existing remote agent access. This grants no general session access. For peers unable to supply output evidence, give periodic notices saying progress is unknown.
