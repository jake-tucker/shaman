import ShamanCore
import Testing

@testable import ShamanUI

@Suite struct ConnectivityDetailsTests {
  @Test func traversalCopyIsSeparateFromRedactedHistory() {
    #expect(traversalDiagnostics().hasPrefix("Shaman traversal diagnostics (all connections, Unix milliseconds)"))
  }

  @Test func serverRowsExposePassiveCarryingPathCheckAgeAndRedactedHistory() async throws {
    let core = FakeCore(.several)
    var serversIterator = core.servers().makeAsyncIterator()
    let initial = try #require(await serversIterator.next())

    let workstation = try #require(initial.remotes.first { $0.name == "workstation" })
    #expect(workstation.connection.selectedWorkPath == "Direct · QUIC")
    #expect(workstation.connection.activeConnections == ["Direct · QUIC · carrying selected work"])
    #expect(workstation.connection.hasOverlappingConnections == false)
    #expect(workstation.connection.validatedBackup == nil)
    #expect(workstation.connection.lastCheckAge == nil)
    #expect(workstation.connection.diagnosticNote == nil)
    #expect(!workstation.connection.historyLines.isEmpty)
    #expect(
      workstation.connection.emptyHistoryMessage == "No connectivity transitions recorded in the last 15 minutes.")
    #expect(workstation.connection.redactedHistoryCopy.hasPrefix("Shaman connectivity history (redacted)\n- "))
    #expect(!workstation.connection.redactedHistoryCopy.contains("workstation"))
    #expect(!workstation.connection.redactedHistoryCopy.contains("192.168."))

    let homelab = try #require(initial.remotes.first { $0.name == "homelab" })
    #expect(homelab.connection.selectedWorkPath == "Direct · TCP")

    try await core.checkConnectivity(workstation.remote)
    // `servers()` uses `.bufferingNewest(1)`, so one `.next()` after completion reads the finished state.
    let latest = try #require(await serversIterator.next())
    let afterCheck = try #require(latest.remotes.first { $0.name == "workstation" })
    #expect(afterCheck.checking == false)
    #expect(afterCheck.connection.lastCheckAge == "just now")
  }
}
