# Move the landing only by a deliberate choice

A client used to hold one outlook: the server it was looking into. It decided what the sidebar listed, which server the pickers and usage metrics asked, and where the next session began. Opening a session turned it, so with sessions on several machines `/new` began work wherever the reader had last looked. We removed the outlook. Each thing it decided now has its own answer, and none changes as a side effect of another.

- **The landing has an origin of its own.** Only choosing a machine, workspace or directory, or starting from an issue or pull request, moves it. Opening a session, narrowing the sidebar and pairing a remote don't. The cost is that `/new` from a session on another machine doesn't begin beside it.
- **The sidebar's scope is only a filter:** all workspaces, one server, or one workspace. It begins at all workspaces.
- **An open session is read from its own origin,** and usage metrics choose a machine for themselves.

The client's own server remembers the machine, the last workspace on each machine, and one agent selection for all of them, saved as they are chosen on the landing. Clients read them only as they open, so a choice in one never moves a landing already open in another. Changing the model in an open session changes that session alone. It used to overwrite its server's remembered selection too, so work on a remote could change what that remote's own user was offered next. The approval posture is not remembered, because one permissive session would loosen every later one.

Launching the TUI in a directory opens the landing there, on this machine, without changing what is remembered. Starting from an issue or pull request isn't remembered either, nor is a workspace picked because the issue belongs to none: the reader chose the issue, not where to work next.

This covers thin clients too, whose windows each hold a landing with its own origin. Earlier ADRs that mention the outlook mean the landing's origin where they speak of beginning work, and the open session's origin where they speak of reading it.

## Considered options

- **Keep the outlook and stop opening a session from turning it.** Rejected: the sidebar and the landing would still share one value, so looking through another machine's sessions would still move where work begins.
- **Begin `/new` on the open session's machine.** Rejected: that is the surprise being removed. The landing always says where it stands, and changing it is one choice.
- **Remember a model for each machine.** Rejected: the reader's latest choice of model is theirs, not the machine's. Where a machine doesn't offer it, the session is asked for with no agent, that server chooses, and the landing shows what the server says it gives. While it isn't known whether a remote offers it, nothing is sent there and the landing says why, so a session never begins with an agent other than the one shown. A client never works that out for itself, since its copy of the server's rule could name an agent the session doesn't get. What was remembered is kept.
- **Fall back to this machine when the remembered remote is unreachable.** Rejected: work could begin on the wrong machine unnoticed. The landing falls back, with an error, only when the pairing ends or one side is too old to speak with. A machine whose pairing ended is also forgotten, so a later launch doesn't repeat the error; one that is too old stays remembered, because an update brings it back. A thin client has no machine of its own to fall back to, so its landing goes to the remote chosen before that one. Where that one can't be spoken with either, a landing leaving a remote that is too old goes to any other the client can speak with, and stays, saying so, where there is none. Neither move is saved as a choice, and an open session elsewhere isn't disturbed.

## Consequences

- Choosing a machine looks there for a workspace with the same repository URL, comparing host and path and ignoring protocol, user and a trailing `.git`. Workspace listings already carry that URL across a pairing, so the wire doesn't change. A shared URL only suggests where to stand; it still doesn't make two workspaces one.
- The code's `Outlook` type becomes `Origin`, which is what most of its uses already meant. It never crossed a pairing.
- `everywhere` stays reserved as a remote's name, because the broker's tools take it to mean every server. Readers see "All workspaces".
