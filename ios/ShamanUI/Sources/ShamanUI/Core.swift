import ShamanCore

/// What the app asks of the device's half of the thin Client's core, opened once however many windows the app shows:
/// the identity and the name, the Pairings, relay logins and connections, what each Remote says, the front, and the
/// one way to a window's half. `LiveCore` is the core itself; in debug builds `FakeCore` stands in with canned values,
/// chosen by a launch argument.
///
/// What a screen shows arrives as a finished model, whole on every change, beginning with what it is now. An act
/// returns once it is done, with nothing but success; what it changed arrives by the model.
public protocol DeviceCore: AnyObject, Sendable {
  /// A window's half of the core, a Client of its own over this one: its Landing begins where one was last
  /// chosen to stand, in any window, or, handed `kept`, what its scene kept of it, where it stood, its listing of all
  /// Workspaces, and it says for itself every notice there is to say. Handed back, that is no choice to remember, and
  /// a Landing whose Remote is no longer held stands at the Remote last chosen that is still held. Each window's root asks for one once, handing back what its scene kept, and holds it while the
  /// window lives.
  func window(kept: String?) -> any WindowCore

  /// What was last half given the Questionnaire `questionnaire` of the Session `session` names, by a sheet of it in
  /// any window, where anything was: what a sheet opening starts from. It lasts as long as the core does.
  func halfAnswered(_ questionnaire: String, of session: String) -> HalfAnswered?

  /// Keeps `answers` as what was last half given that Questionnaire, on each change a sheet makes.
  func keepHalfAnswered(_ answers: HalfAnswered, to questionnaire: String, of session: String)

  /// Forgets what was half given that Questionnaire, as it is answered, declined or waits no more.
  func forgetHalfAnswered(_ questionnaire: String, of session: String)

  /// What "This device" shows, now and on every change.
  func thisDevice() -> AsyncStream<ThisDevice>

  /// Renames this device, or fails with why, in the core's words.
  func renameDevice(_ name: String) async throws(ActError)

  /// Sets how interactive HTML visuals are displayed on this device (`Interactive`, `OnDemand`, or `Static`),
  /// persisted in the thin-client core directory rather than iOS preferences.
  func setVisualDisplay(_ display: VisualDisplay) async throws(ActError)

  /// Says no more that this phone must pair again.
  func dismissPairAgain() async throws(ActError)

  /// The Servers section of the sheet of Servers, Relays and This device, now and on every change.
  func servers() -> AsyncStream<Servers>

  /// This iPhone's passive network map observations across all paired servers, now and on every change.
  /// Opening or watching the map never initiates probes, dials, discovery, permission prompts, or viewing demand.
  func networkMap() -> AsyncStream<NetworkMapSnapshot>

  /// Materializes permitted sensitive technical network details strictly on demand for a server fingerprint or
  /// Bonjour discovery group ID, released by the UI when leaving inspection.
  func networkMapSensitiveDetails(_ targetId: String) -> NetworkMapSensitiveDetails?

  /// Reveals scoped identifying details for one currently disclosed live remote connection strictly over an
  /// existing outgoing connection, released on leaving inspection and rejecting late replies after revocation.
  func networkMapRemoteConnectionDetails(_ targetId: String) async -> NetworkMapRemoteConnectionDetails

  /// Formats a user-initiated redacted diagnostic copy using the strict allowlist (excluding addresses, hostnames,
  /// relay URLs, interface names, machine aliases, fingerprints, traffic rates, credentials, and raw errors).
  func networkMapRedactedDiagnostics(machineId: String, connectionId: String?) -> String

  /// Local network diagnostics for all recent connections on this device.
  func traversalDiagnosticsCopy() -> String

  /// Runs an explicit, bounded, coalesced connectivity check for `remote` without interfering with active work.
  func checkConnectivity(_ remote: String) async throws(ActError)

  /// Sets the Session a row names aside as done for now, once its Server has answered.
  func settle(_ session: String) async throws(ActError)

  /// Brings the Session a settled row names back among the active, once its Server has answered.
  func unsettle(_ session: String) async throws(ActError)

