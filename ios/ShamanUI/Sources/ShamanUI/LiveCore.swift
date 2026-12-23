import Foundation
import ShamanCore

/// The device's half of the thin Client's core itself, kept in a directory of the app's container: opened once for the
/// app, however many windows it shows.
public final class LiveCore: DeviceCore {
  private let client: ThinClient

  public init(
    directory: URL,
    enclave: any PhoneEnclaveBridge = ApplePhoneEnclaveBridge(),
    store: any PhoneBlobStore = KeychainPhoneBlobStore(),
    legacyKeychainAccount: String? = KeyItem.identity.account
  ) throws(OpenError) {
    do {
      client = try ThinClient.open(
        directory: directory.path(percentEncoded: false),
        enclave: enclave,
        store: store,
        legacyKeychainAccount: legacyKeychainAccount)
    } catch let error as OpenError {
      throw error
    } catch {
      throw .Failed(message: "This phone's records could not be read: \(error)")
    }
  }

  public func window(kept: String?) -> any WindowCore {
    LiveWindow(client.window(kept: kept), of: self)
  }

  public func halfAnswered(_ questionnaire: String, of session: String) -> HalfAnswered? {
    client.halfAnswered(session: session, questionnaire: questionnaire)
  }

  public func keepHalfAnswered(_ answers: HalfAnswered, to questionnaire: String, of session: String) {
    client.keepHalfAnswered(session: session, questionnaire: questionnaire, answers: answers)
  }

  public func forgetHalfAnswered(_ questionnaire: String, of session: String) {
    client.forgetHalfAnswered(session: session, questionnaire: questionnaire)
  }

  public func thisDevice() -> AsyncStream<ThisDevice> {
    listened { send in client.watchDevice(listener: Forwarder(send)) }
  }

  public func renameDevice(_ name: String) async throws(ActError) {
    try await acted { try await client.renameDevice(name: name) }
  }

  public func setVisualDisplay(_ display: VisualDisplay) async throws(ActError) {
    try await acted { try await client.setVisualDisplay(display: display) }
  }

  public func dismissPairAgain() async throws(ActError) {
    try await acted { try await client.dismissPairAgain() }
  }

  public func servers() -> AsyncStream<Servers> {
    listened { send in client.watchServers(listener: Forwarder(send)) }
  }

  public func networkMap() -> AsyncStream<NetworkMapSnapshot> {
    listened { send in client.watchNetworkMap(listener: Forwarder(send)) }
  }

  public func networkMapSensitiveDetails(_ targetId: String) -> NetworkMapSensitiveDetails? {
    client.networkMapSensitiveDetails(targetId: targetId)
  }

  public func networkMapRemoteConnectionDetails(_ targetId: String) async -> NetworkMapRemoteConnectionDetails {
    await client.networkMapRemoteConnectionDetails(targetId: targetId)
  }

  public func networkMapRedactedDiagnostics(machineId: String, connectionId: String?) -> String {
    client.networkMapRedactedDiagnostics(machineId: machineId, connectionId: connectionId)
  }

  public func traversalDiagnosticsCopy() -> String {
    traversalDiagnostics()
  }

  public func checkConnectivity(_ remote: String) async throws(ActError) {
    try await acted { try await client.checkConnectivity(remote: remote) }
  }

  public func settle(_ session: String) async throws(ActError) {
    try await acted { try await client.settle(session: session) }
  }

  public func unsettle(_ session: String) async throws(ActError) {
    try await acted { try await client.unsettle(session: session) }
  }

  public func tryAgain(_ remote: String) async throws(ActError) {
    try await acted { try await client.tryAgain(remote: remote) }
  }

  public func actsUnderWay() -> AsyncStream<Bool> {
    listened { send in client.watchActs(listener: Forwarder(send)) }
  }

  public func cameToFront() {
    client.cameToFront()
  }

  public func leftFront() {
    client.leftFront()
  }

  public func reportSceneState(_ sceneId: String, state: AppSceneState) {
    client.reportSceneState(sceneId: sceneId, state: state)
  }

  public func backgroundTimeExpired() {
    client.backgroundTimeExpired()
  }

  public func networkPathUpdated(_ update: NetworkPathUpdate) {
    client.networkPathUpdated(update: update)
  }

  @discardableResult
  public func noteSystemWake() -> LanDiscoveryDirective {
    client.noteSystemWake()
  }

  @discardableResult
  public func setLanDiscoveryStagedEnabled(_ enabled: Bool) -> LanDiscoveryDirective {
    client.setLanDiscoveryStagedEnabled(enabled: enabled)
  }

  public func lanDiscoveryDirective() -> LanDiscoveryDirective {
    client.lanDiscoveryDirective()
  }

