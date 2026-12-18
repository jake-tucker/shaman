import Foundation
import ShamanCore
import SwiftUI
import UIKit
import WebKit

/// Pure isolation policy, URL normalization, CSP, content rules, and in-memory resource resolution for isolated
/// interactive HTML visuals on iOS (`#1233`, `#1211`).
public enum VisualIsolationPolicy {
  public static let scheme = "shaman-visual-doc"
  public static let host = "visual.invalid"
  public static let origin = "shaman-visual-doc://visual.invalid/"
  public static let documentURLString = "shaman-visual-doc://visual.invalid/index.html"
  public static let documentURL = URL(string: documentURLString)!
  public static let contentRuleListIdentifier = "ai.shaman.visual.isolation.v1"

  /// Strict sandbox Content-Security-Policy matching Shaman's desktop interactive visual host:
  /// - opaque sandbox origin (`sandbox allow-scripts`, never `allow-same-origin`)
  /// - scripts/styles/images/fonts restricted to the immutable in-memory bundle (`shaman-visual-doc://visual.invalid/`)
  /// - zero network fetches (`connect-src 'none'`), zero subframes, zero workers, zero forms, zero base hijack.
  public static let cspHeader =
    "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' shaman-visual-doc://visual.invalid/; style-src 'unsafe-inline' shaman-visual-doc://visual.invalid/; img-src shaman-visual-doc://visual.invalid/ data: blob:; font-src shaman-visual-doc://visual.invalid/ data: blob:; media-src data: blob:; connect-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'"

  /// Document-start hardening script injected into EVERY frame (`forMainFrameOnly: false`) to block WebRTC STUN/TURN
  /// socket exfiltration, media capture, Beacon, File System Access pickers, and `<input type="file">` sheet activation.
  public static let hardeningScript = """
    (() => {
      const neutralize = (obj, prop) => {
        if (!obj) return;
        try {
          Object.defineProperty(obj, prop, {
            value: undefined,
            writable: false,
            enumerable: false,
            configurable: false,
          });
        } catch (_) {}
      };

      const blockedGlobals = [
        'RTCPeerConnection',
        'webkitRTCPeerConnection',
        'mozRTCPeerConnection',
        'RTCDataChannel',
        'RTCSessionDescription',
        'RTCIceCandidate',
        'RTCRtpSender',
        'RTCRtpReceiver',
        'RTCRtpTransceiver',
        'RTCDtlsTransport',
        'RTCIceTransport',
        'RTCSctpTransport',
        'MediaStream',
        'webkitMediaStream',
        'showOpenFilePicker',
        'showSaveFilePicker',
        'showDirectoryPicker',
      ];
      for (const name of blockedGlobals) {
        neutralize(globalThis, name);
      }

      if (typeof navigator !== 'undefined' && navigator) {
        const blockedNavigator = [
          'mediaDevices',
          'getUserMedia',
          'webkitGetUserMedia',
          'mozGetUserMedia',
          'sendBeacon',
        ];
        for (const name of blockedNavigator) {
          neutralize(navigator, name);
        }
      }

      const isFileInput = (node) =>
        Boolean(node && node.tagName === 'INPUT' && typeof node.type === 'string' && node.type.toLowerCase() === 'file');

      const targetsFileInput = (node) => {
        let cur = node;
        while (cur) {
          if (isFileInput(cur)) return true;
          if (cur.tagName === 'LABEL') {
            if (isFileInput(cur.control)) return true;
            const htmlFor = cur.getAttribute && cur.getAttribute('for');
            if (htmlFor && document.getElementById && isFileInput(document.getElementById(htmlFor))) return true;
            if (cur.querySelector && cur.querySelector('input[type="file" i]')) return true;
          }
          cur = cur.parentElement;
        }
        return false;
      };

      if (typeof HTMLInputElement !== 'undefined' && HTMLInputElement.prototype) {
        const origClick = HTMLInputElement.prototype.click;
        try {
          Object.defineProperty(HTMLInputElement.prototype, 'click', {
            value: function click() {
              if (isFileInput(this)) return;
              return origClick.apply(this, arguments);
            },
            writable: false,
            configurable: false,
          });
        } catch (_) {}

        const origShowPicker = HTMLInputElement.prototype.showPicker;
        if (typeof origShowPicker === 'function') {
          try {
            Object.defineProperty(HTMLInputElement.prototype, 'showPicker', {
              value: function showPicker() {
                if (isFileInput(this)) {
                  throw new DOMException('File picker is disabled in isolated visuals', 'SecurityError');
                }
                return origShowPicker.apply(this, arguments);
              },
              writable: false,
              configurable: false,
            });
          } catch (_) {}
        }
      }

      if (typeof HTMLLabelElement !== 'undefined' && HTMLLabelElement.prototype) {
        const origLabelClick = HTMLLabelElement.prototype.click;
        try {
          Object.defineProperty(HTMLLabelElement.prototype, 'click', {
            value: function click() {
              if (targetsFileInput(this)) return;
              return origLabelClick.apply(this, arguments);
            },
            writable: false,
            configurable: false,
          });
        } catch (_) {}
      }

      const blockFileEvent = (event) => {
        const path = typeof event.composedPath === 'function' ? event.composedPath() : [event.target];
        for (const node of path) {
          if (targetsFileInput(node)) {
            event.preventDefault();
            event.stopImmediatePropagation();
            return;
          }
        }
      };

      for (const type of ['click', 'mousedown', 'mouseup', 'pointerdown', 'pointerup', 'touchstart', 'touchend', 'keydown', 'keypress']) {
        window.addEventListener(type, blockFileEvent, true);
      }
    })();
    """

