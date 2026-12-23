import Foundation
import ShamanCore
import SwiftUI

/// The new-session screen, which the listing's compose button opens, and which the main view holds at rest while nothing
/// is open: the Landing, shaped as an empty open Session.
/// The navigation bar reads "New session" over where it will begin, the middle names the Workspace and stands the
/// model selector, and the composer at its foot takes the keyboard when it is touched, never as the screen opens, so
/// the middle is seen whole. A first Prompt turns this same screen into the Session: the Provisional Session at once,
/// and the real one in its place once its Server answers, back still leading to the listing. "Begin somewhere else"
/// pushes the Workspace Picker over it, and where the Workspace is a Repository the Worktree choice offers its main
/// Worktree, chosen as the screen opens, or a new one. Where there is another Remote to begin on, the middle says which
/// it stands on by a menu of them. Where its Server names the Agent a Session would get and lists its Models, the model
/// selector chooses another, the one last chosen standing as the screen opens; and while it isn't known whether that
/// Server offers the one last chosen, a line says so and nothing begins with another. Where nothing can begin, as on an
/// Unreachable Remote, a bare Repository or where it stands in no Workspace, the composer takes a draft and send is
/// disabled; and where the Remote does not let this phone begin one, a line in the composer's place
/// says why, what it held kept.
struct NewSessionScreen: View {
  let model: NewSessionModel
  let stack: SessionStack
  /// What the stack names it while it is at rest, nothing being open. Touching its field opens it.
  var atRest: LandingRoute?

  var body: some View {
    if let begun = model.begun {
      SessionScreen(model: begun, stack: stack)
    } else {
      LandingView(model: model, pose: stack.pose) {
        if let atRest {
          stack.openRest(atRest)
        }
      }
    }
  }
}

/// The Landing as the screen draws it before the send.
private struct LandingView: View {
  @Bindable var model: NewSessionModel
  let pose: Pose
  /// Told as the cursor is put in the field.
  let touched: () -> Void
  @FocusState private var writing: Bool
  /// Whether the model selector's sheet is up: only once "Other model" asked for it.
  @State private var choosesModel = false
  @Environment(\.pushScreen) private var pushScreen

  var body: some View {
    ScrollView {
      if let landing = model.landing {
        LandingMiddle(landing: landing, model: model) {
          // The Workspace Picker, pushed over the screen, which the path does not name.
          pushScreen(WorkspacePickerScreen(model: model.picker()).noticeBanner())
        } otherModel: {
          // The sheet stands whole, with no keyboard under it.
          writing = false
          choosesModel = true
        }
        .padding(.horizontal, 24)
        .padding(.vertical, 28)
        .frame(maxWidth: .infinity)
      }
    }
    .scrollDismissesKeyboard(.interactively)
    .accessibilityIdentifier("landing.screen")
    .composerFoot(model.landing, pose: pose) { landing in
      if let line = landing.unreachable {
        LandingUnreachable(line: line)
      }
    } field: { landing in
      if let withheld = landing.withheld {
        WithheldLine(words: withheld)
          .accessibilityIdentifier("landing.withheld")
          .readingSides()
      } else {
        LandingField(landing: landing, model: model, writing: $writing)
      }
    } below: {
      // With no Session open there is nothing to stand there.
      Spacer(minLength: 0)
    }
    .safeAreaInset(edge: .top) {
      if let banner = model.banner {
        Banner(text: banner)
          .padding(.vertical, 4)
          .background(Color(.systemBackground))
          .onTapGesture { model.dismissBanner() }
          .accessibilityAddTraits(.isButton)
          .accessibilityHint("Dismisses this")
      }
    }
    .navigationBarTitleDisplayMode(.inline)
    .toolbar {
      ToolbarItem(placement: .principal) {
        VStack(spacing: 1) {
          Text(verbatim: model.landing?.title ?? "")
            .font(.headline)
            .accessibilityIdentifier("landing.title")
          HStack(spacing: 4) {
            if let place = model.landing?.place, !place.isEmpty {
              Text(verbatim: place)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
                .accessibilityIdentifier("landing.place")
            }
            if let tag = model.landing?.tag {
              AccessTag(words: tag)
                .accessibilityIdentifier("landing.tag")
            }
          }
        }
        .accessibilityElement(children: .contain)
      }
    }
    .task { await model.follow() }
    .sheet(isPresented: $choosesModel) {
      ModelSheetView(model: model)
        .presentationDetents([.medium, .large])
    }
    .onChange(of: writing) {
      if writing {
        touched()
      }
    }
  }
}

