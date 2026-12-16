import ShamanCore
import UIKit

/// What is followed once for the app, and not once for each of its windows: whether it is in front, the iOS background
/// time held while an act is under way, the network path, system wake, and the single shared foreground Bonjour
/// discovery coordinator. Made as the app launches, before it has a window, so it hears of every scene from its first,
/// and kept for as long as the app is, since all of it ends with the follower.
@MainActor
public final class AppFollower {
  private var core: (any DeviceCore)?
  private var following: [Task<Void, Never>] = []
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
    let front = Front { [weak self] change in
      // The core is told when the app comes to the front, so it checks every Remote and restarts foreground discovery
      // on genuine return, and when it leaves, when it stops discovery and flushes drafts without closing primary
      // connections.
      switch change {
      case .came: self?.core?.cameToFront()
      case .left: self?.core?.leftFront()
      }
    }
    ScenePhases.follow(center) { scene, phase in
      front.scene(scene, became: phase)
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
    let pathStream = paths()
    let wakeStream = wakes()
    let discovery = lanDiscovery
    following = [
      Task {
        // Held while an act is under way, whatever screen of whichever window asked it. Named, as the optimiser takes
        // what is not named for freed before iOS could take its time back, though it is not, and warns of it.
        let time = BackgroundTime(tasks: tasks())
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
