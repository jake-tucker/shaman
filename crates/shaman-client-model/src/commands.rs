//! The command catalog: every Semantic Command a Client can invoke, by its
//! semantic ID, with what is declared beside it — its title and description,
//! how far its work travels, the slash command it answers to, and the keys
//! that reach it, in the model's own [`Chord`] — and what is read from that:
//! a command's descriptor, and the command a submitted draft spells.
//!
//! A command is the same command whichever Client invokes it and whatever
//! invokes it there, a key, a slash command, a click or a future plugin, so
//! both Clients answer to one catalog. What a command acts on when a Client
//! names a subject for it is that Client's.

pub(crate) mod catalog;
#[cfg(test)]
mod tests;

use std::{collections::HashMap, sync::LazyLock};

use crate::{
    chord::{Chord, Modifiers, WindowChord},
    metrics::{InsightsPanel, MetricsMeasure, MetricsRange, MetricsTab},
};
use shaman_protocol::{ClientKind, UsageMetricsBreakdown, UsageMetricsModelView};

use catalog::{LISTED_ORDER, NUMERIC_INSERT_COMMANDS, SEMANTIC_COMMANDS};

/// A Semantic Command, by its semantic ID.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SemanticCommandId {
    ApprovalOpen,
    ApprovalHide,
    ApprovalChoicePrevious,
    ApprovalChoiceNext,
    ApprovalChoose,
    ApprovalAccept,
    ApprovalAcceptForSession,
    ApprovalDecline,
    ApprovalDeclineAndInterrupt,
    ApprovalPostureCycle,
    ApprovalPostureOpen,
    ApprovalPosturePrevious,
    ApprovalPostureNext,
    ApprovalPostureSelect,
    ApprovalPostureClose,
    /// Brings the open Session down to what this side's Posture Ceiling on its
    /// Remote allows, where it runs above it: the one step that lets it be
    /// sent to again.
    ApprovalPostureLowerToCeiling,

    QuestionnaireScrollUp,
    QuestionnaireScrollDown,
    QuestionnaireRequestPrevious,
    QuestionnaireRequestNext,
    QuestionnaireBack,
    QuestionnaireNext,
    QuestionnaireOmit,
    QuestionnaireOpen,
    QuestionnaireHide,
    QuestionnaireChoicePrevious,
    QuestionnaireChoiceNext,
    QuestionnaireSelect,
    QuestionnaireReview,
    QuestionnaireSubmit,
    QuestionnaireDecline,

    ApplicationExit,
    /// Opens the Command Palette over the main view.
    CommandPaletteOpen,
    /// Restarts this machine's own Server, asking the reader to confirm first.
    ServerRestart,
    /// Moves the keys to the open Session's queued Prompts so the reader can
    /// steer, edit, or cancel one.
    QueuedPromptsOpen,
    /// Puts the composer's caret at the place on screen its subject names.
    /// A terminal's command, which a window asks for by what the press falls
    /// on instead; it stands in this catalog since both Clients answer to one.
    ComposerPlaceCursor,
    /// Gives the composer back the keys a side column holds, which a press
    /// anywhere in the main view asks for.
    ComposerFocus,
    /// Pastes what the host clipboard holds into the composer: an image as an
    /// Attachment, text as a bracketed paste of it would, and nothing else.
    ComposerClipboardPaste,
    /// Puts the words of the Collapsed Paste the composer's cursor stands
    /// beside back in place of its label, as ordinary text.
    ComposerPasteExpand,
    ComposerMenuPrevious,
    ComposerMenuNext,
    /// Invokes the composer menu's selected item, the way Enter acts on the
    /// Sidebar's own row menu.
    ComposerMenuSelect,
    /// Dismisses the composer's menu, leaving the draft alone.
    ComposerMenuClose,
    /// A click at the place on screen its subject names, with `modifiers`
    /// held, which the surface resolving it may read it differently by. The
    /// Client resolves the place against what it drew.
    /// A terminal's command, which a window asks for by what the press falls
    /// on instead; it stands in this catalog since both Clients answer to one.
    PointerClick {
        modifiers: Modifiers,
    },
    /// A drag to the place on screen its subject names.
    /// A terminal's command, which a window asks for by what the press falls
    /// on instead; it stands in this catalog since both Clients answer to one.
    PointerDrag,
    HyperlinkOpen,
    /// Opens an Attachment at full size from its thumbnail. Reserved, and
    /// bound to a thumbnail's click target, but it does nothing yet.
    AttachmentOpen,
    TextSelectionCopy,
    TextSelectionClear,
    /// Selects the word at the place on screen its subject names.
    /// A terminal's command, which a window asks for by what the press falls
    /// on instead; it stands in this catalog since both Clients answer to one.
    TextSelectionWord,
    /// Selects the line at the place on screen its subject names.
    /// A terminal's command, which a window asks for by what the press falls
    /// on instead; it stands in this catalog since both Clients answer to one.
    TextSelectionLine,
    ThemeList,
    ModelList,
    ModelOptions,
    ModelOptionsPrevious,
    ModelOptionsNext,
    ModelOptionsSelect,
    ModelOptionsApply,
    ModelOptionsCancel,
    ModelOptionReasoningCycle,
    SessionList,
    SessionDelete,
    SessionNew,
    /// Opens the Landing in the Sidekick Workspace of the Landing's Server,
    /// asking that Server for it — and so having it made there — first.
    SessionSidekick,
    /// Opens the Session of the Sidekick that sent a Message, or gave a
    /// Questionnaire its Answer, on the user's behalf, from what names it.
    SidekickOpen,
    SessionSettle,
    SessionUnsettle,
    /// Asks the open Session's Provider to compact its context now, carrying
    /// what was typed after `/compact` as instructions for the summary.
    SessionCompact,
    /// Asks the open Session's Provider what occupies its context, and shows
    /// the answer over the main view.
    SessionContext,
    ContextScrollUp,
    ContextScrollDown,
    ContextPageUp,
    ContextPageDown,
    ContextClose,
    /// Opens the Usage Metrics view over the whole frame and reads the
    /// Usage Metrics of the machine it stands on.
    MetricsShow,
    /// Opens the Issues browser over the columns and the main view, or
    /// leaves it for what it covered.
    IssuesToggle,
    /// Opens the desktop network map showing this machine's pairings, or
    /// leaves it for what it covered.
    NetworkMapToggle,
    /// Steps back in the active network map window's navigation history.
    NetworkMapBack,
    /// Steps forward in the active network map window's navigation history.
    NetworkMapForward,
    /// Focuses the machine search input inside the active network map window.
    NetworkMapSearch,
    /// Zooms in inside the active network map window.
    NetworkMapZoomIn,
    /// Zooms out inside the active network map window.
    NetworkMapZoomOut,
    /// Fits all visible machines inside the active network map window.
    NetworkMapFitAll,
    /// Discards manual positions and arranges the active network map window again.
    NetworkMapResetLayout,
    /// Centres the active network map window on this machine.
    NetworkMapCentre,
    /// Frames the active selection inside the active network map window.
    NetworkMapFocusSelection,
    /// Switches the active network map window to the graph presentation.
    NetworkMapShowGraph,
    /// Switches the active network map window to the list presentation.
    NetworkMapShowList,
    /// Takes the issue the next Session would begin from off the Landing.
    LandingIssueDetach,
    /// Takes the pull request the next Session would begin to work on off the
    /// Landing, which stays where it is checked out.
    LandingPullRequestDetach,
    /// Opens the list of what the open Session links, with how each pull
    /// request is watched, or closes it.
    LinksToggle,
    /// Opens the field taking what to link to the open Session next.
    LinkAdd,
    /// Inspect, open or stop a server-run watch.
    WatchesOpen,
    /// Watches a run by URL, or the open Session's pull request until its checks finish, or
    /// until it is merged where `/watch merged` says so.
    Watch,
    /// Watches the open Session's pull request no more.
    PullRequestUnwatch,
    /// Opens the stacked git actions on what the branch most wants, or closes
    /// them, what is under way going on.
    GitActionsToggle,
    /// Opens the stacked git actions on a commit.
    GitCommit,
    /// Opens the stacked git actions on a push.
    GitPush,
    /// Opens the stacked git actions on opening a pull request.
    GitPullRequest,
    /// Opens the stacked git actions on a commit and a push.
    GitCommitPush,
    /// Opens the stacked git actions on a commit, a push and a pull request.
    GitCommitPushPullRequest,
    /// Opens the checking out of a pull request to begin a Session on, the one
    /// `/checkout-pr <reference>` names found at once.
    PullRequestCheckout,
    /// Reads the Usage Metrics view's figures again.
    MetricsRefresh,
    /// Closes the Usage Metrics view, back to whatever it covered.
    MetricsClose,
    /// Shows the usage of the machine after the Usage Metrics view's, the
    /// last turning back to the first.
    MetricsMachineNext,
    /// Shows the usage of one machine in the Usage Metrics view, by its
    /// place among those its selector offers, counted from the first.
    MetricsMachineSelect,
    /// Shows one range in the Usage Metrics view, reading it anew.
    MetricsRangeSelect(MetricsRange),
    /// Shows the range after the Usage Metrics view's in its range bar.
    MetricsRangeNext,
    /// Shows the range before the Usage Metrics view's in its range bar.
    MetricsRangePrevious,
    /// Plots one measure in the Usage Metrics view, from the figures it
    /// already holds.
    MetricsMeasureSelect(MetricsMeasure),
    /// Plots the measure after the Usage Metrics view's, the last turning
    /// back to the first.
    MetricsMeasureNext,
    /// Splits the Usage Metrics view's bars by one breakdown, reading them
    /// anew.
    MetricsBreakdownSelect(UsageMetricsBreakdown),
    /// Splits the Usage Metrics view's bars by the breakdown after its own,
    /// the last turning back to the first.
    MetricsBreakdownNext,
    /// Files the Usage Metrics view's work under the Models its Agent
    /// Selections named or the Models that ran it, reading it anew, where
    /// its bars are split by Model.
    MetricsModelViewSelect(UsageMetricsModelView),
    /// Files the Usage Metrics view's work under the other Model view, where
    /// its bars are split by Model.
    MetricsModelViewToggle,
    /// Selects the bucket before the Usage Metrics view's selected one, or
    /// the last where none is, stopping at the first.
    MetricsBucketPrevious,
    /// Selects the bucket after the Usage Metrics view's selected one, or
    /// the first where none is, stopping at the last.
    MetricsBucketNext,
    /// Selects the Usage Metrics view's first bucket.
    MetricsBucketFirst,
    /// Selects the Usage Metrics view's last bucket.
    MetricsBucketLast,
    /// Selects one of the Usage Metrics view's buckets by its place among
    /// them, counted from the first; a place past the last selects the last.
    MetricsBucketSelect {
        bucket: usize,
    },
    /// Clears the Usage Metrics view's bucket selection, so its legend reads
    /// the range again.
    MetricsBucketClear,
    /// Hides one of the Usage Metrics view's series from its chart, or shows
    /// it again, by its place among the legend's rows, counted from the
    /// first.
    MetricsSeriesToggle {
        series: usize,
    },
    /// Shows one of the Usage Metrics view's series alone, hiding every
    /// other, by its place among the legend's rows; where it is already shown
    /// alone, shows every series again.
    MetricsSeriesSolo {
        series: usize,
    },
    /// Focuses the row before the Usage Metrics view's focused one among its
    /// lists, or the last where none is focused.
    MetricsFocusPrevious,
    /// Focuses the row after the Usage Metrics view's focused one among its
    /// lists, or the first where none is focused.
    MetricsFocusNext,
    /// Lets go of the Usage Metrics view's list focus.
    MetricsFocusClear,
    /// Opens one of the Sessions the Usage Metrics view lists as costing the
    /// most, by its place among them, counted from the first, closing the
    /// view.
    MetricsSessionOpen {
        session: usize,
    },
    /// Shows one tab of the Usage Metrics view, reading it where it has no
    /// figures for the range.
    MetricsTabSelect(MetricsTab),
    /// Shows the Usage Metrics view's tab after the one showing.
    MetricsTabNext,
    /// Shows the Usage Metrics view's tab before the one showing.
    MetricsTabPrevious,
    /// Focuses one of the Insights tab's panels.
    MetricsPanelFocus(InsightsPanel),
    /// Focuses the Insights panel after the focused one, the last turning
    /// round to the first, or the first where none is focused.
    MetricsPanelFocusNext,
    /// Focuses the Insights panel before the focused one, the first turning
    /// round to the last, or the last where none is focused.
    MetricsPanelFocusPrevious,
    /// Leaves the focused Insights panel, and what it had selected.
    MetricsPanelFocusClear,
    /// Clears what the focused Insights panel has selected, keeping its
    /// focus.
    MetricsPanelItemClear,
    /// Selects the item before the one the focused Insights panel has
    /// selected — a Turns panel's duration bin, say — or its last where none
    /// is.
    MetricsPanelItemPrevious,
    /// Selects the item after the one the focused Insights panel has
    /// selected, or its first where none is.
    MetricsPanelItemNext,
    /// Selects the item a row above the one the focused Insights panel has
    /// selected — the same hour of the day before, on the heatmap — or its
    /// last where none is.
    MetricsPanelItemUp,
    /// Selects the item a row below the one the focused Insights panel has
    /// selected, or its first where none is.
    MetricsPanelItemDown,
    /// Selects one of an Insights panel's items by its place among them,
    /// counted from the first, focusing the panel.
    MetricsPanelItemSelect {
        panel: InsightsPanel,
        item: usize,
    },
    /// Opens one of an Insights panel's items by its place among them,
    /// counted from the first: a Workspaces row opens Overview by Workspace
    /// showing that Workspace alone. A panel whose items open nothing does
    /// nothing.
    MetricsPanelItemOpen {
        panel: InsightsPanel,
        item: usize,
    },
    /// Scrolls an Insights panel's rows a row back toward its first,
    /// whether or not it is focused.
    MetricsPanelScrollUp {
        panel: InsightsPanel,
    },
    /// Scrolls an Insights panel's rows a row on toward its last, whether
    /// or not it is focused.
    MetricsPanelScrollDown {
        panel: InsightsPanel,
    },
    /// Sorts the Insights Tools panel by failures, or by uses again.
    MetricsToolsSortToggle,
    /// Scrolls the Insights tab's panels a frame back toward the first.
    MetricsInsightsPageUp,
    /// Scrolls the Insights tab's panels a frame on toward the last.
    MetricsInsightsPageDown,
    /// Scrolls the Insights tab's panels a wheel's step back toward the
    /// first.
    MetricsInsightsScrollUp,
    /// Scrolls the Insights tab's panels a wheel's step on toward the last.
    MetricsInsightsScrollDown,
    /// Opens the Icon Picker over a Session, which the picker only does while
    /// `appearance.showIcons` is on: inert with it off, so a header press or a
    /// menu item stays quiet rather than opening a picker no glyph could draw.
    SessionIconChoose,
    /// Opens the Icon Picker over a Workspace, on the same terms
    /// [`Self::SessionIconChoose`] opens it over a Session: inert while
    /// `appearance.showIcons` is off.
    WorkspaceIconChoose,
    /// Opens the Icon Picker over a Remote — the one its Origin subject
    /// names — on the same terms [`Self::SessionIconChoose`] opens it over a
    /// Session: inert while `appearance.showIcons` is off.
    RemoteIconChoose,
    /// Opens the rename dialog over a Session — the one its subject names, or
    /// the open one where it names none. `/rename <title>` names the Title
    /// itself, which is set at once where it can stand as written.
    SessionRename,
    /// Moves the open Session to another directory of its Server: the one
    /// `/move <path>` names, read there as the Directory Browser's path
    /// field reads one, or the one chosen from the picker bare `/move` opens.
    SessionMove,
    RenameInsert,
    RenameDeleteBackward,
    /// Empties the rename dialog's field.
    RenameClear,
    /// Asks the Session's Origin for a Title proposal derived from its
    /// Prompts so far, which replaces the field's text when it arrives.
    RenameDerive,
    /// Renames the Session to what the field holds.
    RenameSave,
    /// Stops a proposal still being derived, giving the field its text back,
    /// or closes the dialog where none is.
    RenameCancel,
    IconPickerLeft,
    IconPickerRight,
    IconPickerUp,
    IconPickerDown,
    IconPickerChoose,
    IconPickerClose,
    IconPickerSearchInsert,
    IconPickerSearchDelete,
    /// Opens the Description editor over a Workspace the Workspace Picker
    /// offers — the one its subject names, or the row the reader is on —
    /// seeded with the Description it carries.
    WorkspaceDescriptionEdit,
    WorkspaceDescriptionInsert,
    WorkspaceDescriptionDeleteBackward,
    /// Empties the Description editor, which saved as it stands clears the
    /// Workspace's Description so Shaman may derive one again.
    WorkspaceDescriptionClear,
    /// Sends the Description editor's text to its Workspace's own Origin.
    WorkspaceDescriptionSave,
    WorkspaceDescriptionCancel,
    WorkspacePickerMenuPrevious,
    WorkspacePickerMenuNext,
    /// Invokes the Workspace Picker row menu's selected item, the way Enter
    /// acts on the Sidebar's own row menu.
    WorkspacePickerMenuSelect,
    /// Dismisses the Workspace Picker row menu, leaving its row alone.
    WorkspacePickerMenuClose,
    RemoteAccessOpen,
    PeersOpen,
    ConnectOpen,
    /// Opens the Connect overlay straight on Invite entry, where a Pairing is
    /// formed, rather than on the picker that chooses among formed ones.
    PairOpen,
    ConnectReviewBack,
    ConnectConfirm,
    ConnectFocusNext,
    ConnectPrevious,
    ConnectNext,
    LandingMove,
    ConnectMoveAddressUp,
    ConnectMoveAddressDown,
    ConnectRestoreOrder,
    ConnectPairAnother,
    /// Asks the Server's Relays again which machines are logged in there.
    ConnectLookAgain,
    /// Paste an invite for the selected discovery fingerprint.
    ConnectPasteSelected,
    ConnectInteractivePair,
    VerifyInteractiveCode,
    EndInteractivePair,
    /// Arms the selected Remote's removal, and removes it when it is already
    /// armed: ending a Pairing is asked for twice.
    ConnectEditRemote,
    RemoteEditInsert,
    RemoteEditDelete,
    RemoteEditPreviousIcon,
    RemoteEditNextIcon,
    RemoteEditSave,
    RemoteEditCancel,
    ConnectRemoveRemote,
    /// Takes what the option to pair back offers: chooses it where it can be
    /// chosen, and otherwise puts right what stands in its way.
    ConnectPairBackAct,
    /// Adds a Relay, for the option to pair back to have a way to offer.
    ConnectPairBackAddRelay,
    /// Names and accepts the offer to pair back the selected row is.
    ConnectAcceptOffer,
    /// Declines the offer to pair back the selected row is, asked twice.
    ConnectDeclineOffer,
    ConnectCheckOffer,
    ConnectToggleOfferSharing,
    /// Withdraws the offer to pair back the selected Remote stands under.
    ConnectWithdrawOffer,
    /// Scrolls what overflows the Connect step the reader is on — an
    /// Invite's preview, or why a redemption was refused — a Row back, or a
    /// Row on, so every way an Invite offers is read before it is trusted.
    ConnectScrollUp,
    ConnectScrollDown,
    /// Scrolls it a page back, or a page on.
    ConnectPageUp,
    ConnectPageDown,
    ConnectClose,
    /// Opens the view of how this machine serves: the Peers paired with it and
    /// the Invite that stands, changing neither.
    ServeOpen,
    InviteComputer,
    /// Stop serving while keeping pairings and saved grants.
    ServeTurnOff,
    ServeRetry,
    /// Begins a fresh Invite: the ways it offers, and what it lets whoever
    /// redeems it do.
    ServeIssueInvite,
    /// Review the same grant and ways, then show the issued invite as a QR code.
    ServeInvitePhone,
    /// Opens the editor of what the Invite being begun lets its Peer do.
    ServeInviteGrant,
    /// Opens the editor of what the selected Peer may do here.
    ServeEditPeer,
    /// Takes the choice before, or after, on the row of that editor the keys
    /// are on: a Preset, a Capability, or a Posture Ceiling.
    ServeGrantPreviousChoice,
    ServeGrantNextChoice,
    /// Saves what the editor holds, as one change.
    ServeGrantSave,
    /// Leaves the editor, changing nothing.
    ServeGrantCancel,
    ServePrevious,
    ServeNext,
    ServeToggleAddress,
    /// Expand the local and external ports in the network group.
    ServeNetworkDetails,
    ServeConfirm,
    ServeRevealInvite,
    ServeCopyInvite,
    ServeEndInvite,
    ServeRemovePeer,
    /// Arms the removal of every Peer, and removes them when it is already
    /// armed.
    ServeRemoveEveryPeer,
    /// Draws the Invite shown as a QR code in place of `/serve`'s overlay, and
    /// takes it down again.
    ServeShowQrCode,
    ServeHideQrCode,
    /// Explicitly opens one experimental interactive pairing attempt for the
    /// live invite shown in `/serve`.
    ServeInteractivePair,
    /// Immediately issues a replacement invite after uncertain interactive
    /// delivery in `/serve`.
    ServeInteractiveReplace,
    ServeRelayLogin,
    ServeRelayServeThrough,
    ServeRelayAdd,
    /// Opens the inline invite-only hostname prompt in `/serve`.
    ServeAddHostname,
    /// Edit one address in the current invitation.
    ServeEditAddress,
    /// Review sharing an invitation hostname with all paired devices.
    ServeShareHostname,
    /// Opens the inline manual IP endpoint prompt in `/serve`.
    ServeAddManualIp,
    /// Inserts typed or pasted text into the `/serve` direct extra prompt.
    ServeDirectExtraInsert,
    /// Deletes the last character in the `/serve` direct extra prompt.
    ServeDirectExtraBackspace,
    /// Validates and adds the current `/serve` direct extra prompt value.
    ServeDirectExtraConfirm,
    /// Closes the `/serve` direct extra prompt without adding it.
    ServeDirectExtraCancel,
    /// Asks, guarded, to move a software-backed identity key to hardware,
    /// where hardware could keep it.
    ServeMoveToHardware,
    /// Has the Server keep the Notice that hardware could keep the
    /// software-backed identity key dismissed for good, for that key.
    ServeDismissIdentityNotice,
    /// Creates this machine's identity without issuing an invite.
    ServeCreateIdentity,
    /// Reveals or hides this machine's full 64-hex fingerprint in `/serve`.
    ServeToggleFingerprint,
    /// Copies the revealed full fingerprint (local or peer) in `/serve`.
    ServeCopyFingerprint,
    /// Reveals or hides the selected peer's saved identity details in `/serve`.
    ServeTogglePeerDetails,
    ServeCopyPeerRedactedHistory,
    /// Regenerates a stale invite in `/serve` with current direct ways.
    ServeRegenerateInvite,
    /// Reveals or hides the selected remote's passive connection and identity details in `/connect`.
    ConnectToggleRemoteDetails,
    /// Runs an explicit bounded Check connectivity probe for the selected remote in `/connect`.
    ConnectCheckConnectivity,
    /// Copies the full fingerprint shown in `/connect` preview or remote details.
    ConnectCopyFingerprint,
    /// Copies the redacted connectivity history shown in `/connect` remote details.
    ConnectCopyRedactedHistory,
    /// Moves backward in the inline first-use identity step.
    IdentityStepPrevious,
    /// Moves forward in the inline first-use identity step.
    IdentityStepNext,
    /// Confirms the highlighted choice in the inline first-use identity step.
    IdentityStepConfirm,
    /// Turns serving off before creating an identity.
    IdentityStepTurnOffServing,
    /// Retries hardware capability probing in the inline first-use identity step.
    IdentityStepRetry,
    /// Cancels or steps back from the inline first-use identity step.
    IdentityStepCancel,
    ServeClose,
    /// Moves the keys of the identity modal between its act and `Cancel`.
    IdentityModalSwitch,
    /// Presses the identity modal's button the keys are on.
    IdentityModalChoose,
    /// Closes the identity modal, changing nothing.
    IdentityModalCancel,
    RelayOpen,
    RelayPrevious,
    RelayNext,
    /// Opens the address entry from the Relay list, and adds the Relay at
    /// the address typed there from the entry: adding is one act begun in one
    /// place and finished in the other.
    RelayAdd,
    RelayAddressInsert,
    RelayAddressDeleteBackward,
    /// Logs in at the selected Relay, or shows again the login already under
    /// way there. Naming a Relay, it opens the list on that one and logs in
    /// there — or, where the Server holds no entry for it, offers to add it —
    /// which is where a Notice of a Relay needing a login, and a Remote out
    /// of reach for want of one, lead their reader.
    RelayLogin,
    RelayCopyAddress,
    RelayCopyCode,
    RelayOpenBrowser,
    RelayAddLogin,
    /// Arms the selected Relay's removal, and removes it when it is already
    /// armed, as ending a Pairing is asked for twice.
    RelayRemove,
    /// Chooses that the Server Serves through the selected Relay where it
    /// does not, and that it does not where it does. The choice is stored
    /// with the Relay's entry whether or not the Server is logged in there,
    /// and opens nothing until it is, and Serving is on.
    RelayServeThroughToggle,
    /// Steps back to the Relay list from the address entry or the login
    /// display, and closes the list itself.
    RelayClose,
    /// Opens Onboarding at its first step over whatever is on screen, the
    /// Landing or a Session, every step showing the current values.
    OnboardingOpen,
    /// Moves the cursor of Onboarding's Providers step to the Provider above,
    /// or below, wrapping past either end.
    OnboardingProvidersPrevious,
    OnboardingProvidersNext,
    /// Turns the Provider under the cursor of Onboarding's Providers step on
    /// or off, writing its Enablement at once.
    OnboardingProvidersToggle,
    /// Re-reads every Provider's Availability from Onboarding's Providers
    /// step, for a reader who has just fixed one outside Shaman.
    OnboardingProvidersRecheck,
    /// Moves Row Focus on Onboarding's Icons step to the answer above, or
    /// below, wrapping past either end; from neither answer, to the last, or
    /// the first.
    OnboardingIconsPrevious,
    OnboardingIconsNext,
    /// Confirms the Onboarding step on show and moves to the next, or
    /// finishes the flow on its last.
    OnboardingNext,
    OnboardingBack,
    /// Leaves Onboarding from any step, which counts as taking it.
    OnboardingLeave,
    /// Moves Row Focus on Onboarding's Derivation step to the row above.
    OnboardingDerivationPrevious,
    /// Moves Row Focus on Onboarding's Derivation step to the row below.
    OnboardingDerivationNext,
    OnboardingDerivationPageUp,
    OnboardingDerivationPageDown,
    /// Moves focus on Onboarding's Workspace Roots step to the row above, or
    /// below, wrapping past either end.
    OnboardingRootsPrevious,
    OnboardingRootsNext,
    /// Adds the typed or pasted text its invocation carries to the end of
    /// the focused row of Onboarding's Workspace Roots step.
    OnboardingRootsInsert,
    OnboardingRootsDeleteBackward,
    /// Removes the focused entry from Onboarding's Workspace Roots step.
    OnboardingRootsRemove,
    /// Opens the Directory Browser over Onboarding's Workspace Roots step,
    /// whose choice stands in the focused entry's place or is added at the
    /// row past the last entry.
    OnboardingRootsBrowse,
    SidebarToggle,
    SidebarWiden,
    SidebarNarrow,
    /// Sets the Sidebar's width, in a terminal's columns, as a drag of its
    /// edge asks for.
    /// A terminal's command, which a window asks for by what the press falls
    /// on instead; it stands in this catalog since both Clients answer to one.
    SidebarWidthSet {
        columns: u64,
    },
    SidebarWidthReset,
    SidebarPrevious,
    SidebarNext,
    SidebarAttach,
    SidebarLeave,
    /// Gives a shown Sidebar the keys without ever hiding it, which a press on
    /// its search box asks for.
    SidebarFocus,
    /// Opens the Sidebar or its peek and puts the keys in its scope selector.
    SidebarScopeChoose,
    SidebarMenuPrevious,
    SidebarMenuNext,
    SidebarMenuSelect,
    SidebarMenuClose,
    AsideToggle,
    AsideWiden,
    AsideNarrow,
    /// Sets the Aside's width, in a terminal's columns, as a drag of its
    /// edge asks for.
    /// A terminal's command, which a window asks for by what the press falls
    /// on instead; it stands in this catalog since both Clients answer to one.
    AsideWidthSet {
        columns: u64,
    },
    AsideWidthReset,
    AsideLeave,
    AsidePrevious,
    AsideNext,
    AsideOpen,
    RemoteRetry,
    SettingsOpen,
    /// Opens the settings on Integrations, where this machine's GitHub hosts
    /// and sign-ins are managed: what an error's `Open Integrations settings`
    /// invokes.
    SettingsIntegrationsOpen,
    /// Opens `/update`, this machine's software update: the release an
    /// update moves to, its notes, and what may be done about it.
    UpdateOpen,
    /// Opens `/wsl`, Windows WSL2 distribution setup and management.
    /// Offered only on Windows (`Platform::Windows`); hidden on macOS and Linux.
    WslOpen,
    /// Has this machine's Server check for a newer release now, whatever
    /// `updates.mode` says.
    UpdateCheck,
    UpdateClose,
    UpdateActionPrevious,
    UpdateActionNext,
    /// Runs the action `/update` has focused.
    UpdateActionRun,
    UpdateNotesPageUp,
    UpdateNotesPageDown,
    /// Hides the passive indicator of the release the updater stands at,
    /// until a newer one, on every Client.
    UpdateSnooze,
    /// Downloads, verifies and stages the release an update moves to, where
    /// the updater does not of its own accord.
    UpdateStage,
    /// Asks the reader to confirm applying the staged update.
    UpdateApplyConfirm,
    /// Applies the staged update, restarting this machine's Server.
    UpdateApply,
    /// Leaves the confirmation, applying nothing.
    UpdateApplyCancel,
    /// Copies the command that upgrades an install updated by hand.
    UpdateCopyCommand,
    /// Copies the address of the release on GitHub.
    UpdateCopyReleaseUrl,
    SettingsPrevious,
    SettingsNext,
    SettingsTabPrevious,
    SettingsTabNext,
    SettingsRowOpen,
    /// Steps the keys back out of a Provider's own Settings onto the list of
    /// Providers they were stepped into from.
    SettingsProviderLeave,
    /// Turns the Provider in focus on, or off where it is on.
    SettingsProviderToggle,
    /// Has the Server look at every Provider's Availability again.
    SettingsProvidersRecheck,
    /// Has the Server read what the ACP Registry offers now, which an
    /// installed Provider's update is judged by.
    SettingsProvidersCheckUpdates,
    /// Updates the Provider in focus, installed from the ACP Registry, asking
    /// the reader's word first where the ACP Registry quarantined what it
    /// installs; asked again while asking, it is that word.
    SettingsProviderUpdate,
    /// Takes back the question updating the Provider in focus asks.
    SettingsProviderUpdateCancel,
    SettingsValueCycle,
    /// Steps the focused setting to its previous value, stopping at the first.
    SettingsValuePrevious,
    /// Steps the focused setting to its next value, stopping at the last.
    SettingsValueNext,
    SettingsReset,
    /// Toggles the focused Setting row's inline metadata disclosure.
    SettingsRowDetailsToggle,
    /// Copies the focused Setting row's Config Document key to the clipboard.
    SettingsRowKeyCopy,
    SettingsClose,
    SettingsNumericInsert(NumericDigit),
    SettingsNumericDeleteBackward,
    SettingsNumericApply,
    SettingsNumericCancel,
    SettingsListPrevious,
    SettingsListNext,
    /// Adds the typed or pasted text its invocation carries to the end of the
    /// list editor's focused row, which makes the row past the last entry an
    /// entry of its own.
    SettingsListInsert,
    SettingsListDeleteBackward,
    /// Removes the list editor's focused entry from the draft.
    SettingsListRemove,
    /// Opens the Directory Browser over the list editor of a list of
    /// directories, whose choice stands in the focused entry's place or is
    /// added at the row past the last entry.
    SettingsListBrowse,
    /// Pins the list editor's whole draft as one mutation, or names the entry
    /// its Setting refuses.
    SettingsListSave,
    SettingsListCancel,
    /// Puts the typed or pasted text its invocation carries where the caret
    /// stands in the text editor.
    SettingsTextInsert,
    SettingsTextDeleteBackward,
    SettingsTextDeleteForward,
    SettingsTextLeft,
    SettingsTextRight,
    SettingsTextUp,
    SettingsTextDown,
    SettingsTextLineStart,
    SettingsTextLineEnd,
    SettingsTextSave,
    SettingsTextCancel,
    /// The settings panel's Providers tab, its ACP Registry browser and its
    /// manual ACP form, and Onboarding's way into that browser.
    SettingsProvidersBrowseRegistry,
    SettingsProvidersAddManual,
    RegistryBrowserPrevious,
    RegistryBrowserNext,
    RegistryBrowserSearchInsert,
    RegistryBrowserSearchDeleteBackward,
    RegistryBrowserChannelCycle,
    RegistryBrowserRefresh,
    RegistryBrowserInstall,
    RegistryBrowserClose,
    /// Takes back the question a quarantined entry asks before it installs.
    RegistryBrowserInstallCancel,
    /// Chooses the channel an entry installs through, among those it offers.
    RegistryBrowserChannelChoose,
    ManualFormPrevious,
    ManualFormNext,
    ManualFormInsert,
    ManualFormDeleteBackward,
    ManualFormRemoveRow,
    ManualFormRevealToggle,
    ManualFormEnter,
    ManualFormSave,
    ManualFormCancel,
    OnboardingProvidersBrowseRegistry,
    SubagentBrowse,
    SubagentOpen,
    SubagentStop,
    SubagentLeave,
    TranscriptFoldsToggle,
    TranscriptGroupsToggle,
    TranscriptTurnToggle,
    TranscriptTurnsToggle,
    /// Moves the keys into the open Session's Transcript so a reader can walk
    /// its rows by key.
    TranscriptFocus,
    WorkspaceList,
    /// Opens the Directory Browser over the Landing's Server's directories,
    /// rooted at the Landing's Execution Directory.
    WorkspaceBrowse,
    DirectoryBrowserPrevious,
    DirectoryBrowserNext,
    /// Opens the Directory Browser's focused row where it is closed, and
    /// closes it where it is open.
    DirectoryBrowserRowToggle,
    /// Opens the Directory Browser's focused row and steps focus onto its
    /// first child.
    DirectoryBrowserRowEnter,
    /// Steps the Directory Browser's focus onto the focused row's parent, or
    /// on the root stands the tree on the root's parent.
    DirectoryBrowserRowParent,
    /// Adds the typed or pasted text its invocation carries to the end of the
    /// Directory Browser's path field.
    DirectoryBrowserPathInsert,
    DirectoryBrowserPathDeleteBackward,
    /// Completes the Directory Browser's path field to the focused row.
    DirectoryBrowserPathComplete,
    /// Chooses the Directory Browser's focused row as where the next Session
    /// works, as choosing a Workspace in the Workspace Picker does — or, for
    /// a browser the list editor opened, as an entry of its draft.
    DirectoryBrowserChoose,
    DirectoryBrowserClose,
    /// Shows the Directory Browser's hidden directories among the others, or
    /// leaves them out again, for the rest of the client run.
    DirectoryBrowserHiddenToggle,
    WorktreeRemove,
    WorktreeForceRemove,
    WorktreeList,
    WorktreePrevious,
    WorktreeNext,
    WorktreeSelect,
    WorktreeClose,
    /// Opens a rendered diagram in the expanded full-window viewer.
    DiagramExpand,
    /// Toggles one diagram between its rendered view and highlighted source.
    DiagramSourceToggle,
    /// Copies a diagram's raw source without Markdown fences.
    DiagramCopySource,
    /// Copies a diagram's rasterized image to the clipboard.
    DiagramCopyImage,
    /// Saves a diagram as a self-contained SVG file.
    DiagramSaveSvg,
    /// Saves a diagram as a PNG image file.
    DiagramSavePng,
    /// Zooms in inside the expanded diagram viewer.
    DiagramViewerZoomIn,
    /// Zooms out inside the expanded diagram viewer.
    DiagramViewerZoomOut,
    /// Fits the diagram to the expanded viewer's viewport.
    DiagramViewerFit,
    /// Resets zoom and pan to actual size in the expanded diagram viewer.
    DiagramViewerReset,
    /// Closes the expanded diagram viewer and restores focus.
    DiagramViewerClose,
    /// Opens a published visual in the still preview viewer.
    VisualOpen,
    /// Activates an on-demand published visual to load interactively.
    VisualActivate,
    /// Restarts an interactive visual to its published initial state.
    VisualRestart,
    /// Deliberately focuses an inline interactive visual so wheel and keyboard input route to it.
    VisualFocus,
    /// Releases deliberate focus from an inline interactive visual back to the transcript.
    VisualFocusRelease,
    /// Copies the accessible description of a published visual to the clipboard.
    VisualCopyDescription,
    /// Closes the published visual preview viewer and restores focus.
    VisualViewerClose,
    /// Exports a published visual as a standalone offline HTML file.
    VisualSaveHtml,
    /// Inspects the authored HTML source of a published visual.
    VisualViewSource,
    /// Copies the authored HTML source of the currently viewed published visual.
    VisualCopySource,
    /// Copies the current live interactive visual viewport as a PNG image to the clipboard.
    VisualCopyImage,
    /// Saves the current live interactive visual viewport as a PNG image file.
    VisualSavePng,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum NumericDigit {
    Zero,
    One,
    Two,
    Three,
    Four,
    Five,
    Six,
    Seven,
    Eight,
    Nine,
}

