import ShamanCore
import Testing

@testable import ShamanUI

@Suite struct NetworkSharingTests {
  @Test @MainActor func individualReviewAndImmediateWithdrawalUpdateSharingState() async throws {
    let core = FakeCore(.several)
    let model = NetworkSharingModel(device: core)
    let follow = Task { await model.follow() }
    defer { follow.cancel() }

    var serversIterator = core.servers().makeAsyncIterator()
    let initial = try #require(await serversIterator.next())
    let workstation = try #require(initial.remotes.first { $0.name == "workstation" })
    #expect(workstation.networkSharing.networkReadLabel == "Network read: allowed")
    #expect(workstation.networkSharing.localShare == false)
    #expect(workstation.networkSharing.localLabel == "Local sharing: off")
    #expect(workstation.networkSharing.effective == .privateLocal)
    #expect(workstation.networkSharing.effectiveLabel == "Private on this machine")

    // Expansion review explains no local serving, inspection disclosures, and no remote reader list fetch.
    #expect(workstation.networkSharing.canEnable == true)
    #expect(workstation.networkSharing.canWithdraw == false)
    #expect(networkSharingWords().shareToggleLabel == "Share connection details")
    #expect(networkSharingSelectedCount(count: 2) == "2 selected")
    model.openSingleReview(workstation.remote)
    let review = try #require(model.pendingReview?.review)
    #expect(review.eligibleNames == ["workstation"])
    #expect(review.localReadersSummary.contains("does not serve"))
    #expect(review.explanation.contains("does not fetch workstation"))
    #expect(review.explanation.contains("addresses, interfaces, transports, relays, Tailscale observations"))

    let applied = await model.confirmExpansion(review.eligibleRemotes)
    #expect(applied)
    let afterEnable = try #require(await serversIterator.next())
    let enabledRow = try #require(afterEnable.remotes.first { $0.name == "workstation" })
    #expect(enabledRow.networkSharing.localShare == true)
    #expect(enabledRow.networkSharing.effective == .shared)
    #expect(enabledRow.networkSharing.effectiveLabel == "Shared")

    // Withdrawal takes effect immediately without a review dialog.
    await model.withdraw(workstation.remote)
    let afterWithdraw = try #require(await serversIterator.next())
    let withdrawnRow = try #require(afterWithdraw.remotes.first { $0.name == "workstation" })
    #expect(withdrawnRow.networkSharing.localShare == false)
    #expect(withdrawnRow.networkSharing.effective == .privateLocal)
    #expect(withdrawnRow.networkSharing.pendingWithdrawalWarning == nil)
  }

  @Test func bulkEnableExcludesPausedAndOlderServersWithoutSayingVersionOrFloor() async throws {
    // Paused server in `.limited`: homelab is paused, workstation and laptop are not.
    let limited = FakeCore(.limited)
    var limitedIter = limited.servers().makeAsyncIterator()
    let limitedInitial = try #require(await limitedIter.next())
    let homelabPaused = try #require(limitedInitial.remotes.first { $0.name == "homelab" })
    #expect(homelabPaused.networkSharing.networkReadLabel == "Network read: paused")
    #expect(homelabPaused.networkSharing.effective == .paused)
    #expect(homelabPaused.networkSharing.eligibleForBulkEnable == false)

    let allLimitedIds = limitedInitial.remotes.map(\.remote)
    let limitedReview = limited.reviewNetworkSharingExpansion(allLimitedIds)
    #expect(!limitedReview.eligibleNames.contains("homelab"))
    #expect(limitedReview.excludedNote?.contains("homelab (paused)") == true)

    try await limited.setNetworkSharingBulk(allLimitedIds, share: true)
    let limitedAfter = try #require(await limitedIter.next())
    let homelabAfter = try #require(limitedAfter.remotes.first { $0.name == "homelab" })
    #expect(homelabAfter.networkSharing.localShare == false)
    #expect(homelabAfter.networkSharing.effective == .paused)

    // Older server in `.releases`: homelab needs an update and never says "version" or "floor".
    let releases = FakeCore(.releases)
    var releasesIter = releases.servers().makeAsyncIterator()
    let releasesInitial = try #require(await releasesIter.next())
    let homelabOld = try #require(releasesInitial.remotes.first { $0.name == "homelab" })
    #expect(homelabOld.networkSharing.effective == .otherNeedsUpdate)
    #expect(homelabOld.networkSharing.effectiveLabel == "Update homelab")
    #expect(!homelabOld.networkSharing.effectiveLabel.lowercased().contains("version"))
    #expect(!homelabOld.networkSharing.effectiveLabel.lowercased().contains("floor"))
    #expect(homelabOld.networkSharing.eligibleForBulkEnable == false)
  }

  @Test func offlineWithdrawalShowsPendingWarningAndGoneRemoteThrows() async throws {
    let offline = FakeCore(.offline)
    var iter = offline.servers().makeAsyncIterator()
    let initial = try #require(await iter.next())
    let workstation = try #require(initial.remotes.first { $0.name == "workstation" })

    try await offline.setNetworkSharing(workstation.remote, share: true)
    _ = try #require(await iter.next())

    try await offline.setNetworkSharing(workstation.remote, share: false)
    let afterWithdraw = try #require(await iter.next())
    let row = try #require(afterWithdraw.remotes.first { $0.name == "workstation" })
    #expect(row.networkSharing.localShare == false)
    #expect(row.networkSharing.effective == .privateLocal)
    #expect(
      row.networkSharing.pendingWithdrawalWarning
        == "workstation may still share this pairing until it receives your change.")

