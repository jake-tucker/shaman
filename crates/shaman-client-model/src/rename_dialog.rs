//! The rename dialog's shared state: a single-line Title editor opened over any
//! Session — the open Session or any Sidebar row — supporting manual editing,
//! live Title following until edited, character-limit validation, and optional
//! Title derivation where the Session's Origin offers one (spec E17, ADR-0084).

use shaman_protocol::{MAX_TITLE_CHARS, SessionReference, one_line_title, title_too_long};

use crate::remotes::RemoteRenames;

/// What a Client draws of an open rename dialog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RenameDialogView<'a> {
    pub session: &'a SessionReference,
    /// The Session's Icon catalog name, if any.
    pub icon: Option<&'a str>,
    pub text: &'a str,
    /// How many characters the Title takes once normalized onto one line,
    /// which is what [`MAX_TITLE_CHARS`] is measured against.
    pub kept_chars: usize,
    /// Whether the Session's Origin confirmed it would derive a Title proposal.
    pub offered: bool,
    /// Whether a Title derivation request is currently in flight.
    pub deriving: bool,
    /// Whether a save request is currently in flight.
    pub saving: bool,
    /// Validation error, derivation failure, or save refusal to show inside
    /// the dialog.
    pub error: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Offer {
    Asking,
    Offered,
    Withheld,
}

#[derive(Clone, Debug)]
struct Derivation {
    request_id: u64,
    before: String,
}

#[derive(Clone, Debug)]
struct Draft {
    session: SessionReference,
    icon: Option<String>,
    opening_id: u64,
    text: String,
    touched: bool,
    offer: Offer,
    deriving: Option<Derivation>,
    saving: bool,
    error: Option<String>,
}

/// Shared state machine for the Session rename dialog.
#[derive(Clone, Debug, Default)]
pub struct RenameDialog {
    next_id: u64,
    draft: Option<Draft>,
}

impl RenameDialog {
    fn next_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    /// Opens the dialog over `session`, prefilling the field with `title` (or
    /// `written`, when `/rename <text>` exceeded the limit and opened the
    /// dialog to be put right). Returns the opening id for the Origin's
    /// derivation-offer check.
    pub fn open(
        &mut self,
        session: SessionReference,
        title: &str,
        icon: Option<String>,
        written: Option<String>,
    ) -> u64 {
        let opening_id = self.next_id();
        let touched = written.is_some();
        let text = written.unwrap_or_else(|| title.to_owned());
        let error = touched.then(|| too_long(&text)).flatten();
        self.draft = Some(Draft {
            session,
            icon,
            opening_id,
            text,
            touched,
            offer: Offer::Asking,
            deriving: None,
            saving: false,
            error,
        });
        opening_id
    }

    pub fn is_open(&self) -> bool {
        self.draft.is_some()
    }

    /// Closes the dialog unconditionally, returning any in-flight derivation
    /// request id so the caller can cancel it.
    pub fn close(&mut self) -> Option<u64> {
        self.draft
            .take()
            .and_then(|draft| draft.deriving.map(|d| d.request_id))
    }

    /// The Session this dialog is renaming, if open.
    pub fn session(&self) -> Option<&SessionReference> {
        self.draft.as_ref().map(|draft| &draft.session)
    }

    /// The in-flight derivation request id, if any.
    pub fn derivation(&self) -> Option<u64> {
        self.draft
            .as_ref()
            .and_then(|draft| draft.deriving.as_ref())
            .map(|deriving| deriving.request_id)
    }