impl NumericDigit {
    const ALL: [Self; 10] = [
        Self::Zero,
        Self::One,
        Self::Two,
        Self::Three,
        Self::Four,
        Self::Five,
        Self::Six,
        Self::Seven,
        Self::Eight,
        Self::Nine,
    ];
    const CHARACTERS: [char; 10] = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];
    const COMMAND_IDS: [&'static str; 10] = [
        "settings.numeric.insert.0",
        "settings.numeric.insert.1",
        "settings.numeric.insert.2",
        "settings.numeric.insert.3",
        "settings.numeric.insert.4",
        "settings.numeric.insert.5",
        "settings.numeric.insert.6",
        "settings.numeric.insert.7",
        "settings.numeric.insert.8",
        "settings.numeric.insert.9",
    ];
    const TITLES: [&'static str; 10] = [
        "Insert 0", "Insert 1", "Insert 2", "Insert 3", "Insert 4", "Insert 5", "Insert 6",
        "Insert 7", "Insert 8", "Insert 9",
    ];

    pub fn from_char(character: char) -> Option<Self> {
        Self::CHARACTERS
            .iter()
            .position(|candidate| *candidate == character)
            .map(|index| Self::ALL[index])
    }

    pub const fn as_char(self) -> char {
        Self::CHARACTERS[self as usize]
    }

    const fn command_id(self) -> &'static str {
        Self::COMMAND_IDS[self as usize]
    }

    const fn title(self) -> &'static str {
        Self::TITLES[self as usize]
    }
}