    do {
      try await offline.setNetworkSharing("missing-remote", share: true)
      Issue.record("expected ActError.Gone for missing remote")
    } catch .Gone {
      // expected
    } catch {
      Issue.record("expected ActError.Gone, got \(error)")
    }
  }

  @Test @MainActor func confirmationModelTwoPhasePrepareReviewAndConfirm() async throws {
    // 1. Offline preview → authenticated prepare showing proposed access + both sharing choices → confirm reviewed.
    let sharingCore = FakeCore(.fresh)
    let sharingWindow = sharingCore.window()
    let sharingModel = ConfirmationModel(core: sharingWindow, invite: FakeCore.invite)
    #expect(sharingModel.prepared == nil)
    #expect(await sharingModel.pair() == false, "must not commit before authenticated preparation")

    await sharingModel.prepare()
    let prepared = try #require(sharingModel.prepared)
    #expect(prepared.supportsReview == true)
    #expect(prepared.proposedReadAccess == "Network read: allowed")
    #expect(prepared.otherSharingLine == "workstation’s sharing choice: on")
    #expect(prepared.localSharingLabel == "Share connection details")
    #expect(prepared.initialLocalShare == true)
    #expect(prepared.disclosure.contains("does not serve") == false)
    #expect(prepared.disclosure.contains("addresses, interfaces, transports, relays"))
    #expect(prepared.cancellationNote.contains("Cancelling leaves the invite unspent"))
    #expect(sharingModel.shareConnectionDetails == true)

    let pairedShared = await sharingModel.pair()
    #expect(pairedShared)
    var sharedIter = sharingCore.servers().makeAsyncIterator()
    let sharedServers = try #require(await sharedIter.next())
    #expect(sharedServers.remotes.first?.networkSharing.localShare == true)

    // 2. Declining sharing during authenticated review keeps local sharing off.
    let decliningCore = FakeCore(.fresh)
    let decliningWindow = decliningCore.window()
    let decliningModel = ConfirmationModel(core: decliningWindow, invite: FakeCore.invite)
    await decliningModel.prepare()
    #expect(decliningModel.shareConnectionDetails == true)
    decliningModel.shareConnectionDetails = false
    let pairedDeclined = await decliningModel.pair()
    #expect(pairedDeclined)
    var declinedIter = decliningCore.servers().makeAsyncIterator()
    let declinedServers = try #require(await declinedIter.next())
    #expect(declinedServers.remotes.first?.networkSharing.localShare == false)
  }

  @Test @MainActor func cancellingAfterPreparationPreservesInviteWithoutCommitting() async throws {
    let core = FakeCore(.fresh)
    let window = core.window()
    let model = ConfirmationModel(core: window, invite: FakeCore.invite)

    await model.prepare()
    #expect(model.prepared != nil)

    model.cancelReview()
    #expect(model.prepared == nil)

    var serversIter = core.servers().makeAsyncIterator()
    let afterCancel = try #require(await serversIter.next())
    #expect(afterCancel.remotes.isEmpty, "cancelling after preparation must never commit the pairing")

    // The invite remains unspent and can still be prepared and committed later.
    await model.prepare()
    #expect(model.prepared != nil)
    #expect(await model.pair() == true)
    let afterPair = try #require(await serversIter.next())
    #expect(afterPair.remotes.count == 1)
  }

  @Test @MainActor func turningSharingOffOnAlreadySharedPairingCommitsFalseAndLeavesPrivate() async throws {
    let core = FakeCore(.paired)
    var iter = core.servers().makeAsyncIterator()
    let initial = try #require(await iter.next())
    let workstation = try #require(initial.remotes.first { $0.name == "workstation" })

    // Establish an already-shared pairing first.
    try await core.setNetworkSharing(workstation.remote, share: true)
    let afterEnable = try #require(await iter.next())
    #expect(afterEnable.remotes.first?.networkSharing.localShare == true)

    // Re-pair with the same server: preparation preserves existing local choice (on) and notes retained pairing.
    let window = core.window()
    let model = ConfirmationModel(core: window, invite: FakeCore.invite)
    await model.prepare()
    let prepared = try #require(model.prepared)
    #expect(prepared.retainedNote != nil)
    #expect(prepared.initialLocalShare == true)
    #expect(model.shareConnectionDetails == true)

    // Turning the toggle OFF commits share = false and leaves the pairing private.
    model.shareConnectionDetails = false
    let paired = await model.pair()
    #expect(paired)
    let afterRepair = try #require(await iter.next())
    let updated = try #require(afterRepair.remotes.first { $0.name == "workstation" })
    #expect(updated.networkSharing.localShare == false)
    #expect(updated.networkSharing.effective == .privateLocal)
  }

  @Test @MainActor func olderServerPreparationNamesServerAndKeepsSharingPrivate() async throws {
    let core = FakeCore(.fresh)
    let window = core.window()
    let model = ConfirmationModel(core: window, invite: "shaman-v2-fake-workstation-older")

    await model.prepare()
    let prepared = try #require(model.prepared)
    #expect(prepared.supportsReview == false)
    #expect(prepared.initialLocalShare == false)
    #expect(model.shareConnectionDetails == false)
    #expect(prepared.proposedReadAccess == "Network read: off (update workstation)")
    #expect(prepared.otherSharingLine == "workstation’s sharing choice: update workstation")
    #expect(!prepared.proposedReadAccess.lowercased().contains("version"))
    #expect(!prepared.proposedReadAccess.lowercased().contains("floor"))
    #expect(!prepared.otherSharingLine.lowercased().contains("version"))
    #expect(!prepared.otherSharingLine.lowercased().contains("floor"))

    #expect(await model.pair() == true)
    var iter = core.servers().makeAsyncIterator()
    let servers = try #require(await iter.next())
    #expect(servers.remotes.first?.networkSharing.localShare == false)
  }
}