  public func lanDiscoveryDirectives() -> AsyncStream<LanDiscoveryDirective> {
    listened { send in client.watchLanDiscovery(listener: Forwarder(send)) }
  }

  public func matchLanDiscoveryInstance(
    instanceName: String, interfaceIndex: UInt32, interfaceName: String, browseGeneration: UInt64
  ) -> LanMatchDecision {
    client.matchLanDiscoveryInstance(
      instanceName: instanceName, interfaceIndex: interfaceIndex, interfaceName: interfaceName,
      browseGeneration: browseGeneration)
  }

  @discardableResult
  public func reportLanDiscoveryResolved(_ service: LanResolvedService) -> LanIngestReport {
    client.reportLanDiscoveryResolved(service: service)
  }

  @discardableResult
  public func reportLanDiscoveryRemoved(
    instanceName: String, interfaceIndex: UInt32, browseGeneration: UInt64
  ) -> UInt32 {
    client.reportLanDiscoveryRemoved(
      instanceName: instanceName, interfaceIndex: interfaceIndex, browseGeneration: browseGeneration)
  }

  @discardableResult
  public func reportLanDiscoveryPermission(_ permission: LanDiscoveryPermission) -> LanDiscoveryDirective {
    client.reportLanDiscoveryPermission(permission: permission)
  }

  public func pairingPrompt() -> String {
    client.pairingPrompt()
  }

  public func scanWords() -> ScanWords {
    client.scanWords()
  }

  public func isInvite(_ text: String) -> Bool {
    client.isInvite(text: text)
  }

  public func readInvite(_ invite: String) -> InviteReading {
    client.readInvite(invite: invite)
  }

  public func logIn(at relay: String) -> AsyncStream<DeviceLogin> {
    listened { send in client.logInAtRelay(relay: relay, listener: Forwarder(send)) }
  }

  public func removeRelay(_ relay: String) async throws(ActError) {
    try await acted { try await client.removeRelay(relay: relay) }
  }

  public func renameRemote(_ remote: String, to name: String) async throws(ActError) {
    try await acted { try await client.renameRemote(remote: remote, name: name) }
  }

  public func removeRemote(_ remote: String) async throws(ActError) {
    try await acted { try await client.removeRemote(remote: remote) }
  }

  public func reviewNetworkSharingExpansion(_ remotes: [String]) -> NetworkSharingExpansionReview {
    client.reviewNetworkSharingExpansion(remotes: remotes)
  }

  public func setNetworkSharing(_ remote: String, share: Bool) async throws(ActError) {
    try await acted { try await client.setNetworkSharing(remote: remote, share: share) }
  }

  public func setNetworkSharingBulk(_ remotes: [String], share: Bool) async throws(ActError) {
    try await acted { try await client.setNetworkSharingBulk(remotes: remotes, share: share) }
  }
}

/// A window's half of the core itself, a Client of its own over the device's.
final class LiveWindow: WindowCore {
  private let window: ThinClientWindow
  let device: any DeviceCore

  init(_ window: ThinClientWindow, of device: LiveCore) {
    self.window = window
    self.device = device
  }

  public func landingOrigin() -> AsyncStream<LandingOrigin> {
    listened { send in window.watchLandingOrigin(listener: Forwarder(send)) }
  }

  public func listing() -> AsyncStream<Listing> {
    listened { send in window.watchListing(listener: Forwarder(send)) }
  }

  public func toggleSettled() {
    window.toggleSettled()
  }

  public func setListingOpenSession(_ session: String?) {
    window.setListingOpenSession(session: session)
  }

  public func bindScene(_ sceneId: String) {
    window.bindScene(sceneId: sceneId)
  }

  public func setVisibleSession(_ session: String?) {
    window.setVisibleSession(session: session)
  }

  public func showMoreSettled() {
    window.showMoreSettled()
  }

  public func openSession(_ session: String) -> any OpenedSession {
    LiveOpenedSession(window.openSession(session: session))
  }

  public func openSession(_ session: String, within: String) -> any OpenedSession {
    LiveOpenedSession(window.openSessionWithin(session: session, within: within))
  }

  public func landing(for screen: String) -> AsyncStream<Landing> {
    listened { send in window.watchLanding(screen: screen, listener: Forwarder(send)) }
  }

  public func chooseRemote(_ remote: String) async throws(ActError) {
    try await acted { try await window.chooseRemote(remote: remote) }
  }

  public func chooseModelTile(_ tile: String) throws(ActError) {
    try choosing { try window.chooseModelTile(tile: tile) }
  }

  public func chooseModel(_ model: String) throws(ActError) {
    try choosing { try window.chooseModel(model: model) }
  }

  public func chooseModelOption(_ option: String, choice: String) throws(ActError) {
    try choosing { try window.chooseModelOption(option: option, choice: choice) }
  }

