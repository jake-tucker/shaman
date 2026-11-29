//! Where a Client's Sessions work, as each Server it reads last said: the
//! Checkout State of every Worktree its Session catalog represents, read
//! live, and how each Server spells and names its paths. A Session's header,
//! a Sidebar row and a picker all read them, in every Client, so they are
//! kept here and taken from the events [`crate::client::ClientModel::apply`]
//! is handed, every Origin's.
//!
//! The words a Checkout State is said in are here too
//! ([`CheckoutStateReading`], [`CheckoutStateLabel`]): what HEAD stands on,
//! the glyph that leads it, and a linked Worktree's own label. How a reading
//! is cut to the room a surface has is that Client's own.

use std::collections::HashMap;
use std::path::Path;

use shaman_protocol::{
    CheckoutId, CheckoutKind, CheckoutRevision, CheckoutSummary, Outlook,
    SourceControlAvailability, WorkspacePaths,
};

use crate::events::ManagedEvent;

/// What a Client knows of where its Sessions work, Origin by Origin.
#[derive(Clone, Debug, Default)]
pub struct KnownPlaces {
    /// The owning Server's current reading of each Worktree its catalog
    /// represents, by the Origin that said it.
    checkout_states: HashMap<(Outlook, CheckoutId), CheckoutSummary>,
    /// How each Server the Client has heard from spells and names its paths.
    workspace_paths: HashMap<Outlook, WorkspacePaths>,
}

impl KnownPlaces {
    /// Takes what an event of `origin`'s says of where its Sessions work: its
    /// path facts as it answers, a catalog's snapshot whole, with its path
    /// facts, and one Worktree's reading as it changes. Anything else leaves
    /// them as they stand.
    pub(crate) fn take(&mut self, origin: &Outlook, event: &ManagedEvent) {
        match event {
            ManagedEvent::Connected(health) => {
                self.workspace_paths
                    .insert(origin.clone(), health.workspace_paths.clone());
            }
            ManagedEvent::SessionCatalogReconciled(snapshot) => {
                self.workspace_paths
                    .insert(origin.clone(), snapshot.workspace_paths.clone());
                self.checkout_states
                    .retain(|(checkout_origin, _), _| checkout_origin != origin);
                self.checkout_states
                    .extend(snapshot.checkout_states.iter().map(|checkout| {
                        (
                            (origin.clone(), checkout.association.id.clone()),
                            checkout.clone(),
                        )
                    }));
            }
            ManagedEvent::CheckoutStateChanged(changed) => {
                let reference = (origin.clone(), changed.checkout_id.clone());
                match &changed.checkout_state {
                    Some(checkout) => {
                        self.checkout_states.insert(reference, checkout.clone());
                    }
                    None => {
                        self.checkout_states.remove(&reference);
                    }
                }
            }
            _ => {}
        }
    }

    /// Forgets all `origin` said, as its Pairing ends: reaching it again takes
    /// a new Invite, so nothing it said survives.
    pub(crate) fn forget(&mut self, origin: &Outlook) {
        self.workspace_paths.remove(origin);
        self.checkout_states
            .retain(|(checkout_origin, _), _| checkout_origin != origin);
    }

    /// `origin`'s current reading of the Worktree `checkout_id` names, where
    /// its catalog has one.
    pub fn checkout_state(
        &self,
        origin: &Outlook,
        checkout_id: &CheckoutId,
    ) -> Option<&CheckoutSummary> {
        self.checkout_states
            .get(&(origin.clone(), checkout_id.clone()))
    }

    /// Every path fact a Server has answered with, by its Origin.
    pub fn workspace_paths(&self) -> &HashMap<Outlook, WorkspacePaths> {
        &self.workspace_paths
    }

