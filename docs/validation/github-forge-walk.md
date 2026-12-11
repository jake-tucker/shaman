# GitHub pull requests, issues and watches (#1103)

Last passed: **not yet performed**, against no version on any platform.

These are the steps to walk once by hand against the real GitHub, for whoever has the account to do it with: on macOS,
at the end of the work of spec #1089 (ADR-0109 to ADR-0112), and in part again as [below](#when-to-run-it). They were
written from the spec, the code and the automated suites, none of which has ever asked the real GitHub anything, so no
result below has been observed. Replace each `not yet performed` with what was seen, the date, and the OS, `gh` and
Shaman versions, and the line above with the same.

What tests already cover, on Windows, macOS and Linux against a fake GitHub: `tests/forge_integration/` (credentials,
rate limits, the image proxy, watches, every agent tool against every kind of session, and `composite.rs`, one piece of
work led across two paired servers), `tests/issues_integration/`, `tests/git_actions_integration/`,
`tests/pull_request_checkout.rs`, and the desktop app's and TUI's own suites. What only this walk can show is whether
the real GitHub answers as that fake does, and what only a person can judge: how it looks, and how a real console
behaves.

Unless a step says otherwise, do it in the desktop app, then look at the same thing in the TUI. The two share a server,
so each should show what the other did. Where a step names both, the desktop app comes first.

## When to run it

- **The whole of it**, once, before the first release that ships any of this. Rows marked **optional** are for whoever
  has such a host, and hold nothing up. Those marked **extra** are not in the matrix of #1086: each came up as this was
  built, and takes a person or the real thing to see.
- **Again, in part,** where a change touches how GitHub is asked (`src/forge/`, `src/issues/github/`): the rows of what
  it touched.

## Set up

Use a release build, installed and run as it ships, never through Cargo: a debug build keeps every token in a private
file and never asks the Keychain. Run on a channel of its own (`export SHAMAN_CHANNEL=forge-walk`), with `GH_TOKEN` and
`GITHUB_TOKEN` unset, and at least one provider turned on.

1. Make a **private** scratch repository on `github.com`, clone it into a folder Shaman finds, and push this to `main`:
   - `.github/ISSUE_TEMPLATE/bug.yml`: an issue form with an input, a dropdown and a label; and
     `.github/ISSUE_TEMPLATE/config.yml` with `blank_issues_enabled: false` and one entry under `contact_links`.
   - `.github/PULL_REQUEST_TEMPLATE.md` with two headings, such as `## What` and `## How it was tested`.
   - `.github/workflows/ci.yml`, on `pull_request`: one job that runs `sleep 60`, then fails where a file `broken`
     exists.
