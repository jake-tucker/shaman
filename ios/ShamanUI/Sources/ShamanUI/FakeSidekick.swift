#if DEBUG
  import Foundation
  import ShamanCore

  /// A fake Sidekick's Session on the workstation and the tree it heads, as the core would make it: headed
  /// "Subagents", as every tree is, the Sidekick's own Session first and then the Subagents it spawned, working first.
  /// A Session it acted on, on the laptop, is listed as a row of its own, as any Session is, and stands in no tree of
  /// the Sidekick's.
  enum FakeSidekick {
    /// The Sidekick's Session.
    static let top = "workstation-key/20"
    static let title = "Plan the week"
    static let prompt = "Plan this week's work across the machines, and start on what can start now."

    /// A Session it acted on, on the laptop.
    static let parser = "laptop-key/22"

    /// How a Subagent the Sidekick spawned stands.
    enum Standing {
      /// It works, having begun this long before the fake opened.
      case working(since: TimeInterval)
      /// It settled, having worked this long.
      case settled(worked: String)
    }

    /// One Subagent the Sidekick spawned.
    struct Subagent {
      let session: String
      let name: String
      let title: String
      let model: String
      let standing: Standing

      /// The instant its time counts up from as of `now`, while it works.
      func since(_ now: Date) -> Date? {
        guard case .working(let since) = standing else { return nil }
        return now.addingTimeInterval(-since)
      }

      /// How long it worked, once it has settled.
      var worked: String? {
        guard case .settled(let worked) = standing else { return nil }
        return worked
      }

      var works: Bool {
        if case .working = standing { true } else { false }
      }

      var tone: Tone { works ? .running : .succeeded }
    }

    /// Its Subagents, in the Subagents Section's order: working first, newest spawn first.
    static let subagents: [Subagent] = [
      Subagent(
        session: "workstation-key/20.2", name: "Planner", title: "Lay out the week's work", model: "sonnet",
        standing: .working(since: 60)),
      Subagent(
        session: "workstation-key/20.1", name: "Scout", title: "Find what each machine is doing", model: "haiku",
        standing: .settled(worked: "41s")),
    ]

    /// How many of its Subagents work.
    private static var working: Int {
      subagents.filter(\.works).count
    }

    /// The Sessions it has a hand in that a listing carries: its own, and the one it acted on.
    static let listed: [FakeSession] = [
      FakeSession(
        id: top, remote: "workstation", workspace: "Sidekick", title: title, glyph: nil, checkout: nil,
        standing: .working, running: 95, moved: 1, settled: false, reads: .settled),
      FakeSession(
        id: parser, remote: "laptop", workspace: "billing-api", title: "Write the parser", glyph: nil,
        checkout: CheckoutLine(glyph: nil, words: "main"), standing: .working, running: 40, moved: 2, settled: false,
        reads: .working),
    ]

    /// Whether `session` is one of its tree: its own Session, or a Subagent it spawned.
    static func holds(_ session: String) -> Bool {
      session == top || subagent(session) != nil
    }

    private static func subagent(_ session: String) -> Subagent? {
      subagents.first { $0.session == session }
    }

    /// The frame of its Subagent `session`, which no listing carries and which takes no Prompt.
    static func frame(of session: String) -> SessionFrame? {
      guard let subagent = subagent(session) else { return nil }
      return SessionFrame(
        title: subagent.title, place: "\(subagent.name) · \(subagent.model)", tags: [], gone: nil, bar: nil,
        composer: nil, withheld: nil,
        queued: [], intervention: nil, tree: button, watchControls: nil, waiting: [], steppedBack: false,
        serverReachable: true, sessionsReadable: true)
    }

    /// The button the tree is opened by.
    static var button: TreeButton {
      TreeButton(
        working: working > 0 ? "\(working)" : nil,
        label: working > 0 ? "\(subagents.count) subagents, \(working) working" : "\(subagents.count) subagents",
        title: "Subagents")
    }

    /// The sheet over `open`, as of `now`.
    static func sheet(for open: String, now: Date = Date()) -> SubagentTree {
      let top = TreeRow(
        id: top, session: top, depth: 0, marker: .running, title: title, place: nil, line: "Claude · opus",
        providerGlyph: FakeProvider.claude, note: nil, dimmed: false, trailing: nil, needsYou: false,
        since: now.addingTimeInterval(-95), open: open == top, stop: nil)
      let rows = subagents.map { subagent in
        TreeRow(
          id: subagent.session, session: subagent.session, depth: 1, marker: subagent.tone, title: subagent.title,
          place: nil, line: "\(subagent.name) · \(subagent.model)", providerGlyph: nil, note: nil, dimmed: false,
          trailing: subagent.worked, needsYou: false, since: subagent.since(now), open: open == subagent.session,
          stop: subagent.works ? "Stop" : nil)
      }
      let count = working > 0 ? "\(subagents.count) · \(working) working" : "\(subagents.count)"
      return SubagentTree(title: "Subagents", count: count, loading: nil, failed: nil, rows: [top] + rows)
    }

    /// The conversation of the Sidekick's Session.
    static let items: [ConversationItem] = [
      FakeConversation.user("open", prompt),
      FakeConversation.card("work", .working, "Planner: lay out the week's work", "\(subagents.count) subagents"),
    ]

    /// The work of the Sidekick's Turn: a row for each Subagent it spawned, which opens its Session.
    static func work() -> TurnWork {
      TurnWork(
        title: "Working",
        items: subagents.map { subagent in
          WorkItem(
            id: "activity:\(subagent.session)",
            kind: .row(
              row: WorkRow(
                glyph: "\u{f167a}", title: subagent.name, titleStyle: .prose, line: subagent.title,
                trailing: subagent.worked, needsYou: false, tone: subagent.tone,
                tap: .session(session: subagent.session))))
        }, empty: nil)
    }
  }
#endif