    /// The path facts a path of `origin`'s is spelled by: the ones its own
    /// Server answered with, or, for the Client's own Server alone, which runs
    /// on this very machine, the ones this machine has. A Remote that has not
    /// yet answered has none, and its paths are left exactly as it spelled
    /// them rather than read with the Client's own syntax.
    pub fn paths_for(&self, origin: &Outlook) -> Option<WorkspacePaths> {
        self.workspace_paths
            .get(origin)
            .cloned()
            .or_else(|| (origin == &Outlook::Local).then(WorkspacePaths::default))
    }

    /// The name of the directory `path` names, in `origin`'s own syntax where
    /// its facts are known, and otherwise its last component.
    pub fn workspace_name(&self, origin: &Outlook, path: &Path) -> String {
        self.paths_for(origin)
            .map_or_else(|| workspace_name(path), |paths| paths.name(path))
    }
}

/// The Workspace as a Sidebar row names it where its Server's path facts are
/// not known: its last path component, which is the directory a reader thinks
/// of the work as being in. A root path has no such component, so it stands
/// for itself.
pub fn workspace_name(workspace: &Path) -> String {
    workspace
        .file_name()
        .map_or_else(
            || workspace.as_os_str().to_string_lossy(),
            |name| name.to_string_lossy(),
        )
        .into_owned()
}

/// One Worktree's Checkout State as every surface reads it: whether it is the
/// main Worktree or a linked one, and the revision its HEAD names, which is
/// `None` where that could not be read and is then marked unavailable. A
/// Session's reading and a Directory Browser row's both come to this, so they
/// are drawn by one hand.
#[derive(Clone, Copy, Debug)]
pub struct CheckoutStateReading<'a> {
    pub kind: CheckoutKind,
    pub revision: Option<&'a CheckoutRevision>,
}

impl<'a> CheckoutStateReading<'a> {
    /// Nothing at all where the Worktree's source control was never detected:
    /// a directory outside source control has no Checkout State to present.
    pub fn of(reading: &'a CheckoutSummary) -> Option<Self> {
        let revision = match &reading.availability {
            SourceControlAvailability::NotDetected => return None,
            SourceControlAvailability::Unavailable { .. } => None,
            SourceControlAvailability::Available => reading.revision.as_ref(),
            SourceControlAvailability::Unknown => None,
        };
        Some(Self {
            kind: reading.association.kind,
            revision,
        })
    }

    /// What leads the reading where a Client draws Icons: what HEAD stands
    /// on, which also tells a linked Worktree apart; nothing where the reading
    /// could not be taken.
    pub fn mark(self) -> Option<CheckoutMark> {
        match self.revision? {
            CheckoutRevision::Branch { .. } => Some(match self.kind {
                CheckoutKind::Main | CheckoutKind::Unknown => CheckoutMark::Branch,
                CheckoutKind::Linked => CheckoutMark::Worktree,
            }),
            CheckoutRevision::Detached { .. } => Some(CheckoutMark::Commit),
            CheckoutRevision::Unknown => None,
        }
    }

    /// Whether HEAD stands on a branch: a detached commit or an unreadable
    /// Worktree is not orientation, and a Session's header names neither.
    pub fn on_a_branch(self) -> bool {
        matches!(self.revision, Some(CheckoutRevision::Branch { .. }))
    }
}

/// What HEAD stands on, as the Icon leading a Checkout State says it: each
/// Client draws it in the Icon Catalog's glyph for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckoutMark {
    /// A branch of the main Worktree, or of one whose kind is not known.
    Branch,
    /// A branch of a linked Worktree.
    Worktree,
    /// A detached commit.
    Commit,
}

/// A Worktree's Checkout State as every surface presenting one spells it: the
/// branch it stands on, the commit a detached head stands at, or the plain
/// fact that the reading could not be taken. The Sidebar, the Landing, the
/// Worktree Selector, a Session's header, and the Directory Browser all read
/// the same Checkout States, so they say them in one voice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckoutStateLabel {
    /// What HEAD stands on.
    pub state: String,
    /// A linked Worktree's own label, kept apart from the state so a long
    /// branch name is what a cut takes, leaving the label standing.
    pub suffix: &'static str,
}

