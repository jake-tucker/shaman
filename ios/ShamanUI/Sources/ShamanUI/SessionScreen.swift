import ShamanCore
import SwiftUI

///  A Session open, read live as a conversation: the Title over where it stands, the user's Messages as bubbles at the
/// right, the Agent's as Markdown across the width, and each Turn's work behind one card. It appears at once with what
/// the listing knows, a quiet loading mark standing where the conversation will be. At its foot the bar says what the
/// work is doing, with Stop, above the composer, whose send steers a working Turn and whose held send queues; a Prompt
/// queued waits as a dashed bubble at the foot of the conversation. The Session's own Approval presents itself as a
/// half-height sheet, and its Questionnaire as a full-height one, or sat like a laptop on the half below the fold;
/// swiped away, either waits behind the orange bar's "Review". A Subagent's Intervention presents nothing here: the bar
/// turns orange and says who needs the reader, and its "Review" pushes that Subagent's Session, where its sheet
/// presents itself, or, where several wait, opens the tree. An act's failure is a banner over the screen, or over the
/// sheet that asked, but a Session gone, which pops it. A Subagent's Session is named by the Subagent and has no
/// composer. Where the tree the Session belongs to has Subagents, a button in the navigation bar opens it, and choosing
/// an entry there has `stack` show that Session. Where the Aside has room beside it, the tree and what a Turn's card
/// stands for are shown there, which a button in the bar shows and takes down, and the card whose work is on screen
/// there is marked; where it has none, the tree is a sheet, and the work pushed. Sat like a laptop, the conversation
/// ends at the fold with the bar at its foot, and the Aside stands below the fold over the composer, whatever is shown
/// beside. Where the Session's Remote does not let this phone work with it, a line in the composer's place says so, and
/// nothing is offered; and one running above how far the phone's work may says so over its composer, with the one tap
/// that lowers it.
struct SessionScreen: View {
  let model: SessionModel
  /// What is open, which the Session is of, and an entry chosen in its tree is shown on.
  var stack: SessionStack?
  /// The Session an entry of the tree handed back, shown once its sheet has gone.
  @State private var chosen: String?
  @Environment(\.mermaidViewer) private var environmentMermaidViewer
  @Environment(\.visualViewer) private var environmentVisualViewer
  @Environment(\.visualLiveStore) private var environmentVisualLiveStore
  @Environment(\.mermaidActions) private var mermaidActions
  @Environment(\.mermaidStatusStands) private var mermaidStatusStands
  @Environment(\.visualActions) private var visualActions
  @Environment(\.visualStatusStands) private var visualStatusStands

  private var activeMermaidViewer: MermaidViewerCoordinator {
    environmentMermaidViewer ?? stack?.mermaidViewer ?? model.mermaidViewer
  }

  private var activeVisualViewer: VisualViewerCoordinator {
    environmentVisualViewer ?? stack?.visualViewer ?? model.visualViewer
  }

  private var activeVisualLiveStore: VisualLiveStore {
    environmentVisualLiveStore ?? stack?.visualLiveStore ?? model.fallbackVisualLiveStore
  }

  var body: some View {
    ConversationView(
      model: model, turnInAside: { stack?.turnInAside(of: model) }, push: { pushed in stack?.lead(to: pushed) },
      mermaidViewer: activeMermaidViewer, visualViewer: activeVisualViewer, visualLiveStore: activeVisualLiveStore,
      mermaidActions: mermaidActions,
      mermaidStatusStands: mermaidStatusStands,
      visualActions: visualActions,
      visualStatusStands: visualStatusStands
    )
    .composerFoot(
      model.frame.flatMap { $0.bar == nil && $0.composer == nil && $0.withheld == nil ? nil : $0 }, pose: stack?.pose
    ) { frame in
      if let line = frame.composer?.unreachable {
        UnreachableLine(line: line)
      }
      if let bar = frame.bar {
        BarView(bar: bar, stopping: model.stopping) {
          Task { await model.stop() }
        } review: {
          review($0)
        }
        .readingSides()
      }
      if let above = frame.composer?.aboveCeiling {
        CeilingBannerView(banner: above, lowering: model.lowering) {
          Task { await model.lowerPosture() }
        }
        .readingSides()
      }
    } field: { frame in
      if let composer = frame.composer {
        ComposerView(composer: composer, model: model)
          .readingSides()
      } else if let withheld = frame.withheld {
        WithheldLine(words: withheld)
          .accessibilityIdentifier("session.withheld")
          .readingSides()
      }
    } below: {
      if let stack {
        AsideScreen(stack: stack, session: model)
      }
    }
    .safeAreaInset(edge: .top) {
      // Each sheet shows its own banner.
      if let banner = model.banner, model.presented == nil, !model.showingTree, !model.showingWatches {
        // On a ground of its own, so the conversation scrolling beneath does not show through.
        Banner(text: banner)
          .padding(.vertical, 4)
          .background(Color(.systemBackground))
          .onTapGesture { model.dismissBanner() }
          .accessibilityAddTraits(.isButton)
          .accessibilityHint("Dismisses this")
      }
    }
    .noticeBanner(covered: model.presented != nil || model.showingTree || model.showingWatches)
    .onChange(of: model.popped) {
      if model.popped {
        stack?.leave(model.route)
      }
    }
    .overlay {
      if let gone = model.frame?.gone {
        ContentUnavailableView {
          Label {
            Text(verbatim: gone)
              .accessibilityIdentifier("session.gone")
          } icon: {
            Image(systemName: "questionmark.bubble")
          }
        }
        .background(Color(.systemBackground))
      }
    }
    .navigationBarTitleDisplayMode(.inline)
    .toolbar {
      ToolbarItem(placement: .principal) {
        SessionHeader(frame: model.frame)
      }
      if let tree = model.frame?.tree {
        ToolbarItem(placement: .topBarTrailing) {
          TreeButtonView(button: tree) { showTree() }
        }
        .visibilityPriority(.high)
      }
      if model.frame?.watchControls != nil {
        ToolbarItem(placement: .topBarTrailing) {
          Button("Watches", systemImage: "eye") { model.showingWatches = true }
            .accessibilityIdentifier("session.watches")
        }
      }
      if let aside = stack?.aside, aside.hasRoom {
        ToolbarItem(placement: .topBarTrailing) {
          AsideButton(aside: aside)
        }
      }
    }
    // Presented by the frame alone: SwiftUI clears the item only when the reader swipes the sheet away, which
    // dismisses what was pending; the core taking it away, once it is answered, clears nothing.
    .sheet(
      item: Binding(
        get: { model.presented },
        set: { presented in
          if presented == nil, model.presented != nil {
            model.dismissInterventions()
          }
        })
    ) { presented in
      switch presented.intervention {
      case .approval(let approval):
        ApprovalSheet(approval: approval, model: model)
      case .questionnaire(let questionnaire):
        QuestionnaireSheet(questionnaire: questionnaire, model: model, pose: stack?.pose)
      }
    }
    .sheet(
      isPresented: Bindable(model).showingTree,
      onDismiss: {
        if let chosen {
          self.chosen = nil
          stack?.show(chosen, over: model.route)
        }
      },
      content: {
        TreeSheet(model: model) { session in
          chosen = session
          model.showingTree = false
        }
      }
    )
    .sheet(isPresented: Bindable(model).showingWatches, onDismiss: model.dismissWatches) {
      WatchesSheet(model: model)
    }
    .onChange(of: model.frame?.watchControls == nil || model.presented != nil) { _, unavailable in
      if unavailable { model.showingWatches = false }
    }
    .fullScreenCover(
      item: Binding(
        get: { environmentMermaidViewer == nil && stack == nil ? model.mermaidViewer.presented : nil },
        set: { value in
          if value == nil {
            model.mermaidViewer.dismiss()
          }
        }),
      onDismiss: { model.mermaidViewer.handleCoverDismissed() }
    ) { presentation in
      MermaidViewerScreen(presentation: presentation) {
        model.mermaidViewer.dismiss()
      }
      .environment(\.mermaidActions, mermaidActions)
      .environment(\.mermaidStatusStands, mermaidStatusStands)
    }
    .fullScreenCover(
      item: Binding(
        get: { environmentVisualViewer == nil && stack == nil ? model.visualViewer.presented : nil },
        set: { value in
          if value == nil {
            model.visualViewer.dismiss()
          }
        }),
      onDismiss: { model.visualViewer.handleCoverDismissed() }
    ) { presentation in
      VisualViewerScreen(presentation: presentation) {
        model.visualViewer.dismiss()
      }
      .environment(\.visualLiveStore, activeVisualLiveStore)
      .environment(\.visualActions, visualActions)
      .environment(\.visualStatusStands, visualStatusStands)
    }
    .task { await model.follow() }
    .onChange(of: model.frame?.serverReachable) { was, now in
      if was != true && now == true {
        activeVisualLiveStore.retryFailures(forSession: model.session)
      }
    }
    .onChange(of: model.frame?.sessionsReadable) { was, now in
      if was != true && now == true {
        activeVisualLiveStore.retryFailures(forSession: model.session)
      }
    }
  }

