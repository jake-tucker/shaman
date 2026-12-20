import ShamanCore
import SwiftUI

/// Manages this phone's per-directed-pairing network sharing choices across paired servers: shows granted
/// `network:read` access, local sharing choice, confirmed effective status, and pending offline withdrawal warnings,
/// and supports individual and bulk edits with expansion review. Never serves, offers pair-back, or administers
/// readers.
struct NetworkSharingScreen: View {
  @State private var model: NetworkSharingModel
  private let focusedRemote: String?
  private let words = networkSharingWords()

  init(device: any DeviceCore, focusedRemote: String? = nil) {
    _model = State(initialValue: NetworkSharingModel(device: device))
    self.focusedRemote = focusedRemote
  }

  var body: some View {
    Form {
      if let remotes = model.remotes {
        if remotes.isEmpty {
          Section {
            Text(verbatim: words.emptyMessage)
              .foregroundStyle(.secondary)
              .accessibilityIdentifier("networkSharing.empty")
          }
        } else {
          bulkSection(remotes)
          serversSection(remotes)
        }
      } else {
        ProgressView()
      }
    }
    .navigationTitle("Network sharing")
    .navigationBarTitleDisplayMode(.inline)
    .safeAreaInset(edge: .top) {
      if let failure = model.failure {
        Banner(text: failure)
      }
    }
    .task { await model.follow() }
    .sheet(item: $model.pendingReview) { pending in
      NetworkSharingReviewSheet(review: pending.review) {
        await model.confirmExpansion(pending.review.eligibleRemotes)
      }
    }
  }

  private func bulkSection(_ remotes: [ServerRow]) -> some View {
    Section {
      HStack {
        Button(model.allSelected(in: remotes) ? "Clear selection" : "Select all") {
          model.toggleSelectAll(in: remotes)
        }
        .buttonStyle(.borderless)
        .accessibilityIdentifier("networkSharing.selectAll")
        Spacer()
        if !model.selected.isEmpty {
          Text(verbatim: networkSharingSelectedCount(count: UInt32(model.selected.count)))
            .font(.footnote)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier("networkSharing.selectedCount")
        }
      }
      if !model.selected.isEmpty {
        Button("Share selected…") {
          model.openBulkReview()
        }
        .disabled(!model.canShareSelected(in: remotes) || model.busy)
        .accessibilityIdentifier("networkSharing.bulkShare")

        Button("Stop sharing selected", role: .destructive) {
          Task { await model.withdrawSelected() }
        }
        .disabled(!model.canWithdrawSelected(in: remotes) || model.busy)
        .accessibilityIdentifier("networkSharing.bulkWithdraw")
      }
    } footer: {
      Text(verbatim: words.footer)
    }
  }

  private func serversSection(_ remotes: [ServerRow]) -> some View {
    Section("Paired servers") {
      ForEach(remotes, id: \.remote) { remote in
        let sharing = remote.networkSharing
        let isFocused = focusedRemote == remote.remote
        VStack(alignment: .leading, spacing: 6) {
          HStack(alignment: .firstTextBaseline, spacing: 10) {
            Button {
              model.toggleSelection(remote.remote)
            } label: {
              Image(systemName: model.selected.contains(remote.remote) ? "checkmark.circle.fill" : "circle")
                .foregroundStyle(model.selected.contains(remote.remote) ? Color.accentColor : Color.secondary)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Select \(remote.name)")
            .accessibilityIdentifier("networkSharing.\(remote.name).select")

            Text(verbatim: remote.name)
              .font(.headline)
            Spacer()
          }

          Text(verbatim: sharing.networkReadLabel)
            .font(.footnote)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier("networkSharing.\(remote.name).networkRead")

          Text(verbatim: sharing.localLabel)
            .font(.footnote)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier("networkSharing.\(remote.name).local")

          Text(verbatim: sharing.statusLine)
            .font(.footnote)
            .foregroundStyle(sharingStatusColor(sharing.effective))
            .accessibilityIdentifier("networkSharing.\(remote.name).effective")

          if let warning = sharing.pendingWithdrawalWarning {
            Text(verbatim: warning)
              .font(.footnote)
              .foregroundStyle(.orange)
              .accessibilityIdentifier("networkSharing.\(remote.name).warning")
          }

          if sharing.canWithdraw {
            Button(sharing.toggleLabel, role: .destructive) {
              Task { await model.withdraw(remote.remote) }
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .disabled(model.busy)
            .accessibilityLabel(sharing.toggleA11yLabel)
            .accessibilityIdentifier("networkSharing.\(remote.name).toggle")
          } else {
            Button(sharing.toggleLabel) {
              model.openSingleReview(remote.remote)
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .disabled(model.busy || !sharing.canEnable)
            .accessibilityLabel(sharing.toggleA11yLabel)
            .accessibilityIdentifier("networkSharing.\(remote.name).toggle")
          }
        }
        .padding(.vertical, 2)
        .listRowBackground(isFocused ? Color.accentColor.opacity(0.08) : nil)
      }
    }
  }
}

/// Colour mapping for a confirmed effective sharing status.
func sharingStatusColor(_ kind: EffectiveSharingKind) -> Color {
  switch kind {
  case .shared: .green
  case .paused, .otherNeedsUpdate: .orange
  case .privateLocal, .privateRemote, .waitingForOther: .secondary
  }
}

/// Identifiable wrapper for presenting a `NetworkSharingExpansionReview` in a sheet.
struct PendingExpansionReview: Identifiable {
  let id = UUID()
  let review: NetworkSharingExpansionReview
}

/// Deliberate expansion review sheet shown before enabling connection sharing on one or more paired servers.
struct NetworkSharingReviewSheet: View {
  let review: NetworkSharingExpansionReview
  let apply: () async -> Bool
  @State private var confirmed = false
  @State private var applying = false
  @Environment(\.dismiss) private var dismiss

  var body: some View {
    NavigationStack {
      Form {
        if !review.eligibleNames.isEmpty {
          Section("Pairings to share") {
            ForEach(review.eligibleNames, id: \.self) { name in
              Text(verbatim: name)
                .accessibilityIdentifier("networkSharing.review.server.\(name)")
            }
          }
        }
        if let excluded = review.excludedNote {
          Section {
            Text(verbatim: excluded)
              .font(.footnote)
              .foregroundStyle(.orange)
              .accessibilityIdentifier("networkSharing.review.excluded")
          }
        }
        Section("Who may see this") {
          Text(verbatim: review.localReadersSummary)
            .font(.footnote)
            .accessibilityIdentifier("networkSharing.review.localReaders")
          Text(verbatim: review.explanation)
            .font(.footnote)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier("networkSharing.review.explanation")
        }
        Section {
          Toggle(review.confirmLabel, isOn: $confirmed)
            .disabled(applying)
            .accessibilityIdentifier("networkSharing.review.confirm")
          Button(review.enableLabel) {
            applying = true
            Task {
              let done = await apply()
              applying = false
              if done { dismiss() }
            }
          }
          .bold()
          .disabled(!confirmed || applying || review.eligibleRemotes.isEmpty)
          .accessibilityIdentifier("networkSharing.review.enable")
        }
      }
      .navigationTitle(review.heading)
      .navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .cancellationAction) {
          Button("Cancel") { dismiss() }
            .disabled(applying)
            .accessibilityIdentifier("networkSharing.review.cancel")
        }
      }
    }
  }
}

/// State and actions for `NetworkSharingScreen`.
@MainActor @Observable
final class NetworkSharingModel {
  private let device: any DeviceCore
  private(set) var remotes: [ServerRow]?
  var selected: Set<String> = []
  var pendingReview: PendingExpansionReview?
  private(set) var busy = false
  private(set) var failure: String?