/// How fully a surface spells a Checkout State out.
///
/// The Sidebar, the Landing, and a Session header present the Worktree their
/// reader is already standing in, where the branch is orientation and the rest
/// is noise. The Worktree Selector presents Worktrees the reader is choosing
/// between, where a branch with nothing committed to it yet and a head that is
/// on no branch at all are exactly what tells two rows apart, so it says both
/// in words and gives a detached commit a column more to be distinct by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckoutStateForm {
    Standing,
    Choosing,
}

impl CheckoutStateLabel {
    /// `reading` spelled in `form`, where it presents a Checkout State at all.
    pub fn read_in(reading: &CheckoutSummary, form: CheckoutStateForm) -> Option<Self> {
        CheckoutStateReading::of(reading).map(|reading| Self::spell(reading, form))
    }

    pub fn spell(reading: CheckoutStateReading<'_>, form: CheckoutStateForm) -> Self {
        match reading.revision {
            // The main working copy needs no label of its own.
            Some(CheckoutRevision::Branch { name, commit }) => Self {
                state: match form {
                    CheckoutStateForm::Choosing if commit.is_none() => {
                        format!("{name} (unborn)")
                    }
                    _ => name.clone(),
                },
                suffix: match reading.kind {
                    CheckoutKind::Main => "",
                    CheckoutKind::Linked => " (worktree)",
                    CheckoutKind::Unknown => "",
                },
            },
            Some(CheckoutRevision::Detached { commit }) => Self {
                state: match form {
                    CheckoutStateForm::Standing => commit.chars().take(7).collect(),
                    CheckoutStateForm::Choosing => {
                        format!("detached {}", commit.chars().take(8).collect::<String>())
                    }
                },
                suffix: "",
            },
            None => Self {
                state: "[unavailable]".to_owned(),
                suffix: "",
            },
            Some(CheckoutRevision::Unknown) => Self {
                state: "[unknown]".to_owned(),
                suffix: "",
            },
        }
    }

