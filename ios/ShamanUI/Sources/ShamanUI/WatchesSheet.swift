import ShamanCore
import SwiftUI

/// Server-run watches, including pull requests that follow reviews quietly.
/// Opening or refreshing the sheet reads the session's list without asking GitHub.
struct WatchesSheet: View {
  let model: SessionModel
  @Environment(\.dismiss) private var dismiss
  @State private var url = ""
  @State private var busy = false

  var body: some View {
    NavigationStack {
      List {
        if let controls = model.frame?.watchControls {
          if controls.canStart {
            Section("Watch a workflow run") {
              TextField("GitHub Actions run URL", text: $url)
                .keyboardType(.URL)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .submitLabel(.go)
                .onSubmit { start() }
                .onChange(of: url) { model.watchInvalid = nil }
                .accessibilityIdentifier("watches.url")
              if let invalid = model.watchInvalid {
                Text(verbatim: invalid).foregroundStyle(.red).font(.footnote)
              }
              Button("Watch", action: start)
                .disabled(url.isEmpty)
                .accessibilityIdentifier("watches.start")
            }
          }
          if let list = controls.list {
            if let detail = list.detail {
              Text(verbatim: detail)
            }
            Section("Active watches") {
              if list.rows.isEmpty {
                Text("No active watches").foregroundStyle(.secondary)
              }
              ForEach(list.rows, id: \.id) { row in
                VStack(alignment: .leading, spacing: 5) {
                  Text(verbatim: row.title).font(.headline)
                  Text(verbatim: row.status)
                  Text(row.startedAt, style: .relative)
                    .font(.caption).foregroundStyle(.secondary)
                  HStack {
                    if let target = row.url, let link = URL(string: target) {
                      Link("Open on GitHub", destination: link)
                        .accessibilityIdentifier("watches.open")
                    }
                    Spacer()
                    if controls.canStop {
                      Button("Stop watching", role: .destructive) {
                        Task { await update(.stop(id: row.id)) }
                      }
                      .accessibilityIdentifier("watches.stop")
                    }
                  }
                  .buttonStyle(.borderless)
                  .padding(.top, 4)
                }
                .padding(.vertical, 4)
              }
            }
          } else if !busy {
            Button("Refresh") { Task { await update(.refresh) } }
          }
        }
      }
      .accessibilityIdentifier("watches.list")
      .disabled(busy)
      .refreshable { await update(.refresh) }
      .navigationTitle("Watches")
      .navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .confirmationAction) {
          Button("Done") { dismiss() }
            .accessibilityIdentifier("watches.done")
        }
        if busy {
          ToolbarItem(placement: .cancellationAction) { ProgressView() }
        }
      }
      .safeAreaInset(edge: .top) {
        if let banner = model.banner {
          Banner(text: banner)
            .onTapGesture { model.dismissBanner() }
            .accessibilityAddTraits(.isButton)
            .accessibilityHint("Dismisses this")
        }
      }
      .task { await update(.refresh) }
    }
    .presentationBackground(Color(.systemBackground))
    .toolbarVerticalBehavior(.disabled)
  }

  private func start() {
    guard !url.isEmpty else { return }
    Task { await update(.start(url: url)) }
  }

  private func update(_ action: WatchAction) async {
    guard !busy else { return }
    busy = true
    defer { busy = false }
    if await model.updateWatches(action), case .start = action { url = "" }
  }
}
