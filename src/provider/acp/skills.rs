//! The Skills of an ACP Provider, which ACP v1 has no way to discover or invoke (ADR 0014).
//!
//! In its place Shaman reads the open `.agents/skills` convention itself, for ACP Providers alone:
//! each `.agents/skills/<skill>/SKILL.md` from the Execution Directory up to the root of the Git
//! Repository it lies in, the project's, and then `~/.agents/skills/<skill>/SKILL.md`, the
//! user's. Outside a Repository the project's are those of the Execution Directory alone. Where
//! two share a name the closest stands, a project's over the user's. A Skill is read from the YAML
//! frontmatter its `SKILL.md` opens with: its `name`, its `description`, and `user-invocable`,
//! which keeps one out of the catalog where it is `false`.
//!
//! A Skill's identity is opaque and stable: the Provider, the Execution Directory and the Skill's
//! canonical directory, hashed, so the same Skill keeps it across catalog reads and restarts, and
//! one moved or replaced by another directory gains another.
//!
//! A Prompt invoking Skills is lowered with each Skill's `SKILL.md` read again as the Turn begins,
//! and the Turn fails rather than going without one that is missing, unreadable, not UTF-8 text or
//! larger than [`MAX_SKILL_FILE_BYTES`]. Each Skill stands ahead of the Prompt as a block naming
//! it, its directory and its instructions, and its `$skill-name` marker is taken out of the words
//! the Provider is sent, the Transcript keeping them as written.

use std::{
    collections::HashSet,
    io::Read as _,
    path::{Path, PathBuf},
};

use yaml_rust2::{Yaml, YamlLoader};

use crate::{
    protocol::{
        ExecutionDirectory, ProviderId, SkillCatalog, SkillCatalogCapabilities, SkillCatalogStatus,
        SkillDescriptor, SkillId, SkillPromptDelivery,
    },
    provider::{ProviderError, ProviderPrompt, headed_text},
};

/// The largest `SKILL.md` Shaman reads, for the catalog or for a Turn.
pub(super) const MAX_SKILL_FILE_BYTES: u64 = 256 * 1024;

