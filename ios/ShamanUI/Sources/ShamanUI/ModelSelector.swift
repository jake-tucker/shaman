import ShamanCore
import SwiftUI

/// The model selector on the Landing: the few whole combinations of a Model and its Model Options the reader comes
/// back to, as tiles, the Server's own first and one of them chosen, each taken whole in one tap; and beneath them
/// "Other model", which asks for the sheet.
struct ModelTiles: View {
  let models: ModelSelector
  let model: NewSessionModel
  /// Told as "Other model" is tapped: the sheet opens for nothing else.
  let other: () -> Void

  var body: some View {
    VStack(spacing: 8) {
      ForEach(models.tiles, id: \.id) { tile in
        Button {
          model.chooseTile(tile.id)
        } label: {
          HStack(spacing: 10) {
            Group {
              if let glyph = tile.glyph {
                Glyph(glyph: glyph, style: .body)
              } else {
                Image(systemName: "sparkle")
              }
            }
            .foregroundStyle(.secondary)
            .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 1) {
              Text(verbatim: tile.name)
                .font(.subheadline.weight(.semibold))
              Text(verbatim: tile.detail)
                .font(.caption)
                .foregroundStyle(.secondary)
            }
            .multilineTextAlignment(.leading)
            Spacer(minLength: 8)
            Image(systemName: tile.chosen ? "largecircle.fill.circle" : "circle")
              .foregroundStyle(tile.chosen ? AnyShapeStyle(.tint) : AnyShapeStyle(.tertiary))
              .accessibilityHidden(true)
          }
          .padding(.horizontal, 14)
          .padding(.vertical, 10)
          .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 14))
          .contentShape(RoundedRectangle(cornerRadius: 14))
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(tile.chosen ? .isSelected : [])
        .accessibilityIdentifier("landing.models.tile")
      }
      if let refused = model.refusedModel {
        ModelRefusal(words: refused)
      }
      Button(action: other) {
        Label {
          Text(verbatim: models.other)
        } icon: {
          Image(systemName: "magnifyingglass")
        }
        .font(.footnote)
      }
      .padding(.top, 2)
      .accessibilityIdentifier("landing.models.other")
    }
    .frame(maxWidth: 420)
  }
}

/// Why the selector's last choice was refused.
private struct ModelRefusal: View {
  let words: String

  var body: some View {
    Text(verbatim: words)
      .font(.caption)
      .foregroundStyle(.red)
      .fixedSize(horizontal: false, vertical: true)
      .accessibilityIdentifier("models.refused")
  }
}

/// The sheet behind "Other model": every Provider's Models in one searchable list, a section to each Provider, the
/// one chosen ticked and any that cannot be chosen dimmed, saying why; and, pinned at its foot, the Model Options of
/// the Model chosen. What is chosen in it stands on the Landing at once, however it is dismissed.
struct ModelSheetView: View {
  let model: NewSessionModel
  @State private var search = ""
  @Environment(\.dismiss) private var dismiss

  var body: some View {
    let sheet = model.landing?.models?.sheet
    NavigationStack {
      List {
        ForEach(sheet?.providers ?? [], id: \.id) { section in
          Section {
            ForEach(section.models, id: \.id) { row in
              ModelRowButton(row: row) { model.chooseModel(row.id) }
            }
          } header: {
            HStack(spacing: 6) {
              if let glyph = section.glyph {
                Glyph(glyph: glyph, style: .footnote)
              }
              Text(verbatim: section.name)
            }
            .accessibilityElement(children: .combine)
            .accessibilityIdentifier("models.provider")
          }
        }
        if let nothing = sheet?.nothing {
          Text(verbatim: nothing)
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity)
            .listRowBackground(Color.clear)
            .accessibilityIdentifier("models.nothing")
        }
      }
      .accessibilityIdentifier("models.list")
      .searchable(
        text: $search, placement: .navigationBarDrawer(displayMode: .always),
        prompt: Text(verbatim: sheet?.search ?? "")
      )
      .navigationTitle(Text(verbatim: sheet?.title ?? ""))
      .navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .confirmationAction) {
          Button("Done") { dismiss() }
            .accessibilityIdentifier("models.done")
        }
      }
      .safeAreaInset(edge: .bottom) {
        ModelSheetFoot(options: sheet?.options ?? [], model: model)
      }
    }
    // Opened unsearched each time; the core searches, as it writes every row.
    .onAppear { model.searchModels("") }
    .onChange(of: search) { model.searchModels(search) }
    // Where the Landing stands no selector any more, there is nothing to choose.
    .onChange(of: sheet == nil) {
      if sheet == nil {
        dismiss()
      }
    }
  }
}