  /// Allowlist-only `WKContentRuleList` blocking every outbound URL except the immutable in-memory document scheme,
  /// `data:`, and `blob:`. Compiled before loading any visual; compilation failure fails closed.
  public static let contentRuleListJSON = """
    [
      {"trigger":{"url-filter":".*"},"action":{"type":"block"}},
      {"trigger":{"url-filter":"^shaman-visual-doc://visual\\\\.invalid/"},"action":{"type":"ignore-previous-rules"}},
      {"trigger":{"url-filter":"^data:"},"action":{"type":"ignore-previous-rules"}},
      {"trigger":{"url-filter":"^blob:"},"action":{"type":"ignore-previous-rules"}}
    ]
    """

  /// Normalizes a relative asset path key and rejects traversal (`..`, `.`), empty segments, Windows separators,
  /// scheme colons, and control characters.
  public static func normalizeAssetPath(_ raw: String) -> String? {
    let trimmed = raw.hasPrefix("/") ? String(raw.dropFirst()) : raw
    guard !trimmed.isEmpty else { return nil }
    guard !trimmed.contains("\\"), !trimmed.contains(":") else { return nil }
    guard !trimmed.unicodeScalars.contains(where: { $0.value < 0x20 || $0.value == 0x7F }) else {
      return nil
    }
    let parts = trimmed.split(separator: "/", omittingEmptySubsequences: false)
    guard !parts.isEmpty else { return nil }
    for part in parts {
      if part.isEmpty || part == "." || part == ".." {
        return nil
      }
    }
    return parts.joined(separator: "/")
  }

  /// Returns `true` only for top-level main-frame loads of `shaman-visual-doc://visual.invalid/index.html` (ignoring
  /// `#fragment` intra-document anchors). Every external URL, `file://`, `about:`, subframe, or alternate path is
  /// denied.
  public static func allowNavigation(url: URL?, isMainFrame: Bool) -> Bool {
    guard isMainFrame, let url else { return false }
    let raw = url.absoluteString
    let withoutFragment =
      raw.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init)
      ?? raw
    return withoutFragment == documentURLString
  }
}

/// Resolved in-memory HTTP response for `shaman-visual-doc://visual.invalid/*`.
public enum VisualResourceResponse: Equatable, Sendable {
  case serve(statusCode: Int, mimeType: String, bytes: Data, headers: [String: String])
  case block
}

/// Resolves requests strictly against one immutable `VisualDocumentBundle` fetched over the authorized Pairing.
public struct VisualResourceResolver: Sendable {
  private let htmlBytes: Data
  private let assets: [String: (mimeType: String, bytes: Data)]

  public init(bundle: VisualDocumentBundle) {
    self.htmlBytes = Data(bundle.html)
    var map: [String: (mimeType: String, bytes: Data)] = [:]
    for asset in bundle.assets {
      if let normalized = VisualIsolationPolicy.normalizeAssetPath(asset.key) {
        map[normalized] = (mimeType: asset.mimeType, bytes: Data(asset.bytes))
      }
    }
    self.assets = map
  }

  public func resolve(_ url: URL?) -> VisualResourceResponse {
    guard let url else { return .block }
    return resolve(url.absoluteString)
  }

  public func resolve(_ rawURL: String) -> VisualResourceResponse {
    guard rawURL.hasPrefix(VisualIsolationPolicy.origin) else {
      return .block
    }
    let rest = String(rawURL.dropFirst(VisualIsolationPolicy.origin.count))
    let withoutFragment =
      rest.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init)
      ?? rest
    let pathOnly =
      withoutFragment.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init)
      ?? withoutFragment
    guard let decoded = pathOnly.removingPercentEncoding else {
      return .block
    }

    if decoded.isEmpty || decoded == "index.html" {
      return .serve(
        statusCode: 200,
        mimeType: "text/html; charset=utf-8",
        bytes: htmlBytes,
        headers: [
          "Content-Type": "text/html; charset=utf-8",
          "Content-Security-Policy": VisualIsolationPolicy.cspHeader,
          "X-Content-Type-Options": "nosniff",
          "Referrer-Policy": "no-referrer",
          "Cache-Control": "no-store",
        ])
    }

    guard let normalized = VisualIsolationPolicy.normalizeAssetPath(decoded),
      let asset = assets[normalized]
    else {
      return .block
    }

    return .serve(
      statusCode: 200,
      mimeType: asset.mimeType,
      bytes: asset.bytes,
      headers: [
        "Content-Type": asset.mimeType,
        "X-Content-Type-Options": "nosniff",
        "Referrer-Policy": "no-referrer",
        "Cache-Control": "no-store",
        // Opaque sandbox origin needs CORS header for ES modules / fonts served from our own custom scheme.
        "Access-Control-Allow-Origin": "*",
      ])
  }
}

/// Appearance token exposed to interactive visuals as `--shaman-appearance`, `data-shaman-theme`, and `shaman.appearance`.
public enum VisualAppearance: String, Equatable, Sendable {
  case light
  case dark

  public init(traitCollection: UITraitCollection) {
    self = traitCollection.userInterfaceStyle == .dark ? .dark : .light
  }
}

