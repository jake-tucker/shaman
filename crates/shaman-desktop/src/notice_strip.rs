//! The notice strip: a strip across the top of the main view, directly under
//! the band and over neither the Sidebar nor the Aside, over the Landing and
//! an open Session alike (spec E13; `CONTEXT.md`: **Notice**).
//!
//! It holds one sentence, at most one action button, and a close button. One
//! Notice shows at a time and a newer Notice replaces an older one of its kind.
//! It is a polite status region, takes no Esc, and its action and close buttons
//! are reached by Tab, F6, or the pointer.

use rune::{El, LiveRegion, Tx, col, el, rich, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::{
    client::ClientModel,
    keys::FocusedSurface,
    notice::{NoticeIdentity, NoticeKind, NoticeSeverity},
    remotes::RemoteRenames,
    status::StatusRole,
};
use shaman_protocol::{PublishVisualResult, SessionReference};

use crate::theme;
use crate::whole_window::prose;
use crate::window::Window;

/// Accessible label for the notice strip's close button.
pub(crate) const DISMISS_NOTICE: &str = "Dismiss notice";

/// The family a Notice in the strip belongs to: a newer Notice replaces an
/// older active Notice of the same kind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum StripNoticeKind {
    Offer(uuid::Uuid),
    Model(NoticeKind),
    Login(String, uuid::Uuid),
    ShellEnvironment,
    VisualCaptureFailure,
    RemoteRemoval,
    #[cfg(test)]
    Custom(&'static str),
}

/// The exact condition a Notice in the strip speaks for: once dismissed, it
/// does not return during the run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum StripNoticeId {
    Offer(uuid::Uuid),
    Model(NoticeIdentity),
    Login(uuid::Uuid),
    ShellEnvironment(u64),
    VisualCaptureFailure(u64),
    RemoteRemoval(u64),
    #[cfg(test)]
    Custom(&'static str, u64),
}

/// The at-most-one action a Notice in the strip may offer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum NoticeAction {
    PairAgain,
    Offer(uuid::Uuid),
    /// Reveals the Channel's `server.log` in the platform's file manager.
    ShowLog,
    Login(String),
    Identity,
    /// Reveals the log the Notice points at, an apply helper's, in the platform's file manager.
    ShowNoticeLog(std::path::PathBuf),
    /// Opens the "Restart server" confirmation dialog (offered on the
    /// shell-environment notice once the reader has fixed their profile).
    RestartServer,
    /// Exports the visual whose live PNG capture failed as a standalone HTML file.
    SaveVisualHtml {
        session: SessionReference,
        visual: Box<PublishVisualResult>,
    },
    /// A test action that records its press.
    #[cfg(test)]
    Custom {
        label: &'static str,
        id: &'static str,
    },
}

impl NoticeAction {
    fn label(&self) -> &'static str {
        match self {
            NoticeAction::PairAgain => "Pair again",
            NoticeAction::Offer(_) => "Review offer",
            NoticeAction::Identity => "Remote access",
            NoticeAction::Login(_) => "Log in",
            NoticeAction::ShowLog | NoticeAction::ShowNoticeLog(_) => "Show log",
            NoticeAction::RestartServer => crate::restart::TITLE,
            NoticeAction::SaveVisualHtml { .. } => "Save as HTML",
            #[cfg(test)]
            NoticeAction::Custom { label, .. } => label,
        }
    }
}

/// One Notice standing in the desktop app's notice strip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StripNotice {
    pub(crate) kind: StripNoticeKind,
    pub(crate) id: StripNoticeId,
    pub(crate) severity: NoticeSeverity,
    pub(crate) text: String,
    pub(crate) action: Option<NoticeAction>,
}

/// What the window holds of its notice strip: active Notices (newest last),
/// dismissed identities that do not return, and any test action presses.
#[derive(Clone, Debug, Default)]
pub(crate) struct NoticeStrip {
    stack: Vec<StripNotice>,
    claims: shaman_client_model::access::OfferNotices,
    dismissed: Vec<StripNoticeId>,
    #[cfg(test)]
    pub(crate) triggered: Vec<&'static str>,
}

impl NoticeStrip {
    /// The Notice currently showing in the strip, if any.
    pub(crate) fn current(&self) -> Option<&StripNotice> {
        self.stack.last()
    }

