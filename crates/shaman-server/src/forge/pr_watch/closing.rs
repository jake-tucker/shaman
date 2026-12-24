//! Which pull requests a shell command merges or closes, read from its text:
//! an Agent is not woken to hear of what it just did itself.

use std::collections::BTreeSet;

use crate::protocol::PullRequestRef;

/// The pull requests an Agent merges or closes by one act.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ClosedPullRequests {
    /// The one of the branch checked out, say: the command names none.
    Any,
    /// Those of these numbers, in whichever repository the command runs.
    Numbered(BTreeSet<u64>),
    /// This one, as a Tool is asked for one.
    This(PullRequestRef),
}

impl ClosedPullRequests {
    pub(crate) fn includes(&self, pull_request: &PullRequestRef) -> bool {
        match self {
            Self::Any => true,
            Self::Numbered(numbers) => numbers.contains(&pull_request.number),
            Self::This(this) => this.same_as(pull_request),
        }
    }
}

/// The pull requests `command` merges or closes with `gh pr merge` or
/// `gh pr close`, or none where it runs neither.
pub(crate) fn closed_by(command: &str) -> Option<ClosedPullRequests> {
    let mut numbers = BTreeSet::new();
    let mut closes = false;
    for arguments in invocations(command) {
        closes = true;
        match named(arguments) {
            Some(number) => {
                numbers.insert(number);
            }
            None => return Some(ClosedPullRequests::Any),
        }
    }
    closes.then_some(ClosedPullRequests::Numbered(numbers))
}

/// What follows each `gh pr merge` and `gh pr close` of `command`, up to
/// where the shell ends that command.
fn invocations(command: &str) -> Vec<&str> {
    let mut found = Vec::new();
    for (at, _) in command.match_indices("gh") {
        let begins = command[..at]
            .chars()
            .next_back()
            .is_none_or(|before| !before.is_alphanumeric() && before != '_' && before != '-');
        let rest = &command[at + 2..];
        let Some(rest) = begins.then(|| word(rest, &["pr"])).flatten() else {
            continue;
        };
        if let Some(rest) = word(rest, &["merge", "close"]) {
            let end = rest.find([';', '&', '|', '\n']).unwrap_or(rest.len());
            found.push(&rest[..end]);
        }
    }
    found
}

/// What follows the first of `words` that `text` begins with, after the space
/// before it.
fn word<'a>(text: &'a str, words: &[&str]) -> Option<&'a str> {
    let trimmed = text.trim_start();
    if trimmed.len() == text.len() {
        return None;
    }
    words.iter().find_map(|word| {
        trimmed.strip_prefix(word).filter(|rest| {
            rest.chars()
                .next()
                .is_none_or(|after| !after.is_alphanumeric() && after != '-' && after != '_')
        })
    })
}

/// The pull request `arguments` name: the first whole word that is a number
/// or a pull request's URL. What an option says — a subject, a body — is
/// passed over.
fn named(arguments: &str) -> Option<u64> {
    let mut takes_a_value = false;
    for word in shell_words(arguments) {
        if word.bare && word.text.starts_with('#') && numbered(&word.text).is_none() {
            // The rest is a comment.
            return None;
        }
        if std::mem::take(&mut takes_a_value) {
            continue;
        }
        if word.text.starts_with('-') {
            takes_a_value = matches!(
                word.text.as_str(),
                "--subject"
                    | "-t"
                    | "--body"
                    | "-b"
                    | "--body-file"
                    | "-F"
                    | "--match-head-commit"
                    | "--author-email"
                    | "-A"
                    | "--comment"
                    | "-c"
                    | "--repo"
                    | "-R"
            );
            continue;
        }
        if let Some(number) = numbered(&word.text) {
            return Some(number);
        }
    }
    None
}

