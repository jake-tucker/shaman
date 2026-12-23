#if DEBUG
  import ShamanCore

  /// The Model Catalog the fake's workstation offers, and the Landing's model selector over it, as the core would
  /// write it: the tiles, the sheet behind "Other model" and the Model Options of the Model chosen.
  enum FakeModels {
    /// How far the workstation's Models have been read.
    enum Standing: Sendable {
      case read
      case loading
      /// They can't be, for this.
      case unread(String)

      /// What the Landing says while the Agent last chosen is not known to be offered.
      var waits: LandingWaits? {
        switch self {
        case .read: nil
        case .loading:
          LandingWaits(words: "The models are still loading. A session can begin once they have.", own: nil)
        case .unread(let why):
          LandingWaits(words: "Could not load the models here: \(why).", own: "Use the server's own model")
        }
      }
    }

    /// A Model Option: one of several, or on or off.
    struct Option: Sendable {
      enum Kind: Sendable {
        case select([String], own: String)
        case toggle
      }
      let id: String
      let label: String
      let kind: Kind
      /// Whether it is an ACP Provider's mode, which a Server holding the phone to a limit takes none of.
      var isMode = false

      /// The value it stands at where none is chosen.
      var own: String {
        switch kind {
        case .select(_, let own): own
        case .toggle: "off"
        }
      }
    }

    struct Model: Sendable {
      /// Which Model it is, by its Provider and its own identity, as a row of the sheet carries it.
      let id: String
      let name: String
      let about: String
      /// One to four, its price category.
      let price: Int
      let context: String
      var unavailable = false
      var options: [Option] = []

      /// This Model with each of its options at its own value.
      var own: Combination {
        Combination(model: id, values: Dictionary(uniqueKeysWithValues: options.map { ($0.id, $0.own) }))
      }
    }

    struct Provider: Sendable {
      let id: String
      let name: String
      let glyph: String
      let models: [Model]
    }

    /// A whole combination: a Model and the value each of its options stands at.
    struct Combination: Equatable, Sendable {
      let model: String
      var values: [String: String]

      /// Which combination it is, as a tile carries it.
      var id: String {
        ([model] + values.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }).joined(separator: ";")
      }
    }

    private static func effort(_ choices: [String], _ own: String) -> Option {
      Option(id: "effort", label: "Effort", kind: .select(choices, own: own))
    }
    private static let fast = Option(id: "fast", label: "Fast", kind: .toggle)

    /// Every Provider the workstation hosts.
    static let native: [Provider] = [
      Provider(
        id: "claude", name: "Claude", glyph: FakeProvider.claude,
        models: [
          Model(
            id: "claude/fable-5-2", name: "Fable 5.2", about: "Most capable, for long and hard work", price: 3,
            context: "1M", options: [effort(["low", "medium", "high", "xhigh", "max"], "high"), fast]),
          Model(
            id: "claude/opus-5-5", name: "Opus 5.5", about: "Deep reasoning at a lower price", price: 3,
            context: "1M", options: [effort(["low", "medium", "high", "xhigh", "max"], "high"), fast]),
          Model(
            id: "claude/sonnet-5-5", name: "Sonnet 5.5", about: "Balanced, for everyday coding", price: 2,
            context: "1M", options: [effort(["low", "medium", "high"], "medium")]),
          Model(
            id: "claude/haiku-5-5", name: "Haiku 5.5", about: "Fastest, for small edits", price: 1, context: "200K"),
        ]),
      Provider(
        id: "codex", name: "Codex", glyph: FakeProvider.codex,
        models: [
          Model(
            id: "codex/gpt-codex", name: "GPT-5.2 Codex", about: "Tuned for agentic coding", price: 2, context: "400K",
            options: [
              effort(["minimal", "low", "medium", "high"], "medium"),
              Option(id: "verbosity", label: "Verbosity", kind: .select(["terse", "normal", "wordy"], own: "normal")),
            ]),
          Model(
            id: "codex/gpt", name: "GPT-5.2", about: "General purpose", price: 2, context: "400K",
            options: [effort(["minimal", "low", "medium", "high"], "medium")]),
          Model(id: "codex/gpt-mini", name: "GPT-5.2 mini", about: "Cheap and quick", price: 1, context: "400K"),
        ]),
      Provider(
        id: "copilot", name: "Copilot", glyph: FakeProvider.copilot,
        models: [
          Model(
            id: "copilot/sonnet", name: "Claude Sonnet 5.5", about: "Through your Copilot plan", price: 2,
            context: "200K"),
          Model(
            id: "copilot/gpt", name: "GPT-5.2", about: "Through your Copilot plan", price: 2, context: "128K",
            options: [effort(["low", "medium", "high"], "medium")]),
          Model(
            id: "copilot/gemini", name: "Gemini 3 Pro", about: "Through your Copilot plan", price: 3, context: "128K",
            unavailable: true),
        ]),
    ]

    /// The one Provider of a workstation that runs its Agents over ACP.
    static let acp: [Provider] = [
      Provider(
        id: "gemini", name: "Gemini CLI", glyph: FakeProvider.acp,
        models: [
          Model(
            id: "gemini/pro", name: "Gemini 3 Pro", about: "Over ACP", price: 2, context: "1M",
            options: [
              Option(
                id: "mode", label: "Mode", kind: .select(["default", "auto edit", "yolo"], own: "default"), isMode: true
              )
            ]
          ),
          Model(id: "gemini/flash", name: "Gemini 3 Flash", about: "Over ACP", price: 1, context: "1M"),
        ])
    ]

    /// The one combination the phone last began a Session with on that workstation, in a mode it chose.
    static let acpRecents: [Combination] = [Combination(model: "gemini/pro", values: ["mode": "yolo"])]

    /// How many combinations are kept, as the core keeps them: more than stand as tiles.
    static let kept = 8

    /// The combinations the phone last began Sessions with on the workstation, the latest first.
    static let recents: [Combination] = [
      Combination(model: "claude/opus-5-5", values: ["effort": "xhigh", "fast": "on"]),
      Combination(model: "codex/gpt-codex", values: ["effort": "medium", "verbosity": "normal"]),
    ]

    /// What a window chooses among: the catalog, the Server's own combination, what is chosen, the combinations kept,
    /// what the sheet is searched for and why no mode may be chosen, where none may.
    struct Choosing: Sendable {
      let catalog: [Provider]
      var chosen: Combination?
      var recents: [Combination]
      var query = ""
      var whyNoModes: String?

      /// The Server's own: its first Provider's first Model, each option at its own value.
      var own: Combination { allowed(catalog[0].models[0].own) }

      /// What a Session begun now begins with.
      var standing: Combination { chosen.map(allowed) ?? own }

      /// `combination` as the Server takes it from the phone: naming no mode where it takes none.
      private func allowed(_ combination: Combination) -> Combination {
        guard whyNoModes != nil, let (_, model) = find(combination.model) else { return combination }
        var combination = combination
        for option in model.options where option.isMode {
          combination.values[option.id] = nil
        }
        return combination
      }

      private func find(_ model: String) -> (Provider, Model)? {
        for provider in catalog {
          if let found = provider.models.first(where: { $0.id == model }) {
            return (provider, found)
          }
        }
        return nil
      }

      /// The combinations the tiles stand: the Server's own, then the ones kept, three at most, what is chosen second
      /// where it would not stand otherwise.
      var combinations: [Combination] {
        var tiles = [own]
        // One whose Model the catalog no longer offers to be chosen stands as no tile.
        for recent in recents.map(allowed) where !tiles.contains(recent) && find(recent.model)?.1.unavailable == false {
          tiles.append(recent)
        }
        tiles = Array(tiles.prefix(3))
        if !tiles.contains(standing) {
          tiles.insert(standing, at: 1)
        }
        return Array(tiles.prefix(3))
      }

      /// The selector as the core would write it.
      var selector: ModelSelector {
        let standing = standing
        let tiles = combinations.enumerated().compactMap { index, combination -> ModelTile? in
          guard let (provider, model) = find(combination.model) else { return nil }
          let words = model.options.compactMap { option -> String? in
            if option.isMode && whyNoModes != nil {
              return nil
            }
            let value = combination.values[option.id] ?? option.own
            switch option.kind {
            case .select: return value
            case .toggle: return value == "on" ? option.label : nil
            }
          }
          return ModelTile(
            id: combination.id, glyph: provider.glyph, name: model.name,
            detail: ([provider.name] + words + (index == 0 ? ["default"] : [])).joined(separator: " · "),
            chosen: combination == standing)
        }
        let query = query.trimmingCharacters(in: .whitespaces).lowercased()
        let sections = catalog.compactMap { provider -> ModelSection? in
          let named = query.isEmpty || provider.name.lowercased().contains(query)
          let rows = provider.models.filter { named || $0.name.lowercased().contains(query) }.map { model in
            ModelRow(
              id: model.id, name: model.name, line: model.unavailable ? "Unavailable" : model.about,
              facts: String(repeating: "$", count: model.price) + " · " + model.context,
              chosen: model.id == standing.model, available: !model.unavailable)
          }
          return rows.isEmpty
            ? nil : ModelSection(id: provider.id, glyph: provider.glyph, name: provider.name, models: rows)
        }
        let options = (find(standing.model)?.1.options ?? []).map { option in
          let value = standing.values[option.id] ?? option.own
          let why = option.isMode ? whyNoModes : nil
          let control: ModelOptionControl =
            switch option.kind {
            case .select(let choices, _):
              .select(
                choices: choices.map { ModelOptionChoiceRow(id: $0, label: $0, available: why == nil) }, chosen: value)
            case .toggle: .toggle(on: value == "on")
            }
          return ModelOptionRow(id: option.id, label: option.label, control: control, whyNotAllowed: why)
        }
        return ModelSelector(
          tiles: tiles, other: "Other model",
          sheet: ModelSheet(
            title: "Model", search: "Models", providers: sections, nothing: sections.isEmpty ? "No models match" : nil,
            options: options))
      }

      /// What choosing the tile `id` chooses: none for the Server's own.
      func tile(_ id: String) throws(ActError) -> Combination? {
        guard let chosen = combinations.first(where: { $0.id == id }) else {
          throw .Gone(message: "That is no longer offered")
        }
        return choice(chosen)
      }

      /// What choosing `combination` holds as chosen, by whichever way it was chosen: none where it is the Server's
      /// own, which a Session that names no Agent gets.
      private func choice(_ combination: Combination) -> Combination? {
        combination == own ? nil : combination
      }

      /// What choosing the Model `id` chooses: it with each option at its own value, or what is chosen, where it is
      /// that Model already; none where that is the Server's own.
      func model(_ id: String) throws(ActError) -> Combination? {
        guard let (_, model) = find(id) else { throw .Gone(message: "That is no longer offered") }
        if model.unavailable {
          throw .Invalid(message: "Unavailable")
        }
        return choice(standing.model == id ? standing : allowed(model.own))
      }

      /// What is chosen with its Model's option `option` set to `value`; none where that is the Server's own. Refused,
      /// saying why, where the Server does not let the phone set it.
      func setting(_ option: String, to value: String) throws(ActError) -> Combination? {
        var standing = standing
        guard let offered = find(standing.model)?.1.options.first(where: { $0.id == option }) else {
          throw .Gone(message: "That is no longer offered")
        }
        if offered.isMode, let whyNoModes {
          throw .Forbidden(message: whyNoModes)
        }
        switch offered.kind {
        case .select(let choices, _) where choices.contains(value): break
        case .toggle where value == "on" || value == "off": break
        default: throw .Gone(message: "That is no longer offered")
        }
        standing.values[option] = value
        return choice(standing)
      }
    }
  }
#endif