  /// Follows the bar's "Review" where it leads.
  private func review(_ opens: ReviewOpens) {
    if let stack {
      if stack.review(opens, over: model.route) {
        showTree()
      }
    } else if opens == .interventions {
      model.review()
    }
  }

  /// Shows the tree the Session belongs to: in the Aside, where it takes it, and as a sheet where it does not.
  private func showTree() {
    guard stack?.showTree() != true else { return }
    model.showingTree = true
  }
}

/// The conversation, opening at its foot and following it as it grows while the reader stands there, in
/// `ConversationList`, which says why it is not a SwiftUI stack. Until there are rows, the loading mark, or why the
/// Session cannot be read, stands centred where they will be.
private struct ConversationView: View {
  let model: SessionModel
  /// The Turn whose work the Aside is on screen at, as its card names it.
  let turnInAside: () -> String?
  /// Pushes what a row leads to over the Session's screen.
  let push: (Pushed) -> Void
  let mermaidViewer: MermaidViewerCoordinator
  let visualViewer: VisualViewerCoordinator
  let visualLiveStore: VisualLiveStore
  let mermaidActions: MermaidActionHandlers
  let mermaidStatusStands: Duration
  let visualActions: VisualActionHandlers
  let visualStatusStands: Duration

  var body: some View {
    let rows =
      model.conversation.rows.map(ConversationRow.item) + (model.frame?.queued ?? []).map(ConversationRow.queued)
    // Read here, for the rows are drawn later, as the list draws each.
    let model = model
    let turnInAside = turnInAside
    let push = push
    let mermaidViewer = mermaidViewer
    let visualViewer = visualViewer
    let visualLiveStore = visualLiveStore
    let mermaidActions = mermaidActions
    let mermaidStatusStands = mermaidStatusStands
    let visualActions = visualActions
    let visualStatusStands = visualStatusStands
    GeometryReader { column in
      ConversationList(rows: rows, sent: model.sent, margins: column.readingMargins) { row in
        switch row {
        case .item(let item):
          ItemView(item: item, route: model.route, model: model, turnInAside: turnInAside, push: push)
            .environment(\.mermaidViewer, mermaidViewer)
            .environment(\.visualViewer, visualViewer)
            .environment(\.visualLiveStore, visualLiveStore)
            .environment(\.mermaidActions, mermaidActions)
            .environment(\.mermaidStatusStands, mermaidStatusStands)
            .environment(\.visualActions, visualActions)
            .environment(\.visualStatusStands, visualStatusStands)
        case .queued(let queued):
          QueuedBubble(queued: queued, model: model)
        }
      }
      // Beneath the navigation bar, which the list insets itself for; above the foot, which keeps the room it needs.
      .ignoresSafeArea(.container, edges: .top)
    }
    .overlay {
      ForEach(model.conversation.marks, id: \.id) { mark in
        ItemView(item: mark, route: model.route, model: model, turnInAside: turnInAside, push: push)
      }
    }
  }
}

/// An Approval the open Session presents: what it asks, as the TUI's panel names it, over the four Decisions,
/// "Decline" and "Accept once" large and the other two beneath. Half height, on an opaque ground. Its Decisions take
/// no tap for a moment after it appears, so a reader mid-tap cannot decide by accident, and a Decision tapped dims it
/// until the Server answers.
private struct ApprovalSheet: View {
  let approval: PendingApproval
  let model: SessionModel
  @Environment(\.interventionArming) private var arming
  @State private var armed = false

  var body: some View {
    let deciding = model.deciding.contains(approval.reference)
    VStack(spacing: 12) {
      Text(verbatim: approval.title)
        .font(.headline)
        .padding(.top, 20)
        .accessibilityAddTraits(.isHeader)
        .accessibilityIdentifier("approval.title")
      if let banner = model.banner {
        Banner(text: banner)
          .onTapGesture { model.dismissBanner() }
          .accessibilityAddTraits(.isButton)
          .accessibilityHint("Dismisses this")
      }
      ScrollView {
        VStack(alignment: .leading, spacing: 10) {
          ForEach(Array(approval.facts.enumerated()), id: \.offset) { _, fact in
            FactView(fact: fact)
          }
          ForEach(Array(approval.sections.enumerated()), id: \.offset) { _, section in
            SectionView(section: section)
          }
          if let note = approval.note {
            Label {
              Text(verbatim: note)
            } icon: {
              Image(systemName: "exclamationmark.triangle")
            }
            .font(.footnote)
            .foregroundStyle(.orange)
            .accessibilityIdentifier("approval.note")
          }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 20)
      }
      VStack(spacing: 10) {
        HStack(spacing: 10) {
          ForEach(approval.large, id: \.decision) { offer in
            DecisionButton(offer: offer, large: true) { decide(offer) }
          }
        }
        .controlSize(.large)
        HStack {
          ForEach(Array(approval.beneath.enumerated()), id: \.element.decision) { index, offer in
            if index > 0 {
              Spacer()
            }
            DecisionButton(offer: offer, large: false) { decide(offer) }
          }
        }
        .font(.subheadline)
      }
      .padding(.horizontal, 20)
      .padding(.bottom, 12)
      .disabled(!armed || deciding)
    }
    .opacity(deciding ? 0.5 : 1)
    .overlay {
      if deciding {
        ProgressView()
          .accessibilityIdentifier("approval.deciding")
      }
    }
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier("approval.sheet")
    .presentationDetents([.medium, .large])
    .presentationDragIndicator(.visible)
    .presentationBackground(Color(.systemBackground))
    .interactiveDismissDisabled(deciding)
    // It has nothing to put in a bar down its side, which would only narrow it.
    .toolbarVerticalBehavior(.disabled)
    .task(id: approval.reference) {
      armed = false
      try? await Task.sleep(for: arming)
      armed = !Task.isCancelled
    }
  }