/// Documented `--shaman-*` CSS custom properties and live theme-sync scripts matching Shaman's desktop contract
/// (`crates/shaman-desktop/src/visuals/theme_css.rs`), adapted dynamically to iOS light/dark `UITraitCollection`.
///
/// Intentionally does NOT inject `:root { color-scheme: ... }` or override `body {}` styles.
public struct VisualThemeCSS: Equatable, Sendable {
  public static let documentedVariables: [String] = [
    // Appearance
    "--shaman-appearance",
    // Backgrounds
    "--shaman-bg",
    "--shaman-bg-subtle",
    "--shaman-bg-elevated",
    "--shaman-bg-muted",
    "--shaman-bg-accent",
    "--shaman-bg-inverse",
    // Foregrounds
    "--shaman-fg",
    "--shaman-fg-muted",
    "--shaman-fg-subtle",
    "--shaman-fg-accent",
    "--shaman-fg-inverse",
    // Borders
    "--shaman-border",
    "--shaman-border-subtle",
    "--shaman-border-strong",
    "--shaman-border-focus",
    // Semantic colours
    "--shaman-accent",
    "--shaman-info",
    "--shaman-info-bg",
    "--shaman-info-border",
    "--shaman-info-icon",
    "--shaman-success",
    "--shaman-success-bg",
    "--shaman-success-border",
    "--shaman-success-icon",
    "--shaman-warning",
    "--shaman-warning-bg",
    "--shaman-warning-border",
    "--shaman-warning-icon",
    "--shaman-danger",
    "--shaman-danger-bg",
    "--shaman-danger-border",
    "--shaman-danger-icon",
    // Charts
    "--shaman-chart-1",
    "--shaman-chart-2",
    "--shaman-chart-3",
    "--shaman-chart-4",
    "--shaman-chart-5",
    "--shaman-chart-6",
    "--shaman-chart-errands",
    "--shaman-chart-muted",
    "--shaman-chart-grid",
    // Typography
    "--shaman-font-sans",
    "--shaman-font-mono",
    "--shaman-text-xs",
    "--shaman-text-sm",
    "--shaman-text-base",
    "--shaman-text-md",
    "--shaman-text-lg",
    "--shaman-text-xl",
    "--shaman-leading-tight",
    "--shaman-leading-normal",
    // Spacing
    "--shaman-space-1",
    "--shaman-space-2",
    "--shaman-space-3",
    "--shaman-space-4",
    "--shaman-space-5",
    "--shaman-space-6",
    "--shaman-space-8",
    // Radii
    "--shaman-radius-xs",
    "--shaman-radius-sm",
    "--shaman-radius-md",
    "--shaman-radius-lg",
    "--shaman-radius-xl",
    "--shaman-radius-full",
  ]

  private static let sansStack =
    #"system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif"#
  private static let monoStack =
    #"ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", "Courier New", monospace"#

  public let appearance: VisualAppearance
  public let variables: [(name: String, value: String)]

  public static func == (lhs: Self, rhs: Self) -> Bool {
    guard lhs.appearance == rhs.appearance, lhs.variables.count == rhs.variables.count else {
      return false
    }
    return zip(lhs.variables, rhs.variables).allSatisfy { $0.name == $1.name && $0.value == $1.value }
  }

  public init(traitCollection: UITraitCollection) {
    let appearance = VisualAppearance(traitCollection: traitCollection)
    self.appearance = appearance
    let resolved = UITraitCollection(userInterfaceStyle: appearance == .dark ? .dark : .light)
    let inverse = UITraitCollection(userInterfaceStyle: appearance == .dark ? .light : .dark)

    func css(_ color: UIColor, traits: UITraitCollection = resolved) -> String {
      Self.formatCSSColor(color.resolvedColor(with: traits))
    }

    func tinted(_ color: UIColor, alpha: CGFloat) -> String {
      Self.formatCSSColor(color.resolvedColor(with: resolved).withAlphaComponent(alpha))
    }

    let bg = css(.systemBackground)
    let bgSubtle = css(.secondarySystemBackground)
    let bgElevated = css(.tertiarySystemBackground)
    let bgMuted = css(.quaternarySystemFill)
    let accent = UIColor.systemBlue
    let info = UIColor.systemBlue
    let success = UIColor.systemGreen
    let warning = UIColor.systemOrange
    let danger = UIColor.systemRed

    let pairs: [(String, String)] = [
      ("--shaman-appearance", appearance.rawValue),
      // Backgrounds
      ("--shaman-bg", bg),
      ("--shaman-bg-subtle", bgSubtle),
      ("--shaman-bg-elevated", bgElevated),
      ("--shaman-bg-muted", bgMuted),
      ("--shaman-bg-accent", tinted(accent, alpha: appearance == .dark ? 0.22 : 0.14)),
      ("--shaman-bg-inverse", css(.systemBackground, traits: inverse)),
      // Foregrounds
      ("--shaman-fg", css(.label)),
      ("--shaman-fg-muted", css(.secondaryLabel)),
      ("--shaman-fg-subtle", css(.tertiaryLabel)),
      ("--shaman-fg-accent", css(accent)),
      ("--shaman-fg-inverse", css(.label, traits: inverse)),
      // Borders
      ("--shaman-border", css(.separator)),
      ("--shaman-border-subtle", tinted(.separator, alpha: 0.5)),
      ("--shaman-border-strong", css(.opaqueSeparator)),
      ("--shaman-border-focus", css(accent)),
      // Semantic colours
      ("--shaman-accent", css(accent)),
      ("--shaman-info", css(info)),
      ("--shaman-info-bg", tinted(info, alpha: appearance == .dark ? 0.2 : 0.12)),
      ("--shaman-info-border", tinted(info, alpha: 0.35)),
      ("--shaman-info-icon", css(info)),
      ("--shaman-success", css(success)),
      ("--shaman-success-bg", tinted(success, alpha: appearance == .dark ? 0.2 : 0.12)),
      ("--shaman-success-border", tinted(success, alpha: 0.35)),
      ("--shaman-success-icon", css(success)),
      ("--shaman-warning", css(warning)),
      ("--shaman-warning-bg", tinted(warning, alpha: appearance == .dark ? 0.2 : 0.12)),
      ("--shaman-warning-border", tinted(warning, alpha: 0.35)),
      ("--shaman-warning-icon", css(warning)),
      ("--shaman-danger", css(danger)),
      ("--shaman-danger-bg", tinted(danger, alpha: appearance == .dark ? 0.2 : 0.12)),
      ("--shaman-danger-border", tinted(danger, alpha: 0.35)),
      ("--shaman-danger-icon", css(danger)),
      // Charts
      ("--shaman-chart-1", css(.systemBlue)),
      ("--shaman-chart-2", css(.systemGreen)),
      ("--shaman-chart-3", css(.systemOrange)),
      ("--shaman-chart-4", css(.systemPurple)),
      ("--shaman-chart-5", css(.systemTeal)),
      ("--shaman-chart-6", css(.systemPink)),
      ("--shaman-chart-errands", css(.systemIndigo)),
      ("--shaman-chart-muted", css(.systemGray)),
      ("--shaman-chart-grid", tinted(.separator, alpha: 0.5)),
      // Typography
      ("--shaman-font-sans", Self.sansStack),
      ("--shaman-font-mono", Self.monoStack),
      ("--shaman-text-xs", "11px"),
      ("--shaman-text-sm", "12px"),
      ("--shaman-text-base", "14px"),
      ("--shaman-text-md", "16px"),
      ("--shaman-text-lg", "18px"),
      ("--shaman-text-xl", "22px"),
      ("--shaman-leading-tight", "1.25"),
      ("--shaman-leading-normal", "1.5"),
      // Spacing
      ("--shaman-space-1", "4px"),
      ("--shaman-space-2", "8px"),
      ("--shaman-space-3", "12px"),
      ("--shaman-space-4", "16px"),
      ("--shaman-space-5", "20px"),
      ("--shaman-space-6", "24px"),
      ("--shaman-space-8", "32px"),
      // Radii
      ("--shaman-radius-xs", "4px"),
      ("--shaman-radius-sm", "6px"),
      ("--shaman-radius-md", "8px"),
      ("--shaman-radius-lg", "12px"),
      ("--shaman-radius-xl", "16px"),
      ("--shaman-radius-full", "9999px"),
    ]
    assert(pairs.count == Self.documentedVariables.count, "every documented CSS variable must be populated")
    self.variables = pairs.map { (name: $0.0, value: $0.1) }
  }