impl SemanticCommandId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApprovalOpen => "approval.open",
            Self::ApprovalHide => "approval.hide",
            Self::ApprovalChoicePrevious => "approval.choice.previous",
            Self::ApprovalChoiceNext => "approval.choice.next",
            Self::ApprovalChoose => "approval.choose",
            Self::ApprovalAccept => "approval.decision.accept",
            Self::ApprovalAcceptForSession => "approval.decision.accept-for-session",
            Self::ApprovalDecline => "approval.decision.decline",
            Self::ApprovalDeclineAndInterrupt => "approval.decision.decline-and-interrupt",
            Self::ApprovalPostureCycle => "approval-posture.cycle",
            Self::ApprovalPostureOpen => "approval-posture.open",
            Self::ApprovalPosturePrevious => "approval-posture.previous",
            Self::ApprovalPostureNext => "approval-posture.next",
            Self::ApprovalPostureSelect => "approval-posture.select",
            Self::ApprovalPostureClose => "approval-posture.close",
            Self::ApprovalPostureLowerToCeiling => "approval-posture.lower-to-ceiling",
            Self::QuestionnaireScrollUp => "questionnaire.scroll.up",
            Self::QuestionnaireScrollDown => "questionnaire.scroll.down",
            Self::QuestionnaireRequestPrevious => "questionnaire.request.previous",
            Self::QuestionnaireRequestNext => "questionnaire.request.next",
            Self::QuestionnaireBack => "questionnaire.back",
            Self::QuestionnaireNext => "questionnaire.next",
            Self::QuestionnaireOmit => "questionnaire.omit",
            Self::QuestionnaireOpen => "questionnaire.open",
            Self::QuestionnaireHide => "questionnaire.hide",
            Self::QuestionnaireChoicePrevious => "questionnaire.choice.previous",
            Self::QuestionnaireChoiceNext => "questionnaire.choice.next",
            Self::QuestionnaireSelect => "questionnaire.select",
            Self::QuestionnaireReview => "questionnaire.review",
            Self::QuestionnaireSubmit => "questionnaire.submit",
            Self::QuestionnaireDecline => "questionnaire.decline",
            Self::PointerClick { .. } => "pointer.click",
            Self::PointerDrag => "pointer.drag",
            Self::HyperlinkOpen => "hyperlink.open",
            Self::AttachmentOpen => "attachment.open",
            Self::TextSelectionCopy => "text_selection.copy",
            Self::TextSelectionClear => "text_selection.clear",
            Self::TextSelectionWord => "text_selection.word",
            Self::TextSelectionLine => "text_selection.line",
            Self::ComposerPlaceCursor => "composer.cursor.place",
            Self::ComposerFocus => "composer.focus",
            Self::ComposerClipboardPaste => "composer.clipboard.paste",
            Self::ComposerPasteExpand => "composer.paste.expand",
            Self::ComposerMenuPrevious => "composer.menu.previous",
            Self::ComposerMenuNext => "composer.menu.next",
            Self::ComposerMenuSelect => "composer.menu.select",
            Self::ComposerMenuClose => "composer.menu.close",
            Self::ApplicationExit => "application.exit",
            Self::CommandPaletteOpen => "command-palette.open",
            Self::ServerRestart => "server.restart",
            Self::QueuedPromptsOpen => "queued-prompts.open",
            Self::ThemeList => "theme.list",
            Self::ModelList => "model.list",
            Self::ModelOptions => "model.options",
            Self::ModelOptionsPrevious => "model.options.previous",
            Self::ModelOptionsNext => "model.options.next",
            Self::ModelOptionsSelect => "model.options.select",
            Self::ModelOptionsApply => "model.options.apply",
            Self::ModelOptionsCancel => "model.options.cancel",
            Self::ModelOptionReasoningCycle => "model.option.reasoning.cycle",
            Self::SessionList => "session.list",
            Self::SessionDelete => "session.delete",
            Self::SessionNew => "session.new",
            Self::SessionSidekick => "session.sidekick",
            Self::SidekickOpen => "sidekick.open",
            Self::SessionSettle => "session.settle",
            Self::SessionUnsettle => "session.unsettle",
            Self::SessionCompact => "session.compact",
            Self::SessionContext => "session.context",
            Self::ContextScrollUp => "context.scroll-up",
            Self::ContextScrollDown => "context.scroll-down",
            Self::ContextPageUp => "context.page-up",
            Self::ContextPageDown => "context.page-down",
            Self::ContextClose => "context.close",
            Self::MetricsShow => "metrics.show",
            Self::IssuesToggle => "issues.toggle",
            Self::NetworkMapToggle => "network_map.toggle",
            Self::NetworkMapBack => "network_map.back",
            Self::NetworkMapForward => "network_map.forward",
            Self::NetworkMapSearch => "network_map.search",
            Self::NetworkMapZoomIn => "network_map.zoom_in",
            Self::NetworkMapZoomOut => "network_map.zoom_out",
            Self::NetworkMapFitAll => "network_map.fit_all",
            Self::NetworkMapResetLayout => "network_map.reset_layout",
            Self::NetworkMapCentre => "network_map.centre",
            Self::NetworkMapFocusSelection => "network_map.focus_selection",
            Self::NetworkMapShowGraph => "network_map.show_graph",
            Self::NetworkMapShowList => "network_map.show_list",
            Self::LandingIssueDetach => "landing.issue.detach",
            Self::LandingPullRequestDetach => "landing.pull_request.detach",
            Self::LinksToggle => "links.toggle",
            Self::WatchesOpen => "watches.open",
            Self::LinkAdd => "links.add",
            // Keep the original command key for bindings made before /watch took run URLs.
            Self::Watch => "pull_request.watch",
            Self::PullRequestUnwatch => "pull_request.unwatch",
            Self::GitActionsToggle => "git.actions.toggle",
            Self::GitCommit => "git.commit",
            Self::GitPush => "git.push",
            Self::GitPullRequest => "git.pull_request",
            Self::GitCommitPush => "git.commit_push",
            Self::GitCommitPushPullRequest => "git.commit_push_pull_request",
            Self::PullRequestCheckout => "pull_request.checkout",
            Self::MetricsRefresh => "metrics.refresh",
            Self::MetricsClose => "metrics.close",
            Self::MetricsMachineNext => "metrics.machine.next",
            Self::MetricsMachineSelect => "metrics.machine.select",
            Self::MetricsRangeSelect(range) => match range {
                MetricsRange::Today => "metrics.range.today",
                MetricsRange::SevenDays => "metrics.range.seven-days",
                MetricsRange::ThirtyDays => "metrics.range.thirty-days",
                MetricsRange::Year => "metrics.range.year",
                MetricsRange::AllTime => "metrics.range.all-time",
            },
            Self::MetricsRangeNext => "metrics.range.next",
            Self::MetricsRangePrevious => "metrics.range.previous",
            Self::MetricsMeasureSelect(measure) => match measure {
                MetricsMeasure::Cost => "metrics.measure.cost",
                MetricsMeasure::Tokens => "metrics.measure.tokens",
                MetricsMeasure::Sessions => "metrics.measure.sessions",
            },
            Self::MetricsMeasureNext => "metrics.measure.next",
            Self::MetricsBreakdownSelect(breakdown) => match breakdown {
                UsageMetricsBreakdown::Model => "metrics.breakdown.model",
                UsageMetricsBreakdown::Provider => "metrics.breakdown.provider",
                UsageMetricsBreakdown::Workspace => "metrics.breakdown.workspace",
            },
            Self::MetricsBreakdownNext => "metrics.breakdown.next",
            Self::MetricsModelViewSelect(view) => match view {
                UsageMetricsModelView::Selected => "metrics.model-view.selected",
                UsageMetricsModelView::Actual => "metrics.model-view.actual",
            },
            Self::MetricsModelViewToggle => "metrics.model-view.toggle",
            Self::MetricsBucketPrevious => "metrics.bucket.previous",
            Self::MetricsBucketNext => "metrics.bucket.next",
            Self::MetricsBucketFirst => "metrics.bucket.first",
            Self::MetricsBucketLast => "metrics.bucket.last",
            Self::MetricsBucketSelect { .. } => "metrics.bucket.select",
            Self::MetricsBucketClear => "metrics.bucket.clear",
            Self::MetricsSeriesToggle { .. } => "metrics.series.toggle",
            Self::MetricsSeriesSolo { .. } => "metrics.series.solo",
            Self::MetricsFocusPrevious => "metrics.focus.previous",
            Self::MetricsFocusNext => "metrics.focus.next",
            Self::MetricsFocusClear => "metrics.focus.clear",
            Self::MetricsSessionOpen { .. } => "metrics.session.open",
            Self::MetricsTabSelect(tab) => match tab {
                MetricsTab::Overview => "metrics.tab.overview",
                MetricsTab::Insights => "metrics.tab.insights",
            },
            Self::MetricsTabNext => "metrics.tab.next",
            Self::MetricsTabPrevious => "metrics.tab.previous",
            Self::MetricsPanelFocus(panel) => match panel {
                InsightsPanel::WhenYouWork => "metrics.panel.focus.when-you-work",
                InsightsPanel::Turns => "metrics.panel.focus.turns",
                InsightsPanel::Tools => "metrics.panel.focus.tools",
                InsightsPanel::Compactions => "metrics.panel.focus.compactions",
                InsightsPanel::Cache => "metrics.panel.focus.cache",
                InsightsPanel::Approvals => "metrics.panel.focus.approvals",
                InsightsPanel::Delegation => "metrics.panel.focus.delegation",
                InsightsPanel::Workspaces => "metrics.panel.focus.workspaces",
            },
            Self::MetricsPanelFocusNext => "metrics.panel.focus.next",
            Self::MetricsPanelFocusPrevious => "metrics.panel.focus.previous",
            Self::MetricsPanelFocusClear => "metrics.panel.focus.clear",
            Self::MetricsPanelItemClear => "metrics.panel.item.clear",
            Self::MetricsPanelItemPrevious => "metrics.panel.item.previous",
            Self::MetricsPanelItemNext => "metrics.panel.item.next",
            Self::MetricsPanelItemUp => "metrics.panel.item.up",
            Self::MetricsPanelItemDown => "metrics.panel.item.down",
            Self::MetricsPanelItemSelect { .. } => "metrics.panel.item.select",
            Self::MetricsPanelItemOpen { .. } => "metrics.panel.item.open",
            Self::MetricsPanelScrollUp { .. } => "metrics.panel.scroll.up",
            Self::MetricsPanelScrollDown { .. } => "metrics.panel.scroll.down",
            Self::MetricsToolsSortToggle => "metrics.tools.sort.toggle",
            Self::MetricsInsightsPageUp => "metrics.insights.page.up",
            Self::MetricsInsightsPageDown => "metrics.insights.page.down",
            Self::MetricsInsightsScrollUp => "metrics.insights.scroll.up",
            Self::MetricsInsightsScrollDown => "metrics.insights.scroll.down",
            Self::SessionIconChoose => "session.icon.choose",
            Self::WorkspaceIconChoose => "workspace.icon.choose",
            Self::RemoteIconChoose => "remote.icon.choose",
            Self::SessionRename => "session.rename",
            Self::SessionMove => "session.move",
            Self::RenameInsert => "rename.insert",
            Self::RenameDeleteBackward => "rename.delete-backward",
            Self::RenameClear => "rename.clear",
            Self::RenameDerive => "rename.derive",
            Self::RenameSave => "rename.save",
            Self::RenameCancel => "rename.cancel",
            Self::IconPickerLeft => "icon-picker.left",
            Self::IconPickerRight => "icon-picker.right",
            Self::IconPickerUp => "icon-picker.up",
            Self::IconPickerDown => "icon-picker.down",
            Self::IconPickerChoose => "icon-picker.choose",
            Self::IconPickerClose => "icon-picker.close",
            Self::IconPickerSearchInsert => "icon-picker.search.insert",
            Self::IconPickerSearchDelete => "icon-picker.search.delete-backward",
            Self::WorkspaceDescriptionEdit => "workspace.description.edit",
            Self::WorkspaceDescriptionInsert => "workspace-description.insert",
            Self::WorkspaceDescriptionDeleteBackward => "workspace-description.delete-backward",
            Self::WorkspaceDescriptionClear => "workspace-description.clear",
            Self::WorkspaceDescriptionSave => "workspace-description.save",
            Self::WorkspaceDescriptionCancel => "workspace-description.cancel",
            Self::WorkspacePickerMenuPrevious => "workspace-picker.menu.previous",
            Self::WorkspacePickerMenuNext => "workspace-picker.menu.next",
            Self::WorkspacePickerMenuSelect => "workspace-picker.menu.select",
            Self::WorkspacePickerMenuClose => "workspace-picker.menu.close",
            Self::RemoteAccessOpen => "remote-access.open",
            Self::PeersOpen => "peers.open",
            Self::ConnectOpen => "connect.open",
            Self::PairOpen => "pair.open",
            Self::ConnectReviewBack => "connect.review.back",
            Self::ConnectConfirm => "connect.confirm",
            Self::ConnectFocusNext => "connect.focus.next",
            Self::ConnectPrevious => "connect.previous",
            Self::ConnectNext => "connect.next",
            Self::LandingMove => "landing.move",
            Self::ConnectRestoreOrder => "connect.address.restore",
            Self::ConnectMoveAddressUp => "connect.address.move-up",
            Self::ConnectMoveAddressDown => "connect.address.move-down",
            Self::ConnectPairAnother => "connect.pair-another",
            Self::ConnectLookAgain => "connect.look-again",
            Self::ConnectInteractivePair => "connect.interactive-pairing.open",
            Self::VerifyInteractiveCode => "pairing.interactive.verify",
            Self::EndInteractivePair => "pairing.interactive.end",
            Self::ConnectPasteSelected => "connect.paste-selected",
            Self::ConnectEditRemote => "connect.edit",
            Self::RemoteEditInsert => "remote.edit.insert",
            Self::RemoteEditDelete => "remote.edit.delete",
            Self::RemoteEditPreviousIcon => "remote.edit.previous-icon",
            Self::RemoteEditNextIcon => "remote.edit.next-icon",
            Self::RemoteEditSave => "remote.edit.save",
            Self::RemoteEditCancel => "remote.edit.cancel",
            Self::ConnectRemoveRemote => "connect.remove",
            Self::ConnectPairBackAct => "connect.pair-back.act",
            Self::ConnectPairBackAddRelay => "connect.pair-back.add-relay",
            Self::ConnectAcceptOffer => "connect.pair-back.accept",
            Self::ConnectToggleOfferSharing => "connect.pair-back.toggle-sharing",
            Self::ConnectCheckOffer => "connect.pair-back.check",
            Self::ConnectDeclineOffer => "connect.pair-back.decline",
            Self::ConnectWithdrawOffer => "connect.pair-back.withdraw",
            Self::ConnectScrollUp => "connect.scroll.up",
            Self::ConnectScrollDown => "connect.scroll.down",
            Self::ConnectPageUp => "connect.scroll.page-up",
            Self::ConnectPageDown => "connect.scroll.page-down",
            Self::ConnectClose => "connect.close",
            Self::ServeOpen => "serve.open",
            Self::InviteComputer => "serve.invite.computer",
            Self::ServeTurnOff => "serve.off",
            Self::ServeRetry => "serve.retry",
            Self::ServeInvitePhone => "serve.invite.phone",
            Self::ServeIssueInvite => "serve.invite.begin",
            Self::ServeInviteGrant => "serve.invite.grant",
            Self::ServeEditPeer => "serve.peer.edit",
            Self::ServeGrantPreviousChoice => "serve.grant.previous-choice",
            Self::ServeGrantNextChoice => "serve.grant.next-choice",
            Self::ServeGrantSave => "serve.grant.save",
            Self::ServeGrantCancel => "serve.grant.cancel",
            Self::ServePrevious => "serve.previous",
            Self::ServeNext => "serve.next",
            Self::ServeNetworkDetails => "serve.network.details",
            Self::ServeToggleAddress => "serve.address.toggle",
            Self::ServeConfirm => "serve.confirm",
            Self::ServeRevealInvite => "serve.invite.reveal",
            Self::ServeCopyInvite => "serve.invite.copy",
            Self::ServeEndInvite => "serve.invite.end",
            Self::ServeRemovePeer => "serve.peer.remove",
            Self::ServeRemoveEveryPeer => "serve.peers.remove",
            Self::ServeShowQrCode => "serve.qr-code.show",
            Self::ServeHideQrCode => "serve.qr-code.hide",
            Self::ServeInteractivePair => "serve.interactive-pairing.open",
            Self::ServeInteractiveReplace => "serve.interactive-pairing.replace",
            Self::ServeRelayLogin => "serve.relay.login",
            Self::ServeRelayServeThrough => "serve.relay.serve-through",
            Self::ServeRelayAdd => "serve.relay.add",
            Self::ServeEditAddress => "serve.direct.edit",
            Self::ServeShareHostname => "serve.direct.share-hostname",
            Self::ServeAddHostname => "serve.direct.add-hostname",
            Self::ServeAddManualIp => "serve.direct.add-manual-ip",
            Self::ServeDirectExtraInsert => "serve.direct.extra.insert",
            Self::ServeDirectExtraBackspace => "serve.direct.extra.delete-backward",
            Self::ServeDirectExtraConfirm => "serve.direct.extra.confirm",
            Self::ServeDirectExtraCancel => "serve.direct.extra.cancel",
            Self::ServeMoveToHardware => "serve.identity.move-to-hardware",
            Self::ServeDismissIdentityNotice => "serve.identity.dismiss-notice",
            Self::ServeCreateIdentity => "serve.identity.create",
            Self::ServeToggleFingerprint => "serve.identity.toggle-fingerprint",
            Self::ServeCopyFingerprint => "serve.identity.copy-fingerprint",
            Self::ServeCopyPeerRedactedHistory => "serve.peer.history.copy",
            Self::ServeTogglePeerDetails => "serve.peer.toggle-details",
            Self::ServeRegenerateInvite => "serve.invite.regenerate",
            Self::ConnectToggleRemoteDetails => "connect.remote.toggle-details",
            Self::ConnectCheckConnectivity => "connect.remote.check-connectivity",
            Self::ConnectCopyFingerprint => "connect.fingerprint.copy",
            Self::ConnectCopyRedactedHistory => "connect.history.copy",
            Self::IdentityStepPrevious => "identity.step.previous",
            Self::IdentityStepNext => "identity.step.next",
            Self::IdentityStepConfirm => "identity.step.confirm",
            Self::IdentityStepTurnOffServing => "identity.step.turn-off-serving",
            Self::IdentityStepRetry => "identity.step.retry",
            Self::IdentityStepCancel => "identity.step.cancel",
            Self::ServeClose => "serve.close",
            Self::IdentityModalSwitch => "identity.switch",
            Self::IdentityModalChoose => "identity.choose",
            Self::IdentityModalCancel => "identity.cancel",
            Self::RelayOpen => "relay.open",
            Self::RelayPrevious => "relay.previous",
            Self::RelayNext => "relay.next",
            Self::RelayAdd => "relay.add",
            Self::RelayAddressInsert => "relay.address.insert",
            Self::RelayAddressDeleteBackward => "relay.address.delete-backward",
            Self::RelayLogin => "relay.login",
            Self::RelayCopyAddress => "relay.login.copy-address",
            Self::RelayOpenBrowser => "relay.login.browser",
            Self::RelayAddLogin => "relay.add-login",
            Self::RelayCopyCode => "relay.login.copy-code",
            Self::RelayRemove => "relay.remove",
            Self::RelayServeThroughToggle => "relay.serve-through.toggle",
            Self::RelayClose => "relay.close",
            Self::OnboardingOpen => "onboarding.open",
            Self::OnboardingProvidersPrevious => "onboarding.providers.previous",
            Self::OnboardingProvidersNext => "onboarding.providers.next",
            Self::OnboardingProvidersToggle => "onboarding.providers.toggle",
            Self::OnboardingProvidersRecheck => "onboarding.providers.recheck",
            Self::OnboardingIconsPrevious => "onboarding.icons.previous",
            Self::OnboardingIconsNext => "onboarding.icons.next",
            Self::OnboardingNext => "onboarding.next",
            Self::OnboardingBack => "onboarding.back",
            Self::OnboardingLeave => "onboarding.leave",
            Self::OnboardingDerivationPrevious => "onboarding.derivation.previous",
            Self::OnboardingDerivationNext => "onboarding.derivation.next",
            Self::OnboardingDerivationPageUp => "onboarding.derivation.page-up",
            Self::OnboardingDerivationPageDown => "onboarding.derivation.page-down",
            Self::OnboardingRootsPrevious => "onboarding.roots.previous",
            Self::OnboardingRootsNext => "onboarding.roots.next",
            Self::OnboardingRootsInsert => "onboarding.roots.insert",
            Self::OnboardingRootsDeleteBackward => "onboarding.roots.delete-backward",
            Self::OnboardingRootsRemove => "onboarding.roots.remove",
            Self::OnboardingRootsBrowse => "onboarding.roots.browse",
            Self::SidebarToggle => "sidebar.toggle",
            Self::SidebarWiden => "sidebar.width.widen",
            Self::SidebarNarrow => "sidebar.width.narrow",
            Self::SidebarWidthSet { .. } => "sidebar.width.set",
            Self::SidebarWidthReset => "sidebar.width.reset",
            Self::SidebarPrevious => "sidebar.previous",
            Self::SidebarNext => "sidebar.next",
            Self::SidebarAttach => "sidebar.attach",
            Self::SidebarLeave => "sidebar.leave",
            Self::SidebarFocus => "sidebar.focus",
            Self::SidebarScopeChoose => "sidebar.scope.choose",
            Self::SidebarMenuPrevious => "sidebar.menu.previous",
            Self::SidebarMenuNext => "sidebar.menu.next",
            Self::SidebarMenuSelect => "sidebar.menu.select",
            Self::SidebarMenuClose => "sidebar.menu.close",
            Self::AsideToggle => "aside.toggle",
            Self::AsideWiden => "aside.width.widen",
            Self::AsideNarrow => "aside.width.narrow",
            Self::AsideWidthSet { .. } => "aside.width.set",
            Self::AsideWidthReset => "aside.width.reset",
            Self::AsideLeave => "aside.leave",
            Self::AsidePrevious => "aside.previous",
            Self::AsideNext => "aside.next",
            Self::AsideOpen => "aside.open",
            Self::RemoteRetry => "remote.retry",
            Self::SettingsOpen => "settings.open",
            Self::SettingsIntegrationsOpen => "settings.integrations.open",
            Self::UpdateOpen => "update.open",
            Self::WslOpen => "wsl.open",
            Self::UpdateCheck => "update.check",
            Self::UpdateClose => "update.close",
            Self::UpdateActionPrevious => "update.action.previous",
            Self::UpdateActionNext => "update.action.next",
            Self::UpdateActionRun => "update.action.run",
            Self::UpdateNotesPageUp => "update.notes.page-up",
            Self::UpdateNotesPageDown => "update.notes.page-down",
            Self::UpdateSnooze => "update.snooze",
            Self::UpdateStage => "update.stage",
            Self::UpdateApplyConfirm => "update.apply.confirm",
            Self::UpdateApply => "update.apply",
            Self::UpdateApplyCancel => "update.apply.cancel",
            Self::UpdateCopyCommand => "update.command.copy",
            Self::UpdateCopyReleaseUrl => "update.release-url.copy",
            Self::SettingsPrevious => "settings.previous",
            Self::SettingsNext => "settings.next",
            Self::SettingsTabPrevious => "settings.tab.previous",
            Self::SettingsTabNext => "settings.tab.next",
            Self::SettingsRowOpen => "settings.row.open",
            Self::SettingsProviderLeave => "settings.provider.leave",
            Self::SettingsProviderToggle => "settings.provider.toggle",
            Self::SettingsProvidersRecheck => "settings.providers.recheck",
            Self::SettingsProvidersCheckUpdates => "settings.providers.updates.check",
            Self::SettingsProviderUpdate => "settings.provider.update",
            Self::SettingsProviderUpdateCancel => "settings.provider.update.cancel",
            Self::SettingsValueCycle => "settings.value.cycle",
            Self::SettingsValuePrevious => "settings.value.previous",
            Self::SettingsValueNext => "settings.value.next",
            Self::SettingsReset => "settings.reset",
            Self::SettingsRowDetailsToggle => "settings.row.details.toggle",
            Self::SettingsRowKeyCopy => "settings.row.key.copy",
            Self::SettingsClose => "settings.close",
            Self::SettingsNumericInsert(digit) => digit.command_id(),
            Self::SettingsNumericDeleteBackward => "settings.numeric.delete-backward",
            Self::SettingsNumericApply => "settings.numeric.apply",
            Self::SettingsNumericCancel => "settings.numeric.cancel",
            Self::SettingsListPrevious => "settings.list.previous",
            Self::SettingsListNext => "settings.list.next",
            Self::SettingsListInsert => "settings.list.insert",
            Self::SettingsListDeleteBackward => "settings.list.delete-backward",
            Self::SettingsListRemove => "settings.list.remove",
            Self::SettingsListBrowse => "settings.list.browse",
            Self::SettingsListSave => "settings.list.save",
            Self::SettingsListCancel => "settings.list.cancel",
            Self::SettingsTextInsert => "settings.text.insert",
            Self::SettingsTextDeleteBackward => "settings.text.delete-backward",
            Self::SettingsTextDeleteForward => "settings.text.delete-forward",
            Self::SettingsTextLeft => "settings.text.left",
            Self::SettingsTextRight => "settings.text.right",
            Self::SettingsTextUp => "settings.text.up",
            Self::SettingsTextDown => "settings.text.down",
            Self::SettingsTextLineStart => "settings.text.line-start",
            Self::SettingsTextLineEnd => "settings.text.line-end",
            Self::SettingsTextSave => "settings.text.save",
            Self::SettingsTextCancel => "settings.text.cancel",
            Self::SettingsProvidersBrowseRegistry => "settings.providers.browse-registry",
            Self::SettingsProvidersAddManual => "settings.providers.add-manual",
            Self::RegistryBrowserPrevious => "registry-browser.previous",
            Self::RegistryBrowserNext => "registry-browser.next",
            Self::RegistryBrowserSearchInsert => "registry-browser.search.insert",
            Self::RegistryBrowserSearchDeleteBackward => "registry-browser.search.delete-backward",
            Self::RegistryBrowserChannelCycle => "registry-browser.channel.cycle",
            Self::RegistryBrowserRefresh => "registry-browser.refresh",
            Self::RegistryBrowserInstall => "registry-browser.install",
            Self::RegistryBrowserClose => "registry-browser.close",
            Self::RegistryBrowserInstallCancel => "registry-browser.install.cancel",
            Self::RegistryBrowserChannelChoose => "registry-browser.channel.choose",
            Self::ManualFormPrevious => "manual-form.previous",
            Self::ManualFormNext => "manual-form.next",
            Self::ManualFormInsert => "manual-form.insert",
            Self::ManualFormDeleteBackward => "manual-form.delete-backward",
            Self::ManualFormRemoveRow => "manual-form.row.remove",
            Self::ManualFormRevealToggle => "manual-form.reveal.toggle",
            Self::ManualFormEnter => "manual-form.enter",
            Self::ManualFormSave => "manual-form.save",
            Self::ManualFormCancel => "manual-form.cancel",
            Self::OnboardingProvidersBrowseRegistry => "onboarding.providers.browse-registry",
            Self::SubagentBrowse => "subagent.browse",
            Self::SubagentOpen => "subagent.open",
            Self::SubagentStop => "subagent.stop",
            Self::SubagentLeave => "subagent.leave",
            Self::TranscriptFoldsToggle => "transcript.folds.toggle",
            Self::TranscriptGroupsToggle => "transcript.groups.toggle",
            Self::TranscriptTurnToggle => "transcript.turn.fold.toggle",
            Self::TranscriptTurnsToggle => "transcript.turns.toggle",
            Self::TranscriptFocus => "transcript.focus",
            Self::WorkspaceList => "workspace.list",
            Self::WorkspaceBrowse => "workspace.browse",
            Self::DirectoryBrowserPrevious => "directory-browser.previous",
            Self::DirectoryBrowserNext => "directory-browser.next",
            Self::DirectoryBrowserRowToggle => "directory-browser.row.toggle",
            Self::DirectoryBrowserRowEnter => "directory-browser.row.enter",
            Self::DirectoryBrowserRowParent => "directory-browser.row.parent",
            Self::DirectoryBrowserPathInsert => "directory-browser.path.insert",
            Self::DirectoryBrowserPathDeleteBackward => "directory-browser.path.delete-backward",
            Self::DirectoryBrowserPathComplete => "directory-browser.path.complete",
            Self::DirectoryBrowserChoose => "directory-browser.choose",
            Self::DirectoryBrowserClose => "directory-browser.close",
            Self::DirectoryBrowserHiddenToggle => "directory-browser.hidden.toggle",
            Self::WorktreeRemove => "worktree.remove",
            Self::WorktreeForceRemove => "worktree.force_remove",
            Self::WorktreeList => "worktree.list",
            Self::WorktreePrevious => "worktree.previous",
            Self::WorktreeNext => "worktree.next",
            Self::WorktreeSelect => "worktree.select",
            Self::WorktreeClose => "worktree.close",
            Self::DiagramExpand => "diagram.expand",
            Self::DiagramSourceToggle => "diagram.source.toggle",
            Self::DiagramCopySource => "diagram.source.copy",
            Self::DiagramCopyImage => "diagram.image.copy",
            Self::DiagramSaveSvg => "diagram.export.svg",
            Self::DiagramSavePng => "diagram.export.png",
            Self::DiagramViewerZoomIn => "diagram.viewer.zoom-in",
            Self::DiagramViewerZoomOut => "diagram.viewer.zoom-out",
            Self::DiagramViewerFit => "diagram.viewer.fit",
            Self::DiagramViewerReset => "diagram.viewer.reset",
            Self::DiagramViewerClose => "diagram.viewer.close",
            Self::VisualOpen => "visual.open",
            Self::VisualActivate => "visual.activate",
            Self::VisualRestart => "visual.restart",
            Self::VisualFocus => "visual.focus",
            Self::VisualFocusRelease => "visual.focus.release",
            Self::VisualCopyDescription => "visual.copy.description",
            Self::VisualViewerClose => "visual.viewer.close",
            Self::VisualSaveHtml => "visual.export.html",
            Self::VisualViewSource => "visual.source.view",
            Self::VisualCopySource => "visual.source.copy",
            Self::VisualCopyImage => "visual.copy.image",
            Self::VisualSavePng => "visual.export.png",
        }
    }
}