  /// Tries an Unreachable Remote again, as its slim row offers, once it answers; or fails as Unreachable where it
  /// still does not.
  func tryAgain(_ remote: String) async throws(ActError)

  /// Whether any act is under way, now and each time that changes: iOS background time is held only while one is.
  func actsUnderWay() -> AsyncStream<Bool>

  /// Tells the core the app has come to the front, once however many windows it shows, so it checks every Remote,
  /// keeping what answers and redialling the rest at once.
  func cameToFront()

  /// Tells the core the app has left the front, with no window left in the foreground; it does nothing to its
  /// connections.
  func leftFront()

  /// Reports a typed per-scene lifecycle state for `sceneId` (`ForegroundActive`, `ForegroundInactive`, `Background`,
  /// `Disconnected`), distinguishing transient system overlays from genuine last background departure and foreground
  /// return (ADR-0123).
  func reportSceneState(_ sceneId: String, state: AppSceneState)

  /// Called synchronously when iOS expires a background task so drafts and local state are flushed before suspension.
  func backgroundTimeExpired()

  /// Tells the core a typed network path or VPN update from `NWPathMonitor`, even while connectivity stays satisfied.
  func networkPathUpdated(_ update: NetworkPathUpdate)

  /// Tells the core the device woke (including same-address wake), invalidating transient LAN candidates and bumping
  /// the browse generation.
  @discardableResult
  func noteSystemWake() -> LanDiscoveryDirective

  /// Enables or disables Phase 1 LAN discovery activation. Defaults to true after the coordinated cutover (#1177).
  @discardableResult
  func setLanDiscoveryStagedEnabled(_ enabled: Bool) -> LanDiscoveryDirective

  /// Current authoritative foreground Bonjour discovery directive.
  func lanDiscoveryDirective() -> LanDiscoveryDirective

  /// Authoritative foreground Bonjour discovery directives, now and on every change.
  func lanDiscoveryDirectives() -> AsyncStream<LanDiscoveryDirective>

  /// Matches a discovered Bonjour instance and interface against paired Remotes' private discovery secrets in Rust
  /// BEFORE Swift resolves the service.
  func matchLanDiscoveryInstance(
    instanceName: String, interfaceIndex: UInt32, interfaceName: String, browseGeneration: UInt64
  ) -> LanMatchDecision

  /// Validates and ingests a resolved Bonjour service in Rust, keeping all secrets and route confinement in Rust.
  @discardableResult
  func reportLanDiscoveryResolved(_ service: LanResolvedService) -> LanIngestReport

  /// Reports a Bonjour service goodbye/removal, fenced by `browseGeneration`.
  @discardableResult
  func reportLanDiscoveryRemoved(instanceName: String, interfaceIndex: UInt32, browseGeneration: UInt64) -> UInt32

  /// Reports iOS local network permission state (`Unknown`, `Allowed`, `Denied`).
  @discardableResult
  func reportLanDiscoveryPermission(_ permission: LanDiscoveryPermission) -> LanDiscoveryDirective

  /// What the screen where pairing begins says to do.
  func pairingPrompt() -> String

  /// What the scanner's screen and the offer to scan say, of which the app shows whichever the camera calls for.
  func scanWords() -> ScanWords

  /// Whether `text`, as the scanner read it, is an Invite, by its form alone: the scanner stops at the first that is,
  /// a malformed one included, whose confirmation screen says what is wrong with it, and passes over anything else.
  func isInvite(_ text: String) -> Bool

  /// Reads `invite` for the confirmation screen, dialling nothing.
  func readInvite(_ invite: String) -> InviteReading

  /// Logs in at the Relay a login offer hands back, which a Remote of this phone's or the Invite last read offers: how
  /// the login stands, now and on every change, from asking for a code to done or failed. The stream ending before the
  /// Relay confirms the login gives it up, as the app leaving the front does; once it confirms, every Remote is tried
  /// again.
  func logIn(at relay: String) -> AsyncStream<DeviceLogin>

  /// Removes the Relay entry a row of the Relays section hands back, giving up this phone's Login there.
  func removeRelay(_ relay: String) async throws(ActError)