    /// Raises `notice`, unless its exact identity was already dismissed or is
    /// already active; replaces any older active Notice of the same kind.
    pub(crate) fn raise(&mut self, notice: StripNotice) {
        if self.dismissed.contains(&notice.id) {
            return;
        }
        if self
            .stack
            .iter()
            .any(|existing| existing.id == notice.id && existing.action == notice.action)
        {
            return;
        }
        if let Some(existing) = self.stack.iter_mut().find(|e| e.id == notice.id) {
            existing.action = notice.action;
            existing.text = notice.text;
            existing.severity = notice.severity;
            return;
        }
        self.stack.retain(|existing| existing.kind != notice.kind);
        self.stack.push(notice);
    }

    /// Withdraws any active Notice of `kind` without marking it dismissed.
    pub(crate) fn withdraw_kind(&mut self, kind: &StripNoticeKind) {
        self.stack.retain(|existing| &existing.kind != kind);
    }

    /// Withdraws any visual capture failure Notice whose visual does not belong
    /// to `open_session`.
    pub(crate) fn withdraw_visual_capture_not_in(
        &mut self,
        open_session: Option<&SessionReference>,
    ) {
        self.stack.retain(|entry| match &entry.action {
            Some(NoticeAction::SaveVisualHtml { session, .. }) => open_session == Some(session),
            _ => true,
        });
    }

    /// Re-keys any Session references held by standing Notices when paired
    /// Remotes are renamed.
    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        for entry in &mut self.stack {
            if let Some(NoticeAction::SaveVisualHtml { session, .. }) = &mut entry.action {
                renames.apply_reference(session);
            }
        }
    }

    /// Dismisses the currently showing Notice, recording its identity so it
    /// never returns, and answers that identity if one was showing.
    pub(crate) fn dismiss_current(&mut self) -> Option<StripNoticeId> {
        let notice = self.stack.pop()?;
        if !self.dismissed.contains(&notice.id) {
            self.dismissed.push(notice.id.clone());
        }
        Some(notice.id)
    }

    /// Synchronises the strip with the model's shared Notices: `has_log` says whether the Channel's `server.log` is
    /// known. A Notice pointing at a log of its own offers it.
    pub(crate) fn sync_from_model(&mut self, model: &ClientModel, has_log: bool) {
        let active_model = model.notices().active();
        // Withdraw any model-backed Notice that the model itself has withdrawn.
        self.stack.retain(|entry| match &entry.kind {
            StripNoticeKind::Login(a, id) => model
                .access_reading()
                .relays
                .as_ref()
                .is_some_and(|l| shaman_client_model::relays::lapse_lasts(&l.relays, a, *id)),
            StripNoticeKind::Model(kind) => active_model.iter().any(|notice| &notice.kind == kind),
            _ => true,
        });
        for notice in active_model {
            // A Notice pointing at a log of its own, a rollback's, offers it.
            // Identity notices lead to local management even when viewing a remote.
            let action = match (&notice.log, &notice.kind) {
                (Some(log), _) => Some(NoticeAction::ShowNoticeLog(log.clone())),
                (
                    None,
                    NoticeKind::IdentityStartupBlocked
                    | NoticeKind::IdentityRuntimeFailed
                    | NoticeKind::IdentitySoftwareKeyHardwareAvailable,
                ) => Some(NoticeAction::Identity),
                (None, NoticeKind::RemoteEnded)
                    if matches!(
                        notice.identity,
                        NoticeIdentity::RemoteEnded(
                            _,
                            shaman_client_model::remotes::RemoteLeftReason::RemovedByRemote
                        )
                    ) =>
                {
                    Some(NoticeAction::PairAgain)
                }
                (None, NoticeKind::SettingsDiagnostics) if has_log => Some(NoticeAction::ShowLog),
                (None, _) => None,
            };
            self.raise(StripNotice {
                kind: StripNoticeKind::Model(notice.kind.clone()),
                id: StripNoticeId::Model(notice.identity.clone()),
                severity: notice.severity,
                text: notice.text.clone(),
                action,
            });
        }
    }
}

impl Window {
    pub(crate) fn raise_login_notice(&mut self, address: String, lapse: uuid::Uuid) {
        self.notices.raise(StripNotice {
            kind: StripNoticeKind::Login(address.clone(), lapse),
            id: StripNoticeId::Login(lapse),
            text: shaman_client_model::relays::login_notice(&address),
            severity: NoticeSeverity::Warning,
            action: Some(NoticeAction::Login(address)),
        });
    }