/// The group a listed Semantic Command keeps company with: it orders the
/// Command Palette when nothing is typed and names the menu the command sits
/// in on macOS (where [`Self::App`] sits in the Shaman menu).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CommandGroup {
    Session,
    Workspace,
    Agent,
    View,
    App,
}

impl CommandGroup {
    /// Every group, in the order the Command Palette presents them.
    pub const ALL: [Self; 5] = [
        Self::Session,
        Self::Workspace,
        Self::Agent,
        Self::View,
        Self::App,
    ];

    /// The group's heading in the Command Palette.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Session => "Session",
            Self::Workspace => "Workspace",
            Self::Agent => "Agent",
            Self::View => "View",
            Self::App => "App",
        }
    }
}

/// The two titles of a listed Semantic Command whose act undoes itself, with
/// the model saying which holds as things stand.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ToggleTitles {
    /// Shown when acting turns the state on, opens, expands, or settles.
    pub to_enable: &'static str,
    /// Shown when acting turns the state off, hides, collapses, or unsettles.
    pub to_disable: &'static str,
}

/// What a listed Semantic Command declares for the Command Palette and a menu
/// bar: a command a reader can begin from the main window with no subject under
/// the pointer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListedCommand {
    /// The group this command stands in.
    pub group: CommandGroup,
    /// A command may have a slash name in both clients but be listed
    /// only in the terminal, where no window menu offers it.
    terminal_only: bool,
    /// Where the command's act undoes itself, the two titles it alternates
    /// between; the model says which holds right now. `None` where the command
    /// keeps one fixed title.
    pub toggle_titles: Option<ToggleTitles>,
    /// A title the desktop app uses in place of
    /// [`SemanticCommandDescriptor::title`] where the TUI's title is wrong for
    /// a window (for example `"Quit Shaman"` in place of `"Exit Shaman"`).
    pub window_title: Option<&'static str>,
    /// Extra words the Command Palette matches this command by in addition to
    /// its title, slash name, and slash aliases.
    pub search_aliases: &'static [&'static str],
    /// Whether choosing this command opens a picker, dialog, or the settings
    /// view, so its macOS menu item ends in `"…"` while the palette omits it.
    pub opens_picker: bool,
}

