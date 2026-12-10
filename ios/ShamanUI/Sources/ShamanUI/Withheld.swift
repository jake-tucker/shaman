import SwiftUI

/// A quiet tag beside where a screen stands: what its Remote lets this phone do least of, "read-only", "routine limit",
/// of which one that limits nothing wears none; or the Approval Posture a Subagent was held to. Where it stands says
/// less before it does.
struct AccessTag: View {
  let words: String

  var body: some View {
    Text(verbatim: words)
      .font(.caption2.weight(.medium))
      .foregroundStyle(.secondary)
      .lineLimit(1)
      .truncationMode(.middle)
      .padding(.horizontal, 6)
      .padding(.vertical, 1)
      .background(Color(.secondarySystemFill), in: Capsule())
      .layoutPriority(1)
  }
}

/// What stands in a composer's place where the Remote does not let this phone work with its Sessions: why, in the core's
/// words. What the composer held is kept, and is back in it once the Remote lets it.
struct WithheldLine: View {
  let words: String

  var body: some View {
    Label {
      Text(verbatim: words)
        .fixedSize(horizontal: false, vertical: true)
    } icon: {
      Image(systemName: "lock")
    }
    .font(.footnote)
    .foregroundStyle(.secondary)
    .frame(maxWidth: .infinity, alignment: .leading)
    .padding(.horizontal, 14)
    .padding(.vertical, 10)
    .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 20))
    .accessibilityElement(children: .combine)
  }
}
