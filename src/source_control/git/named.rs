//! A Worktree an Agent names outright for a brokered Subagent: the location
//! `.worktrees/<name>` beneath the managed container, and the branch a
//! Managed Worktree of that name takes. A name already taken is never
//! numbered: a Worktree standing there is reused, a branch surviving without
//! its location is recovered there, and only where neither stands is a new
//! one planned.
use super::*;
use crate::source_control::{NamedCheckout, NamedCheckoutRefusal};

/// What stands at a named Worktree's location.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AtLocation {
    /// Nothing, not even a dangling link.
    Nothing,
    /// A Worktree of the Repository, rooted there.
    Worktree,
    /// Anything else: a file, a link, a plain directory, or another
    /// Repository's checkout.
    Other,
}

/// What a name comes to where nothing stands at its location.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum Vacant {
    /// A new Managed Worktree is made there, on `branch`.
    Create { branch: String },
    /// The Worktree is recovered there from `branch`'s tip.
    Recover { branch: String },
}

/// What `name` comes to where nothing stands at its location `location`,
/// held by another stored preparation's plan where `reserved`, beside the
/// `existing` branches and the branches `checked_out`, each in the Worktree
/// rooted where it names, the location's own registration left out.
pub(super) fn judge_vacant(
    name: &str,
    location: &Path,
    reserved: bool,
    existing: &[String],
    checked_out: &[(String, PathBuf)],
) -> Result<Vacant, NamedCheckoutRefusal> {
    if reserved {
        return Err(NamedCheckoutRefusal::Reserved {
            location: location.to_owned(),
        });
    }
    let branch = branches::managed_branch(existing, name);
    if existing.contains(&branch) {
        if let Some((_, at)) = checked_out.iter().find(|(held, _)| *held == branch) {
            return Err(NamedCheckoutRefusal::CheckedOutElsewhere {
                branch,
                location: location.to_owned(),
                at: at.clone(),
            });
        }
        return Ok(Vacant::Recover { branch });
    }
    if let Some((existing, clash)) = branches::conflicting(existing, &branch) {
        return Err(NamedCheckoutRefusal::BranchConflict {
            existing: existing.clone(),
            branch,
            clash,
        });
    }
    Ok(Vacant::Create { branch })
}

impl GitSourceControl {
    /// [`SourceControl::find_named_checkout`] for Git.
    pub(super) async fn find_named(
        &self,
        id: PreparationId,
        source: &ResolvedWorkspace,
        name: &str,
        reserved: &[PathBuf],
    ) -> Result<NamedCheckout, NamedCheckoutRefusal> {
        let unavailable = NamedCheckoutRefusal::Unavailable;
        let repository = source
            .workspace
            .repository
            .as_deref()
            .ok_or_else(|| unavailable("A Repository is required".to_owned()))?;
        let root = managed_root(repository).map_err(unavailable)?;
        let source_path = self
            .source_path(source, repository, root)
            .await
            .map_err(unavailable)?;
        let destination = root.join(MANAGED_WORKTREE_DIRECTORY).join(name);
        let location = canonical_checkout_path(&destination);
        match self.at_location(repository, &destination, &location).await {
            AtLocation::Worktree => return Ok(NamedCheckout::Reuse(location)),
            AtLocation::Other => return Err(NamedCheckoutRefusal::NotAWorktree { location }),
            AtLocation::Nothing => {}
        }
        let existing = self.branch_names(source_path).await.map_err(unavailable)?;
        let checked_out = self
            .listed_worktrees(repository)
            .await
            .map_err(unavailable)?
            .into_iter()
            .filter_map(|entry| match entry.revision {
                Some(CheckoutRevision::Branch { name, .. }) => {
                    Some((name, canonical_checkout_path(&entry.root)))
                }
                _ => None,
            })
            // A registration left at the location itself, its directory gone,
            // is what recovery there replaces.
            .filter(|(_, at)| *at != location)
            .collect::<Vec<_>>();
        match judge_vacant(
            name,
            &location,
            reserved.contains(&destination),
            &existing,
            &checked_out,
        )? {
            Vacant::Recover { branch } => Ok(NamedCheckout::Recover {
                checkout: CheckoutAssociation {
                    recovery_revision: Some(CheckoutRevision::Branch {
                        name: branch.clone(),
                        commit: None,
                    }),
                    reclaim: None,
                    id: CheckoutId::from_root(&repository.id, &location),
                    repository: repository.id.clone(),
                    root: location,
                    kind: CheckoutKind::Linked,
                },
                branch,
            }),
            Vacant::Create { branch } => {
                let captured = self
                    .capture_source(id, repository, source_path)
                    .await
                    .map_err(unavailable)?;
                Ok(NamedCheckout::Create(Box::new(captured.plan(
                    id,
                    repository,
                    destination,
                    branch,
                ))))
            }
        }
    }