  public func value(for name: String) -> String? {
    variables.first(where: { $0.name == name })?.value
  }

  /// Renders a `:root` stylesheet declaring every documented `--shaman-*` variable without forcing `color-scheme`
  /// or overriding `body`.
  public func stylesheet() -> String {
    var out = ":root {\n"
    for entry in variables {
      out += "  \(entry.name): \(entry.value);\n"
    }
    out += "}\n"
    return out
  }

  /// Document-start JavaScript bootstrap installing `<style id="shaman-theme-vars">`, `data-shaman-theme`,
  /// `__shamanApplyTheme`, and frozen unprivileged `window.shaman`.
  public func bootstrapScript() -> String {
    let cssLiteral = Self.escapeJSString(stylesheet())
    let appearance = appearance.rawValue
    return """
      (() => {
        const STYLE_ID = 'shaman-theme-vars';
        let currentAppearance = '\(appearance)';
        const applyTheme = (cssText, appearance) => {
          currentAppearance = appearance;
          const root = document.documentElement;
          if (root) {
            root.dataset.shamanTheme = appearance;
          }
          let style = document.getElementById(STYLE_ID);
          if (!style) {
            style = document.createElement('style');
            style.id = STYLE_ID;
            const target = document.head || root;
            if (target) {
              target.insertBefore(style, target.firstChild);
            }
          }
          if (style) {
            style.textContent = cssText;
          }
        };

        applyTheme(\(cssLiteral), '\(appearance)');
        if (document.readyState === 'loading') {
          document.addEventListener('DOMContentLoaded', () => {
            if (!document.getElementById(STYLE_ID)) {
              applyTheme(\(cssLiteral), currentAppearance);
            }
          }, { once: true });
        }

        Object.defineProperty(globalThis, '__shamanApplyTheme', {
          value: (cssText, appearance) => {
            applyTheme(cssText, appearance);
            try {
              window.dispatchEvent(new CustomEvent('shaman-theme-change', {
                detail: { appearance },
              }));
            } catch (_) {}
          },
          writable: false,
          enumerable: false,
          configurable: false,
        });

        const shamanApi = Object.freeze({
          isPreview: false,
          get appearance() { return currentAppearance; },
          ready() {},
        });
        try {
          Object.defineProperty(globalThis, 'shaman', {
            value: shamanApi,
            writable: false,
            enumerable: true,
            configurable: false,
          });
        } catch (_) {
          globalThis.shaman = shamanApi;
        }
      })();
      """
  }

  /// JavaScript snippet evaluated on live light/dark changes without reloading the document or resetting JS state.
  public func liveUpdateScript() -> String {
    let cssLiteral = Self.escapeJSString(stylesheet())
    let appearance = appearance.rawValue
    return """
      (() => {
        if (typeof globalThis.__shamanApplyTheme === 'function') {
          globalThis.__shamanApplyTheme(\(cssLiteral), '\(appearance)');
          return;
        }
        const STYLE_ID = 'shaman-theme-vars';
        const root = document.documentElement;
        if (root) {
          root.dataset.shamanTheme = '\(appearance)';
        }
        let style = document.getElementById(STYLE_ID);
        if (!style) {
          style = document.createElement('style');
          style.id = STYLE_ID;
          const target = document.head || root;
          if (target) target.insertBefore(style, target.firstChild);
        }
        if (style) style.textContent = \(cssLiteral);
      })();
      """
  }

  private static func formatCSSColor(_ color: UIColor) -> String {
    var r: CGFloat = 0
    var g: CGFloat = 0
    var b: CGFloat = 0
    var a: CGFloat = 1
    if !color.getRed(&r, green: &g, blue: &b, alpha: &a) {
      var white: CGFloat = 0
      if color.getWhite(&white, alpha: &a) {
        r = white
        g = white
        b = white
      }
    }
    let ri = Int((min(max(r, 0), 1) * 255).rounded())
    let gi = Int((min(max(g, 0), 1) * 255).rounded())
    let bi = Int((min(max(b, 0), 1) * 255).rounded())
    if a >= 0.999 {
      return String(format: "#%02x%02x%02x", ri, gi, bi)
    }
    let clampedAlpha = min(max(a, 0), 1)
    return String(format: "rgba(%d, %d, %d, %.3f)", ri, gi, bi, clampedAlpha)
  }