  private func decide(_ offer: DecisionOffer) {
    Task { await model.decide(approval.reference, offer.decision) }
  }
}

/// One Decision a sheet offers: large and filled for "Accept once", large for "Decline", and plain beneath them for
/// the other two, "Decline and interrupt" in red.
private struct DecisionButton: View {
  let offer: DecisionOffer
  let large: Bool
  let action: () -> Void

  var body: some View {
    Group {
      if large && offer.decision == .acceptOnce {
        Button(action: action) { label }.buttonStyle(.borderedProminent)
      } else if large {
        Button(action: action) { label }.buttonStyle(.bordered)
      } else {
        Button(role: offer.decision == .declineAndInterrupt ? .destructive : nil, action: action) { label }
      }
    }
    .accessibilityIdentifier("approval.\(Self.name(offer.decision))")
  }

  private var label: some View {
    Text(verbatim: offer.label)
      .frame(maxWidth: large ? .infinity : nil)
  }

  private static func name(_ decision: DecisionKind) -> String {
    switch decision {
    case .acceptOnce: "acceptOnce"
    case .acceptForSession: "acceptForSession"
    case .decline: "decline"
    case .declineAndInterrupt: "declineAndInterrupt"
    }
  }
}

/// One labelled fact of what an Approval asks: monospace where it is a command, a path or a name, and wrapping.
private struct FactView: View {
  let fact: Fact

  var body: some View {
    VStack(alignment: .leading, spacing: 2) {
      Text(verbatim: fact.label)
        .font(.caption2)
        .foregroundStyle(.secondary)
      Text(verbatim: fact.value)
        .font(fact.style == .monospace ? .callout.monospaced() : .callout)
        .textSelection(.enabled)
    }
    .accessibilityElement(children: .combine)
    .accessibilityIdentifier("approval.fact")
  }
}

/// A body too long to be a fact: monospace keeps its lines and scrolls sideways; prose wraps.
private struct SectionView: View {
  let section: DetailSection

  var body: some View {
    VStack(alignment: .leading, spacing: 2) {
      if let heading = section.heading {
        Text(verbatim: heading)
          .font(.caption2)
          .foregroundStyle(.secondary)
      }
      switch section.style {
      case .monospace:
        ScrollView(.horizontal) {
          Text(verbatim: section.body)
            .font(.footnote.monospaced())
            .fixedSize()
            .textSelection(.enabled)
            .padding(8)
        }
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 8))
      case .prose:
        Text(verbatim: section.body)
          .font(.footnote)
          .foregroundStyle(.secondary)
      }
    }
    .accessibilityElement(children: .combine)
    .accessibilityIdentifier("approval.section")
  }
}

extension EnvironmentValues {
  /// How long an Intervention presented takes no tap for, so a reader mid-tap cannot decide by accident.
  @Entry public var interventionArming: Duration = .milliseconds(600)
}

/// The Intervention the frame presents, as a sheet's item: the same one for as long as it is the same.
struct Presented: Identifiable, Equatable {
  let intervention: Intervention

  var id: String {
    switch intervention {
    case .approval(let approval): "approval:\(approval.reference)"
    case .questionnaire(let questionnaire): "questionnaire:\(questionnaire.reference)"
    }
  }
}

extension Intervention {
  /// The reference the core hands it under, and is handed it back by.
  var reference: String {
    switch self {
    case .approval(let approval): approval.reference
    case .questionnaire(let questionnaire): questionnaire.reference
    }
  }
}

/// The Title over "origin · workspace · branch", with what the Session's Remote limits this phone to beside that.
private struct SessionHeader: View {
  let frame: SessionFrame?

  var body: some View {
    VStack(spacing: 1) {
      Text(verbatim: frame?.title ?? "")
        .font(.headline)
        .lineLimit(1)
        .accessibilityIdentifier("session.title")
      HStack(spacing: 4) {
        if let place = frame?.place, !place.isEmpty {
          Text(verbatim: place)
            .font(.caption)
            .foregroundStyle(.secondary)
            .lineLimit(1)
            .truncationMode(.middle)
            .accessibilityIdentifier("session.place")
        }
        ForEach(frame?.tags ?? [], id: \.self) { tag in
          AccessTag(words: tag)
            .accessibilityIdentifier("session.tag")
        }
      }
    }
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier("session.header")
  }
}

/// One item of the conversation, drawn as what it is: a Turn's card and a Compaction with more behind it `push` what
/// they hold, over the Session `route` pushed or in the Aside, the card of the Turn whose work `turnInAside` says is
/// there wearing a selected look, and a refused beginning offers to ask again through `model`.
private struct ItemView: View {
  let item: ConversationItem
  let route: SessionRoute
  let model: SessionModel
  let turnInAside: () -> String?
  let push: (Pushed) -> Void
  @Environment(\.visualViewer) private var visualViewer

