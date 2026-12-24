//! What every plan of a new Managed Worktree captures of its source before it
//! names anything: the Repository's managed root, the checkout it starts
//! from, the commit and exact branch that checkout stands at, and the
//! branches a new one is named beside.
use super::*;

/// The root a Repository's managed container stands beneath: its main
/// checkout's, or a bare Repository's own. A Repository whose main checkout
/// is not known has none, and no Managed Worktree is made of it.
pub(super) fn managed_root(repository: &Repository) -> Result<&PathBuf, String> {
    match &repository.location {
        RepositoryLocation::Main { root } | RepositoryLocation::Bare { root } => Ok(root),
        RepositoryLocation::UnknownMain | RepositoryLocation::Unknown => {
            Err("Managed creation requires the main checkout location".to_owned())
        }
    }
}

/// The source a plan captured: where it starts from, the commit and exact
/// branch that stood there, and every local branch beside it.
pub(super) struct CapturedSource {
    source_path: PathBuf,
    source_branch: Option<String>,
    commit: String,
    pub(super) branches: Vec<String>,
}

impl CapturedSource {
    /// The plan of a new Managed Worktree at `destination` on `branch`, made
    /// from this source under the identity `id`.
    pub(super) fn plan(
        self,
        id: PreparationId,
        repository: &Repository,
        destination: PathBuf,
        branch: String,
    ) -> PreparedCheckout {
        PreparedCheckout {
            id,
            persisted_at: SessionTimestamp::now(),
            source: ExecutionDirectory {
                path: self.source_path,
            },
            repository: repository.clone(),
            destination: ExecutionDirectory { path: destination },
            plan: CheckoutPreparationPlan::Git {
                branch,
                source_commit: self.commit,
                source_branch: self.source_branch,
            },
            checkout_created: false,
            ready: false,
            intended_session: SessionId::new(),
            admitted_session: None,
            begins_no_session: false,
        }
    }
}

impl GitSourceControl {
    /// The directory `source` starts a new Worktree from — its Execution
    /// Directory, or the managed root `root` where it names none — held to
    /// still belonging to `repository`.
    pub(super) async fn source_path<'a>(
        &self,
        source: &'a ResolvedWorkspace,
        repository: &Repository,
        root: &'a Path,
    ) -> Result<&'a Path, String> {
        let source_path = source
            .execution_directory
            .as_ref()
            .map(|d| d.path.as_path())
            .unwrap_or(root);
        if self.common(source_path).await?.as_ref() != Some(&repository.metadata_directory) {
            return Err("The source checkout no longer belongs to this Repository".to_owned());
        }
        Ok(source_path)
    }

    /// Captures what `source_path` stands at for a plan under the identity
    /// `id`, which must be unused, and the branches a new one is named
    /// beside.
    pub(super) async fn capture_source(
        &self,
        id: PreparationId,
        repository: &Repository,
        source_path: &Path,
    ) -> Result<CapturedSource, String> {
        let ownership_ref = format!("refs/shaman/preparations/{}", id.0.simple());
        if self
            .text(
                &repository.metadata_directory,
                &["rev-parse", "--verify", &ownership_ref],
            )
            .await?
            .is_some()
        {
            return Err(
                "Worktree preparation identity was already used; retry Session creation with the original Prompt"
                    .to_owned(),
            );
        }
        // Capture the commit and exact symbolic source together. In particular,
        // never rediscover a branch by looking for another ref at the same commit:
        // several branches may legitimately share it.
        let source_reference = self
            .text(source_path, &["symbolic-ref", "--quiet", "HEAD"])
            .await?;
        let source_branch = source_reference
            .as_deref()
            .and_then(|reference| reference.strip_prefix("refs/heads/"))
            .map(str::to_owned);
        let commit = self
            .text(source_path, &["rev-parse", "--verify", "HEAD^{commit}"])
            .await?
            .ok_or("A usable local source commit is required; this Repository may be unborn")?;
        let confirmed_reference = self
            .text(source_path, &["symbolic-ref", "--quiet", "HEAD"])
            .await?;
        let confirmed_commit = self
            .text(source_path, &["rev-parse", "--verify", "HEAD^{commit}"])
            .await?;
        if confirmed_reference != source_reference || confirmed_commit.as_deref() != Some(&commit) {
            return Err("The source checkout changed while its Worktree was being planned; retry preparation".into());
        }
        let branches = self.branch_names(source_path).await?;
        Ok(CapturedSource {
            source_path: source_path.to_owned(),
            source_branch,
            commit,
            branches,
        })
    }
}
