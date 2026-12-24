//! What a call of a Forge Tool gives, each argument held to a shape and a
//! size before anything is asked of it: none reaches a host, a path or a
//! branch's name as whatever an Agent wrote.

use serde_json::{Map, Value};

use super::{ForgeTool, taken};
use crate::{
    broker::{
        BrokerProfile,
        tools::{BrokerTool, ToolRefusal, possessive, takes_only},
    },
    protocol::{PullRequestTarget, SessionId, WorkspaceId},
};

/// The longest anything written over many lines may be, as GitHub has it of
/// a description and of a comment.
pub(super) const TEXT_CHARS: usize = 65_536;
/// The longest a title may be, as GitHub has it.
pub(super) const TITLE_CHARS: usize = 256;
/// The longest a name may be: a branch's, a label's, a check's.
pub(super) const NAME_CHARS: usize = 255;
/// The longest a URL or a cursor may be.
const REFERENCE_CHARS: usize = 2048;
/// The most names a list of them holds.
pub(super) const MOST_NAMES: usize = 50;

/// The arguments of one call of a Tool, each one it takes of its caller.
#[derive(Clone, Copy)]
pub(in crate::broker::tools) struct Arguments<'a> {
    tool: ForgeTool,
    given: &'a Map<String, Value>,
}

/// Whether `text` holds nothing but what a line of it may: no control, no
/// character nobody sees.
fn is_plain_line(text: &str) -> bool {
    shaman_text::legible::is_legible_line(text)
}

/// `value` without the tags an earlier answer quoted it in, where an Agent
/// hands a name back as it was told it.
fn unquoted(value: &str) -> &str {
    let value = value.trim();
    let within = || {
        let (open, rest) = value.split_once('\n')?;
        let (within, close) = rest.rsplit_once('\n')?;
        let tag = open.strip_prefix('<')?.strip_suffix('>')?;
        let ours = super::telling::KINDS
            .iter()
            .any(|kind| tag.starts_with(&format!("{kind}-")));
        (ours && close.strip_prefix("</")?.strip_suffix('>')? == tag).then_some(within.trim())
    };
    within().unwrap_or(value)
}

impl<'a> Arguments<'a> {
    /// `given`, where `tool` takes every one of them of a caller `profile`
    /// offers.
    pub(super) fn of(
        tool: ForgeTool,
        profile: BrokerProfile,
        given: &'a Map<String, Value>,
    ) -> Result<Self, ToolRefusal> {
        let takes = taken(tool, profile);
        let takes = takes.iter().map(String::as_str).collect::<Vec<_>>();
        takes_only(BrokerTool::Forge(tool), given, &takes)?;
        Ok(Self { tool, given })
    }

    #[cfg(test)]
    pub(super) fn for_tests(tool: ForgeTool, given: &'a Map<String, Value>) -> Self {
        Self { tool, given }
    }

    /// `object`, one of the objects an argument lists, read as the call's own
    /// arguments are.
    pub(super) fn of_one(self, object: &'a Map<String, Value>) -> Self {
        Self {
            tool: self.tool,
            given: object,
        }
    }