  var body: some View {
    switch item.kind {
    case .unread(let words, let withheld):
      // Centred over what the conversation will fill, once it can be read.
      VStack(spacing: 12) {
        Image(systemName: withheld ? "lock" : "arrow.down.app")
          .font(.largeTitle)
          .accessibilityHidden(true)
        Text(verbatim: words)
          .multilineTextAlignment(.center)
          .accessibilityIdentifier("session.unread")
      }
      .foregroundStyle(.secondary)
      .padding(.horizontal, 32)
    case .loading(let words):
      // Centred over what the conversation will fill.
      ProgressView()
        .controlSize(.regular)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Text(verbatim: words))
        .accessibilityIdentifier("session.loading")
    case .userMessage(let text, let note, let sending):
      UserBubble(text: text, note: note, sending: sending)
    case .delegation(let text, let from):
      DelegationBubble(text: text, from: from)
    case .agentBlock(let message, let kind, _, let markdown, let agentModel, let diagram):
      AgentBlockView(
        kind: kind, markdown: markdown, model: agentModel, diagram: diagram, diagramID: item.id,
        resolveMarkdown: { model.messageMarkdown(for: message) }, mermaidToggles: model.mermaidToggles,
        onOpenVisual: { visualID in
          model.openVisual(id: visualID, using: visualViewer ?? model.visualViewer)
        })
    case .turn(let card):
      // The card leads to the Turn's work.
      let marked = turnInAside() == card.work
      Button {
        push(.work(route, turn: card.work))
      } label: {
        TurnCardView(card: card, marked: marked)
      }
      .buttonStyle(.plain)
      .accessibilityAddTraits(marked ? .isSelected : [])
      .accessibilityIdentifier("session.turn")
    case .error(let text):
      Label {
        Text(verbatim: text)
      } icon: {
        Image(systemName: "exclamationmark.triangle.fill")
      }
      .font(.footnote)
      .foregroundStyle(.red)
      .padding(10)
      .frame(maxWidth: .infinity, alignment: .leading)
      .background(Color.red.opacity(0.1), in: RoundedRectangle(cornerRadius: 12))
      .accessibilityElement(children: .combine)
      .accessibilityIdentifier("session.error")
    case .refused(let words, let mayHaveBegun, let tryAgain):
      RefusedRow(words: words, mayHaveBegun: mayHaveBegun, tryAgain: tryAgain, model: model)
    case .compaction(let words, let tone, let detail):
      let compaction = Label {
        Text(verbatim: words)
      } icon: {
        CompactionSymbol(tone: tone)
      }
      .font(.footnote)
      .foregroundStyle(.secondary)
      if let detail {
        // What it was asked to keep, and what it left, stand behind it.
        Button {
          push(.detail(route, activity: detail))
        } label: {
          HStack {
            compaction
            Image(systemName: "chevron.right")
              .font(.caption2)
              .foregroundStyle(.tertiary)
              .accessibilityHidden(true)
          }
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("session.compaction")
      } else {
        compaction
          .accessibilityElement(children: .combine)
          .accessibilityIdentifier("session.compaction")
      }
    case .visual(let preview, _, let agentModel):
      VisualPreviewCard(
        preview: preview,
        originID: item.id,
        stillStore: model.visualStills,
        model: agentModel,
        sessionKey: model.session,
        bundleFetcher: model.visualBundleFetcher,
        exportFetcher: model.visualExportFetcher)
    }
  }
}

/// Where the work of a Session being begun would be, once its Server refused it, in red, or never answered so that
/// it may have begun, in orange: what is known, and "Try again", which asks again with the same Prompt, but where the
/// Server does not let this phone begin it.
private struct RefusedRow: View {
  let words: String
  let mayHaveBegun: Bool
  let tryAgain: String?
  let model: SessionModel

  var body: some View {
    let tint: Color = mayHaveBegun ? .orange : .red
    VStack(alignment: .leading, spacing: 10) {
      Label {
        Text(verbatim: words)
          .accessibilityIdentifier("session.refusedWords")
      } icon: {
        Image(systemName: mayHaveBegun ? "questionmark.circle.fill" : "exclamationmark.triangle.fill")
      }
      .foregroundStyle(tint)
      if let tryAgain {
        Button {
          Task { await model.tryAgain() }
        } label: {
          Text(verbatim: tryAgain)
        }
        .buttonStyle(.bordered)
        .controlSize(.small)
        .disabled(model.retrying)
        .accessibilityIdentifier("session.tryAgain")
      }
    }
    .font(.footnote)
    .padding(10)
    .frame(maxWidth: .infinity, alignment: .leading)
    .background(tint.opacity(0.1), in: RoundedRectangle(cornerRadius: 12))
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier(mayHaveBegun ? "session.mayHaveBegun" : "session.refused")
  }
}

/// What the user said, at the right: faded, with a clock beside it, while it is a Prompt this phone is sending.
private struct UserBubble: View {
  let text: String
  let note: String?
  let sending: Bool

  var body: some View {
    VStack(alignment: .trailing, spacing: 3) {
      HStack(alignment: .bottom, spacing: 6) {
        if sending {
          Image(systemName: "clock")
            .font(.caption)
            .foregroundStyle(.secondary)
            .accessibilityHidden(true)
        }
        Text(verbatim: text)
          .padding(.horizontal, 13)
          .padding(.vertical, 9)
          .foregroundStyle(.white)
          .background(Color.accentColor, in: RoundedRectangle(cornerRadius: 18))
          .opacity(sending ? 0.6 : 1)
      }
      if let note {
        Label {
          Text(verbatim: note)
        } icon: {
          Image(systemName: "paperclip")
        }
        .font(.caption)
        .foregroundStyle(.secondary)
      }
    }
    .frame(maxWidth: .infinity, alignment: .trailing)
    .padding(.leading, 44)
    .accessibilityElement(children: .combine)
    .accessibilityIdentifier(sending ? "session.sendingMessage" : "session.userMessage")
  }
}

/// A Prompt queued for after the working Turn, waiting at the foot as a dashed bubble, with the acts that deliver it
/// now and withdraw it.
private struct QueuedBubble: View {
  let queued: QueuedPrompt
  let model: SessionModel

  var body: some View {
    let busy = model.acting.contains(queued.prompt)
    VStack(alignment: .trailing, spacing: 4) {
      Text(verbatim: queued.text)
        .padding(.horizontal, 13)
        .padding(.vertical, 9)
        .foregroundStyle(.secondary)
        .overlay(
          RoundedRectangle(cornerRadius: 18)
            .strokeBorder(.tint, style: StrokeStyle(lineWidth: 1, dash: [4, 3]))
        )
        .accessibilityIdentifier("session.queuedText")
      if let note = queued.note {
        Text(verbatim: note)
          .font(.caption)
          .foregroundStyle(.secondary)
      }
      HStack(spacing: 12) {
        Text(verbatim: queued.label)
          .foregroundStyle(.secondary)
        if let steerNow = queued.steerNow {
          Button {
            Task { await model.steerNow(queued.prompt) }
          } label: {
            Text(verbatim: steerNow)
          }
          .accessibilityIdentifier("session.steerNow")
        }
        if let cancel = queued.cancel {
          Button {
            Task { await model.cancelQueued(queued.prompt) }
          } label: {
            Text(verbatim: cancel)
          }
          .accessibilityIdentifier("session.cancelQueued")
        }
      }
      .font(.caption)
      .disabled(busy)
      .opacity(busy ? 0.5 : 1)
    }
    .frame(maxWidth: .infinity, alignment: .trailing)
    .padding(.leading, 44)
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier("session.queued")
  }
}

/// The line an Unreachable Origin leaves, at the foot of an open Session: Unreachable, or across a gap only updating one
/// side bridges. The core's words say which.
private struct UnreachableLine: View {
  let line: String

  var body: some View {
    Label {
      Text(verbatim: line)
    } icon: {
      Image(systemName: "exclamationmark.circle")
    }
    .font(.caption)
    .foregroundStyle(.secondary)
    .frame(maxWidth: .infinity, alignment: .leading)
    .accessibilityElement(children: .combine)
    .accessibilityIdentifier("session.unreachable")
    .readingSides()
  }
}

/// The bar above the composer: what the work is doing and for how long, what a Monitoring Session waits on, and Stop,
/// which takes one tap; or, orange, that an Intervention waits out of sight, its own or a Subagent's, with "Review" to
/// lead to it.
private struct BarView: View {
  let bar: Bar
  let stopping: Bool
  let stop: () -> Void
  let review: (ReviewOpens) -> Void

