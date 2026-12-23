#if DEBUG
  import Foundation
  import ShamanCore
  import Synchronization

  /// A window's half of the fake, a Client of its own over a `FakeCore`, as `LiveWindow` is over the core: its own
  /// Landing, where that stands, listing, Workspace Picker's search and notices, over the fake's one phone.
  public final class FakeWindow: WindowCore {
    /// The fake phone this window is over.
    let fake: FakeCore
    /// Which window it is, of all the fake has made.
    private let id: Int
    public var device: any DeviceCore { fake }

    /// Where its Landing stands: begun where one was last chosen in any window, and moved by a choice in this one.
    private let place: Mutex<FakePlace>
    /// What its listing is narrowed to and searched for, and how many of the shelf's rows are on show, while it lives.
    private let scope = Mutex(FakeScope.allWorkspaces)
    private let query = Mutex("")
    private let shelf = Mutex(FakeShelf())
    /// The UIWindowScene identifier bound to this window, and its actual visible Session reference.
    let boundScene = Mutex<String?>(nil)
    let visibleSession = Mutex<String?>(nil)
    /// What its Landing says of a beginning left while it may have begun.
    private let landingNote = Mutex<String?>(nil)
    /// What its Workspace Picker is searched for, until it is opened again.
    private let workspaceQuery = Mutex("")
    /// The new-session screen its Landing was last followed for, what its model sheet is searched for by that screen,
    /// and the Agent last chosen on the Landing.
    private let landingScreen = Mutex("")
    private let chosenModel: Mutex<FakeModels.Combination?>
    private let modelQuery = Mutex("")
    /// What the core says of its own accord in this window, until it is seen.
    private let notice: Mutex<Notice?>

    private let landingOriginListeners = Listeners<LandingOrigin>()
    private let listingListeners = Listeners<Listing>()
    private let landingListeners = Listeners<Landing>()
    private let workspacesListeners = Listeners<WorkspacePicker>()
    private let noticeListeners = Listeners<Notice?>()

    /// Every Session this window has opened, the latest last, for a test to see each closed as its screen goes.
    let opened = Mutex<[FakeOpenedSession]>([])
    /// The Sessions opened from inside a tree headed on another Server, which step back as their own Server's Pairing
    /// ends.
    private let steppingBack = Mutex<[FakeOpenedSession]>([])

    /// A window of the fake beginning as `scenario` says, over a fake phone of its own, as a test or a preview asks
    /// for one, the phone's relay confirming a login after `loginConfirmsAfter` and its drafts kept in the file
    /// `keepingDraftsIn` names, where either is given.
    public convenience init(
      _ scenario: FakeCore.Scenario, loginConfirmsAfter: Duration? = nil, keepingDraftsIn drafts: URL? = nil
    ) {
      self.init(over: FakeCore(scenario, loginConfirmsAfter: loginConfirmsAfter, keepingDraftsIn: drafts))
    }

    /// A window over `fake`, its Landing standing where one was last chosen, listing every Workspace, saying what
    /// the phone has to say.
    init(over fake: FakeCore) {
      self.fake = fake
      id = fake.nextWindow()
      place = Mutex(fake.home())
      chosenModel = Mutex(fake.chosenModel())
      notice = Mutex(fake.newer)
      fake.hold(self)
      leaveOneTooOld()
    }

    // MARK: Where the Landing stands

    public func landingOrigin() -> AsyncStream<LandingOrigin> {
      landingOriginListeners.stream(now: currentLandingOrigin())
    }

    /// The Remote this window's Landing stands at, where it stands at any.
    func currentRemote() -> String? {
      place.withLock { $0.remote }
    }

    /// Stands this window's Landing at the Remote `remote`, in its Workspace `workspace`, or where none is given,
    /// finding one as `finding` says.
    private func stand(at remote: String, in workspace: String? = nil, finding: FakeFinding? = nil) {
      place.withLock { $0 = FakePlace(remote: remote, workspace: workspace, finding: finding) }
      moved()
    }

    /// Stands this window's Landing where a new window's does, where it stands nowhere.
    func standAtTheOnlyRemote() {
      let home = fake.home()
      place.withLock { place in
        if place.remote == nil {
          place = home
        }
      }
    }

    /// Follows the Remote `remote`, which the fake now holds under `name`, where this window's Landing stands on it.
    func rename(_ remote: String, to name: String) {
      place.withLock { place in
        if place.remote == remote {
          place.remote = name
        }
      }
    }

    /// Finds the Workspace this window's Landing is to stand in, where it is finding one and its Remote answers.
    func find() {
      let found = place.withLock { place in
        guard let remote = place.remote, let finding = place.finding,
          case .found(let workspace) = fake.find(on: remote, finding)
        else { return false }
        place.workspace = workspace
        place.finding = nil
        place.left = workspace == nil ? finding.leaving : nil
        return true
      }
      if found {
        moved()
      }
    }

    private func currentLandingOrigin() -> LandingOrigin {
      guard !fake.heldNames().isEmpty else { return .nowhere }
      let place = place.withLock { $0 }
      guard let name = place.remote else {
        return .unchosen(
          beginsIn: BeginsIn(
            lead: "New sessions begin", place: "where you choose", said: "New sessions begin where you choose",
            canBegin: fake.canBegin()))
      }
      let shown = fake.shown(name)
      let access = fake.access(of: name)
      let withheld = access.withheld(shown) != nil
      let lead = withheld ? "No new sessions on" : "New sessions begin in"
      let after = withheld ? access.tag : place.workspace
      let said = after.map { "\(shown) · \($0)" } ?? shown
      return .remote(
        name: shown,
        beginsIn: BeginsIn(lead: lead, place: said, said: "\(lead) \(said)", canBegin: fake.canBegin()))
    }

    /// Where this window's Landing stands now.
    func landingOriginNow() -> LandingOrigin {
      currentLandingOrigin()
    }

    /// Tells whoever follows where this window's Landing stands, the Landing or the Workspace Picker where it stands
    /// now.
    func moved() {
      landingOriginListeners.tell(currentLandingOrigin())
      landingListeners.tell(currentLanding())
      workspacesListeners.tell(currentWorkspaces())
    }

    /// Stands this window's Landing where a new window's does, where it stood at the Remote `name`, held no more:
    /// whether it did.
    func leave(_ name: String) -> Bool {
      let home = fake.home()
      return place.withLock { place in
        guard place.remote == name else { return false }
        place = home
        return true
      }
    }

    /// Moves this window's Landing off a Remote that one side is too old to work with, to the one chosen before it that
    /// the phone can speak with, else another that it can, saying why in this window; it stays where there is none.
    /// It is no choice, so a window made after an update stands there again.
    func leaveOneTooOld() {
      guard let remote = currentRemote(), let why = fake.apart(remote), let next = fake.next(after: remote) else {
        return
      }
      let home = fake.home(at: next)
      place.withLock { place in
        let asking = place.asking
        place = home
        place.asking = asking
      }
      moved()
      if case .remote(_, let beginsIn) = currentLandingOrigin() {
        say("\(why). \(beginsIn.said)")
      }
    }

    // MARK: The listing

    public func listing() -> AsyncStream<Listing> {
      listingListeners.stream(now: currentListing())
    }

    public func toggleSettled() {
      shelf.withLock { $0.expanded.toggle() }
      tellListing()
    }

    public func setListingOpenSession(_ session: String?) {
      shelf.withLock { $0.open = session }
      tellListing()
    }

    public func bindScene(_ sceneId: String) {
      boundScene.withLock { $0 = sceneId }
    }

    public func setVisibleSession(_ session: String?) {
      visibleSession.withLock { $0 = session }
    }

    public func showMoreSettled() {
      shelf.withLock { $0.depth += FakeSession.shelfBatch }
      tellListing()
    }

    public func narrowListing(_ reference: String) {
      let chosen = FakeScope(reference).within(fake.heldNames(), sessions: fake.listed())
      if scope.withLock({ $0 != chosen }) {
        shelf.withLock { $0.depth = FakeSession.shelfOpening }
      }
      scope.withLock { $0 = chosen }
      tellListing()
    }

    public func restoreListing(_ reference: String) {
      scope.withLock { $0 = FakeScope(reference).restored(fake.heldNames(), sessions: fake.listed()) }
      tellListing()
    }

    public func searchListing(_ text: String) {
      query.withLock { $0 = text }
      tellListing()
    }

    /// Where the Landing stands, as `<remote>-key`, followed by `/<workspace>` where it stands in one, as the core keeps
    /// the Remote by its key.
    public func keptLanding() -> String? {
      let place = place.withLock { $0 }
      return place.remote.map { ["\($0)-key", place.workspace].compactMap(\.self).joined(separator: "/") }
    }

    /// Stands this window's Landing back where `kept`, what its scene kept, says it stood, as it is made, which the
    /// phone remembers as no choice; where that Remote is gone, it stays where a new window's stands.
    func restore(_ kept: String) {
      let parts = kept.split(separator: "/", maxSplits: 1).map(String.init)
      guard let key = parts.first, let remote = fake.heldNames().first(where: { "\($0)-key" == key }) else { return }
      if parts.count > 1 {
        stand(at: remote, in: parts[1])
      } else {
        place.withLock { $0 = fake.home(at: remote) }
        moved()
      }
      leaveOneTooOld()
    }

    /// Tells this window's listing's listeners what it shows now.
    func tellListing() {
      listingListeners.tell(currentListing())
    }

    /// The listing as this window narrows it.
    private func currentListing() -> Listing {
      fake.listing(shelf: shelf.withLock { $0 }, scope: scope.withLock { $0 }, query: query.withLock { $0 })
    }

    // MARK: The Landing

    public func landing(for screen: String) -> AsyncStream<Landing> {
      let another = landingScreen.withLock { followed in
        defer { followed = screen }
        return followed != screen
      }
      if another {
        modelQuery.withLock { $0 = "" }
      }
      return landingListeners.stream(now: currentLanding())
    }

    /// What this window chooses its Agent among, where its Landing stands a selector, as none does where the Remote
    /// lets the phone begin no Session.
    private func currentModels() -> FakeModels.Choosing? {
      guard let remote = currentRemote(), var models = fake.models(on: remote) else { return nil }
      models.chosen = chosenModel.withLock { $0 }
      models.query = modelQuery.withLock { $0 }
      return models
    }

    /// Holds what `choose` makes of what this window chooses among as what is chosen, here and in the windows made
    /// after, and tells the Landing.
    private func choose(_ choose: (FakeModels.Choosing) throws(ActError) -> FakeModels.Combination) throws(ActError) {
      guard let models = currentModels() else {
        throw .Gone(message: "No model can be chosen here now")
      }
      let chosen = try choose(models)
      chosenModel.withLock { $0 = chosen }
      fake.choose(chosen)
      tellLanding()
    }

    public func chooseModelTile(_ tile: String) throws(ActError) {
      try choose { models throws(ActError) in try models.tile(tile) }
    }

    public func chooseModel(_ model: String) throws(ActError) {
      try choose { models throws(ActError) in try models.model(model) }
    }

    public func chooseModelOption(_ option: String, choice: String) throws(ActError) {
      try choose { models throws(ActError) in try models.setting(option, to: choice) }
    }

    public func toggleModelOption(_ option: String, on: Bool) throws(ActError) {
      try choose { models throws(ActError) in try models.setting(option, to: on ? "on" : "off") }
    }

    public func leaveModelToServer() {
      chosenModel.withLock { $0 = nil }
      tellLanding()
    }

    public func searchModels(_ text: String) {
      modelQuery.withLock { $0 = text }
      tellLanding()
    }

    /// Tells this window's Landing's listeners what it shows now.
    func tellLanding() {
      landingListeners.tell(currentLanding())
    }

    public func beginSession(_ text: String, newWorktree: Bool) throws(ActError) -> any OpenedSession {
      let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
      guard !text.isEmpty else { throw .Invalid(message: "Write something to send") }
      let landing = currentLanding()
      guard let remote = currentRemote(), let workspace = landing.workspace else {
        throw .Invalid(message: landing.finding ?? landing.asks ?? "Pair with a server to begin a session there")
      }
      if let withheld = landing.withheld {
        throw .Forbidden(message: withheld)
      }
      if let workingCopy = landing.workingCopy {
        throw .Invalid(message: workingCopy)
      }
      if let waits = landing.waits {
        throw .Invalid(message: waits.words)
      }
      if newWorktree && landing.worktree == nil {
        throw .Invalid(message: "No new worktree can be made in this workspace")
      }
      let session = "\(remote)-key/begun-\(fake.nextBegun())"
      let place = ((fake.heldNames().count > 1 ? [remote] : []) + [workspace.name]).joined(separator: " · ")
      // A Session begun anew says nothing more of one left before.
      landingNote.withLock { $0 = nil }
      // What this Session runs on is kept among the tiles once the fake's Server has made it, and not for one refused
      // or never answered.
      let used = currentModels()?.standing
      tellLanding()
      let opened = FakeOpenedSession(
        beginning: session, text: text, place: place, newWorktree: newWorktree, acts: fake.acts
      ) { [weak self] told in
        guard let self else { return }
        switch told {
        case .began(let text):
          fake.list(session, begunWith: text, on: remote, in: workspace.name)
          if let used {
            fake.beganWith(used)
          }
        case .leftUnsure:
          landingNote.withLock {
            $0 =
              "The server did not answer, so a session may have begun with this prompt. Look for it in the listing "
              + "before sending it again."
          }
          tellLanding()
        }
      }
      self.opened.withLock { $0.append(opened) }
      return opened
    }

    /// The Landing where it stands, as the core would show it: naming the Remote only beside others, and once.
    private func currentLanding() -> Landing {
      let note = landingNote.withLock { $0 }
      let place = place.withLock { $0 }
      let remotes = fake.remotesOffered(standing: place.remote, asking: place.asking)
      guard let remote = place.remote else {
        return Landing(
          title: "New session", place: "", remotes: remotes, workspace: nil, finding: nil,
          asks: remotes == nil
            ? "Pair with a server to begin a session there" : "Choose a server or a workspace to begin in.",
          elsewhere: remotes == nil ? nil : "Begin somewhere else", worktree: nil, workingCopy: nil, models: nil,
          agent: nil, waits: nil, providerGlyph: nil,
          unreachable: nil,
          note: note, tag: nil, withheld: nil,
          placeholder: "Message", canSend: false,
          draft: FakeOpenedSession.landingDraft)
      }
      return fake.landing(
        on: remote, in: place.workspace, finding: place.finding != nil, remotes: remotes, note: note,
        models: currentModels(), chosen: chosenModel.withLock { $0 })
    }

    // MARK: The Workspace Picker

    public func workspaces() -> AsyncStream<WorkspacePicker> {
      workspaceQuery.withLock { $0 = "" }
      return workspacesListeners.stream(now: currentWorkspaces())
    }

    public func searchWorkspaces(_ text: String) {
      workspaceQuery.withLock { $0 = text }
      workspacesListeners.tell(currentWorkspaces())
    }

    /// Stands this window's Landing in the Workspace a picker row carries, after a moment, leaving the listing's
    /// scope.
    public func chooseWorkspace(_ workspace: String) async throws(ActError) {
      try? await Task.sleep(for: .milliseconds(150))
      guard let (remote, name) = FakeWorkspace.named(by: workspace), let listed = FakeWorkspace.find(remote, name),
        fake.heldNames().contains(remote)
      else {
        throw .Gone(message: "That workspace is no longer listed")
      }
      if let unavailable = listed.unavailable {
        throw .Invalid(message: unavailable)
      }
      try await mayBegin(on: remote)
      fake.choose(remote, workspace: name)
      stand(at: remote, in: name)
    }

    /// Moves this window's Landing to the Remote `remote` names, as the core does: one across releases is asked again
    /// first, and refused unless it has been updated since; a Workspace is found there after a moment, once it answers.
    public func chooseRemote(_ remote: String) async throws(ActError) {
      guard let remote = fake.name(of: remote) else {
        throw .Gone(message: "This phone is no longer paired with that server")
      }
      try await mayBegin(on: remote)
      fake.choose(remote, workspace: nil)
      let place = place.withLock { $0 }
      guard place.remote != remote else { return }
      // Where it has yet to stand, or found nowhere to, it still leaves where it stood before that.
      let leaving =
        place.finding?.leaving ?? place.left
        ?? place.remote.flatMap { left in place.workspace.flatMap { FakeWorkspace.find(left, $0) } }
      stand(at: remote, finding: FakeFinding(leaving: leaving))
      Task { [weak self] in
        try? await Task.sleep(for: .milliseconds(300))
        self?.find()
      }
    }

    /// Asks the Remote `remote` again where it and the phone no longer work together, the Landing saying so meanwhile,
    /// and refuses it where it is refused there still.
    private func mayBegin(on remote: String) async throws(ActError) {
      guard fake.isBehind(remote) else { return }
      place.withLock { $0.asking = remote }
      tellLanding()
      defer {
        place.withLock { $0.asking = nil }
        tellLanding()
      }
      try await fake.askAgain(remote)
    }

    /// The Workspace Picker as the core would show it now in this window.
    private func currentWorkspaces() -> WorkspacePicker {
      let place = place.withLock { $0 }
      return fake.picker(
        chosen: place.remote.flatMap { remote in place.workspace.map { (remote, $0) } },
        query: workspaceQuery.withLock { $0 })
    }

    /// Tells this window's Workspace Picker's listeners what it shows now.
    func tellWorkspaces() {
      workspacesListeners.tell(currentWorkspaces())
    }

    // MARK: Sessions

    public func openSession(_ session: String) -> any OpenedSession {
      let opened = fake.open(session)
      self.opened.withLock { $0.append(opened) }
      return opened
    }

    public func openSession(_ session: String, within: String) -> any OpenedSession {
      let opened = fake.open(session, apart: false)
      self.opened.withLock { $0.append(opened) }
      // One on another Server than the tree's steps back as that Server's Pairing ends.
      if session.split(separator: "/").first != within.split(separator: "/").first {
        steppingBack.withLock { $0.append(opened) }
      }
      return opened
    }

    /// Has every Session this window has open on the Remote `name` say what it lets the phone do now, `access`.
    func limitSessions(on name: String, to access: FakeAccess) {
      for session in opened.withLock({ $0 }) where session.reference.hasPrefix("\(name)-key/") {
        session.limit(to: access)
      }
    }

    /// Ends every Session this window has open on the Remote `name` names, which is held no more.
    func endSessions(on name: String) {
      let steppingBack = steppingBack.withLock { $0 }
      for session in opened.withLock({ $0 }) where session.reference.hasPrefix("\(name)-key/") {
        session.end("This phone is no longer paired with the server this session is on")
        if steppingBack.contains(where: { $0 === session }) {
          session.stepBack()
          say("This phone is no longer paired with \(name), where that subagent works")
        }
      }
    }

    // MARK: Drafts, which are the phone's

    public func draft(for session: String) -> Draft {
      fake.acts.draft(for: session, in: id)
    }

    public func setDraft(_ text: String, version: UInt64, for session: String) {
      fake.acts.setDraft(text, version: version, for: session, in: id)
    }

    public func drafts(for session: String) -> AsyncStream<Draft> {
      fake.acts.drafts(for: session, in: id)
    }

    // MARK: Notices

    /// Followed, the window stands, and says what was said as no window stood.
    public func notices() -> AsyncStream<Notice?> {
      for words in fake.takeUnclaimed() {
        say(words)
      }
      return noticeListeners.stream(now: notice.withLock { $0 })
    }

    /// Says the notice no more in this window, as the core never says it again here.
    public func noticeSeen(_ id: UInt64) {
      let seen = notice.withLock { notice in
        guard notice?.id == id else { return false }
        notice = nil
        return true
      }
      if seen {
        noticeListeners.tell(nil)
      }
    }

    /// Says `words` in this window's notice banner, until they are seen.
    func say(_ words: String) {
      let said = notice.withLock { notice in
        let next = Notice(id: (notice?.id ?? 0) + 100, words: words)
        notice = next
        return next
      }
      noticeListeners.tell(said)
    }

    // MARK: Pairing

    public func preparePairing(invite: String) async -> PreparePairingOutcome {
      await fake.preparePairing(invite: invite)
    }

    public func confirmPairing(invite: String, remoteName: String, deviceName: String) async -> PairingOutcome {
      let outcome = await fake.pair(
        invite: invite, remoteName: remoteName, deviceName: deviceName, reviewedSharing: nil)
      if case .paired = outcome {
        fake.tellPaired()
      }
      return outcome
    }

    public func confirmPairingReviewed(
      invite: String, remoteName: String, deviceName: String, shareConnectionDetails: Bool
    ) async -> PairingOutcome {
      let outcome = await fake.pair(
        invite: invite, remoteName: remoteName, deviceName: deviceName,
        reviewedSharing: shareConnectionDetails)
      if case .paired = outcome {
        fake.tellPaired()
      }
      return outcome
    }
  }
#endif
