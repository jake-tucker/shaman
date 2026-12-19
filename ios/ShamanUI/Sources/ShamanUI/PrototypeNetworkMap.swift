#if DEBUG
  import SwiftUI

  // Throwaway native review. Run scripts/ios-prototype-network-map.sh [A|B|C].
  // No transport dependencies. All events and measurements are local fixtures.
  private let phone = "This iPhone"
  private let studio = "Studio"
  private let field = "Field"
  private let servers = [studio, "laptop", "homelab", "scratch"]

  private func argument(_ key: String) -> String? {
    let args = ProcessInfo.processInfo.arguments
    guard let i = args.firstIndex(of: "--" + key), args.indices.contains(i + 1) else { return nil }
    return args[i + 1]
  }

  struct PrototypeMapEntry: View {
    static var enabled: Bool { argument("fake") == "several" && argument("network-map") != nil }
    let server: String?
    @State private var presented = false
    @State private var started = false
    @State private var initialFocus: String?

    var body: some View {
      Section {
        Button {
          presented = true
        } label: {
          Label(
            server == nil ? "Network map" : "Show on network map", systemImage: "point.3.connected.trianglepath.dotted")
        }
        .accessibilityIdentifier("map.open")
      }
      .fullScreenCover(isPresented: $presented) {
        PrototypeNetworkMap(entry: server ?? initialFocus ?? phone)
      }
      .onAppear {
        if server == nil, !started, argument("focus") != nil {
          started = true
          initialFocus = argument("focus")
          presented = true
        }
      }
      .onChange(of: presented) { if !presented { initialFocus = nil } }
    }
  }

  private enum Layout: String, CaseIterable {
    case cards = "A"
    case timeline = "B"
    case compare = "C"
    var title: String {
      switch self {
      case .cards: "Connections"
      case .timeline: "Timeline"
      case .compare: "Compare"
      }
    }
  }

  private enum Step: String, CaseIterable {
    case start = "Start"
    case handoff = "Handoff"
    case replace = "Replace"
  }

  private struct Selection {
    var machine: String
    var connection = "A"
    var pan: CGSize = .zero
    var zoom = 1.0
  }

  private struct PrototypeNetworkMap: View {
    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var systemReduceMotion
    @Environment(\.dynamicTypeSize) private var typeSize
    @State private var layout = Layout(rawValue: argument("network-map") ?? "") ?? .cards
    @State private var step = Step(rawValue: argument("step") ?? "") ?? .start
    @State private var selection: Selection
    @State private var history: [Selection] = []
    @State private var crowded = CommandLine.arguments.contains("--crowded")
    @State private var denied = CommandLine.arguments.contains("--denied")
    @State private var stale = CommandLine.arguments.contains("--wake")
    @State private var withdrawn = false
    @State private var listing = CommandLine.arguments.contains("--list")
    @State private var big = CommandLine.arguments.contains("--big")
    @State private var reduceMotion = false
    @State private var notice = ""
    private enum Discovery: String, Identifiable, CaseIterable {
      case wifi = "Wi-Fi"
      case ethernet = "Ethernet"
      var id: String { rawValue }
      var members: [String] { self == .wifi ? [studio, "homelab"] : ["scratch", "laptop"] }
      var symbol: String { self == .wifi ? "wifi" : "cable.connector" }
      var tint: Color { self == .wifi ? .indigo : .teal }
      var evidence: String {
        self == .wifi
          ? "This iPhone matched Studio and homelab through Bonjour on Wi-Fi 6s ago."
          : "This iPhone matched scratch and laptop through Bonjour on a USB Ethernet adapter 3s ago."
      }
    }
    private var groups: [Discovery] { stale || denied || !discovered ? [] : Discovery.allCases }
    @State private var discovered = true
    @State private var discovery: Discovery?
    @State private var coverage = false
    @State private var settings = false
    @State private var checks: Set<String> = []
    @State private var showing = true
    @State private var detent: PresentationDetent
    @State private var sheetHeight: CGFloat = 370
    @GestureState private var translation = CGSize.zero
    @GestureState private var magnification: CGFloat = 1
    @AccessibilityFocusState private var headingFocused: Bool

    private static let peek = PresentationDetent.height(165)
    init(entry: String) {
      var name = entry
      if !servers.contains(name) && (name != field || CommandLine.arguments.contains("--wake")) { name = phone }
      _selection = State(initialValue: Selection(machine: name))
      _detent = State(
        initialValue: CommandLine.arguments.contains("--expanded") ? .large : name == phone ? Self.peek : .medium)
    }

    private var machine: String { selection.machine }
    private var connection: String { selection.connection }
    private var active: String { step == .replace ? "C" : "A" }
    private var connections: [String] { step == .replace ? ["A", "C", "B"] : ["A", "B"] }
    private var reports: [String] {
      if stale || withdrawn { return [] }
      return [field] + (crowded ? (1...20).map { "Desk \($0)" } : [])
    }
    private var machines: [String] { [phone] + servers + reports }
    private var reporting: String { "\(stale ? 0 : withdrawn ? 1 : 2) of 4 servers reporting" }
    private var motion: Animation? { systemReduceMotion || reduceMotion ? nil : .easeInOut(duration: 0.28) }
    private var textSize: DynamicTypeSize { big ? .accessibility1 : typeSize }

    private func select(_ name: String, _ id: String? = nil) {
      let same = name == machine
      if !same || (id != nil && id != connection) { history.append(selection) }
      if !same {
        selection = Selection(machine: name, connection: id ?? active, zoom: selection.zoom)
      } else if let id {
        selection.connection = id
      } else {
        selection.pan = .zero
      }
      notice = ""
      if detent == Self.peek || !same { detent = .medium }
      if !same { headingFocused = true }
    }

    private func purge() {
      let remaining = Set(machines)
      history.removeAll { !remaining.contains($0.machine) }
      if !remaining.contains(machine) {
        selection = Selection(machine: phone)
        detent = .medium
        notice = "Report removed. Returned to this iPhone."
        headingFocused = true
      }
    }

    private func replay(_ next: Step) {
      withAnimation(motion) {
        step = next
        stale = false
        notice = ""
        if next != .replace {
          if connection == "C" { selection.connection = "A" }
          for i in history.indices where history[i].connection == "C" { history[i].connection = "A" }
        }
      }
      if machine == studio {
        AccessibilityNotification.Announcement(event(connection)).post()
      }
    }

    private func wake() {
      stale = true
      checks.removeAll()
      notice = ""
      purge()
    }

    private func route(_ id: String) -> String {
      if id == "A" && step == .replace { return "Ended" }
      if stale { return "Stale" }
      if id == "B" { return "Direct" }
      return step == .start ? "Direct · Wi-Fi" : "Relay"
    }

    private func backup(_ id: String) -> String {
      if id == "A" && step == .replace { return "Replaced by C" }
      if stale { return "Path unconfirmed" }
      return id == "A" && step == .start ? "Relay backup ready · 46 ms" : "No validated backup"
    }

    private func latency(_ id: String) -> String {
      if stale || id == "A" && step == .replace { return "—" }
      return id == "B" ? "12 ms" : step == .start ? "8 ms" : "48 ms"
    }

    private func event(_ id: String) -> String {
      if stale { return "Before sleep · Previous observations are stale." }
      if id == "B" { return "09:38 · B opened direct and stayed direct." }
      if id == "C" { return "09:42 · C opened on the relay after A ended." }
      switch step {
      case .start: return "09:40 · A validated its relay backup. Wi-Fi still carries A."
      case .handoff: return "09:41 · A moved from Wi-Fi to its relay backup. Same connection."
      case .replace: return "09:42 · A ended. C replaced it on the relay."
      }
    }

    private func summary(_ name: String) -> String {
      switch name {
      case phone: return stale ? "4 outgoing pairings" : "3 connected, 1 idle"
      case studio:
        if stale { return "\(active) and B · paths unconfirmed" }
        let ready = step == .start ? " + relay backup" : ""
        return "\(active) · \(route(active))\(ready)   B · Direct"
      case "scratch": return "Paired · idle"
      case "laptop", "homelab": return stale ? "Refreshing" : "Direct · no backup"
      case field: return "Studio → Field · Direct · 23 ms"
      default: return "Studio → \(name) · idle"
      }
    }

    var body: some View {
      GeometryReader { bounds in
        VStack(spacing: 0) {
          header
          if listing {
            machineList
          } else {
            graph
          }
        }
        .padding(.bottom, max(0, min(bounds.size.height - 115, sheetHeight - bounds.safeAreaInsets.bottom)))
      }
      .onChange(of: crowded) { purge() }
      .background(Color(uiColor: .systemGroupedBackground))
      .dynamicTypeSize(textSize)
      .sheet(isPresented: $showing) {
        inspector
          .dynamicTypeSize(textSize)
          .onGeometryChange(for: CGFloat.self) { proxy in
            proxy.size.height + proxy.safeAreaInsets.bottom
          } action: { height in
            if detent != .large { sheetHeight = height }
          }
          .presentationDetents([Self.peek, .medium, .large], selection: $detent)
          .presentationDragIndicator(.visible)
          .presentationBackgroundInteraction(.enabled(upThrough: .medium))
          .interactiveDismissDisabled()
          .sheet(item: $discovery) { group in
            NavigationStack {
              List {
                Section("Discovered locally") {
                  Text(group.evidence)
                  Text(
                    "Discovery gives an address to try. It cannot establish a shared physical network or tell which path carries work."
                  )
                }
                Section("Paired servers") {
                  ForEach(group.members, id: \.self) { name in
                    Button(name) {
                      discovery = nil
                      select(name)
                    }
                  }
                }
              }
              .navigationTitle(group.rawValue)
              .navigationBarTitleDisplayMode(.inline)
              .toolbar { Button("Done") { discovery = nil } }
            }
            .presentationDetents([.medium, .large])
          }
          .sheet(isPresented: $coverage) { coverageView }
          .alert("Local network access denied", isPresented: $settings) {
            Button("Done", role: .cancel) {}
          } message: {
            Text("Settings → Apps → Shaman → Local Network. This fixture leaves your settings unchanged.")
          }
      }
    }

    private var header: some View {
      VStack(spacing: 0) {
        HStack {
          Button("Close", systemImage: "xmark") { dismiss() }
            .labelStyle(.iconOnly)
            .frame(width: 44, height: 44)
          Spacer()
          Text("Network map").font(.headline).accessibilityAddTraits(.isHeader)
          Spacer()
          Button(listing ? "Map" : "List", systemImage: listing ? "map" : "list.bullet") { listing.toggle() }
            .labelStyle(.iconOnly)
            .frame(width: 44, height: 44)
            .accessibilityIdentifier("map.list")
        }
        HStack {
          Button("Back", systemImage: "chevron.backward") {
            if let last = history.popLast() {
              selection = last
              notice = ""
            }
          }
          .disabled(history.isEmpty)
          .accessibilityIdentifier("map.back")
          Spacer()
          Button {
            coverage = true
          } label: {
            HStack(spacing: 5) {
              Circle().fill(.orange).frame(width: 7, height: 7)
              Text(reporting)
              Image(systemName: "chevron.right").font(.caption2)
            }
          }
          .accessibilityIdentifier("map.coverage")
          Spacer()
          Button("Centre on this iPhone", systemImage: "location.viewfinder") {
            select(phone)
            selection.zoom = 1
            detent = Self.peek
          }
          .accessibilityIdentifier("map.centre")
        }
        .font(.subheadline)
        .labelStyle(.iconOnly)
        .frame(minHeight: 44)
        .padding(.horizontal, 12)
      }
      .padding(.horizontal, 8)
      .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
    }

    private var machineList: some View {
      ScrollViewReader { proxy in
        List {
          row(phone)
          if groups.isEmpty {
            Section("Paired with this iPhone") {
              ForEach(servers, id: \.self) { row($0) }
            }
          } else {
            ForEach(groups) { group in
              Section {
                ForEach(group.members, id: \.self) { row($0) }
              } header: {
                groupLabel(group)
              }
            }
          }
          if !reports.isEmpty {
            Section("Reported by Studio") {
              ForEach(reports, id: \.self) { row($0) }
            }
          }
        }
        .listStyle(.plain)
        .onAppear { proxy.scrollTo(machine, anchor: .center) }
        .onChange(of: machine) { proxy.scrollTo(machine, anchor: .center) }
      }
    }

    private func row(_ name: String) -> some View {
      Button {
        select(name)
      } label: {
        HStack {
          VStack(alignment: .leading, spacing: 3) {
            Text(name).font(.headline)
            Text(summary(name)).font(.subheadline).foregroundStyle(.secondary)
          }
          Spacer()
          if machine == name { Image(systemName: "checkmark").foregroundStyle(Color.accentColor) }
        }
        .contentShape(Rectangle())
      }
      .buttonStyle(.plain)
      .id(name)
      .accessibilityAddTraits(machine == name ? .isSelected : [])
    }

    private func point(_ name: String) -> CGPoint {
      switch name {
      case phone: return .zero
      case studio: return CGPoint(x: -72, y: 151)
      case "homelab": return CGPoint(x: 85, y: 151)
      case "scratch": return CGPoint(x: -77, y: -145)
      case "laptop": return CGPoint(x: 77, y: -145)
      case field: return CGPoint(x: -117, y: 318)
      default:
        let i = max(0, (Int(name.split(separator: " ").last ?? "") ?? 1) - 1)
        return CGPoint(x: (i % 4) * 130 - 195, y: 450 + (i / 4) * 106)
      }
    }

    private var scale: CGFloat { min(2, max(0.46, selection.zoom * magnification)) }

    private func groupLabel(_ group: Discovery) -> some View {
      Button {
        discovery = group
      } label: {
        HStack(spacing: 5) {
          Image(systemName: group.symbol)
          Text("Found on \(group.rawValue)")
          Image(systemName: "info.circle")
        }.font(.footnote.bold()).frame(minHeight: 36).contentShape(Rectangle())
      }
      .buttonStyle(.plain)
      .foregroundStyle(.primary)
      .accessibilityLabel("Discovered locally on \(group.rawValue). Show evidence")
      .accessibilityIdentifier("map.group." + group.rawValue)
    }

    private var graph: some View {
      GeometryReader { proxy in
        let focus =
          switch machine {
          case studio, "homelab": CGPoint(x: 0, y: 93)
          case "scratch", "laptop": CGPoint(x: 0, y: -90)
          default: point(machine)
          }
        let origin = CGPoint(
          x: proxy.size.width / 2 + selection.pan.width + translation.width - focus.x * scale,
          y: proxy.size.height / 2 + selection.pan.height + translation.height - focus.y * scale)
        ZStack(alignment: .topLeading) {
          Canvas { context, size in
            for x in stride(from: 8.0, to: size.width, by: 18) {
              for y in stride(from: 8.0, to: size.height, by: 18) {
                context.fill(
                  Path(ellipseIn: CGRect(x: x, y: y, width: 1.7, height: 1.7)), with: .color(.secondary.opacity(0.24)))
              }
            }
          }
          .accessibilityHidden(true)
          ZStack(alignment: .topLeading) {
            ForEach(groups) { group in
              RoundedRectangle(cornerRadius: 24)
                .fill(group.tint.opacity(0.07))
                .stroke(group.tint.opacity(0.38), lineWidth: 1)
                .frame(width: 328, height: 102)
                .position(x: 500, y: group == .wifi ? 665 : 340)
                .allowsHitTesting(false)
            }
            wires
            ForEach(groups) { group in
              groupLabel(group)
                .fixedSize()
                .position(x: group == .wifi ? 475 : 500, y: group == .wifi ? 698 : 308)
            }
            ForEach([active, "B"], id: \.self) { id in
              Button {
                select(studio, id)
              } label: {
                VStack(spacing: 2) {
                  Text("\(id) · \(route(id))").font(.subheadline.bold())
                  Text(
                    id == "A" && step == .start && !stale ? "Relay backup ready" : stale ? "Unconfirmed" : latency(id)
                  )
                  .font(.caption)
                }
                .foregroundStyle(.primary)
                .padding(.horizontal, 10).frame(minHeight: 50)
                .background(.background, in: .rect(cornerRadius: 14))
                .overlay {
                  RoundedRectangle(cornerRadius: 14).stroke(
                    machine == studio && connection == id ? Color.accentColor : .secondary.opacity(0.55), lineWidth: 2)
                }
              }
              .buttonStyle(.plain)
              .fixedSize()
              .accessibilityIdentifier("map.wire." + id)
              .accessibilityAddTraits(machine == studio && connection == id ? .isSelected : [])
              .position(x: id == "B" ? 522 : 392, y: 573)
            }
            ForEach(machines, id: \.self) { name in
              node(name).position(x: point(name).x + 500, y: point(name).y + 500)
            }
          }
          .frame(width: 1000, height: 1500)
          .dynamicTypeSize(.large)
          .scaleEffect(scale)
          .position(x: origin.x, y: origin.y + 250 * scale)
        }
        .contentShape(Rectangle())
        .clipped()
        .simultaneousGesture(
          DragGesture().updating($translation) { value, state, _ in
            state = value.translation
          }.onEnded { value in
            selection.pan.width += value.translation.width
            selection.pan.height += value.translation.height
          }
        )
        .simultaneousGesture(
          MagnifyGesture().updating($magnification) { value, state, _ in
            state = value.magnification
          }.onEnded { value in
            selection.zoom = min(2, max(0.46, selection.zoom * value.magnification))
          }
        )
        .overlay(alignment: machine == studio || machine == "homelab" ? .topTrailing : .bottomTrailing) {
          HStack(spacing: 25) {
            Button("Zoom out", systemImage: "minus") { selection.zoom = max(0.46, selection.zoom / 1.2) }
            Button("Zoom in", systemImage: "plus") { selection.zoom = min(2, selection.zoom * 1.2) }
          }
          .labelStyle(.iconOnly).buttonStyle(.borderless).buttonSizing(.flexible).padding(.horizontal, 10)
          .frame(width: 95, height: 41).background(.regularMaterial, in: Capsule()).padding(8)
        }
      }
    }

    private func node(_ name: String) -> some View {
      let selected = name == machine
      return Button {
        select(name)
      } label: {
        VStack(spacing: 3) {
          Label(name, systemImage: name == phone ? "iphone" : name == "laptop" ? "laptopcomputer" : "desktopcomputer")
            .font(.subheadline.bold())
          Text(nodeDetail(name)).font(.caption).opacity(0.85)
        }
        .fixedSize()
        .padding(.horizontal, 13).padding(.vertical, 9)
        .foregroundStyle(selected ? Color.white : Color.primary)
        .background(
          selected ? Color.indigo : Color(uiColor: .secondarySystemGroupedBackground), in: .rect(cornerRadius: 16)
        )
        .shadow(color: .black.opacity(0.1), radius: 4, y: 2)
      }
      .buttonStyle(.plain)
      .accessibilityIdentifier("map.node." + name)
      .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func nodeDetail(_ name: String) -> String {
      switch name {
      case phone: "4 paired servers"
      case studio: stale ? "Refreshing" : "2 live connections"
      case "laptop", "homelab": stale ? "Refreshing" : "Direct"
      case "scratch": "Idle"
      case field: "Studio report"
      default: "Idle · Studio"
      }
    }

    private var wires: some View {
      Canvas { context, _ in
        context.translateBy(x: 500, y: 500)
        func wire(_ points: [CGPoint], idle: Bool = false, highlight: Bool = false) {
          var path = Path()
          path.addLines(points)
          let ink: GraphicsContext.Shading = .color(idle ? .secondary : highlight ? .blue : .teal)
          context.stroke(
            path, with: ink,
            style: StrokeStyle(lineWidth: highlight ? 3 : 2, lineJoin: .round, dash: idle ? [5, 5] : []))
          guard let end = points.last else { return }
          let start = points[points.count - 2]
          let angle = atan2(end.y - start.y, end.x - start.x)
          var arrow = Path()
          arrow.move(to: end)
          for sign in [-1.0, 1.0] {
            arrow.addLine(to: CGPoint(x: end.x - 10 * cos(angle + sign * 0.5), y: end.y - 10 * sin(angle + sign * 0.5)))
          }
          arrow.closeSubpath()
          context.fill(arrow, with: ink)
        }
        for id in [active, "B"] {
          let x: CGFloat = id == "B" ? 22 : -108
          wire(
            [.init(x: x / 2, y: 24), .init(x: x, y: 47), .init(x: x, y: 98), .init(x: id == "B" ? -25 : -108, y: 122)],
            idle: stale,
            highlight: machine == studio && connection == id)
        }
        wire([.init(x: 54, y: 24), .init(x: 102, y: 62), .init(x: 102, y: 122)], idle: stale)
        for name in ["scratch", "laptop"] {
          let p = point(name)
          wire([.zero, .init(x: p.x, y: p.y + 30)], idle: stale || name == "scratch")
        }
        for name in reports {
          let p = point(name)
          if name == field {
            wire([.init(x: p.x, y: 169), .init(x: p.x, y: p.y - 30)])
          } else {
            let x: CGFloat = p.x < 0 ? -290 : 290
            wire(
              [
                .init(x: -134, y: 151), .init(x: -148, y: 151), .init(x: -148, y: 242), .init(x: x, y: 242),
                .init(x: x, y: p.y - 50), .init(x: p.x, y: p.y - 50),
                .init(x: p.x, y: p.y - 30),
              ], idle: true)
          }
        }
      }
      .frame(width: 1000, height: 1500)

      .allowsHitTesting(false)
      .accessibilityHidden(true)
    }

    private var inspector: some View {
      VStack(spacing: 0) {
        HStack(spacing: 6) {
          Text(machine == studio ? "\(machine) · \(connection)" : machine)
            .font(.title3.bold())
            .accessibilityAddTraits(.isHeader)
            .accessibilityFocused($headingFocused)
            .accessibilityIdentifier("map.title")
          Spacer()
          Button("Lower sheet", systemImage: "chevron.down") {
            detent = detent == .large ? .medium : Self.peek
          }
          .disabled(detent == Self.peek)
          .accessibilityIdentifier("map.lower")
          Button("Raise sheet", systemImage: "chevron.up") {
            detent = detent == Self.peek ? .medium : .large
          }
          .disabled(detent == .large)
          .accessibilityIdentifier("map.raise")
          fixtureMenu
        }
        .labelStyle(.iconOnly)
        .buttonStyle(.bordered)
        .buttonBorderShape(.circle)
        .padding(.top, 18).padding(.horizontal, 18).padding(.bottom, 6)
        ScrollView {
          VStack(alignment: .leading, spacing: 10) {
            if !notice.isEmpty { message(notice, symbol: "info.circle") }
            if stale { message("Refreshing network · Old readings are stale. No backup confirmed.", symbol: "clock") }
            if denied {
              Button("Local network access denied · Settings", systemImage: "exclamationmark.triangle") {
                settings = true
              }
              .font(.subheadline)
            }
            if machine == studio {
              Text("This iPhone → Studio" + (stale ? "" : " · measured here 2s ago"))
                .font(.subheadline).foregroundStyle(.secondary)
              if detent == Self.peek {
                Text(summary(studio)).font(.headline)
                if step == .replace { Text(event("A")).font(.footnote) }
              } else {
                switch layout {
                case .cards: cards
                case .timeline: timeline
                case .compare: comparison
                }
              }
            } else {
              Text(summary(machine)).font(.headline)
              if machine == field {
                Text("Reported by Studio 4s ago · Backup unknown").font(.subheadline)
                message(
                  "Studio saw a Tailscale relay (DERP). Shaman connects directly. The exact route is unknown.",
                  symbol: "questionmark.circle")
              } else if reports.contains(machine) {
                Text("Reported by Studio 4s ago").font(.subheadline)
              } else if servers.contains(machine) {
                Text("This iPhone → \(machine)").font(.subheadline)
              }
            }
            if detent == .large { evidence }
            if detent != Self.peek {
              Text(machine == phone ? "Paired servers" : "Related machines").font(.headline).padding(.top, 3)
              ForEach(related, id: \.self) { name in
                Button {
                  select(name)
                } label: {
                  HStack {
                    Text(name)
                    Spacer()
                    Image(systemName: "chevron.forward").font(.footnote)
                  }.frame(minHeight: 36).contentShape(Rectangle())
                }
                .accessibilityIdentifier("map.related." + name)
              }
              if detent == .medium { Button("Show evidence") { detent = .large } }
            }
          }
          .frame(maxWidth: .infinity, alignment: .leading)
          .padding(.horizontal, 20).padding(.bottom, 12)
        }
        .id(machine)
        if detent != Self.peek {
          fixtureBar
        }
      }
    }

    private var related: [String] {
      if machine == phone { return servers }
      if machine == studio { return [phone] + reports }
      return reports.contains(machine) ? [studio] : [phone]
    }

    private func message(_ text: String, symbol: String) -> some View {
      Label(text, systemImage: symbol)
        .font(.subheadline)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
        .background(.blue.opacity(0.09), in: .rect(cornerRadius: 12))
    }

    private func card(_ id: String) -> some View {
      let chosen = id == connection
      return Button {
        select(studio, id)
      } label: {
        VStack(alignment: .leading, spacing: 4) {
          HStack {
            Text(id).font(.headline).frame(width: 30, height: 28)
              .foregroundStyle(chosen ? Color.white : Color.primary)
              .background(chosen ? Color.indigo : Color.secondary.opacity(0.14), in: .rect(cornerRadius: 8))
            Text(route(id)).font(.headline)
            Spacer()
            Text(latency(id)).font(.subheadline.monospacedDigit()).foregroundStyle(.secondary)
          }
          Text(backup(id)).font(.subheadline).foregroundStyle(.secondary)
        }
        .padding(.horizontal, 12).padding(.vertical, 8)
        .background(chosen ? Color.indigo.opacity(0.08) : Color.secondary.opacity(0.08), in: .rect(cornerRadius: 15))
        .overlay { if chosen { RoundedRectangle(cornerRadius: 15).stroke(.indigo, lineWidth: 2) } }
      }
      .buttonStyle(.plain)
      .accessibilityAddTraits(chosen ? .isSelected : [])
      .accessibilityIdentifier("map.card." + id)
    }

    @ViewBuilder private var cards: some View {
      ForEach(connections, id: \.self) { id in card(id) }
      message(event(connection), symbol: "clock")
    }

    @ViewBuilder private var timeline: some View {
      Picker("Connection", selection: Binding(get: { connection }, set: { select(studio, $0) })) {
        ForEach(connections, id: \.self) { id in Text("\(id) · \(route(id))").tag(id) }
      }.pickerStyle(.segmented)
      Text("\(connection) · \(route(connection)) · \(latency(connection))").font(.headline)
      Text(backup(connection)).font(.subheadline).foregroundStyle(.secondary)
      VStack(alignment: .leading, spacing: 10) {
        Label(event(connection), systemImage: "circle.fill")
        if !stale && connection == "A" {
          if step == .replace { Label("09:41 · A moved from Wi-Fi to the relay.", systemImage: "arrow.triangle.swap") }
          if step != .start { Label("09:40 · Relay validated for A.", systemImage: "checkmark.circle") }
          Label("09:39 · A opened on Wi-Fi.", systemImage: "wifi")
        }
      }.font(.subheadline)
      ForEach(connections.filter { $0 != connection }, id: \.self) { id in card(id) }
    }

    private var comparison: some View {
      VStack(alignment: .leading, spacing: 12) {
        ScrollView(.horizontal) {
          HStack(alignment: .top, spacing: 6) {
            ForEach(connections, id: \.self) { id in
              Button {
                select(studio, id)
              } label: {
                VStack(alignment: .leading, spacing: 8) {
                  Text(id).font(.title3.bold())
                  Text("Active").foregroundStyle(.secondary)
                  Text(route(id)).bold().frame(minHeight: 38, alignment: .top)
                  Text("Backup").foregroundStyle(.secondary)
                  Text(backupSummary(id)).frame(minHeight: 44, alignment: .top)
                  Text("Latency").foregroundStyle(.secondary)
                  Text(latency(id)).monospacedDigit()
                }
                .font(.subheadline)
                .frame(width: textSize.isAccessibilitySize ? 200 : 94, alignment: .leading)
                .padding(9)
                .background(
                  connection == id ? Color.indigo.opacity(0.16) : Color.secondary.opacity(0.08),
                  in: .rect(cornerRadius: 14))
              }
              .buttonStyle(.plain)
              .accessibilityAddTraits(connection == id ? .isSelected : [])
            }
          }
        }
        message(event(connection), symbol: "clock")
      }
    }

    private func backupSummary(_ id: String) -> String {
      if id == "A" && step == .replace { return "—" }
      if stale { return "Unknown" }
      return step == .start && id == "A" ? "Relay ready\n46 ms" : "None"
    }

    @ViewBuilder private var evidence: some View {
      Divider()
      if machine == phone {
        Text("Local discovery").font(.headline)
        if groups.isEmpty {
          Text(
            denied
              ? "Local network access denied." : stale ? "Waiting for fresh discovery." : "No current Bonjour matches.")
        }
        ForEach(groups) { group in
          groupLabel(group)
          Text(group.evidence)
        }
      } else if reports.contains(machine) {
        Text("Reported by Studio · 4s ago").font(.headline)
        Text("This iPhone has no pairing with \(machine). The report gives no access.")
        if machine == field {
          Text("Shaman path").font(.headline)
          Text("Direct HTTP/3 to 100.80.1.9. Backup unknown.")
          Text("Tailscale peer status").font(.headline)
          Text("Studio saw DERP 7s ago for the matching peer. Its status cannot tell us whether this flow used DERP.")
        }
      } else {
        Text("Observed by this iPhone").font(.headline)
        if stale {
          Text("Previous path readings expired on wake. No current readiness or latency.")
        } else if machine == studio {
          if connection == "A" && step == .replace {
            Text("A moved to the relay at 09:41 and ended at 09:42. Select C for the current relay path.")
          } else {
            Text(
              connection == "B"
                ? "HTTP/2 · TCP · VPN · 100.64.0.7:7791"
                : step == .start ? "HTTP/3 · Wi-Fi · 192.168.1.20:7791" : "HTTP/3 via West · cellular")
            Text("Active path heartbeat 1s ago.")
            if connection != "B" {
              Text(step == .start ? "West · validated backup" : "West · active").font(.headline)
              Text("iPhone to West · UDP\nWest to Studio · unknown")
              if step == .start { Text("Backup heartbeat 3s ago. Another window is viewing a session.") }
            }
          }
        } else {
          Text(machine == "scratch" ? "Paired and idle." : "Direct · no backup. Latency unknown.")
        }
        if let group = groups.first(where: { $0.members.contains(machine) }) {
          groupLabel(group)
          Text(group.evidence + " The connection can still use a relay.")
        }
        LabeledContent("Access", value: "Full")
        LabeledContent(
          "Offered ways", value: machine == studio ? "192.168.1.20:7791 and West relay" : "\(machine).home:7791")
        Text("Attempts and checks").font(.headline)
        Text(stale ? "Waiting for fresh observations." : "No attempt in progress.")
        Text(checks.contains(machine) ? "Simulated check succeeded. Active paths unchanged." : "No recent check.")
        Button("Check connectivity") { checks.insert(machine) }
      }
      Divider()
    }

    private var coverageView: some View {
      NavigationStack {
        List {
          Section(reporting) {
            ForEach(servers, id: \.self) { name in
              VStack(alignment: .leading, spacing: 4) {
                Text(name).bold()
                Text(reportNote(name)).foregroundStyle(.secondary)
              }
            }
          }
          Text("Missing reports do not tell us whether a machine is offline.")
          if denied { Text("Local network access denied. Existing connections can still work.") }
        }
        .navigationTitle("Reporting coverage").navigationBarTitleDisplayMode(.inline)
        .toolbar { Button("Done") { coverage = false } }
      }
      .presentationDetents([.medium, .large])
    }

    private func reportNote(_ name: String) -> String {
      if stale { return "Awaiting a fresh report" }
      switch name {
      case studio: return withdrawn ? "Sharing permission withdrawn" : "Reporting · 4s ago"
      case "laptop": return "Reporting · 2s ago"
      case "scratch": return "No available connection"
      default: return "Update Shaman on homelab to share reports"
      }
    }

    private var fixtureBar: some View {
      HStack {
        Button("Previous layout", systemImage: "chevron.left") { cycle(-1) }
          .keyboardShortcut(.leftArrow, modifiers: [])
        Text(layout.rawValue).bold().accessibilityLabel(layout.title)
        Button("Next layout", systemImage: "chevron.right") { cycle(1) }
          .keyboardShortcut(.rightArrow, modifiers: [])
          .accessibilityIdentifier("map.next")
        Divider().frame(height: 20)
        ForEach(Step.allCases, id: \.self) { item in
          Button {
            replay(item)
          } label: {
            Text(item.rawValue).font(.subheadline.weight(.semibold))
              .padding(.horizontal, 6).padding(.vertical, 7)
              .background(!stale && item == step ? Color.indigo : .clear, in: Capsule())
          }
          .accessibilityIdentifier("map." + item.rawValue)
        }
      }
      .labelStyle(.iconOnly)
      .dynamicTypeSize(.large)
      .foregroundStyle(.white)
      .padding(.horizontal, 15)
      .frame(height: 46)
      .background(.black, in: Capsule())
      .padding(.vertical, 4)
    }

    private func cycle(_ delta: Int) {
      let layouts = Layout.allCases
      let index = layouts.firstIndex(of: layout) ?? 0
      layout = layouts[(index + delta + layouts.count) % layouts.count]
    }

    private var fixtureMenu: some View {
      Menu {
        Section("Prototype · \(layout.title)") {
          Picker("Layout", selection: $layout) {
            ForEach(Layout.allCases, id: \.self) { item in Text(item.title).tag(item) }
          }
          Toggle("Crowded", isOn: $crowded)
          Toggle("Large text", isOn: $big)
          Toggle("Reduce motion", isOn: $reduceMotion)
        }
        Section("Evidence") {
          Button("Find Field") { select(field) }.disabled(reports.isEmpty)
          Button("Withdraw Studio report") {
            withdrawn = true
            purge()
          }.disabled(reports.isEmpty)
          Toggle("Bonjour matches", isOn: $discovered).disabled(denied || stale)
          Toggle("Deny local network", isOn: $denied)
          Button("Wake") { wake() }
          Button("Fresh reports") {
            withdrawn = false
            stale = false
            notice = ""
          }
          Button("Reporting coverage") { coverage = true }
        }
        Section {
          Button("Centre on this iPhone") {
            select(phone)
            selection.zoom = 1
            detent = Self.peek
          }
          Button("Reset prototype") {
            crowded = false
            denied = false
            discovered = true
            big = false
            reduceMotion = false
            withdrawn = false
            listing = false
            checks.removeAll()
            history.removeAll()
            selection = Selection(machine: studio)
            detent = .medium
            replay(.start)
          }
          Button("Close map") { dismiss() }
        }
      } label: {
        Label("Prototype controls", systemImage: "ellipsis")
      }
      .accessibilityIdentifier("map.controls")
    }
  }
#endif