  private static func escapeJSString(_ text: String) -> String {
    var out = "\""
    for scalar in text.unicodeScalars {
      switch scalar {
      case "\\": out += "\\\\"
      case "\"": out += "\\\""
      case "\n": out += "\\n"
      case "\r": out += "\\r"
      case "\t": out += "\\t"
      case "<": out += "\\u003c"
      case ">": out += "\\u003e"
      case "\u{2028}": out += "\\u2028"
      case "\u{2029}": out += "\\u2029"
      default:
        out.unicodeScalars.append(scalar)
      }
    }
    out += "\""
    return out
  }
}

/// Custom `WKURLSchemeHandler` serving strictly from one immutable `VisualResourceResolver` in memory.
private final class VisualSchemeHandler: NSObject, WKURLSchemeHandler {
  private let resolver: VisualResourceResolver

  init(resolver: VisualResourceResolver) {
    self.resolver = resolver
  }

  func webView(_ webView: WKWebView, start urlSchemeTask: any WKURLSchemeTask) {
    let url = urlSchemeTask.request.url
    switch resolver.resolve(url) {
    case .serve(let statusCode, _, let bytes, let headers):
      guard let url,
        let response = HTTPURLResponse(
          url: url,
          statusCode: statusCode,
          httpVersion: "HTTP/1.1",
          headerFields: headers)
      else {
        urlSchemeTask.didFailWithError(NSError(domain: NSURLErrorDomain, code: NSURLErrorResourceUnavailable))
        return
      }
      urlSchemeTask.didReceive(response)
      urlSchemeTask.didReceive(bytes)
      urlSchemeTask.didFinish()
    case .block:
      urlSchemeTask.didFailWithError(NSError(domain: NSURLErrorDomain, code: NSURLErrorNoPermissionsToReadFile))
    }
  }

  func webView(_ webView: WKWebView, stop urlSchemeTask: any WKURLSchemeTask) {}
}

/// Errors thrown when capturing a live PNG snapshot of an `IsolatedVisualHost`.
public enum VisualSnapshotError: Error, Equatable, Sendable {
  case notReady
  case notVisible
  case captureFailed
  case invalidPNG
}

/// Validates PNG payloads produced by live viewport capture.
public enum VisualSnapshotValidation {
  private static let pngSignature: [UInt8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]

  public static func isValidPNG(_ data: Data) -> Bool {
    guard data.count >= 24 else { return false }
    return data.prefix(8).elementsEqual(pngSignature)
  }
}

/// Isolated native `WKWebView` host wrapping one live interactive visual instance.
///
/// The underlying `WKWebView` is owned here and can be reparented seamlessly between an inline card container and the
/// full-screen `VisualViewerScreen` container without reloading HTML or losing DOM/JS state.
@MainActor
public final class IsolatedVisualHost: NSObject {
  public enum State: Equatable {
    case loading
    case ready
    case failed(String)
  }

  public typealias ContentRuleCompiler =
    @MainActor (_ identifier: String, _ json: String) async throws ->
    WKContentRuleList?

  public let bundle: VisualDocumentBundle
  public private(set) var state: State = .loading
  public private(set) var webView: WKWebView?
  public private(set) var currentAppearance: VisualAppearance
  public var onCaptureReadinessChange: (@MainActor () -> Void)?

  private let resolver: VisualResourceResolver
  private let ruleCompiler: ContentRuleCompiler
  private let onStateChange: @MainActor (State) -> Void
  private var mountGeneration: UInt64 = 0
  private var scrollInteractive = false
  private var tornDown = false
  private var lastReportedCaptureReady = false
  private weak var currentContainer: VisualWebViewContainerView?

  public init(
    bundle: VisualDocumentBundle,
    traitCollection: UITraitCollection = .current,
    ruleCompiler: ContentRuleCompiler? = nil,
    onStateChange: @escaping @MainActor (State) -> Void
  ) {
    self.bundle = bundle
    self.resolver = VisualResourceResolver(bundle: bundle)
    self.currentAppearance = VisualAppearance(traitCollection: traitCollection)
    self.ruleCompiler = ruleCompiler ?? Self.defaultRuleCompiler
    self.onStateChange = onStateChange
    super.init()
    startFreshMount(traitCollection: traitCollection)
  }

  private static var cachedRuleList: WKContentRuleList?
  private static var pendingRuleCompile: Task<WKContentRuleList?, any Error>?

  private static let defaultRuleCompiler: ContentRuleCompiler = { identifier, json in
    if let cachedRuleList {
      return cachedRuleList
    }
    if let pending = pendingRuleCompile {
      return try await pending.value
    }
    let task = Task<WKContentRuleList?, any Error> { @MainActor in
      try await withCheckedThrowingContinuation { continuation in
        WKContentRuleListStore.default().compileContentRuleList(
          forIdentifier: identifier,
          encodedContentRuleList: json
        ) { ruleList, error in
          if let error {
            continuation.resume(throwing: error)
          } else {
            continuation.resume(returning: ruleList)
          }
        }
      }
    }
    pendingRuleCompile = task
    do {
      let ruleList = try await task.value
      pendingRuleCompile = nil
      if let ruleList {
        cachedRuleList = ruleList
      }
      return ruleList
    } catch {
      pendingRuleCompile = nil
      throw error
    }
  }

  /// Rebuilds a fresh non-persistent `WKWebView` from the immutable published bundle, resetting all transient JS state
  /// and recovering cleanly after web-content process termination or failure.
  public func restart(traitCollection: UITraitCollection = .current) {
    guard !tornDown else { return }
    let container = currentContainer
    teardownWebViewOnly()
    startFreshMount(traitCollection: traitCollection)
    if let container {
      attach(to: container)
    }
  }