/// A Model as a row of the sheet: its name over a line about it, what its catalog says of its price and its context
/// window, and a tick where it is chosen; dimmed, saying why, where it cannot be.
private struct ModelRowButton: View {
  let row: ModelRow
  let choose: () -> Void

  var body: some View {
    Button(action: choose) {
      HStack {
        VStack(alignment: .leading, spacing: 2) {
          Text(verbatim: row.name)
            .foregroundStyle(row.available ? .primary : .secondary)
          if let line = row.line {
            Text(verbatim: line)
              .font(.caption)
              .foregroundStyle(.secondary)
          }
        }
        Spacer(minLength: 8)
        if let facts = row.facts {
          Text(verbatim: facts)
            .font(.caption.monospaced())
            .foregroundStyle(.secondary)
        }
        Image(systemName: "checkmark")
          .fontWeight(.semibold)
          .foregroundStyle(.tint)
          .opacity(row.chosen ? 1 : 0)
          .accessibilityHidden(true)
      }
      .contentShape(Rectangle())
    }
    .buttonStyle(.plain)
    .disabled(!row.available)
    .accessibilityElement(children: .combine)
    .accessibilityAddTraits(row.chosen ? .isSelected : [])
    .accessibilityIdentifier("models.row")
  }
}

/// The Model Options of the Model chosen, at the sheet's foot: one chosen from several as a labelled menu, one turned
/// on or off as a switch, and one its Server does not let this phone set dimmed, saying why beneath it.
private struct ModelSheetFoot: View {
  let options: [ModelOptionRow]
  let model: NewSessionModel

  var body: some View {
    if !options.isEmpty || model.refusedModel != nil {
      VStack(spacing: 6) {
        if let refused = model.refusedModel {
          ModelRefusal(words: refused)
        }
        ForEach(options, id: \.id) { option in
          VStack(alignment: .leading, spacing: 2) {
            ModelOptionControlRow(option: option, model: model)
              .disabled(option.whyNotAllowed != nil)
            if let why = option.whyNotAllowed {
              Text(verbatim: why)
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityIdentifier("models.option.\(option.id).why")
            }
          }
        }
      }
      .padding(.horizontal, 20)
      .padding(.vertical, 10)
      .background(.bar)
    }
  }
}

/// A Model Option beside what sets it, its label dimmed as its control is where it cannot be set.
private struct ModelOptionControlRow: View {
  let option: ModelOptionRow
  let model: NewSessionModel

  var body: some View {
    switch option.control {
    case .select(let choices, let chosen):
      LabeledContent {
        Picker(
          selection: Binding {
            chosen
          } set: { choice in
            model.chooseOption(option.id, choice: choice)
          }
        ) {
          ForEach(choices, id: \.id) { choice in
            Text(verbatim: choice.label)
              .tag(choice.id)
              .selectionDisabled(!choice.available)
          }
        } label: {
          Text(verbatim: option.label)
        }
        .pickerStyle(.menu)
        .labelsHidden()
        .accessibilityIdentifier("models.option.\(option.id)")
      } label: {
        label
      }
    case .toggle(let on):
      Toggle(
        isOn: Binding {
          on
        } set: { on in
          model.toggleOption(option.id, on: on)
        }
      ) {
        label
      }
      .accessibilityIdentifier("models.option.\(option.id)")
    }
  }

  private var label: some View {
    Text(verbatim: option.label)
      .foregroundStyle(option.whyNotAllowed == nil ? .primary : .secondary)
  }
}

#if DEBUG
  #Preview("The sheet") {
    let model = NewSessionModel(core: FakeWindow(.composing))
    ModelSheetView(model: model)
      .task { await model.follow() }
  }
#endif