  public func leaveModelToServer() {
    window.leaveModelToServer()
  }

  public func toggleModelOption(_ option: String, on: Bool) throws(ActError) {
    try choosing { try window.toggleModelOption(option: option, on: on) }
  }

  public func searchModels(_ text: String) {
    window.searchModels(text: text)
  }

  /// Runs `act`, an act of the model selector's the core answers at once, its failure as the core's own.
  private func choosing(_ act: () throws -> Void) throws(ActError) {
    do {
      try act()
    } catch let error as ActError {
      throw error
    } catch {
      throw .Refused(message: "This phone could not do that: \(error)")
    }
  }

  public func beginSession(_ text: String, newWorktree: Bool) throws(ActError) -> any OpenedSession {
    do {
      return LiveOpenedSession(try window.beginSession(text: text, newWorktree: newWorktree))
    } catch let error as ActError {
      throw error
    } catch {
      throw .Refused(message: "This phone could not do that: \(error)")
    }
  }

  public func workspaces() -> AsyncStream<WorkspacePicker> {
    listened { send in window.watchWorkspaces(listener: Forwarder(send)) }
  }

  public func searchWorkspaces(_ text: String) {
    window.searchWorkspaces(text: text)
  }

  public func chooseWorkspace(_ workspace: String) async throws(ActError) {
    try await acted { try await window.chooseWorkspace(workspace: workspace) }
  }

  public func narrowListing(_ scope: String) {
    window.narrowListing(scope: scope)
  }

  public func restoreListing(_ scope: String) {
    window.restoreListing(scope: scope)
  }

  public func searchListing(_ text: String) {
    window.searchListing(text: text)
  }

  public func keptLanding() -> String? {
    window.keptLanding()
  }

  public func draft(for session: String) -> Draft {
    window.draft(session: session)
  }

  public func setDraft(_ text: String, version: UInt64, for session: String) {
    window.setDraft(session: session, text: text, version: version)
  }

  public func drafts(for session: String) -> AsyncStream<Draft> {
    listened { send in window.watchDraft(session: session, listener: Forwarder(send)) }
  }

  public func notices() -> AsyncStream<Notice?> {
    listened { send in window.watchNotices(listener: Forwarder(send)) }
  }

  public func noticeSeen(_ id: UInt64) {
    window.noticeSeen(id: id)
  }

  public func preparePairing(invite: String) async -> PreparePairingOutcome {
    await window.preparePairing(invite: invite)
  }

  public func confirmPairing(invite: String, remoteName: String, deviceName: String) async -> PairingOutcome {
    await window.confirmPairing(invite: invite, remoteName: remoteName, deviceName: deviceName)
  }

  public func confirmPairingReviewed(
    invite: String, remoteName: String, deviceName: String, shareConnectionDetails: Bool
  ) async -> PairingOutcome {
    await window.confirmPairingReviewed(
      invite: invite, remoteName: remoteName, deviceName: deviceName,
      shareConnectionDetails: shareConnectionDetails)
  }
}

/// A Session the core holds open.
final class LiveOpenedSession: OpenedSession {
  private let session: OpenSession

  init(_ session: OpenSession) {
    self.session = session
  }

  var reference: String { session.reference() }

  func tryAgain() async throws(ActError) {
    try await acted { try await session.tryAgain() }
  }

  func frame() -> AsyncStream<SessionFrame> {
    listened { send in session.watchFrame(listener: Forwarder(send)) }
  }

  func conversation() -> AsyncStream<ConversationChange> {
    listened(everyChange: true) { send in session.watchConversation(listener: Forwarder(send)) }
  }

  func work(_ turn: String?) -> AsyncStream<TurnWork> {
    listened { send in session.watchWork(turn: turn, listener: Forwarder(send)) }
  }

  func detail(_ activity: String) -> AsyncStream<ActivityDetail> {
    listened { send in session.watchDetail(activity: activity, listener: Forwarder(send)) }
  }

  func tree() -> AsyncStream<SubagentTree> {
    listened { send in session.watchTree(listener: Forwarder(send)) }
  }

  func updateWatches(_ action: WatchAction) async throws(ActError) {
    try await acted { try await session.updateWatches(action: action) }
  }

  func dismissWatches() { session.dismissWatches() }

  func stopSubagent(_ session: String) async throws(ActError) {
    try await acted { try await self.session.stopSubagent(subagent: session) }
  }

  func close() {
    session.close()
  }

  func messageMarkdown(_ message: String) -> String? {
    session.messageMarkdown(message: message)
  }

  func visualSummary(_ visualID: String) async throws(VisualFetchError) -> VisualSummary {
    try await visual { try await session.visualSummary(visualId: visualID) }
  }