  init(device: any DeviceCore) {
    self.device = device
  }

  func follow() async {
    for await servers in device.servers() {
      remotes = servers.remotes
      let held = Set(servers.remotes.map(\.remote))
      selected = selected.intersection(held)
    }
  }

  func toggleSelection(_ remote: String) {
    if selected.contains(remote) {
      selected.remove(remote)
    } else {
      selected.insert(remote)
    }
  }

  func allSelected(in remotes: [ServerRow]) -> Bool {
    !remotes.isEmpty && remotes.allSatisfy { selected.contains($0.remote) }
  }

  func toggleSelectAll(in remotes: [ServerRow]) {
    if allSelected(in: remotes) {
      selected.removeAll()
    } else {
      selected = Set(remotes.map(\.remote))
    }
  }

  func canShareSelected(in remotes: [ServerRow]) -> Bool {
    remotes.contains { selected.contains($0.remote) && $0.networkSharing.eligibleForBulkEnable }
  }

  func canWithdrawSelected(in remotes: [ServerRow]) -> Bool {
    remotes.contains { selected.contains($0.remote) && $0.networkSharing.canWithdraw }
  }

  func openSingleReview(_ remote: String) {
    let review = device.reviewNetworkSharingExpansion([remote])
    guard !review.eligibleRemotes.isEmpty else { return }
    pendingReview = PendingExpansionReview(review: review)
  }

  func openBulkReview() {
    guard let remotes else { return }
    let ordered = remotes.map(\.remote).filter { selected.contains($0) }
    let review = device.reviewNetworkSharingExpansion(ordered)
    guard !review.eligibleRemotes.isEmpty else { return }
    pendingReview = PendingExpansionReview(review: review)
  }

  func confirmExpansion(_ eligibleRemotes: [String]) async -> Bool {
    busy = true
    defer { busy = false }
    do {
      if eligibleRemotes.count == 1, let only = eligibleRemotes.first {
        try await device.setNetworkSharing(only, share: true)
      } else {
        try await device.setNetworkSharingBulk(eligibleRemotes, share: true)
      }
      failure = nil
      return true
    } catch {
      failure = error.message
      return false
    }
  }

  func withdraw(_ remote: String) async {
    busy = true
    defer { busy = false }
    do {
      try await device.setNetworkSharing(remote, share: false)
      failure = nil
    } catch {
      failure = error.message
    }
  }

  func withdrawSelected() async {
    guard let remotes else { return }
    let ordered = remotes.map(\.remote).filter { selected.contains($0) }
    busy = true
    defer { busy = false }
    do {
      try await device.setNetworkSharingBulk(ordered, share: false)
      failure = nil
    } catch {
      failure = error.message
    }
  }
}

#if DEBUG
  #Preview("Network sharing") {
    NavigationStack {
      NetworkSharingScreen(device: FakeCore(.several))
    }
  }
#endif
