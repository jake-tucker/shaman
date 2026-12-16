import Foundation
import Testing

/// What the app's Info settings say of it, as the built app carries them: hosted in the app, its bundle is the app's.
@Suite struct InfoTests {
  private let info = Bundle.main.infoDictionary ?? [:]

  /// The QR code holds the bare Invite, so the app opens no link of its own.
  @Test func theAppRegistersNoURLScheme() {
    #expect(Bundle.main.bundleIdentifier == "com.jaketucker.shaman")
    #expect(info["CFBundleURLTypes"] == nil)
  }

  /// The scanner asks for the camera, which iOS refuses an app saying nothing of why it would use it.
  @Test func theAppSaysWhyItWouldUseTheCamera() {
    let why = info["NSCameraUsageDescription"] as? String
    #expect(why?.isEmpty == false)
  }

  /// Bonjour discovery browses `_shaman._tcp` for paired machines alone and explains local network access clearly.
  @Test func theAppDeclaresBonjourDiscoveryAndLocalNetworkUsage() throws {
    let services = try #require(info["NSBonjourServices"] as? [String])
    #expect(services == ["_shaman._tcp"])
    let why = try #require(info["NSLocalNetworkUsageDescription"] as? String)
    #expect(!why.isEmpty)
    #expect(why.contains("pair"))
    #expect(why.contains("local network"))
  }

  /// Every iPhone turns, as no device is told from another, but none is held upside down.
  @Test func theAppTurnsToEitherSideAndNotUpsideDown() throws {
    let held = try #require(info["UISupportedInterfaceOrientations"] as? [String])
    #expect(
      Set(held) == [
        "UIInterfaceOrientationPortrait", "UIInterfaceOrientationLandscapeLeft", "UIInterfaceOrientationLandscapeRight",
      ])
    for device in ["iphone", "ipad"] {
      #expect(info["UISupportedInterfaceOrientations~\(device)"] == nil)
    }
  }
}