  var body: some View {
    let tint: Color =
      switch bar.kind {
      case .working: .blue
      case .monitoring: .teal
      case .waiting: .orange
      }
    HStack(spacing: 8) {
      if bar.kind == .waiting {
        Image(systemName: "hand.raised.fill")
          .foregroundStyle(.orange)
          .accessibilityHidden(true)
      } else {
        ProgressView()
          .controlSize(.mini)
          .accessibilityHidden(true)
      }
      // A Subagent's name may run to any length: the words give way, cut in the middle so what it waits on or needs
      // still shows, before Review and Stop do, and before what a Monitoring Session waits on takes any room.
      Text(verbatim: bar.words)
        .fontWeight(.medium)
        .lineLimit(1)
        .truncationMode(.middle)
        .layoutPriority(1)
        .accessibilityIdentifier("session.barWords")
      if let since = bar.since {
        TimelineView(.periodic(from: .now, by: 1)) { context in
          Text(verbatim: RunningTime.working(since: since, now: context.date))
            .monospacedDigit()
            .foregroundStyle(.secondary)
            .fixedSize()
        }
        .fixedSize()
      }
      // What a Monitoring Session waits on takes whatever width is left.
      Group {
        if let watching = bar.watching {
          Text(verbatim: watching)
            .foregroundStyle(.secondary)
            .lineLimit(1)
            .truncationMode(.tail)
        } else {
          Color.clear.frame(height: 0)
        }
      }
      .frame(maxWidth: .infinity, alignment: .leading)
      if let offered = bar.review {
        Button {
          review(offered.opens)
        } label: {
          Text(verbatim: offered.label)
        }
        .buttonStyle(.borderedProminent)
        .tint(.orange)
        .fixedSize()
        .accessibilityIdentifier("session.review")
      }
      // A Subagent that cannot be stopped alone offers no Stop, and nothing says why.
      if let label = bar.stop {
        Button(action: stop) {
          Label {
            Text(verbatim: label)
          } icon: {
            Image(systemName: "stop.fill")
          }
        }
        .buttonStyle(.bordered)
        .tint(.red)
        .fixedSize()
        .disabled(stopping)
        .accessibilityIdentifier("session.stop")
      }
    }
    .font(.footnote)
    .controlSize(.small)
    .padding(.leading, 12)
    .padding(.trailing, 6)
    .padding(.vertical, 6)
    .background(tint.opacity(0.12), in: Capsule())
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier("session.bar")
  }
}

/// Why nothing is sent to a Session running above how far this phone's work may, and the one tap that lowers it, which
/// asks nothing first.
private struct CeilingBannerView: View {
  let banner: CeilingBanner
  let lowering: Bool
  let lower: () -> Void

  var body: some View {
    VStack(alignment: .leading, spacing: 8) {
      Label {
        Text(verbatim: banner.words)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier("session.aboveCeilingWords")
      } icon: {
        Image(systemName: "exclamationmark.shield")
          .foregroundStyle(.orange)
      }
      if let label = banner.lower {
        Button(action: lower) {
          Text(verbatim: label)
        }
        .buttonStyle(.bordered)
        .controlSize(.small)
        .tint(.orange)
        .disabled(lowering)
        .accessibilityIdentifier("session.lowerPosture")
      }
    }
    .font(.footnote)
    .padding(10)
    .frame(maxWidth: .infinity, alignment: .leading)
    .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 12))
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier("session.aboveCeiling")
  }
}

/// The composer: the field, and send, which steers a working Turn and, held, offers to queue for after it. The note a
/// send never answered leaves stands beneath, and so does what the core refused of the input.
private struct ComposerView: View {
  let composer: Composer
  @Bindable var model: SessionModel

  var body: some View {
    let empty = model.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    VStack(alignment: .leading, spacing: 4) {
      HStack(alignment: .bottom, spacing: 8) {
        TextField(text: $model.text, axis: .vertical) {
          Text(verbatim: composer.placeholder)
        }
        .lineLimit(1...6)
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 20))
        .accessibilityIdentifier("session.composer")
        if let queue = composer.queue {
          Menu {
            Button {
              Task { await model.queue() }
            } label: {
              Label {
                Text(verbatim: queue)
              } icon: {
                Image(systemName: "clock")
              }
            }
          } label: {
            SendSymbol()
          } primaryAction: {
            Task { await model.send() }
          }
          .disabled(empty || !composer.canSend)
          .accessibilityLabel(Text("Send"))
          .accessibilityIdentifier("session.send")
        } else {
          Button {
            Task { await model.send() }
          } label: {
            SendSymbol()
          }
          .disabled(empty || !composer.canSend)
          .accessibilityLabel(Text("Send"))
          .accessibilityIdentifier("session.send")
        }
      }
      if let note = composer.note {
        Text(verbatim: note)
          .font(.caption)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier("session.note")
      }
      if let invalid = model.invalid {
        Text(verbatim: invalid)
          .font(.caption)
          .foregroundStyle(.red)
          .accessibilityIdentifier("session.invalid")
      }
    }
    .disabled(composer.unreachable != nil)
  }
}

private struct SendSymbol: View {
  var body: some View {
    Image(systemName: "arrow.up.circle.fill")
      .font(.system(size: 32))
  }
}

/// What a delegating Agent asked of a Subagent, at the left, naming who sent it.
private struct DelegationBubble: View {
  let text: String
  let from: String

  var body: some View {
    VStack(alignment: .leading, spacing: 3) {
      Text(verbatim: from)
        .font(.caption)
        .foregroundStyle(.secondary)
      Text(verbatim: text)
        .padding(.horizontal, 13)
        .padding(.vertical, 9)
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 18))
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .padding(.trailing, 44)
    .accessibilityElement(children: .combine)
    .accessibilityIdentifier("session.delegation")
  }
}

/// The card a Turn's work stands behind: how it settled and how long it took, or what runs now, over its count. It is
/// `marked` while that work is what the Aside shows.
private struct TurnCardView: View {
  let card: TurnCard
  let marked: Bool

  var body: some View {
    HStack(spacing: 10) {
      Group {
        switch card.outcome {
        case .working:
          ProgressView().controlSize(.small)
        case .waiting:
          Image(systemName: "hand.raised.fill").foregroundStyle(.orange)
        case .worked:
          Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
        case .stopped:
          Image(systemName: "stop.circle.fill").foregroundStyle(.yellow)
        case .failed:
          Image(systemName: "xmark.circle.fill").foregroundStyle(.red)
        }
      }
      .frame(width: 22)
      .accessibilityHidden(true)
      VStack(alignment: .leading, spacing: 2) {
        Text(verbatim: card.line)
          .font(.subheadline.weight(.medium))
          .lineLimit(1)
        if let count = card.count {
          Text(verbatim: count)
            .font(.caption)
            .foregroundStyle(.secondary)
        }
      }
      Spacer(minLength: 0)
      Image(systemName: "chevron.right")
        .font(.caption)
        .foregroundStyle(.tertiary)
        .accessibilityHidden(true)
    }
    .contentShape(RoundedRectangle(cornerRadius: 12))
    .padding(.horizontal, 12)
    .padding(.vertical, 10)
    .asideMark(marked, over: Color(.secondarySystemBackground), cornerRadius: 12)
    .padding(.trailing, 24)
    .accessibilityElement(children: .combine)
  }
}