impl ListedCommand {
    /// A listed command in `group` with one fixed title and no picker ellipsis.
    pub const fn in_group(group: CommandGroup) -> Self {
        Self {
            group,
            terminal_only: false,
            toggle_titles: None,
            window_title: None,
            search_aliases: &[],
            opens_picker: false,
        }
    }

    const fn terminal(group: CommandGroup) -> Self {
        Self {
            terminal_only: true,
            ..Self::in_group(group)
        }
    }

    /// Declares the two titles of a command whose act undoes itself.
    #[must_use]
    pub const fn toggling(mut self, to_enable: &'static str, to_disable: &'static str) -> Self {
        self.toggle_titles = Some(ToggleTitles {
            to_enable,
            to_disable,
        });
        self
    }

    /// Declares a title the desktop app uses in place of the TUI's title.
    #[must_use]
    pub const fn window_title(mut self, title: &'static str) -> Self {
        self.window_title = Some(title);
        self
    }

    /// Declares extra words the Command Palette matches this command by.
    #[must_use]
    pub const fn search_aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.search_aliases = aliases;
        self
    }

    /// Marks that choosing this command opens a picker, dialog, or the settings
    /// view, so its macOS menu item ends in `"…"`.
    #[must_use]
    pub const fn opens_picker(mut self) -> Self {
        self.opens_picker = true;
        self
    }
}

