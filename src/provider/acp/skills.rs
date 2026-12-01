//! The Skills of an ACP Provider, which ACP v1 has no way to discover or invoke (ADR 0014).
//!
//! In its place Shaman reads the open `.agents/skills` convention itself, for ACP Providers alone:
//! each `.agents/skills/<skill>/SKILL.md` from the Execution Directory up to the root of the Git
//! Repository it lies in, the Workspace's, and then `~/.agents/skills/<skill>/SKILL.md`, the
//! user's. Outside a Repository the Workspace's are those of the Execution Directory alone. Where
//! two share a name the closest stands, a Workspace's over the user's, whether or not the user may
//! invoke it. A Skill is read from the YAML frontmatter its `SKILL.md` opens with: its `name`, its
//! `description`, and `user-invocable`, which keeps one out of the catalog where it is `false`.
//!
//! A Workspace's Skill must stay within what it was found in: the Repository's root, or outside a
//! Repository the Execution Directory. One whose directory or `SKILL.md` a symlink leads outside
//! it is passed over and counted among those that could not be read, so a Repository cannot hand
//! the Provider instructions from elsewhere on the machine. The user's own Skills, under
//! `~/.agents/skills`, may lead anywhere: where they lead is the user's own choice.
//!
//! A Skill's identity is opaque and stable: the Provider, the Execution Directory and the Skill's
//! canonical directory, hashed, so the same Skill keeps it across catalog reads and restarts, and
//! one moved or replaced by another directory gains another.
//!
//! A Prompt invoking Skills is lowered with each Skill's `SKILL.md` read again as the Turn begins,
//! and the Turn fails rather than going without one that is missing, unreadable, not UTF-8 text,
//! larger than [`MAX_SKILL_FILE_BYTES`] or led outside where it was found. Each Skill stands
//! ahead of the Prompt as a block naming it, its directory and its instructions, and its
//! `$skill-name` marker is taken out of the words the Provider is sent, the Transcript keeping
//! them as written.

use std::{
    collections::HashSet,
    fmt,
    io::Read as _,
    path::{Path, PathBuf},
};

use yaml_rust2::{Yaml, YamlLoader};

use crate::{
    protocol::{
        ExecutionDirectory, ProviderId, SkillCatalog, SkillCatalogCapabilities, SkillCatalogStatus,
        SkillDescriptor, SkillId, SkillPromptDelivery,
    },
    provider::{
        ProviderError, ProviderPrompt, USER_SKILL_SCOPE, WORKSPACE_SKILL_SCOPE, headed_text,
    },
};

/// The largest `SKILL.md` Shaman reads, for the catalog or for a Turn.
pub(super) const MAX_SKILL_FILE_BYTES: u64 = 256 * 1024;

const SKILL_FILE: &str = "SKILL.md";

/// Where one ACP Provider's Skills are found beyond the Execution Directory: under the user's
/// home, where there is one.
#[derive(Clone, Debug)]
pub(super) struct SkillPlaces {
    provider: ProviderId,
    home: Option<PathBuf>,
}

impl SkillPlaces {
    pub(super) fn new(provider: ProviderId, home: Option<PathBuf>) -> Self {
        Self { provider, home }
    }

    /// The Skills invocable in `execution_directory`, read afresh from the disk.
    pub(super) fn catalog(&self, execution_directory: &Path) -> SkillCatalog {
        let Found {
            mut skills,
            skipped,
        } = self.discover(execution_directory);
        skills.sort_by(|left, right| {
            left.name
                .to_ascii_lowercase()
                .cmp(&right.name.to_ascii_lowercase())
                .then_with(|| left.id.as_str().cmp(right.id.as_str()))
        });
        SkillCatalog {
            provider: self.provider.clone(),
            execution_directory: ExecutionDirectory {
                path: execution_directory.to_owned(),
            },
            skills,
            capabilities: SkillCatalogCapabilities {
                max_distinct_invocations: None,
                supported_deliveries: vec![
                    SkillPromptDelivery::Initial,
                    SkillPromptDelivery::Queue,
                ],
            },
            status: SkillCatalogStatus::Fresh {
                warning: (skipped > 0).then(|| {
                    format!(
                        "{skipped} SKILL.md file{} could not be read as a skill",
                        if skipped == 1 { "" } else { "s" }
                    )
                }),
            },
        }
    }