/// The symbol a Compaction standing as `tone` is led by.
private struct CompactionSymbol: View {
  let tone: Tone

  var body: some View {
    switch tone {
    case .running: ProgressView().controlSize(.mini)
    case .succeeded, .quiet: Image(systemName: "rectangle.compress.vertical")
    case .waiting: Image(systemName: "hand.raised").foregroundStyle(.orange)
    case .failed: Image(systemName: "exclamationmark.triangle").foregroundStyle(.red)
    case .stopped: Image(systemName: "stop.circle").foregroundStyle(.yellow)
    case .unknown: Image(systemName: "questionmark.circle")
    }
  }
}

/// An open Session's conversation as Swift holds it: each item by its id, in the order the core last said. Swift's
/// part is no more than replacing an item by its id; the core folds everything else.
struct Conversation: Equatable {
  private var items: [String: ConversationItem] = [:]
  private var order: [String] = []

  /// The items in the order they stand.
  var shown: [ConversationItem] {
    order.compactMap { items[$0] }
  }

  /// The items the conversation scrolls through, in the order they stand: all but a mark.
  var rows: [ConversationItem] {
    shown.filter { !$0.isMark }
  }

  /// The loading mark, or why the Session cannot be read, which stands over the conversation rather than in it.
  var marks: [ConversationItem] {
    shown.filter(\.isMark)
  }

  /// Whether the Session has been read: it holds items, and no loading mark, nor why it cannot be read, stands among
  /// them.
  var read: Bool {
    !order.isEmpty && !shown.contains(where: \.isMark)
  }

  /// The latest Turn, as its card names it; none where there is no Turn.
  var latestTurn: String? {
    order.lazy.reversed().compactMap { id -> String? in
      guard case .turn(let card) = items[id]?.kind else { return nil }
      return card.work
    }.first
  }

  /// Takes `change` in: the conversation whole, or the items that changed and the order every item stands in now.
  mutating func take(_ change: ConversationChange) {
    switch change {
    case .whole(let whole):
      items = Dictionary(whole.map { ($0.id, $0) }, uniquingKeysWith: { _, last in last })
      order = whole.map(\.id)
    case .changed(let changed, let newOrder):
      for item in changed {
        items[item.id] = item
      }
      order = newOrder
      let standing = Set(newOrder)
      items = items.filter { standing.contains($0.key) }
    }
  }
}

extension ConversationItem {
  /// Whether it is a mark standing in for the conversation: the loading mark, or why it cannot be read.
  var isMark: Bool {
    switch kind {
    case .loading, .unread: true
    default: false
    }
  }
}

/// What a pushed Session holds while it is open, and its acts: what a failure of one says goes in a banner, beside
/// the input where the core refused the input, and where the Session is gone the screen pops.
@MainActor @Observable
final class SessionModel {
  /// The screen it was pushed as, which what it pushes is pushed over.
  let route: SessionRoute
  /// The Session, as the core hands it back: the reference the row it was opened from handed over, or the one the
  /// core chose for a Session begun from the Landing.
  let session: String
  private let core: any WindowCore
  private let opened: any OpenedSession
  private(set) var frame: SessionFrame?
  private(set) var conversation = Conversation()
  /// Per-diagram drawing/source toggle state for Mermaid fences in this Session, kept outside cell state so it
  /// survives recycling in `ConversationList`.
  let mermaidToggles = MermaidToggleStore()
  /// Fallback Mermaid viewer coordinator used when `SessionScreen` is hosted standalone without `ColumnsScreen`.
  let mermaidViewer = MermaidViewerCoordinator()
  /// Bounded loader and cache for published visual still previews in this Session, fetched through `OpenedSession`.
  let visualStills: VisualStillStore
  /// Authorized Pairing fetcher for immutable interactive visual document + captured asset bundles in this Session.
  let visualBundleFetcher: VisualLiveStore.BundleFetcher
  /// Authorized Pairing fetcher for immutable offline standalone HTML exports of published visuals in this Session.
  let visualExportFetcher: VisualExportFetcher
  /// Fallback visual viewer coordinator used when `SessionScreen` is hosted standalone without `ColumnsScreen`.
  let visualViewer = VisualViewerCoordinator()
  /// Fallback live visual store used only when `SessionScreen` is hosted standalone without `ColumnsScreen`.
  let fallbackVisualLiveStore = VisualLiveStore()
  /// What the composer's field holds, each change of which the core is handed, written over the version of the
  /// draft it last heard of.
  var text: String {
    didSet {
      guard text != oldValue else { return }
      invalid = nil
      core.setDraft(text, version: draftVersion, for: session)
    }
  }
  /// The version of the draft the core last told of: what the core gave back since stays ahead of what is typed.
  @ObservationIgnored private var draftVersion: UInt64
  /// An act's failure, in the core's words, shown over the screen.
  private(set) var banner: String?
  /// Whether its screen shows the tree as a sheet, as it does where the Aside does not take it.
  var showingTree = false
  var showingWatches = false
  var watchInvalid: String?
  /// What the core refused of the input, shown beside it.
  private(set) var invalid: String?
  /// How many Prompts the composer has sent or queued, each of which takes the conversation back to its foot.
  private(set) var sent = 0
  /// Whether the Session turned out gone, which pops its screen.
  private(set) var popped = false
  /// Whether a stop is under way, which dims Stop until it returns.
  private(set) var stopping = false
  /// Whether the Session's Approval Posture is being lowered, which dims the offer until it returns.
  private(set) var lowering = false
  /// Whether a refused beginning is being asked again, which dims its "Try again" until it returns.
  private(set) var retrying = false
  /// The queued Prompts an act is under way on.
  private(set) var acting: Set<String> = []
  /// The Approvals a Decision is under way on, each of whose sheets is dimmed until the Server answers.
  private(set) var deciding: Set<String> = []
  /// The Questionnaires whose answers, or whose Decline, are on their way, each of whose sheets is dimmed until the
  /// Server answers.
  private(set) var answering: Set<String> = []
  /// What the reader has half given each Questionnaire, by its reference, held while this screen stays open: begun from
  /// what the core kept, which each change is handed to.
  private(set) var questionnaireDrafts: [String: QuestionnaireDraft] = [:]
  /// What the core kept of each Questionnaire as its sheet first read it, which it stands on until it is changed here:
  /// a sheet holds its own while it stands, and never takes what another window gives meanwhile.
  @ObservationIgnored private var firstRead: [String: QuestionnaireDraft] = [:]
  /// How long a failure's banner stands before it goes by itself.
  @ObservationIgnored private let failureStands: Duration
  @ObservationIgnored private var clearing: Task<Void, Never>?
  /// Told each time the frame says the Session, or the Remote it is on, is gone, until the Session has been read.
  @ObservationIgnored var whenGone: (() -> Void)?
  /// The one reading of the conversation, and how many it is read for.
  @ObservationIgnored private var reading: Task<Void, Never>?
  @ObservationIgnored private var readers = 0

  convenience init(core: any WindowCore, session: String, failureStands: Duration = .seconds(6)) {
    self.init(core: core, route: SessionRoute(session: session), failureStands: failureStands)
  }

