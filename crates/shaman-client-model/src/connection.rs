//! How the Servers a Client reads stand: its own Server's lifecycle, which
//! the managed Client tells it of, and each Origin's recovery after it stops
//! answering, held until the reader is owed the sight of it.

use std::collections::{BTreeSet, HashMap};

use shaman_protocol::{Outlook, ServerIdentity, ShutdownReason, UnreachableReason};

use crate::events::{ManagedEvent, RecoveryStatus};

#[cfg(test)]
mod tests;

/// One Origin's Server recovering: the schedule its stream last reported, and
/// whether that loss has outlived its grace period and so is the reader's to
/// see. A loss inside the grace is held but never drawn, which is what keeps a
/// momentary drop from flickering across the frame.
#[derive(Clone, Debug)]
struct OriginRecovery {
    status: RecoveryStatus,
    presented: bool,
    /// Whether this loss has already had its grace period. One loss is served
    /// once, however many attempts its recovery goes on to make: without this
    /// every retry would ask for another wakeup, and a loss taken back off the
    /// frame — as a Fatal error takes the modal down — would be put straight
    /// back up by the next grace to come due. A fresh loss is a fresh entry,
    /// and is served afresh.
    served: bool,
}

/// How the Client's own Server and every Origin it reads stand, as their
/// streams last said.
#[derive(Clone, Debug, Default)]
pub struct Connection {
    identity: Option<ServerIdentity>,
    /// What each Origin's connection is presently recovering from, keyed by
    /// the Origin whose Server stopped answering. `Outlook::Local` is this
    /// machine's own Server, whose loss stands the whole frame down (ADR
    /// 0002). A Remote key is the narrower thing the glossary calls
    /// Unreachable — see [`Self::is_unreachable`] — which blocks only what
    /// goes to that Remote and leaves the rest of the Client as live as it
    /// ever was.
    recovering: HashMap<Outlook, OriginRecovery>,
    /// Manual stop preserves the last confirmed identity as useful final
    /// context.
    manually_stopped: bool,
    fatal_error: Option<String>,
}

/// What one event of the Client's own Server's lifecycle came to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lifecycle {
    /// The event said nothing of the Server's lifecycle.
    Unmoved,
    /// The Server is being connected to, afresh or again.
    Connecting,
    /// The Server answered. `replaced` where it is not the Server this
    /// Client last heard answer, which stopped what it held; the first
    /// Server heard replaces none.
    Connected { replaced: bool },
    /// The Server stopped answering and is being recovered.
    Recovering,
    /// The Server answers again after a loss.
    Recovered,
    /// The Server shut down, its reader having stopped it where `manual`.
    ShutDown { manual: bool },
    /// The managed Client can no longer reach any Server.
    Fatal,
}

impl Connection {
    /// The identity of the Server this Client last heard answer, kept past a
    /// manual stop as what it last knew.
    pub fn identity(&self) -> Option<&ServerIdentity> {
        self.identity.as_ref()
    }

    /// Whether the Client's own Server was stopped by its reader, and has
    /// not been connected to since.
    pub fn manually_stopped(&self) -> bool {
        self.manually_stopped
    }

    /// Why the managed Client can reach no Server, until it connects again.
    pub fn fatal_error(&self) -> Option<&str> {
        self.fatal_error.as_deref()
    }

    /// Takes one event of the Client's own Server's lifecycle, as its own
    /// stream carries it, and says what it came to. The lifecycle stream is
    /// this machine's own Server's, so a recovery it reports is the local
    /// one whichever Outlook is turned to.
    pub fn take_lifecycle(&mut self, event: &ManagedEvent) -> Lifecycle {
        match event {
            ManagedEvent::Connecting => {
                self.identity = None;
                self.end_recovery(&Outlook::Local);
                self.manually_stopped = false;
                self.fatal_error = None;
                Lifecycle::Connecting
            }
            ManagedEvent::Connected(health) => {
                let replaced = self
                    .identity
                    .as_ref()
                    .is_some_and(|identity| identity.instance_id != health.instance_id);
                self.identity = Some(health.identity.clone());
                self.end_recovery(&Outlook::Local);
                self.manually_stopped = false;
                self.fatal_error = None;
                Lifecycle::Connected { replaced }
            }
            ManagedEvent::Recovering(status) => {
                self.begin_recovery(Outlook::Local, status.clone());
                self.manually_stopped = false;
                self.fatal_error = None;
                Lifecycle::Recovering
            }
            ManagedEvent::RemoteRecovered => {
                self.end_recovery(&Outlook::Local);
                Lifecycle::Recovered
            }
            ManagedEvent::ServerShutdown(shutdown) => {
                let manual = shutdown.reason == ShutdownReason::Manual;
                if manual {
                    self.end_recovery(&Outlook::Local);
                    self.manually_stopped = true;
                    self.fatal_error = None;
                }
                Lifecycle::ShutDown { manual }
            }
            ManagedEvent::Fatal(error) => {
                self.withhold_recovery(&Outlook::Local);
                self.fatal_error = Some(error.clone());
                Lifecycle::Fatal
            }
            _ => Lifecycle::Unmoved,
        }
    }

