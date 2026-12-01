#if DEBUG
  /// The glyph the core leads a Native Provider's name with, as `shaman_icons` holds it, for the fake's lines naming
  /// one: Codicons' own for Claude, Codex and Copilot, and none for any other, which the core would lead with nothing.
  enum FakeProvider {
    /// The glyph of the Provider `line` begins by naming, where it is one the core has a glyph for.
    static func glyph(leading line: String) -> String? {
      switch line.split(separator: " ").first {
      case "Claude": "\u{ec82}"
      case "Codex": "\u{ec81}"
      case "Copilot": "\u{ec1e}"
      default: nil
      }
    }
  }
#endif