  convenience init(core: any WindowCore, route: SessionRoute, failureStands: Duration = .seconds(6)) {
    let opened = route.within.map { core.openSession(route.session, within: $0) } ?? core.openSession(route.session)
    self.init(core: core, route: route, opened: opened, failureStands: failureStands)
  }

  /// The model of the Session `opened`, pushed as `route`: one the core opened, or one it began from the Landing.
  init(core: any WindowCore, route: SessionRoute, opened: any OpenedSession, failureStands: Duration = .seconds(6)) {
    self.route = route
    let session = opened.reference
    self.session = session
    self.core = core
    self.failureStands = failureStands
    self.opened = opened
    self.visualStills = VisualStillStore { (visualID: String) async throws(VisualFetchError) in
      try await opened.visualStill(visualID)
    }
    self.visualBundleFetcher = { (visualID: String) async throws(VisualFetchError) in
      try await opened.visualDocumentBundle(visualID)
    }
    self.visualExportFetcher = { (visualID: String) async throws(VisualFetchError) in
      try await opened.visualExport(visualID)
    }
    let draft = core.draft(for: session)
    text = draft.text
    draftVersion = draft.version
  }

  /// Takes into the field what the core gave back since the version it holds, ahead of its own text, or, where it is
  /// `retaking` as the screen is followed again, the text its own window kept; never another window's typing.
  private func take(_ draft: Draft, retaking: Bool = false) {
    let taken = draft.taken(into: text, over: draftVersion, retaking: retaking)
    draftVersion = max(draftVersion, draft.version)
    if text != taken {
      text = taken
    }
  }

  /// Sends what the composer holds, steering the working Turn or beginning one. The field empties at once; where the
  /// send fails, it holds the draft the core gave the text back to.
  func send() async {
    await prompting { text async throws(ActError) in try await opened.send(text) }
  }

  /// Queues what the composer holds for after the working Turn, failing as a send does.
  func queue() async {
    await prompting { text async throws(ActError) in try await opened.queue(text) }
  }

  private func prompting(_ act: (String) async throws(ActError) -> Void) async {
    let sending = text
    guard !sending.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
    text = ""
    sent += 1
    do {
      try await act(sending)
    } catch {
      failed(error)
      take(core.draft(for: session))
    }
  }

  /// Stops the Session's work; a Prompt the stop withdrew is back in the composer after.
  func stop() async {
    stopping = true
    defer { stopping = false }
    do {
      try await opened.stop()
      take(core.draft(for: session))
    } catch {
      failed(error)
    }
  }

  /// Lowers the Session to the highest posture its Remote lets this phone's work run under; the composer sends again as
  /// the frame says so.
  func lowerPosture() async {
    lowering = true
    defer { lowering = false }
    do {
      try await opened.lowerPosture()
    } catch {
      failed(error)
    }
  }

  /// Asks again to begin the Session being begun, whose Server refused it, with the same Prompt.
  func tryAgain() async {
    retrying = true
    defer { retrying = false }
    do {
      try await opened.tryAgain()
    } catch {
      failed(error)
    }
  }

  func steerNow(_ prompt: String) async {
    await acting(on: prompt) { () async throws(ActError) in try await opened.steerNow(prompt) }
  }

  func cancelQueued(_ prompt: String) async {
    await acting(on: prompt) { () async throws(ActError) in try await opened.cancelQueued(prompt) }
  }

  private func acting(on prompt: String, _ act: () async throws(ActError) -> Void) async {
    acting.insert(prompt)
    defer { acting.remove(prompt) }
    do {
      try await act()
    } catch {
      failed(error)
    }
  }

  /// The Session's own Intervention the frame presents as a sheet.
  var presented: Presented? {
    frame?.intervention.map(Presented.init)
  }

  /// Answers the Approval `approval` names with `decision`, dimming its sheet until the Server has answered.
  func decide(_ approval: String, _ decision: DecisionKind) async {
    deciding.insert(approval)
    defer { deciding.remove(approval) }
    do {
      try await opened.decide(approval, decision)
    } catch {
      failed(error)
    }
  }

  /// What the reader has half given `questionnaire`: what this screen holds, or else what any sheet of it last gave
  /// as the core kept it when this screen first read it, or else nothing.
  func draft(of questionnaire: PendingQuestionnaire) -> QuestionnaireDraft {
    let reference = questionnaire.reference
    if let held = questionnaireDrafts[reference] ?? firstRead[reference] {
      return held
    }
    let read = QuestionnaireDraft(questionnaire, kept: core.device.halfAnswered(reference, of: session))
    firstRead[reference] = read
    return read
  }

  /// Changes what the reader has half given `questionnaire` as `change` does, answering what it answers.
  @discardableResult
  func changeDraft<Answered>(
    of questionnaire: PendingQuestionnaire, _ change: (inout QuestionnaireDraft) -> Answered
  ) -> Answered {
    var draft = draft(of: questionnaire)
    let answered = change(&draft)
    questionnaireDrafts[questionnaire.reference] = draft
    core.device.keepHalfAnswered(draft.kept, to: questionnaire.reference, of: session)
    return answered
  }

  /// Sends what the reader gave `questionnaire`, dimming its sheet until the Server has answered. Where it fails, what
  /// they gave is kept.
  func sendAnswers(_ questionnaire: PendingQuestionnaire) async {
    let answers = draft(of: questionnaire).answers
    await submitting(questionnaire) { () async throws(ActError) in
      try await opened.answer(questionnaire.reference, answers)
    }
  }

  /// Declines `questionnaire` whole, dimming its sheet until the Server has answered.
  func decline(_ questionnaire: PendingQuestionnaire) async {
    await submitting(questionnaire) { () async throws(ActError) in
      try await opened.decline(questionnaire.reference)
    }
  }

  private func submitting(_ questionnaire: PendingQuestionnaire, _ act: () async throws(ActError) -> Void) async {
    let reference = questionnaire.reference
    answering.insert(reference)
    defer { answering.remove(reference) }
    do {
      try await act()
      questionnaireDrafts[reference] = nil
      firstRead[reference] = nil
      core.device.forgetHalfAnswered(reference, of: session)
    } catch {
      failed(error)
    }
  }

  /// The sheet swiped away: every Intervention pending now waits behind the bar's "Review" while the screen is open,
  /// and a secret's answer written on the page left shows nothing of itself when it is reviewed.
  func dismissInterventions() {
    for reference in questionnaireDrafts.keys {
      questionnaireDrafts[reference]?.setAside()
      if let kept = questionnaireDrafts[reference]?.kept {
        core.device.keepHalfAnswered(kept, to: reference, of: session)
      }
    }
    opened.dismiss()
  }

  /// Presents the Interventions dismissed again, oldest first.
  func review() {
    opened.review()
  }

  /// Takes the banner away.
  func dismissBanner() {
    clearing?.cancel()
    clearing = nil
    banner = nil
  }

  private func failed(_ error: ActError) {
    switch error {
    case .Gone: popped = true
    case .Invalid(let message): invalid = message
    case .Unreachable(let message), .Refused(let message), .Forbidden(let message): show(message)
    }
  }

