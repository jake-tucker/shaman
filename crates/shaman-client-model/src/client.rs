//! The model one Client holds of the Servers it reads: which Server it is
//! turned toward, how each it reads stands, the Session the main view has
//! open as it lands, and the Sessions it has heard are gone. It takes a
//! Server's answers and gives readings back; a Client draws from those in its
//! own way, and does what a transition asks of a Server itself.

use std::collections::HashSet;

use shaman_protocol::{
    EffectiveSettings, Outlook, SessionId, SessionReference, SettingsDiagnostic, SettingsSnapshot,
};

use crate::{
    connection::{Connection, Lifecycle},
    events::{ManagedEvent, RecoveryStatus, SessionEvent},
    session::{Landing, OpenSession, UpdateRefused},
};

#[cfg(test)]
mod tests;

/// What one Client holds of the Servers it reads.
#[derive(Clone, Debug, Default)]
pub struct ClientModel {
    /// The Server the Client is turned toward: its own, or a Remote it is
    /// paired with.
    outlook: Outlook,
    connection: Connection,
    open: OpenSession,
    /// The Sessions this Client has heard were deleted. A Sidekick whose
    /// Session is among them is still named where it sent a Prompt, by the
    /// Title it sent under, but nothing offers the way into a Session that is
    /// gone.
    departed: HashSet<SessionReference>,
    /// The effective value of every Setting, as the Client's own Server last
    /// pushed it. Client Settings govern presentation from here. The snapshot
    /// leads the lifecycle stream, so it is in hand before any Session view
    /// opens.
    settings: EffectiveSettings,
    /// Whether the Server has pushed its Settings yet: a first frame waits
    /// for them rather than briefly painting built-in defaults.
    settings_received: bool,
    /// The dotted keys a Config Document pins, from the same snapshot, so a
    /// reader's own choice can be told from a built-in default.
    pinned_settings: Vec<String>,
}

impl ClientModel {
    /// The Server the Client is turned toward.
    pub fn outlook(&self) -> &Outlook {
        &self.outlook
    }

    /// How the Client's own Server and every Origin it reads stand.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// The Session the main view has open.
    pub fn open(&self) -> &OpenSession {
        &self.open
    }

    /// Turns the Client toward another Server. What it had open on the one it
    /// turns from is let go of by whoever turns it, which knows what else
    /// leaving that Session gives up.
    pub fn turn_to(&mut self, outlook: Outlook) {
        self.outlook = outlook;
    }

    /// The effective value of every Setting, as the Server last pushed it.
    pub fn settings(&self) -> &EffectiveSettings {
        &self.settings
    }

    /// Whether the Server has pushed its Settings yet.
    pub fn settings_received(&self) -> bool {
        self.settings_received
    }

    /// The dotted keys a Config Document pins.
    pub fn pinned_settings(&self) -> &[String] {
        &self.pinned_settings
    }

    /// Takes a freshly pushed effective-settings snapshot as the whole truth
    /// about what every Setting is worth, which is what makes an edit's round
    /// trip — and not the keystroke that started it — move what a Setting
    /// governs. Answers the problems the Server found in its configuration,
    /// which are the reader's to be told of.
    pub fn take_settings(&mut self, snapshot: SettingsSnapshot) -> Vec<SettingsDiagnostic> {
        self.settings = snapshot.settings;
        self.settings_received = true;
        self.pinned_settings = snapshot.pinned.into_keys().collect();
        snapshot.diagnostics
    }

    /// Takes one event of the Client's own Server's lifecycle.
    pub fn take_lifecycle(&mut self, event: &ManagedEvent) -> Lifecycle {
        self.connection.take_lifecycle(event)
    }

    /// Takes what an Origin-stamped catalog event says of that Origin's
    /// reachability.
    pub fn take_origin_reachability(&mut self, origin: &Outlook, event: &ManagedEvent) {
        self.connection.take_origin_reachability(origin, event);
    }

    /// Notes a Session `origin`'s catalog says was deleted, so nothing offers
    /// the way into it again.
    pub fn take_departure(&mut self, origin: &Outlook, event: &ManagedEvent) {
        if let ManagedEvent::SessionDeleted(deleted) = event {
            self.departed
                .insert(SessionReference::new(origin.clone(), deleted.session_id));
        }
    }

    /// Whether this Client has heard `session` was deleted.
    pub fn has_departed(&self, session: &SessionReference) -> bool {
        self.departed.contains(session)
    }

    /// Notes that one Origin's Server has stopped answering.
    pub fn begin_recovery(&mut self, origin: Outlook, status: RecoveryStatus) {
        self.connection.begin_recovery(origin, status);
    }

    /// An Origin answers again, or is past recovering.
    pub fn end_recovery(&mut self, origin: &Outlook) {
        self.connection.end_recovery(origin);
    }

    /// One Origin's loss has outlived its grace and becomes the reader's to
    /// see.
    pub fn present_recovery(&mut self, origin: &Outlook) {
        self.connection.present_recovery(origin);
    }

    /// The Remote the Outlook is turned toward while its loss is the
    /// reader's to see, and the schedule its recovery is on. Nothing is
    /// answered for a Remote the Outlook has left, nor for the Client's own
    /// Server, whose loss stands the whole frame down instead.
    pub fn unreachable_remote(&self) -> Option<(&str, &RecoveryStatus)> {
        let status = self.connection.presented_recovery(&self.outlook)?;
        Some((self.outlook.remote_name()?, status))
    }

    /// The Session `session_id` names on the Server the Outlook is turned
    /// toward.
    pub fn in_outlook(&self, session_id: SessionId) -> SessionReference {
        SessionReference::new(self.outlook.clone(), session_id)
    }

    /// Carries the main view into `target` at once, before anything of it
    /// has loaded.
    pub fn open_route(&mut self, target: SessionReference) {
        self.open.open_route(target);
    }

    /// Leaves the Session the main view had open, and answers whether there
    /// was one.
    pub fn leave_route(&mut self) -> bool {
        self.open.leave_route()
    }

    /// Passes over what the open Session's stream sends until a Session
    /// attaches.
    pub fn block_session_events(&mut self) {
        self.open.block_events();
    }

    /// Takes what the open Session's stream sends again.
    pub fn unblock_session_events(&mut self) {
        self.open.unblock_events();
    }

    /// Keeps the open route while saying why it could not hydrate.
    pub fn fail_opening(&mut self, error: &str) {
        self.open.fail_opening(error);
    }

    /// Lands an event from the open Session's stream, on the Server the
    /// Outlook names.
    pub fn land_session(&mut self, event: SessionEvent) -> Result<Landing, UpdateRefused> {
        self.open.land(&self.outlook, event)
    }

    /// Whether the open Session's snapshot is the one `session` names, and is
    /// so whatever its route.
    pub fn holds_open(&self, session: &SessionReference) -> bool {
        self.open.reference() == Some(session)
    }
}