  /// Updates `--shaman-*` CSS variables and dispatches `shaman-theme-change` live without reloading the document.
  public func applyAppearance(traitCollection: UITraitCollection) {
    guard !tornDown else { return }
    let next = VisualAppearance(traitCollection: traitCollection)
    guard next != currentAppearance else { return }
    currentAppearance = next
    guard let webView else { return }
    webView.overrideUserInterfaceStyle = next == .dark ? .dark : .light
    let script = VisualThemeCSS(traitCollection: traitCollection).liveUpdateScript()
    webView.evaluateJavaScript(script, completionHandler: nil)
  }

  /// Controls whether touch dragging/scrolling is captured by the `WKWebView` (`true` when expanded or deliberately
  /// interacting inline) or left to the enclosing transcript scroll view (`false` by default inline).
  public func setScrollInteractive(_ enabled: Bool) {
    scrollInteractive = enabled
    guard let webView else { return }
    applyScrollInteractivity(to: webView)
  }

  /// Whether the live `WKWebView` is ready, visibly mounted inside a window with non-zero bounds, and safe to snapshot.
  public var isCaptureReady: Bool {
    guard !tornDown, state == .ready, let webView else { return false }
    guard let window = webView.window else { return false }
    guard !webView.isHidden, webView.alpha > 0.01 else { return false }
    guard webView.bounds.width >= 1, webView.bounds.height >= 1 else { return false }
    var visible = webView.convert(webView.bounds, to: window).intersection(window.bounds)
    var ancestor = webView.superview
    while let view = ancestor {
      guard !view.isHidden, view.alpha > 0.01 else { return false }
      if view.clipsToBounds || view is UIScrollView {
        visible = visible.intersection(view.convert(view.bounds, to: window))
      }
      ancestor = view.superview
    }
    return !visible.isEmpty
  }

  /// Captures a PNG snapshot of the current live interactive `WKWebView` viewport without reloading or replaying page
  /// scripts, and never substitutes a stored still.
  public func captureLivePNG() async throws -> Data {
    guard !tornDown, state == .ready else {
      throw VisualSnapshotError.notReady
    }
    guard isCaptureReady, let webView else {
      throw VisualSnapshotError.notVisible
    }
    let configuration = WKSnapshotConfiguration()
    configuration.rect = .null
    configuration.afterScreenUpdates = true
    let image: UIImage
    do {
      image = try await webView.takeSnapshot(configuration: configuration)
    } catch {
      throw VisualSnapshotError.captureFailed
    }
    guard !tornDown, state == .ready, webView === self.webView else {
      throw VisualSnapshotError.notReady
    }
    guard let pngData = image.pngData(),
      VisualSnapshotValidation.isValidPNG(pngData),
      image.size.width > 0,
      image.size.height > 0
    else {
      throw VisualSnapshotError.invalidPNG
    }
    return pngData
  }

  /// Reparents the live `WKWebView` into `container` without reloading or disturbing DOM/JS state.
  func attach(to container: VisualWebViewContainerView) {
    guard !tornDown else { return }
    currentContainer = container
    guard let webView else { return }
    install(webView, in: container)
    notifyCaptureReadinessIfNeeded()
  }

  /// Detaches the `WKWebView` only if it is still owned by `container` so SwiftUI teardown during expand/collapse
  /// reparenting never yanks the view out of its new destination container.
  func detach(from container: VisualWebViewContainerView) {
    if currentContainer === container {
      currentContainer = nil
    }
    guard let webView, webView.superview === container else {
      notifyCaptureReadinessIfNeeded()
      return
    }
    webView.removeFromSuperview()
    notifyCaptureReadinessIfNeeded()
  }

  func notifyCaptureReadinessIfNeeded() {
    let ready = isCaptureReady
    guard ready != lastReportedCaptureReady else { return }
    lastReportedCaptureReady = ready
    onCaptureReadinessChange?()
  }

  #if DEBUG
    /// Evaluates JavaScript inside the isolated `WKWebView` (exposed for debug hosted tests).
    public func evaluateJavaScript(_ script: String) async throws -> Any? {
      guard let webView else { return nil }
      return try await webView.evaluateJavaScript(script)
    }

    /// Simulates a web-content process termination so debug tests can deterministically exercise fail-closed recovery.
    public func simulateProcessTermination() {
      guard let webView else { return }
      webViewWebContentProcessDidTerminate(webView)
    }
  #endif

  /// Permanently tears down the `WKWebView` and releases WebContent memory (used on LRU eviction, memory pressure,
  /// `.static` mode, and session closure).
  public func tearDown() {
    guard !tornDown else { return }
    tornDown = true
    mountGeneration &+= 1
    currentContainer = nil
    teardownWebViewOnly()
  }

  private func teardownWebViewOnly() {
    if let webView {
      webView.navigationDelegate = nil
      webView.uiDelegate = nil
      webView.stopLoading()
      webView.removeFromSuperview()
    }
    webView = nil
    notifyCaptureReadinessIfNeeded()
  }