    /// What stands at `destination`, a named Worktree's location, which
    /// reads as `location` once canonical: a Worktree of `repository` only
    /// where one is rooted there.
    async fn at_location(
        &self,
        repository: &Repository,
        destination: &Path,
        location: &Path,
    ) -> AtLocation {
        match std::fs::symlink_metadata(destination) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => AtLocation::Nothing,
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                let found = self.discover(destination).await;
                match found.checkout {
                    Some(checkout)
                        if checkout.kind == CheckoutKind::Linked
                            && checkout.repository == repository.id
                            && checkout.root == location =>
                    {
                        AtLocation::Worktree
                    }
                    _ => AtLocation::Other,
                }
            }
            _ => AtLocation::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source_control::BranchClash;

    fn location() -> PathBuf {
        let root = if cfg!(windows) {
            PathBuf::from(r"C:\repository")
        } else {
            PathBuf::from("/repository")
        };
        root.join(".worktrees").join("impl-936")
    }

    fn judged(
        reserved: bool,
        existing: &[&str],
        checked_out: &[(&str, PathBuf)],
    ) -> Result<Vacant, NamedCheckoutRefusal> {
        let existing = existing
            .iter()
            .map(|&name| name.to_owned())
            .collect::<Vec<_>>();
        let checked_out = checked_out
            .iter()
            .map(|(branch, at)| ((*branch).to_owned(), at.clone()))
            .collect::<Vec<_>>();
        judge_vacant("impl-936", &location(), reserved, &existing, &checked_out)
    }

    #[test]
    fn a_name_nothing_holds_makes_a_new_managed_worktree_on_its_branch() {
        assert_eq!(
            judged(false, &["main", "feature/other"], &[]),
            Ok(Vacant::Create {
                branch: "feature/impl-936".to_owned()
            })
        );
        assert_eq!(
            judged(false, &["main", "feature"], &[]),
            Ok(Vacant::Create {
                branch: "feature-impl-936".to_owned()
            }),
            "a branch named `feature` moves the name out from under it"
        );
    }

    #[test]
    fn a_retained_branch_checked_out_nowhere_is_recovered_at_the_location() {
        assert_eq!(
            judged(false, &["main", "feature/impl-936"], &[]),
            Ok(Vacant::Recover {
                branch: "feature/impl-936".to_owned()
            })
        );
        assert_eq!(
            judged(false, &["main", "feature", "feature-impl-936"], &[]),
            Ok(Vacant::Recover {
                branch: "feature-impl-936".to_owned()
            })
        );
    }

    #[test]
    fn a_branch_checked_out_in_another_worktree_is_refused_saying_where() {
        let main = location()
            .parent()
            .and_then(Path::parent)
            .expect("the location stands beneath the root")
            .to_owned();
        assert_eq!(
            judged(
                false,
                &["main", "feature/impl-936"],
                &[("main", location()), ("feature/impl-936", main.clone())],
            ),
            Err(NamedCheckoutRefusal::CheckedOutElsewhere {
                branch: "feature/impl-936".to_owned(),
                location: location(),
                at: main,
            })
        );
    }

    #[test]
    fn a_branch_git_would_refuse_beside_another_is_refused_naming_it_and_how() {
        for (existing, branch, clash) in [
            (
                "feature/Impl-936",
                "feature/impl-936",
                BranchClash::CaseVariant,
            ),
            (
                "FEATURE/IMPL-936",
                "feature/impl-936",
                BranchClash::CaseVariant,
            ),
            (
                "feature/impl-936/old",
                "feature/impl-936",
                BranchClash::Beneath,
            ),
            (
                "feature-impl-936/old",
                "feature-impl-936",
                BranchClash::Beneath,
            ),
        ] {
            let mut branches = vec!["main", existing];
            if branch.starts_with("feature-") {
                branches.push("feature");
            }
            assert_eq!(
                judged(false, &branches, &[]),
                Err(NamedCheckoutRefusal::BranchConflict {
                    branch: branch.to_owned(),
                    existing: existing.to_owned(),
                    clash,
                }),
                "{existing}"
            );
        }
    }

    #[test]
    fn a_location_another_preparation_means_to_make_is_refused() {
        assert_eq!(
            judged(true, &["feature/impl-936"], &[]),
            Err(NamedCheckoutRefusal::Reserved {
                location: location()
            })
        );
    }
}
