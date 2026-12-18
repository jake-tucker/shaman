#if DEBUG
  import Foundation
  import ShamanCore
  import Synchronization
  import UIKit

  /// How a fake Session prompt is delivered, mirroring `shaman_protocol::PromptDelivery`.
  enum FakePromptDelivery: String, Codable, Equatable, Sendable {
    case steer
    case queue
  }

  /// How a prompt send on a fake Session chose delivery, mirroring `drafts::RequestedDelivery`.
  enum FakeRequestedDelivery: Equatable, Sendable {
    case explicit(FakePromptDelivery)
    case `default`(FakePromptDelivery)

    var fallback: FakePromptDelivery {
      switch self {
      case .explicit(let delivery), .default(let delivery): delivery
      }
    }
  }

  /// An uncertain prompt preserved by `FakeActs` across relaunches so `FakeOpenedSession` mirrors the core's
  /// explicit unchanged-retry duplicate protection.
  struct FakeUncertainPrompt: Codable, Equatable, Sendable {
    var id: String
    var text: String
    var delivery: FakePromptDelivery
    var session: String
  }

  /// What the fake's acts share with the fake core: each composer's draft, and whether any act is under way. Where it
  /// is given a file, its drafts are kept there as the app leaves the front (and on uncertain-send state changes), and
  /// read back as it is made, as the core keeps them from one run to the next; otherwise they last for its life.
  final class FakeActs: Sendable {
    /// On-disk record for `FakeActs`; legacy `[String: String]` files are still decoded without claiming an old ID.
    private struct KeptRecord: Codable, Equatable {
      var text: String
      var maybeSent: Bool = false
      var uncertain: FakeUncertainPrompt?
    }

    /// In-memory handoff for the gap where a window empties its composer before calling send/queue, scoped to that
    /// window so a simultaneous window's echo or typing cannot wipe the pending retry identity.
    private struct EmptiedUncertain {
      var by: Int?
      var prompt: FakeUncertainPrompt
    }

    /// One composer's draft, versioned as the core versions it, and the phone's however many windows show it.
    private struct Held {
      var text = ""
      var version: UInt64 = 0
      /// The text given back at each of the latest versions, which a field may not have heard of yet.
      var given: [GivenBack] = []
      /// The window that last wrote it, where one has.
      var by: Int?
      /// The latest version each writer has written over, by its window.
      var heard: [Int?: UInt64] = [:]
      /// Whether what it holds may have been sent already.
      var maybeSent = false
      /// Preserved uncertain prompt eligible for an explicit unchanged retry.
      var uncertain: FakeUncertainPrompt?
      /// In-memory handoff for the gap where `SessionModel.prompting` empties the composer before calling send/queue.
      var emptiedUncertain: EmptiedUncertain?

      /// The draft as a field of the window `window` is told it.
      func draft(for window: Int?) -> Draft {
        Draft(text: text, version: version, given: given, writtenHere: by == nil || by == window)
      }

      mutating func clearMismatchedUncertain() {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if let existing = uncertain, trimmed != existing.text {
          uncertain = nil
        }
      }
    }

    private let drafts: Mutex<[String: Held]>
    private let nextPromptId = Atomic<Int>(0)
    /// Where the drafts are kept, if anywhere.
    private let kept: URL?
    private let draftListeners = Mutex<[String: Listeners<Held>]>([:])
    private let underWay = Mutex(0)
    private let listeners = Listeners<Bool>()

    /// The fake's acts, their drafts kept in `kept` where it names a file, and read back from it.
    init(keepingDraftsIn kept: URL? = nil) {
      self.kept = kept
      var loaded: [String: Held] = [:]
      if let kept, let data = try? Data(contentsOf: kept) {
        if let records = try? JSONDecoder().decode([String: KeptRecord].self, from: data) {
          for (key, record) in records {
            let trimmed = record.text.trimmingCharacters(in: .whitespacesAndNewlines)
            let validUncertain = record.uncertain.flatMap { prompt in
              prompt.session == key && prompt.text == trimmed && !trimmed.isEmpty ? prompt : nil
            }
            loaded[key] = Held(
              text: record.text,
              maybeSent: record.maybeSent || validUncertain != nil,
              uncertain: validUncertain)
          }
        } else if let legacy = try? JSONDecoder().decode([String: String].self, from: data) {
          loaded = legacy.mapValues { Held(text: $0) }
        }
      }
      drafts = Mutex(loaded)
    }

    /// Keeps every draft with anything in it in the file given, as the core does as the app leaves the front.
    func keepDrafts() {
      guard let kept else { return }
      let records: [String: KeptRecord] = drafts.withLock { drafts in
        var keptRecords: [String: KeptRecord] = [:]
        for (key, held) in drafts {
          let trimmed = held.text.trimmingCharacters(in: .whitespacesAndNewlines)
          guard !trimmed.isEmpty else { continue }
          let uncertain = held.uncertain.flatMap { $0.text == trimmed ? $0 : nil }
          keptRecords[key] = KeptRecord(
            text: held.text, maybeSent: held.maybeSent || uncertain != nil, uncertain: uncertain)
        }
        return keptRecords
      }
      do {
        if records.isEmpty {
          try? FileManager.default.removeItem(at: kept)
        } else {
          try JSONEncoder().encode(records).write(to: kept, options: .atomic)
        }
      } catch {
        assertionFailure("The fake's drafts could not be kept: \(error)")
      }
    }

    /// Whether what `session`'s composer holds may have been sent already.
    func maybeSent(for session: String) -> Bool {
      drafts.withLock { drafts in
        guard let held = drafts[session] else { return false }
        return held.maybeSent || held.uncertain != nil
      }
    }

    /// The preserved uncertain prompt for `session`, if any (for unit tests verifying exact retry identity).
    func uncertainPrompt(for session: String) -> FakeUncertainPrompt? {
      drafts.withLock { $0[session]?.uncertain }
    }

    /// Prepares a prompt send on `session`, reusing the preserved ID (and original delivery when using the sole Send
    /// action) only on an explicit unchanged retry.
    func beginPromptSend(text: String, requested: FakeRequestedDelivery, for session: String)
      -> (id: String, delivery: FakePromptDelivery, wasUncertain: Bool)
    {
      drafts.withLock { drafts in
        var held = drafts[session] ?? Held()
        let candidate = held.uncertain ?? held.emptiedUncertain?.prompt
        held.uncertain = nil
        held.emptiedUncertain = nil
        held.maybeSent = false
        drafts[session] = held
        if let candidate, candidate.session == session, candidate.text == text {
          let deliveryMatches =
            switch requested {
            case .explicit(let delivery): candidate.delivery == delivery
            case .default: true
            }
          if deliveryMatches {
            return (candidate.id, candidate.delivery, true)
          }
        }
        let next = nextPromptId.add(1, ordering: .relaxed).newValue
        return ("\(next)", requested.fallback, false)
      }
    }

    /// Marks a prompt send answered, clearing any uncertainty and flushing to disk if configured.
    func answered(for session: String) {
      drafts.withLock { drafts in
        guard var held = drafts[session] else { return }
        held.maybeSent = false
        held.uncertain = nil
        held.emptiedUncertain = nil
        drafts[session] = held
      }
      keepDrafts()
    }

    func stream() -> AsyncStream<Bool> {
      listeners.stream(now: underWay.withLock { $0 > 0 })
    }

    /// The draft of `session` as a field of the window `window` is told it.
    func draft(for session: String, in window: Int? = nil) -> Draft {
      drafts.withLock { ($0[session] ?? Held()).draft(for: window) }
    }

    /// The draft of `session` as the window `window` is told it, now and each time the fake changes it on its own.
    func drafts(for session: String, in window: Int? = nil) -> AsyncStream<Draft> {
      let told = draftListening(session).stream(now: drafts.withLock { $0[session] ?? Held() })
      return AsyncStream { continuation in
        let following = Task {
          for await held in told {
            continuation.yield(held.draft(for: window))
          }
          continuation.finish()
        }
        continuation.onTermination = { _ in following.cancel() }
      }
    }

    /// Holds `text` written over `version` in the window `window`, keeping what was given back since ahead of it, as
    /// the core does.
    func setDraft(_ text: String, version: UInt64, for session: String, in window: Int? = nil) {
      let merged = drafts.withLock { drafts -> Held? in
        var held = drafts[session] ?? Held()
        held.by = window
        let seen = max(version, held.heard[window] ?? 0)
        held.heard[window] = seen
        let unseen = held.given.filter { $0.version > seen }.map(\.text)
        let told: Bool
        if unseen.isEmpty {
          held.text = text
          told = false
        } else {
          held.text = unseen.reduce(text) { written, given in Self.ahead(given, of: written) }
          told = true
        }
        let trimmed = held.text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
          held.maybeSent = false
          if let uncertain = held.uncertain {
            held.uncertain = nil
            held.emptiedUncertain = EmptiedUncertain(by: window, prompt: uncertain)
          }
        } else {
          if held.emptiedUncertain?.by == window {
            held.emptiedUncertain = nil
          }
          held.clearMismatchedUncertain()
        }
        drafts[session] = held
        return told ? held : nil
      }
      if let merged {
        draftListening(session).tell(merged)
      }
    }

    /// Drops the draft of every Session whose reference begins with `prefix`, as a Remote removed does.
    func forgetDrafts(on prefix: String) {
      drafts.withLock { drafts in
        for session in drafts.keys where session.hasPrefix(prefix) {
          drafts[session] = nil
        }
      }
      keepDrafts()
    }

    /// Gives `text` back to the composer of `session`, ahead of anything written there, as the core does.
    func giveBack(_ text: String, to session: String, uncertain: FakeUncertainPrompt? = nil) {
      let held = drafts.withLock { drafts in
        var held = drafts[session] ?? Held()
        held.version += 1
        held.given.append(GivenBack(version: held.version, text: text))
        if held.given.count > 16 {
          held.given.removeFirst()
        }
        held.text = Self.ahead(text, of: held.text)
        held.emptiedUncertain = nil
        let trimmed = held.text.trimmingCharacters(in: .whitespacesAndNewlines)
        if let uncertain {
          held.maybeSent = true
          held.uncertain = trimmed == uncertain.text ? uncertain : nil
        } else {
          held.clearMismatchedUncertain()
        }
        drafts[session] = held
        return held
      }
      if uncertain != nil {
        keepDrafts()
      }
      draftListening(session).tell(held)
    }

    private static func ahead(_ given: String, of written: String) -> String {
      written.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? given : "\(given)\n\(written)"
    }

    private func draftListening(_ session: String) -> Listeners<Held> {
      draftListeners.withLock { listeners in
        if let held = listeners[session] {
          return held
        }
        let made = Listeners<Held>()
        listeners[session] = made
        return made
      }
    }

    /// Runs `act`, marked under way while it runs.
    func during(_ act: () async throws(ActError) -> Void) async throws(ActError) {
      count(by: 1)
      defer { count(by: -1) }
      try await act()
    }

    private func count(by change: Int) {
      let busy = underWay.withLock { underWay in
        underWay += change
        return underWay > 0
      }
      listeners.tell(busy)
    }
  }

  /// A Session the fake holds open: framed at once, its conversation landing a moment later, a working Turn's answer
  /// streaming in by change, and its acts answered as the core would answer them. A Prompt holding "fail" is refused,
  /// one holding "gone" finds the Session gone, and one holding "unanswered" loses its first reply (preserving its ID
  /// and delivery choice so an explicit unchanged retry succeeds idempotently), so a screen can be seen failing each
  /// way. The Interventions its Turn waits on present themselves once it lands, oldest first, and wait behind "Review"
  /// once dismissed, as the core's do. Answers holding "fail" are refused.
  final class FakeOpenedSession: OpenedSession {
    /// Said beneath the composer when its draft holds a prompt whose delivery outcome is unknown.
    private static let mayHaveBeenSentNote = "The server did not answer, so this prompt may have been sent"
    /// A Session being begun from the Landing: its Prompt, and how the fake's Server answered, where it has and not
    /// with the Session.
    private struct Provisional {
      var text: String
      var outcome: Outcome?
    }

    /// How a beginning stands where the fake's Server did not answer with the Session.
    private enum Outcome {
      case refused
      /// Its Server does not let the phone begin it, which asking again would not change.
      case forbidden
      /// Its answer never came, so it may have begun.
      case unanswered
    }

    /// What a Session being begun tells the fake core.
    enum Told: Sendable {
      /// The fake's Server made it, with the Prompt it holds, so it is listed.
      case began(String)
      /// Its screen went while it may have begun, which the Landing says.
      case leftUnsure
    }

    private struct State {
      /// The frame of the Session's work, before its Interventions are shown in it.
      var frame: SessionFrame
      var items: [ConversationItem]
      var watches: [WatchRow] = []
      /// The Interventions the Session waits on, oldest first.
      var pending: [Intervention] = []
      /// Those this screen dismissed.
      var dismissed: Set<String> = []
      /// The orange bar the Interventions of the Subagents beneath it make, where any wait.
      var beneath: Bar?
      /// The Session being begun, until the fake's Server answers with it.
      var provisional: Provisional?
      /// What its Remote lets the phone do, and what the Remote is called mid-sentence.
      var access = FakeAccess.full
      var named = "the server"
      /// Whether it runs unrestricted, past the routine work a Remote may hold the phone to.
      var unrestricted = false

      /// Whether its conversation has landed, rather than a mark standing in for it.
      var landed: Bool { items.first.map { !$0.isMark } ?? false }

      /// The mark its conversation stands as until it lands: why, where its Remote withholds it.
      var mark: ConversationItem {
        ConversationItem(
          id: "loading",
          kind: access == .paused
            ? .unread(words: access.withheld(named) ?? "", withheld: true)
            : .loading(words: "Loading the conversation"))
      }

      /// The frame as the core shows it: the oldest Intervention not dismissed presented while the Origin answers;
      /// and otherwise, once that is answered or dismissed, the orange bar of a Subagent's waiting, or of the oldest of
      /// its own, with "Review" where there is anything to lead to. Nothing is reviewed on an Unreachable Origin.
      func shown(unreachable: Bool) -> SessionFrame {
        var shown = answering(unreachable: unreachable || access.withheld(named) != nil)
        guard shown.gone == nil else {
          shown.serverReachable = false
          shown.sessionsReadable = false
          return shown
        }
        shown.serverReachable = !unreachable
        shown.sessionsReadable = access != .paused
        shown.tags += [access.tag].compactMap(\.self)
        if unreachable {
          shown.composer?.canSend = false
          shown.composer?.aboveCeiling?.lower = nil
          shown.bar?.since = nil
          shown.bar?.stop = nil
          shown.intervention = nil
          shown.watchControls = nil
          for index in shown.queued.indices {
            shown.queued[index].steerNow = nil
            shown.queued[index].cancel = nil
          }
        } else if access == .paused || !landed {
          shown.watchControls = nil
        } else {
          if access == .observe || (unrestricted && access == .operate) {
            shown.watchControls?.start = nil
          }
          shown.watchControls?.canStop = access != .observe
        }
        guard let withheld = access.withheld(named) else {
          if unrestricted, shown.composer != nil, let above = access.aboveCeiling(named) {
            shown.composer?.aboveCeiling = above
            shown.composer?.canSend = false
            for index in shown.queued.indices {
              shown.queued[index].steerNow = nil
            }
          }
          return shown
        }
        // A Subagent's Session takes no Prompt in any case, and one not read says why where its conversation would be.
        let subagent = shown.composer == nil
        shown.withheld = access == .paused ? (landed ? FakeAccess.stale(named) : nil) : subagent ? nil : withheld
        shown.composer = nil
        shown.bar?.stop = nil
        for index in shown.queued.indices {
          shown.queued[index].steerNow = nil
          shown.queued[index].cancel = nil
        }
        return shown
      }

      /// The frame with the Intervention it presents, or the bar of those waiting out of sight.
      private func answering(unreachable: Bool) -> SessionFrame {
        var shown = frame
        shown.waiting = pending.map(\.reference)
        var beneath = beneath
        if unreachable {
          beneath?.review = nil
        }
        guard let oldest = pending.first else {
          shown.bar = beneath ?? shown.bar
          return shown
        }
        let presenting = unreachable ? nil : pending.first { !dismissed.contains($0.reference) }
        shown.intervention = presenting
        if presenting == nil {
          let words =
            switch oldest {
            case .approval: "Approval waiting"
            case .questionnaire: "Questionnaire waiting"
            }
          let own = Bar(
            kind: .waiting, words: words, since: nil, watching: nil, stop: "Stop",
            review: unreachable ? nil : Review(label: "Review", opens: .interventions))
          shown.bar = unreachable ? own : beneath ?? own
        }
        return shown
      }
    }

    private let session: String
    private let scenario: FakeConversation.Scenario?
    /// The tree the Session belongs to, where it is one of `FakeTree`'s.
    private let family: FakeTree?
    /// Whether the tree it belongs to is the Sidekick's `FakeSidekick` makes.
    private let sidekick: Bool
    /// Whether it was opened apart from the tree it belongs to, rather than pushed from inside it.
    private let apart: Bool
    private let unreachable: Bool
    /// Whether its Provider takes a steer: where it does not, send queues while a Turn works, and a queued Prompt
    /// offers no "Steer now".
    private let steers: Bool
    private let acts: FakeActs
    private let state: Mutex<State>
    private let frames = Listeners<SessionFrame>()
    private let changes = Mutex<[Int: AsyncStream<ConversationChange>.Continuation]>([:])
    private let nextListener = Atomic<Int>(0)
    private let closed = Atomic<Bool>(false)
    private let landing = Mutex<Task<Void, Never>?>(nil)
    private let following = Mutex<Task<Void, Never>?>(nil)
    /// Per-visual fetch attempt counters so fake retry scenarios can fail once transiently and then succeed.
    private let visualAttempts = Mutex<[String: Int]>([:])
    /// Where a Session being begun stands, beneath its Title.
    private let place: String
    /// Told what becomes of a Session being begun that the fake core keeps.
    private let told: (@Sendable (Told) -> Void)?
    /// Whether a Session being begun waits on a new Worktree its Server has yet to make.
    private let preparing = Atomic<Bool>(false)

    /// The key the Landing's draft is kept under, as the core names it.
    static let landingDraft = "new-session"

    /// A Session being begun as `session` with the Prompt `text` in the Workspace `place` names: the Provisional
    /// Session at once, and a moment later the Session the fake's Server made, which `began` is told of so it is
    /// listed. In a `newWorktree` the bar reads "Creating worktree" a moment first. A Prompt holding "refuse" is
    /// refused the first time it is asked, and one holding "unanswered" is never answered, so it may have begun; each
    /// begins when asked again.
    init(
      beginning session: String, text: String, place: String, newWorktree: Bool = false, acts: FakeActs,
      told: @escaping @Sendable (Told) -> Void
    ) {
      self.session = session
      scenario = nil
      family = nil
      sidekick = false
      apart = true
      unreachable = false
      steers = true
      self.acts = acts
      self.place = place
      self.told = told
      preparing.store(newWorktree, ordering: .relaxed)
      var beginning = State(
        frame: Self.provisionalFrame(text, place: place, answered: false, preparing: newWorktree),
        items: Self.provisionalItems(Provisional(text: text)))
      beginning.provisional = Provisional(text: text)
      state = Mutex(beginning)
      ask(text, again: false)
    }

    /// A Session the fake's Server made from the Landing, opened again from the listing.
    init(begun session: String, text: String, place: String, acts: FakeActs) {
      self.session = session
      scenario = nil
      family = nil
      sidekick = false
      apart = true
      unreachable = false
      steers = true
      self.acts = acts
      self.place = place
      told = nil
      state = Mutex(State(frame: Self.begunFrame(text, place: place), items: Self.begunItems(text)))
    }

    init(
      session: String, frame: SessionFrame, scenario: FakeConversation.Scenario?, unreachable: Bool = false,
      steers: Bool = true, acts: FakeActs, tree: FakeTree? = nil, sidekick: Bool = false, unread: String? = nil,
      apart: Bool = false, access: FakeAccess = .full, named: String = "the server", unrestricted: Bool = false
    ) {
      self.session = session
      self.scenario = scenario
      family = tree
      self.sidekick = sidekick
      self.apart = apart
      self.unreachable = unreachable
      self.steers = steers
      self.acts = acts
      place = ""
      told = nil
      var initialFrame = frame
      if acts.maybeSent(for: session) {
        initialFrame.composer?.note = Self.mayHaveBeenSentNote
      }
      state = Mutex(
        State(
          frame: initialFrame,
          items: [
            ConversationItem(
              id: "loading",
              kind: unread.map { .unread(words: $0, withheld: false) } ?? .loading(words: "Loading the conversation"))
          ])
      )
      state.withLock { state in
        state.access = access
        state.named = named
        state.unrestricted = unrestricted
        if unread == nil {
          state.items = [state.mark]
        }
      }
      guard let scenario else { return }
      if let tree {
        // A stop anywhere in the tree reaches this screen too.
        let follow = Task { [weak self] in
          for await _ in tree.changed() {
            guard let self, !Task.isCancelled else { return }
            // Once the conversation has landed, it moves with the tree, and so do the Interventions it waits on.
            let landed = state.withLock { $0.landed }
            changeState { state in
              state.frame = tree.frame(of: session, top: state.frame, apart: apart)
              state.beneath = tree.waitingBeneath(session)
              if landed {
                state.pending = tree.interventions(of: session)
              }
            }
            if landed {
              change { $0 = tree.items(of: session) }
            }
          }
        }
        following.withLock { $0 = follow }
      }
      let task = Task { [weak self] in
        // Withheld, it is not read until its Remote lets it be.
        while self?.state.withLock({ $0.access == .paused }) == true, !Task.isCancelled {
          try? await Task.sleep(for: .milliseconds(50))
        }
        try? await Task.sleep(for: .milliseconds(600))
        self?.change {
          $0 =
            tree?.items(of: session)
            ?? (sidekick && session == FakeSidekick.top ? FakeSidekick.items : FakeConversation.items(scenario))
        }
        self?.changeState { state in
          state.pending = tree?.interventions(of: session) ?? FakeConversation.interventions(scenario)
          state.beneath = tree?.waitingBeneath(session)
        }
        for text in FakeConversation.growing(scenario) {
          try? await Task.sleep(for: .milliseconds(700))
          guard !Task.isCancelled else { return }
          self?.change { items in
            let grown = FakeConversation.agent("answer", text)
            guard let first = items.firstIndex(where: { $0.isBlock(of: "answer") }) else { return }
            items.removeAll { $0.isBlock(of: "answer") }
            items.insert(contentsOf: grown, at: first)
          }
        }
      }
      landing.withLock { $0 = task }
    }

    var isClosed: Bool { closed.load(ordering: .relaxed) }

    /// Hears that its Remote lets the phone do what `access` says from now on: what was read stands, and one not read
    /// says why, or goes back to being read.
    func limit(to access: FakeAccess) {
      changeState { $0.access = access }
      let (landed, mark) = state.withLock { ($0.landed, $0.mark) }
      if !landed && scenario != nil {
        change { $0 = [mark] }
      }
    }

    func lowerPosture() async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        try reachable()
        try? await Task.sleep(for: .milliseconds(400))
        changeState { $0.unrestricted = false }
      }
    }

    var reference: String { session }

    func tryAgain() async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        guard let text = state.withLock({ $0.provisional?.outcome != nil ? $0.provisional?.text : nil }) else {
          throw .Invalid(message: "Nothing is sent until the session has begun")
        }
        await asking(text, again: true)
      }
    }

    /// Asks the fake's Server to begin the Session with the Prompt `text`, `again` where it was refused before: in the
    /// background, so leaving the screen stops nothing.
    private func ask(_ text: String, again: Bool) {
      let acts = acts
      Task {
        try? await acts.during { () async throws(ActError) in await self.asking(text, again: again) }
      }
    }

    /// Asks the fake's Server to begin the Session with the Prompt `text`, `again` where it was refused or unanswered
    /// before, answering once it has.
    private func asking(_ text: String, again: Bool) async {
      let preparing = preparing.load(ordering: .relaxed)
      changeState { state in
        state.provisional = Provisional(text: text)
        state.frame = Self.provisionalFrame(text, place: place, answered: false, preparing: preparing)
      }
      change { $0 = Self.provisionalItems(Provisional(text: text)) }
      if preparing {
        // The new Worktree is made first, which takes a while of its own: long enough that a test on a slow runner,
        // which has taken three seconds from the tap on send to reading the bar, still finds it being made.
        try? await Task.sleep(for: .milliseconds(8_000))
        self.preparing.store(false, ordering: .relaxed)
        changeFrame { $0 = Self.provisionalFrame(text, place: place, answered: false, preparing: false) }
      }
      // As long as a send to a fake Session takes, so a test sees it starting.
      try? await Task.sleep(for: .milliseconds(2_500))
      let lowered = text.lowercased()
      let outcome: Outcome? =
        again
        ? nil
        : lowered.contains("refuse")
          ? .refused
          : lowered.contains("forbidden") ? .forbidden : lowered.contains("unanswered") ? .unanswered : nil
      if let outcome {
        let left = state.withLock { state -> Bool in
          guard !isClosed else {
            state.provisional = nil
            return true
          }
          state.provisional?.outcome = outcome
          return false
        }
        if left {
          // The screen went: the Prompt is the Landing's draft again, the Landing saying where it may have begun.
          self.left(text, outcome)
          return
        }
        changeFrame { $0 = Self.provisionalFrame(text, place: place, answered: true, preparing: false) }
        change { $0 = Self.provisionalItems(Provisional(text: text, outcome: outcome)) }
        return
      }
      told?(.began(text))
      changeState { state in
        state.provisional = nil
        state.frame = Self.begunFrame(text, place: place)
      }
      change { $0 = Self.begunItems(text) }
    }

    /// Keeps the Prompt `text` of a beginning whose screen went as the Landing's draft, the Landing saying so where
    /// its `outcome` leaves it maybe begun.
    private func left(_ text: String, _ outcome: Outcome) {
      acts.giveBack(text, to: Self.landingDraft)
      if outcome == .unanswered {
        told?(.leftUnsure)
      }
    }

    /// What frames a Session being begun with the Prompt `text`: its first line as the Title, and "Creating worktree"
    /// while `preparing` one and "Starting" after, with no time and no Stop, until it is begun or, `answered`
    /// otherwise, a composer whose Prompt is written instead.
    private static func provisionalFrame(_ text: String, place: String, answered: Bool, preparing: Bool)
      -> SessionFrame
    {
      let title =
        text.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }.first { !$0.isEmpty } ?? ""
      return SessionFrame(
        title: title, place: place, tags: [], gone: nil,
        bar: answered
          ? nil
          : Bar(
            kind: .working, words: preparing ? "Creating worktree" : "Starting", since: nil, watching: nil, stop: nil,
            review: nil),
        composer: Composer(
          placeholder: answered ? "Write a new prompt instead" : "Message", queue: nil, unreachable: nil, note: nil,
          aboveCeiling: nil, canSend: answered),
        withheld: nil, queued: [], intervention: nil, tree: nil, watchControls: nil, waiting: [], steppedBack: false,
        serverReachable: true, sessionsReadable: true)
    }

    private static func provisionalItems(_ provisional: Provisional) -> [ConversationItem] {
      let row: ConversationItem? =
        switch provisional.outcome {
        case nil: nil
        case .refused:
          ConversationItem(
            id: "refused",
            kind: .refused(
              words: "Could not create session: the workspace's directory could not be read", mayHaveBegun: false,
              tryAgain: "Try again"))
        case .forbidden:
          ConversationItem(
            id: "refused",
            kind: .refused(
              words: "Could not create session: How far that provider's agent works on its own is not known, and that "
                + "server limits it to `routine` here. Its owner can raise the limit there.", mayHaveBegun: false,
              tryAgain: nil))
        case .unanswered:
          ConversationItem(
            id: "refused",
            kind: .refused(
              words: "The server did not answer, so the session may have begun", mayHaveBegun: true,
              tryAgain: "Try again"))
        }
      return [FakeConversation.user("prompt", provisional.text, sending: provisional.outcome == nil)]
        + (row.map { [$0] } ?? [])
    }

    /// What frames the Session the fake's Server made from the Prompt `text`: Working, with Stop.
    private static func begunFrame(_ text: String, place: String) -> SessionFrame {
      SessionFrame(
        title: text, place: place, tags: [], gone: nil,
        bar: Bar(kind: .working, words: "Working", since: Date(), watching: nil, stop: "Stop", review: nil),
        composer: composer(working: true, unreachable: nil), withheld: nil, queued: [], intervention: nil, tree: nil,
        watchControls: .fake,
        waiting: [], steppedBack: false, serverReachable: true, sessionsReadable: true)
    }

    private static func begunItems(_ text: String) -> [ConversationItem] {
      [
        FakeConversation.user("prompt", text),
        FakeConversation.card("\(begunTurn)begun", .working, "Reading the workspace", nil),
      ]
    }

    func frame() -> AsyncStream<SessionFrame> {
      frames.stream(now: state.withLock { $0.shown(unreachable: unreachable) })
    }

    func conversation() -> AsyncStream<ConversationChange> {
      let id = nextListener.add(1, ordering: .relaxed).oldValue
      return AsyncStream(bufferingPolicy: .unbounded) { continuation in
        continuation.yield(.whole(items: state.withLock { $0.items }))
        changes.withLock { $0[id] = continuation }
        continuation.onTermination = { [weak self] _ in
          _ = self?.changes.withLock { $0.removeValue(forKey: id) }
        }
      }
    }

    func work(_ turn: String?) -> AsyncStream<TurnWork> {
      guard let turn else { return latestWork() }
      if turn.hasPrefix(Self.begunTurn) {
        return begunWork(turn)
      }
      if sidekick && session == FakeSidekick.top {
        return AsyncStream { $0.yield(FakeSidekick.work()) }
      }
      guard let tree = family else { return FakeWork.work(of: turn, in: scenario) }
      let session = session
      return AsyncStream { continuation in
        continuation.yield(tree.work(of: session, turn: turn))
        let follow = Task {
          for await _ in tree.changed() {
            continuation.yield(tree.work(of: session, turn: turn))
          }
        }
        continuation.onTermination = { _ in follow.cancel() }
      }
    }

    /// What leads the name of a Turn that a Prompt sent here began.
    private static let begunTurn = "turn-"

    /// The work of the Turn `turn`, which a Prompt sent here began: none, as its card says it stands.
    private func begunWork(_ turn: String) -> AsyncStream<TurnWork> {
      AsyncStream { continuation in
        let following = Task {
          var conversation = Conversation()
          for await change in self.conversation() {
            conversation.take(change)
            let card = conversation.shown.lazy.compactMap { item in
              if case .turn(let card) = item.kind, card.work == turn { card } else { nil }
            }.first
            guard let card else { continue }
            let working = card.outcome == .working
            continuation.yield(
              TurnWork(
                title: working ? "Working" : card.line, items: [],
                empty: working ? "Nothing done yet" : "Nothing done"))
          }
        }
        continuation.onTermination = { _ in following.cancel() }
      }
    }

    /// The work of the latest Turn, or what the core says where there is none, or where the Session is not read.
    private func latestWork() -> AsyncStream<TurnWork> {
      AsyncStream { continuation in
        let following = Task {
          var conversation = Conversation()
          for await change in self.conversation() {
            conversation.take(change)
            if let latest = conversation.latestTurn {
              for await work in self.work(latest) {
                continuation.yield(work)
                break
              }
              continue
            }
            let unread: String? =
              switch conversation.marks.first?.kind {
              case .loading: "Loading"
              case .unread(let words, _): words
              default: nil
              }
            let gone = state.withLock { $0.frame.gone }
            continuation.yield(
              TurnWork(title: "", items: [], empty: unread.map { gone ?? $0 } ?? "Nothing done yet"))
          }
        }
        continuation.onTermination = { _ in following.cancel() }
      }
    }

    func tree() -> AsyncStream<SubagentTree> {
      if sidekick {
        let session = session
        return AsyncStream { $0.yield(FakeSidekick.sheet(for: session)) }
      }
      guard let tree = family else {
        return AsyncStream { continuation in
          continuation.yield(SubagentTree(title: "Subagents", count: nil, loading: nil, failed: nil, rows: []))
        }
      }
      return tree.stream(for: session)
    }

    func stopSubagent(_ session: String) async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        guard let tree = family else { throw .Refused(message: "That subagent is not working") }
        try await tree.stop(session)
      }
    }

    func detail(_ activity: String) -> AsyncStream<ActivityDetail> {
      if family != nil, activity == FakeTree.lightsActivity {
        return AsyncStream { $0.yield(FakeTree.lightsDetail) }
      }
      return FakeWork.detail(of: activity, in: scenario)
    }

    /// Ends the Session's reading as the core does where it is gone, saying `why`: what was read stays beneath it,
    /// and nothing is offered on it any more.
    func end(_ why: String) {
      changeState { state in
        state.pending = []
        state.beneath = nil
        state.frame.gone = why
        state.frame.bar = nil
        state.frame.composer = nil
        state.frame.queued = []
        state.frame.intervention = nil
        state.frame.tree = nil
        state.frame.serverReachable = false
        state.frame.sessionsReadable = false
      }
      // What is said where its work would be says it too.
      change { _ in }
    }

    /// Has its screen step back to the Session it was pushed over, as the core's does where it was opened from inside
    /// another Server's tree and that Server's Pairing ended.
    func stepBack() {
      changeState { state in
        state.frame.steppedBack = true
      }
    }

    func close() {
      // A beginning refused or unanswered left is discarded, its Prompt the Landing's draft again.
      let discarded = state.withLock { state -> (String, Outcome)? in
        guard let provisional = state.provisional, let outcome = provisional.outcome else { return nil }
        state.provisional = nil
        return (provisional.text, outcome)
      }
      if let (text, outcome) = discarded {
        left(text, outcome)
      }
      closed.store(true, ordering: .relaxed)
      landing.withLock { $0?.cancel() }
      following.withLock { $0?.cancel() }
    }

    func messageMarkdown(_ message: String) -> String? {
      switch scenario {
      case .mermaid:
        switch message {
        case "answer", "message:answer":
          return FakeConversation.mermaidAnswerMarkdown
        case "message:mermaid-note":
          return FakeConversation.mermaidWorkMarkdown
        default:
          return nil
        }
      case .visuals:
        switch message {
        case "answer", "message:answer":
          return FakeConversation.visualAnswerMarkdown
        case "message:visual-note":
          return FakeConversation.visualWorkMarkdown
        default:
          return nil
        }
      default:
        return nil
      }
    }

    func visualSummary(_ visualID: String) async throws(VisualFetchError) -> VisualSummary {
      try checkVisualAccess(visualID)
      let errors = visualErrorWords()
      let preview: VisualPreview
      switch visualID {
      case FakeConversation.placedVisualID:
        preview = FakeConversation.placedVisualPreview
      case FakeConversation.retryVisualID:
        preview = FakeConversation.retryVisualPreview
      case FakeConversation.workVisualID:
        preview = FakeConversation.workVisualPreview
      default:
        throw .NotFound(message: errors.notFound)
      }
      return VisualSummary(
        visualId: preview.visualId,
        title: preview.title,
        description: preview.description,
        viewportWidth: preview.viewportWidth,
        contentWidth: preview.contentWidth,
        contentHeight: preview.contentHeight,
        capturedHeight: preview.capturedHeight,
        truncated: preview.truncated,
        horizontalOverflow: false,
        documentBytes: 4096,
        stillBytes: 8192,
        stillMimeType: "image/png",
        stillWidth: preview.viewportWidth,
        stillHeight: preview.capturedHeight,
        assets: [])
    }

    func visualStill(_ visualID: String) async throws(VisualFetchError) -> VisualPayload {
      try checkVisualAccess(visualID)
      let errors = visualErrorWords()
      switch visualID {
      case FakeConversation.placedVisualID:
        let png = FakeConversation.fakeVisualPNG(
          title: FakeConversation.placedVisualPreview.title,
          accent: .systemBlue,
          size: CGSize(width: 960, height: 600))
        return VisualPayload(mimeType: "image/png", bytes: png)
      case FakeConversation.retryVisualID:
        let attempt = visualAttempts.withLock { counts in
          let next = (counts[visualID] ?? 0) + 1
          counts[visualID] = next
          return next
        }
        if attempt == 1 {
          throw .Unreachable(message: errors.unreachable)
        }
        let png = FakeConversation.fakeVisualPNG(
          title: FakeConversation.retryVisualPreview.title,
          accent: .systemTeal,
          size: CGSize(width: 880, height: 1200))
        return VisualPayload(mimeType: "image/png", bytes: png)
      case FakeConversation.workVisualID:
        let png = FakeConversation.fakeVisualPNG(
          title: FakeConversation.workVisualPreview.title,
          accent: .systemIndigo,
          size: CGSize(width: 800, height: 500))
        return VisualPayload(mimeType: "image/png", bytes: png)
      default:
        throw .NotFound(message: errors.notFound)
      }
    }

    func visualDocumentBundle(_ visualID: String) async throws(VisualFetchError) -> VisualDocumentBundle {
      try checkVisualAccess(visualID)
      let errors = visualErrorWords()
      switch visualID {
      case FakeConversation.placedVisualID:
        return FakeConversation.fakeVisualDocumentBundle(
          visualID: visualID,
          title: FakeConversation.placedVisualPreview.title,
          accent: .systemBlue)
      case FakeConversation.retryVisualID:
        let attempt = visualAttempts.withLock { counts in
          let next = (counts["doc:\(visualID)"] ?? 0) + 1
          counts["doc:\(visualID)"] = next
          return next
        }
        if attempt == 1 {
          throw .Unreachable(message: errors.unreachable)
        }
        return FakeConversation.fakeVisualDocumentBundle(
          visualID: visualID,
          title: FakeConversation.retryVisualPreview.title,
          accent: .systemTeal)
      case FakeConversation.workVisualID:
        return FakeConversation.fakeVisualDocumentBundle(
          visualID: visualID,
          title: FakeConversation.workVisualPreview.title,
          accent: .systemIndigo)
      default:
        throw .NotFound(message: errors.notFound)
      }
    }

    func visualExport(_ visualID: String) async throws(VisualFetchError) -> VisualPayload {
      try checkVisualAccess(visualID)
      let errors = visualErrorWords()
      switch visualID {
      case FakeConversation.placedVisualID:
        return FakeConversation.fakeVisualStandaloneHTML(
          visualID: visualID,
          title: FakeConversation.placedVisualPreview.title,
          accent: .systemBlue)
      case FakeConversation.retryVisualID:
        return FakeConversation.fakeVisualStandaloneHTML(
          visualID: visualID,
          title: FakeConversation.retryVisualPreview.title,
          accent: .systemTeal)
      case FakeConversation.workVisualID:
        return FakeConversation.fakeVisualStandaloneHTML(
          visualID: visualID,
          title: FakeConversation.workVisualPreview.title,
          accent: .systemIndigo)
      default:
        throw .NotFound(message: errors.notFound)
      }
    }

    private func checkVisualAccess(_ visualID: String) throws(VisualFetchError) {
      let errors = visualErrorWords()
      if unreachable {
        throw .Unreachable(message: errors.unreachable)
      }
      let access = state.withLock { $0.access }
      if access == .paused {
        throw .Forbidden(message: errors.forbidden)
      }
      switch visualID {
      case "visual-forbidden":
        throw .Forbidden(message: errors.forbidden)
      case "visual-behind":
        throw .Behind(message: errors.serverTooOld)
      case "visual-too-large":
        throw .TooLarge(message: errors.tooLarge)
      case "visual-failed":
        throw .Failed(message: errors.unreachable)
      default:
        break
      }
    }

    func send(_ text: String) async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        let text = try prompt(text)
        if let provisional = state.withLock({ $0.provisional }) {
          // A Prompt written on a beginning refused or unanswered replaces its own; until then nothing is sent.
          guard provisional.outcome != nil else {
            acts.giveBack(text, to: session)
            throw .Invalid(message: "Nothing is sent until the session has begun")
          }
          await asking(text, again: false)
          return
        }
        let working = state.withLock { $0.frame.bar?.kind == .working }
        let defaultDelivery: FakePromptDelivery = (!steers && working) ? .queue : .steer
        let canChooseQueue = working && steers
        let requested: FakeRequestedDelivery =
          canChooseQueue ? .explicit(defaultDelivery) : .default(defaultDelivery)
        let prepared = acts.beginPromptSend(text: text, requested: requested, for: session)
        // While a Turn works and the prompt is delivered as Queue (fresh on an ACP provider, or unchanged retry of a
        // queued prompt), queue behind it, as the core does.
        if prepared.delivery == .queue && working {
          try await queueing(text, prepared: prepared)
          return
        }
        let id = "sent-\(prepared.id)"
        changeFrame { $0.composer?.note = nil }
        change { $0.append(FakeConversation.user(id, text, sending: true)) }
        try? await Task.sleep(for: .milliseconds(2_500))
        let lowered = text.lowercased()
        if lowered.contains("unanswered") && !prepared.wasUncertain {
          // Its answer never came: preserve its ID and delivery choice for an explicit unchanged retry.
          change { $0.removeAll { $0.id == id } }
          acts.giveBack(
            text, to: session,
            uncertain: FakeUncertainPrompt(id: prepared.id, text: text, delivery: prepared.delivery, session: session))
          changeFrame { $0.composer?.note = Self.mayHaveBeenSentNote }
          throw .Unreachable(message: "The server did not answer")
        }
        if lowered.contains("forbidden") {
          // Its work under way still runs past the limit, which only its Server can say.
          change { $0.removeAll { $0.id == id } }
          let preserved =
            prepared.wasUncertain
            ? FakeUncertainPrompt(id: prepared.id, text: text, delivery: prepared.delivery, session: session)
            : nil
          acts.giveBack(text, to: session, uncertain: preserved)
          if preserved != nil {
            changeFrame { $0.composer?.note = Self.mayHaveBeenSentNote }
          }
          throw .Forbidden(
            message: "This session is still working under an approval posture above the `routine` limit that server "
              + "sets here. Stop it, or wait until it is done, to go on.")
        }
        if lowered.contains("fail") || lowered.contains("gone") {
          change { $0.removeAll { $0.id == id } }
          acts.giveBack(text, to: session)
          throw lowered.contains("gone")
            ? .Gone(message: "This session no longer exists")
            : .Refused(message: "The server refused the prompt: its agent is not signed in")
        }
        acts.answered(for: session)
        change { items in
          items = items.map { $0.id == id ? FakeConversation.user(id, text) : $0 }
        }
        // A Prompt to a Session at rest begins a Turn.
        if state.withLock({ $0.frame.bar == nil }) {
          change { $0.append(FakeConversation.card("\(Self.begunTurn)\(id)", .working, "Working", nil)) }
          changeFrame { frame in
            frame.bar = Bar(kind: .working, words: "Working", since: Date(), watching: nil, stop: "Stop", review: nil)
            frame.composer = Self.composer(working: true, unreachable: nil, steers: steers)
          }
        }
      }
    }

    func queue(_ text: String) async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        let text = try prompt(text)
        let prepared = acts.beginPromptSend(text: text, requested: .explicit(.queue), for: session)
        try await queueing(text, prepared: prepared)
      }
    }

    /// Queues `text` for after the working Turn: sending, a moment, then queued.
    private func queueing(
      _ text: String,
      prepared: (id: String, delivery: FakePromptDelivery, wasUncertain: Bool)
    ) async throws(ActError) {
      let id = "queued-\(prepared.id)"
      changeFrame {
        $0.composer?.note = nil
        $0.queued.append(
          QueuedPrompt(prompt: id, text: text, note: nil, label: "Sending", steerNow: nil, cancel: nil))
      }
      try? await Task.sleep(for: .milliseconds(500))
      let lowered = text.lowercased()
      if lowered.contains("unanswered") && !prepared.wasUncertain {
        changeFrame { frame in
          frame.queued.removeAll { $0.prompt == id }
          frame.composer?.note = Self.mayHaveBeenSentNote
        }
        acts.giveBack(
          text, to: session,
          uncertain: FakeUncertainPrompt(id: prepared.id, text: text, delivery: prepared.delivery, session: session))
        throw .Unreachable(message: "The server did not answer")
      }
      if lowered.contains("fail") {
        changeFrame { $0.queued.removeAll { $0.prompt == id } }
        acts.giveBack(text, to: session)
        throw .Refused(message: "The server refused the prompt: its agent is not signed in")
      }
      acts.answered(for: session)
      changeFrame { frame in
        frame.queued = frame.queued.map {
          $0.prompt == id
            ? QueuedPrompt(
              prompt: id, text: text, note: nil, label: "Queued", steerNow: steers ? "Steer now" : nil,
              cancel: "Cancel")
            : $0
        }
      }
    }

    func steerNow(_ prompt: String) async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        try? await Task.sleep(for: .milliseconds(300))
        let queued = try withdraw(prompt)
        change { $0.append(FakeConversation.user(queued.prompt, queued.text)) }
      }
    }

    func cancelQueued(_ prompt: String) async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        try? await Task.sleep(for: .milliseconds(300))
        _ = try withdraw(prompt)
      }
    }

    func updateWatches(_ action: WatchAction) async throws(ActError) {
      if action != .refresh { try reachable() }
      if case .start(let url) = action, !url.hasPrefix("https://") {
        throw .Invalid(message: "Enter a GitHub Actions run URL")
      }
      changeState { state in
        switch action {
        case .refresh: break
        case .start(let url):
          if !state.watches.contains(where: { $0.id == url }) {
            state.watches.append(WatchRow(id: url, title: "Deploy", status: "Running", startedAt: Date(), url: url))
          }
        case .stop(let id): state.watches.removeAll { $0.id == id }
        }
        state.frame.watchControls?.list = WatchList(
          heading: "Active watches", empty: state.watches.isEmpty ? "No active watches" : nil,
          rows: state.watches, detail: nil)
      }
    }

    func dismissWatches() {
      changeFrame { $0.watchControls?.list = nil }
    }

    func stop() async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        try reachable()
        if let tree = family {
          // A Subagent stops alone, with whatever it delegated; the Session heading the tree stops all of it.
          try await tree.stop(FakeTree.member(session) == nil ? nil : session)
          return
        }
        try? await Task.sleep(for: .milliseconds(400))
        landing.withLock { $0?.cancel() }
        if scenario == .undelivered {
          // Nothing works but the Prompt not yet delivered, which is withdrawn and given back.
          change { $0.removeAll { $0.id == "open" } }
          acts.giveBack(FakeConversation.undeliveredPrompt, to: session)
        } else {
          settleCard(.stopped, "Stopped after 4m 12s")
        }
        changeState { state in
          state.pending = []
          state.frame.bar = nil
          state.frame.composer = Self.composer(working: false, unreachable: nil, steers: steers)
        }
      }
    }

    func decide(_ approval: String, _ decision: DecisionKind) async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        try reachable()
        try? await Task.sleep(for: .milliseconds(2_500))
        guard state.withLock({ $0.pending.contains { $0.reference == approval } }) else {
          throw .Refused(message: "That approval is no longer waiting")
        }
        if decision == .declineAndInterrupt {
          // Declined, and the Turn interrupted with it: nothing else it asked waits any more.
          settleCard(.stopped, "Stopped after 6m 03s")
          changeState { state in
            state.pending = []
            state.frame.bar = nil
            state.frame.composer = Self.composer(working: false, unreachable: nil, steers: steers)
          }
          return
        }
        answered(approval)
      }
    }

    func answer(_ questionnaire: String, _ answers: [GivenAnswer]) async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        try await submitted(questionnaire)
        if answers.contains(where: { $0.text.lowercased().contains("fail") }) {
          // Its Agent took none of them: it asks again, saying so.
          changeState { state in
            state.pending = state.pending.map { intervention in
              guard case .questionnaire(var asked) = intervention, asked.reference == questionnaire else {
                return intervention
              }
              asked.note = "Your answers were not delivered. Look them over and send them again."
              return .questionnaire(questionnaire: asked)
            }
          }
          throw .Refused(message: "The agent did not take the answers.")
        }
        answered(questionnaire)
      }
    }

    func decline(_ questionnaire: String) async throws(ActError) {
      try await acts.during { () async throws(ActError) in
        try await submitted(questionnaire)
        answered(questionnaire)
      }
    }

    /// Waits as a submission to the Questionnaire `questionnaire` does, refused where it no longer waits.
    private func submitted(_ questionnaire: String) async throws(ActError) {
      try reachable()
      try? await Task.sleep(for: .milliseconds(1_500))
      guard state.withLock({ $0.pending.contains { $0.reference == questionnaire } }) else {
        throw .Refused(message: "That questionnaire is no longer waiting")
      }
    }

    /// Takes the Intervention `reference` names away, answered: the Turn works again once nothing else waits. One of a
    /// tree's is answered on every screen of it.
    private func answered(_ reference: String) {
      if let family {
        family.answer(reference)
        return
      }
      let answeredAll = state.withLock { state in
        state.pending.removeAll { $0.reference == reference }
        return state.pending.isEmpty
      }
      changeState { _ in }
      if answeredAll {
        change { items in
          items = items.map { item in
            guard case .turn(let card) = item.kind, card.outcome == .waiting else { return item }
            return FakeConversation.card(item.id, .working, "Working", card.count)
          }
        }
      }
    }

    func dismiss() {
      changeState { state in
        state.dismissed.formUnion(state.pending.map(\.reference))
      }
    }

    func review() {
      changeState { $0.dismissed = [] }
    }

    /// Settles the card of the Turn that works, or waits on the reader, as `outcome` with `line`.
    private func settleCard(_ outcome: TurnOutcome, _ line: String) {
      change { items in
        items = items.map { item in
          guard case .turn(let card) = item.kind, card.outcome == .working || card.outcome == .waiting else {
            return item
          }
          return FakeConversation.card(item.id, outcome, line, card.count)
        }
      }
    }

    /// The composer of a Session over the fake, steering where a Turn works, or queuing behind it where its Provider
    /// takes no steer, which `steers` says, and taking nothing where its Origin is Unreachable, which `unreachable`
    /// says.
    static func composer(working: Bool, unreachable: String?, steers: Bool = true) -> Composer {
      Composer(
        placeholder: working ? (steers ? "Steer, or hold send to queue" : "Queue for after this turn") : "Message",
        queue: working && steers ? "Queue for after this turn" : nil, unreachable: unreachable, note: nil,
        aboveCeiling: nil, canSend: unreachable == nil)
    }

    /// `text` as a Prompt is sent, or why it is not.
    private func prompt(_ text: String) throws(ActError) -> String {
      let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
      guard !text.isEmpty else { throw .Invalid(message: "Write something to send") }
      try reachable()
      return text
    }

    private func reachable() throws(ActError) {
      if unreachable {
        throw .Unreachable(message: "The server did not answer in time")
      }
      if let withheld = state.withLock({ $0.access.withheld($0.named) }) {
        throw .Forbidden(message: withheld)
      }
    }

    /// Takes the queued Prompt `prompt` from the foot.
    private func withdraw(_ prompt: String) throws(ActError) -> QueuedPrompt {
      let queued = state.withLock { $0.frame.queued.first { $0.prompt == prompt } }
      guard let queued else { throw .Refused(message: "That prompt is no longer queued") }
      changeFrame { $0.queued.removeAll { $0.prompt == prompt } }
      return queued
    }

    /// Changes the conversation by `body`, telling each listener the items that changed and the order.
    private func change(_ body: (inout [ConversationItem]) -> Void) {
      let (changed, order) = state.withLock { state in
        let before = Dictionary(state.items.map { ($0.id, $0) }, uniquingKeysWith: { _, last in last })
        body(&state.items)
        return (state.items.filter { before[$0.id] != $0 }, state.items.map(\.id))
      }
      for continuation in changes.withLock({ Array($0.values) }) {
        continuation.yield(.changed(items: changed, order: order))
      }
    }

    private func changeFrame(_ body: (inout SessionFrame) -> Void) {
      changeState { body(&$0.frame) }
    }

    /// Changes what the fake holds by `body`, telling each listener the frame as the core would show it.
    private func changeState(_ body: (inout State) -> Void) {
      let unreachable = unreachable
      let frame = state.withLock { state in
        body(&state)
        return state.shown(unreachable: unreachable)
      }
      frames.tell(frame)
    }
  }

  extension ConversationItem {
    /// Whether it is a block of the agent Message `message`.
    fileprivate func isBlock(of message: String) -> Bool {
      if case .agentBlock(message, _, _, _, _, _) = kind { true } else { false }
    }
  }
#endif