  /// Renames the Remote a row of the Servers section hands back to `name`, or fails with why, in the core's words. Its
  /// Pairing stands as it was, and what was remembered for it goes with the name.
  func renameRemote(_ remote: String, to name: String) async throws(ActError)

  /// Removes the Remote a row of the Servers section hands back, ending its Pairing: it is asked to forget this phone,
  /// and is forgotten here whether or not it answers, with its drafts and what was remembered for it. Each window whose
  /// Landing stood there goes to the Remote last chosen before it that is still held, which a notice says in that window, or to none.
  func removeRemote(_ remote: String) async throws(ActError)

  /// Builds the local expansion review for enabling connection sharing on one or more paired servers (`remotes`).
  /// Purely local: never dials or fetches another machine's reader list.
  func reviewNetworkSharingExpansion(_ remotes: [String]) -> NetworkSharingExpansionReview

  /// Sets this phone's local network sharing choice for `remote`. Persists immediately offline without dialling,
  /// adding viewing demand, or resuming a paused server.
  func setNetworkSharing(_ remote: String, share: Bool) async throws(ActError)

  /// Applies this phone's local network sharing choice in bulk across `remotes`, excluding paused and unsupported
  /// servers from bulk enablement and withdrawing immediately without confirmation.
  func setNetworkSharingBulk(_ remotes: [String], share: Bool) async throws(ActError)
}

extension DeviceCore {
  /// A window's half of the core, handed back nothing its scene kept, as a new window is.
  public func window() -> any WindowCore {
    window(kept: nil)
  }
}

/// What a window of the app asks of its own half of the core, a Client of its own over the device's: the Remote and
/// the Workspace its Landing stands at, its listing's scope, search and shelf, its Landing, its Workspace Picker's search and
/// which notices it has said, beside the drafts, which are the device's and which it reads and writes through here.
/// `LiveWindow` is the core's; `FakeWindow` the fake's.
public protocol WindowCore: AnyObject, Sendable {
  /// The device's half of the core this window is over.
  var device: any DeviceCore { get }

  /// Where this window's Landing stands, now and on every change: nowhere while the phone holds no Remote.
  func landingOrigin() -> AsyncStream<LandingOrigin>

  /// Every Remote's Sessions in one listing, active above the settled, now and on every change.
  func listing() -> AsyncStream<Listing>

  /// Expands or collapses this window's settled shelf.
  func toggleSettled()

  /// Keeps the top-level session of the open tree visible on the shelf.
  func setListingOpenSession(_ session: String?)

  /// Binds this window to its `UIWindowScene` identifier so per-scene foreground state governs whether its visible
  /// session counts as actively viewed (ADR-0123).
  func bindScene(_ sceneId: String)

  /// Reports the actual Session reference currently visible in this window (`nil` when only a listing or new-session
  /// screen is shown), tracking its real origin even for settled readers and remote subagents.
  func setVisibleSession(_ session: String?)

  /// Brings up the next of the settled shelf's rows.
  func showMoreSettled()

  /// Opens the Session a row names for a screen pushed to read it, framed at once by what the listing knows of it, and
  /// read from the Remote it lives on, wherever this window's Landing stands. Closing it cancels nothing on the Server.
  func openSession(_ session: String) -> any OpenedSession

  /// Opens the Session a tree's entry, a Turn's row or a bar's "Review" names for a screen pushed from inside the tree
  /// of the Session `within` names, framed at once by what the listing knows of it. One on another Server than the one
  /// heading that tree shows that tree as its own, and steps back to the Session it was pushed over should this phone's
  /// Pairing with its Server end, which a notice says. Closing it cancels nothing on the Server.
  func openSession(_ session: String, within: String) -> any OpenedSession

  /// What the Landing shows, where it stands, now and on every change: the screen a Session is begun from,
  /// followed for the new-session screen `screen` names, another of which finds the model sheet searched for nothing.
  func landing(for screen: String) -> AsyncStream<Landing>

  /// Moves this window's Landing to the Remote an entry of its `remotes` carries, where it finds a Workspace by itself,
  /// and has the phone remember it for the windows made after. One Unreachable may be chosen; one that no longer works
  /// with the phone is asked again there and then, and refused, naming the side to update, unless it answers.
  func chooseRemote(_ remote: String) async throws(ActError)