    fn given(self, name: &str) -> Option<&'a Value> {
        self.given.get(name).filter(|value| !value.is_null())
    }

    /// The refusal of `name`, which must be as `must` says.
    pub(super) fn refused(self, name: &str, must: &str) -> ToolRefusal {
        ToolRefusal::new(format!(
            "{} `{name}` must be {must}.",
            possessive(BrokerTool::Forge(self.tool))
        ))
    }

    /// The refusal of a call that leaves `name` out, which is `what`.
    pub(super) fn needs(self, name: &str, what: &str) -> ToolRefusal {
        ToolRefusal::new(format!("{} needs `{name}`: {what}.", self.tool.name()))
    }

    /// One line of at most `most` characters, with nothing unseen in it; none
    /// where it is left out or says nothing.
    pub(super) fn line(self, name: &str, most: usize) -> Result<Option<String>, ToolRefusal> {
        match self.given(name) {
            None => Ok(None),
            Some(Value::String(text)) => {
                let text = unquoted(text);
                if text.is_empty() {
                    return Ok(None);
                }
                if text.chars().count() > most || !is_plain_line(text) {
                    return Err(self.refused(
                        name,
                        &format!(
                            "one line of at most {most} characters, with no control or \
                                  invisible character in it"
                        ),
                    ));
                }
                Ok(Some(text.to_owned()))
            }
            Some(_) => Err(self.refused(name, "a string")),
        }
    }

    /// Text over as many lines as it was written, as it was; none where it is
    /// left out, and empty where it is said to be.
    pub(super) fn text(self, name: &str) -> Result<Option<String>, ToolRefusal> {
        match self.given(name) {
            None => Ok(None),
            Some(Value::String(text)) => {
                let bad = text.chars().any(|character| {
                    character.is_control() && !matches!(character, '\n' | '\r' | '\t')
                });
                if bad || text.chars().count() > TEXT_CHARS {
                    return Err(self.refused(
                        name,
                        &format!(
                            "text of at most {TEXT_CHARS} characters, with no control \
                                  character in it but line breaks and tabs"
                        ),
                    ));
                }
                Ok(Some(text.clone()))
            }
            Some(_) => Err(self.refused(name, "a string")),
        }
    }

    /// Text that says something; none where it is left out or says nothing.
    pub(super) fn words(self, name: &str) -> Result<Option<String>, ToolRefusal> {
        Ok(self.text(name)?.filter(|text| !text.trim().is_empty()))
    }

    pub(super) fn flag(self, name: &str) -> Result<Option<bool>, ToolRefusal> {
        match self.given(name) {
            None => Ok(None),
            Some(Value::Bool(flag)) => Ok(Some(*flag)),
            Some(_) => Err(self.refused(name, "true or false")),
        }
    }

    /// A whole number from `least` to `most`.
    pub(super) fn whole(
        self,
        name: &str,
        least: u64,
        most: u64,
    ) -> Result<Option<u64>, ToolRefusal> {
        match self.given(name) {
            None => Ok(None),
            Some(value) => value
                .as_u64()
                .filter(|number| (least..=most).contains(number))
                .map(Some)
                .ok_or_else(|| {
                    self.refused(name, &format!("a whole number from {least} to {most}"))
                }),
        }
    }

    /// One of `choices`.
    pub(super) fn choice(
        self,
        name: &str,
        choices: &[&'static str],
    ) -> Result<Option<&'static str>, ToolRefusal> {
        let Some(value) = self.given(name) else {
            return Ok(None);
        };
        choices
            .iter()
            .find(|choice| value.as_str() == Some(choice))
            .copied()
            .map(Some)
            .ok_or_else(|| self.refused(name, &format!("one of {}", choices.join(", "))))
    }

    /// The values `name` lists, each a string; none where it is left out.
    fn listed(self, name: &str, most: usize) -> Result<Option<Vec<&'a str>>, ToolRefusal> {
        let must = || self.refused(name, &format!("a list of at most {most} strings"));
        match self.given(name) {
            None => Ok(None),
            Some(Value::Array(values)) if values.len() <= most => values
                .iter()
                .map(|value| value.as_str().ok_or_else(must))
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
            Some(_) => Err(must()),
        }
    }

    /// The names `name` lists, each one line, once each; none where it is
    /// left out.
    pub(super) fn names(self, name: &str) -> Result<Vec<String>, ToolRefusal> {
        let mut names = Vec::<String>::new();
        for value in self.listed(name, MOST_NAMES)?.unwrap_or_default() {
            let value = unquoted(value);
            if value.is_empty() || value.chars().count() > NAME_CHARS || !is_plain_line(value) {
                return Err(self.refused(
                    name,
                    &format!("a list of names, each one line of at most {NAME_CHARS} characters"),
                ));
            }
            if !names.iter().any(|known| known.eq_ignore_ascii_case(value)) {
                names.push(value.to_owned());
            }
        }
        Ok(names)
    }

    /// The choices of `choices` that `name` lists.
    pub(super) fn chosen(
        self,
        name: &str,
        choices: &[&'static str],
    ) -> Result<Vec<&'static str>, ToolRefusal> {
        self.listed(name, choices.len())?
            .unwrap_or_default()
            .into_iter()
            .map(|value| {
                choices
                    .iter()
                    .find(|choice| **choice == value)
                    .copied()
                    .ok_or_else(|| {
                        self.refused(name, &format!("a list of any of {}", choices.join(", ")))
                    })
            })
            .collect()
    }

    /// The URLs `name` lists, as they were written: from one to `most`.
    pub(super) fn urls(self, name: &str, most: usize) -> Result<Vec<&'a str>, ToolRefusal> {
        let urls = self.listed(name, most)?.unwrap_or_default();
        if urls.is_empty() {
            return Err(self.needs(name, &format!("a list of 1 to {most} pull requests' URLs")));
        }
        Ok(urls)
    }

    /// The objects `name` lists, at most `most`.
    pub(super) fn objects(
        self,
        name: &str,
        most: usize,
    ) -> Result<Vec<&'a Map<String, Value>>, ToolRefusal> {
        let must = || self.refused(name, &format!("a list of at most {most} objects"));
        match self.given(name) {
            None => Ok(Vec::new()),
            Some(Value::Array(values)) if values.len() <= most => values
                .iter()
                .map(|value| value.as_object().ok_or_else(must))
                .collect(),
            Some(_) => Err(must()),
        }
    }

    /// The strings `name` maps names to, at most `most`.
    pub(super) fn mapped(
        self,
        name: &str,
        most: usize,
    ) -> Result<Vec<(&'a str, &'a str)>, ToolRefusal> {
        let must = || self.refused(name, "the object an earlier answer gave as `next_cursors`");
        match self.given(name) {
            None => Ok(Vec::new()),
            Some(Value::Object(values)) if values.len() <= most => values
                .iter()
                .map(|(key, value)| {
                    value
                        .as_str()
                        .filter(|value| {
                            value.len() <= REFERENCE_CHARS && key.len() <= REFERENCE_CHARS
                        })
                        .map(|value| (key.as_str(), value))
                        .ok_or_else(must)
                })
                .collect(),
            Some(_) => Err(must()),
        }
    }

    pub(super) fn reference(self, name: &str) -> Result<Option<String>, ToolRefusal> {
        self.line(name, REFERENCE_CHARS)
    }

    /// The references `name` lists (issue keys, owner/name#key, or URLs),
    /// each one line of at most [`REFERENCE_CHARS`] characters; none where
    /// left out.
    pub(super) fn references(self, name: &str) -> Result<Vec<String>, ToolRefusal> {
        let mut refs = Vec::<String>::new();
        for value in self.listed(name, MOST_NAMES)?.unwrap_or_default() {
            let value = unquoted(value);
            if value.is_empty() || value.chars().count() > REFERENCE_CHARS || !is_plain_line(value)
            {
                return Err(self.refused(
                    name,
                    &format!(
                        "a list of issue references, each one line of at most {REFERENCE_CHARS} \
                         characters"
                    ),
                ));
            }
            if !refs.iter().any(|known| known.eq_ignore_ascii_case(value)) {
                refs.push(value.to_owned());
            }
        }
        Ok(refs)
    }

    /// The commit `name` gives, whole: forty or sixty-four hexadecimal
    /// digits, since the start of one may come to name another.
    pub(super) fn commit(self, name: &str) -> Result<Option<String>, ToolRefusal> {
        let Some(sha) = self.line(name, 64)? else {
            return Ok(None);
        };
        let whole =
            matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit());
        whole
            .then(|| Some(sha.to_ascii_lowercase()))
            .ok_or_else(|| {
                self.refused(
                    name,
                    "a whole commit SHA, as read_pull_request gives the head's as head_sha",
                )
            })
    }

    /// The branch `name` gives, as Git would let one be named.
    pub(super) fn branch(self, name: &str) -> Result<Option<String>, ToolRefusal> {
        let Some(branch) = self.line(name, NAME_CHARS)? else {
            return Ok(None);
        };
        let bad = branch.starts_with(['-', '/'])
            || branch.ends_with(['/', '.'])
            || branch.ends_with(".lock")
            || branch.contains("..")
            || branch.contains("//")
            || branch.contains("@{")
            || branch
                .chars()
                .any(|character| character.is_whitespace() || "~^:?*[\\".contains(character));
        if bad {
            return Err(self.refused(name, "a branch's name, without its remote"));
        }
        Ok(Some(branch))
    }

    /// The Workspace `workspace_id` names.
    pub(super) fn workspace(self) -> Result<Option<WorkspaceId>, ToolRefusal> {
        match self.reference("workspace_id")? {
            None => Ok(None),
            Some(id) => serde_json::from_value(Value::String(id))
                .map(Some)
                .map_err(|_| {
                    self.refused(
                        "workspace_id",
                        "a workspace's id, as list_workspaces gives it",
                    )
                }),
        }
    }

    /// The Session `session_id` names.
    pub(super) fn session(self) -> Result<SessionId, ToolRefusal> {
        let what = "the session's id, as list_sessions gives it";
        match self.given("session_id") {
            None => Err(self.needs("session_id", what)),
            Some(id) => {
                serde_json::from_value(id.clone()).map_err(|_| self.refused("session_id", what))
            }
        }
    }

    /// Which pull request, or whose, the call names.
    pub(super) fn target(self) -> Result<PullRequestTarget, ToolRefusal> {
        Ok(PullRequestTarget {
            url: self.reference("url")?,
            host: self.line("host", NAME_CHARS)?,
            repository: self.line("repository", NAME_CHARS)?,
            number: self.whole("number", 1, u64::from(u32::MAX))?,
            workspace_id: self.workspace()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn given(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn nothing_unseen_or_overlong_is_taken_for_a_name() {
        let read = |value: Value| {
            let map = given(json!({ "name": value }));
            Arguments {
                tool: ForgeTool::CreatePullRequest,
                given: &map,
            }
            .line("name", 5)
        };
        assert_eq!(read(json!(" fix ")), Ok(Some("fix".into())));
        assert_eq!(read(json!("  ")), Ok(None));
        assert_eq!(read(Value::Null), Ok(None));
        for refused in [
            json!("a\nb"),
            json!("a\u{0}"),
            json!("a\u{202e}b"),
            json!("a\u{200b}"),
            json!("abcdef"),
            json!(7),
        ] {
            assert!(read(refused.clone()).is_err(), "{refused}");
        }
    }

    /// A name is taken as an answer quoted it, and nothing else that looks so.
    #[test]
    fn a_name_handed_back_quoted_is_read_as_what_was_quoted() {
        let read = |value: &str| {
            let map = given(json!({ "checks": [value] }));
            Arguments {
                tool: ForgeTool::RerunCiChecks,
                given: &map,
            }
            .names("checks")
        };
        let told = super::super::telling::their_name("check-log", "unit tests");
        assert_eq!(read(&told), Ok(vec!["unit tests".to_owned()]));
        // What joins the parts of an emoji is told, and so taken back.
        let told = super::super::telling::their_name("check-log", "👩‍💻 tests");
        assert_eq!(read(&told), Ok(vec!["👩‍💻 tests".to_owned()]));
        assert!(read("unit\u{200b} tests").is_err());
        for forged in [
            "<check-log-1>\nunit\n</check-log-2>",
            "<b>\nunit\n</b>",
            "<check-log-1>\nunit\ntests\n</check-log-1>",
        ] {
            assert!(read(forged).is_err(), "{forged}");
        }
    }

    #[test]
    fn a_commit_is_taken_whole_and_a_branch_as_git_names_one() {
        let map = |value: &str| given(json!({ "it": value }));
        let sha = "AAAAAAAAAAAAAAAAAAAAaaaaaaaaaaaaaaaaaaaa";
        let commit = |value: &str| {
            let map = map(value);
            Arguments {
                tool: ForgeTool::MergePullRequest,
                given: &map,
            }
            .commit("it")
        };
        assert_eq!(commit(sha), Ok(Some(sha.to_ascii_lowercase())));
        for short in ["abc1234", "HEAD", "refs/heads/main"] {
            assert!(commit(short).is_err(), "{short}");
        }
        let branch = |value: &str| {
            let map = map(value);
            Arguments {
                tool: ForgeTool::CreatePullRequest,
                given: &map,
            }
            .branch("it")
        };
        assert_eq!(branch("feature/x-1"), Ok(Some("feature/x-1".into())));
        for bad in [
            "--force", "a..b", "a b", "a:b", "a~1", "x.lock", "/a", "a//b", "a@{1}",
        ] {
            assert!(branch(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn text_keeps_its_lines_and_takes_no_control() {
        let map = given(json!({ "body": "One\r\n\tTwo", "bad": "a\u{1b}[31m", "empty": "" }));
        let arguments = Arguments {
            tool: ForgeTool::CreatePullRequest,
            given: &map,
        };
        assert_eq!(arguments.text("body"), Ok(Some("One\r\n\tTwo".into())));
        assert!(arguments.text("bad").is_err());
        assert_eq!(arguments.text("empty"), Ok(Some(String::new())));
        assert_eq!(arguments.words("empty"), Ok(None));
    }
}