/// What becomes of an open Issues browser as a command is carried out in a
/// Client whose browser takes the Sessions' place: one acting on the Sessions
/// is never carried out beneath it, where its reader could not see what it
/// did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverIssues {
    /// It stands: the command is the browser's own, the window's, or opens
    /// over it.
    Stands,
    /// It is left for the Sessions first.
    Leaves,
}

#[derive(Clone, Copy, Debug)]
pub struct SemanticCommandDescriptor {
    pub id: SemanticCommandId,
    pub title: &'static str,
    pub description: &'static str,
    pub reach: SemanticReach,
    /// What becomes of the Issues browser as the command is carried out over
    /// it.
    pub over_issues: OverIssues,
    /// The one kind of Client that offers this command, or `None` where every
    /// Client offers it: `Some(ClientKind::Tui)` for a TUI command,
    /// `Some(ClientKind::Desktop)` for a desktop command.
    pub only: Option<ClientKind>,
    /// Present on every listed command: a command a reader can begin from the
    /// main window with no subject under the pointer, with its group and
    /// palette/menu metadata.
    pub listed: Option<ListedCommand>,
    pub slash: Option<SlashCommand>,
    /// The keys that reach the command in a terminal, where it has any.
    pub terminal: Option<TerminalBinding>,
    /// The chord that reaches the command in a window, where it has one. This
    /// is where a command's window chord is declared, beside its terminal
    /// binding, so a palette, a menu, a tooltip and a button all say one key;
    /// a window turns it into its toolkit's type and keeps no table of its
    /// own.
    pub window: Option<WindowChord>,
}