  private func startFreshMount(traitCollection: UITraitCollection) {
    mountGeneration &+= 1
    let generation = mountGeneration
    currentAppearance = VisualAppearance(traitCollection: traitCollection)
    setState(.loading)

    let config = WKWebViewConfiguration()
    // 1. Ephemeral per-visual storage: zero cookies, caches, or storage persist or cross visuals.
    config.websiteDataStore = .nonPersistent()
    config.defaultWebpagePreferences.allowsContentJavaScript = true
    config.preferences.javaScriptCanOpenWindowsAutomatically = false
    config.preferences.isElementFullscreenEnabled = false
    config.allowsInlineMediaPlayback = false
    config.allowsAirPlayForMediaPlayback = false
    config.allowsPictureInPictureMediaPlayback = false
    config.mediaTypesRequiringUserActionForPlayback = .all
    config.dataDetectorTypes = []
    // 2. Custom scheme serving ONLY the fetched immutable HTML and bound captured assets from memory.
    config.setURLSchemeHandler(VisualSchemeHandler(resolver: resolver), forURLScheme: VisualIsolationPolicy.scheme)
    // 3. Zero WKScriptMessageHandlers; inject all-frame WebRTC/file-picker hardening before main-frame theme bootstrap.
    let hardeningScript = WKUserScript(
      source: VisualIsolationPolicy.hardeningScript,
      injectionTime: .atDocumentStart,
      forMainFrameOnly: false,
      in: .page)
    config.userContentController.addUserScript(hardeningScript)
    let bootstrap = VisualThemeCSS(traitCollection: traitCollection).bootstrapScript()
    let userScript = WKUserScript(
      source: bootstrap,
      injectionTime: .atDocumentStart,
      forMainFrameOnly: true,
      in: .page)
    config.userContentController.addUserScript(userScript)

    let webView = WKWebView(frame: .zero, configuration: config)
    webView.navigationDelegate = self
    webView.uiDelegate = self
    webView.allowsBackForwardNavigationGestures = false
    webView.allowsLinkPreview = false
    webView.isOpaque = false
    webView.backgroundColor = .clear
    webView.scrollView.backgroundColor = .clear
    webView.scrollView.contentInsetAdjustmentBehavior = .never
    webView.overrideUserInterfaceStyle = currentAppearance == .dark ? .dark : .light
    webView.accessibilityIdentifier = "visual.webview"
    applyScrollInteractivity(to: webView)
    self.webView = webView

    if let container = currentContainer {
      install(webView, in: container)
    }

    // 4. Fail-closed allowlist content rules: compile BEFORE loading HTML; never load if compilation fails.
    Task { @MainActor [weak self] in
      guard let self, !self.tornDown, self.mountGeneration == generation else { return }
      do {
        guard
          let ruleList = try await self.ruleCompiler(
            VisualIsolationPolicy.contentRuleListIdentifier,
            VisualIsolationPolicy.contentRuleListJSON)
        else {
          self.failClosed(message: visualWords().interactiveUnavailable, generation: generation)
          return
        }
        guard !self.tornDown, self.mountGeneration == generation, let liveWebView = self.webView else {
          return
        }
        liveWebView.configuration.userContentController.add(ruleList)
        liveWebView.load(URLRequest(url: VisualIsolationPolicy.documentURL))
      } catch {
        self.failClosed(message: visualWords().interactiveUnavailable, generation: generation)
      }
    }
  }

  private func install(_ webView: WKWebView, in container: VisualWebViewContainerView) {
    if webView.superview !== container {
      webView.removeFromSuperview()
      webView.translatesAutoresizingMaskIntoConstraints = false
      container.addSubview(webView)
      NSLayoutConstraint.activate([
        webView.leadingAnchor.constraint(equalTo: container.leadingAnchor),
        webView.trailingAnchor.constraint(equalTo: container.trailingAnchor),
        webView.topAnchor.constraint(equalTo: container.topAnchor),
        webView.bottomAnchor.constraint(equalTo: container.bottomAnchor),
      ])
    }
    container.layoutIfNeeded()
  }

  private func applyScrollInteractivity(to webView: WKWebView) {
    let scrollView = webView.scrollView
    scrollView.isScrollEnabled = scrollInteractive
    scrollView.bounces = scrollInteractive
    scrollView.panGestureRecognizer.isEnabled = scrollInteractive
    scrollView.pinchGestureRecognizer?.isEnabled = scrollInteractive
  }

  private func failClosed(message: String, generation: UInt64) {
    guard !tornDown, mountGeneration == generation else { return }
    teardownWebViewOnly()
    setState(.failed(message))
  }

  private func setState(_ next: State) {
    guard state != next else { return }
    state = next
    onStateChange(next)
    notifyCaptureReadinessIfNeeded()
  }
}

extension IsolatedVisualHost: WKNavigationDelegate {
  public func webView(
    _ webView: WKWebView,
    decidePolicyFor navigationAction: WKNavigationAction,
    decisionHandler: @escaping @MainActor (WKNavigationActionPolicy) -> Void
  ) {
    let allowed = VisualIsolationPolicy.allowNavigation(
      url: navigationAction.request.url,
      isMainFrame: navigationAction.targetFrame?.isMainFrame == true)
    decisionHandler(allowed ? .allow : .cancel)
  }

  public func webView(
    _ webView: WKWebView,
    decidePolicyFor navigationResponse: WKNavigationResponse,
    decisionHandler: @escaping @MainActor (WKNavigationResponsePolicy) -> Void
  ) {
    let allowed = VisualIsolationPolicy.allowNavigation(
      url: navigationResponse.response.url,
      isMainFrame: navigationResponse.isForMainFrame)
    decisionHandler(allowed ? .allow : .cancel)
  }

  public func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
    guard !tornDown, webView === self.webView else { return }
    let traits = UITraitCollection(userInterfaceStyle: currentAppearance == .dark ? .dark : .light)
    webView.overrideUserInterfaceStyle = currentAppearance == .dark ? .dark : .light
    webView.evaluateJavaScript(VisualThemeCSS(traitCollection: traits).liveUpdateScript(), completionHandler: nil)
    setState(.ready)
  }

  public func webView(
    _ webView: WKWebView,
    didFailProvisionalNavigation navigation: WKNavigation!,
    withError error: any Error
  ) {
    handleNavigationError(error, webView: webView)
  }

  public func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: any Error) {
    handleNavigationError(error, webView: webView)
  }

  public func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
    guard !tornDown, webView === self.webView else { return }
    teardownWebViewOnly()
    setState(.failed(visualWords().interactiveTerminated))
  }

  private func handleNavigationError(_ error: any Error, webView: WKWebView) {
    guard !tornDown, webView === self.webView else { return }
    let nsError = error as NSError
    if nsError.domain == NSURLErrorDomain && nsError.code == NSURLErrorCancelled {
      return
    }
    teardownWebViewOnly()
    setState(.failed(visualWords().interactiveUnavailable))
  }
}

