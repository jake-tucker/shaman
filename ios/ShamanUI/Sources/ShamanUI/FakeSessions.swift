#if DEBUG
  import Foundation
  import ShamanCore

  extension WatchControls {
    static let fake = WatchControls(
      start: WatchStart(heading: "Watch a workflow run", placeholder: "GitHub Actions run URL"),
      canStop: true, list: nil)
  }

  struct FakeShelf: Sendable {
    var expanded = false
    var depth = FakeSession.shelfOpening
    var open: String?
  }

  /// One Session the fake's Remotes hold, from the listing's prototype, and how the fake makes the listing of them as
  /// the core would: merged across the Remotes held, the most recently begun first, active above the shelf, naming the
  /// Origin only where more than one Remote is held.
  struct FakeSession: Sendable {
    let id: String
    let remote: String
    let workspace: String
    let title: String
    /// An Icon's glyph, as the core resolves one from the Catalog.
    let glyph: String?
    let checkout: CheckoutLine?
    let standing: Standing?
    /// Seconds the Session has been Working or Monitoring.
    let running: TimeInterval
    /// Seconds since the Session last moved.
    var moved: TimeInterval
    var settled: Bool
    /// How its last Turn stands, which its open screen reads as.
    let reads: FakeConversation.Scenario

    static let shelfOpening = 10
    static let shelfBatch = 25

    /// The listing `sessions` make on the Remotes `remotes`, of which those `unanswered` have yet to answer and those
    /// `unreachable` read Unreachable for the reason each says, with the window's shelf,
    /// narrowed to `scope` and searched for `query`, each letting the phone do what `access` says.
    static func listing(
      of sessions: [FakeSession], on remotes: [String], unanswered: [String],
      unreachable: [String: UnreachableHint] = [:], shelf: FakeShelf, scope: FakeScope = .allWorkspaces,
      query: String = "", access: [String: FakeAccess] = [:], now: Date
    ) -> Listing {
      let scope = scope.within(remotes, sessions: sessions)
      let originNamed = remotes.count > 1
      let held = sessions.filter {
        remotes.contains($0.remote) && !unanswered.contains($0.remote) && access[$0.remote] != .paused
      }
      let inScope = held.filter { scope.holds($0) }
      let active = inScope.filter { !$0.settled }.map {
        $0.active(
          originNamed: originNamed, dimmed: unreachable[$0.remote] != nil, settles: access[$0.remote] != .observe,
          now: now)
      }
      let settled = inScope.filter(\.settled).sorted { $0.moved < $1.moved }.map {
        $0.settledRow(dimmed: unreachable[$0.remote] != nil, unsettles: access[$0.remote] != .observe, now: now)
      }
      let found: [FoundRow]? =
        query.isEmpty
        ? nil
        : active.filter { $0.title.localizedCaseInsensitiveContains(query) }.map { FoundRow.active(row: $0) }
          + settled.filter { $0.title.localizedCaseInsensitiveContains(query) }.map { FoundRow.settled(row: $0) }
      let waiting = unanswered.filter { scope.reaches($0) && unreachable[$0] == nil }
      let slim = remotes.filter { scope.reaches($0) }.compactMap { remote in
        unreachable[remote].map { Self.unreachableRow(remote, hint: $0, originNamed: originNamed) }
      }
      let withheld = remotes.filter { scope.reaches($0) && unreachable[$0] == nil && access[$0] == .paused }
      let nothing = found.map(\.isEmpty) ?? (active.isEmpty && settled.isEmpty)
      let empty: String?
      // A search says it found nothing while it goes on saying who is being reached.
      if !nothing || (!(waiting.isEmpty && withheld.isEmpty) && found == nil) {
        empty = nil
      } else {
        empty =
          switch (found, scope) {
          case (.some, _): "No sessions match"
          case (nil, .allWorkspaces): "No sessions yet"
          case (nil, .workspace): "No sessions in this workspace"
          case (nil, .remote(let remote)): "No sessions on \(remote)"
          }
      }
      let depth = shelf.expanded ? shelf.depth : 0
      var visible = Array(settled.prefix(depth))
      if let open = settled.dropFirst(depth).first(where: { $0.session == shelf.open }) {
        visible.append(open)
      }
      let more = settled.dropFirst(depth).prefix(shelfBatch).filter { $0.session != shelf.open }.count
      return Listing(
        title: scope.title(originNamed: originNamed),
        scope: scope.reference,
        scopes: menu(on: remotes, sessions: sessions, chosen: scope, originNamed: originNamed),
        searchPrompt: "Search by title",
        active: found == nil ? active : [],
        waiting: reaching(waiting, originNamed: originNamed),
        unreachable: slim,
        withheld: withheld.map {
          WithheldRow(
            remote: FakeCore.fingerprint(of: $0), words: "\(originNamed ? $0 : "Server") [access paused]")
        },
        settledHeading: found == nil && !settled.isEmpty
          ? SettledHeading(
            title: "Settled", count: String(settled.count), label: "Settled, \(settled.count)",
            value: shelf.expanded ? "Expanded" : "Collapsed", expanded: shelf.expanded)
          : nil,
        settled: found == nil ? visible : [],
        showMore: found == nil && shelf.expanded && more > 0 ? "Show \(more) more" : nil,
        found: found,
        empty: empty)
    }

    /// The Workspaces each Remote's Server lists, as the fake's Remotes would list them.
    static let registry: [String: [String]] = [
      "workstation": ["shaman", "dotfiles", "notes"],
      "laptop": ["design-system", "billing-api", "shaman"],
      "homelab": ["home-assistant", "relay-infra"],
    ]

    /// The glyphs of the Icons the fake's Workspaces carry.
    private static let workspaceGlyphs: [String: String] = [
      "shaman": "\u{f06a9}", "dotfiles": "\u{f018d}", "home-assistant": "\u{f04e6}", "design-system": "\u{f03d8}",
    ]

    /// The Workspaces the menu offers of the Remote `remote`: those its Server lists, then any other a Session of it is
    /// in, but never its Sidekick Workspace.
    static func workspaces(on remote: String, sessions: [FakeSession]) -> [String] {
      var offered: [String] = []
      for workspace in (registry[remote] ?? []) + sessions.filter({ $0.remote == remote }).map(\.workspace)
      where workspace != "Sidekick" && !offered.contains(workspace) {
        offered.append(workspace)
      }
      return offered
    }

    /// The menu the listing's title opens, as the core makes it.
    private static func menu(
      on remotes: [String], sessions: [FakeSession], chosen: FakeScope, originNamed: Bool
    ) -> [ScopeSection] {
      func choice(_ scope: FakeScope, _ kind: ScopeKind, _ glyph: String?, _ words: String) -> ScopeChoice {
        ScopeChoice(scope: scope.reference, kind: kind, glyph: glyph, words: words, chosen: scope == chosen)
      }
      let all = ScopeSection(
        header: nil,
        choices: [choice(.allWorkspaces, .allWorkspaces, nil, FakeScope.allWorkspaces.title(originNamed: originNamed))])
      return [all]
        + remotes.map { remote in
          let whole = originNamed ? [choice(.remote(remote), .remote, nil, "All of \(remote)")] : []
          let workspaces = Self.workspaces(on: remote, sessions: sessions).map {
            choice(.workspace(remote, $0), .workspace, workspaceGlyphs[$0], $0)
          }
          return ScopeSection(header: originNamed ? remote : nil, choices: whole + workspaces)
        }
    }

    /// The slim row the core makes for the Remote `remote`, Unreachable as `hint` says, or answering but too far
    /// apart from the phone to work with it until the side `hint` names is updated.
    static func unreachableRow(_ remote: String, hint: UnreachableHint, originNamed: Bool) -> UnreachableRow {
      let named = originNamed ? remote : "the server"
      let sentence = originNamed ? remote : "The server"
      switch hint {
      case .updateApp:
        return UnreachableRow(
          remote: FakeCore.fingerprint(of: remote), words: "Update the app to reach \(named)", tryAgain: "Try again",
          sheet: UnreachableSheet(
            title: "Update the app",
            explanation: "\(sentence) no longer works with an app as old as this one. Update the app, and it works "
              + "again: nothing needs pairing again.",
            hint: hint, openSettings: nil, login: nil, tryAgain: "Try again"))
      case .updateServer:
        return UnreachableRow(
          remote: FakeCore.fingerprint(of: remote), words: "Update Shaman on \(named)", tryAgain: "Try again",
          sheet: UnreachableSheet(
            title: "Update Shaman on \(named)",
            explanation: "\(sentence) runs a Shaman too old to work with this app. Update Shaman there, and it works "
              + "again: nothing needs pairing again.",
            hint: hint, openSettings: nil, login: nil, tryAgain: "Try again"))
      default: break
      }
      let explanation =
        switch hint {
        case .noNetwork: "This phone has no network connection. Shaman tries again as soon as it has one."
        case .localNetwork:
          "Every way to \(named) is on the local network, and local network access may be off for Shaman. Turn it "
            + "on in Settings, then try again."
        case .plain: "No way to \(named) answered. Shaman keeps trying while it is open."
        case .loginNeeded:
          "No way to \(named) answered, and it is reached from anywhere through the relay at relay.example.com, where "
            + "this phone needs to log in. Log in there, then try again."
        case .otherAccount:
          "This phone is logged in at the relay at relay.example.com as hubot (github), and \(named) under another "
            + "account. The relay joins only those logged in under the same account, so log this phone in there as "
            + "the user \(named) is logged in as."
        case .updateApp, .updateServer: ""
        }
      let login: LoginOffer? =
        switch hint {
        case .loginNeeded: LoginOffer(relay: FakeCore.relay, words: "Log in")
        case .otherAccount: LoginOffer(relay: FakeCore.relay, words: "Log in again")
        default: nil
        }
      return UnreachableRow(
        remote: FakeCore.fingerprint(of: remote), words: originNamed ? "\(remote) unreachable" : "Server unreachable",
        tryAgain: "Try again",
        sheet: UnreachableSheet(
          title: originNamed ? "\(remote) is unreachable" : "The server is unreachable", explanation: explanation,
          hint: hint, openSettings: hint == .localNetwork ? "Open Settings" : nil, login: login, tryAgain: "Try again"))
    }

    /// What the core says while the Remotes `unanswered` have yet to answer.
    private static func reaching(_ unanswered: [String], originNamed: Bool) -> String? {
      guard let last = unanswered.last else { return nil }
      guard originNamed else { return "Reaching the server…" }
      let named = unanswered.count == 1 ? last : "\(unanswered.dropLast().joined(separator: ", ")) and \(last)"
      return "Reaching \(named)…"
    }

    private func active(originNamed: Bool, dimmed: Bool, settles: Bool, now: Date) -> ActiveRow {
      let slot: Slot =
        switch standing {
        case .working: .running(words: "Working", since: now.addingTimeInterval(-running))
        case .monitoring: .running(words: "Monitoring", since: now.addingTimeInterval(-running))
        case .needsIntervention: .said(words: reads == .questionnaire ? "Needs an answer" : "Needs approval")
        case .failed: .said(words: "Failed")
        case .done: .said(words: "Done")
        case nil: .moved(at: now.addingTimeInterval(-moved))
        }
      return ActiveRow(
        session: id, place: originNamed ? "\(remote) · \(workspace)" : workspace, glyph: glyph, title: title,
        checkout: checkout, standing: standing, slot: slot, settle: settles ? "Settle" : nil, dimmed: dimmed)
    }

    private func settledRow(dimmed: Bool, unsettles: Bool, now: Date) -> SettledRow {
      SettledRow(
        session: id, glyph: glyph, title: title, ended: now.addingTimeInterval(-moved),
        unsettle: unsettles ? "Unsettle" : nil, dimmed: dimmed)
    }

    private static let branch = "\u{ec6f}"
    private static let worktree = "\u{ec7e}"

    private static func on(_ name: String, linked: Bool = false) -> CheckoutLine {
      CheckoutLine(glyph: linked ? worktree : branch, words: name)
    }

    private static func session(
      _ number: Int, _ remote: String, _ workspace: String, _ title: String, _ glyph: String?,
      _ standing: Standing? = nil, checkout: CheckoutLine? = nil, running: TimeInterval = 0, moved: TimeInterval,
      settled: Bool = false, reads: FakeConversation.Scenario? = nil
    ) -> FakeSession {
      let byStanding: FakeConversation.Scenario =
        switch standing {
        case .working: .working
        case .needsIntervention: .approval
        case .monitoring: .monitoring
        case .failed: .failed
        case .done, nil: .settled
        }
      let read = reads ?? byStanding
      return FakeSession(
        id: "\(remote)-key/\(number)", remote: remote, workspace: workspace, title: title, glyph: glyph,
        checkout: checkout, standing: standing, running: running, moved: moved, settled: settled, reads: read)
    }

    /// What frames this Session's open screen at once, as the core frames it once it has been read, as of `now`:
    /// taking nothing sent where its Origin is `unreachable`, and queuing what is sent while it works on a Provider
    /// that takes no steer, where `steers` is false.
    func frame(originNamed: Bool, unreachable: Bool, steers: Bool = true, now: Date) -> SessionFrame {
      let place = ((originNamed ? [remote] : []) + [workspace] + [checkout?.words].compactMap { $0 })
        .joined(separator: " · ")
      let since = now.addingTimeInterval(-running)
      let bar: Bar? =
        switch standing {
        case .working, .needsIntervention:
          Bar(kind: .working, words: "Working", since: since, watching: nil, stop: "Stop", review: nil)
        case .monitoring:
          Bar(
            kind: .monitoring, words: "Monitoring", since: since, watching: "the nightly backup", stop: "Stop",
            review: nil)
        case .failed, .done, nil: nil
        }
      let line =
        "\(originNamed ? "\(remote) is unreachable" : "The server is unreachable"). Nothing sent goes anywhere until it "
        + "answers."
      return SessionFrame(
        title: title, place: place, tags: [], gone: nil, bar: bar,
        composer: FakeOpenedSession.composer(
          working: bar?.kind == .working, unreachable: unreachable ? line : nil, steers: steers),
        withheld: nil, queued: [], intervention: nil, tree: nil,
        watchControls: .fake, waiting: [], steppedBack: false,
        serverReachable: !unreachable, sessionsReadable: true)
    }

    static let canned: [FakeSession] =
      [
        session(
          1, "workstation", "shaman", "Draw the invite as a QR code in /serve", "\u{f14de}", .working,
          checkout: on("feature/serve-qr", linked: true), running: 252, moved: 5),
        session(
          2, "homelab", "home-assistant", "Upgrade Home Assistant to 2026.11", "\u{f04e6}", .working,
          checkout: on("main"), running: 740, moved: 12),
        session(
          3, "workstation", "shaman", "Relax the exact-version rule for peers", "\u{f0339}", .needsIntervention,
          checkout: on("feature/peer-version-floor", linked: true), moved: 40),
        session(
          4, "laptop", "design-system", "Token colours for the button palette", "\u{f03d8}", .needsIntervention,
          checkout: on("tokens/buttons", linked: true), moved: 610, reads: .approvals),
        session(
          5, "laptop", "billing-api", "Port the invoice rounding fix to v2", "\u{f00e4}", .failed,
          checkout: on("fix/rounding-v2", linked: true), moved: 1_320),
        session(
          6, "homelab", "relay-infra", "Why the nightly backup skipped Tuesday", "\u{f01bc}", .monitoring,
          checkout: on("main"), running: 2_280, moved: 2_280),
        session(
          7, "workstation", "dotfiles", "Tidy zsh startup time", "\u{f018d}", .done, checkout: on("main"), moved: 3_700),
        session(
          8, "workstation", "shaman", "Stop /serve offering link-local addresses", "\u{f06f3}",
          checkout: on("fix/serve-link-local", linked: true), moved: 3 * 3_600, reads: .stopped),
        session(
          9, "workstation", "Sidekick", "Find the workspace that holds the deploy scripts", nil, .failed,
          moved: 5 * 3_600),
        session(
          10, "laptop", "shaman", "Sketch the thin client glossary entry", "\u{f0219}", checkout: on("main"),
          moved: 26 * 3_600),
        session(
          11, "workstation", "shaman", FakeConversation.undeliveredPrompt, nil, .working, checkout: on("main"),
          running: 8, moved: 30 * 3_600, reads: .undelivered),
        // Its Agent only waits on the Subagents it delegated to, which `FakeTree` holds.
        session(
          12, "workstation", "shaman", FakeTree.title, "\u{f0349}", .working,
          checkout: on("fix/session-lock", linked: true),
          running: 190, moved: 20, reads: .delegating),
        session(
          13, "workstation", "shaman", "Run the relay's tests before the release", "\u{f0668}", .needsIntervention,
          checkout: on("release/relay", linked: true), moved: 90, reads: .questionnaire),
      ] + settledHistory

    /// A long history of settled work, so the shelf has more than it opens on.
    private static let settledHistory: [FakeSession] = [
      ("workstation", "shaman", "Drop the /compact hint from the cache warning", "\u{f0a79}"),
      ("workstation", "shaman", "Let a peer withdraw from a pairing", "\u{f033e}"),
      ("homelab", "relay-infra", "Rotate the relay's TLS certificate", "\u{f030b}"),
      ("laptop", "billing-api", "Explain the March invoice discrepancy", nil),
      ("workstation", "shaman", "Move the session picker to semantic command ids", "\u{f0493}"),
      ("laptop", "design-system", "Add a dark variant of the focus ring token", "\u{f03d8}"),
      ("workstation", "shaman", "Pin the toolchain to 1.93", "\u{f05b7}"),
      ("workstation", "dotfiles", "Symlink the new ghostty config", "\u{f0339}"),
      ("homelab", "home-assistant", "Why the Zigbee dongle drops overnight", "\u{f06f3}"),
      ("workstation", "shaman", "Write ADR-0047 on relay compatibility", "\u{f0219}"),
      ("workstation", "shaman", "Name the glyph crate at its call sites", "\u{f03eb}"),
      ("workstation", "dotfiles", "Teach git to sign with the SSH key", "\u{f030b}"),
      ("workstation", "shaman", "Bundle the Symbols Nerd Font", "\u{f03d8}"),
      ("laptop", "shaman", "Measure the listing with several hundred sessions", "\u{f012a}"),
      ("workstation", "shaman", "Rename the release workflow", "\u{f14de}"),
      ("workstation", "shaman", "Trim the TUI's startup", "\u{f018d}"),
      ("workstation", "shaman", "Prune the stale worktrees", "\u{f0a79}"),
    ].enumerated().map { index, canned in
      session(
        100 + index, canned.0, canned.1, canned.2, canned.3, moved: TimeInterval(2 + index) * 86_400, settled: true)
    }
  }

  /// What the fake's listing is narrowed to, by the names of its Remotes and Workspaces, and the plain string it
  /// crosses as, in the core's shape: a Remote known by its key, which the fake's are named for.
  enum FakeScope: Equatable, Sendable {
    case allWorkspaces
    case remote(String)
    case workspace(String, String)

    var reference: String {
      switch self {
      case .allWorkspaces: "all-workspaces"
      case .remote(let remote): "remote/\(remote)-key"
      case .workspace(let remote, let workspace): "workspace/\(remote)-key/\(workspace)"
      }
    }

    /// The scope `reference` names, and every Workspace where it names none.
    init(_ reference: String) {
      let parts = reference.split(separator: "/", maxSplits: 2).map(String.init)
      let remote = parts.count > 1 && parts[1].hasSuffix("-key") ? String(parts[1].dropLast(4)) : nil
      switch (parts.first, remote, parts.count) {
      case ("remote", .some(let remote), 2): self = .remote(remote)
      case ("workspace", .some(let remote), 3): self = .workspace(remote, parts[2])
      default: self = .allWorkspaces
      }
    }

    var remote: String? {
      switch self {
      case .allWorkspaces: nil
      case .remote(let remote), .workspace(let remote, _): remote
      }
    }

    /// The scope as it stands among the Remotes `remotes`: every Workspace where it names one not held, or the one held,
    /// and the whole of its Remote where it names a Workspace that Remote does not offer.
    func within(_ remotes: [String], sessions: [FakeSession]) -> FakeScope {
      guard let remote, remotes.contains(remote) else { return .allWorkspaces }
      let whole: FakeScope = remotes.count == 1 ? .allWorkspaces : .remote(remote)
      switch self {
      case .allWorkspaces, .remote: return whole
      case .workspace(_, let workspace):
        return FakeSession.workspaces(on: remote, sessions: sessions).contains(workspace) ? self : whole
      }
    }

    /// The scope handed back after a cold start as it stands among the Remotes `remotes`: itself, but every Workspace where
    /// it is gone, as where it names a Remote not held or a Workspace its Remote does not offer. The fake's Remotes have
    /// always said what they offer.
    func restored(_ remotes: [String], sessions: [FakeSession]) -> FakeScope {
      guard let remote, remotes.contains(remote) else { return .allWorkspaces }
      if case .workspace(_, let workspace) = self,
        !FakeSession.workspaces(on: remote, sessions: sessions).contains(workspace)
      {
        return .allWorkspaces
      }
      return self
    }

    func holds(_ session: FakeSession) -> Bool {
      switch self {
      case .allWorkspaces: true
      case .remote(let remote): session.remote == remote
      case .workspace(let remote, let workspace): session.remote == remote && session.workspace == workspace
      }
    }

    func reaches(_ remote: String) -> Bool {
      self.remote.map { $0 == remote } ?? true
    }

    func title(originNamed: Bool) -> String {
      switch self {
      case .allWorkspaces: "All workspaces"
      case .remote(let remote): remote
      case .workspace(let remote, let workspace): originNamed ? "\(remote) · \(workspace)" : workspace
      }
    }
  }
#endif