impl SemanticCommandDescriptor {
    /// Whether this command is listed in the Command Palette and menu bar.
    pub const fn is_listed(&self) -> bool {
        self.listed.is_some()
    }

    /// The group this command is listed under, if it is listed.
    pub const fn group(&self) -> Option<CommandGroup> {
        match self.listed {
            Some(listed) => Some(listed.group),
            None => None,
        }
    }

    /// Whether `client` offers this command.
    pub const fn offered_to(&self, client: ClientKind) -> bool {
        match self.only {
            None => true,
            Some(ClientKind::Tui) => matches!(client, ClientKind::Tui),
            Some(ClientKind::Desktop) => matches!(client, ClientKind::Desktop),
        }
    }

    /// The one platform that offers this command, or `None` where every
    /// platform offers it.
    pub const fn only_platform(&self) -> Option<crate::chord::Platform> {
        match self.id {
            SemanticCommandId::WslOpen => Some(crate::chord::Platform::Windows),
            _ => None,
        }
    }

    /// Whether `platform` offers this command.
    pub const fn offered_on(&self, platform: crate::chord::Platform) -> bool {
        match self.only_platform() {
            None => true,
            Some(required) => matches!(
                (required, platform),
                (crate::chord::Platform::MacOs, crate::chord::Platform::MacOs)
                    | (
                        crate::chord::Platform::Windows,
                        crate::chord::Platform::Windows
                    )
                    | (crate::chord::Platform::Linux, crate::chord::Platform::Linux)
            ),
        }
    }

    /// Whether `client` on `platform` offers this command.
    pub const fn offered_to_on(
        &self,
        client: ClientKind,
        platform: crate::chord::Platform,
    ) -> bool {
        self.offered_to(client) && self.offered_on(platform)
    }

    /// The fixed title for `client` (before toggle-state resolution): uses
    /// [`ListedCommand::window_title`] on desktop when declared, and
    /// [`Self::title`] otherwise.
    pub const fn title_for(&self, client: ClientKind) -> &'static str {
        if matches!(client, ClientKind::Desktop)
            && let Some(listed) = self.listed
            && let Some(window_title) = listed.window_title
        {
            return window_title;
        }
        self.title
    }
}