extension IsolatedVisualHost: WKUIDelegate {
  public func webView(
    _ webView: WKWebView,
    createWebViewWith configuration: WKWebViewConfiguration,
    for navigationAction: WKNavigationAction,
    windowFeatures: WKWindowFeatures
  ) -> WKWebView? {
    // Deny all popups / `window.open` / `target="_blank"`.
    nil
  }

  public func webView(
    _ webView: WKWebView,
    runJavaScriptAlertPanelWithMessage message: String,
    initiatedByFrame frame: WKFrameInfo,
    completionHandler: @escaping @MainActor () -> Void
  ) {
    completionHandler()
  }

  public func webView(
    _ webView: WKWebView,
    runJavaScriptConfirmPanelWithMessage message: String,
    initiatedByFrame frame: WKFrameInfo,
    completionHandler: @escaping @MainActor (Bool) -> Void
  ) {
    completionHandler(false)
  }

  public func webView(
    _ webView: WKWebView,
    runJavaScriptTextInputPanelWithPrompt prompt: String,
    defaultText: String?,
    initiatedByFrame frame: WKFrameInfo,
    completionHandler: @escaping @MainActor (String?) -> Void
  ) {
    completionHandler(nil)
  }

  public func webView(
    _ webView: WKWebView,
    requestMediaCapturePermissionFor origin: WKSecurityOrigin,
    initiatedByFrame frame: WKFrameInfo,
    type: WKMediaCaptureType,
    decisionHandler: @escaping @MainActor (WKPermissionDecision) -> Void
  ) {
    decisionHandler(.deny)
  }

  public func webView(
    _ webView: WKWebView,
    requestDeviceOrientationAndMotionPermissionFor origin: WKSecurityOrigin,
    initiatedByFrame frame: WKFrameInfo,
    decisionHandler: @escaping @MainActor (WKPermissionDecision) -> Void
  ) {
    decisionHandler(.deny)
  }

  public func webView(
    _ webView: WKWebView,
    runOpenPanelWith parameters: WKOpenPanelParameters,
    initiatedByFrame frame: WKFrameInfo,
    completionHandler: @escaping @MainActor ([URL]?) -> Void
  ) {
    // Deny all `<input type="file">` / Photo Library / Camera / Files pickers at the native WebKit layer.
    completionHandler(nil)
  }

  public func webView(
    _ webView: WKWebView,
    contextMenuConfigurationForElement elementInfo: WKContextMenuElementInfo,
    completionHandler: @escaping @MainActor (UIContextMenuConfiguration?) -> Void
  ) {
    completionHandler(nil)
  }
}

/// Container `UIView` hosting a reparentable `IsolatedVisualHost`'s `WKWebView` and forwarding live `UITraitCollection`
/// light/dark interface style changes.
final class VisualWebViewContainerView: UIView {
  weak var host: IsolatedVisualHost?
  private var clippingObservations: [NSKeyValueObservation] = []
  private var styleRegistration: (any UITraitChangeRegistration)?

  override init(frame: CGRect) {
    super.init(frame: frame)
    backgroundColor = .clear
    styleRegistration = registerForTraitChanges([UITraitUserInterfaceStyle.self]) {
      (view: VisualWebViewContainerView, _) in
      view.host?.applyAppearance(traitCollection: view.traitCollection)
    }
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) {
    fatalError("init(coder:) has not been implemented")
  }

  override func didMoveToWindow() {
    super.didMoveToWindow()
    if window != nil {
      host?.applyAppearance(traitCollection: traitCollection)
    }
    observeClippingAncestors()
  }

  override func didMoveToSuperview() {
    super.didMoveToSuperview()
    observeClippingAncestors()
  }

  private func observeClippingAncestors() {
    clippingObservations.removeAll()
    if window != nil {
      // Scrolling changes the viewport without necessarily laying out the mounted visual again.
      var ancestor = superview
      while let view = ancestor {
        if let scroll = view as? UIScrollView {
          clippingObservations.append(
            scroll.observe(\.contentOffset) { [weak self] _, _ in
              MainActor.assumeIsolated { self?.host?.notifyCaptureReadinessIfNeeded() }
            })
        } else if view.clipsToBounds {
          clippingObservations.append(
            view.observe(\.bounds) { [weak self] _, _ in
              MainActor.assumeIsolated { self?.host?.notifyCaptureReadinessIfNeeded() }
            })
        }
        ancestor = view.superview
      }
    }
    host?.notifyCaptureReadinessIfNeeded()
  }

  override func layoutSubviews() {
    super.layoutSubviews()
    host?.notifyCaptureReadinessIfNeeded()
  }
}

/// SwiftUI bridge mounting an `IsolatedVisualHost`'s exact `WKWebView` instance into the current container so
/// expanding and dismissing reparents the live view without resetting DOM or JavaScript state.
struct VisualWebViewRepresentable: UIViewRepresentable {
  let host: IsolatedVisualHost
  let scrollInteractive: Bool

  func makeUIView(context: Context) -> VisualWebViewContainerView {
    let container = VisualWebViewContainerView()
    container.host = host
    host.setScrollInteractive(scrollInteractive)
    host.attach(to: container)
    host.applyAppearance(traitCollection: container.traitCollection)
    return container
  }

  func updateUIView(_ uiView: VisualWebViewContainerView, context: Context) {
    if uiView.host !== host {
      uiView.host?.detach(from: uiView)
      uiView.host = host
    }
    host.setScrollInteractive(scrollInteractive)
    host.attach(to: uiView)
    host.applyAppearance(traitCollection: uiView.traitCollection)
  }

  static func dismantleUIView(_ uiView: VisualWebViewContainerView, coordinator: ()) {
    uiView.host?.detach(from: uiView)
    uiView.host = nil
  }
}
