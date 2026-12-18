import ShamanCore
import SwiftUI
import UIKit

/// Whether the app is in front, which is the app's and no window's own: it leaves the front as the last of its scenes
/// on screen goes to the background, and comes to it on genuine return when a scene becomes active while the app was
/// not in the foreground. System overlays (`.active -> .inactive -> .active`) leave the app in the foreground and do
/// not fire a second `.came` or `.left` (ADR-0123).
@MainActor
final class Front {
  enum Change {
    /// A scene became active while the app was not in the foreground (initial activation or genuine return from
    /// background).
    case came
    /// No scene is in the foreground any longer (last background departure).
    case left
  }

  /// The phase each scene was last in, of those that have had one and have not gone.
  private var phases: [ObjectIdentifier: ScenePhase] = [:]
  /// Whether the app is currently in the foreground (stays true across transient system overlays).
  private var foreground = false
  private let tell: (Change) -> Void

  init(tell: @escaping (Change) -> Void) {
    self.tell = tell
  }

  /// Hears the phase `scene` is now in, or that it has gone where there is none, and tells what that changes.
  func scene(_ scene: ObjectIdentifier, became phase: ScenePhase?) {
    phases[scene] = phase
    if !foreground, isActive {
      foreground = true
      tell(.came)
    } else if foreground, !isInForeground {
      foreground = false
      tell(.left)
    }
  }

  private var isActive: Bool {
    phases.values.contains(.active)
  }

  private var isInForeground: Bool {
    phases.values.contains { $0 != .background }
  }
}

/// The phases of the app's scenes, as UIKit says them. A view's own `scenePhase` says nothing as its window goes, so
/// the app hears them here and in no window.
@MainActor
enum ScenePhases {
  /// Stable per-process identifier for a `UIWindowScene`, shared between scene lifecycle notifications and each
  /// window's `bindScene(_:)` call.
  static func sceneId(for scene: UIWindowScene) -> String {
    sceneId(for: ObjectIdentifier(scene))
  }

  /// Stable per-process identifier for a scene's `ObjectIdentifier`.
  static func sceneId(for id: ObjectIdentifier) -> String {
    String(UInt(bitPattern: id))
  }

  /// Converts a `ScenePhase?` reported by UIKit into the typed `AppSceneState` carried to the Rust core.
  static func appSceneState(for phase: ScenePhase?) -> AppSceneState {
    switch phase {
    case .active: .foregroundActive
    case .inactive: .foregroundInactive
    case .background: .background
    case nil: .disconnected
    @unknown default: .foregroundInactive
    }
  }

  /// Tells `heard` each phase a window of the app enters, and nil as it goes, for as long as `center` is.
  static func follow(
    _ center: NotificationCenter, _ heard: @escaping @MainActor (ObjectIdentifier, ScenePhase?) -> Void
  ) {
    let said: [(Notification.Name, ScenePhase?)] = [
      (UIScene.willEnterForegroundNotification, .inactive),
      (UIScene.didActivateNotification, .active),
      (UIScene.willDeactivateNotification, .inactive),
      (UIScene.didEnterBackgroundNotification, .background),
      (UIScene.didDisconnectNotification, nil),
    ]
    for (name, phase) in said {
      // On no queue, so it is heard before UIKit goes on, and what the core does as the app leaves the front is done.
      _ = center.addObserver(forName: name, object: nil, queue: nil) { notification in
        guard let scene = notification.object as? UIWindowScene else { return }
        MainActor.assumeIsolated {
          guard scene.session.role == .windowApplication else { return }
          heard(ObjectIdentifier(scene), phase)
        }
      }
    }
  }
}