    /// Re-keys the target Session in one atomic pass when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Some(draft) = &mut self.draft {
            renames.apply_reference(&mut draft.session);
        }
    }

    pub fn view(&self) -> Option<RenameDialogView<'_>> {
        self.draft.as_ref().map(|draft| RenameDialogView {
            session: &draft.session,
            icon: draft.icon.as_deref(),
            text: &draft.text,
            kept_chars: one_line_title(&draft.text).chars().count(),
            offered: draft.offer == Offer::Offered,
            deriving: draft.deriving.is_some(),
            saving: draft.saving,
            error: draft.error.as_deref(),
        })
    }

    fn writable(&mut self) -> Option<&mut Draft> {
        self.draft
            .as_mut()
            .filter(|draft| !draft.saving && draft.deriving.is_none())
    }

    /// Replaces the field's text as the reader edits it, normalizing line
    /// breaks to spaces and filtering control characters. Ignored while saving
    /// or deriving.
    pub fn set_text(&mut self, text: &str) {
        let Some(draft) = self.writable() else {
            return;
        };
        let sanitized: String = text
            .chars()
            .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
            .filter(|ch| !ch.is_control())
            .collect();
        if sanitized != draft.text {
            draft.touched = true;
            draft.text = sanitized;
            draft.error = too_long(&draft.text);
        }
    }

    /// Starts a Title derivation when the Origin offers one and nothing else is
    /// in flight, holding the current text in case the reader cancels.
    pub fn derive(&mut self) -> Option<(SessionReference, u64)> {
        let can_derive = self.draft.as_ref().is_some_and(|draft| {
            !draft.saving && draft.deriving.is_none() && draft.offer == Offer::Offered
        });
        if !can_derive {
            return None;
        }
        let request_id = self.next_id();
        let draft = self.draft.as_mut()?;
        draft.deriving = Some(Derivation {
            request_id,
            before: draft.text.clone(),
        });
        draft.error = None;
        Some((draft.session.clone(), request_id))
    }

    /// Stops an in-flight derivation (restoring the text held before it and
    /// returning its request id), or closes the dialog when not saving.
    /// Returns `(closed, cancelled_request_id)`.
    pub fn cancel(&mut self) -> (bool, Option<u64>) {
        if let Some(draft) = self.draft.as_mut() {
            if let Some(deriving) = draft.deriving.take() {
                draft.text = deriving.before;
                draft.error = too_long(&draft.text);
                return (false, Some(deriving.request_id));
            }
            if draft.saving {
                return (false, None);
            }
        }
        let had = self.draft.take().is_some();
        (had, None)
    }

    /// Validates and begins saving the Title, returning `(session, title)` to
    /// send to the Server. A blank or over-limit Title sets an error inside the
    /// dialog and returns `None`.
    pub fn save(&mut self) -> Option<(SessionReference, String)> {
        let draft = self.writable()?;
        let title = one_line_title(&draft.text);
        if title.is_empty() {
            draft.error = Some("A title cannot be blank".to_owned());
            return None;
        }
        if let Some(error) = too_long(&title) {
            draft.error = Some(error);
            return None;
        }
        draft.saving = true;
        draft.error = None;
        Some((draft.session.clone(), title))
    }

    /// Records the Origin's answer on whether it would derive a Title proposal
    /// for `opening_id`.
    pub fn offer_answered(&mut self, opening_id: u64, offered: bool) {
        if let Some(draft) = self
            .draft
            .as_mut()
            .filter(|draft| draft.opening_id == opening_id)
        {
            draft.offer = if offered {
                Offer::Offered
            } else {
                Offer::Withheld
            };
        }
    }

    /// Applies a derivation result to the dialog waiting on `request_id`.
    /// Returns `true` if the dialog accepted it.
    pub fn proposal_answered(&mut self, request_id: u64, answer: Result<String, String>) -> bool {
        let Some(draft) = self.draft.as_mut().filter(|draft| {
            draft
                .deriving
                .as_ref()
                .is_some_and(|deriving| deriving.request_id == request_id)
        }) else {
            return false;
        };
        draft.deriving = None;
        match answer {
            Ok(title) => {
                draft.text = title;
                draft.touched = true;
                draft.error = too_long(&draft.text);
            }
            Err(error) => {
                draft.error = Some(format!("Could not derive a title: {error}"));
            }
        }
        true
    }

    /// Follows a live Title change on `session` while the reader has not edited
    /// the field and neither a save nor a derivation is in flight. Returns
    /// `true` if the field text changed.
    pub fn title_changed(&mut self, session: &SessionReference, title: &str) -> bool {
        if let Some(draft) = self.draft.as_mut().filter(|draft| {
            &draft.session == session && !draft.touched && !draft.saving && draft.deriving.is_none()
        }) {
            title.clone_into(&mut draft.text);
            return true;
        }
        false
    }

    /// Closes the dialog when its in-flight save succeeded on `session`.
    /// Returns `true` if the dialog closed.
    pub fn saved(&mut self, session: &SessionReference) -> bool {
        if self
            .draft
            .as_ref()
            .is_some_and(|draft| draft.saving && &draft.session == session)
        {
            self.draft = None;
            return true;
        }
        false
    }

    /// Records a save failure inside the dialog waiting on `session`, returning
    /// `true` if the dialog absorbed the error.
    pub fn save_failed(&mut self, session: &SessionReference, error: String) -> bool {
        match self
            .draft
            .as_mut()
            .filter(|draft| draft.saving && &draft.session == session)
        {
            Some(draft) => {
                draft.saving = false;
                draft.error = Some(error);
                true
            }
            None => false,
        }
    }
}