    /// The whole of it: the state and the label after it.
    pub fn text(&self) -> String {
        format!("{}{}", self.state, self.suffix)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use shaman_protocol::{
        CheckoutAssociation, CheckoutStateChanged, PathStyle, RepositoryId, SessionCatalogRevision,
        SessionCatalogSnapshot,
    };

    use super::*;
    use crate::entrance::ClientEvent;
    use crate::fixtures::{apply, model, moment};

    fn on_branch(id: &str, kind: CheckoutKind, branch: &str) -> CheckoutSummary {
        CheckoutSummary {
            association: CheckoutAssociation {
                recovery_revision: None,
                reclaim: None,
                id: CheckoutId(id.to_owned()),
                repository: RepositoryId("repository".to_owned()),
                root: PathBuf::from(id),
                kind,
            },
            revision: Some(CheckoutRevision::Branch {
                name: branch.to_owned(),
                commit: Some("0123456789".to_owned()),
            }),
            availability: SourceControlAvailability::Available,
        }
    }

    fn reconciled(paths: WorkspacePaths, checkouts: Vec<CheckoutSummary>) -> ManagedEvent {
        ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
            workspace_paths: paths,
            revision: SessionCatalogRevision::INITIAL,
            session_ids: Vec::new(),
            checkout_states: checkouts,
        })
    }

    fn lifecycle(event: ManagedEvent) -> ClientEvent {
        ClientEvent::Lifecycle {
            event: Box::new(event),
            worktree_intended: false,
            moment: moment(),
        }
    }

    fn catalog(origin: &Outlook, event: ManagedEvent) -> ClientEvent {
        ClientEvent::Catalog {
            origin: origin.clone(),
            event: Box::new(event),
            moment: moment(),
        }
    }

    #[test]
    fn each_origins_checkout_states_are_taken_whole_and_then_as_they_change() {
        let mut model = model();
        let studio = Outlook::Remote("studio".to_owned());
        let local = on_branch("here", CheckoutKind::Main, "main");
        let remote = on_branch("there", CheckoutKind::Linked, "feature");
        apply(
            &mut model,
            lifecycle(reconciled(WorkspacePaths::default(), vec![local.clone()])),
        );
        apply(
            &mut model,
            catalog(
                &studio,
                reconciled(WorkspacePaths::default(), vec![remote.clone()]),
            ),
        );
        let places = model.places();
        assert_eq!(
            places.checkout_state(&Outlook::Local, &local.association.id),
            Some(&local)
        );
        assert_eq!(
            places.checkout_state(&studio, &remote.association.id),
            Some(&remote)
        );
        assert_eq!(
            places.checkout_state(&Outlook::Local, &remote.association.id),
            None,
            "one Origin's reading is not another's"
        );

        let moved = on_branch("there", CheckoutKind::Linked, "renamed");
        apply(
            &mut model,
            catalog(
                &studio,
                ManagedEvent::CheckoutStateChanged(CheckoutStateChanged {
                    checkout_id: moved.association.id.clone(),
                    checkout_state: Some(moved.clone()),
                }),
            ),
        );
        assert_eq!(
            model
                .places()
                .checkout_state(&studio, &moved.association.id),
            Some(&moved)
        );
        apply(
            &mut model,
            lifecycle(ManagedEvent::CheckoutStateChanged(CheckoutStateChanged {
                checkout_id: local.association.id.clone(),
                checkout_state: None,
            })),
        );
        assert_eq!(
            model
                .places()
                .checkout_state(&Outlook::Local, &local.association.id),
            None,
            "a reading withdrawn is gone"
        );

        // A snapshot is the whole: what it does not hold of its Origin is gone.
        apply(
            &mut model,
            catalog(&studio, reconciled(WorkspacePaths::default(), Vec::new())),
        );
        assert_eq!(
            model
                .places()
                .checkout_state(&studio, &moved.association.id),
            None
        );
    }

    #[test]
    fn a_path_is_named_in_its_own_servers_syntax_where_that_server_has_said_it() {
        let mut model = model();
        let studio = Outlook::Remote("studio".to_owned());
        let windows = WorkspacePaths {
            style: PathStyle::Windows,
            ..WorkspacePaths::default()
        };
        let path = Path::new(r"C:\Users\someone\work\shaman");
        assert!(
            model.places().paths_for(&studio).is_none(),
            "a Remote that has not answered has no path facts"
        );
        assert!(model.places().paths_for(&Outlook::Local).is_some());
        apply(
            &mut model,
            catalog(&studio, reconciled(windows, Vec::new())),
        );
        assert_eq!(model.places().workspace_name(&studio, path), "shaman");
    }

    #[test]
    fn a_checkout_state_is_said_in_one_voice() {
        let linked = on_branch("there", CheckoutKind::Linked, "feature");
        let reading = CheckoutStateReading::of(&linked).unwrap();
        assert_eq!(reading.mark(), Some(CheckoutMark::Worktree));
        assert!(reading.on_a_branch());
        let label = CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing);
        assert_eq!(label.text(), "feature (worktree)");

        let mut detached = on_branch("here", CheckoutKind::Main, "main");
        detached.revision = Some(CheckoutRevision::Detached {
            commit: "0123456789".to_owned(),
        });
        let reading = CheckoutStateReading::of(&detached).unwrap();
        assert_eq!(reading.mark(), Some(CheckoutMark::Commit));
        assert!(!reading.on_a_branch());
        assert_eq!(
            CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing).text(),
            "0123456"
        );

        let mut outside = detached;
        outside.availability = SourceControlAvailability::NotDetected;
        assert!(CheckoutStateReading::of(&outside).is_none());
    }
}