  /// Chooses the combination a tile of the Landing's model selector carries, its Model and its Model Options
  /// together, for the Session begun next.
  func chooseModelTile(_ tile: String) throws(ActError)

  /// Chooses the Model a row of the model selector's sheet carries, each of its Model Options at its own value; the
  /// Model chosen already keeps what its options were set to. Refused, saying why, where it cannot be chosen.
  func chooseModel(_ model: String) throws(ActError)

  /// Sets the Model Option `option` of the Model chosen to the choice `choice`, as its row of the sheet carries them.
  func chooseModelOption(_ option: String, choice: String) throws(ActError)

  /// Turns the Model Option `option` of the Model chosen on or off.
  func toggleModelOption(_ option: String, on: Bool) throws(ActError)

  /// Has the Session begun next take whichever Agent its Server gives, as the Landing offers where the Models of the
  /// one last chosen can't be read. The phone goes on remembering that one for the windows made after.
  func leaveModelToServer()

  /// Searches the model selector's sheet by the name of a Model or of its Provider; an empty text searches for
  /// nothing.
  func searchModels(_ text: String)

  /// Begins a Session with the Prompt `text` where the Landing stands, on its Workspace's main Worktree or, where
  /// `newWorktree`, in a new one its Server makes first, under an identity the core chooses, and opens it at once as the
  /// Provisional Session the Landing's screen turns into: its Server's answer, the Session made or why it was refused,
  /// arrives by the frame and the conversation. The beginning goes on whatever becomes of the screen. Refused at once,
  /// in the core's words, where nothing is written or there is nowhere to begin. It runs on the Agent chosen on the
  /// Landing's model selector, which is kept from then on among the combinations its tiles stand.
  func beginSession(_ text: String, newWorktree: Bool) throws(ActError) -> any OpenedSession

  /// What the Workspace Picker shows, opened unsearched, now and on every change: every Remote's Workspaces, the
  /// Landing's ticked.
  func workspaces() -> AsyncStream<WorkspacePicker>

  /// Searches the Workspace Picker by name; an empty text searches for nothing.
  func searchWorkspaces(_ text: String)

  /// Stands the Landing in the Workspace a row of the Workspace Picker carries, so the next Session begins there,
  /// leaving the listing's scope where it was, and has the phone remember it for the windows made after. Refused where
  /// its Server cannot read it, or its Remote may not be chosen, as `chooseRemote` says.
  func chooseWorkspace(_ workspace: String) async throws(ActError)

  /// Narrows the listing to the scope a choice of its title's menu carries, which moves nothing else.
  func narrowListing(_ scope: String)

  /// Narrows the listing to the scope a listing said it stood at, as the scene kept it and hands it back after a cold
  /// start. A scope that is gone, as one naming a Remote no longer held or a Workspace its Remote no longer offers, is
  /// every Workspace.
  func restoreListing(_ scope: String)

  /// Searches the listing by Title; an empty text searches for nothing.
  func searchListing(_ text: String)

  /// What the scene is to keep of where this window's Landing stands now, its Remote and the Workspace it stands in,
  /// as a plain string handed back to `DeviceCore.window(kept:)` after a cold start; none while it stands nowhere.
  func keptLanding() -> String?

  /// The unsent text of the composer of the Session `session` names, asked for when its screen appears, with the
  /// version of it each change is handed back with.
  func draft(for session: String) -> Draft

  /// Hands the core the composer's text for the Session `session` names, on each change, written over `version` of
  /// the draft. Text the core gave back since that version stays ahead of it, and `drafts(for:)` says so.
  func setDraft(_ text: String, version: UInt64, for session: String)

  /// The draft of the composer of the Session `session` names, now and each time the core changes it on its own: a
  /// Prompt whose send failed, or that a stop withdrew, given back ahead of what is written, which the field takes.
  func drafts(for session: String) -> AsyncStream<Draft>

  /// What the core says of its own accord in this window, beside what an act's failure says, now and on every change:
  /// that a Remote is newer than the app, once for each in each window. It stands in the banner an act's failure is
  /// shown in until `noticeSeen` says it was seen, and is never said again in this window.
  func notices() -> AsyncStream<Notice?>