/// The middle of the Landing: the Workspace the Session will begin in, by its Icon, name and Description, or, where it
/// stands in none, that one is being found or the line asking for one; the Remote it stands on, by the menu that moves
/// it to another; the offer to begin somewhere else; the
/// Worktree choice, or why a bare Repository offers none; and the model selector, by which the Agent a Session begun
/// here gets is chosen, or, where none stands, the Agent its Server says it would get.
private struct LandingMiddle: View {
  let landing: Landing
  @Bindable var model: NewSessionModel
  let elsewhere: () -> Void
  /// Told as "Other model" is tapped.
  let otherModel: () -> Void

  var body: some View {
    VStack(spacing: 10) {
      if let workspace = landing.workspace {
        Group {
          if let glyph = workspace.glyph {
            Glyph(glyph: glyph, style: .largeTitle)
          } else {
            Image(systemName: "folder")
              .font(.largeTitle)
          }
        }
        .foregroundStyle(.secondary)
        .accessibilityHidden(true)
        Text(verbatim: workspace.name)
          .font(.title2.weight(.semibold))
          .accessibilityIdentifier("landing.workspace")
      } else if let finding = landing.finding {
        ProgressView()
          .accessibilityHidden(true)
        Text(verbatim: finding)
          .font(.callout)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier("landing.finding")
      } else if let asks = landing.asks {
        Image(systemName: "questionmark.folder")
          .font(.largeTitle)
          .foregroundStyle(.secondary)
          .accessibilityHidden(true)
        Text(verbatim: asks)
          .font(.callout)
          .foregroundStyle(.secondary)
          .multilineTextAlignment(.center)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier("landing.asks")
      }
      if let remotes = landing.remotes {
        RemoteMenu(remotes: remotes) { remote in Task { await model.chooseRemote(remote) } }
      }
      if let workspace = landing.workspace {
        if let description = workspace.description {
          Text(verbatim: description)
            .font(.footnote)
            .foregroundStyle(.secondary)
            .multilineTextAlignment(.center)
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityIdentifier("landing.description")
        }
      }
      if let offer = landing.elsewhere {
        Button(action: elsewhere) {
          Text(verbatim: offer)
            .font(.callout)
        }
        .buttonStyle(.bordered)
        .buttonBorderShape(.capsule)
        .padding(.top, 4)
        .accessibilityIdentifier("landing.elsewhere")
      }
      if let worktree = landing.worktree {
        Picker(selection: $model.newWorktree) {
          Text(verbatim: worktree.main)
            .tag(false)
            .accessibilityIdentifier("landing.worktree.main")
          Text(verbatim: worktree.new)
            .tag(true)
            .accessibilityIdentifier("landing.worktree.new")
        } label: {
          Text("Worktree")
        }
        .pickerStyle(.segmented)
        .padding(.top, 8)
        .accessibilityIdentifier("landing.worktree")
      }
      if let workingCopy = landing.workingCopy {
        Label {
          Text(verbatim: workingCopy)
        } icon: {
          Image(systemName: "exclamationmark.triangle")
        }
        .font(.footnote)
        .foregroundStyle(.secondary)
        .fixedSize(horizontal: false, vertical: true)
        .padding(.top, 8)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("landing.workingCopy")
      }
      if let models = landing.models {
        ModelTiles(models: models, model: model, other: otherModel)
          .padding(.top, 8)
      }
      if let waits = landing.waits {
        ModelsWaitedOn(waits: waits) { model.leaveModelToServer() }
          .padding(.top, 8)
      }
      agentLine
    }
  }