const SKILL_FILE: &str = "SKILL.md";
const PROJECT: &str = "project";
const USER: &str = "user";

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
        let found = self.discover(execution_directory);
        let mut skills = found
            .skills
            .into_iter()
            .map(|skill| skill.descriptor)
            .collect::<Vec<_>>();
        skills.sort_by(|left, right| {
            left.name
                .to_ascii_lowercase()
                .cmp(&right.name.to_ascii_lowercase())
                .then_with(|| left.id.as_str().cmp(right.id.as_str()))
        });
        let skipped = found.skipped;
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
        let candidates = self.candidates(execution_directory);
        let blocks = prompt
            .skill_invocations
            .iter()
            .map(|invocation| {
                let directory = candidates
                    .iter()
                    .find(|candidate| candidate.id == invocation.skill_id)
                    .map(|candidate| candidate.directory.clone())
                    .ok_or_else(|| {
                        ProviderError::new(format!(
                            "{provider_name} was not sent this prompt: a skill it invokes is no \
                             longer in {}",
                            execution_directory.display()
                        ))
                    })?;
                skill_block(&directory).map_err(|reason| {
                    ProviderError::new(format!(
                        "{provider_name} was not sent this prompt: the skill at {} {reason}",
                        directory.display()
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
    /// many `SKILL.md` files could not be read as one.
    fn discover(&self, execution_directory: &Path) -> Found {
        let mut found = Found::default();
        let mut names = HashSet::new();
        for candidate in self.candidates(execution_directory) {
            let file = candidate.directory.join(SKILL_FILE);
            if !file.is_file() {
                continue;
            }
            let skill = match read_skill_file(&file).and_then(|text| Frontmatter::read(&text)) {
                Ok(skill) => skill,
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
            found.skills.push(FoundSkill {
                descriptor: SkillDescriptor {
                    id: candidate.id,
                    name: skill.name,
                    description: skill.description,
                    scope: Some(candidate.scope.to_owned()),
                },
            });
        }
        found
    }

    /// Every directory that may hold a Skill of `execution_directory`, closest first and each
    /// once, with the identity it is known by there. One whose `SKILL.md` has gone is still
    /// among them, so a Prompt invoking it is told so.
    fn candidates(&self, execution_directory: &Path) -> Vec<Candidate> {
        let mut seen = HashSet::new();
        let places = project_skill_directories(execution_directory)
            .into_iter()
            .map(|directory| (directory, PROJECT))
            .chain(self.home.iter().map(|home| (skills_directory(home), USER)));
        let mut candidates = Vec::new();
        for (place, scope) in places {
            for directory in skill_directories(&place) {
                let Ok(directory) = crate::paths::canonical(&directory) else {
                    continue;
                };
                if !seen.insert(directory.clone()) {
                    continue;
                }
                candidates.push(Candidate {
                    id: self.skill_id(execution_directory, &directory),
                    directory,
                    scope,
                });
            }
        }
        candidates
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

#[derive(Default)]
struct Found {
    skills: Vec<FoundSkill>,
    skipped: usize,
}

struct FoundSkill {
    descriptor: SkillDescriptor,
}

/// A canonical directory holding a `SKILL.md`, the identity it has in one Execution Directory,
/// and where it was found.
struct Candidate {
    id: SkillId,
    directory: PathBuf,
    scope: &'static str,
}

fn skills_directory(root: &Path) -> PathBuf {
    root.join(".agents").join("skills")
}

/// The project's `.agents/skills` directories of `execution_directory`, closest first: its own
/// and each above it up to the Repository's root, or only its own outside one.
fn project_skill_directories(execution_directory: &Path) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    for directory in execution_directory.ancestors() {
        directories.push(skills_directory(directory));
        // A Worktree's root holds a `.git` file, and a Repository's a `.git` directory.
        if directory.join(".git").exists() {
            return directories;
        }
    }
    vec![skills_directory(execution_directory)]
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
    /// The frontmatter `text` opens with, or why it has none Shaman can read.
    fn read(text: &str) -> Result<Self, String> {
        let (yaml, _) =
            split_frontmatter(text).ok_or_else(|| "opens with no YAML frontmatter".to_owned())?;
        let documents = YamlLoader::load_from_str(yaml)
            .map_err(|error| format!("has frontmatter that is not YAML: {error}"))?;
        let Some(fields) = documents
            .first()
            .filter(|document| document.as_hash().is_some())
        else {
            return Err("has frontmatter that names nothing".to_owned());
        };
        let name = fields["name"].as_str().map(str::trim).unwrap_or_default();
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            return Err("names no skill, or one with whitespace in its name".to_owned());
        }
        Ok(Self {
            name: name.to_owned(),
            description: fields["description"]
                .as_str()
                .map(str::trim)
                .unwrap_or_default()
                .to_owned(),
            user_invocable: !matches!(fields["user-invocable"], Yaml::Boolean(false)),
        })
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
fn read_skill_file(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => "has no SKILL.md any more".to_owned(),
        _ => format!("could not be read: {error}"),
    })?;
    let mut bytes = Vec::new();
    // One byte past the bound tells a file at it from one beyond it, however it grew meanwhile.
    file.take(MAX_SKILL_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("could not be read: {error}"))?;
    if bytes.len() as u64 > MAX_SKILL_FILE_BYTES {
        return Err(format!(
            "has a SKILL.md larger than {} KiB",
            MAX_SKILL_FILE_BYTES / 1024
        ));
    }
    String::from_utf8(bytes).map_err(|_| "has a SKILL.md that is not UTF-8 text".to_owned())
}

/// The block a Skill in `directory` stands ahead of a Prompt as: its name, its directory, and the
/// instructions its `SKILL.md` holds below its frontmatter.
fn skill_block(directory: &Path) -> Result<String, String> {
    let text = read_skill_file(&directory.join(SKILL_FILE))?;
    let skill = Frontmatter::read(&text)?;
    let (_, body) = split_frontmatter(&text).expect("frontmatter that was read stands");
    Ok(format!(
        "<skill>\n<name>{}</name>\n<path>{}</path>\n{}\n</skill>",
        skill.name,
        directory.display(),
        body.trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter_names_the_skill_and_says_whether_the_user_may_invoke_it() {
        let read = Frontmatter::read(
            "---\nname: pdf\ndescription: >\n  Reads and\n  writes PDFs.\nuser-invocable: false\n\
             disable-model-invocation: true\nmetadata:\n  tags: [a, b]\n---\n# PDF\n",
        )
        .expect("the frontmatter reads");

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
        let read = Frontmatter::read("---\nname: 'review'\n---\nBody").unwrap();

        assert!(read.user_invocable);
        assert_eq!(read.description, "");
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