    pub(crate) fn pending_offer_claim(&self) -> Option<uuid::Uuid> {
        let flow = self.model.access_reading();
        if flow.ready {
            self.notices.claims.next_claim()
        } else {
            None
        }
    }
    pub(crate) fn claim_offer(&mut self, id: uuid::Uuid) {
        if self.pending_offer_claim() == Some(id) {
            let asks = self
                .notices
                .claims
                .take_claims()
                .into_iter()
                .map(|id| crate::run::Ask::Own(crate::run::OwnRequest::ClaimOffer(id)))
                .collect();
            self.reply(asks);
        }
    }
    pub(crate) fn offer_claimed(&mut self, id: uuid::Uuid, won: bool) {
        if let Some(o) =
            self.notices
                .claims
                .claimed(id, won, &self.model.access_reading().offers.held)
        {
            self.notices.raise(StripNotice {
                kind: StripNoticeKind::Offer(id),
                id: StripNoticeId::Offer(id),
                severity: NoticeSeverity::Info,
                text: format!("{} offered to let this machine connect.", o.peer),
                action: Some(NoticeAction::Offer(id)),
            });
        }
    }
    /// Synchronises the notice strip with the model.
    pub(crate) fn sync_notices(&mut self) {
        self.model.observe_local_relays();
        let has_log = self.server_log.is_some();
        self.notices.sync_from_model(&self.model, has_log);
        let held = &self.model.access_reading().offers.held;
        let pending = |id| {
            held.iter()
                .any(|o| shaman_client_model::access::pending_notice(o, id))
        };
        self.notices.claims.observe(held);
        self.notices
            .stack
            .retain(|n| !matches!(n.id, StripNoticeId::Offer(id) if !pending(id)));
    }

    /// Updates the notice strip for the outcome of a shell environment read.
    ///
    /// A read that fell short raises one warning notice in the strip carrying
    /// "Restart server", replacing any earlier shell-environment notice; a clean
    /// or skipped read raises nothing and withdraws any prior shell-environment
    /// notice.
    pub(crate) fn land_shell_environment(&mut self, outcome: crate::shell_env::ShellEnvOutcome) {
        match outcome.notice_text() {
            Some(text) => {
                self.shell_env_notices = self.shell_env_notices.saturating_add(1);
                let id = self.shell_env_notices;
                self.notices.raise(StripNotice {
                    kind: StripNoticeKind::ShellEnvironment,
                    id: StripNoticeId::ShellEnvironment(id),
                    severity: NoticeSeverity::Warning,
                    text,
                    action: Some(NoticeAction::RestartServer),
                });
            }
            None => {
                self.notices
                    .withdraw_kind(&StripNoticeKind::ShellEnvironment);
            }
        }
    }

    /// Closes the Notice currently standing in the notice strip. One whose
    /// dismissal this machine's Server keeps — that of a software-backed
    /// identity key hardware could keep instead — has the Server keep it, so
    /// it stays closed across Server restarts and on every Client.
    pub(crate) fn dismiss_notice(&mut self) {
        if let Some(StripNoticeId::Model(model_id)) = self.notices.dismiss_current() {
            self.model.notices_mut().dismiss(&model_id);
            if let Some(dismissal) = model_id.persisted_dismissal() {
                self.reply(vec![crate::run::Ask::Runtime(
                    shaman_client_runtime::RuntimeRequest::DismissIdentitySoftwareNotice(dismissal),
                )]);
            }
        }
    }

    /// Runs the action of the Notice currently standing in the notice strip.
    pub(crate) fn trigger_notice_action(&mut self, tx: &mut Tx) {
        let Some(action) = self
            .notices
            .current()
            .and_then(|notice| notice.action.clone())
        else {
            return;
        };
        match action {
            NoticeAction::PairAgain => {
                self.run_command(
                    shaman_client_model::commands::SemanticCommandId::PairOpen,
                    tx,
                );
            }
            NoticeAction::Offer(id) => {
                use shaman_client_model::commands::SemanticCommandId as Id;
                if self.run_command(Id::RemoteAccessOpen, tx) {
                    self.offer_action(id, Id::ConnectAcceptOffer, tx);
                    self.notices.withdraw_kind(&StripNoticeKind::Offer(id));
                }
            }
            NoticeAction::Identity => {
                if self.settings.is_open() {
                    self.show_settings_group(
                        shaman_protocol::settings::SettingGroup::RemoteAccess,
                        true,
                        tx,
                    );
                } else if !self.run_command(
                    shaman_client_model::commands::SemanticCommandId::RemoteAccessOpen,
                    tx,
                ) {
                    return;
                }
                tx.scroll_into_view_in(
                    crate::settings::SETTINGS_LIST_KEY,
                    crate::settings::identity::SECTION_KEY,
                );
            }
            NoticeAction::Login(address) => self.recover_at_relay(tx, &address),
            NoticeAction::ShowLog => self.reveal_server_log(tx),
            NoticeAction::ShowNoticeLog(log) => self.services.files.reveal(tx, &log),
            NoticeAction::RestartServer => self.open_restart_dialog(),
            NoticeAction::SaveVisualHtml { session, visual } => {
                self.notices
                    .withdraw_kind(&StripNoticeKind::VisualCaptureFailure);
                self.dispatch_visual_save_html(session, *visual, false, tx);
            }
            #[cfg(test)]
            NoticeAction::Custom { id, .. } => self.notices.triggered.push(id),
        }
    }
}