  /// Shown, not chosen, where no selector stands: what the Server says a Session begun here would get, led by its
  /// Provider's glyph where it has one.
  @ViewBuilder private var agentLine: some View {
    Group {
      if let agent = landing.agent {
        Label {
          Text(verbatim: agent)
        } icon: {
          if let glyph = landing.providerGlyph {
            Glyph(glyph: glyph, style: .footnote)
          } else {
            Image(systemName: "sparkle")
          }
        }
        .font(.footnote)
        .foregroundStyle(.secondary)
        .padding(.top, 8)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("landing.agent")
      }
    }
  }
}

/// Which Remote the Landing stands on, as the menu that moves it to another: each by its name, the one stood on ticked,
/// over what a Session begun there would meet. While one chosen is asked whether it works with the phone it says so
/// beneath, as a Session begun meanwhile still begins where the menu says.
private struct RemoteMenu: View {
  let remotes: LandingRemotes
  let choose: (String) -> Void

  var body: some View {
    VStack(spacing: 2) {
      Menu {
        ForEach(remotes.remotes, id: \.remote) { remote in
          Toggle(
            isOn: Binding {
              remote.chosen
            } set: { _ in
              choose(remote.remote)
            }
          ) {
            Text(verbatim: remote.name)
            if let tag = remote.tag {
              Text(verbatim: tag)
            }
          }
        }
      } label: {
        HStack(spacing: 5) {
          Image(systemName: "server.rack")
          Text(verbatim: remotes.words)
            .multilineTextAlignment(.center)
          Image(systemName: "chevron.down")
            .font(.caption2.weight(.bold))
        }
        .font(.subheadline)
        .padding(.vertical, 4)
        .contentShape(Rectangle())
      }
      .accessibilityLabel(Text(verbatim: remotes.label))
      .accessibilityValue(Text(verbatim: remotes.value))
      .accessibilityIdentifier("landing.remote")
      if let asking = remotes.asking {
        HStack(spacing: 6) {
          ProgressView()
            .controlSize(.small)
            .accessibilityHidden(true)
          Text(verbatim: asking)
        }
        .font(.footnote)
        .foregroundStyle(.secondary)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("landing.asking")
      }
    }
  }
}

/// Why nothing begins with the Agent last chosen yet, over the offer of the Server's own where that is the way past it.
private struct ModelsWaitedOn: View {
  let waits: LandingWaits
  /// Told as the Server's own is taken instead.
  let takeOwn: () -> Void

  var body: some View {
    VStack(spacing: 8) {
      Label {
        Text(verbatim: waits.words)
      } icon: {
        Image(systemName: waits.failed ? "exclamationmark.triangle" : "hourglass")
      }
      .font(.footnote)
      .foregroundStyle(.secondary)
      .fixedSize(horizontal: false, vertical: true)
      .accessibilityElement(children: .combine)
      .accessibilityIdentifier("landing.waits")
      if let own = waits.own {
        Button(action: takeOwn) {
          Text(verbatim: own)
            .font(.footnote)
        }
        .buttonStyle(.bordered)
        .buttonBorderShape(.capsule)
        .accessibilityIdentifier("landing.waits.own")
      }
    }
  }
}

/// The line an Unreachable Remote leaves, at the foot of the Landing.
private struct LandingUnreachable: View {
  let line: String

  var body: some View {
    Label {
      Text(verbatim: line)
    } icon: {
      Image(systemName: "wifi.slash")
    }
    .font(.caption)
    .foregroundStyle(.secondary)
    .frame(maxWidth: .infinity, alignment: .leading)
    .accessibilityElement(children: .combine)
    .accessibilityIdentifier("landing.unreachable")
    .readingSides()
  }
}

