//! Collecting `release-notes.json`: the stable tags of a checkout, and each one's notes as `git-cliff` renders them,
//! the way `release.yml` renders a draft release's notes.

use std::{path::Path, process::Command};

use anyhow::{Context, Result, bail};

use crate::{
    MAX_RELEASE_NOTES, PRODUCT, ReleaseNoteEntry, ReleaseNotes, ReleaseTrack, SCHEMA_VERSION,
    Version,
};

/// A stable release's tag, the version it names, and when it was tagged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaggedRelease {
    pub version: Version,
    pub tag: String,
    /// When the tag was made, as UTC ISO 8601: its tagger's date, or for a lightweight tag its commit's.
    pub published_at: String,
}

/// Every stable release tag (`vMAJOR.MINOR.PATCH`) of the checkout at `repo`, newest first.
pub fn stable_tags(repo: &Path) -> Result<Vec<TaggedRelease>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "for-each-ref",
            "--format=%(refname:strip=2)%09%(creatordate:unix)",
            "refs/tags",
        ])
        .output()
        .context("could not run git")?;
    if !output.status.success() {
        bail!(
            "git could not list the tags of {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let listing = String::from_utf8(output.stdout).context("git listed a tag that is not UTF-8")?;
    let mut tags = Vec::new();
    for line in listing.lines() {
        let Some((tag, seconds)) = line.split_once('\t') else {
            continue;
        };
        let Some(version) = Version::from_tag(tag) else {
            continue;
        };
        let seconds: i64 = seconds
            .trim()
            .parse()
            .with_context(|| format!("git gave {tag} the date {seconds:?}"))?;
        tags.push(TaggedRelease {
            version,
            tag: tag.to_owned(),
            published_at: utc_timestamp(seconds),
        });
    }
    tags.sort_by_key(|release| std::cmp::Reverse(release.version));
    Ok(tags)
}

/// The notes of the last [`MAX_RELEASE_NOTES`] stable releases up to and including `tag`, newest first, among the
/// stable `tags` of a checkout, newest first. `render` renders one release's notes given the tag of the stable
/// release before it, if any, and its own: as [`render_with_git_cliff`] does.
pub fn collect_release_notes(
    tags: &[TaggedRelease],
    tag: &str,
    mut render: impl FnMut(Option<&str>, &str) -> Result<String>,
) -> Result<ReleaseNotes> {
    let Some(start) = tags.iter().position(|release| release.tag == tag) else {
        bail!("{tag} is not a stable release tag of this checkout");
    };
    let mut releases = Vec::new();
    for (index, release) in tags.iter().enumerate().skip(start).take(MAX_RELEASE_NOTES) {
        let previous = tags.get(index + 1).map(|older| older.tag.as_str());
        let markdown = match previous {
            // As `release.yml` notes a draft release.
            None => "Initial release".to_owned(),
            Some(previous) => {
                let rendered = render(Some(previous), &release.tag)
                    .with_context(|| format!("could not render the notes of {}", release.tag))?;
                let rendered = rendered.trim();
                if rendered.is_empty() {
                    "No user-facing changes.".to_owned()
                } else {
                    rendered.to_owned()
                }
            }
        };
        releases.push(ReleaseNoteEntry {
            version: release.version,
            tag: release.tag.clone(),
            published_at: release.published_at.clone(),
            markdown,
        });
    }
    let notes = ReleaseNotes {
        schema_version: SCHEMA_VERSION,
        product: PRODUCT.to_owned(),
        track: ReleaseTrack::Stable.as_str().to_owned(),
        releases,
    };
    notes.validate()?;
    Ok(notes)
}

/// The notes of the release `tag` since the release `previous`, as `git-cliff` renders them from the checkout at
/// `repo` with its `cliff.toml`: `git cliff --strip all <previous>..<tag>`, exactly as `release.yml` runs it.
pub fn render_with_git_cliff(repo: &Path, previous: Option<&str>, tag: &str) -> Result<String> {
    let range = match previous {
        Some(previous) => format!("{previous}..{tag}"),
        None => tag.to_owned(),
    };
    let output = Command::new("git-cliff")
        .current_dir(repo)
        .args(["--strip", "all", &range])
        .output()
        .context("could not run git-cliff; install it with `cargo install git-cliff`")?;
    if !output.status.success() {
        bail!(
            "git-cliff could not render {range}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout).context("git-cliff rendered notes that are not UTF-8")
}

/// `seconds` since the Unix epoch as UTC ISO 8601, like `2026-12-04T15:00:00Z`.
pub fn utc_timestamp(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    // Howard Hinnant's days-to-civil, over the proleptic Gregorian calendar.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3_600,
        time % 3_600 / 60,
        time % 60
    )
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn spells_a_unix_time_as_utc_iso_8601() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc_timestamp(1_796_396_400), "2026-12-04T15:00:00Z");
        assert_eq!(utc_timestamp(4_102_444_799), "2099-12-31T23:59:59Z");
    }

    fn tagged(count: u64) -> Vec<TaggedRelease> {
        (0..count)
            .rev()
            .map(|patch| TaggedRelease {
                version: Version::new(0, 1, patch),
                tag: format!("v0.1.{patch}"),
                published_at: utc_timestamp(1_700_000_000 + patch as i64),
            })
            .collect()
    }

    #[test]
    fn collects_the_last_twenty_releases_up_to_the_tag_newest_first() {
        let tags = tagged(30);
        let mut asked = Vec::new();
        let notes = collect_release_notes(&tags, "v0.1.25", |previous, tag| {
            asked.push((previous.map(str::to_owned), tag.to_owned()));
            Ok(format!("### Fixes\n- {tag}\n"))
        })
        .unwrap();
        assert_eq!(notes.releases.len(), MAX_RELEASE_NOTES);
        assert_eq!(notes.releases[0].tag, "v0.1.25");
        assert_eq!(notes.releases[19].tag, "v0.1.6");
        assert_eq!(notes.releases[0].markdown, "### Fixes\n- v0.1.25");
        // Each release is rendered since the one before it, even the oldest carried.
        assert_eq!(asked[0], (Some("v0.1.24".to_owned()), "v0.1.25".to_owned()));
        assert_eq!(asked[19], (Some("v0.1.5".to_owned()), "v0.1.6".to_owned()));
        assert_eq!(notes.releases[0].published_at, tags[4].published_at);
    }

    #[test]
    fn notes_the_first_release_and_an_empty_one_as_release_yml_does() {
        let tags = tagged(2);
        let notes = collect_release_notes(&tags, "v0.1.1", |_, _| Ok("  \n".to_owned())).unwrap();
        assert_eq!(notes.releases[0].markdown, "No user-facing changes.");
        assert_eq!(notes.releases[1].markdown, "Initial release");
    }

    #[test]
    fn refuses_a_tag_the_checkout_does_not_have() {
        let error =
            collect_release_notes(&tagged(2), "v9.9.9", |_, _| Ok(String::new())).unwrap_err();
        assert!(error.to_string().contains("v9.9.9"), "{error}");
    }

    fn git(repo: &Path, args: &[&str], date: &str) {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .env("GIT_COMMITTER_DATE", date)
            .env("GIT_AUTHOR_DATE", date)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn lists_only_stable_tags_newest_first_with_their_tagging_dates() {
        let repo = tempfile::tempdir().unwrap();
        let repo = repo.path();
        git(repo, &["init", "--quiet"], "@1700000000 +0000");
        git(
            repo,
            &["commit", "--quiet", "--allow-empty", "-m", "feat: one"],
            "@1700000000 +0000",
        );
        git(
            repo,
            &["tag", "-a", "v0.9.0", "-m", "v0.9.0"],
            "@1700000100 +0000",
        );
        git(
            repo,
            &["commit", "--quiet", "--allow-empty", "-m", "fix: two"],
            "@1700000200 +0500",
        );
        // A lightweight tag is dated by its commit.
        git(repo, &["tag", "v0.10.0"], "@1700000300 +0000");
        git(
            repo,
            &["tag", "-a", "v0.11.0-rc.1", "-m", "rc"],
            "@1700000400 +0000",
        );
        git(
            repo,
            &["tag", "-a", "nightly", "-m", "nightly"],
            "@1700000500 +0000",
        );
        let tags = stable_tags(repo).unwrap();
        let names: Vec<_> = tags.iter().map(|release| release.tag.as_str()).collect();
        assert_eq!(names, ["v0.10.0", "v0.9.0"]);
        assert_eq!(tags[0].published_at, utc_timestamp(1_700_000_200));
        assert_eq!(tags[1].published_at, utc_timestamp(1_700_000_100));
    }
}
