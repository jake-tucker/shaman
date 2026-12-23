#if DEBUG
  import Foundation
  import ShamanCore
  import Synchronization
  import notify

  /// A stand-in for the device's half of the core, holding canned values of the types it hands Swift, for previews, UI
  /// tests and looking at a screen without a Server, and handing out a `FakeWindow` for each window. Debug builds alone
  /// carry it; a launch argument chooses it and its scenario.
  public final class FakeCore: DeviceCore {
    /// What the fake begins holding.
    public enum Scenario: String, CaseIterable, Sendable {
      /// A phone just installed, which has never been named and holds no Remote.
      case fresh
      /// A phone that has been given a name of its own, and holds no Remote.
      case named
      /// A named phone whose records were of a key it no longer has, so it must pair again.
      case pairAgain
      /// A named phone paired with the workstation alone, which has Sessions in every Standing and a long shelf.
      case paired
      /// A named phone paired with the workstation, a laptop and a home lab, whose Sessions stand together.
      case several
      /// The `several` phone while the home lab has yet to answer with its Sessions.
      case reaching
      /// The `several` phone while the home lab, whose every way is on the local network, reads Unreachable: its
      /// Sessions open and take nothing sent, and trying it again brings it back.
      case unreachable
      /// The `paired` phone with no network at all, so its one Remote reads Unreachable until a path is back.
      case offline
      /// The `paired` phone whose Session trees are never read, so a tree's sheet stands at "Loading".
      case unreadTree
      /// The `paired` phone whose Session trees cannot be read, so a tree's sheet says why.
      case unreadableTree
      /// The `paired` phone whose Subagents' stops are all refused, so the tree's sheet says why.
      case subagentStopRefused
      /// The `paired` phone where the Session heading the tree waits on an Approval of its own, and one of its
      /// Subagents, Explorer, on another.
      case subagentWaits
      /// The `paired` phone where two of the tree's Subagents wait: Explorer on an Approval, and Grepper, beneath it,
      /// on a Questionnaire.
      case subagentsWait
      /// The `subagentWaits` phone, but that `/12` waits on nothing of its own and Explorer goes by a name far longer
      /// than any bar has room for.
      case longSubagentName
      /// The `paired` phone, which last chose the workstation's `shaman` Workspace, so the Landing offers send there. A
      /// Prompt holding "refuse" is refused the first time it is asked.
      case composing
      /// The `composing` phone, which last chose another Agent than the workstation's own, while the workstation has
      /// yet to list its Models, until `modelsRead` is posted.
      case modelsLoading
      /// The `modelsLoading` phone whose workstation's Models can't be read, so its own is offered instead.
      case modelsUnread
      /// The `composing` phone whose workstation runs its Agents on an ACP Provider, Gemini CLI, which takes no steer:
      /// the Landing names it led by the plug, and while a Turn of `/1` works, send queues what is written behind it
      /// and a Prompt queued offers no "Steer now".
      case acpProvider
      /// The `acpProvider` phone whose workstation holds it to routine work, and so takes no mode of it: the last
      /// Session it began there, in a mode, was begun before.
      case acpLimited
      /// The `several` phone, which also lists a Sidekick's Session on the workstation, `workstation-key/20`, whose tree
      /// is headed "Subagents" and stands the Subagents it spawned, as every tree does, and a Session it acted on, on
      /// the laptop, listed as a row of its own.
      case sidekick
      /// A named phone paired with a scratch Server alone, which holds no Sessions and lists no Workspaces.
      case emptyServer
      /// The `paired` phone whose workstation is also reached through `relay.example.com`, where the phone holds no
      /// login, so that way reads "login needed" and offers "Log in".
      case relayLogin
      /// The `relayLogin` phone logged in at the relay as octocat, which the Relays section lists.
      case relayed
      /// The `relayLogin` phone where the workstation answers by no direct way, so it reads Unreachable and its sheet
      /// leads to the login, after which it answers through the relay.
      case loginNeeded
      /// The `relayed` phone logged in at the relay as hubot, under another account than the workstation's, so the
      /// workstation reads Unreachable and the login is offered again.
      case otherAccount
      /// The `paired` phone whose workstation turns on `relay.example.com` a moment after the app opens, so that way
      /// appears beside its direct ways reading "login needed".
      case relayTurnedOn
      /// The `relayed` phone whose workstation turns the relay off a moment after the app opens, so that way goes,
      /// while the phone's login there stays listed.
      case relayTurnedOff
      /// The `several` phone across releases: the laptop no longer works with an app as old as this one and the home
      /// lab's Shaman is too old for the app, so each stands where an Unreachable Remote's row would, naming the side to
      /// update, and trying either again is refused so; and the workstation is newer, which the core says once.
      case releases
      /// The `several` phone whose home lab alone is too old for the app, so the Landing offers it beside the other two
      /// and asks it again as it is chosen, which is refused.
      case oneTooOld
      /// The `oneTooOld` phone whose home lab was updated since it last answered, so it answers as it is chosen on the
      /// Landing, which moves there.
      case updatedSince
      /// The `several` phone whose workstation, where the Landing stands, is found too old for the app as `tooOld` is
      /// posted, so the Landing goes to the laptop, chosen before it, saying why; and whose laptop is once that is
      /// posted again, and its home lab once more, when the Landing has nowhere better and stays.
      case turnsTooOld
      /// The `several` phone whose workstation, where the Landing stands, removes this phone a moment after the app
      /// opens, so the Landing goes to the laptop, chosen before it, saying why.
      case removedThere
      /// The `paired` phone whose one server, the workstation, removes this phone a moment after the app opens, so it
      /// offers pairing alone, saying why.
      case lastRemovedThere
      /// The `paired` phone whose listing also carries two long Sessions, `FakeLong`'s, of hundreds of items of very
      /// uneven height: `workstation-key/30`, settled, and `/31`, whose last answer still streams; and `/32`, whose
      /// answer is written again and again, long and short in turn; and `/33`, `/30` ending in eight one-line
      /// answers.
      case longSession
      /// The `several` phone whose workstation's `/12` tree spans Servers: Parser, `homelab-key/12.7`, works on the home
      /// lab, which the phone opens it on and stops it there, one Delegation queued behind its work; Lights in an attic
      /// the phone is not paired with, Indexer on the home lab while the workstation hears nothing from it, and Mapper
      /// on a Server the workstation is too old to give the key of open nothing.
      case remoteSubagents
      /// The `remoteSubagents` phone whose home lab holds Parser to less than the workstation's Agent would have it take,
      /// so its header says "Accept edits (capped)".
      case cappedSubagent
      /// The `several` phone held to something by each of its servers: the workstation, where the Landing stands, lets it
      /// only read; the laptop lets it work up to routine work, and its Sessions `/4`, waiting on two Approvals, and
      /// `/5`, at rest, run unrestricted, past that; and the home lab has paused it, so one subdued row stands in place
      /// of its Sessions. A Prompt holding "forbidden" is refused as one to work still running past the limit is, and a
      /// Session begun with one as its server never lets it begin.
      case limited
      /// The `paired` phone whose workstation pauses it as `pause` is posted, and lets it go on again as `resume` is.
      case pausedThere
      /// The `paired` phone whose listing also carries `workstation-key/40`, a settled Session with Mermaid diagrams
      /// in both its Conversation and Turn work for viewer, copy, share and rotation testing.
      case mermaid
      /// The `paired` phone whose listing also carries `workstation-key/41`, a settled Session with published visuals
      /// placed inline, unplaced outside folded Turn work (failing once transiently before succeeding on retry), and
      /// inside Turn work for preview, expansion, zoom/pan, retry, and rotation testing.
      case visuals
      /// A phone paired with Studio (two concurrent connections A and B, A with a validated relay backup and B direct),
      /// laptop and homelab (direct), and scratch (idle outgoing pairing), for network map inspection, handoff,
      /// replacement, and stale/fresh verification.
      case networkMap
      /// A phone paired with Studio (reporting), laptop (reporting), homelab (needs update), and scratch (access
      /// restricted) showing 2 of 4 servers reporting, report-only machines (NAS reported by Studio and laptop, attic
      /// reported solely by Studio), correlated connections with disagreement and source ages, attributed desktop
      /// Tailscale observations on reveal, revocation mid-inspection, and stale reporting.
      case authorisedNetwork
      /// A crowded network with 8 paired servers, 6 report-only machines, and 2 Bonjour interface groups for verifying
      /// crowded layouts, Dynamic Type, zoom/pan reachability, and accessible list navigation.
      case crowdedNetworkMap
    }

    /// What has the workstation of `pausedThere` pause the phone, and let it go on again, each time it is posted as a
    /// Darwin notification on the simulator: by a UI test, at the moment it chooses, or by `notifyutil -p`.
    static let pause = "com.jaketucker.shaman.fake.pause"
    static let resume = "com.jaketucker.shaman.fake.resume"
    /// What has the workstation of `modelsLoading` list its Models, posted likewise.
    static let modelsRead = "com.jaketucker.shaman.fake.modelsRead"
    /// What has the next server of `turnsTooOld`, in the order they are held, found too old for the app as it is posted.
    static let tooOld = "com.jaketucker.shaman.fake.tooOld"
    /// Darwin notifications driving live network map transitions in the `networkMap` scenario.
    public static let mapHandoff = "com.jaketucker.shaman.fake.mapHandoff"
    public static let mapReplace = "com.jaketucker.shaman.fake.mapReplace"
    public static let mapWake = "com.jaketucker.shaman.fake.mapWake"
    public static let mapFresh = "com.jaketucker.shaman.fake.mapFresh"
    public static let mapDenyLocalNetwork = "com.jaketucker.shaman.fake.mapDenyLocalNetwork"
    public static let mapAllowLocalNetwork = "com.jaketucker.shaman.fake.mapAllowLocalNetwork"
    /// Darwin notifications driving live remote network map transitions in the `authorisedNetwork` scenario.
    public static let mapRevokeStudio = "com.jaketucker.shaman.fake.mapRevokeStudio"
    public static let mapStaleStudio = "com.jaketucker.shaman.fake.mapStaleStudio"
    public static let mapDisagree = "com.jaketucker.shaman.fake.mapDisagree"
    public static let mapRestoreRemote = "com.jaketucker.shaman.fake.mapRestoreRemote"
    /// Darwin notifications driving Low Data Mode and background-return lifecycle transitions.
    public static let mapLowDataOn = "com.jaketucker.shaman.fake.mapLowDataOn"
    public static let mapLowDataOff = "com.jaketucker.shaman.fake.mapLowDataOff"
    public static let mapBackgroundReturn = "com.jaketucker.shaman.fake.mapBackgroundReturn"

    /// The relay the fake's workstation is reached through in the relay scenarios, and its Invite offers.
    public static let relay = "https://relay.example.com"

    /// The Invite the fake reads as the workstation's. One holding "dead" reads as the workstation's too, and fails to
    /// pair as an expired one does; one holding "unanswered" fails as one no way answered does; one holding "relay"
    /// offers `relay` after the direct ways, and pairs by them with no login; and one holding "relayonly" offers the
    /// relay alone, and pairs only once the phone is logged in there.
    public static let invite = "shaman-v2-fake-workstation"

    private let scenario: Scenario
    private let device: Mutex<ThisDevice>
    private let held: Mutex<[ServerRow]>
    private let deviceListeners = Listeners<ThisDevice>()
    private let serversListeners = Listeners<Servers>()
    private let networkMapListeners = Listeners<NetworkMapSnapshot>()
    private let mapProjector = NetworkMapProjectorHandle()
    private enum FakeMapStep: Sendable {
      case start
      case handoff
      case replace
    }
    private struct FakeMapState: Sendable {
      var step: FakeMapStep = .start
      var freshness: NetworkMapFreshness = .fresh
      var discoveryStanding: NetworkMapDiscoveryStanding = .active
      var browseGeneration: UInt64 = 1
      var studioRevoked = false
      var studioStale = false
      var reportsDisagree = false
      var lowDataMode = false
      var remoteGeneration: UInt64 = 1
      var latest: NetworkMapSnapshot?
    }
    private let mapState = Mutex(FakeMapState())
    private let delayedDetailGate = Mutex<CheckedContinuation<Void, Never>?>(nil)
    private let shouldDelayNextDetail = Mutex(false)
    /// Every window handed out, while it lives.
    private let windows = Mutex<[Held]>([])
    /// Every Session the fake's Remotes hold, the most recently begun first.
    private let sessions = Mutex(FakeSession.canned)
    /// The Remotes held that have yet to answer with their Sessions, which they never do.
    private let unanswered: [String]
    /// What it was told of the front, in order: true as the app came to it and false as it left.
    let toldOfFront = Mutex<[Bool]>([])
    /// Typed per-scene transitions reported by `AppFollower`, in order.
    let reportedSceneStates = Mutex<[(String, AppSceneState)]>([])
    /// Latest per-scene state across windows and whether the app is currently in the foreground.
    private let sceneTracker = Mutex<(scenes: [String: AppSceneState], foreground: Bool)>(([:], false))
    /// Number of times `backgroundTimeExpired()` was called.
    let backgroundExpiryCount = Atomic<Int>(0)
    /// Typed network path updates received, in order.
    let receivedNetworkPaths = Mutex<[NetworkPathUpdate]>([])
    /// Synthetic LAN discovery state held by the fake core.
    private struct FakeLanDiscoveryState: Sendable {
      var stagedEnabled = true
      var isForeground = false
      var hasPath = true
      var lastPathGeneration: UInt64 = 0
      var lastNetworkPath: NetworkPathUpdate?
      var permission: LanDiscoveryPermission = .unknown
      var browseGeneration: UInt64 = 1
      var matchedInstances: Set<String> = []
      var resolved: [LanResolvedService] = []
      var removed: [(String, UInt32, UInt64)] = []
    }
    private let lanDiscoveryState = Mutex(FakeLanDiscoveryState())
    private let lanDiscoveryListeners = Listeners<LanDiscoveryDirective>()
    /// Remotes currently running an explicit synthetic connectivity check.
    private let checkingRemotes = Mutex<Set<String>>([])
    private let checkedRemotes = Mutex<Set<String>>([])
    /// Number of synthetic connectivity checks executed (for unit-test coalescing assertions).
    let connectivityCheckCount = Atomic<Int>(0)
    /// The Remotes held that read Unreachable, and why.
    private let unreachable: Mutex<[String: UnreachableHint]>
    /// The Remotes held that answer but that the phone and they no longer work together across, and which side is to
    /// be updated: `.updateApp` or `.updateServer`.
    private let behind: Mutex<[String: UnreachableHint]>
    /// Those of them updated since they last answered, which work with the phone again once asked.
    private let updated: Set<String>
    /// That a Remote is newer than the app, which every window says, a window made later included.
    let newer: Notice?
    /// How far the workstation's Models have been read.
    private let modelsStand: Mutex<FakeModels.Standing>
    /// How long trying a Remote again takes to answer: a moment, or as long as a UI test needs, as
    /// `--trying-takes <seconds>` makes it.
    private let tryingTakes: Duration

    /// Each composer's draft, and whether an act is under way.
    let acts: FakeActs
    /// The tree of the Session whose Agent delegates, which every Session of it reads.
    private let tree: FakeTree
    /// Whether the phone holds the Sidekick's Session `FakeSidekick` makes the tree of.
    private let sidekick: Bool
    /// Whether the workstation's Agents run on an ACP Provider that takes no steer.
    private let onAnAcpProvider: Bool

    /// What each Remote held lets the phone do, by its name: everything, where nothing is said of it here.
    private let limits: Mutex<[String: FakeAccess]>
    /// The Sessions that run unrestricted, past the routine work their Remote holds the phone to.
    private let unrestricted: Set<String>

    /// How this phone stands at each relay it is logged in at, by its address.
    private let relayStandings: Mutex<[String: FakeRelayStanding]>
    /// The Remotes, by name, also reached through `relay`.
    private let relayed: Mutex<Set<String>>
    /// How long after the fake opens its workstation turns the relay on or off, in `relayTurnedOn` and
    /// `relayTurnedOff`: `--relay-told-after <seconds>` makes it as long as a UI test needs.
    private let relayToldAfter: Duration
    /// The logins under way, each given up as the app leaves the front.
    private let loggingIn = Mutex<[Int: FakeLogin]>([:])
    private let nextLogin = Atomic<Int>(0)
    /// How long a login waits before the fake's relay confirms it: `--login-confirms-after <seconds>` makes it as long
    /// as a UI test needs.
    private let loginConfirms: Duration

    /// The fake beginning as `scenario` says, its relay confirming a login after `loginConfirmsAfter` where given, and
    /// keeping its drafts in the file `keepingDraftsIn` names from one run to the next, where one is named.
    public init(_ scenario: Scenario, loginConfirmsAfter: Duration? = nil, keepingDraftsIn drafts: URL? = nil) {
      self.scenario = scenario
      acts = FakeActs(keepingDraftsIn: drafts)
      device = Mutex(Self.device(in: scenario))
      // The laptop is too old to say, as it is to say which Agent a new Session would get, but where it limits the phone.
      let limits: [String: FakeAccess] =
        switch scenario {
        case .limited: ["workstation": .observe, "laptop": .operate, "homelab": .paused]
        case .acpLimited: ["workstation": .operate]
        default: ["laptop": .unsaid]
        }
      self.limits = Mutex(limits)
      unrestricted = scenario == .limited ? ["laptop-key/4", "laptop-key/5"] : []
      let relayScenarios: [Scenario] = [.relayLogin, .relayed, .loginNeeded, .otherAccount, .relayTurnedOff]
      relayed = Mutex(relayScenarios.contains(scenario) ? ["workstation"] : [])
      let standings: [String: FakeRelayStanding] =
        switch scenario {
        case .relayed, .relayTurnedOff: [Self.relay: .loggedIn("octocat (github)")]
        case .otherAccount: [Self.relay: .otherAccount("hubot (github)")]
        default: [:]
        }
      relayStandings = Mutex(standings)
      let arguments = ProcessInfo.processInfo.arguments
      if let loginConfirmsAfter {
        loginConfirms = loginConfirmsAfter
      } else if let flag = arguments.firstIndex(of: "--login-confirms-after"), arguments.indices.contains(flag + 1),
        let seconds = Double(arguments[flag + 1])
      {
        loginConfirms = .seconds(seconds)
      } else {
        loginConfirms = .seconds(3)
      }
      if let flag = arguments.firstIndex(of: "--relay-told-after"), arguments.indices.contains(flag + 1),
        let seconds = Double(arguments[flag + 1])
      {
        relayToldAfter = .seconds(seconds)
      } else {
        relayToldAfter = .seconds(3)
      }
      let waits: FakeTree.Waits =
        switch scenario {
        case .subagentWaits: .one
        case .subagentsWait: .several
        case .longSubagentName: .longNamed
        default: .none
        }
      tree = FakeTree(
        reading: scenario == .unreadTree ? .never : scenario == .unreadableTree ? .fails : .lands, waits: waits,
        refusesStops: scenario == .subagentStopRefused,
        spansServers: scenario == .remoteSubagents || scenario == .cappedSubagent, held: scenario == .cappedSubagent)
      let remotes: [ServerRow] =
        switch scenario {
        case .fresh, .named, .pairAgain: []
        case .paired, .offline, .unreadTree, .unreadableTree, .subagentStopRefused, .subagentWaits, .subagentsWait,
          .longSubagentName, .composing, .modelsLoading, .modelsUnread, .acpProvider, .acpLimited, .relayLogin,
          .relayed, .loginNeeded, .otherAccount,
          .relayTurnedOn,
          .relayTurnedOff, .lastRemovedThere, .longSession, .pausedThere, .mermaid, .visuals:
          [Self.workstation(named: "workstation")]
        case .several, .reaching, .unreachable, .sidekick, .releases, .oneTooOld, .updatedSince, .turnsTooOld,
          .removedThere, .remoteSubagents,
          .cappedSubagent,
          .limited:
          [Self.workstation(named: "workstation"), Self.laptop, Self.homelab]
        case .emptyServer: [Self.scratch]
        case .networkMap, .authorisedNetwork:
          [Self.workstation(named: "Studio"), Self.laptop, Self.homelab, Self.scratch]
        case .crowdedNetworkMap:
          [
            Self.workstation(named: "Studio"),
            Self.laptop,
            Self.homelab,
            Self.scratch,
            Self.workstation(
              named: "buildbox",
              fingerprint: "1111222233334444555566667777888899990000aaaabbbbccccddddeeee1111"),
            Self.workstation(
              named: "render",
              fingerprint: "222233334444555566667777888899990000aaaabbbbccccddddeeeeffff2222"),
            Self.workstation(
              named: "storage",
              fingerprint: "33334444555566667777888899990000aaaabbbbccccddddeeeeffff11113333"),
            Self.workstation(
              named: "bench",
              fingerprint: "4444555566667777888899990000aaaabbbbccccddddeeeeffff111122224444"),
          ]
        }
      sidekick = scenario == .sidekick
      onAnAcpProvider = scenario == .acpProvider || scenario == .acpLimited
      let recents: [FakeModels.Combination] =
        switch scenario {
        case .acpProvider: []
        case .acpLimited: FakeModels.acpRecents
        default: FakeModels.recents
        }
      recentModels = Mutex(recents)
      modelsStand = Mutex(
        scenario == .modelsLoading
          ? .loading : scenario == .modelsUnread ? .unread("Codex did not answer in time") : .read)
      held = Mutex(remotes)
      unanswered = scenario == .reaching ? ["homelab"] : []
      let unreachable: [String: UnreachableHint] =
        switch scenario {
        case .unreachable: ["homelab": .localNetwork]
        case .offline: ["workstation": .noNetwork]
        case .loginNeeded: ["workstation": .loginNeeded]
        case .otherAccount: ["workstation": .otherAccount]
        default: [:]
        }
      self.unreachable = Mutex(unreachable)
      if let flag = arguments.firstIndex(of: "--trying-takes"), arguments.indices.contains(flag + 1),
        let seconds = Double(arguments[flag + 1])
      {
        tryingTakes = .seconds(seconds)
      } else {
        tryingTakes = .milliseconds(400)
      }
      let behind: [String: UnreachableHint] =
        switch scenario {
        case .releases: ["laptop": .updateApp, "homelab": .updateServer]
        case .oneTooOld, .updatedSince: ["homelab": .updateServer]
        default: [:]
        }
      self.behind = Mutex(behind)
      updated = scenario == .updatedSince ? ["homelab"] : []
      newer =
        scenario == .releases
        ? Notice(id: 1, words: "workstation runs a newer Shaman; some things may not show") : nil
      if scenario == .several || scenario == .reaching || scenario == .unreachable || scenario == .sidekick
        || scenario == .releases || scenario == .oneTooOld || scenario == .updatedSince || scenario == .remoteSubagents
        || scenario == .cappedSubagent || scenario == .limited
      {
        choose("workstation", workspace: nil)
      }
      if scenario == .removedThere || scenario == .turnsTooOld {
        choose("laptop", workspace: nil)
        choose("workstation", workspace: nil)
      }
      if scenario == .turnsTooOld {
        var token: Int32 = 0
        notify_register_dispatch(Self.tooOld, &token, .main) { [weak self] _ in
          guard let self, let next = self.heldNames().first(where: { !self.isBehind($0) }) else { return }
          self.turnsTooOld(next)
        }
      }
      if scenario == .removedThere || scenario == .lastRemovedThere {
        // `--removed-after <seconds>` makes the moment as long as a UI test needs.
        var after = Duration.seconds(3)
        if let flag = arguments.firstIndex(of: "--removed-after"), arguments.indices.contains(flag + 1),
          let seconds = Double(arguments[flag + 1])
        {
          after = .seconds(seconds)
        }
        Task { [weak self] in
          try? await Task.sleep(for: after)
          guard let self, let row = self.held.withLock({ $0.first { $0.name == "workstation" } }) else { return }
          self.forget(row, removedThere: true)
        }
      }
      if scenario == .pausedThere {
        for (said, access) in [(Self.pause, FakeAccess.paused), (Self.resume, .full)] {
          var token: Int32 = 0
          notify_register_dispatch(said, &token, .main) { [weak self] _ in
            self?.limit("workstation", to: access)
          }
        }
      }
      if scenario == .networkMap || scenario == .authorisedNetwork || scenario == .crowdedNetworkMap {
        let mapNotifications: [(String, @Sendable (FakeCore) -> Void)] = [
          (Self.mapHandoff, { $0.triggerNetworkMapHandoff() }),
          (Self.mapReplace, { $0.triggerNetworkMapReplacement() }),
          (Self.mapWake, { $0.triggerNetworkMapWake() }),
          (Self.mapFresh, { $0.triggerNetworkMapFresh() }),
          (Self.mapDenyLocalNetwork, { $0.triggerNetworkMapLocalNetworkDenied() }),
          (Self.mapAllowLocalNetwork, { $0.triggerNetworkMapLocalNetworkAllowed() }),
          (Self.mapRevokeStudio, { $0.triggerNetworkMapRevokeStudio() }),
          (Self.mapStaleStudio, { $0.triggerNetworkMapStaleStudio() }),
          (Self.mapDisagree, { $0.triggerNetworkMapDisagreement() }),
          (Self.mapRestoreRemote, { $0.triggerNetworkMapRestoreRemote() }),
          (Self.mapLowDataOn, { $0.triggerNetworkMapLowDataMode(true) }),
          (Self.mapLowDataOff, { $0.triggerNetworkMapLowDataMode(false) }),
          (Self.mapBackgroundReturn, { $0.triggerNetworkMapBackgroundReturn() }),
        ]
        for (name, action) in mapNotifications {
          var token: Int32 = 0
          notify_register_dispatch(name, &token, .main) { [weak self] _ in
            guard let self else { return }
            action(self)
          }
        }
      }
      if [.composing, .modelsLoading, .modelsUnread, .acpProvider, .acpLimited, .pausedThere, .limited]
        .contains(scenario)
      {
        choose("workstation", workspace: "shaman")
      }
      if scenario == .modelsLoading || scenario == .modelsUnread {
        choose(FakeModels.recents[1])
      }
      if scenario == .modelsLoading {
        var token: Int32 = 0
        notify_register_dispatch(Self.modelsRead, &token, .main) { [weak self] _ in self?.readModels() }
      }
      if sidekick {
        sessions.withLock { $0 = FakeSidekick.listed + $0 }
      }
      if scenario == .longSession {
        sessions.withLock { $0 = FakeLong.listed + $0 }
      }
      if scenario == .mermaid {
        sessions.withLock { $0 = FakeConversation.mermaidSessions + $0 }
      }
      if scenario == .visuals {
        sessions.withLock { $0 = FakeConversation.visualSessions + $0 }
      }
      if scenario == .relayTurnedOn || scenario == .relayTurnedOff {
        let after = relayToldAfter
        let on = scenario == .relayTurnedOn
        Task { [weak self] in
          try? await Task.sleep(for: after)
          self?.workstationServesThroughRelay(on)
        }
      }
    }

    /// The workstation lists its Models, as the core follows its catalog.
    func readModels() {
      modelsStand.withLock { $0 = .read }
      tellWindows { $0.tellLanding() }
    }

    /// The Remote `name` is found too old for the app, as the core hears it refused: each window's Landing that stands
    /// there leaves it.
    func turnsTooOld(_ name: String) {
      behind.withLock { $0[name] = .updateServer }
      tellServers()
      tellWindows { window in
        window.leaveOneTooOld()
        window.moved()
        window.tellListing()
      }
    }

    /// What the Remote `name` lets the phone do now.
    func access(of name: String) -> FakeAccess {
      limits.withLock { $0[name] ?? .full }
    }

    /// Whether any Remote held lets the phone begin a Session.
    func canBegin() -> Bool {
      heldNames().contains { access(of: $0).withheld("") == nil }
    }

    /// The Remote `name` tells the phone it lets it do what `access` says from now on, as the core follows it: whatever
    /// shows it shows it again, and every Session open on it says so.
    func limit(_ name: String, to access: FakeAccess) {
      limits.withLock { $0[name] = access }
      tellServers()
      tellWindows { window in
        window.limitSessions(on: name, to: access)
        window.moved()
        window.tellListing()
      }
    }

    /// The workstation tells the phone it Serves through the relay, or no longer does, as the core follows what a
    /// Remote tells.
    private func workstationServesThroughRelay(_ serves: Bool) {
      relayed.withLock { relayed in
        if serves {
          relayed.insert("workstation")
        } else {
          relayed.remove("workstation")
        }
      }
      tellServers()
      tellWindows { $0.tellListing() }
    }

    public func window(kept: String?) -> any WindowCore {
      let window = FakeWindow(over: self)
      if let kept {
        window.restore(kept)
      }
      return window
    }

    private let windowsMade = Atomic<Int>(0)

    /// The number of the next window made over this fake.
    func nextWindow() -> Int {
      windowsMade.add(1, ordering: .relaxed).newValue
    }

    /// How many windows have been made over this fake, for a test to see none is made that never stands.
    var windowCount: Int { windowsMade.load(ordering: .relaxed) }

    /// What was last half given each Questionnaire, by its Session and its reference, for the fake's life.
    private let halfAnswers = Mutex<[String: HalfAnswered]>([:])

    public func halfAnswered(_ questionnaire: String, of session: String) -> HalfAnswered? {
      halfAnswers.withLock { $0["\(session) \(questionnaire)"] }
    }

    public func keepHalfAnswered(_ answers: HalfAnswered, to questionnaire: String, of session: String) {
      halfAnswers.withLock { $0["\(session) \(questionnaire)"] = answers }
    }

    public func forgetHalfAnswered(_ questionnaire: String, of session: String) {
      _ = halfAnswers.withLock { $0.removeValue(forKey: "\(session) \(questionnaire)") }
    }

    /// What was said while no window lived, which the first window to come says, and no other.
    private let unclaimed = Mutex<[String]>([])

    /// What was said while no window lived, taken by the window asking, the first to come.
    func takeUnclaimed() -> [String] {
      unclaimed.withLock { unclaimed in
        defer { unclaimed.removeAll() }
        return unclaimed
      }
    }

    /// Tells `window`, made over this fake, of what changes, while it lives.
    func hold(_ window: FakeWindow) {
      windows.withLock { windows in
        windows.removeAll { $0.window == nil }
        windows.append(Held(window: window))
      }
    }

    /// Has every window that lives do `tell`.
    private func tellWindows(_ tell: (FakeWindow) -> Void) {
      for window in windows.withLock({ $0.compactMap(\.window) }) {
        tell(window)
      }
    }

    public func settle(_ session: String) async throws(ActError) {
      try await settling(session, to: true)
    }

    public func unsettle(_ session: String) async throws(ActError) {
      try await settling(session, to: false)
    }

    /// The Prompt each Session begun from the Landing was begun with, by the Session.
    private let begun = Mutex<[String: String]>([:])
    /// How many Sessions have been begun from the Landing.
    private let begunCount = Atomic<Int>(0)

    /// The number of the next Session begun from a Landing, in any window.
    func nextBegun() -> Int {
      begunCount.add(1, ordering: .relaxed).newValue
    }

    /// Lists the Session `session` the fake's Server made from the Prompt `text`, on `remote` in `workspace`, first.
    func list(_ session: String, begunWith text: String, on remote: String, in workspace: String) {
      begun.withLock { $0[session] = text }
      sessions.withLock {
        $0.insert(
          FakeSession(
            id: session, remote: remote, workspace: workspace, title: text, glyph: nil, checkout: nil,
            standing: .working, running: 0, moved: 0, settled: false, reads: .working), at: 0)
      }
      tellWindows { $0.tellListing() }
    }

    /// The combinations Sessions were last begun with on the workstation, the latest first: those the phone opened
    /// with, as its scenario has them, and ahead of them each one a Session has been begun with since.
    private let recentModels: Mutex<[FakeModels.Combination]>

    /// What a window whose Landing stands at `remote` chooses its Agent among, where that Remote names one and lists
    /// its Models, as the workstation alone does: an ACP Provider's two Models where it runs its Agents on one, and
    /// three Native Providers' otherwise. Nothing is chosen where that Remote lets the phone begin no Session, and no
    /// mode where it holds the phone to a limit.
    func models(on remote: String) -> FakeModels.Choosing? {
      let named = held.withLock { $0.count > 1 } ? remote : "the server"
      let access = access(of: remote)
      guard remote == "workstation", access.withheld(named) == nil, modelsStand.withLock({ $0.waits == nil }) else {
        return nil
      }
      return FakeModels.Choosing(
        catalog: onAnAcpProvider ? FakeModels.acp : FakeModels.native, recents: recentModels.withLock { $0 },
        whyNoModes: access.whyModesNotAllowed(named))
    }

    /// Keeps `combination`, which a Session was just begun with, first among the ones kept, and no more of them than
    /// the core keeps.
    func beganWith(_ combination: FakeModels.Combination) {
      recentModels.withLock { recents in
        recents.removeAll { $0 == combination }
        recents.insert(combination, at: 0)
        recents = Array(recents.prefix(FakeModels.kept))
      }
      tellWindows { $0.tellLanding() }
    }

    /// The Landing of a window that stands at `remote`, in `workspace` where it stands in one and `finding` it where it
    /// has yet to, offering `remotes` to begin on, saying `note`, its model selector as `models` stands, with `chosen`
    /// chosen, as the core would show it: naming the Remote only beside others, and not where `remotes` does.
    func landing(
      on remote: String, in workspace: String?, finding: Bool, remotes: LandingRemotes?, note: String?,
      models: FakeModels.Choosing?, chosen: FakeModels.Combination?
    ) -> Landing {
      let named = held.withLock { $0.count > 1 }
      let listed = workspace.flatMap { FakeWorkspace.find(remote, $0) }
      let cut = unreachable.withLock { $0[remote] != nil }
      let access = access(of: remote)
      let withheld = access.withheld(named ? remote : "the server")
      let workingCopy = workspace != nil && listed.map({ if case .bare = $0.source { true } else { false } }) == true
      let apart = self.apart(remote)
      let beginsThere = workspace != nil && !cut && !workingCopy && apart == nil && withheld == nil
      let waits =
        beginsThere && chosen != nil && remote == "workstation" ? modelsStand.withLock { $0.waits } : nil
      // The selector says the Agent where it stands, and what a Server would give isn't known while it is apart.
      let agent = models == nil && waits == nil && !cut && apart == nil ? self.agent(on: remote) : nil
      return Landing(
        title: "New session",
        place: ((named && remotes == nil ? [remote] : []) + [workspace].compactMap { $0 }).joined(separator: " · "),
        remotes: remotes,
        workspace: workspace.map {
          LandingWorkspace(
            id: FakeWorkspace.reference(remote, $0), glyph: listed?.glyph, name: $0,
            description: listed?.description)
        },
        finding: finding && !cut && apart == nil && withheld == nil ? "Finding a workspace…" : nil,
        asks: workspace == nil && !finding
          ? "Choose a workspace\(named && remotes == nil ? " on \(remote)" : "") to begin in." : nil,
        elsewhere: "Begin somewhere else",
        worktree: workspace == nil ? nil : listed?.worktree,
        workingCopy: workingCopy ? FakeWorkspace.workingCopy : nil,
        models: models?.selector,
        agent: agent?.words,
        waits: waits,
        providerGlyph: agent?.glyph,
        unreachable: cut
          ? "\(named ? remote : "The server") is unreachable. Nothing begins there until it answers."
          : apart.map { "\($0). Nothing begins there until then." },
        note: note, tag: access.tag, withheld: withheld, placeholder: "Message",
        canSend: beginsThere && waits == nil,
        draft: FakeOpenedSession.landingDraft)
    }

    /// The Workspace Picker as the core would show it in a window whose Landing stands in `chosen`, searched for
    /// `query`.
    func picker(chosen: (String, String)?, query: String) -> WorkspacePicker {
      FakeWorkspace.picker(
        on: held.withLock { $0.map(\.name) }, unanswered: unanswered,
        unreachable: Set(unreachable.withLock { $0.keys }), chosen: chosen, query: query,
        access: limits.withLock { $0 })
    }

    /// The Agent the fake's Remote `remote` says a new Session would get, in words and led by its Provider's glyph:
    /// the home lab has no Provider able to serve, and the laptop is too old to say.
    private func agent(on remote: String) -> (words: String, glyph: String?)? {
      switch remote {
      case "workstation":
        onAnAcpProvider
          ? ("Gemini CLI · Gemini 3 Pro", FakeProvider.acp) : ("Claude · Fable 5.2 · high", FakeProvider.claude)
      case "homelab": ("Agent unavailable", nil)
      default: nil
      }
    }

    /// Opens `session`, `apart` from any tree, as the listing opens it, or pushed from inside the tree it is one of.
    func open(_ session: String, apart: Bool = true) -> FakeOpenedSession {
      if let text = begun.withLock({ $0[session] }), let found = sessions.withLock({ $0.first { $0.id == session } }) {
        let place = ((held.withLock { $0.count > 1 } ? [found.remote] : []) + [found.workspace])
          .joined(separator: " · ")
        return FakeOpenedSession(begun: session, text: text, place: place, acts: acts)
      }
      let remotes = held.withLock { $0.map(\.name) }
      let found = sessions.withLock { $0.first { $0.id == session && remotes.contains($0.remote) } }
      let cut = found.map { found in unreachable.withLock { $0[found.remote] != nil } } ?? false
      // A Subagent's Session is listed nowhere, and is read from its tree.
      let delegated = FakeTree.member(session) != nil && remotes.contains("workstation")
      let gone = SessionFrame(
        title: "", place: "", tags: [], gone: "This session no longer exists", bar: nil, composer: nil, withheld: nil,
        queued: [],
        intervention: nil, tree: nil, watchControls: nil, waiting: [], steppedBack: false,
        serverReachable: false, sessionsReadable: false)
      // Only the workstation's Agents run on the ACP Provider.
      let steers = !(onAnAcpProvider && found?.remote == "workstation")
      var listed = found?.frame(originNamed: remotes.count > 1, unreachable: cut, steers: steers, now: Date())
      // A Subagent of the Sidekick's is listed nowhere, and is read from its tree.
      let spawned = sidekick ? FakeSidekick.frame(of: session) : nil
      if sidekick && session == FakeSidekick.top {
        listed?.tree = FakeSidekick.button
        listed?.watchControls = nil
      }
      let frame =
        FakeTree.holds(session) && (found != nil || delegated)
        ? tree.frame(of: session, top: listed ?? gone, apart: apart) : listed ?? spawned ?? gone
      // A Session on a Remote yet to answer is never read: its loading mark stands.
      let read =
        found.flatMap { unanswered.contains($0.remote) ? nil : $0.reads }
        ?? (delegated ? .delegating : spawned != nil ? .settled : nil)
      if FakeTree.holds(session) && read != nil {
        tree.opening()
      }
      // A Session on a Remote across the gap is never read: why stands where its conversation would, and its
      // composer takes nothing.
      if let found, let why = self.apart(found.remote) {
        var cut = frame
        cut.composer?.unreachable = "\(why). Nothing sent goes anywhere until then."
        cut.composer?.canSend = false
        cut.bar = nil
        return FakeOpenedSession(
          session: session, frame: cut, scenario: nil, acts: acts,
          unread: "This session cannot be read yet. \(why), and it is read as soon as it can be.")
      }
      return FakeOpenedSession(
        session: session, frame: frame, scenario: read, unreachable: cut,
        steers: steers, acts: acts, tree: FakeTree.holds(session) && read != nil ? tree : nil,
        sidekick: sidekick && FakeSidekick.holds(session), apart: apart,
        access: session.split(separator: "/").first.map { access(of: String($0.dropLast(4))) } ?? .full,
        named: remotes.count > 1 ? String(session.prefix { $0 != "/" }.dropLast(4)) : "the server",
        unrestricted: unrestricted.contains(session))
    }

    public func actsUnderWay() -> AsyncStream<Bool> {
      acts.stream()
    }

    /// Gives `text` back to the composer of `session` as the core does after a failed send, for a test to see what
    /// the field makes of it.
    static func giveBack(_ text: String, in window: FakeWindow, to session: String) {
      window.fake.acts.giveBack(text, to: session)
    }

    /// Every Remote read again answers but where the phone has no network, after a moment.
    public func tryAgain(_ remote: String) async throws(ActError) {
      try? await Task.sleep(for: tryingTakes)
      let names = held.withLock { $0.filter { $0.fingerprint == remote }.map(\.name) }
      guard let name = names.first else {
        throw .Gone(message: "This phone is no longer paired with that server")
      }
      try refuseBehind(name)
      let loggedIn = relayStandings.withLock { $0[Self.relay] }.map { if case .loggedIn = $0 { true } else { false } }
      let stillUnreachable = unreachable.withLock { unreachable -> String? in
        switch unreachable[name] {
        case .noNetwork: return "This phone has no network connection"
        case .loginNeeded, .otherAccount: if loggedIn != true { return "No way to the server answered" }
        default: break
        }
        unreachable[name] = nil
        return nil
      }
      if let stillUnreachable {
        throw .Unreachable(message: stillUnreachable)
      }
      tellWindows { window in
        window.tellListing()
        window.find()
        window.tellLanding()
        window.tellWorkspaces()
      }
    }

    /// Refuses the Remote `name` where it and the phone no longer work together, naming the side to update.
    private func refuseBehind(_ name: String) throws(ActError) {
      if let why = apart(name) {
        throw .Refused(message: "\(why), and the pairing works again")
      }
    }

    /// Whether the Remote `name` and the phone no longer work together.
    func isBehind(_ name: String) -> Bool {
      behind.withLock { $0[name] != nil }
    }

    /// Why the Remote `name` and the phone no longer work together, naming the side to update, where they don't.
    func apart(_ name: String) -> String? {
      let named = heldNames().count > 1 ? shown(name) : "The server"
      return switch behind.withLock({ $0[name] }) {
      case nil: nil
      case .updateApp: "\(named) no longer works with an app as old as this one: update the app"
      default: "\(named) runs a Shaman too old to work with this app: update Shaman there"
      }
    }

    /// Where a Landing goes from the Remote `name`, too old to work with: the one chosen before it that the phone can
    /// speak with, else another held that it can.
    func next(after name: String) -> String? {
      let held = heldNames()
      let chosen = remembered.withLock { $0.remotes.filter(held.contains) }
      return (chosen + held).first { $0 != name && !isBehind($0) }
    }

    /// Asks the Remote `name`, across releases from the phone, again, which refuses it after a moment as it did, but
    /// where it was updated since, when it works with the phone again wherever it is shown.
    func askAgain(_ name: String) async throws(ActError) {
      try? await Task.sleep(for: tryingTakes)
      if updated.contains(name), behind.withLock({ $0.removeValue(forKey: name) }) != nil {
        tellServers()
        tellWindows { window in
          window.moved()
          window.tellListing()
        }
      }
      try refuseBehind(name)
    }

    public func cameToFront() {
      toldOfFront.withLock { $0.append(true) }
      let directive = lanDiscoveryState.withLock { state -> LanDiscoveryDirective in
        if !state.isForeground {
          state.isForeground = true
          state.browseGeneration += 1
          if state.permission == .denied {
            state.permission = .unknown
          }
        }
        return makeLanDiscoveryDirective(state)
      }
      lanDiscoveryListeners.tell(directive)
    }

    /// Every draft is kept, and every login under way given up, as the core does both.
    public func leftFront() {
      toldOfFront.withLock { $0.append(false) }
      let directive = lanDiscoveryState.withLock { state -> LanDiscoveryDirective in
        if state.isForeground {
          state.isForeground = false
          state.browseGeneration += 1
        }
        return makeLanDiscoveryDirective(state)
      }
      lanDiscoveryListeners.tell(directive)
      acts.keepDrafts()
      let given = loggingIn.withLock { logins in
        defer { logins.removeAll() }
        return Array(logins.values)
      }
      for login in given {
        login.task.cancel()
        login.continuation.yield(
          .failed(
            title: login.title,
            message: "The login was given up as Shaman left the screen. Log in again for a new code.",
            again: "Try again"))
      }
      if !given.isEmpty {
        tellServers()
      }
    }

    public func reportSceneState(_ sceneId: String, state: AppSceneState) {
      reportedSceneStates.withLock { $0.append((sceneId, state)) }
      let transition: Bool? = sceneTracker.withLock { tracker in
        if state == .disconnected {
          tracker.scenes.removeValue(forKey: sceneId)
        } else {
          tracker.scenes[sceneId] = state
        }
        let anyActive = tracker.scenes.values.contains(.foregroundActive)
        let anyForeground = tracker.scenes.values.contains {
          $0 == .foregroundActive || $0 == .foregroundInactive
        }
        if !tracker.foreground, anyActive {
          tracker.foreground = true
          return true
        }
        if tracker.foreground, !anyForeground {
          tracker.foreground = false
          return false
        }
        return nil
      }
      if let entered = transition {
        entered ? cameToFront() : leftFront()
      }
    }

    public func backgroundTimeExpired() {
      backgroundExpiryCount.wrappingAdd(1, ordering: .acquiringAndReleasing)
      acts.keepDrafts()
    }

    /// The fake's network never changes its canned reachability, while still forwarding typed path changes to LAN
    /// discovery with monotonic generation fencing and policy-failure handling.
    public func networkPathUpdated(_ update: NetworkPathUpdate) {
      receivedNetworkPaths.withLock { $0.append(update) }
      let changed = lanDiscoveryState.withLock { state -> LanDiscoveryDirective? in
        if update.generation > 0, update.generation < state.lastPathGeneration {
          return nil
        }
        if update.generation > state.lastPathGeneration {
          state.lastPathGeneration = update.generation
        }
        let previous = state.lastNetworkPath
        let routeChanged: Bool =
          if let previous {
            previous.hasPath != update.hasPath
              || previous.interfaceSignature != update.interfaceSignature
              || previous.interfaces != update.interfaces
              || previous.gateways != update.gateways
              || previous.supportsIpv4 != update.supportsIpv4
              || previous.supportsIpv6 != update.supportsIpv6
              || previous.hasVpn != update.hasVpn
              || previous.unsatisfiedReason != update.unsatisfiedReason
          } else {
            false
          }
        let policyDenied = update.unsatisfiedReason == .localNetworkDenied
        let permissionChanged = policyDenied && state.permission != .denied
        if previous != nil, !routeChanged, !permissionChanged {
          state.lastNetworkPath = update
          return nil
        }
        let hadPrevious = previous != nil
        state.hasPath = update.hasPath
        state.lastNetworkPath = update
        if policyDenied {
          state.permission = .denied
        }
        if hadPrevious && routeChanged || !update.hasPath || permissionChanged {
          state.browseGeneration += 1
        }
        return makeLanDiscoveryDirective(state)
      }
      if let directive = changed {
        lanDiscoveryListeners.tell(directive)
      }
    }

    @discardableResult
    public func noteSystemWake() -> LanDiscoveryDirective {
      let directive = lanDiscoveryState.withLock { state -> LanDiscoveryDirective in
        state.browseGeneration += 1
        if state.permission == .denied {
          state.permission = .unknown
        }
        return makeLanDiscoveryDirective(state)
      }
      lanDiscoveryListeners.tell(directive)
      tellServers()
      return directive
    }

    @discardableResult
    public func setLanDiscoveryStagedEnabled(_ enabled: Bool) -> LanDiscoveryDirective {
      let directive = lanDiscoveryState.withLock { state -> LanDiscoveryDirective in
        if state.stagedEnabled != enabled {
          state.stagedEnabled = enabled
          if !enabled {
            state.browseGeneration += 1
          }
        }
        return makeLanDiscoveryDirective(state)
      }
      lanDiscoveryListeners.tell(directive)
      tellServers()
      return directive
    }

    public func lanDiscoveryDirective() -> LanDiscoveryDirective {
      lanDiscoveryState.withLock { makeLanDiscoveryDirective($0) }
    }

    public func lanDiscoveryDirectives() -> AsyncStream<LanDiscoveryDirective> {
      lanDiscoveryListeners.stream(now: lanDiscoveryDirective())
    }

    public func matchLanDiscoveryInstance(
      instanceName: String, interfaceIndex: UInt32, interfaceName: String, browseGeneration: UInt64
    ) -> LanMatchDecision {
      lanDiscoveryState.withLock { state in
        guard state.stagedEnabled, state.isForeground, state.hasPath, state.permission != .denied,
          state.browseGeneration == browseGeneration
        else {
          return .staleOrInactive
        }
        guard interfaceIndex != 0, !interfaceName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
          return .noMatch
        }
        return state.matchedInstances.contains(instanceName.lowercased()) ? .match : .noMatch
      }
    }

    @discardableResult
    public func reportLanDiscoveryResolved(_ service: LanResolvedService) -> LanIngestReport {
      lanDiscoveryState.withLock { state in
        guard state.stagedEnabled, state.permission != .denied else {
          return LanIngestReport(
            status: .rejectedPolicyDisabled, admittedCount: 0, changedRemoteCount: 0, skippedProxyCount: 0,
            skippedIneligibleOrOffLinkCount: 0)
        }
        guard state.isForeground, state.hasPath, state.browseGeneration == service.browseGeneration else {
          return LanIngestReport(
            status: .rejectedStaleGeneration, admittedCount: 0, changedRemoteCount: 0, skippedProxyCount: 0,
            skippedIneligibleOrOffLinkCount: 0)
        }
        guard service.interface.index != 0, !service.interface.name.isEmpty,
          !service.interface.onLinkPrefixes.isEmpty
        else {
          return LanIngestReport(
            status: .rejectedUncertainConfinement, admittedCount: 0, changedRemoteCount: 0, skippedProxyCount: 0,
            skippedIneligibleOrOffLinkCount: 0)
        }
        guard service.tcpPort != 0 else {
          return LanIngestReport(
            status: .rejectedZeroPort, admittedCount: 0, changedRemoteCount: 0, skippedProxyCount: 0,
            skippedIneligibleOrOffLinkCount: 0)
        }
        guard state.matchedInstances.contains(service.instanceName.lowercased()) else {
          return LanIngestReport(
            status: .rejectedUnmatchedInstance, admittedCount: 0, changedRemoteCount: 0, skippedProxyCount: 0,
            skippedIneligibleOrOffLinkCount: 0)
        }
        state.resolved.append(service)
        return LanIngestReport(
          status: .admitted, admittedCount: UInt32(service.addresses.count), changedRemoteCount: 1,
          skippedProxyCount: 0, skippedIneligibleOrOffLinkCount: 0)
      }
    }

    @discardableResult
    public func reportLanDiscoveryRemoved(
      instanceName: String, interfaceIndex: UInt32, browseGeneration: UInt64
    ) -> UInt32 {
      lanDiscoveryState.withLock { state in
        guard state.browseGeneration == browseGeneration else { return 0 }
        state.removed.append((instanceName, interfaceIndex, browseGeneration))
        return 1
      }
    }

    @discardableResult
    public func reportLanDiscoveryPermission(_ permission: LanDiscoveryPermission) -> LanDiscoveryDirective {
      let directive = lanDiscoveryState.withLock { state -> LanDiscoveryDirective in
        let wasDenied = state.permission == .denied
        let nowDenied = permission == .denied
        state.permission = permission
        if wasDenied != nowDenied {
          state.browseGeneration += 1
        }
        return makeLanDiscoveryDirective(state)
      }
      lanDiscoveryListeners.tell(directive)
      tellServers()
      return directive
    }

    /// Configures which synthetic instance names match in tests over `FakeCore`.
    func setFakeMatchedLanInstances(_ instances: Set<String>) {
      lanDiscoveryState.withLock { $0.matchedInstances = Set(instances.map { $0.lowercased() }) }
    }

    /// Resolved services admitted by `FakeCore`, for test assertions.
    func recordedFakeLanResolutions() -> [LanResolvedService] {
      lanDiscoveryState.withLock { $0.resolved }
    }

    /// Service removals recorded by `FakeCore`, for test assertions.
    func recordedFakeLanRemovals() -> [(String, UInt32, UInt64)] {
      lanDiscoveryState.withLock { $0.removed }
    }

    private func makeLanDiscoveryDirective(_ state: FakeLanDiscoveryState) -> LanDiscoveryDirective {
      let hasRemotes = !held.withLock { $0.isEmpty }
      let shouldBrowse =
        state.stagedEnabled && state.isForeground && state.hasPath && state.permission != .denied && hasRemotes
      return LanDiscoveryDirective(
        shouldBrowse: shouldBrowse,
        browseGeneration: state.browseGeneration,
        serviceType: "_shaman._tcp",
        permission: state.permission)
    }

    private func settling(_ session: String, to settled: Bool) async throws(ActError) {
      try? await Task.sleep(for: .milliseconds(150))
      let found = sessions.withLock { sessions in
        guard let index = sessions.firstIndex(where: { $0.id == session }) else { return false }
        sessions[index].settled = settled
        if !settled {
          sessions[index].moved = 0
        }
        return true
      }
      guard found else {
        throw .Gone(message: "That session is no longer listed")
      }
      tellWindows { $0.tellListing() }
    }

    /// The names of the Remotes held, in the order paired.
    func heldNames() -> [String] {
      held.withLock { $0.map(\.name) }
    }

    /// Every Session the fake's Remotes hold.
    func listed() -> [FakeSession] {
      sessions.withLock { $0 }
    }

    /// The listing of every held Remote's Sessions, as the core would make it for a window's shelf, narrowed to `scope` and searched for `query`.
    func listing(shelf: FakeShelf, scope: FakeScope, query: String) -> Listing {
      let remotes = held.withLock { $0.map(\.name) }
      var listing = FakeSession.listing(
        of: sessions.withLock { $0 }, on: remotes, unanswered: unanswered,
        unreachable: unreachable.withLock { $0 }.merging(behind.withLock { $0 }) { held, _ in held }, shelf: shelf,
        scope: scope, query: query, access: limits.withLock { $0 }, now: Date())
      // A Remote renamed is named so where a row names its Origin.
      for (was, now) in renamed.withLock({ $0 }) {
        for index in listing.active.indices where listing.active[index].place.hasPrefix("\(was) · ") {
          listing.active[index].place = now + listing.active[index].place.dropFirst(was.count)
        }
      }
      return listing
    }

    public func thisDevice() -> AsyncStream<ThisDevice> {
      deviceListeners.stream(now: device.withLock { $0 })
    }

    public func servers() -> AsyncStream<Servers> {
      serversListeners.stream(now: currentServers())
    }

    public func networkMap() -> AsyncStream<NetworkMapSnapshot> {
      let current = mapState.withLock { state -> NetworkMapSnapshot in
        if let latest = state.latest { return latest }
        let projected = projectNetworkMapLocked(state: state)
        state.latest = projected
        return projected
      }
      return networkMapListeners.stream(now: current)
    }

    public func networkMapSensitiveDetails(_ targetId: String) -> NetworkMapSensitiveDetails? {
      mapProjector.sensitiveDetails(targetId: targetId)
    }

    public func networkMapRedactedDiagnostics(machineId: String, connectionId: String?) -> String {
      mapProjector.redactedDiagnostics(machineId: machineId, connectionId: connectionId)
    }

    /// Holds the next `networkMapRemoteConnectionDetails` call until `releaseDelayedRemoteDetailReply()` is called,
    /// allowing unit tests to verify late-reply rejection across mid-flight revocation or leaving inspection.
    public func holdNextRemoteDetailReply() {
      shouldDelayNextDetail.withLock { $0 = true }
    }

    public func releaseDelayedRemoteDetailReply() {
      let gate = delayedDetailGate.withLock { continuation -> CheckedContinuation<Void, Never>? in
        let c = continuation
        continuation = nil
        return c
      }
      gate?.resume()
    }

    public func networkMapRemoteConnectionDetails(_ targetId: String) async -> NetworkMapRemoteConnectionDetails {
      let startGen = mapState.withLock { $0.remoteGeneration }
      let shouldHold = shouldDelayNextDetail.withLock { flag -> Bool in
        let was = flag
        flag = false
        return was
      }
      if shouldHold {
        await withCheckedContinuation { continuation in
          delayedDetailGate.withLock { $0 = continuation }
        }
      }

      let state = mapState.withLock { $0 }
      let parts = targetId.split(separator: "|", maxSplits: 4).map(String.init)
      guard parts.count == 5, parts[0] == "remote-detail" else {
        return networkMapFormatRemoteDetails(
          status: .referenceExpired,
          reporterName: "server",
          detail: nil)
      }
      let reporterFp = parts[1]
      let peerFp = parts[3]
      let rows = currentServers().remotes
      let reporterName = rows.first(where: { $0.fingerprint == reporterFp })?.name ?? "Studio"

      // Reject late replies if generation moved (revocation, staleness, wake) while in flight.
      if state.remoteGeneration != startGen {
        return networkMapFormatRemoteDetails(
          status: .referenceExpired,
          reporterName: reporterName,
          detail: nil)
      }
      if reporterName == "Studio" && state.studioRevoked {
        return networkMapFormatRemoteDetails(
          status: .accessRestricted,
          reporterName: reporterName,
          detail: nil)
      }
      if reporterName == "Studio" && state.studioStale {
        return networkMapFormatRemoteDetails(
          status: .referenceExpired,
          reporterName: reporterName,
          detail: nil)
      }

      let peerLabel = peerFp == "nas-report-only-fp" ? "NAS" : (peerFp == "attic-report-only-fp" ? "attic" : "laptop")
      var observations: [NetworkMapRemoteObservationInput] = []
      if reporterName == "Studio" && (peerLabel == "NAS" || peerLabel == "attic") {
        observations.append(
          NetworkMapRemoteObservationInput(
            kind: .tailscale,
            value: "100.64.0.12:41641"))
      }
      let detail = NetworkMapRemoteDetailInput(
        primaryKind: .directQuic,
        primaryLatencyMs: 14,
        primaryResponseAgeMs: 2_000,
        backups: [
          NetworkMapBackupObservation(
            pathId: "backup-relay",
            kind: .relayQuic,
            thisDeviceCarrier: .udp,
            remoteCarrier: .udp,
            ready: true,
            awaitingValidation: false,
            lastValidationAgeMs: 15_000,
            latencyMs: 42,
            latencyAgeMs: 5_000)
        ],
        addresses: [
          NetworkMapRemoteAddressInput(
            kind: .direct,
            value: "192.168.1.40:51820",
            source: .observedEndpoint),
          NetworkMapRemoteAddressInput(
            kind: .relay,
            value: "relay.example.com",
            source: .offeredWay),
        ],
        interfaces: [
          NetworkMapRemoteInterfaceInput(
            interfaceName: "en0",
            kind: .wifi,
            detail: nil)
        ],
        observations: observations)
      return networkMapFormatRemoteDetails(
        status: .loaded,
        reporterName: reporterName,
        detail: detail)
    }

    public func triggerNetworkMapRevokeStudio() {
      updateNetworkMap { state in
        state.studioRevoked = true
        state.studioStale = false
        state.remoteGeneration &+= 1
      }
    }

    public func triggerNetworkMapStaleStudio() {
      updateNetworkMap { state in
        state.studioStale = true
        state.remoteGeneration &+= 1
      }
    }

    public func triggerNetworkMapDisagreement() {
      updateNetworkMap { state in
        state.reportsDisagree = true
        state.studioRevoked = false
        state.studioStale = false
        state.remoteGeneration &+= 1
      }
    }

    public func triggerNetworkMapRestoreRemote() {
      updateNetworkMap { state in
        state.studioRevoked = false
        state.studioStale = false
        state.reportsDisagree = false
        state.remoteGeneration &+= 1
      }
    }

    public func triggerNetworkMapHandoff() {
      updateNetworkMap { state in
        state.step = .handoff
        state.freshness = .fresh
      }
    }

    public func triggerNetworkMapReplacement() {
      updateNetworkMap { state in
        state.step = .replace
        state.freshness = .fresh
      }
    }

    public func triggerNetworkMapWake() {
      updateNetworkMap { state in
        state.freshness = .refreshing
        state.browseGeneration &+= 1
      }
    }

    public func triggerNetworkMapFresh() {
      updateNetworkMap { state in
        state.freshness = .fresh
      }
    }

    public func triggerNetworkMapLocalNetworkDenied() {
      updateNetworkMap { state in
        state.discoveryStanding = .denied
        state.browseGeneration &+= 1
      }
    }

    public func triggerNetworkMapLocalNetworkAllowed() {
      updateNetworkMap { state in
        state.discoveryStanding = .active
      }
    }

    public func triggerNetworkMapLowDataMode(_ enabled: Bool) {
      updateNetworkMap { state in
        state.lowDataMode = enabled
      }
    }

    /// Simulates backgrounding the last foreground map, withdrawing Studio's
    /// remote access, switching networks to cellular + Low Data Mode, and
    /// returning to foreground (`Refreshing network`, invalidated local paths,
    /// purged Studio-only report machines, and rejected late replies).
    public func triggerNetworkMapBackgroundReturn() {
      updateNetworkMap { state in
        state.studioRevoked = true
        state.studioStale = false
        state.lowDataMode = true
        state.freshness = .refreshing
        state.browseGeneration &+= 1
        state.remoteGeneration &+= 1
      }
    }

    private func updateNetworkMap(_ mutate: (inout FakeMapState) -> Void) {
      let snapshot = mapState.withLock { state -> NetworkMapSnapshot in
        mutate(&state)
        let projected = projectNetworkMapLocked(state: state)
        state.latest = projected
        return projected
      }
      networkMapListeners.tell(snapshot)
    }

    private func projectNetworkMapLocked(state: FakeMapState) -> NetworkMapSnapshot {
      let step = state.step
      let freshness = state.freshness
      let rows = currentServers().remotes
      let unreachableMap = unreachable.withLock { $0 }
      let checking = checkingRemotes.withLock { $0 }
      let checked = checkedRemotes.withLock { $0 }
      let serverObs: [NetworkMapServerObservation] = rows.map { row in
        let isUnreachable = unreachableMap[row.name] != nil
        let isPaused = row.access?.lowercased().contains("paused") == true
        let needsUpdateNote: String? =
          switch behind.withLock({ $0[row.name] }) {
          case .updateApp: "Update this app"
          case .updateServer: "Update Shaman on \(row.name)"
          default: nil
          }
        let isChecking = checking.contains(row.remote)
        let wasChecked = checked.contains(row.remote)
        let checkOutcome: NetworkMapCheckOutcome? =
          wasChecked ? (isUnreachable ? .unavailable : .reachable) : nil
        return NetworkMapServerObservation(
          fingerprint: row.fingerprint,
          name: row.name,
          accessLabel: isPaused ? "Access paused" : (row.access ?? "Access unknown"),
          accessPaused: isPaused,
          unreachable: isUnreachable,
          needsUpdateNote: needsUpdateNote,
          offeredWays: row.ways.map(\.address),
          attempts: row.connection.attempts,
          isChecking: isChecking,
          lastCheckOutcome: checkOutcome,
          lastCheckAgeMs: wasChecked ? 0 : nil,
          diagnosticNote: row.connection.diagnosticNote)
      }

      var connections: [NetworkMapConnectionObservation] = []
      var discoveryGroups: [NetworkMapDiscoveryGroupInput] = []
      if scenario == .networkMap {
        var wifiMembers: [NetworkMapDiscoveryMemberInput] = []
        var ethernetMembers: [NetworkMapDiscoveryMemberInput] = []
        for row in rows {
          if row.name == "Studio" {
            wifiMembers.append(NetworkMapDiscoveryMemberInput(fingerprint: row.fingerprint, ageMs: 4_000))
            switch step {
            case .start:
              connections.append(
                NetworkMapConnectionObservation(
                  connectionId: "conn-studio-a",
                  peerFingerprint: row.fingerprint,
                  primaryPathId: "path-wifi-a",
                  primaryKind: .directQuic,
                  primaryLocalCarrier: nil,
                  primaryRemoteCarrier: nil,
                  primaryResponseAgeMs: 1_000,
                  primaryLatencyMs: 14,
                  primaryLatencyAgeMs: 2_000,
                  primaryLatencyAwaiting: false,
                  primaryLossSentPackets: 120,
                  primaryLossLostPackets: 0,
                  trafficSendBytesPerSec: 2_400,
                  trafficRecvBytesPerSec: 1_800,
                  trafficAwaiting: false,
                  backups: [
                    NetworkMapBackupObservation(
                      pathId: "path-relay-a",
                      kind: .relayQuic,
                      thisDeviceCarrier: .udp,
                      remoteCarrier: nil,
                      ready: true,
                      awaitingValidation: false,
                      lastValidationAgeMs: 3_000,
                      latencyMs: 38,
                      latencyAgeMs: 3_000)
                  ],
                  backupEvidenceComplete: true,
                  carryingWork: true,
                  draining: false,
                  replacementOf: nil))
            case .handoff:
              connections.append(
                NetworkMapConnectionObservation(
                  connectionId: "conn-studio-a",
                  peerFingerprint: row.fingerprint,
                  primaryPathId: "path-relay-a",
                  primaryKind: .relayQuic,
                  primaryLocalCarrier: .udp,
                  primaryRemoteCarrier: nil,
                  primaryResponseAgeMs: 1_000,
                  primaryLatencyMs: 38,
                  primaryLatencyAgeMs: 2_000,
                  primaryLatencyAwaiting: false,
                  primaryLossSentPackets: 140,
                  primaryLossLostPackets: 1,
                  trafficSendBytesPerSec: 1_900,
                  trafficRecvBytesPerSec: 2_100,
                  trafficAwaiting: false,
                  backups: [],
                  backupEvidenceComplete: true,
                  carryingWork: true,
                  draining: false,
                  replacementOf: nil))
            case .replace:
              connections.append(
                NetworkMapConnectionObservation(
                  connectionId: "conn-studio-c",
                  peerFingerprint: row.fingerprint,
                  primaryPathId: "path-relay-c",
                  primaryKind: .relayHttp2WebSocket,
                  primaryLocalCarrier: .webSocket,
                  primaryRemoteCarrier: nil,
                  primaryResponseAgeMs: 1_000,
                  primaryLatencyMs: nil,
                  primaryLatencyAgeMs: nil,
                  primaryLatencyAwaiting: false,
                  primaryLossSentPackets: nil,
                  primaryLossLostPackets: nil,
                  trafficSendBytesPerSec: 800,
                  trafficRecvBytesPerSec: 1_100,
                  trafficAwaiting: false,
                  backups: [],
                  backupEvidenceComplete: true,
                  carryingWork: true,
                  draining: false,
                  replacementOf: "conn-studio-a"))
            }
            connections.append(
              NetworkMapConnectionObservation(
                connectionId: "conn-studio-b",
                peerFingerprint: row.fingerprint,
                primaryPathId: "path-tcp-b",
                primaryKind: .directTcp,
                primaryLocalCarrier: nil,
                primaryRemoteCarrier: nil,
                primaryResponseAgeMs: 2_000,
                primaryLatencyMs: nil,
                primaryLatencyAgeMs: nil,
                primaryLatencyAwaiting: false,
                primaryLossSentPackets: nil,
                primaryLossLostPackets: nil,
                trafficSendBytesPerSec: 400,
                trafficRecvBytesPerSec: 900,
                trafficAwaiting: false,
                backups: [],
                backupEvidenceComplete: true,
                carryingWork: true,
                draining: false,
                replacementOf: nil))
          } else if row.name == "laptop" {
            wifiMembers.append(NetworkMapDiscoveryMemberInput(fingerprint: row.fingerprint, ageMs: 9_000))
            connections.append(
              NetworkMapConnectionObservation(
                connectionId: "conn-\(row.name)",
                peerFingerprint: row.fingerprint,
                primaryPathId: "path-\(row.name)",
                primaryKind: .directQuic,
                primaryLocalCarrier: nil,
                primaryRemoteCarrier: nil,
                primaryResponseAgeMs: 2_000,
                primaryLatencyMs: 8,
                primaryLatencyAgeMs: 42_000,
                primaryLatencyAwaiting: false,
                primaryLossSentPackets: 50,
                primaryLossLostPackets: 0,
                trafficSendBytesPerSec: 120,
                trafficRecvBytesPerSec: 80,
                trafficAwaiting: false,
                backups: [],
                backupEvidenceComplete: true,
                carryingWork: false,
                draining: false,
                replacementOf: nil))
          } else if row.name == "homelab" {
            ethernetMembers.append(NetworkMapDiscoveryMemberInput(fingerprint: row.fingerprint, ageMs: 6_000))
            connections.append(
              NetworkMapConnectionObservation(
                connectionId: "conn-\(row.name)",
                peerFingerprint: row.fingerprint,
                primaryPathId: "path-\(row.name)",
                primaryKind: .directQuic,
                primaryLocalCarrier: nil,
                primaryRemoteCarrier: nil,
                primaryResponseAgeMs: 2_000,
                primaryLatencyMs: nil,
                primaryLatencyAgeMs: nil,
                primaryLatencyAwaiting: true,
                primaryLossSentPackets: nil,
                primaryLossLostPackets: nil,
                trafficSendBytesPerSec: nil,
                trafficRecvBytesPerSec: nil,
                trafficAwaiting: true,
                backups: [],
                backupEvidenceComplete: true,
                carryingWork: false,
                draining: false,
                replacementOf: nil))
          }
          // scratch has no open connection: stays an idle outgoing pairing.
        }
        if !wifiMembers.isEmpty {
          discoveryGroups.append(
            NetworkMapDiscoveryGroupInput(
              interfaceIndex: 4,
              interfaceName: "en0",
              interfaceDescription: "Wi-Fi",
              browseGeneration: state.browseGeneration,
              freshestAgeMs: 4_000,
              members: wifiMembers))
        }
        if !ethernetMembers.isEmpty {
          discoveryGroups.append(
            NetworkMapDiscoveryGroupInput(
              interfaceIndex: 9,
              interfaceName: "en5",
              interfaceDescription: "Ethernet",
              browseGeneration: state.browseGeneration,
              freshestAgeMs: 6_000,
              members: ethernetMembers))
        }
      } else {
        for row in rows where unreachableMap[row.name] == nil && !isBehind(row.name) && row.name != "scratch" {
          connections.append(
            NetworkMapConnectionObservation(
              connectionId: "conn-\(row.name)",
              peerFingerprint: row.fingerprint,
              primaryPathId: "path-\(row.name)",
              primaryKind: .directQuic,
              primaryLocalCarrier: nil,
              primaryRemoteCarrier: nil,
              primaryResponseAgeMs: 2_000,
              primaryLatencyMs: 12,
              primaryLatencyAgeMs: 1_000,
              primaryLatencyAwaiting: false,
              primaryLossSentPackets: 110,
              primaryLossLostPackets: 0,
              trafficSendBytesPerSec: 500,
              trafficRecvBytesPerSec: 600,
              trafficAwaiting: false,
              backups: [],
              backupEvidenceComplete: true,
              carryingWork: row.connection.selectedWorkPath != nil,
              draining: false,
              replacementOf: nil))
        }
      }

      mapProjector.setLowDataMode(enabled: state.lowDataMode)
      let discovery = NetworkMapDiscoveryObservation(
        standing: (scenario == .networkMap || scenario == .authorisedNetwork || scenario == .crowdedNetworkMap)
          ? state.discoveryStanding : .idle,
        browseGeneration: state.browseGeneration,
        groups: discoveryGroups)

      if scenario == .authorisedNetwork {
        return projectAuthorisedNetworkLocked(
          state: state,
          rows: rows,
          serverObs: serverObs,
          localConnections: connections,
          discovery: discovery,
          freshness: freshness)
      }

      if scenario == .crowdedNetworkMap {
        return projectCrowdedNetworkMapLocked(
          state: state,
          rows: rows,
          serverObs: serverObs,
          localConnections: connections,
          freshness: freshness)
      }

      return mapProjector.project(
        servers: serverObs, connections: connections, discovery: discovery, freshness: freshness)
    }

    private func projectCrowdedNetworkMapLocked(
      state: FakeMapState,
      rows: [ServerRow],
      serverObs: [NetworkMapServerObservation],
      localConnections: [NetworkMapConnectionObservation],
      freshness: NetworkMapFreshness
    ) -> NetworkMapSnapshot {
      let studioFp = rows.first(where: { $0.name == "Studio" })?.fingerprint ?? "studio-fp"
      let wifiMembers = rows.prefix(2).map {
        NetworkMapDiscoveryMemberInput(fingerprint: $0.fingerprint, ageMs: 3_000)
      }
      let ethMembers = rows.dropFirst(4).prefix(2).map {
        NetworkMapDiscoveryMemberInput(fingerprint: $0.fingerprint, ageMs: 5_000)
      }
      let discovery = NetworkMapDiscoveryObservation(
        standing: state.discoveryStanding,
        browseGeneration: state.browseGeneration,
        groups: [
          NetworkMapDiscoveryGroupInput(
            interfaceIndex: 4,
            interfaceName: "en0",
            interfaceDescription: "Wi-Fi",
            browseGeneration: state.browseGeneration,
            freshestAgeMs: 3_000,
            members: wifiMembers),
          NetworkMapDiscoveryGroupInput(
            interfaceIndex: 9,
            interfaceName: "en5",
            interfaceDescription: "Ethernet",
            browseGeneration: state.browseGeneration,
            freshestAgeMs: 5_000,
            members: ethMembers),
        ])
      let remoteNames = ["NAS", "attic", "archive", "runner-1", "runner-2", "mirror"]
      let remoteRels: [NetworkMapRemoteRelationshipInput] = remoteNames.enumerated().map { idx, name in
        NetworkMapRemoteRelationshipInput(
          direction: .outgoing,
          peerFingerprint: "crowded-remote-\(idx)",
          peerName: name,
          connectivity: .connected,
          connections: [
            NetworkMapRemoteConnectionInput(
              connectionId: "conn-crowded-\(idx)",
              correlationId: nil,
              draining: false,
              primaryKind: idx.isMultiple(of: 2) ? .directQuic : .relayQuic,
              primaryLatencyMs: 20,
              primaryLatencyAgeMs: 2_000,
              primaryLatencyAwaiting: false,
              backups: [],
              backupEvidenceComplete: true,
              canRevealDetails: false)
          ],
          recentChanges: [],
          historyTruncated: false)
      }
      let coverage: [NetworkMapReporterCoverageInput] = rows.map { row in
        let reporting = row.name == "Studio" && !state.studioRevoked
        return NetworkMapReporterCoverageInput(
          reporterId: row.fingerprint,
          reporterName: row.name,
          state: reporting ? .reporting : .accessRestricted,
          stale: false,
          delayed: false,
          lastProgressAgeMs: reporting ? 2_000 : nil,
          disclosedRelationshipCount: reporting ? UInt32(remoteRels.count) : 0)
      }
      let reports: [NetworkMapRemoteReportInput] =
        state.studioRevoked
        ? []
        : [
          NetworkMapRemoteReportInput(
            reporterFingerprint: studioFp,
            reporterName: "Studio",
            stale: false,
            delayed: false,
            lastProgressAgeMs: 2_000,
            historyGap: false,
            relationships: remoteRels)
        ]
      return mapProjector.projectWithRemote(
        localPhoneFingerprint: "this-iphone-fake-fp",
        servers: serverObs,
        connections: localConnections,
        discovery: discovery,
        freshness: freshness,
        connectionCorrelations: [],
        coverage: coverage,
        remoteReports: reports)
    }

    private func projectAuthorisedNetworkLocked(
      state: FakeMapState,
      rows: [ServerRow],
      serverObs: [NetworkMapServerObservation],
      localConnections: [NetworkMapConnectionObservation],
      discovery: NetworkMapDiscoveryObservation,
      freshness: NetworkMapFreshness
    ) -> NetworkMapSnapshot {
      let phoneFp = "this-iphone-fake-fp"
      let studioFp = rows.first(where: { $0.name == "Studio" })?.fingerprint ?? "studio-fp"
      let laptopFp = rows.first(where: { $0.name == "laptop" })?.fingerprint ?? "laptop-fp"
      let homelabFp = rows.first(where: { $0.name == "homelab" })?.fingerprint ?? "homelab-fp"
      let scratchFp = rows.first(where: { $0.name == "scratch" })?.fingerprint ?? "scratch-fp"
      let nasFp = "nas-report-only-fp"
      let atticFp = "attic-report-only-fp"

      let correlations = ["conn-Studio=corr-iphone-studio-a"]
      var coverage: [NetworkMapReporterCoverageInput] = []
      var reports: [NetworkMapRemoteReportInput] = []

      let studioState: NetworkMapReporterCoverageState =
        if state.studioRevoked {
          .accessRestricted
        } else if state.studioStale {
          .stale
        } else {
          .reporting
        }
      coverage.append(
        NetworkMapReporterCoverageInput(
          reporterId: studioFp,
          reporterName: "Studio",
          state: studioState,
          stale: state.studioStale,
          delayed: false,
          lastProgressAgeMs: state.studioRevoked ? nil : 2_000,
          disclosedRelationshipCount: state.studioRevoked ? 0 : 4))
      coverage.append(
        NetworkMapReporterCoverageInput(
          reporterId: laptopFp,
          reporterName: "laptop",
          state: .reporting,
          stale: false,
          delayed: false,
          lastProgressAgeMs: 4_000,
          disclosedRelationshipCount: 2))
      coverage.append(
        NetworkMapReporterCoverageInput(
          reporterId: homelabFp,
          reporterName: "homelab",
          state: .reporterNeedsUpdate,
          stale: false,
          delayed: false,
          lastProgressAgeMs: nil,
          disclosedRelationshipCount: 0))
      coverage.append(
        NetworkMapReporterCoverageInput(
          reporterId: scratchFp,
          reporterName: "scratch",
          state: .accessRestricted,
          stale: false,
          delayed: false,
          lastProgressAgeMs: nil,
          disclosedRelationshipCount: 0))

      if !state.studioRevoked {
        let studioRels: [NetworkMapRemoteRelationshipInput] = [
          // Studio's incoming view of This iPhone -> Studio (correlates with local conn-Studio).
          NetworkMapRemoteRelationshipInput(
            direction: .incoming,
            peerFingerprint: phoneFp,
            peerName: "This iPhone",
            connectivity: .connected,
            connections: state.studioStale
              ? []
              : [
                NetworkMapRemoteConnectionInput(
                  connectionId: "studio-in-iphone",
                  correlationId: "corr-iphone-studio-a",
                  draining: false,
                  primaryKind: state.reportsDisagree ? .relayQuic : .directQuic,
                  primaryLatencyMs: 12,
                  primaryLatencyAgeMs: 1_000,
                  primaryLatencyAwaiting: false,
                  backups: [],
                  backupEvidenceComplete: true,
                  canRevealDetails: true)
              ],
            recentChanges: [],
            historyTruncated: false),
          // Studio -> laptop (also reported by laptop so reconciliation matches by correlation_id).
          NetworkMapRemoteRelationshipInput(
            direction: .outgoing,
            peerFingerprint: laptopFp,
            peerName: "laptop",
            connectivity: .connected,
            connections: state.studioStale
              ? []
              : [
                NetworkMapRemoteConnectionInput(
                  connectionId: "studio-to-laptop-1",
                  correlationId: "corr-studio-laptop-1",
                  draining: false,
                  primaryKind: .directQuic,
                  primaryLatencyMs: 9,
                  primaryLatencyAgeMs: 2_000,
                  primaryLatencyAwaiting: false,
                  backups: [],
                  backupEvidenceComplete: true,
                  canRevealDetails: true)
              ],
            recentChanges: [
              NetworkMapHistoryEvent(
                sequence: 1,
                summary: "Path changed · Direct · QUIC",
                explanation: "Studio moved to Direct · QUIC.")
            ],
            historyTruncated: false),
          // Studio -> NAS (report-only machine shared with laptop).
          NetworkMapRemoteRelationshipInput(
            direction: .outgoing,
            peerFingerprint: nasFp,
            peerName: "NAS",
            connectivity: .connected,
            connections: state.studioStale
              ? []
              : [
                NetworkMapRemoteConnectionInput(
                  connectionId: "studio-to-nas-1",
                  correlationId: "corr-studio-nas-1",
                  draining: false,
                  primaryKind: .directQuic,
                  primaryLatencyMs: 14,
                  primaryLatencyAgeMs: 2_000,
                  primaryLatencyAwaiting: false,
                  backups: [
                    NetworkMapBackupObservation(
                      pathId: "backup-nas-relay",
                      kind: .relayQuic,
                      thisDeviceCarrier: .udp,
                      remoteCarrier: .udp,
                      ready: true,
                      awaitingValidation: false,
                      lastValidationAgeMs: 15_000,
                      latencyMs: 42,
                      latencyAgeMs: 5_000)
                  ],
                  backupEvidenceComplete: true,
                  canRevealDetails: true)
              ],
            recentChanges: [
              NetworkMapHistoryEvent(
                sequence: 2,
                summary: "Connected · Direct · QUIC",
                explanation: "Studio connected to NAS.")
            ],
            historyTruncated: false),
          // Studio -> attic (report-only machine reported SOLELY by Studio; purged on Studio revocation).
          NetworkMapRemoteRelationshipInput(
            direction: .outgoing,
            peerFingerprint: atticFp,
            peerName: "attic",
            connectivity: .connected,
            connections: state.studioStale
              ? []
              : [
                NetworkMapRemoteConnectionInput(
                  connectionId: "studio-to-attic-1",
                  correlationId: "corr-studio-attic-1",
                  draining: false,
                  primaryKind: .relayQuic,
                  primaryLatencyMs: 38,
                  primaryLatencyAgeMs: 3_000,
                  primaryLatencyAwaiting: false,
                  backups: [],
                  backupEvidenceComplete: true,
                  canRevealDetails: true)
              ],
            recentChanges: [],
            historyTruncated: false),
        ]
        reports.append(
          NetworkMapRemoteReportInput(
            reporterFingerprint: studioFp,
            reporterName: "Studio",
            stale: state.studioStale,
            delayed: false,
            lastProgressAgeMs: 2_000,
            historyGap: false,
            relationships: studioRels))
      }

      // laptop always reports Studio -> laptop (incoming) and laptop -> NAS (outgoing).
      let laptopRels: [NetworkMapRemoteRelationshipInput] = [
        NetworkMapRemoteRelationshipInput(
          direction: .incoming,
          peerFingerprint: studioFp,
          peerName: "Studio",
          connectivity: .connected,
          connections: [
            NetworkMapRemoteConnectionInput(
              connectionId: "laptop-from-studio-1",
              correlationId: "corr-studio-laptop-1",
              draining: false,
              primaryKind: state.reportsDisagree ? .relayQuic : .directQuic,
              primaryLatencyMs: 11,
              primaryLatencyAgeMs: 4_000,
              primaryLatencyAwaiting: false,
              backups: [],
              backupEvidenceComplete: true,
              canRevealDetails: true)
          ],
          recentChanges: [],
          historyTruncated: false),
        NetworkMapRemoteRelationshipInput(
          direction: .outgoing,
          peerFingerprint: nasFp,
          peerName: "NAS",
          connectivity: .idle,
          connections: [],
          recentChanges: [],
          historyTruncated: false),
      ]
      reports.append(
        NetworkMapRemoteReportInput(
          reporterFingerprint: laptopFp,
          reporterName: "laptop",
          stale: false,
          delayed: false,
          lastProgressAgeMs: 4_000,
          historyGap: false,
          relationships: laptopRels))

      return mapProjector.projectWithRemote(
        localPhoneFingerprint: phoneFp,
        servers: serverObs,
        connections: localConnections,
        discovery: discovery,
        freshness: freshness,
        connectionCorrelations: correlations,
        coverage: coverage,
        remoteReports: reports)
    }

    public func traversalDiagnosticsCopy() -> String {
      "Shaman traversal diagnostics (fixture)"
    }

    public func checkConnectivity(_ remote: String) async throws(ActError) {
      let matched = held.withLock {
        $0.first { $0.remote == remote || $0.fingerprint == remote || $0.name == remote }
      }
      guard let matched else {
        throw .Gone(message: "This phone is no longer paired with that server")
      }
      let key = matched.remote
      let started = checkingRemotes.withLock { $0.insert(key).inserted }
      guard started else {
        // Coalesce concurrent checks while one is already running.
        while checkingRemotes.withLock({ $0.contains(key) }) {
          try? await Task.sleep(for: .milliseconds(10))
        }
        return
      }
      _ = connectivityCheckCount.add(1, ordering: .relaxed)
      tellServers()
      updateNetworkMap { _ in }
      try? await Task.sleep(for: .milliseconds(40))
      checkingRemotes.withLock { _ = $0.remove(key) }
      checkedRemotes.withLock { _ = $0.insert(key) }
      tellServers()
      updateNetworkMap { _ in }
    }

    /// The Servers and Relays sections as the core would show them: a Remote reached through the relay with that way
    /// as this phone stands there.
    private func currentServers() -> Servers {
      let standings = relayStandings.withLock { $0 }
      let relayed = relayed.withLock { $0 }
      let checking = checkingRemotes.withLock { $0 }
      let checked = checkedRemotes.withLock { $0 }
      let lan = lanDiscoveryState.withLock { $0 }
      let (discoveryStatus, discoveryRemedy): (String, String?) =
        switch lan.permission {
        case .denied:
          (
            "local network access denied",
            "Local network access is turned off. Allow local network access in Settings to find paired servers on this network."
          )
        default:
          if lan.stagedEnabled && lan.isForeground && lan.hasPath {
            ("looking for paired servers on the local network", nil)
          } else if !lan.stagedEnabled {
            ("not active yet", nil)
          } else {
            ("idle", nil)
          }
        }
      let remotes = held.withLock { $0 }.map { held in
        var row = held
        row.name = shown(held.name)
        row.removal = Self.removal(of: row.name)
        let accessSummary = access(of: held.name).summary
        row.access = accessSummary
        row.accessRemedy =
          accessSummary == "Paused"
          ? "Access is paused on that server. Ask its owner to resume access there." : nil
        row.checking = checking.contains(held.remote)
        if checked.contains(held.remote) {
          row.connection.lastCheckAge = "just now"
        }
        row.networkSharing = self.networkSharingInfo(for: row, accessSummary: accessSummary)
        if relayed.contains(held.name) {
          row.ways.append(Self.relayWay(standings[Self.relay]))
        }
        return row
      }
      let underWay = !loggingIn.withLock { $0.isEmpty }
      var relays = standings.sorted { $0.key < $1.key }.map { relay, standing in
        Self.relayRow(relay, standing: underWay ? .loggingIn(standing.account) : standing)
      }
      if underWay && standings[Self.relay] == nil {
        relays.append(Self.relayRow(Self.relay, standing: .loggingIn(nil)))
      }
      return Servers(
        remotes: remotes, relays: relays, discoveryStatus: discoveryStatus, discoveryRemedy: discoveryRemedy)
    }

    private func tellServers() {
      serversListeners.tell(currentServers())
      updateNetworkMap { _ in }
    }

    private static func relayWay(_ standing: FakeRelayStanding?) -> WayRow {
      let address = "Relay \(relay)"
      return switch standing {
      case nil, .loggingIn:
        WayRow(
          address: address, state: .loginNeeded, words: "login needed",
          login: LoginOffer(relay: relay, words: "Log in"))
      case .loggedIn: WayRow(address: address, state: .answering, words: "answering", login: nil)
      case .otherAccount:
        WayRow(
          address: address, state: .otherAccount, words: "under another account",
          login: LoginOffer(relay: relay, words: "Log in again"))
      }
    }

    private static func relayRow(_ relay: String, standing: FakeRelayStanding) -> RelayRow {
      let shown = relay.replacingOccurrences(of: "https://", with: "")
      let (state, words, login): (RelayRowState, String, LoginOffer?) =
        switch standing {
        case .loggedIn: (.loggedIn, "logged in", nil)
        case .loggingIn: (.loggingIn, "logging in", nil)
        case .otherAccount:
          (.otherAccount, "under another account than a server", LoginOffer(relay: relay, words: "Log in again"))
        }
      return RelayRow(
        relay: relay, address: shown, account: standing.account, state: state, words: words, login: login,
        removal:
          "This phone gives up its login at \(shown). A server it reaches only through this relay reads unreachable "
          + "until this phone logs in there again.")
    }

    public func logIn(at relay: String) -> AsyncStream<DeviceLogin> {
      let shown = relay.replacingOccurrences(of: "https://", with: "")
      let title = "Log in at \(shown)"
      let id = nextLogin.add(1, ordering: .relaxed).oldValue
      return AsyncStream(bufferingPolicy: .bufferingNewest(1)) { continuation in
        continuation.yield(.starting(title: title, words: "Asking the relay at \(shown) for a code…"))
        let confirms = loginConfirms
        let task = Task { [weak self] in
          try? await Task.sleep(for: .milliseconds(400))
          guard !Task.isCancelled else { return }
          let address = "https://github.com/login/device"
          continuation.yield(
            .waiting(
              title: title, code: "WDJB-MJHT", address: address,
              words:
                "Paste this code at \(address), which opens here, or enter it there from another device. This "
                + "phone logs in at \(shown) as soon as the code is approved.",
              copy: "Copy code", open: "Open github.com"))
          try? await Task.sleep(for: confirms)
          guard !Task.isCancelled, let self else { return }
          self.loggingIn.withLock { _ = $0.removeValue(forKey: id) }
          self.loggedIn(at: relay)
          continuation.yield(
            .done(title: title, words: "This phone is logged in at \(shown) as octocat (github)."))
        }
        loggingIn.withLock { $0[id] = FakeLogin(title: title, continuation: continuation, task: task) }
        tellServers()
        continuation.onTermination = { [weak self] _ in
          task.cancel()
          guard let self else { return }
          if self.loggingIn.withLock({ $0.removeValue(forKey: id) }) != nil {
            self.tellServers()
          }
        }
      }
    }

    /// The fake's relay confirmed a login at `relay` as octocat: every Remote reached through it that was out of reach
    /// for want of it answers again.
    private func loggedIn(at relay: String) {
      relayStandings.withLock { $0[relay] = .loggedIn("octocat (github)") }
      let relayed = relayed.withLock { $0 }
      unreachable.withLock { unreachable in
        for name in relayed where unreachable[name] == .loginNeeded || unreachable[name] == .otherAccount {
          unreachable[name] = nil
        }
      }
      tellServers()
      tellWindows { window in
        window.tellListing()
        window.tellLanding()
      }
    }

    public func removeRelay(_ relay: String) async throws(ActError) {
      try? await Task.sleep(for: .milliseconds(200))
      guard relayStandings.withLock({ $0.removeValue(forKey: relay) }) != nil else {
        throw .Gone(message: "This phone no longer holds that relay")
      }
      tellServers()
    }

    public func renameDevice(_ name: String) async throws(ActError) {
      try? await Task.sleep(for: .milliseconds(200))
      let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
      if name.isEmpty {
        throw .Invalid(message: "A name needs something other than spaces")
      }
      if name.lowercased() == "everywhere" {
        throw .Invalid(message: "\"\(name)\" names every server at once, so nothing may be named so")
      }
      change { $0.name = name }
    }

    public func setVisualDisplay(_ display: VisualDisplay) async throws(ActError) {
      change { $0.visualDisplay = visualDisplaySetting(selected: display) }
    }

    public func dismissPairAgain() async throws(ActError) {
      change { $0.pairAgain = nil }
    }

    public func pairingPrompt() -> String {
      "On the server, run /serve in Shaman and press q to show a QR code, or run `shaman serve invite` to copy the "
        + "invite, then scan the code or paste the invite here."
    }

    public func scanWords() -> ScanWords {
      ScanWords(
        looking: "Looking for a Shaman invite", passedOver: "That code is not a Shaman invite",
        cameraRefused: "Shaman may not use the camera. Allow it in the Settings app to scan, or paste the invite.",
        noCamera: "This phone has no camera that can scan. Paste the invite instead.",
        cameraFailed: "The camera stopped scanning. Paste the invite instead.")
    }

    public func isInvite(_ text: String) -> Bool {
      text.trimmingCharacters(in: .whitespacesAndNewlines).wholeMatch(of: /shaman-v[0-9]+-.*/) != nil
    }

    public func readInvite(_ invite: String) -> InviteReading {
      if invite.utf8.count > 32 * 1024 {
        return .unreadable(message: "Invite exceeds the 32 KiB size limit")
      }
      let trimmed = invite.trimmingCharacters(in: .whitespacesAndNewlines)
      guard trimmed.hasPrefix("shaman-") else {
        return .unreadable(message: "Invite must start with `shaman-`; was all of it copied?")
      }
      let rest = trimmed.dropFirst("shaman-".count)
      guard let dash = rest.firstIndex(of: "-") else {
        return .unreadable(message: "Invite is malformed")
      }
      let version = rest[..<dash]
      let payload = rest[rest.index(after: dash)...]
      if version == "v1" {
        return .unreadable(message: "Update Shaman on the other machine and create a new invite.")
      }
      if version == "v2" {
        guard !payload.isEmpty else {
          return .unreadable(message: "Invite payload is malformed")
        }
        return fakeReadInvite(trimmed)
      }
      if version.hasPrefix("v") {
        let digits = version.dropFirst()
        if !digits.isEmpty && !digits.hasPrefix("0") && digits.allSatisfy({ $0.isASCII && $0.isNumber }) {
          return .unreadable(message: "That invite is from a newer Shaman than this app can pair with; update the app")
        }
      }
      return .unreadable(message: "Invite is malformed")
    }

    private func fakeReadInvite(_ invite: String) -> InviteReading {
      let heldRow = held.withLock { $0.first { $0.fingerprint == Self.fingerprint } }
      let heldAs = heldRow?.name
      let existingShare = heldRow.map { fakeSharingState(for: $0.remote).localShare } ?? true
      let displayName = heldAs ?? "workstation"
      let loggedIn = relayStandings.withLock { $0[Self.relay] }.map { if case .loggedIn = $0 { true } else { false } }
      let relayWay = OfferedWay(
        address: "Relay \(Self.relay)", note: loggedIn == true ? nil : "login needed",
        login: loggedIn == true ? nil : LoginOffer(relay: Self.relay, words: "Log in"))
      let direct = [
        OfferedWay(address: "192.168.1.20:7791", note: nil, login: nil),
        OfferedWay(address: "100.64.0.7:7791", note: nil, login: nil),
        OfferedWay(address: "[fe80::1c2b:3a4d:5e6f:7a8b%7]:7791", note: "not dialled from a phone", login: nil),
      ]
      let sharingNote = pairingSharingNoteFor(otherName: displayName)
      return .readable(
        invite: ReadInvite(
          hostname: "workstation", fingerprint: Self.fingerprint,
          ways: invite.contains("relayonly")
            ? [relayWay] : invite.contains("relay") ? direct + [relayWay] : direct,
          remoteName: displayName,
          held: heldAs.map {
            "This phone is already paired with this server as \($0). Pairing again replaces that pairing."
          },
          deviceName: device.withLock { $0.name },
          initialShareConnectionDetails: existingShare,
          sharingToggleLabel: networkSharingWords().shareToggleLabel,
          sharingNote: sharingNote))
    }

    /// Invites that completed authenticated `preparePairing` with review support, mirroring the Rust core's
    /// prepared-pairing guard so un-prepared confirmation never activates sharing.
    private let preparedInvites = Mutex<Set<String>>([])

    /// Runs authenticated preparation for `invite`, returning actual proposed read access and both sharing choices
    /// without spending the invite or modifying local pairing records.
    func preparePairing(invite: String) async -> PreparePairingOutcome {
      try? await Task.sleep(for: .milliseconds(150))
      if invite.contains("dead") {
        return .failed(message: "Invite has expired", again: .scanAgain)
      }
      let loggedIn = relayStandings.withLock { $0[Self.relay] }.map { if case .loggedIn = $0 { true } else { false } }
      if invite.contains("relayonly") && loggedIn != true {
        return .loginNeeded(
          message:
            "No way this invite offers answered. It offers the relay at relay.example.com, where this phone needs to "
            + "log in: log in there and pairing goes on by itself, or try again once this phone can reach the server.",
          login: LoginOffer(relay: Self.relay, words: "Log in"), tryAgain: "Try again")
      }
      if invite.contains("unanswered") {
        return .failed(
          message:
            "No way this invite offers answered. Check that the server is serving and that this phone can reach it.",
          again: .tryAgain)
      }
      let heldRow = held.withLock { $0.first { $0.fingerprint == Self.fingerprint } }
      let retainedIdentity = heldRow != nil
      let displayName = heldRow?.name ?? "workstation"
      let supportsReview = !invite.contains("older")
      let networkReadAllowed = !invite.contains("noread")
      let servingShare: Bool? = supportsReview ? !invite.contains("serverprivate") : nil
      let existingShare = heldRow.map { fakeSharingState(for: $0.remote).localShare } ?? true
      let initialLocalShare = supportsReview ? existingShare : false
      if supportsReview {
        preparedInvites.withLock { _ = $0.insert(invite) }
      }
      return .prepared(
        prepared: fakePreparedPairing(
          hostname: "workstation",
          displayName: displayName,
          fingerprint: Self.fingerprint,
          supportsReview: supportsReview,
          networkReadAllowed: networkReadAllowed,
          servingShare: servingShare,
          retainedIdentity: retainedIdentity,
          initialLocalShare: initialLocalShare))
    }

    /// Pairs with the Server `invite` is from, as a window's `confirmPairing` asks, which turns that window toward it.
    func pair(
      invite: String, remoteName: String, deviceName: String, reviewedSharing: Bool?
    ) async -> PairingOutcome {
      try? await Task.sleep(for: .milliseconds(300))
      if invite.contains("dead") {
        return .failed(message: "Invite has expired", again: .scanAgain)
      }
      let loggedIn = relayStandings.withLock { $0[Self.relay] }.map { if case .loggedIn = $0 { true } else { false } }
      if invite.contains("relayonly") && loggedIn != true {
        return .loginNeeded(
          message:
            "No way this invite offers answered. It offers the relay at relay.example.com, where this phone needs to "
            + "log in: log in there and pairing goes on by itself, or try again once this phone can reach the server.",
          login: LoginOffer(relay: Self.relay, words: "Log in"), tryAgain: "Try again")
      }
      if invite.contains("unanswered") {
        return .failed(
          message:
            "No way this invite offers answered. Check that the server is serving and that this phone can reach it.",
          again: .tryAgain)
      }
      let deviceName = deviceName.trimmingCharacters(in: .whitespaces)
      if deviceName.isEmpty || deviceName.lowercased() == "everywhere" {
        return .deviceNameRefused(message: "\"\(deviceName)\" is not a name a server keeps")
      }
      let remoteName = remoteName.trimmingCharacters(in: .whitespaces)
      if remoteName.isEmpty {
        return .remoteNameRefused(
          message: "A remote's name must contain non-whitespace characters without outer whitespace")
      }
      let wasPrepared = preparedInvites.withLock { $0.remove(invite) != nil }
      let before = name(of: Self.fingerprint)
      held.withLock { held in
        held.removeAll { $0.fingerprint == Self.fingerprint }
        held.append(Self.workstation(named: remoteName))
      }
      if let before, before != remoteName {
        // The same Remote under another name: what stood on it or remembered it goes on doing so.
        remembered.withLock { $0.rename(before, to: remoteName) }
        tellWindows { $0.rename(before, to: remoteName) }
      }
      if reviewedSharing == false {
        fakeSharing.withLock { state in
          var entry = state[Self.fingerprint] ?? FakeSharingState()
          entry.localShare = false
          entry.pendingWithdrawal = false
          state[Self.fingerprint] = entry
        }
      } else if reviewedSharing == true && wasPrepared {
        fakeSharing.withLock { state in
          var entry = state[Self.fingerprint] ?? FakeSharingState()
          entry.localShare = true
          entry.pendingWithdrawal = false
          state[Self.fingerprint] = entry
        }
      }
      relayed.withLock { $0 = invite.contains("relay") ? [remoteName] : [] }
      change { $0.name = deviceName }
      return .paired(name: remoteName)
    }

    /// Shows what a pairing changed in every window, each Landing that stood nowhere standing at the only Remote held.
    func tellPaired() {
      tellServers()
      tellWindows { window in
        if heldNames().count == 1 {
          window.standAtTheOnlyRemote()
        }
        window.moved()
        window.tellListing()
      }
    }

    /// Where a Landing was last chosen to stand, by any window, and the Agent last chosen on one.
    private let remembered = Mutex(FakeRemembered())

    /// Remembers that the Remote `remote` was chosen on a window's Landing, and its Workspace `workspace` where one
    /// was.
    func choose(_ remote: String, workspace: String?) {
      remembered.withLock { $0.choose(remote, workspace: workspace) }
    }

    /// Remembers that `model` was chosen on a window's Landing.
    func choose(_ model: FakeModels.Combination) {
      remembered.withLock { $0.model = model }
    }

    /// The Agent last chosen on any window's Landing.
    func chosenModel() -> FakeModels.Combination? {
      remembered.withLock { $0.model }
    }

    /// Where the Landing of a window made now stands: at the Remote last chosen that is still held, or at the only
    /// one, in the Workspace last chosen there, or one found.
    func home() -> FakePlace {
      let names = heldNames()
      let chosen = remembered.withLock { remembered in
        if names.count == 1, !remembered.remotes.contains(names[0]) {
          remembered.remotes.append(names[0])
        }
        return remembered.remotes.first(where: names.contains)
      }
      return chosen.map { home(at: $0) } ?? FakePlace()
    }

    /// Where a Landing that comes to the Remote `remote` by nobody's choice stands there.
    func home(at remote: String) -> FakePlace {
      let finding = FakeFinding()
      return switch find(on: remote, finding) {
      case .notYet: FakePlace(remote: remote, finding: finding)
      case .found(let workspace): FakePlace(remote: remote, workspace: workspace)
      }
    }

    /// The Workspace a Landing that came to the Remote `remote` as `finding` says stands in, once that answers.
    func find(on remote: String, _ finding: FakeFinding) -> FakeFound {
      guard !unanswered.contains(remote), !isBehind(remote), unreachable.withLock({ $0[remote] == nil }) else {
        return .notYet
      }
      return .found(
        finding.workspace(
          on: remote, chosen: remembered.withLock { $0.workspaces[remote] }, sessions: sessions.withLock { $0 }))
    }

    /// The name the fake holds the Remote under whose key's fingerprint is `fingerprint`, where it is held.
    func name(of fingerprint: String) -> String? {
      held.withLock { $0.first { $0.fingerprint == fingerprint }?.name }
    }

    /// The Remotes a Landing standing at `standing` may be moved among, `asking` being asked whether it can be, as the
    /// core offers them: where the phone can speak with more than one, or the Landing stands at none it can.
    func remotesOffered(standing: String?, asking: String?) -> LandingRemotes? {
      let rows = held.withLock { $0 }
      let speaking = rows.filter { !isBehind($0.name) }
      guard rows.count > 1, speaking.count > 1 || !speaking.contains(where: { $0.name == standing }) else { return nil }
      let named = standing.map(shown)
      return LandingRemotes(
        words: named.map { "On \($0)" } ?? "Choose a server", label: "Begin on", value: named ?? "No server chosen",
        asking: asking.map { "Asking \(shown($0))…" },
        remotes: rows.map { row in
          let tag: String? =
            if unreachable.withLock({ $0[row.name] != nil }) {
              "Unreachable"
            } else {
              switch behind.withLock({ $0[row.name] }) {
              case .updateApp: "Update the app"
              case .updateServer: "Update Shaman there"
              default: access(of: row.name).tag
              }
            }
          return LandingRemote(
            remote: row.fingerprint, name: shown(row.name), tag: tag, chosen: row.name == standing)
        })
    }

    /// What each Remote renamed is called now, by the name the fake holds it under.
    private let renamed = Mutex<[String: String]>([:])

    /// What the Remote the fake holds as `name` is called now.
    func shown(_ name: String) -> String {
      renamed.withLock { $0[name] } ?? name
    }

    public func renameRemote(_ remote: String, to name: String) async throws(ActError) {
      try? await Task.sleep(for: .milliseconds(200))
      let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
      let rows = held.withLock { $0 }
      guard let row = rows.first(where: { $0.remote == remote }) else {
        throw .Gone(message: "This phone is no longer paired with that server")
      }
      if name.isEmpty {
        throw .Invalid(message: "A remote's name must contain non-whitespace characters without outer whitespace")
      }
      if name.lowercased() == "everywhere" {
        throw .Invalid(
          message: "`everywhere` names every server at once, so no remote may be named so; choose another name")
      }
      if rows.contains(where: { $0.remote != remote && shown($0.name) == name }) {
        throw .Invalid(message: "This phone holds another server as \(name); choose another name")
      }
      renamed.withLock { $0[row.name] = name }
      tellServers()
      tellWindows { window in
        window.moved()
        window.tellListing()
      }
    }

    public func removeRemote(_ remote: String) async throws(ActError) {
      try? await Task.sleep(for: .milliseconds(400))
      guard let row = held.withLock({ $0.first { $0.remote == remote } }) else {
        throw .Gone(message: "This phone is no longer paired with that server")
      }
      forget(row, removedThere: false)
    }

    private struct FakeSharingState: Sendable {
      var localShare = false
      var remoteShare = true
      var pendingWithdrawal = false
    }

    private let fakeSharing = Mutex<[String: FakeSharingState]>([:])

    private func fakeSharingState(for remote: String) -> FakeSharingState {
      fakeSharing.withLock { $0[remote] ?? FakeSharingState() }
    }

    private func networkSharingInfo(for row: ServerRow, accessSummary: String?) -> NetworkSharingInfo {
      let paused = accessSummary == "Paused"
      let needsUpdate = scenario == .releases && row.name == "homelab"
      let state = fakeSharingState(for: row.remote)
      let networkReadAllowed = !paused && accessSummary != "Observe" && !needsUpdate
      return fakeNetworkSharingInfo(
        name: row.name,
        paused: paused,
        needsUpdate: needsUpdate,
        networkReadAllowed: networkReadAllowed,
        localShare: state.localShare,
        remoteShare: state.remoteShare,
        pendingWithdrawal: state.pendingWithdrawal)
    }

    public func reviewNetworkSharingExpansion(_ remotes: [String]) -> NetworkSharingExpansionReview {
      let current = currentServers().remotes
      let isBulk = remotes.count > 1
      var eligibleNames: [String] = []
      var eligibleRemotes: [String] = []
      var excluded: [String] = []
      for key in remotes {
        guard let row = current.first(where: { $0.remote == key || $0.name == key }) else { continue }
        guard !eligibleRemotes.contains(row.remote) else { continue }
        if row.networkSharing.localShare {
          if isBulk { excluded.append("\(row.name) (already sharing)") }
          continue
        }
        if !row.networkSharing.canEnable {
          excluded.append("\(row.name) (update required)")
          continue
        }
        if isBulk && !row.networkSharing.eligibleForBulkEnable {
          excluded.append("\(row.name) (paused)")
          continue
        }
        eligibleNames.append(row.name)
        eligibleRemotes.append(row.remote)
      }
      return fakeNetworkSharingExpansionReview(
        eligibleNames: eligibleNames,
        eligibleRemotes: eligibleRemotes,
        excludedReasons: excluded)
    }

    public func setNetworkSharing(_ remote: String, share: Bool) async throws(ActError) {
      let current = currentServers().remotes
      guard let row = current.first(where: { $0.remote == remote || $0.name == remote }) else {
        throw .Gone(message: "This phone is no longer paired with that server")
      }
      let isOffline = scenario == .offline || (scenario == .unreachable && row.name == "homelab")
      fakeSharing.withLock { state in
        var entry = state[row.remote] ?? FakeSharingState()
        let changed = entry.localShare != share
        entry.localShare = share
        entry.pendingWithdrawal = !share && changed && isOffline
        state[row.remote] = entry
      }
      tellServers()
    }

    public func setNetworkSharingBulk(_ remotes: [String], share: Bool) async throws(ActError) {
      let current = currentServers().remotes
      var seen: Set<String> = []
      for key in remotes {
        guard let row = current.first(where: { $0.remote == key || $0.name == key }) else { continue }
        guard seen.insert(row.remote).inserted else { continue }
        let apply = share ? row.networkSharing.eligibleForBulkEnable : row.networkSharing.localShare
        guard apply else { continue }
        let isOffline = scenario == .offline || (scenario == .unreachable && row.name == "homelab")
        fakeSharing.withLock { state in
          var entry = state[row.remote] ?? FakeSharingState()
          entry.localShare = share
          entry.pendingWithdrawal = !share && isOffline
          state[row.remote] = entry
        }
      }
      tellServers()
    }

    /// Forgets the Remote `row`, as its Pairing ended, by this phone's user removing it or, where `removedThere`, by
    /// its own user removing this phone: each window's Landing that stood there goes to the Remote last chosen that is
    /// still held, or to none, saying so in that window alone; where no window's stood there, the first window says it
    /// was removed there, and where no window lives, the first to come says that alone.
    private func forget(_ row: ServerRow, removedThere: Bool) {
      let windows = windows.withLock { $0.compactMap(\.window) }
      let name = shown(row.name)
      held.withLock { $0.removeAll { $0.remote == row.remote } }
      remembered.withLock { $0.forget(row.name) }
      acts.forgetDrafts(on: "\(row.name)-key/")
      tellServers()
      let removed = "\(name) removed this phone; pair with it again to reach it"
      // Where no window lives, the first to come says why, and of no move, which was not its own.
      if windows.isEmpty, removedThere {
        unclaimed.withLock { $0.append(removed) }
      }
      var stoodSomewhere = false
      for window in windows {
        let stoodThere = window.leave(row.name)
        // A Session open on it is read no more, as the core's is.
        window.endSessions(on: row.name)
        window.moved()
        window.tellListing()
        // A window whose Landing stood elsewhere says nothing.
        guard stoodThere else { continue }
        stoodSomewhere = true
        let now: String? =
          switch window.landingOriginNow() {
          case .nowhere: nil
          case .unchosen(let beginsIn), .remote(_, let beginsIn): beginsIn.said
          }
        let why: String? = removedThere ? removed : now.map { _ in "\(name) was removed" }
        if let why {
          window.say(now.map { "\(why). \($0)" } ?? why)
        }
      }
      // Where no window's stood there, the first window says once that its Remote removed this phone.
      if removedThere, !stoodSomewhere, let first = windows.first {
        first.say(removed)
      }
    }

    private func change(_ change: (inout ThisDevice) -> Void) {
      let changed = device.withLock { device in
        change(&device)
        return device
      }
      deviceListeners.tell(changed)
    }

    private static let fingerprint = "9c4e2a7b1d0f3865e2a9c17b4d6f0e3a8b5c2d9f1e7a4b6c3d0e9f8a7b6c5d4e"

    /// The fingerprint of the fake's Remote `name`.
    static func fingerprint(of name: String) -> String {
      switch name {
      case laptop.name: laptop.fingerprint
      case homelab.name: homelab.fingerprint
      default: fingerprint
      }
    }

    private static let emptyHistoryMessage = "No connectivity transitions recorded in the last 15 minutes."

    private static func defaultConnection(carrying: String? = "Direct · QUIC") -> ServerConnectionDetails {
      let active = carrying.map { ["\($0) · carrying selected work"] } ?? []
      let history = carrying.map { ["just now · remote-1 · connected · \($0)"] } ?? []
      let copyBody =
        history.isEmpty
        ? emptyHistoryMessage
        : history.map { "- \($0)" }.joined(separator: "\n")
      return ServerConnectionDetails(
        selectedWorkPath: carrying,
        activeConnections: active,
        hasOverlappingConnections: false,
        validatedBackup: nil,
        attempts: [],
        lastCheckAge: nil,
        diagnosticNote: nil,
        historyLines: history,
        emptyHistoryMessage: emptyHistoryMessage,
        redactedHistoryCopy: "Shaman connectivity history (redacted)\n\(copyBody)")
    }

    private static func defaultNetworkSharing(named name: String) -> NetworkSharingInfo {
      fakeNetworkSharingInfo(
        name: name,
        paused: false,
        needsUpdate: false,
        networkReadAllowed: true,
        localShare: false,
        remoteShare: true,
        pendingWithdrawal: false)
    }

    private static func workstation(named name: String, fingerprint customFingerprint: String? = nil) -> ServerRow {
      let fp = customFingerprint ?? Self.fingerprint
      return ServerRow(
        remote: fp, name: name, fingerprint: fp, access: "Full", accessRemedy: nil,
        checking: false, wrongPinNote: nil, connection: defaultConnection(),
        ways: [
          WayRow(address: "192.168.1.20:7791", state: .answering, words: "answering", login: nil),
          WayRow(address: "100.64.0.7:7791", state: .notAnswering, words: "not answering", login: nil),
        ], removal: removal(of: name),
        identityAlgorithm: "ML-DSA-87",
        identityStorageClaim: "This machine reports keeping its key in hardware.",
        identityUnknown: false,
        networkSharing: defaultNetworkSharing(named: name))
    }

    /// What removing the Remote `name` asks, as the core says it.
    private static func removal(of name: String) -> String {
      "This phone removes \(name), with what it was writing there, and asks \(name) to remove this phone too. Seeing "
        + "it again takes a new invite."
    }

    /// The scratch Server of `emptyServer`, which holds nothing.
    private static let scratch = ServerRow(
      remote: "0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9", name: "scratch",
      fingerprint: "0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9", access: "Full",
      accessRemedy: nil, checking: false, wrongPinNote: nil, connection: defaultConnection(carrying: nil),
      ways: [WayRow(address: "192.168.1.50:7791", state: .answering, words: "answering", login: nil)],
      removal: removal(of: "scratch"),
      identityAlgorithm: "P-256 with ML-DSA-65",
      identityStorageClaim: "This machine reports splitting its key between hardware and software.",
      identityUnknown: false,
      networkSharing: defaultNetworkSharing(named: "scratch"))

    private static let laptop = ServerRow(
      remote: "5d1e8f0a2c4b6d8e0f1a3c5e7b9d2f4a6c8e0b1d3f5a7c9e2b4d6f8a0c1e3b5d", name: "laptop",
      fingerprint: "5d1e8f0a2c4b6d8e0f1a3c5e7b9d2f4a6c8e0b1d3f5a7c9e2b4d6f8a0c1e3b5d", access: "Full",
      accessRemedy: nil, checking: false, wrongPinNote: nil, connection: defaultConnection(),
      ways: [WayRow(address: "100.84.12.7:7791", state: .answering, words: "answering", login: nil)],
      removal: removal(of: "laptop"),
      identityAlgorithm: "ML-DSA-87",
      identityStorageClaim: "This machine reports keeping its key in hardware.",
      identityUnknown: false,
      networkSharing: defaultNetworkSharing(named: "laptop"))

    private static let homelab = ServerRow(
      remote: "e2b4d6f8a0c1e3b55d1e8f0a2c4b6d8e0f1a3c5e7b9d2f4a6c8e0b1d3f5a7c9a", name: "homelab",
      fingerprint: "e2b4d6f8a0c1e3b55d1e8f0a2c4b6d8e0f1a3c5e7b9d2f4a6c8e0b1d3f5a7c9a", access: "Full",
      accessRemedy: nil, checking: false, wrongPinNote: nil, connection: defaultConnection(carrying: "Direct · TCP"),
      ways: [WayRow(address: "192.168.1.40:7791", state: .answering, words: "answering", login: nil)],
      removal: removal(of: "homelab"),
      identityAlgorithm: "ML-DSA-87",
      identityStorageClaim: "This machine reports keeping its key in software.",
      identityUnknown: false,
      networkSharing: defaultNetworkSharing(named: "homelab"))

    private static func device(in scenario: Scenario) -> ThisDevice {
      let note =
        "Servers paired from now on know this phone by this name. Those already paired keep the name they were given."
      let fingerprint = "3f9a1c07d24e8b56a0c3e19f7d5b2a48c6e0f1d39b7a25c84e6d0f2a1b3c5d7e"
      let pairAgain =
        "This phone has a new identity key, so no server it was paired with knows it any more. Pair with each of them again."
      let lingeringWarning =
        "Servers and relays that were previously paired or signed in with this phone can retain old peer and relay login entries indefinitely. Making a fresh pairing or logging in again under a new fingerprint does not revoke those old records, and anyone able to prove the old identity can still exercise remaining trust there. If you suspect compromise, remove surviving old peer and relay login entries on those servers and relays."
      let name = scenario == .fresh ? "iPhone" : "Pocket"
      return ThisDevice(
        name: name, nameNote: note, fingerprint: fingerprint,
        identityStatus: "In the Secure Enclave (ML-DSA-87)",
        identityState: .present,
        pairAgain: scenario == .pairAgain ? pairAgain : nil,
        lingeringAuthorityWarning: scenario == .pairAgain ? lingeringWarning : nil,
        protocolVersion: 147,
        visualDisplay: visualDisplaySetting(selected: .interactive))
    }
  }

  /// A window the fake handed out, held without holding it up.
  private struct Held: Sendable {
    weak var window: FakeWindow?
  }

  /// How the fake's phone stands at a relay.
  enum FakeRelayStanding: Sendable {
    case loggedIn(String)
    case otherAccount(String)
    /// A login is under way there, where the phone stood logged in under the account given, if any, before.
    case loggingIn(String?)

    var account: String? {
      switch self {
      case .loggedIn(let account), .otherAccount(let account): account
      case .loggingIn(let account): account
      }
    }
  }

  /// A login the fake has under way.
  struct FakeLogin: Sendable {
    let title: String
    let continuation: AsyncStream<DeviceLogin>.Continuation
    let task: Task<Void, Never>
  }

  /// The streams a fake model is followed by, each told the model whole on every change.
  final class Listeners<Model: Sendable>: Sendable {
    private let continuations = Mutex<[Int: AsyncStream<Model>.Continuation]>([:])
    private let next = Atomic<Int>(0)

    /// A stream beginning with `now`.
    func stream(now: Model) -> AsyncStream<Model> {
      let id = next.add(1, ordering: .relaxed).oldValue
      return AsyncStream(bufferingPolicy: .bufferingNewest(1)) { continuation in
        continuation.yield(now)
        continuations.withLock { $0[id] = continuation }
        continuation.onTermination = { [weak self] _ in
          _ = self?.continuations.withLock { $0.removeValue(forKey: id) }
        }
      }
    }

    func tell(_ model: Model) {
      for continuation in continuations.withLock({ Array($0.values) }) {
        continuation.yield(model)
      }
    }
  }
#endif