/// The composer at the foot of the Landing, whose send begins the Session where the Landing offers it.
private struct LandingField: View {
  let landing: Landing
  @Bindable var model: NewSessionModel
  var writing: FocusState<Bool>.Binding

  var body: some View {
    let empty = model.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    VStack(alignment: .leading, spacing: 8) {
      HStack(alignment: .bottom, spacing: 8) {
        TextField(text: $model.text, axis: .vertical) {
          Text(verbatim: landing.placeholder)
        }
        .lineLimit(1...6)
        .focused(writing)
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 20))
        .accessibilityIdentifier("landing.composer")
        Button {
          model.send()
        } label: {
          Image(systemName: "arrow.up.circle.fill")
            .font(.system(size: 32))
        }
        .disabled(empty || !landing.canSend)
        .accessibilityLabel(Text("Send"))
        .accessibilityIdentifier("landing.send")
      }
      if let note = landing.note {
        Text(verbatim: note)
          .font(.caption)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier("landing.note")
      }
      if let invalid = model.invalid {
        Text(verbatim: invalid)
          .font(.caption)
          .foregroundStyle(.red)
          .accessibilityIdentifier("landing.invalid")
      }
    }
    .readingSides()
  }
}

/// What the new-session screen holds while it is up: the Landing, the composer's own draft, and once a first Prompt
/// is sent, the Session it began, which the screen turns into.
@MainActor @Observable
final class NewSessionModel {
  private let core: any WindowCore
  private(set) var landing: Landing?
  /// The Session the first Prompt began, which the screen shows from then on.
  private(set) var begun: SessionModel?
  /// What the composer's field holds, each change of which the core is handed as the Landing's draft.
  var text = "" {
    didSet {
      guard text != oldValue, let draft = landing?.draft else { return }
      invalid = nil
      core.setDraft(text, version: draftVersion, for: draft)
    }
  }
  @ObservationIgnored private var draftVersion: UInt64 = 0
  /// Whether the field has opened on the draft kept, which it takes whole the first time alone.
  @ObservationIgnored private var opened = false
  /// Whether the Session is to begin in a new Worktree rather than on the main one: the main one each time the screen
  /// opens, and again each time it turns to another Workspace.
  var newWorktree = false
  /// What the core refused of the input, shown beside it.
  private(set) var invalid: String?
  /// Why beginning failed otherwise, in the core's words, shown over the screen.
  private(set) var banner: String?
  /// Why the model selector's last choice was refused, in the core's words, until one is taken.
  private(set) var refusedModel: String?
  /// Told of the Session begun, so what is open holds it as it holds a Session pushed.
  @ObservationIgnored var adopted: ((SessionModel) -> Void)?
  /// Which new-session screen this is, as the core tells one from another: another finds the model selector's sheet
  /// searched for nothing.
  @ObservationIgnored private let screen = UUID().uuidString

  init(core: any WindowCore) {
    self.core = core
  }

  /// Follows the Landing, and its draft, until the screen turns into the Session or goes; and again as it returns, when
  /// the draft may hold what another new-session screen's field of this window was given meanwhile, which it takes,
  /// and never what one in another window was.
  func follow() async {
    var drafts: Task<Void, Never>?
    defer { drafts?.cancel() }
    for await landing in core.landing(for: screen) {
      if !Self.sameWorkspace(self.landing, landing) || landing.worktree == nil {
        newWorktree = false
      }
      self.landing = landing
      if drafts == nil {
        let kept = core.draft(for: landing.draft)
        if opened {
          take(kept, retaking: true)
        } else {
          opened = true
          draftVersion = kept.version
          text = kept.text
        }
        let key = landing.draft
        drafts = Task { [weak self] in await self?.followDraft(key) }
      }
    }
  }

