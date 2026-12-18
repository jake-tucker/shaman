import ShamanCore
import SwiftUI
import UIKit

/// What is followed once for the app, and not once for each of its windows: per-scene lifecycle state, the iOS
/// background time held while an act is under way (and synchronous expiry flush), the typed network path, system wake,
/// and the single shared foreground Bonjour discovery coordinator. Made as the app launches, before it has a window, so
/// it hears of every scene from its first, and kept for as long as the app is, since all of it ends with the follower.
@MainActor
public final class AppFollower {
  private var core: (any DeviceCore)?
  private var following: [Task<Void, Never>] = []
  /// Latest known scene states observed before or after `follow(_:)` is called, so scenes already active at launch are
  /// immediately reported to the Rust core once attached.
  private var knownScenes: [String: AppSceneState] = [:]
  private let paths: () -> AsyncStream<NetworkPathUpdate>
  private let wakes: () -> AsyncStream<Void>
  let lanDiscovery: LanDiscoveryCoordinator

  public convenience init() {
    self.init(scenes: .default)
  }

  init(
    scenes center: NotificationCenter,
    paths: @escaping () -> AsyncStream<NetworkPathUpdate> = { NetworkPath.updates() },
    wakes: @escaping () -> AsyncStream<Void> = { SystemWake.events() },
    lanDiscovery: LanDiscoveryCoordinator = LanDiscoveryCoordinator()
  ) {
    self.paths = paths
    self.wakes = wakes
    self.lanDiscovery = lanDiscovery
    ScenePhases.follow(center) { [weak self] scene, phase in
      guard let self else { return }
      let sceneId = ScenePhases.sceneId(for: scene)
      let state = ScenePhases.appSceneState(for: phase)
      if state == .disconnected {
        self.knownScenes.removeValue(forKey: sceneId)
      } else {
        self.knownScenes[sceneId] = state
      }
      self.core?.reportSceneState(sceneId, state: state)
    }
  }

  deinit {
    for task in following {
      task.cancel()
    }
  }

  /// Follows for `core`, the app's one, from once it is open.
  public func follow(_ core: any DeviceCore) {
    // The application is there only once the app has launched, which is after this is asked and before a task runs.
    follow(core, tasks: UIApplication.shared)
  }

  func follow(_ core: any DeviceCore, tasks: @autoclosure @escaping @MainActor () -> any BackgroundTasks) {
    for task in following {
      task.cancel()
    }
    self.core = core
    for (sceneId, state) in knownScenes {
      core.reportSceneState(sceneId, state: state)
    }
    let pathStream = paths()
    let wakeStream = wakes()
    let discovery = lanDiscovery
    following = [
      Task {
        // Held while an act is under way, whatever screen of whichever window asked it. Named, as the optimiser takes
        // what is not named for freed before iOS could take its time back, though it is not, and warns of it.
        let time = BackgroundTime(tasks: tasks(), onExpired: { core.backgroundTimeExpired() })
        await time.follow(core.actsUnderWay())
      },
      Task {
        for await update in pathStream {
          guard !Task.isCancelled else { break }
          core.networkPathUpdated(update)
        }
      },
      Task {
        for await _ in wakeStream {
          guard !Task.isCancelled else { break }
          core.noteSystemWake()
        }
      },
      Task {
        await discovery.run(following: core)
      },
    ]
  }
}