  func visualStill(_ visualID: String) async throws(VisualFetchError) -> VisualPayload {
    try await visual { try await session.visualStill(visualId: visualID) }
  }

  func visualDocumentBundle(_ visualID: String) async throws(VisualFetchError) -> VisualDocumentBundle {
    try await visual { try await session.visualDocumentBundle(visualId: visualID) }
  }

  func visualExport(_ visualID: String) async throws(VisualFetchError) -> VisualPayload {
    try await visual { try await session.visualExport(visualId: visualID) }
  }

  private func visual<T>(_ fetch: () async throws -> T) async throws(VisualFetchError) -> T {
    do {
      return try await fetch()
    } catch let error as VisualFetchError {
      throw error
    } catch {
      throw .Failed(message: "This phone could not load the visual preview: \(error)")
    }
  }

  func send(_ text: String) async throws(ActError) {
    try await acted { try await session.send(text: text) }
  }

  func queue(_ text: String) async throws(ActError) {
    try await acted { try await session.queue(text: text) }
  }

  func steerNow(_ prompt: String) async throws(ActError) {
    try await acted { try await session.steerNow(prompt: prompt) }
  }

  func cancelQueued(_ prompt: String) async throws(ActError) {
    try await acted { try await session.cancelQueued(prompt: prompt) }
  }

  func lowerPosture() async throws(ActError) {
    try await acted { try await session.lowerPosture() }
  }

  func stop() async throws(ActError) {
    try await acted { try await session.stop() }
  }

  func decide(_ approval: String, _ decision: DecisionKind) async throws(ActError) {
    try await acted { try await session.decide(approval: approval, decision: decision) }
  }

  func answer(_ questionnaire: String, _ answers: [GivenAnswer]) async throws(ActError) {
    try await acted { try await session.answer(questionnaire: questionnaire, answers: answers) }
  }

  func decline(_ questionnaire: String) async throws(ActError) {
    try await acted { try await session.decline(questionnaire: questionnaire) }
  }

  func dismiss() {
    session.dismiss()
  }

  func review() {
    session.review()
  }
}

/// Runs `act`, which fails as an `ActError` alone, so that is what it is said to throw.
private func acted(_ act: () async throws -> Void) async throws(ActError) {
  do {
    try await act()
  } catch let error as ActError {
    throw error
  } catch {
    throw .Refused(message: "This phone could not do that: \(error)")
  }
}

/// The live core over this phone's post-quantum Secure Enclave identity, or why there is none.
public enum Opening {
  case core(LiveCore)
  /// The records could not be read or kept, or the identity cannot be used right now without risking data loss.
  case failed(String)
  /// The saved identity cannot prove this phone: the Keychain item is missing or damaged, or the chip permanently
  /// refused it. Starting again under a new key is the user's to choose.
  case keyRefused(String)

  /// Opens the core kept in `directory` using `enclave` and `store`.
  public static func open(
    in directory: URL,
    enclave: any PhoneEnclaveBridge = ApplePhoneEnclaveBridge(),
    store: any PhoneBlobStore = KeychainPhoneBlobStore(),
    legacyKeychainAccount: String? = KeyItem.identity.account
  ) -> Opening {
    do {
      return .core(
        try LiveCore(
          directory: directory, enclave: enclave, store: store, legacyKeychainAccount: legacyKeychainAccount))
    } catch .KeyRefused(let message) {
      return .keyRefused(message)
    } catch {
      return .failed(error.message)
    }
  }

  /// Runs guarded explicit recovery (`prepareReplacement` + `commitReplacementWithSummary`) before reopening the core,
  /// preserving existing relationships and device name if replacement creation fails.
  public static func recoverAndOpen(
    in directory: URL,
    enclave: any PhoneEnclaveBridge = ApplePhoneEnclaveBridge(),
    store: any PhoneBlobStore = KeychainPhoneBlobStore(),
    legacyKeychainAccount: String? = KeyItem.identity.account
  ) -> Opening {
    let custody = PhoneIdentityCustody(
      directory: directory.path(percentEncoded: false), bridge: enclave, store: store)
    do {
      let prepared = try custody.prepareReplacement()
      _ = try custody.commitReplacementWithSummary(prepared: prepared)
    } catch let error as PhoneCustodyError {
      return .failed(custodyMessage(error))
    } catch {
      return .failed("This phone's new identity key could not be created: \(error.localizedDescription)")
    }
    return open(
      in: directory, enclave: enclave, store: store, legacyKeychainAccount: legacyKeychainAccount)
  }

  private static func custodyMessage(_ error: PhoneCustodyError) -> String {
    switch error {
    case .PermanentLoss(let message), .Blocked(let message), .UnsupportedHardware(let message),
      .UnsupportedIdentity(let message), .Persistence(let message):
      message
    }
  }
}