/// Draws the notice strip across the top of the main view, directly beneath the
/// band. Keeps a polite status region mounted even when no Notice is showing so
/// assistive technology announces a Notice when it arrives, and gives the strip
/// a labelled `region` landmark so F6 cycles into its action and close buttons
/// whenever a Notice stands.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let Some(notice) = window.notices.current() else {
        return col()
            .key("notice-strip")
            .role("region")
            .label("Notice")
            .w_full()
            .min_w(0.0)
            .child(
                el().key("notice-strip-status")
                    .role("status")
                    .live_region(LiveRegion::Polite),
            );
    };

    let (glyph, tint) = match notice.severity {
        NoticeSeverity::Error => ("×", theme::role(kit, StatusRole::Error)),
        NoticeSeverity::Warning => ("!", theme::role(kit, StatusRole::Warning)),
        NoticeSeverity::Info => ("i", c.icon_muted),
    };
    let (said, spans) = prose(&notice.text);
    let message = rich(said, spans)
        .key("notice-strip-text")
        .font(kit.ty.small)
        .color(c.text_base)
        .wrap()
        .min_w(0.0)
        .grow(1.0);

    let status = row()
        .key("notice-strip-status")
        .role("status")
        .live_region(LiveRegion::Polite)
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(glyph)
                .key("notice-strip-glyph")
                .font(kit.ty.small_medium)
                .color(tint)
                .a11y_hidden(),
        )
        .child(message);

    let mut strip = row()
        .key("notice-strip-row")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .fill(c.layer_01)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(status);

    if let Some(action) = &notice.action {
        strip = strip.child(
            Button::new(action.label())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(Window::trigger_notice_action)
                .build(kit)
                .key("notice-strip-action")
                .label(action.label())
                .press_on_return(),
        );
    }

    strip = strip.child(
        IconButton::new(kit.glyph.close)
            .variant(IconButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label(DISMISS_NOTICE)
            .on_press(Window::dismiss_notice)
            .build(kit)
            .key("notice-strip-close"),
    );

    col()
        .key("notice-strip")
        .role("region")
        .label("Notice")
        .w_full()
        .min_w(0.0)
        .on_focus_within_change(|window: &mut Window, within: bool, _| {
            if within {
                window.surface_entered_from_view(FocusedSurface::NoticeStrip);
            } else {
                window.surface_left_from_view(FocusedSurface::NoticeStrip);
            }
        })
        .child(strip)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rune::{Key, KeyEvent, Mods, Runtime};
    use shaman_client_model::events::ManagedEvent;
    use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
    use shaman_protocol::{
        AppearanceMode, Outlook, SettingsDiagnostic, SettingsDiagnosticSeverity, SettingsSnapshot,
    };

    use super::*;
    use crate::testing::{
        Opened, Opening, answered_with_onboarding, asked, element, find, hand, land, pose, press,
        rect, running, server, settings, text_of,
    };
    use crate::window::Window;

    fn key(rt: &mut Runtime<Window>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }

    fn focused(rt: &Runtime<Window>) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.focused && !e.exiting)
            .and_then(|e| e.key)
    }

    fn status_region(
        rt: &Runtime<Window>,
    ) -> Option<(Option<rune::accesskit::Live>, rune::accesskit::Role)> {
        let tree = rt.accessibility_tree();
        tree.nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some("notice-strip-status"))
            .map(|(_, node)| (node.live(), node.role()))
    }

    #[test]
    fn notice_strip_stands_across_the_top_of_the_main_view_under_the_band_and_over_neither_side_pane()
     {
        for scene in [
            "notice-strip",
            "notice-strip-action",
            "notice-strip-shell-fallback",
            "notice-strip-shell-failed",
            "notice-strip-pairing-ended",
            "notice-strip-remote-incompatible",
            "notice-strip-identity",
        ] {
            let Opened { mut rt, .. } = Opening::new().open();
            pose(&mut rt, scene);
            for _ in 0..8 {
                rt.frame(0.25);
            }
            let strip = rect(&rt, "notice-strip");
            let main = rect(&rt, "main-pane");
            let band = rect(&rt, "toolbar");
            let sidebar = rect(&rt, "sidebar-pane");
            let aside = rect(&rt, "inspector-pane");
            assert_eq!(strip.x, main.x, "{scene}: aligned with main view");
            assert_eq!(strip.right(), main.right(), "{scene}: stops before Aside");
            assert_eq!(strip.y, band.bottom(), "{scene}: directly beneath the band");
            assert!(
                strip.x >= sidebar.right(),
                "{scene}: does not cover the Sidebar"
            );
            assert!(
                strip.right() <= aside.x,
                "{scene}: does not cover the Aside"
            );
        }
    }

    #[test]
    fn notice_strip_is_a_polite_status_region_takes_no_esc_and_is_reached_by_tab_f6_and_pointer() {
        let Opened { mut rt, .. } = Opening::new().open();
        let _replies = running(&mut rt);

        // Even with no Notice showing, the polite status region stands in the tree.
        assert_eq!(
            status_region(&rt),
            Some((
                Some(rune::accesskit::Live::Polite),
                rune::accesskit::Role::Status
            ))
        );
        assert!(find(&rt, "notice-strip-close").is_none());

        // Raise a Notice with one action and a close button.
        rt.update(|window, _| {
            window.notices.raise(StripNotice {
                kind: StripNoticeKind::Custom("profile"),
                id: StripNoticeId::Custom("profile", 1),
                severity: NoticeSeverity::Warning,
                text: "Your shell's profile didn't finish loading.".to_owned(),
                action: Some(NoticeAction::Custom {
                    label: "Restart server",
                    id: "restart",
                }),
            });
        });
        rt.frame(0.0);

        assert_eq!(
            status_region(&rt),
            Some((
                Some(rune::accesskit::Live::Polite),
                rune::accesskit::Role::Status
            ))
        );
        assert_eq!(
            text_of(&rt, "notice-strip-text"),
            "Your shell's profile didn't finish loading."
        );
        let action = element(&rt, "notice-strip-action");
        assert_eq!(action.role, "button");
        assert_eq!(action.label.as_deref(), Some("Restart server"));
        let close = element(&rt, "notice-strip-close");
        assert_eq!(close.role, "button");
        assert_eq!(close.label.as_deref(), Some(DISMISS_NOTICE));

        // Esc does not dismiss the notice strip.
        press(&mut rt, "composer");
        key(&mut rt, Key::Escape);
        assert!(find(&rt, "notice-strip-text").is_some());

        // F6 from the composer reaches the Notice landmark's action button; Tab moves to close.
        key(&mut rt, Key::Function(6));
        assert_eq!(focused(&rt).as_deref(), Some("notice-strip-action"));
        key(&mut rt, Key::Tab);
        assert_eq!(focused(&rt).as_deref(), Some("notice-strip-close"));

        // Pressing Esc while focused on the notice strip still does not dismiss it.
        key(&mut rt, Key::Escape);
        assert!(find(&rt, "notice-strip-text").is_some());

        // Pressing the action button runs the action.
        press(&mut rt, "notice-strip-action");
        assert_eq!(rt.state.notices.triggered, ["restart"]);

        // Pressing the close button dismisses it, and the same identity does not return.
        press(&mut rt, "notice-strip-close");
        assert!(find(&rt, "notice-strip-text").is_none());
        assert!(find(&rt, "notice-strip-close").is_none());
        rt.update(|window, _| {
            window.notices.raise(StripNotice {
                kind: StripNoticeKind::Custom("profile"),
                id: StripNoticeId::Custom("profile", 1),
                severity: NoticeSeverity::Warning,
                text: "Your shell's profile didn't finish loading.".to_owned(),
                action: None,
            });
        });
        rt.frame(0.0);
        assert!(find(&rt, "notice-strip-text").is_none());
    }

    #[test]
    fn one_notice_shows_at_a_time_and_a_newer_one_replaces_an_older_one_of_its_kind() {
        let Opened { mut rt, .. } = Opening::new().open();
        let _replies = running(&mut rt);

        rt.update(|window, _| {
            window.notices.raise(StripNotice {
                kind: StripNoticeKind::Custom("kind-a"),
                id: StripNoticeId::Custom("kind-a", 1),
                severity: NoticeSeverity::Warning,
                text: "First of kind A.".to_owned(),
                action: None,
            });
            window.notices.raise(StripNotice {
                kind: StripNoticeKind::Custom("kind-a"),
                id: StripNoticeId::Custom("kind-a", 2),
                severity: NoticeSeverity::Warning,
                text: "Second of kind A.".to_owned(),
                action: None,
            });
        });
        rt.frame(0.0);
        assert_eq!(text_of(&rt, "notice-strip-text"), "Second of kind A.");

        // Raise a different kind B: only one shows at a time (newest).
        rt.update(|window, _| {
            window.notices.raise(StripNotice {
                kind: StripNoticeKind::Custom("kind-b"),
                id: StripNoticeId::Custom("kind-b", 1),
                severity: NoticeSeverity::Info,
                text: "First of kind B.".to_owned(),
                action: None,
            });
        });
        rt.frame(0.0);
        assert_eq!(text_of(&rt, "notice-strip-text"), "First of kind B.");

        // Closing kind B reveals the latest of kind A (not the replaced first of kind A).
        press(&mut rt, "notice-strip-close");
        assert_eq!(text_of(&rt, "notice-strip-text"), "Second of kind A.");
        press(&mut rt, "notice-strip-close");
        assert!(find(&rt, "notice-strip-text").is_none());
    }

    #[test]
    fn the_models_notices_stand_in_the_strip() {
        let Opened {
            mut rt, recorded, ..
        } = Opening::new().open();
        let _replies = running(&mut rt);

        // 1. Settings diagnostics stand in the strip with "Show log".
        let mut snapshot = SettingsSnapshot::default();
        snapshot.diagnostics.push(SettingsDiagnostic {
            severity: SettingsDiagnosticSeverity::Warning,
            file: PathBuf::from("/etc/shaman/config.toml"),
            key: Some("appearance.mode".to_owned()),
            message: "ignored because unknown value: neon".to_owned(),
        });
        land(&mut rt, server(ManagedEvent::SettingsSnapshot(snapshot)));
        assert_eq!(
            text_of(&rt, "notice-strip-text"),
            "1 key ignored in config.toml."
        );
        press(&mut rt, "notice-strip-action");
        assert_eq!(recorded.revealed.borrow().len(), 1);
        assert!(recorded.revealed.borrow()[0].ends_with("server.log"));

        // Clean settings withdraw the diagnostics notice.
        land(
            &mut rt,
            server(ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())),
        );
        assert!(find(&rt, "notice-strip-text").is_none());

        // 2. A newer Remote skipping an unknown change stands in the strip.
        hand(
            &mut rt,
            RuntimeEvent::Catalog {
                origin: Outlook::Remote("studio".to_owned()),
                event: ManagedEvent::ChangeSkipped,
            },
        );
        assert_eq!(
            text_of(&rt, "notice-strip-text"),
            "studio runs a newer Shaman; some things may not show."
        );
        press(&mut rt, "notice-strip-close");
        assert!(find(&rt, "notice-strip-text").is_none());
    }

    #[test]
    fn on_a_server_never_onboarded_the_app_opens_onboarding_without_a_terminal_notice() {
        let Opened { mut rt, .. } = Opening::new().open();
        let (replier, mut replies) = shaman_client_runtime::replies();
        land(&mut rt, crate::start::StartEvent::Running(replier));
        land(&mut rt, server(ManagedEvent::Connecting));
        land(
            &mut rt,
            answered_with_onboarding(uuid::Uuid::new_v4(), false),
        );
        land(&mut rt, settings(AppearanceMode::System));
        land(&mut rt, server(ManagedEvent::Onboarded(false)));

        // Desktop presents its own onboarding flow rather than the terminal notice strip.
        assert!(rt.state.onboarding.is_open());
        assert!(find(&rt, "notice-strip-text").is_none());
        let asks = asked(&mut replies);
        assert!(
            asks.iter()
                .all(|ask| !format!("{ask:?}").contains("MarkOnboarded")),
            "opening onboarding alone must not mark the Server onboarded: {asks:?}"
        );

        // When onboarding finishes elsewhere, Onboarded(true) withdraws onboarding cleanly.
        land(&mut rt, server(ManagedEvent::Onboarded(true)));
        assert!(!rt.state.onboarding.is_open());
        assert!(find(&rt, "notice-strip-text").is_none());
    }

    #[test]
    fn shell_environment_shortfalls_raise_one_notice_in_both_grades_and_clean_reads_say_nothing() {
        use crate::shell_env::{ShellEnvCause, ShellEnvGrade, ShellEnvOutcome};

        let Opened { mut rt, .. } = Opening::new().open();

        // A shortfall landing during the Starting state stands in the notice strip once attached.
        let first_grade = ShellEnvOutcome::FellShort {
            grade: ShellEnvGrade::LoginFallback,
            cause: ShellEnvCause::TimedOut,
        };
        land(
            &mut rt,
            crate::start::StartEvent::ShellEnvironment(first_grade.clone()),
        );
        let _replies = running(&mut rt);
        assert_eq!(
            text_of(&rt, "notice-strip-text"),
            first_grade.notice_text().unwrap()
        );

        // Dismissing it clears the strip.
        press(&mut rt, "notice-strip-close");
        assert!(find(&rt, "notice-strip-text").is_none());

        // A later start's second-grade shortfall raises a fresh notice even after the first was dismissed.
        let second_grade = ShellEnvOutcome::FellShort {
            grade: ShellEnvGrade::Failed,
            cause: ShellEnvCause::ShellNotSupported(Some("nushell".to_owned())),
        };
        land(
            &mut rt,
            crate::start::StartEvent::ShellEnvironment(second_grade.clone()),
        );
        assert_eq!(
            text_of(&rt, "notice-strip-text"),
            second_grade.notice_text().unwrap()
        );

        // A subsequent clean read withdraws the notice and raises nothing.
        land(
            &mut rt,
            crate::start::StartEvent::ShellEnvironment(ShellEnvOutcome::Clean),
        );
        assert!(find(&rt, "notice-strip-text").is_none());

        // A skipped read (attached to a terminal) also raises nothing.
        land(
            &mut rt,
            crate::start::StartEvent::ShellEnvironment(ShellEnvOutcome::Skipped),
        );
        assert!(find(&rt, "notice-strip-text").is_none());
    }

    fn identity(
        backing: shaman_protocol::IdentityBacking,
        problem: Option<&str>,
    ) -> shaman_protocol::IdentityStanding {
        let problem = problem.map(|cause| shaman_protocol::IdentityKeyProblem {
            disposition: shaman_protocol::IdentityProblemDisposition::ConfirmedPermanentLoss,
            hardware_backend: Some("TPM 2.0".to_owned()),
            cause: cause.to_owned(),
            remediation: String::new(),
            blast_radius: None,
        });
        shaman_protocol::IdentityStanding {
            review: Some([1; 32]),
            backing,
            allow_software: None,
            release_build: true,
            blast_radius: shaman_protocol::IdentityBlastRadius::default(),
            startup_serving_blocked: None,
            runtime_permanent_failure: problem,
            record: None,
            upgrade_offer: None,
            software_consent: None,
        }
    }

    fn software(notice_dismissed: bool) -> shaman_protocol::IdentityBacking {
        shaman_protocol::IdentityBacking::Software {
            tier: shaman_protocol::SoftwareFallbackTier::File,
            fingerprint: "sha256:soft".to_owned(),
            hardware_available: true,
            notice_dismissed,
        }
    }

    #[test]
    fn a_permanent_failure_opens_local_remote_access() {
        let Opened {
            mut rt, recorded, ..
        } = Opening::new().open();
        let _replies = running(&mut rt);
        land(
            &mut rt,
            server(ManagedEvent::IdentityStanding(identity(
                shaman_protocol::IdentityBacking::None,
                Some("the TPM was cleared"),
            ))),
        );
        assert_eq!(
            text_of(&rt, "notice-strip-text"),
            "This server's hardware identity key can no longer sign."
        );
        assert_eq!(
            element(&rt, "notice-strip-action").label.as_deref(),
            Some("Remote access")
        );
        press(&mut rt, "notice-strip-action");
        assert!(recorded.revealed.borrow().is_empty());
        assert!(rt.state.settings.is_open());
        assert_eq!(
            rt.state.settings.group,
            shaman_protocol::settings::SettingGroup::RemoteAccess
        );

        // Started again with a new identity, the Server says so, and it goes.
        land(
            &mut rt,
            server(ManagedEvent::IdentityStanding(identity(
                shaman_protocol::IdentityBacking::None,
                None,
            ))),
        );
        assert!(find(&rt, "notice-strip-text").is_none());
    }

    #[test]
    fn blocked_serving_opens_local_remote_access() {
        let Opened {
            mut rt, recorded, ..
        } = Opening::new().open();
        let mut replies = running(&mut rt);
        let mut blocked = identity(shaman_protocol::IdentityBacking::None, None);
        blocked.startup_serving_blocked = Some(shaman_protocol::IdentityKeyProblem {
            disposition: shaman_protocol::IdentityProblemDisposition::RemediationOnly,
            hardware_backend: Some("TPM 2.0".to_owned()),
            cause: "the TPM is locked out".to_owned(),
            remediation: String::new(),
            blast_radius: None,
        });
        land(&mut rt, server(ManagedEvent::IdentityStanding(blocked)));
        assert_eq!(
            text_of(&rt, "notice-strip-text"),
            "Serving could not start because hardware identity is unavailable."
        );
        press(&mut rt, "notice-strip-action");
        assert!(recorded.revealed.borrow().is_empty());
        assert!(rt.state.settings.is_open());
        assert_eq!(
            rt.state.settings.group,
            shaman_protocol::settings::SettingGroup::RemoteAccess
        );

        key(&mut rt, Key::Escape);
        // Closing it keeps nothing at the Server: it is of this run alone.
        let _ = asked(&mut replies);
        press(&mut rt, "notice-strip-close");
        assert!(find(&rt, "notice-strip-text").is_none());
        let asks = asked(&mut replies);
        assert!(
            !asks.iter().any(|ask| matches!(
                ask,
                crate::run::Ask::Runtime(RuntimeRequest::DismissIdentitySoftwareNotice(_))
            )),
            "{asks:?}"
        );

        // Serving started after all: the Server says so, and it is gone for good.
        land(
            &mut rt,
            server(ManagedEvent::IdentityStanding(identity(
                shaman_protocol::IdentityBacking::None,
                None,
            ))),
        );
        assert!(find(&rt, "notice-strip-text").is_none());
    }

    #[test]
    fn closing_the_software_key_notice_asks_the_server_to_keep_it_closed_for_that_key() {
        let Opened { mut rt, .. } = Opening::new().open();
        let mut replies = running(&mut rt);
        land(
            &mut rt,
            server(ManagedEvent::IdentityStanding(identity(
                software(false),
                None,
            ))),
        );
        assert_eq!(
            text_of(&rt, "notice-strip-text"),
            "This server's identity key is software-backed, and hardware security is available."
        );
        assert_eq!(
            element(&rt, "notice-strip-action").label.as_deref(),
            Some("Remote access")
        );
        press(&mut rt, "notice-strip-action");
        assert_eq!(
            rt.state.settings.group,
            shaman_protocol::settings::SettingGroup::RemoteAccess
        );
        key(&mut rt, Key::Escape);
        let _ = asked(&mut replies);
        press(&mut rt, "notice-strip-close");
        assert!(find(&rt, "notice-strip-text").is_none());
        let asks = asked(&mut replies);
        assert!(
            asks.iter().any(|ask| matches!(
                ask,
                crate::run::Ask::Runtime(RuntimeRequest::DismissIdentitySoftwareNotice(
                    shaman_protocol::IdentityNoticeDismissal {
                        fingerprint,
                        best_available: None,
                    }
                )) if fingerprint == "sha256:soft"
            )),
            "the dismissal is kept by the server: {asks:?}"
        );
    }

    #[test]
    fn the_software_key_notice_closed_by_another_client_goes_from_the_strip() {
        let Opened { mut rt, .. } = Opening::new().open();
        let _replies = running(&mut rt);
        land(
            &mut rt,
            server(ManagedEvent::IdentityStanding(identity(
                software(false),
                None,
            ))),
        );
        assert!(find(&rt, "notice-strip-text").is_some());
        land(
            &mut rt,
            server(ManagedEvent::IdentityStanding(identity(
                software(true),
                None,
            ))),
        );
        assert!(find(&rt, "notice-strip-text").is_none());
    }
}
