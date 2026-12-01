#if DEBUG
  /// The glyphs the core leads a Provider's name with, as `shaman_icons` holds them, for the fake's lines naming one:
  /// Codicons' own for each Native Provider, and its plug for every ACP Provider alike.
  enum FakeProvider {
    static let claude = "\u{ec82}"
    static let codex = "\u{ec81}"
    static let copilot = "\u{ec1e}"
    /// Codicons' plug, which leads every ACP Provider's name.
    static let acp = "\u{eb2d}"
  }
#endif