    /// Takes what an Origin-stamped catalog event says of that Origin's
    /// reachability, whether or not the Outlook is turned toward it: a Remote
    /// that stops answering blocks what goes to that Remote and nothing else,
    /// and one that answers again, or whose whole catalog is read afresh, is
    /// recovered.
    pub fn take_origin_reachability(&mut self, origin: &Outlook, event: &ManagedEvent) {
        match event {
            ManagedEvent::Recovering(status) => self.begin_recovery(origin.clone(), status.clone()),
            ManagedEvent::RemoteRecovered | ManagedEvent::SessionCatalogReconciled(_) => {
                self.end_recovery(origin);
            }
            _ => {}
        }
    }

    /// Notes that one Origin's Server has stopped answering. A loss already
    /// being drawn goes on being drawn across the attempts that follow, so the
    /// grace period is served once per loss rather than once per retry.
    pub fn begin_recovery(&mut self, origin: Outlook, status: RecoveryStatus) {
        let (presented, served) = self
            .recovering
            .get(&origin)
            .map_or((false, false), |held| (held.presented, held.served));
        self.recovering.insert(
            origin,
            OriginRecovery {
                status,
                presented,
                served,
            },
        );
    }

    /// An Origin answers again, or is past recovering. Reconnection is
    /// silent: what was drawn about the loss simply leaves.
    pub fn end_recovery(&mut self, origin: &Outlook) {
        self.recovering.remove(origin);
    }

    /// One Origin's loss has outlived its grace and becomes the reader's to
    /// see. A loss already served is left exactly as it stands: its grace was
    /// spent once and cannot put back what something else has since taken off
    /// the frame.
    pub fn present_recovery(&mut self, origin: &Outlook) {
        if let Some(held) = self.recovering.get_mut(origin)
            && !held.served
        {
            held.served = true;
            held.presented = true;
        }
    }

    /// Holds a loss back from the frame again while the recovery itself
    /// stands, which is what a Fatal error does: the modal comes down, the
    /// reading behind it does not.
    pub fn withhold_recovery(&mut self, origin: &Outlook) {
        if let Some(held) = self.recovering.get_mut(origin) {
            held.presented = false;
        }
    }

    /// Every Origin whose loss is still waiting out its grace period — the
    /// only Origins a wakeup has anything left to do for. An Origin already
    /// served goes on recovering without asking for another.
    pub fn origins_awaiting_grace(&self) -> BTreeSet<Outlook> {
        self.recovering
            .iter()
            .filter(|(_, held)| !held.served)
            .map(|(origin, _)| origin.clone())
            .collect()
    }

    /// Every Origin recovering, drawn yet or not, with how its recovery
    /// stands.
    pub fn recoveries(&self) -> impl Iterator<Item = (&Outlook, &RecoveryStatus)> {
        self.recovering
            .iter()
            .map(|(origin, held)| (origin, &held.status))
    }

    /// How an Origin's recovery stands, whether or not its loss is drawn yet.
    pub fn recovery(&self, origin: &Outlook) -> Option<&RecoveryStatus> {
        self.recovering.get(origin).map(|held| &held.status)
    }

    /// The loss an Origin is presenting: one that has outlived its grace and
    /// so is the reader's to see.
    pub fn presented_recovery(&self, origin: &Outlook) -> Option<&RecoveryStatus> {
        self.recovering
            .get(origin)
            .filter(|held| held.presented)
            .map(|held| &held.status)
    }

    /// Whether this machine's own Server's loss is the reader's to see, which
    /// stands the whole frame down. A Remote that stops answering is scoped
    /// to itself.
    pub fn local_loss_presented(&self) -> bool {
        self.presented_recovery(&Outlook::Local).is_some()
    }

    /// Whether this Origin is the thing the glossary calls Unreachable: a
    /// paired Remote that has stopped answering while its Pairing stands, so
    /// nothing sent to it goes anywhere. This machine's own Server is never
    /// Unreachable — its loss is the whole-frame modal's to say — so it is
    /// deliberately not part of this answer.
    pub fn is_unreachable(&self, origin: &Outlook) -> bool {
        origin.remote_name().is_some() && self.recovering.contains_key(origin)
    }

    /// Why an Origin cannot be reached, where its reader can do something
    /// about it, as its latest attempt said: known whether or not its loss is
    /// drawn yet, and gone once it answers again.
    pub fn unreachable_reason(&self, origin: &Outlook) -> Option<&UnreachableReason> {
        self.recovering.get(origin)?.status.unreachable.as_ref()
    }
}