fn too_long(text: &str) -> Option<String> {
    let chars = one_line_title(text).chars().count();
    (chars > MAX_TITLE_CHARS).then(|| title_too_long(chars))
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{Outlook, SessionId};

    use super::*;

    fn session() -> SessionReference {
        SessionReference::new(Outlook::Local, SessionId::new())
    }

    #[test]
    fn deriving_waits_for_origin_offer_and_cancelling_restores_previous_text() {
        let mut dialog = RenameDialog::default();
        let opening = dialog.open(session(), "Explain the seam", None, None);
        assert!(dialog.derive().is_none(), "offer not answered yet");
        dialog.offer_answered(opening + 1, true);
        assert!(dialog.derive().is_none(), "stale opening ignored");
        dialog.offer_answered(opening, true);

        dialog.set_text("Explain the seam too");
        let (_, request_id) = dialog.derive().expect("derivation starts once offered");
        dialog.set_text("ignored while deriving");
        assert_eq!(dialog.view().unwrap().text, "Explain the seam too");

        let (closed, cancelled) = dialog.cancel();
        assert!(!closed, "cancelling a derivation keeps the dialog open");
        assert_eq!(cancelled, Some(request_id));
        assert_eq!(dialog.view().unwrap().text, "Explain the seam too");
        assert!(
            !dialog.proposal_answered(request_id, Ok("Late proposal".to_owned())),
            "abandoned proposal moves nothing"
        );

        let (_, second_id) = dialog.derive().expect("can derive again");
        assert!(dialog.proposal_answered(second_id, Ok("Map the provider seam".to_owned())));
        assert_eq!(dialog.view().unwrap().text, "Map the provider seam");

        let (closed, cancelled) = dialog.cancel();
        assert!(closed);
        assert!(cancelled.is_none());
        assert!(!dialog.is_open());
    }

    #[test]
    fn blank_and_overlong_titles_fail_validation_inside_the_dialog() {
        let mut dialog = RenameDialog::default();
        dialog.open(session(), "Initial", None, None);
        dialog.set_text("   ");
        assert!(dialog.save().is_none());
        assert_eq!(
            dialog.view().unwrap().error,
            Some("A title cannot be blank")
        );

        dialog.set_text(&"x".repeat(MAX_TITLE_CHARS + 1));
        assert!(dialog.view().unwrap().error.is_some());
        assert!(dialog.save().is_none());

        dialog.set_text(&"x".repeat(MAX_TITLE_CHARS));
        assert!(dialog.view().unwrap().error.is_none());
        let (_, saved) = dialog.save().expect("limit length saves");
        assert_eq!(saved.len(), MAX_TITLE_CHARS);
    }

    #[test]
    fn save_failure_keeps_dialog_open_with_error_and_live_title_follows_until_touched() {
        let mut dialog = RenameDialog::default();
        let target = session();
        dialog.open(target.clone(), "Old", None, None);
        assert!(dialog.title_changed(&target, "Updated from server"));
        assert_eq!(dialog.view().unwrap().text, "Updated from server");

        dialog.set_text("My title");
        assert!(!dialog.title_changed(&target, "Another server title"));
        assert_eq!(dialog.view().unwrap().text, "My title");

        assert!(dialog.save().is_some());
        assert!(dialog.save_failed(&target, "Server refused".to_owned()));
        assert!(dialog.is_open());
        assert!(!dialog.view().unwrap().saving);
        assert_eq!(dialog.view().unwrap().error, Some("Server refused"));
    }
}