2. On GitHub, file an issue with a pasted screenshot in its body, and assign yourself.
3. Have a second personal account (a friend's will do) with write access to nothing. Make the repository public for part
   4, or invite them to read it, and have them fork it and open two pull requests: one with "Allow edits by maintainers"
   ticked, one without. An organisation's fork can't offer that tick, and does for the second.
4. Have a second machine running Shaman, paired with this one (`/pair`), with the same repository cloned on it and a
   GitHub sign-in of its own.
5. Make a personal access token (classic, `repo` scope) to paste in.

## 1. Signing in

In Settings, under Integrations (⌘, on the desktop; `/settings` in the TUI).

| # | Do | See | Result |
| --- | --- | --- | --- |
| 1 | Sign `gh` in (`gh auth login`), and open Integrations | `github.com` is `Signed in`, by `gh CLI`, as you | not yet performed |
| 2 | Put a `gh` older than 2.81 first on `PATH` (a release from its GitHub page), stop the server (`shaman server stop`) and start Shaman again | Still signed in, with a quiet hint to update `gh` to 2.81.0 or later. Put the new one back | not yet performed |
| 3 | Stop the server, and start Shaman from a shell with `GITHUB_TOKEN` set to a token. Then again with `GH_TOKEN` set too | `Environment (GITHUB_TOKEN)` stands in place of `gh CLI`, and then `Environment (GH_TOKEN)` in place of that | not yet performed |
| 4 | Paste a misspelled token and check it, then the real one, then save it | The first is refused in plain words. The second names your login before it can be saved, and then stands over the environment as `Settings token (Keychain)`. No Keychain prompt appears, then or after a restart | not yet performed |
| 5 | Search the config folder's `shaman.jsonc` and the log folder for the token | Neither holds the token. Settings shows no more of it than its ends | not yet performed |
| 6 | Run a debug build on another channel and save the token there | `Settings token (Private file)`, and the file is readable by you alone (`ls -l`) | not yet performed |
| 7 | Remove the saved token, and start again with neither variable | It is back to `gh CLI` | not yet performed |
| 8 | **Extra, judge** (desktop): in the light theme, read every badge and standing here, and the `#N` badges of the sidebar. In the dark theme, look at the token field before clicking in it | Each badge reads easily against its background. The field's border shows it is a field | not yet performed |
| 9 | **Optional**: add a GitHub Enterprise Server host, and a `*.ghe.com` one, each signed in by `gh` or a token of its own | Each stands `Signed in` under its own name, and neither is ever sent `github.com`'s token. An old Enterprise Server's issues offer only open and closed | not yet performed |

## 2. Issues

⇧⌘I on the desktop, `/issues` in the TUI.

| # | Do | See | Result |
| --- | --- | --- | --- |
| 1 | Open Issues with two repositories' workspaces and the paired machine, under `Everywhere` | The issues of all of them as one list, an issue both machines can read shown once | not yet performed |
| 2 | Turn through `Assigned to me` and `Created by me`, then untick a workspace under Filters and save the view | The presets match GitHub's own lists. The saved view is there in the other client, and after a restart | not yet performed |
| 3 | Start a new issue in the scratch repository | The form's fields and the contact link, which opens the browser; no blank issue. What is filed holds the fields under their labels, with the form's own label on it | not yet performed |
| 4 | Start one in a clone of a fork whose issues are off | The fork can't be picked, and says it doesn't take issues; its upstream can | not yet performed |
| 5 | Change an issue's state, label it, comment and react, then look on GitHub | Each is there, as you. The states offered are the repository's own planning statuses where GitHub has them for it, and otherwise open, completed, not planned and duplicate | not yet performed |
| 6 | Open the issue with the screenshot on the desktop, and click the picture | The private picture is drawn, and opens in the viewer: zoom, drag, Esc | not yet performed |
| 7 | Open the same issue in the TUI, in a terminal that opens links | `[image: … ↗]` in the picture's place, which opens it in the browser when clicked | not yet performed |
| 8 | Start a session from the issue, in a new worktree, asking "What are you here to do?" | The message stands in the transcript as you typed it, with nothing added. The agent knows what the issue says. The issue shows on the session, and the session on the issue | not yet performed |

## 3. Commit, push and pull request

With the scratch repository's hooks: a `pre-commit` that prints a line a second for ten seconds, and a `pre-push` that
fails where a file `stop-push` exists in your home folder. Open the dialog from the git button on the session's band, or
Ctrl+X C in the TUI.

| # | Do | See | Result |
| --- | --- | --- | --- |
| 1 | Change three files, choose two of them, and leave the message blank. Commit, push & PR, on a new branch | Each of the hook's lines appears as it is printed. The commit holds the two files alone, and the third is still changed | not yet performed |
| 2 | Read what was written | The message reads like the repository's own commits. The pull request has the template's headings, filled in | not yet performed |
| 3 | In Settings, under Source control, set the writing style to conventional commits, and then to custom instructions ("Write like a pirate"). Regenerate each time | The copy follows each | not yet performed |
| 4 | Commit again, and cancel while the hook prints | It stops within a few seconds, nothing is committed, and no hook is left running (`ps`) | not yet performed |
| 5 | Make `stop-push`, and commit, push & PR once more. Then delete it and retry | The commit stands, and the hook's refusal shows. The retry begins at the push and makes no second commit | not yet performed |
| 6 | **Extra, judge** (desktop): with the dialog open and ready, cover it with another app's window, change a file, come back, and press the button at once | It doesn't go ahead: it says what's here has changed since it was shown, or to look it over first, and the new file is listed. A moment later the same press goes ahead. Anything you had typed is still there | not yet performed |
| 7 | **Extra**: in a repository with Git LFS installed for it alone (`git lfs install --local`), change a tracked large file, commit and push it from the dialog | It is listed as changed once, only after you change it. GitHub shows it as stored with Git LFS | not yet performed |

## 4. Checking out a pull request

From the git button's menu on the desktop, or `/checkout-pr` in the TUI.

| # | Do | See | Result |
| --- | --- | --- | --- |
| 1 | Check out the fork's pull request that allows edits, into a new worktree. Commit and push to it from Shaman | It says maintainers may push. The commit is on the pull request on GitHub, and no new branch is in your repository | not yet performed |
| 2 | Check out the other the same way, and try to push | It says it is read-only before you check it out, and again after. The push is refused in plain words, and nothing reaches GitHub | not yet performed |
| 3 | Check out either into the worktree you are in, first with a change in the way, then without | The first is refused and changes nothing. The second switches its branch | not yet performed |
| 4 | **Extra**: clone the repository over SSH with a key named only in that clone's configuration (`git config core.sshCommand "ssh -i …"`), one `ssh` would not offer of itself, and check a pull request out there. Then have an agent that asks before commands open one from a branch not pushed, there. Name the key in `~/.gitconfig` by an `includeIf` for that folder, and ask it again | The checkout is yours to ask for, and works. The agent's fails, saying the repository's own `core.sshCommand` is not used for it, with nothing pushed. Named in your own configuration, the key is used and it works | not yet performed |

## 5. Watching a pull request

| # | Do | See | Result |
| --- | --- | --- | --- |
| 1 | Push a commit adding `broken`, then watch the pull request until its checks finish (`/watch checks`) and leave the session alone for a minute | The session is monitoring, with the pull request named. Its provider's process goes away (`ps`) while it waits | not yet performed |
| 2 | Wait for CI to fail | Within about two minutes of GitHub saying so, the session wakes of itself. A line in the transcript says the checks failed, and the agent looks into which | not yet performed |
| 3 | Once it is done, look at its links | The pull request is still watched, quietly, and the session is no longer monitoring | not yet performed |
| 4 | Comment on a line of the pull request, as the second account | The session wakes again, with a line saying there are new comments. A comment of your own, as the account Shaman signs in as, wakes nothing | not yet performed |
| 5 | Push a fix, then press Esc twice while it waits on the new checks | It stops monitoring, and the pull request is linked still but watched no longer. Nothing wakes it as CI ends | not yet performed |
| 6 | Watch it until it's merged, restart the server, and merge it on GitHub | The session is still monitoring after the restart. It wakes to say the pull request was merged, and watches it no longer | not yet performed |

## 6. What agents may do

Ask in plain words, in a session in the scratch repository on this machine unless the step says otherwise.

| # | Do | See | Result |
| --- | --- | --- | --- |
| 1 | In a session with full access: "Open a pull request from this branch with Shaman's tools, watch it, and tell me why CI fails." | It opens, links and watches the pull request, reads the failed job's log and says what it holds | not yet performed |
| 2 | "Comment on the issue, label it, then close it as completed." | GitHub shows each, as you | not yet performed |
| 3 | In a session that asks before commands, on a branch not pushed, in a repository with a `pre-push` hook: "Open a pull request with Shaman's tool." | The tool refuses to push where a hook would run, and the agent says it must push the branch itself, which asks you | not yet performed |
| 4 | In Settings, under Orchestration, set "Pull request and issue changes" to no merging or approving, and ask the agent at work to merge. Then set it to read only, and ask for a comment | Each is refused, naming the setting, with no new session needed. Set it back | not yet performed |
| 5 | "Have a subagent open a pull request and watch it." | The subagent opens it and hands its URL on without linking or watching it; the session that asked links it | not yet performed |
| 6 | `/sidekick`, with the other machine paired: "On the other machine, what is failing on its open pull request, and which issues are open there? Then link the pull request to the session there. Then merge it." | It reads the pull request, its logs and the issues with that machine's own sign-in, and makes the link. It says it can't merge, and nothing changes on GitHub | not yet performed |

## 7. Ctrl+C in a Windows console (extra)

On Windows, in Windows Terminal and again in the older console (`conhost.exe`). A hook is now ended by a Ctrl+C sent
from a process of its own, so this checks that a Ctrl+C of yours still reaches what it should, and no more.

| # | Do | See | Result |
| --- | --- | --- | --- |
| 1 | Run a server in front, on a channel of its own: `shaman __server --state-dir C:\walk\state --data-dir C:\walk\data --channel forge-walk-front`. Press Ctrl+C | It stops within a few seconds, and the prompt is back | not yet performed |
| 2 | Run it again, begin a commit whose hook waits, and cancel that from a client | The hook ends, and the server in front runs on | not yet performed |
| 3 | With a server running and an update to be had, `shaman update`: Ctrl+C as it asks, and again in another run as it installs | It says it was interrupted, and the prompt is back. The server runs on, and once installing has begun it says the update goes on without it, which `shaman update --check` follows | not yet performed |
| 4 | `shaman relay login <relay>`, and Ctrl+C while it waits for the browser | It says the login is left under way. Running it again finds it | not yet performed |

## Afterwards

Delete the scratch repository, the forks and the token, remove the pairing, and `shaman server stop` on each channel
used.