  /// Whether `was` and `now` begin in the same Workspace, as the core tells one from another.
  private static func sameWorkspace(_ was: Landing?, _ now: Landing) -> Bool {
    was?.workspace?.id == now.workspace?.id
  }

  /// Moves the Landing to the Remote an entry of its menu carries, saying why over the screen where it is refused.
  func chooseRemote(_ remote: String) async {
    invalid = nil
    banner = nil
    do {
      try await core.chooseRemote(remote)
    } catch {
      banner = error.message
    }
  }

  /// The Workspace Picker "Begin somewhere else" pushes.
  func picker() -> WorkspacePickerModel {
    WorkspacePickerModel(core: core)
  }

  private func followDraft(_ key: String) async {
    for await draft in core.drafts(for: key) {
      take(draft)
    }
  }

  /// Takes into the field what the core gave back since the version it holds, ahead of its own text, or, where it is
  /// `retaking` as the screen is shown again, the text its own window kept; never another window's typing.
  private func take(_ draft: Draft, retaking: Bool = false) {
    let taken = draft.taken(into: text, over: draftVersion, retaking: retaking)
    draftVersion = max(draftVersion, draft.version)
    if text != taken {
      text = taken
    }
  }

  /// Begins the Session with what the composer holds, where the Landing offers send: the screen turns into it at once.
  func send() {
    guard let landing, landing.canSend else { return }
    let sent = text
    guard !sent.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
    do {
      let opened = try core.beginSession(sent, newWorktree: newWorktree && landing.worktree != nil)
      text = ""
      let model = SessionModel(core: core, route: SessionRoute(session: opened.reference), opened: opened)
      begun = model
      adopted?(model)
    } catch {
      switch error {
      case .Invalid(let message): invalid = message
      case .Unreachable(let message), .Refused(let message), .Forbidden(let message), .Gone(let message):
        banner = message
      }
    }
  }

  /// Takes the banner away.
  func dismissBanner() {
    banner = nil
  }

  /// Chooses the combination a tile of the model selector carries.
  func chooseTile(_ tile: String) {
    choosing { core throws(ActError) in try core.chooseModelTile(tile) }
  }

  /// Chooses the Model a row of the selector's sheet carries.
  func chooseModel(_ model: String) {
    choosing { core throws(ActError) in try core.chooseModel(model) }
  }

  /// Sets a Model Option of the Model chosen to one of its choices.
  func chooseOption(_ option: String, choice: String) {
    choosing { core throws(ActError) in try core.chooseModelOption(option, choice: choice) }
  }

  /// Turns a Model Option of the Model chosen on or off.
  func toggleOption(_ option: String, on: Bool) {
    choosing { core throws(ActError) in try core.toggleModelOption(option, on: on) }
  }

  /// Leaves the Agent of the Session begun next to its Server.
  func leaveModelToServer() {
    refusedModel = nil
    core.leaveModelToServer()
  }

  /// Searches the selector's sheet.
  func searchModels(_ text: String) {
    core.searchModels(text)
  }

  /// Runs `act` of the model selector's, saying why over the selector where the core refuses it.
  private func choosing(_ act: (any WindowCore) throws(ActError) -> Void) {
    do {
      try act(core)
      refusedModel = nil
    } catch {
      refusedModel = error.message
    }
  }
}

#if DEBUG
  #Preview("Where the Landing stands") {
    NavigationStack {
      NewSessionScreen(
        model: NewSessionModel(core: FakeWindow(.composing)), stack: SessionStack(core: FakeWindow(.composing)))
    }
  }

  #Preview("Where there is no workspace to stand in") {
    NavigationStack {
      NewSessionScreen(
        model: NewSessionModel(core: FakeWindow(.emptyServer)), stack: SessionStack(core: FakeWindow(.emptyServer)))
    }
  }
#endif