    /// `prompt` as the text an ACP Provider is sent in `execution_directory`, with `head` — the
    /// Reports the Turn's input opens with — ahead of it. Each Skill it invokes is read again and
    /// stands ahead of the Prompt's own words, which lose their `$skill-name` markers; one that
    /// cannot be read fails the whole Prompt, named by `provider_name`.
    pub(super) fn lower(
        &self,
        provider_name: &str,
        execution_directory: &Path,
        prompt: ProviderPrompt,
        head: Option<String>,
    ) -> Result<String, ProviderError> {
        if prompt.skill_invocations.is_empty() {
            return Ok(headed_text(head, prompt.text));
        }
        let (candidates, _) = self.candidates(execution_directory);
        let blocks = prompt
            .skill_invocations
            .iter()
            .map(|invocation| {
                let candidate = candidates
                    .iter()
                    .find(|candidate| candidate.id == invocation.skill_id)
                    .ok_or_else(|| {
                        ProviderError::new(format!(
                            "{provider_name} was not sent this prompt: a skill it invokes is no \
                             longer in {}",
                            execution_directory.display()
                        ))
                    })?;
                candidate.block().map_err(|reason| {
                    ProviderError::new(format!(
                        "{provider_name} was not sent this prompt: the SKILL.md of the skill at \
                         {} {reason}",
                        candidate.directory.display()
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let words = prompt.without_skill_markers(provider_name)?;
        let words = words.trim();
        let skills = blocks.join("\n\n");
        let text = if words.is_empty() {
            skills
        } else {
            format!("{skills}\n\n{words}")
        };
        Ok(headed_text(head, text))
    }

    /// Every Skill in the catalog of `execution_directory`, the closest of each name, and how
    /// many `SKILL.md` files could not be read as one or lead outside where they were found.
    fn discover(&self, execution_directory: &Path) -> Found {
        let (candidates, escaped) = self.candidates(execution_directory);
        let mut found = Found {
            skills: Vec::new(),
            skipped: escaped,
        };
        let mut names = HashSet::new();
        for candidate in candidates {
            if !candidate.directory.join(SKILL_FILE).is_file() {
                continue;
            }
            let (skill, _) = match candidate.read() {
                Ok(read) => read,
                Err(reason) => {
                    tracing::debug!(
                        directory = %candidate.directory.display(),
                        "an ACP Provider's SKILL.md {reason}"
                    );
                    found.skipped += 1;
                    continue;
                }
            };
            // The closest of a name shadows the rest, whether or not the user may invoke it.
            let closest = names.insert(skill.name.to_ascii_lowercase());
            if !closest || !skill.user_invocable {
                continue;
            }
            found.skills.push(SkillDescriptor {
                id: candidate.id,
                name: skill.name,
                description: skill.description,
                scope: Some(candidate.scope.to_owned()),
            });
        }
        found
    }

    /// Every directory that may hold a Skill of `execution_directory`, closest first and each
    /// once, with the identity it is known by there, and how many of the Workspace's lead outside
    /// it and so are none. One whose `SKILL.md` has gone is still among them, so a Prompt
    /// invoking it is told so.
    fn candidates(&self, execution_directory: &Path) -> (Vec<Candidate>, usize) {
        let (workspace, root) = workspace_skill_directories(execution_directory);
        let root = crate::paths::canonical(&root).unwrap_or(root);
        let places = workspace
            .into_iter()
            .map(|directory| (directory, WORKSPACE_SKILL_SCOPE, Some(&root)))
            .chain(
                self.home
                    .iter()
                    .map(|home| (skills_directory(home), USER_SKILL_SCOPE, None)),
            );
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        let mut escaped = 0;
        for (place, scope, within) in places {
            for directory in skill_directories(&place) {
                let Ok(directory) = crate::paths::canonical(&directory) else {
                    continue;
                };
                if within.is_some_and(|root| !directory.starts_with(root)) {
                    tracing::debug!(
                        directory = %directory.display(),
                        "an ACP Provider's Workspace skill leads outside its Workspace"
                    );
                    escaped += 1;
                    continue;
                }
                if !seen.insert(directory.clone()) {
                    continue;
                }
                candidates.push(Candidate {
                    id: self.skill_id(execution_directory, &directory),
                    directory,
                    scope,
                    within: within.cloned(),
                });
            }
        }
        (candidates, escaped)
    }

    fn skill_id(&self, execution_directory: &Path, directory: &Path) -> SkillId {
        let mut hash = blake3::Hasher::new();
        hash.update(b"shaman:acp-skill:v1\0");
        for component in [
            self.provider.as_str().as_bytes(),
            execution_directory.to_string_lossy().as_bytes(),
            directory.to_string_lossy().as_bytes(),
        ] {
            hash.update(component);
            hash.update(b"\0");
        }
        SkillId::new(format!("acp-skill-{}", hash.finalize().to_hex()))
    }
}

struct Found {
    skills: Vec<SkillDescriptor>,
    skipped: usize,
}

/// A canonical directory that may hold a `SKILL.md`, the identity it has in one Execution
/// Directory, where it was found, and, for a Workspace's, what its `SKILL.md` must stay within.
struct Candidate {
    id: SkillId,
    directory: PathBuf,
    scope: &'static str,
    within: Option<PathBuf>,
}

impl Candidate {
    /// The Skill's frontmatter and the instructions below it, read from its `SKILL.md`.
    fn read(&self) -> Result<(Frontmatter, String), Unreadable> {
        let file = self.directory.join(SKILL_FILE);
        if let Some(root) = &self.within {
            match crate::paths::canonical(&file) {
                Ok(read) if !read.starts_with(root) => {
                    return Err(Unreadable::Escapes(root.clone()));
                }
                // A file that cannot be read is told so as it is opened.
                Ok(_) | Err(_) => {}
            }
        }
        let text = read_skill_file(&file)?;
        let (skill, body) = Frontmatter::read(&text)?;
        Ok((skill, body.to_owned()))
    }

    /// The block the Skill stands ahead of a Prompt as: its name, its directory, and the
    /// instructions its `SKILL.md` holds below its frontmatter.
    fn block(&self) -> Result<String, Unreadable> {
        let (skill, body) = self.read()?;
        Ok(format!(
            "<skill>\n<name>{}</name>\n<path>{}</path>\n{}\n</skill>",
            skill.name,
            self.directory.display(),
            body.trim()
        ))
    }
}

/// Why a `SKILL.md` is no Skill Shaman reads, as the words following "its SKILL.md".
#[derive(Debug)]
enum Unreadable {
    Missing,
    Unopened(std::io::Error),
    TooLarge,
    NotUtf8,
    /// A symlink leads it outside the Workspace root it was found within.
    Escapes(PathBuf),
    NoFrontmatter,
    NotYaml(String),
    NamesNothing,
    Unnamed,
}

impl fmt::Display for Unreadable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => formatter.write_str("is missing"),
            Self::Unopened(error) => write!(formatter, "could not be read: {error}"),
            Self::TooLarge => write!(
                formatter,
                "is larger than {} KiB",
                MAX_SKILL_FILE_BYTES / 1024
            ),
            Self::NotUtf8 => formatter.write_str("is not UTF-8 text"),
            Self::Escapes(root) => write!(formatter, "leads outside {}", root.display()),
            Self::NoFrontmatter => formatter.write_str("opens with no YAML frontmatter"),
            Self::NotYaml(error) => write!(formatter, "has frontmatter that is not YAML: {error}"),
            Self::NamesNothing => formatter.write_str("has frontmatter that names nothing"),
            Self::Unnamed => {
                formatter.write_str("names no skill, or one with whitespace in its name")
            }
        }
    }
}

fn skills_directory(root: &Path) -> PathBuf {
    root.join(".agents").join("skills")
}

/// The Workspace's `.agents/skills` directories of `execution_directory`, closest first — its own
/// and each above it up to the Repository's root, or only its own outside one — and that root,
/// or the Execution Directory outside one.
fn workspace_skill_directories(execution_directory: &Path) -> (Vec<PathBuf>, PathBuf) {
    let mut directories = Vec::new();
    for directory in execution_directory.ancestors() {
        directories.push(skills_directory(directory));
        // A Worktree's root holds a `.git` file, and a Repository's a `.git` directory.
        if directory.join(".git").exists() {
            return (directories, directory.to_owned());
        }
    }
    (
        vec![skills_directory(execution_directory)],
        execution_directory.to_owned(),
    )
}

/// The directories under `place`, by name.
fn skill_directories(place: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(place) else {
        return Vec::new();
    };
    let mut directories = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    directories.sort();
    directories
}

/// What a Skill's frontmatter says of it.
#[derive(Debug, Eq, PartialEq)]
struct Frontmatter {
    name: String,
    description: String,
    user_invocable: bool,
}

impl Frontmatter {
    /// The frontmatter `text` opens with and the body after it, or why it has none Shaman can
    /// read.
    fn read(text: &str) -> Result<(Self, &str), Unreadable> {
        let (yaml, body) = split_frontmatter(text).ok_or(Unreadable::NoFrontmatter)?;
        let documents = YamlLoader::load_from_str(yaml)
            .map_err(|error| Unreadable::NotYaml(error.to_string()))?;
        let Some(fields) = documents
            .first()
            .filter(|document| document.as_hash().is_some())
        else {
            return Err(Unreadable::NamesNothing);
        };
        let name = fields["name"].as_str().map(str::trim).unwrap_or_default();
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            return Err(Unreadable::Unnamed);
        }
        // Written `false`, or quoted as the string "false" by a hand that meant the same.
        let user_invocable = match &fields["user-invocable"] {
            Yaml::Boolean(invocable) => *invocable,
            Yaml::String(invocable) => !invocable.trim().eq_ignore_ascii_case("false"),
            _ => true,
        };
        let skill = Self {
            name: name.to_owned(),
            description: fields["description"]
                .as_str()
                .map(str::trim)
                .unwrap_or_default()
                .to_owned(),
            user_invocable,
        };
        Ok((skill, body))
    }
}

/// The YAML between the `---` lines `text` opens with, and the body after them.
fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let opening = lines.next()?;
    if opening.trim_end() != "---" {
        return None;
    }
    let mut end = opening.len();
    for line in lines {
        if line.trim_end() == "---" {
            return Some((&text[opening.len()..end], &text[end + line.len()..]));
        }
        end += line.len();
    }
    None
}

/// The text of the `SKILL.md` at `path`, or why it cannot be had: missing, unreadable, larger
/// than [`MAX_SKILL_FILE_BYTES`], or not UTF-8.
fn read_skill_file(path: &Path) -> Result<String, Unreadable> {
    let file = std::fs::File::open(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Unreadable::Missing,
        _ => Unreadable::Unopened(error),
    })?;
    let mut bytes = Vec::new();
    // One byte past the bound tells a file at it from one beyond it, however it grew meanwhile.
    file.take(MAX_SKILL_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(Unreadable::Unopened)?;
    if bytes.len() as u64 > MAX_SKILL_FILE_BYTES {
        return Err(Unreadable::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| Unreadable::NotUtf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter_names_the_skill_and_says_whether_the_user_may_invoke_it() {
        let (read, body) = Frontmatter::read(
            "---\nname: pdf\ndescription: >\n  Reads and\n  writes PDFs.\nuser-invocable: false\n\
             disable-model-invocation: true\nmetadata:\n  tags: [a, b]\n---\n# PDF\n",
        )
        .expect("the frontmatter reads");

        assert_eq!(body, "# PDF\n");
        assert_eq!(
            read,
            Frontmatter {
                name: "pdf".to_owned(),
                description: "Reads and writes PDFs.".to_owned(),
                user_invocable: false,
            }
        );
    }

    #[test]
    fn a_skill_is_invocable_unless_its_frontmatter_says_otherwise() {
        let (read, _) = Frontmatter::read("---\nname: 'review'\n---\nBody").unwrap();

        assert!(read.user_invocable);
        assert_eq!(read.description, "");
    }

    #[test]
    fn a_skill_quoting_false_keeps_out_of_the_catalog_as_one_writing_it_bare_does() {
        for text in [
            "---\nname: a\nuser-invocable: \"false\"\n---\n",
            "---\nname: a\nuser-invocable: 'False'\n---\n",
        ] {
            let (read, _) = Frontmatter::read(text).unwrap();
            assert!(!read.user_invocable, "{text:?}");
        }
        let (read, _) = Frontmatter::read("---\nname: a\nuser-invocable: \"true\"\n---\n").unwrap();
        assert!(read.user_invocable);
    }

    #[test]
    fn frontmatter_naming_no_skill_or_none_at_all_is_unreadable() {
        for text in [
            "# No frontmatter\n",
            "---\nname: pdf\n",
            "---\ndescription: nameless\n---\n",
            "---\nname: two words\n---\n",
            "---\n- a list\n---\n",
            "---\nname: [unclosed\n---\n",
        ] {
            assert!(Frontmatter::read(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn the_body_is_what_follows_the_frontmatter_on_any_platforms_line_endings() {
        assert_eq!(
            split_frontmatter("\u{feff}---\r\nname: a\r\n---\r\nBody\r\n"),
            Some(("name: a\r\n", "Body\r\n"))
        );
    }
}