  /// Says the notice `id` names has been seen, so the next waiting is shown.
  func noticeSeen(_ id: UInt64)

  /// Runs authenticated preparation on `invite` without spending the invite or modifying local pairing records,
  /// returning actual proposed read access and both sharing choices for review before commit.
  func preparePairing(invite: String) async -> PreparePairingOutcome

  /// Pairs with the Server `invite` is from, naming it `remoteName` and this phone `deviceName`, replacing any Pairing
  /// with that Server, and stands a Landing that stood nowhere at it where it is the only one held. It keeps dialling for a few seconds while no way
  /// answers, and keeps nothing where it fails. Where no way answered but a Relay way at a Relay this phone needs to
  /// log in at, it says so and offers the login, after which the same Invite pairs.
  func confirmPairing(invite: String, remoteName: String, deviceName: String) async -> PairingOutcome

  /// Pairs with the Server `invite` is from after the user reviewed the phone's network sharing choice
  /// `shareConnectionDetails` on the confirmation screen. Stays private when the server lacks support.
  func confirmPairingReviewed(
    invite: String, remoteName: String, deviceName: String, shareConnectionDetails: Bool
  ) async -> PairingOutcome
}

/// One Session open on a pushed screen, read live until it is closed.
public protocol OpenedSession: AnyObject, Sendable {
  /// The Session, as the core is handed it back: for one being begun, under the identity the core chose.
  var reference: String { get }

  /// Asks again to begin the Session being begun, whose Server refused it, with the same Prompt, once its Server has
  /// answered: the refusal, or the Session made, arrives by the frame and the conversation.
  func tryAgain() async throws(ActError)

  /// What frames the screen, now and whole on every change.
  func frame() -> AsyncStream<SessionFrame>

  /// The conversation, whole at first and then each change to it, every one in the order the core made them.
  func conversation() -> AsyncStream<ConversationChange>

  /// The work of the Turn a card hands back, now and whole on every change, for as long as the stream is read: while
  /// its screen is up. With no Turn named it is the work of the latest Turn that has a card. Where no Turn has one, or
  /// the Session is not read, it is no work, and a line saying so.
  func work(_ turn: String?) -> AsyncStream<TurnWork>

  /// The whole of the Activity a row hands back, now and on every change, for as long as the stream is read: while
  /// its screen is up. A running command's output grows in it.
  func detail(_ activity: String) -> AsyncStream<ActivityDetail>

  /// The tree the Session belongs to, as its sheet shows it, now and whole on every change, for as long as the stream
  /// is read: while the sheet is up.
  func tree() -> AsyncStream<SubagentTree>

  /// Inspect or change this session's server-run watches. The frame delivers the updated list.
  func updateWatches(_ action: WatchAction) async throws(ActError)
  func dismissWatches()

  /// Stops the working Subagent a tree's entry hands back, and whatever it delegated, once its Server has answered.
  func stopSubagent(_ session: String) async throws(ActError)

  /// Ends the Session's reading in the core; it cancels nothing on the Server.
  func close()

  /// Sends `text` as a Prompt, steering the working Turn or beginning one. It stands at once as a bubble marked as
  /// sending; where the send fails the bubble goes and the core gives the text back to the composer's draft. On a
  /// Session being begun whose Server refused it, it replaces the refused Prompt and asks again.
  func send(_ text: String) async throws(ActError)

  /// Queues `text` as a Prompt for after the working Turn, failing as a send does.
  func queue(_ text: String) async throws(ActError)

  /// Delivers the queued Prompt `prompt` names now, steering the working Turn.
  func steerNow(_ prompt: String) async throws(ActError)

  /// Withdraws the queued Prompt `prompt` names.
  func cancelQueued(_ prompt: String) async throws(ActError)

  /// Lowers the Session's Approval Posture to the highest its Remote lets this phone's work run under, as the banner
  /// over its composer offers, once its Server has answered.
  func lowerPosture() async throws(ActError)

  /// Stops the Session's work. A Session Working only for a Prompt not yet delivered has that Prompt withdrawn, and
  /// the core gives its text back to the composer's draft, ahead of what is written there.
  func stop() async throws(ActError)

