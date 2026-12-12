#if DEBUG
  import Foundation
  import ShamanCore

  /// What one of the fake's Remotes lets the phone do, and the words the core says it in, a Remote being called `named`
  /// mid-sentence: by its name beside others, and otherwise "the server".
  enum FakeAccess: Sendable, Equatable {
    /// It is too old to say, and limits nothing.
    case unsaid
    case full
    /// Its Sessions may be worked with, up to routine work.
    case operate
    /// Its Sessions may only be read.
    case observe
    /// It lets the phone do nothing until its owner resumes it.
    case paused

    /// How the sheet of Servers says it.
    var summary: String? {
      switch self {
      case .unsaid: nil
      case .full: "Full"
      case .operate: "Operate · routine"
      case .observe: "Observe · ask"
      case .paused: "Paused"
      }
    }

    /// The quiet tag a screen of its wears.
    var tag: String? {
      switch self {
      case .unsaid, .full: nil
      case .operate: "routine limit"
      case .observe: "read-only"
      case .paused: "paused"
      }
    }

    /// What stands where a composer would, where its Sessions may not be worked with.
    func withheld(_ named: String) -> String? {
      switch self {
      case .unsaid, .full, .operate: nil
      case .observe: "Read-only access on \(named) — ask its owner to allow operating sessions"
      case .paused: "Access to \(named) is paused. Its owner can resume it there."
      }
    }

    /// What is said under a Session already read that is kept up to date no more.
    static func stale(_ named: String) -> String {
      "Access to \(named) is paused, so this session is no longer kept up to date here"
    }

    /// Why a Session running unrestricted takes no Prompt here, and what lowers it, where its Remote holds the phone to
    /// routine work.
    func aboveCeiling(_ named: String) -> CeilingBanner? {
      guard self == .operate else { return nil }
      return CeilingBanner(
        words: "This session's approval posture (Allow everything) exceeds your routine limit on \(named). Lower it to "
          + "send prompts.",
        lower: "Lower this session to Accept edits")
    }

    /// Why an ACP Provider's mode may not be chosen, where its Remote holds the phone to any limit.
    func whyModesNotAllowed(_ named: String) -> String? {
      switch self {
      case .unsaid, .full: nil
      case .operate, .observe, .paused: "Requires unrestricted access on \(named)"
      }
    }

    /// What the Workspace Picker says beneath the Workspaces of one whose directories the phone may not read.
    func pickerNote(_ named: String) -> String? {
      self == .observe ? "Directory browsing is not allowed on \(named)" : nil
    }
  }
#endif