/// The pull request `word` is, as `19`, `#19` or its URL.
fn numbered(word: &str) -> Option<u64> {
    let digits = match word.split_once("/pull/") {
        Some((before, rest)) if !before.is_empty() => {
            rest.split(['/', '?', '#']).next().unwrap_or_default()
        }
        _ => word.strip_prefix('#').unwrap_or(word),
    };
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

struct Word {
    text: String,
    /// Whether none of it was quoted.
    bare: bool,
}

/// The words of `text` as a shell splits them, near enough: what is quoted
/// stays in its word, and a quote left open — as the closing one of
/// `sh -c "gh pr merge 19"` is, read from inside it — ends the word it is in.
fn shell_words(text: &str) -> Vec<Word> {
    let mut words = Vec::new();
    let mut characters = text.chars().peekable();
    loop {
        while characters.next_if(|next| next.is_whitespace()).is_some() {}
        if characters.peek().is_none() {
            return words;
        }
        let mut word = Word {
            text: String::new(),
            bare: true,
        };
        while let Some(character) = characters.next_if(|next| !next.is_whitespace()) {
            match character {
                '\\' => word.text.extend(characters.next()),
                quote @ ('"' | '\'') => {
                    if !word.text.is_empty() && !word.text.ends_with('=') {
                        // Closes a quotation opened before this text.
                        break;
                    }
                    word.bare = false;
                    while let Some(quoted) = characters.next() {
                        match quoted {
                            '\\' if quote == '"' => word.text.extend(characters.next()),
                            quoted if quoted == quote => break,
                            quoted => word.text.push(quoted),
                        }
                    }
                }
                character => word.text.push(character),
            }
        }
        words.push(word);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_closes_the_pull_requests_it_names() {
        for (command, numbers) in [
            ("gh pr merge 19 --squash", &[19][..]),
            ("gh pr merge \"19\" --squash", &[19]),
            ("/bin/zsh -lc \"gh pr merge 19\"", &[19]),
            ("/bin/zsh -lc \"gh pr merge 19\" > \"merge.log\"", &[19]),
            ("/bin/zsh -lc 'gh pr merge 19' > 'merge.log'", &[19]),
            ("gh pr merge 19 --squash --subject \"Release 20\"", &[19]),
            (
                "/bin/zsh -lc \"gh pr merge 19 --subject 'Release 20'\"",
                &[19],
            ),
            ("gh pr merge --squash --subject 20 19", &[19]),
            (
                "gh pr merge 19 --body https://github.com/o/r/pull/20",
                &[19],
            ),
            ("gh pr merge 19 # then 20", &[19]),
            (
                "gh pr merge --squash --match-head-commit 3b2f958 #19",
                &[19],
            ),
            ("gh pr merge --squash --subject=2026 42", &[42]),
            ("gh pr merge --squash --subject=\"2026\" 42", &[42]),
            (
                "gh pr merge --body=https://github.com/o/r/pull/20 19",
                &[19],
            ),
            (
                "gh pr close https://github.com/o/r/pull/19 && gh pr merge 20",
                &[19, 20],
            ),
            ("cd repo; gh  pr  close 7 --comment 'See 8'", &[7]),
            ("gh pr merge https://github.com/o/r/pull/19/files", &[19]),
        ] {
            assert_eq!(
                closed_by(command),
                Some(ClosedPullRequests::Numbered(
                    numbers.iter().copied().collect()
                )),
                "{command}"
            );
        }
    }

    #[test]
    fn a_command_naming_none_may_close_any_and_any_other_closes_none() {
        for command in [
            "gh pr merge --squash",
            "gh pr merge 19 && gh pr merge --auto",
            "gh pr close",
            "gh pr merge # 20",
        ] {
            let closed = closed_by(command);
            assert_eq!(closed, Some(ClosedPullRequests::Any), "{command}");
            assert!(closed.unwrap().includes(&PullRequestRef {
                forge: crate::protocol::ForgeKind::GitHub,
                host: "github.com".into(),
                repository: "acme/widget".into(),
                number: 3,
            }));
        }
        for command in [
            "gh pr view 19",
            "gh pr checks 19 --watch",
            "git merge fix",
            "mygh pr merge 19",
            "gh pr merged 19",
            "gh prune merge",
        ] {
            assert_eq!(closed_by(command), None, "{command}");
        }
    }
}