  private func show(_ message: String) {
    clearing?.cancel()
    banner = message
    let stands = failureStands
    clearing = Task { [weak self] in
      try? await Task.sleep(for: stands)
      guard !Task.isCancelled else { return }
      self?.banner = nil
    }
  }

  /// Follows the frame and the conversation until the screen goes.
  func follow() async {
    async let frames: Void = followFrame()
    async let changes: Void = followConversation()
    async let drafts: Void = followDraft()
    _ = await (frames, changes, drafts)
  }

  /// Follows the draft while the screen is up: the first it is told is the draft as it stands as the screen is shown
  /// again, and each after a Prompt the core gave back.
  private func followDraft() async {
    var retaking = true
    for await draft in core.drafts(for: session) {
      take(draft, retaking: retaking)
      retaking = false
    }
  }

  private func followFrame() async {
    var wasReachable: Bool?
    var wasReadable: Bool?
    for await frame in opened.frame() {
      self.frame = frame
      if wasReachable != true && frame.serverReachable {
        visualStills.retryTransientFailures()
      }
      if wasReadable != true && frame.sessionsReadable {
        visualStills.retryForbiddenFailures()
      }
      wasReachable = frame.serverReachable
      wasReadable = frame.sessionsReadable
      forgetSettled(frame)
      if frame.gone != nil {
        whenGone?()
      }
      // Opened from inside another Server's tree, whose Pairing has ended: back to the Session it was pushed over,
      // which a notice of the window's says.
      if frame.steppedBack {
        popped = true
      }
    }
  }

  /// Lets go of what the reader half gave each Questionnaire the frame no longer lists as live: answered here or
  /// elsewhere, its Turn ended, or answers whose delivery went unanswered since shown to have arrived. A secret's
  /// answer goes with it.
  private func forgetSettled(_ frame: SessionFrame) {
    let live = Set(frame.waiting)
    if questionnaireDrafts.keys.contains(where: { !live.contains($0) }) {
      for reference in questionnaireDrafts.keys where !live.contains(reference) {
        core.device.forgetHalfAnswered(reference, of: session)
      }
      questionnaireDrafts = questionnaireDrafts.filter { live.contains($0.key) }
    }
    if firstRead.keys.contains(where: { !live.contains($0) }) {
      firstRead = firstRead.filter { live.contains($0.key) }
    }
  }

  /// Follows the conversation until whoever asks goes: its own screen, and the Aside, which stands while another screen
  /// is pushed over that one. It is read once however many ask, so each change is taken in once and in order.
  func followConversation() async {
    readers += 1
    if reading == nil {
      reading = Task { [weak self, opened] in
        for await change in opened.conversation() {
          guard let self, !Task.isCancelled else { return }
          let wasRead = conversation.read
          conversation.take(change)
          if !wasRead && conversation.read {
            visualStills.retryRecoverableFailures()
          }
          if whenGone != nil, conversation.read {
            whenGone = nil
          }
        }
      }
    }
    // A stream that yields nothing, whose reading ends as this is cancelled.
    let (never, continuation) = AsyncStream<Void>.makeStream()
    for await _ in never {}
    continuation.finish()
    readers -= 1
    if readers == 0 {
      reading?.cancel()
      reading = nil
    }
  }

  /// The work of the Turn a card handed back, or with none of the latest that has a card, while the screen reading it is
  /// up.
  func work(_ turn: String?) -> AsyncStream<TurnWork> {
    opened.work(turn)
  }

  /// Original Markdown of the agent Message `message` names, keeping original Mermaid fences intact. Owned by the core.
  func messageMarkdown(for message: String) -> String? {
    opened.messageMarkdown(message)
  }

  /// The whole of the Activity a row handed back, while the screen reading it is up.
  func detail(_ activity: String) -> AsyncStream<ActivityDetail> {
    opened.detail(activity)
  }

  /// The watch list arrives on the frame. Report invalid URLs beside their own field.
  @discardableResult
  func updateWatches(_ action: WatchAction) async -> Bool {
    do {
      try await opened.updateWatches(action)
      watchInvalid = nil
      return true
    } catch {
      if case .Invalid(let message) = error {
        watchInvalid = message
      } else {
        failed(error)
      }
      return false
    }
  }

  func dismissWatches() {
    watchInvalid = nil
    opened.dismissWatches()
  }

  /// The tree the Session belongs to, while its sheet is up.
  func tree() -> AsyncStream<SubagentTree> {
    opened.tree()
  }

  /// Stops the working Subagent a tree's entry handed back, and whatever it delegated; a failure stands in the banner.
  func stopSubagent(_ subagent: String) async {
    do {
      try await opened.stopSubagent(subagent)
    } catch {
      failed(error)
    }
  }

  /// Opens the expanded still viewer for a known published visual in this Session when invoked from a `shaman-visual:`
  /// link inside an agent block in either Turn work or the main Conversation, preserving the originating card's anchor
  /// ID for VoiceOver focus restoration.
  func openVisual(
    id visualID: String,
    using coordinator: VisualViewerCoordinator,
    workItems: [WorkItem] = []
  ) {
    if let match = workItems.first(where: { item in
      if case .visual(let preview) = item.kind {
        return preview.visualId == visualID
      }
      return false
    }), case .visual(let preview) = match.kind {
      coordinator.open(
        originID: match.id,
        preview: preview,
        stillStore: visualStills,
        sessionKey: session,
        bundleFetcher: visualBundleFetcher,
        exportFetcher: visualExportFetcher)
      return
    }
    guard
      let match = conversation.rows.first(where: { item in
        if case .visual(let preview, _, _) = item.kind {
          return preview.visualId == visualID
        }
        return false
      }),
      case .visual(let preview, _, _) = match.kind
    else { return }
    coordinator.open(
      originID: match.id,
      preview: preview,
      stillStore: visualStills,
      sessionKey: session,
      bundleFetcher: visualBundleFetcher,
      exportFetcher: visualExportFetcher)
  }

  /// Ends the Session in the core, as its screen is popped.
  func close() {
    visualStills.cancelAll()
    fallbackVisualLiveStore.releaseSession(session)
    opened.close()
  }
}

#if DEBUG
  #Preview("A working session") {
    NavigationStack {
      SessionScreen(model: SessionModel(core: FakeWindow(.paired), session: "workstation-key/1"))
    }
  }

  #Preview("A session on an unreachable server") {
    NavigationStack {
      SessionScreen(model: SessionModel(core: FakeWindow(.unreachable), session: "homelab-key/2"))
    }
  }

  #Preview("A session waiting on an approval") {
    NavigationStack {
      SessionScreen(model: SessionModel(core: FakeWindow(.paired), session: "workstation-key/3"))
    }
  }

  #Preview("A session waiting on a questionnaire") {
    NavigationStack {
      SessionScreen(model: SessionModel(core: FakeWindow(.paired), session: "workstation-key/13"))
    }
  }

  #Preview("A settled session") {
    NavigationStack {
      SessionScreen(model: SessionModel(core: FakeWindow(.paired), session: "workstation-key/7"))
    }
  }
#endif
