//! Private remote edits and the independent receipt for accepted work.
use crate::client::ClientModel;
use shaman_protocol::{Remote, RemoteEdit};
use uuid::Uuid;

pub const REMOVED: &str = "The remote was removed. Editing stopped.";
pub const CHANGED: &str = "Remote changed. Cancel and review it again.";
pub const UNKNOWN: &str = "Could not confirm the edit. Check the remote before editing again.";
pub type Answer = (Uuid, Result<(), String>);

#[derive(Default, Debug, Clone)]
pub struct Editor {
    draft: Option<RemoteEdit>,
    error: Option<String>,
    pending: Option<Uuid>,
    queued: Option<RemoteEdit>,
}

impl Editor {
    pub fn draft(&self) -> Option<&RemoteEdit> {
        self.draft.as_ref()
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    /// Explain a closed editor where the draft used to be.
    pub fn notice(&self) -> Option<&str> {
        self.error().filter(|_| self.draft.is_none())
    }
    pub fn editing(&self, pin: &str) -> bool {
        self.draft().is_some_and(|e| e.fingerprint == pin)
    }
    pub fn row<'a>(&self, listed: &'a [Remote]) -> Option<&'a Remote> {
        let edit = self.draft()?;
        let mut same = listed.iter().filter(|r| r.fingerprint == edit.fingerprint);
        same.clone()
            .find(|r| r.name == edit.reviewed_name)
            .or_else(|| same.next())
    }
    pub fn for_row(&self, remote: &Remote, listed: &[Remote]) -> Option<&RemoteEdit> {
        self.draft().filter(|_| self.row(listed) == Some(remote))
    }
    pub(crate) fn observe(&mut self, remotes: &[Remote]) {
        if self.draft.is_none() {
            return;
        }
        if self.row(remotes).is_none() {
            self.close();
            self.error = Some(REMOVED.to_owned());
        } else if !self.busy()
            && self
                .draft()
                .is_some_and(|edit| !remotes.iter().any(|r| edit.matches(r)))
        {
            self.error = Some(CHANGED.into());
        }
    }
    fn change(&mut self, mutate: impl FnOnce(&mut RemoteEdit)) {
        if !self.busy()
            && let Some(edit) = &mut self.draft
        {
            mutate(edit);
        }
    }
    pub fn set_name(&mut self, name: &str) {
        self.change(|edit| name.clone_into(&mut edit.name));
    }
    pub fn insert(&mut self, text: &str) {
        self.change(|edit| edit.name.push_str(text));
    }
    pub fn delete_backward(&mut self) {
        self.change(|edit| {
            edit.name.pop();
        });
    }
    pub fn choose_icon(&mut self, icon: String) {
        self.change(|edit| edit.icon = Some(icon));
    }
    pub fn accepts(&self, id: Uuid) -> bool {
        self.pending == Some(id)
    }
    pub fn validate(&mut self, listed: &[Remote]) -> bool {
        let Some(edit) = self.draft() else {
            return false;
        };
        self.error = problem(edit, listed).map(String::from);
        self.error.is_none()
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn close(&mut self) {
        self.draft = None;
        self.error = None;
    }
    pub fn open(&mut self, remote: &Remote) {
        if self.busy() {
            return;
        }
        self.error = None;
        self.draft = Some(RemoteEdit {
            revision: remote.edit_revision,
            id: Uuid::new_v4(),
            reviewed_name: remote.name.clone(),
            fingerprint: remote.fingerprint.clone(),
            reviewed_icon: remote.icon.clone(),
            name: remote.name.clone(),
            icon: remote.icon.clone(),
        });
    }
    pub fn cycle_icon(&mut self, forward: bool) {
        if self.busy() {
            return;
        }
        if let Some(edit) = &mut self.draft {
            let names = shaman_icons::names();
            let at = names
                .iter()
                .position(|n| Some(*n) == edit.icon.as_deref())
                .map_or(0, |i| i + 1);
            let next = (at + if forward { 1 } else { names.len() }) % (names.len() + 1);
            edit.icon = next.checked_sub(1).map(|i| names[i].to_string());
        }
    }
    pub fn take(&mut self) -> Option<RemoteEdit> {
        self.queued.take()
    }
    /// Return a failure for the client to present after dismissal.
    pub fn finish(&mut self, (id, result): Answer) -> Option<String> {
        if self.pending != Some(id) {
            return None;
        }
        self.pending = None;
        let Some(edit) = &mut self.draft else {
            return result.err();
        };
        match result {
            Ok(()) => self.close(),
            Err(error) => {
                edit.id = Uuid::new_v4();
                self.error = Some(error);
            }
        }
        None
    }
}
pub fn problem(edit: &RemoteEdit, listed: &[Remote]) -> Option<&'static str> {
    let name = &edit.name;
    if !listed.iter().any(|r| edit.matches(r)) {
        Some(CHANGED)
    } else if let Err(error) = shaman_protocol::validate_remote_name(name) {
        use shaman_protocol::RemoteNameError::*;
        Some(match error {
            Blank => "Enter a name.",
            OuterWhitespace => "Remove spaces at the start or end.",
            Reserved => "Everywhere is reserved. Choose another name.",
        })
    } else if name != &edit.reviewed_name && listed.iter().any(|r| r.name == *name) {
        Some("That name is already in use.")
    } else {
        None
    }
}
impl ClientModel {
    pub fn remote_editor(&mut self) -> &mut Editor {
        &mut self.access_reading.editor
    }
}

impl Editor {
    pub(crate) fn submit(&mut self, listed: &[Remote]) -> bool {
        if self.busy() || !self.validate(listed) {
            return false;
        }
        let edit = self.draft().expect("validated draft").clone();
        self.pending = Some(edit.id);
        self.queued = Some(edit);
        true
    }
}
