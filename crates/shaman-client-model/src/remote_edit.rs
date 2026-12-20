//! Private remote edits and the independent receipt for accepted work.
use crate::client::ClientModel;
use shaman_protocol::{Remote, RemoteEdit};
use uuid::Uuid;

pub const CHANGED: &str = "Remote changed. Cancel and review it again.";
pub const UNKNOWN: &str = "Could not confirm the edit. Check the remote before editing again.";
pub type Answer = (Uuid, Result<(), String>);

#[derive(Default, Debug, Clone)]
pub struct Editor {
    pub draft: Option<RemoteEdit>,
    pub error: Option<String>,
    pending: Option<Uuid>,
    queued: Option<RemoteEdit>,
}

impl Editor {
    pub(crate) fn observe(&mut self, remotes: &[Remote]) {
        if !self.busy()
            && self
                .draft
                .as_ref()
                .is_some_and(|edit| !remotes.iter().any(|r| edit.matches(r)))
        {
            self.error = Some(CHANGED.into());
        }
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
    pub fn cycle(&mut self, forward: bool) {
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
    } else if name.trim().is_empty() {
        Some("Enter a name.")
    } else if name.trim() != name {
        Some("Remove spaces at the start or end.")
    } else if shaman_protocol::names_everywhere(name) {
        Some("Everywhere is reserved. Choose another name.")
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
    pub fn save_remote(&mut self) -> bool {
        let Some(edit) = self.access_reading.editor.draft.clone() else {
            return false;
        };
        let error = problem(&edit, self.remotes().listed());
        let editor = self.remote_editor();
        if editor.busy() {
            return false;
        }
        editor.error = error.map(String::from);
        if error.is_some() {
            return false;
        }
        editor.pending = Some(edit.id);
        editor.queued = Some(edit);
        true
    }
}