  /// Answers the Approval `approval` names with `decision`, once its Server has. One whose answer was lost is never
  /// sent again: it waits behind "Review", as one dismissed does, until the Session shows it answered.
  func decide(_ approval: String, _ decision: DecisionKind) async throws(ActError)

  /// Answers the Questionnaire `questionnaire` names with `answers`, one for each of its Questions in their order,
  /// once its Server has. Answers whose delivery was lost are never sent again: the Questionnaire waits behind
  /// "Review", as one dismissed does, until the Session shows it answered.
  func answer(_ questionnaire: String, _ answers: [GivenAnswer]) async throws(ActError)

  /// Declines the Questionnaire `questionnaire` names whole, once its Server has.
  func decline(_ questionnaire: String) async throws(ActError)

  /// Dismisses every one of the Session's own Interventions pending now, as swiping its sheet away does, for as long
  /// as this screen stays open: the bar offers them again, and one asked after presents itself.
  func dismiss()

  /// Presents the Interventions dismissed again, oldest first.
  func review()

  /// The original Markdown of the agent Message `message` names, keeping original Mermaid fences intact; `nil` when
  /// unavailable.
  func messageMarkdown(_ message: String) -> String?

  /// Fetches the summary metadata for published visual `visualID` through this Session's authorized Pairing channel.
  func visualSummary(_ visualID: String) async throws(VisualFetchError) -> VisualSummary

  /// Fetches the rendered still preview bytes for published visual `visualID` through this Session's authorized
  /// Pairing channel. Never reads a remote file path locally.
  func visualStill(_ visualID: String) async throws(VisualFetchError) -> VisualPayload

  /// Fetches the immutable HTML document and captured bound assets for published visual `visualID` through this
  /// Session's authorized Pairing channel within the size cap. Never reads a remote file path locally.
  func visualDocumentBundle(_ visualID: String) async throws(VisualFetchError) -> VisualDocumentBundle

  /// Fetches a self-contained offline standalone HTML export for published visual `visualID` through this Session's
  /// authorized Pairing channel. Never reads a remote file path locally or includes Shaman credentials.
  func visualExport(_ visualID: String) async throws(VisualFetchError) -> VisualPayload
}

extension VisualFetchError {
  /// The words the core wrote for the failure.
  public var message: String {
    switch self {
    case .Unreachable(let message), .Forbidden(let message), .Behind(let message), .NotFound(let message),
      .TooLarge(let message), .Failed(let message):
      message
    }
  }

  /// Whether this failure is transient connectivity loss that should automatically retry once the Server answers again.
  public var isTransient: Bool {
    if case .Unreachable = self { return true }
    return false
  }

  /// Whether offering an explicit "Try again" control makes sense for this failure.
  public var canRetry: Bool {
    switch self {
    case .Unreachable, .Failed: true
    case .Forbidden, .Behind, .NotFound, .TooLarge: false
    }
  }
}

extension ActError {
  /// The words the core wrote for the failure.
  public var message: String {
    switch self {
    case .Unreachable(let message), .Refused(let message), .Forbidden(let message), .Gone(let message),
      .Invalid(let message):
      message
    }
  }
}

extension OpenError {
  /// The words the core wrote for the failure.
  public var message: String {
    switch self {
    case .Failed(let message), .KeyRefused(let message): message
    }
  }
}

extension Draft {
  /// What a composer's field holding `text` over `version` of this draft comes to hold as the core tells it the
  /// draft: each Prompt the core gave back since `version`, ahead of the field's own text, the latest first, as the
  /// core puts it ahead of what it keeps. A field holds its own text while it stands and never takes another's
  /// typing; where it is `retaking`, as it is shown again, it takes the text kept where its own window wrote it last,
  /// as another screen of that window may have meanwhile, and never what another window wrote.
  func taken(into text: String, over version: UInt64, retaking: Bool) -> String {
    if retaking && writtenHere {
      return self.text
    }
    return given.filter { $0.version > version }.reduce(text) { written, given in
      written.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? given.text : "\(given.text)\n\(written)"
    }
  }
}
