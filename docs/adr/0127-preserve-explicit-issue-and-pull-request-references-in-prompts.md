# Preserve explicit issue and pull request references in prompts

In `compare #123 with #123`, the user may have chosen a pull request for the first number and meant a sample number by the second. The desktop app and TUI preserve the identity and position of each issue or pull request the user chooses from suggestions or names by pasting a GitHub URL. As with skill invocations (ADR-0014), carrying that choice with the prompt preserves the user's intent through editing, recall and delivery across providers.

## Choosing a target

Searching every repository the server can read would send ordinary typing to unrelated repositories. Both kinds of item use the workspace's primary GitHub repository, following the issue scope rule in ADR-0110. Prefer `upstream`, falling back to `origin`. A qualifier changes the repository for one search and inherits the primary repository's host.

| Input in a workspace whose primary repository is `acme/app` | Repository searched |
| --- | --- |
| `#`, `#123`, `#auth` | `acme/app` |
| `tools#`, `tools#123`, `tools#auth` | `acme/tools` |
| `other/tools#`, `other/tools#123`, `other/tools#auth` | `other/tools` |

Without a recognised primary repository, shorthand stays ordinary text and offers no suggestions. A direct URL supplies its own host and repository even then. The serving server resolves targets using its enabled GitHub hosts and the caller's permissions (ADRs 0110 and 0114). It never guesses a host or tries another repository after a failed lookup.

With an empty query the composer offers recent open issues and pull requests together. A number or title searches all states, with exact numbers first, then relevant open items, then closed and merged items. Up to 30 suggestions, as many as one search of GitHub returns, show an icon for the kind, number, title and state, in a list that shows ten at once and scrolls to the rest. Tab or a click accepts a suggestion. Enter accepts only after the user navigates the list, so typing any shorthand and sending it still works. Escape dismisses the list. Even a unique exact match requires selection.

## Recognising a pasted URL

The composer needs to show an atomic reference immediately, even when a lookup fails. This narrows ADR-0110’s rule on URL recognition for paste previews only. Before searching, the client asks its serving server for the primary repository and enabled GitHub hosts without sending any draft text. The shared protocol recognises candidate page shapes on those hosts. Until the server answers, only GitHub cloud URLs are candidates and the client keeps the repository name visible. A collapsed paste keeps the scope it was pasted in.

The serving server validates each destination again and resolves it with its own permissions. An issue travels as an `IssueRef` and its display key, and a pull request as a `PullRequestRef`. The preview grants no authority to read or link a target.

## Preserving the user's words

- Convert every recognised issue or pull request URL in a paste, including Markdown links, lists and quotations. Inline code and fenced code stay literal. A collapsed paste retains its references and shows their count. Expanding it, recalling a prompt or editing a queued prompt restores the individual references.
- A reference appears as a single unit with its kind icon, number and, for another repository, repository name. Backspace removes it whole. Hover shows title and state where supported. In the transcript the reference opens in Shaman where supported, falling back to the browser. Copying yields its full URL.
- A link to a comment, review or file retains its full destination for opening, copying and delivery to the agent. Different destinations on the same issue or pull request share one session link.
- On initial and follow-up prompts the agent receives the user's words with each referenced item's identity, canonical URL, title when available and any specific deep link. State and descriptions are left for the agent to request. Starting a session from an issue retains its separate first-turn context (ADR-0110).

## References and session links

The reference belongs to the message. Its target survives a session move and remains available in the transcript after the user removes the session link. Reconstructing references from the current repository or the session's links would lose both distinctions.

Delivery of the user's own prompt creates missing links in the top-level workspace session. Drafts, withdrawn prompts, Sidekick prompts, agent replies and replaying the transcript create none. A later prompt can link the item again. Referencing an item never starts a watch or changes an existing link or watch.

A new link records `Referenced` as its source. Explicitly linking the same item promotes it to `Manual`, preserving its original link time and any watch. A pull request mentioned for comparison should not displace one the session watches, checked out, created or explicitly linked. Both remain in the list of linked items.

For `/watch`, prefer a watched or deliberately linked pull request, then the current branch's pull request. Only if neither exists may a reference supply the default. Use a sole referenced pull request, or ask the user to choose among several.

Lookup failures and the session limits of 100 issues and 100 pull requests leave the prompt deliverable. One warning covers the failures. All references stay in the message and agent input with their URLs and any available titles the caller is allowed to read.