/// How far a semantic command's work has to travel. It is declared beside the
/// command itself, so the one fact that decides whether an Origin which has
/// stopped answering refuses a command lives where the command is defined
/// rather than in a separate list that has to be kept in step with it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SemanticReach {
    /// Moves only what the Client already holds: reading, scrolling, opening
    /// and closing surfaces, choosing a Theme, moving the Landing, leaving.
    /// Nothing has to answer for it.
    Client,
    /// Goes to a Server — a Prompt, an Intervention answered, a Session
    /// settled, unsettled, deleted or begun, a picker or catalog that has to
    /// fetch. An Origin that cannot be reached refuses these and no others.
    Origin,
}

#[derive(Clone, Copy, Debug)]
pub struct SlashCommand {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    /// Whether the command reads what is typed after its name as its own
    /// payload — `/compact <instructions>` — rather than the composer
    /// sending that line on as a literal Prompt.
    takes_text: bool,
}

/// The keys that reach a command in a terminal: a chord pressed after the
/// Leader, or one pressed alone from the composer, and how a reader is told
/// it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalBinding {
    /// Whether the chord follows the Leader, [`LEADER`].
    pub after_leader: bool,
    pub chord: Chord,
    pub label: &'static str,
}

impl TerminalBinding {
    /// `chord`, pressed alone.
    pub const fn direct(chord: Chord, label: &'static str) -> Self {
        Self {
            after_leader: false,
            chord,
            label,
        }
    }

    /// `chord`, pressed after the Leader.
    pub const fn after_leader(chord: Chord, label: &'static str) -> Self {
        Self {
            after_leader: true,
            chord,
            label,
        }
    }
}

/// The chord a terminal begins a Leader sequence with: `Ctrl+X`, after which
/// one more key reaches a command. A window has no Leader.
pub const LEADER: Chord = Chord::ctrl('x');

/// Every command the catalog holds, each once: those a slash command, a key
/// or a palette may reach, and the commands one surface's own keys reach.
pub fn descriptors() -> impl Iterator<Item = &'static SemanticCommandDescriptor> {
    SEMANTIC_COMMANDS
        .iter()
        .chain(NUMERIC_INSERT_COMMANDS.iter())
}

/// The desktop palette and menu bar's catalog, in presentation order.
pub fn listed_commands() -> impl Iterator<Item = &'static SemanticCommandDescriptor> {
    all_listings().filter(|command| command.listed.is_some_and(|listing| !listing.terminal_only))
}

/// All listed commands, including entries listed only in the terminal.
pub(crate) fn all_listings() -> impl Iterator<Item = &'static SemanticCommandDescriptor> {
    LISTED_ORDER.iter().map(|&id| descriptor(id))
}

/// Every listed Semantic Command offered on `platform`, in catalog order.
pub fn listed_commands_on(
    platform: crate::chord::Platform,
) -> impl Iterator<Item = &'static SemanticCommandDescriptor> {
    listed_commands().filter(move |command| command.offered_on(platform))
}

/// The TUI-only commands that carry a Slash Command (`/pair`,
/// `/serve`, `/relay`, `/themes`): left out of the
/// desktop app's composer completions and shown last and dimmed in the Command
/// Palette only when a query matches one.
pub fn tui_slash_commands() -> impl Iterator<Item = &'static SemanticCommandDescriptor> {
    descriptors().filter(|command| command.only == Some(ClientKind::Tui) && command.slash.is_some())
}

/// The TUI-only Slash Commands offered on `platform`.
pub fn tui_slash_commands_on(
    platform: crate::chord::Platform,
) -> impl Iterator<Item = &'static SemanticCommandDescriptor> {
    tui_slash_commands().filter(move |command| command.offered_on(platform))
}

/// The composer-line answer when a reader asks the desktop app for a TUI-only
/// Slash Command (such as `/themes`), or `None` for any
/// other command.
pub fn tui_command_unavailable_message(id: SemanticCommandId) -> Option<String> {
    let command = descriptor(id);
    if command.only != Some(ClientKind::Tui) {
        return None;
    }
    let slash = command.slash?.name;
    Some(format!(
        "/{slash} isn't in the desktop app yet. Run `shaman` in a terminal and use /{slash} there."
    ))
}

/// Each command a window reaches by a chord on `platform`, with that chord,
/// its primary modifier resolved: what a window matches the keys pressed in it
/// against, so the catalog is its one table of chords.
pub fn window_chords(
    platform: crate::chord::Platform,
) -> impl Iterator<Item = (SemanticCommandId, crate::chord::Chord)> {
    descriptors().filter_map(move |descriptor| {
        Some((descriptor.id, descriptor.window.as_ref()?.on(platform)?))
    })
}

/// The catalog's entry for `id`. Looked up by hash, since the desktop app asks for each of its menu bar's commands
/// several times over in every frame.
pub fn descriptor(id: SemanticCommandId) -> &'static SemanticCommandDescriptor {
    static BY_ID: LazyLock<HashMap<SemanticCommandId, &'static SemanticCommandDescriptor>> =
        LazyLock::new(|| descriptors().map(|command| (command.id, command)).collect());
    BY_ID
        .get(&id)
        .copied()
        .unwrap_or_else(|| descriptor_whatever_it_carries(id))
}

/// The catalog's entry for a command whose `id` carries what the reader pointed at, a row or a width, which the catalog
/// lists once with a stand-in for it.
fn descriptor_whatever_it_carries(id: SemanticCommandId) -> &'static SemanticCommandDescriptor {
    SEMANTIC_COMMANDS
        .iter()
        .chain(NUMERIC_INSERT_COMMANDS.iter())
        .find(|command| {
            matches!(
                (command.id, id),
                (
                    SemanticCommandId::SidebarWidthSet { .. },
                    SemanticCommandId::SidebarWidthSet { .. }
                ) | (
                    SemanticCommandId::AsideWidthSet { .. },
                    SemanticCommandId::AsideWidthSet { .. }
                ) | (
                    SemanticCommandId::PointerClick { .. },
                    SemanticCommandId::PointerClick { .. }
                ) | (
                    SemanticCommandId::MetricsBucketSelect { .. },
                    SemanticCommandId::MetricsBucketSelect { .. }
                ) | (
                    SemanticCommandId::MetricsSeriesToggle { .. },
                    SemanticCommandId::MetricsSeriesToggle { .. }
                ) | (
                    SemanticCommandId::MetricsSeriesSolo { .. },
                    SemanticCommandId::MetricsSeriesSolo { .. }
                ) | (
                    SemanticCommandId::MetricsSessionOpen { .. },
                    SemanticCommandId::MetricsSessionOpen { .. }
                ) | (
                    SemanticCommandId::MetricsPanelItemSelect { .. },
                    SemanticCommandId::MetricsPanelItemSelect { .. }
                ) | (
                    SemanticCommandId::MetricsPanelItemOpen { .. },
                    SemanticCommandId::MetricsPanelItemOpen { .. }
                ) | (
                    SemanticCommandId::MetricsPanelScrollUp { .. },
                    SemanticCommandId::MetricsPanelScrollUp { .. }
                ) | (
                    SemanticCommandId::MetricsPanelScrollDown { .. },
                    SemanticCommandId::MetricsPanelScrollDown { .. }
                )
            )
        })
        .expect("every semantic command ID has one descriptor")
}

/// The command a submitted composer draft invokes, where the draft opens with
/// the name — or an alias — of a slash command that takes text, spelled out
/// whole and followed by nothing but whitespace or by its text: `/compact`,
/// `/compact `, `/compact keep the parser notes`, or that over several lines.
/// Such a command owns its whole draft, which is never a Prompt for the Agent,
/// so a dismissed suggestion still sends the command. What follows the name,
/// trimmed, is its text, and a draft with nothing after the name carries none.
/// Every other draft is the composer's ordinary business.
pub fn slash_text_invocation(text: &str) -> Option<(SemanticCommandId, Option<String>)> {
    slash_text_invocation_on(text, crate::chord::Platform::current())
}

/// [`slash_text_invocation`] evaluated against `platform`, ignoring commands
/// gated to another platform.
pub fn slash_text_invocation_on(
    text: &str,
    platform: crate::chord::Platform,
) -> Option<(SemanticCommandId, Option<String>)> {
    let draft = text.strip_prefix('/')?;
    let (name, rest) = draft.split_once(char::is_whitespace).unwrap_or((draft, ""));
    let rest = rest.trim();
    SEMANTIC_COMMANDS.iter().find_map(|command| {
        if !command.offered_on(platform) {
            return None;
        }
        let slash = command.slash.filter(|slash| slash.takes_text)?;
        (slash.name == name || slash.aliases.contains(&name))
            .then(|| (command.id, (!rest.is_empty()).then(|| rest.to_owned())))
    })
}

/// The slash command a submitted composer draft names, matching the catalog's
/// exact slash names and aliases: a command that `takes_text` matches with or
/// without trailing text (the same rule as [`slash_text_invocation`]), and a
/// command that takes no text matches when nothing follows its name but
/// whitespace. Every other draft returns `None`.
pub fn slash_command_invocation(text: &str) -> Option<SemanticCommandId> {
    slash_command_invocation_on(text, crate::chord::Platform::current())
}

/// [`slash_command_invocation`] evaluated against `platform`, ignoring commands
/// gated to another platform.
pub fn slash_command_invocation_on(
    text: &str,
    platform: crate::chord::Platform,
) -> Option<SemanticCommandId> {
    if let Some((id, _)) = slash_text_invocation_on(text, platform) {
        return Some(id);
    }
    let draft = text.strip_prefix('/')?;
    let (name, rest) = draft.split_once(char::is_whitespace).unwrap_or((draft, ""));
    if !rest.trim().is_empty() {
        return None;
    }
    SEMANTIC_COMMANDS.iter().find_map(|command| {
        if !command.offered_on(platform) {
            return None;
        }
        let slash = command.slash.filter(|slash| !slash.takes_text)?;
        (slash.name == name || slash.aliases.contains(&name)).then_some(command.id)
    })
}

/// The name a submitted composer draft spells as a slash command when no
/// command answers to it: a draft opening with `/` and a word of letters,
/// digits, `-` or `_` — `/zzzz`, `/zzzz and some text` — that is neither the
/// name nor an alias of any slash command. Such a draft is refused rather
/// than sent on as a Prompt, so a mistyped command never reaches the Agent.
/// A draft whose first word carries anything else — a path such as
/// `/tmp/build.log is empty`, or `//` — is not a command and is the
/// composer's ordinary business.
pub fn unknown_slash_command(text: &str) -> Option<&str> {
    unknown_slash_command_on(text, crate::chord::Platform::current())
}

/// [`unknown_slash_command`] evaluated against `platform`, treating commands
/// gated to another platform as unknown so they remain completely hidden.
pub fn unknown_slash_command_on(text: &str, platform: crate::chord::Platform) -> Option<&str> {
    let draft = text.strip_prefix('/')?;
    let name = draft
        .split(char::is_whitespace)
        .next()
        .filter(|name| !name.is_empty())?;
    if !name
        .chars()
        .all(|character| character.is_alphanumeric() || matches!(character, '-' | '_'))
    {
        return None;
    }
    let known = SEMANTIC_COMMANDS.iter().any(|command| {
        command.offered_on(platform)
            && command
                .slash
                .is_some_and(|slash| slash.name == name || slash.aliases.contains(&name))
    });
    (!known).then_some(name)
}
