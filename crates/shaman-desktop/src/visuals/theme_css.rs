//! Documented CSS custom properties and live theme-sync scripts for interactive
//! desktop visuals (`#1228`, `#1211`).
//!
//! Every colour is read directly off [`crate::theme::Styles`] (which builds
//! Rune's neutral kit and chart palette in `src/theme.rs`). Never constructs a
//! `Color` or `Kit` here.

use rune::Color;

use crate::theme::{Form, Styles, Theme};

/// Complete list of documented `--shaman-*` CSS custom properties exposed to
/// interactive visuals across backgrounds, foregrounds, borders, semantic
/// colours, charts, typography, spacing, and radii.
pub(crate) const DOCUMENTED_THEME_VARIABLES: &[&str] = &[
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
];

const SANS_STACK: &str = r#"system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif"#;
const MONO_STACK: &str = r#"ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", "Courier New", monospace"#;

/// Snapshot of Shaman's active desktop theme formatted as CSS custom
/// properties for injection into an isolated interactive visual.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VisualThemeCss {
    pub(crate) theme_identity: &'static str,
    pub(crate) form: Form,
    pub(crate) variables: Vec<(&'static str, String)>,
}

impl VisualThemeCss {
    /// Derives every documented CSS variable from `styles` for `(theme, form)`.
    pub(crate) fn from_styles(styles: &Styles, theme: Theme, form: Form) -> Self {
        let kit = &styles.kit;
        let c = &kit.c;
        let charts = &styles.charts;
        let appearance = appearance_name(form).to_owned();

        let variables = vec![
            ("--shaman-appearance", appearance),
            // Backgrounds
            ("--shaman-bg", format_css_color(c.bg_base)),
            ("--shaman-bg-subtle", format_css_color(c.layer_01)),
            ("--shaman-bg-elevated", format_css_color(c.layer_02)),
            ("--shaman-bg-muted", format_css_color(c.layer_03)),
            ("--shaman-bg-accent", format_css_color(c.bg_accent)),
            ("--shaman-bg-inverse", format_css_color(c.bg_inverse)),
            // Foregrounds
            ("--shaman-fg", format_css_color(c.text_base)),
            ("--shaman-fg-muted", format_css_color(c.text_muted)),
            ("--shaman-fg-subtle", format_css_color(c.text_faint)),
            ("--shaman-fg-accent", format_css_color(c.text_accent)),
            ("--shaman-fg-inverse", format_css_color(c.text_inverse)),
            // Borders
            ("--shaman-border", format_css_color(c.border_base)),
            ("--shaman-border-subtle", format_css_color(c.border_muted)),
            ("--shaman-border-strong", format_css_color(c.border_strong)),
            ("--shaman-border-focus", format_css_color(c.border_focus)),
            // Semantic colours
            ("--shaman-accent", format_css_color(c.text_accent)),
            ("--shaman-info", format_css_color(c.info.fg)),
            ("--shaman-info-bg", format_css_color(c.info.bg)),
            ("--shaman-info-border", format_css_color(c.info.border)),
            ("--shaman-info-icon", format_css_color(c.info.icon)),
            ("--shaman-success", format_css_color(c.success.fg)),
            ("--shaman-success-bg", format_css_color(c.success.bg)),
            (
                "--shaman-success-border",
                format_css_color(c.success.border),
            ),
            ("--shaman-success-icon", format_css_color(c.success.icon)),
            ("--shaman-warning", format_css_color(c.warning.fg)),
            ("--shaman-warning-bg", format_css_color(c.warning.bg)),
            (
                "--shaman-warning-border",
                format_css_color(c.warning.border),
            ),
            ("--shaman-warning-icon", format_css_color(c.warning.icon)),
            ("--shaman-danger", format_css_color(c.danger.fg)),
            ("--shaman-danger-bg", format_css_color(c.danger.bg)),
            ("--shaman-danger-border", format_css_color(c.danger.border)),
            ("--shaman-danger-icon", format_css_color(c.danger.icon)),
            // Charts
            ("--shaman-chart-1", format_css_color(charts.series[0])),
            ("--shaman-chart-2", format_css_color(charts.series[1])),
            ("--shaman-chart-3", format_css_color(charts.series[2])),
            ("--shaman-chart-4", format_css_color(charts.series[3])),
            ("--shaman-chart-5", format_css_color(charts.series[4])),
            ("--shaman-chart-6", format_css_color(charts.series[5])),
            ("--shaman-chart-errands", format_css_color(charts.errands)),
            ("--shaman-chart-muted", format_css_color(charts.other)),
            ("--shaman-chart-grid", format_css_color(c.border_muted)),
            // Typography
            ("--shaman-font-sans", SANS_STACK.to_owned()),
            ("--shaman-font-mono", MONO_STACK.to_owned()),
            ("--shaman-text-xs", format_px(kit.ty.small.size)),
            ("--shaman-text-sm", format_px(kit.ty.text_xsmall.size)),
            ("--shaman-text-base", format_px(kit.ty.ui.size)),
            ("--shaman-text-md", format_px(kit.ty.body.size)),
            ("--shaman-text-lg", "18px".to_owned()),
            ("--shaman-text-xl", "22px".to_owned()),
            ("--shaman-leading-tight", "1.25".to_owned()),
            ("--shaman-leading-normal", "1.5".to_owned()),
            // Spacing
            ("--shaman-space-1", "4px".to_owned()),
            ("--shaman-space-2", "8px".to_owned()),
            ("--shaman-space-3", "12px".to_owned()),
            ("--shaman-space-4", "16px".to_owned()),
            ("--shaman-space-5", "20px".to_owned()),
            ("--shaman-space-6", "24px".to_owned()),
            ("--shaman-space-8", "32px".to_owned()),
            // Radii
            ("--shaman-radius-xs", format_px(kit.radius.xs)),
            ("--shaman-radius-sm", format_px(kit.radius.sm)),
            ("--shaman-radius-md", format_px(kit.radius.md)),
            ("--shaman-radius-lg", format_px(kit.radius.lg)),
            ("--shaman-radius-xl", format_px(kit.radius.xl)),
            ("--shaman-radius-full", "9999px".to_owned()),
        ];

        debug_assert_eq!(
            variables.len(),
            DOCUMENTED_THEME_VARIABLES.len(),
            "every documented CSS variable must be populated"
        );

        Self {
            theme_identity: theme.identity(),
            form,
            variables,
        }
    }

    pub(crate) fn appearance(&self) -> &'static str {
        appearance_name(self.form)
    }

    /// Looks up one documented variable's resolved CSS value.
    #[cfg(any(debug_assertions, test))]
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", test)),
        allow(dead_code)
    )]
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.variables
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, val)| val.as_str())
    }

    /// Renders a `:root` CSS stylesheet declaring every Shaman theme custom
    /// property without overriding `color-scheme` or authored `body` styles.
    pub(crate) fn stylesheet(&self) -> String {
        let mut out = String::with_capacity(2048);
        out.push_str(":root {\n");
        for (name, value) in &self.variables {
            out.push_str("  ");
            out.push_str(name);
            out.push_str(": ");
            out.push_str(value);
            out.push_str(";\n");
        }
        out.push_str("}\n");
        out
    }

    /// Document-start JavaScript bootstrap installed before any author script
    /// runs.
    ///
    /// Installs:
    /// - `<style id="shaman-theme-vars">` carrying the active theme stylesheet
    /// - `data-shaman-theme="light"|"dark"` on `<html>`
    /// - Frozen, unprivileged `window.shaman = { isPreview: false, appearance, ready() }`
    ///   with zero host APIs, zero credentials, and zero Broker access
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", test)),
        allow(dead_code)
    )]
    pub(crate) fn bootstrap_script(&self) -> String {
        let css_json = escape_js_string(&self.stylesheet());
        let appearance = self.appearance();
        format!(
            r#"(() => {{
  const STYLE_ID = 'shaman-theme-vars';
  let currentAppearance = '{appearance}';
  const applyTheme = (cssText, appearance) => {{
    currentAppearance = appearance;
    const root = document.documentElement;
    if (root) {{
      root.dataset.shamanTheme = appearance;
    }}
    let style = document.getElementById(STYLE_ID);
    if (!style) {{
      style = document.createElement('style');
      style.id = STYLE_ID;
      const target = document.head || root;
      if (target) {{
        target.insertBefore(style, target.firstChild);
      }}
    }}
    if (style) {{
      style.textContent = cssText;
    }}
  }};

  applyTheme({css_json}, '{appearance}');
  if (document.readyState === 'loading') {{
    document.addEventListener('DOMContentLoaded', () => {{
      const existing = document.getElementById(STYLE_ID);
      if (!existing) {{
        applyTheme({css_json}, currentAppearance);
      }}
    }}, {{ once: true }});
  }}

  Object.defineProperty(globalThis, '__shamanApplyTheme', {{
    value: (cssText, appearance) => {{
      applyTheme(cssText, appearance);
      try {{
        window.dispatchEvent(new CustomEvent('shaman-theme-change', {{
          detail: {{ appearance }},
        }}));
      }} catch (_) {{}}
    }},
    writable: false,
    enumerable: false,
    configurable: false,
  }});

  let inputCapture = false;
  Object.defineProperty(globalThis, '__shamanSetInputCapture', {{
    value: (enabled) => {{
      inputCapture = Boolean(enabled);
    }},
    writable: false,
    enumerable: false,
    configurable: false,
  }});
  window.addEventListener('wheel', (event) => {{
    if (!inputCapture) {{
      event.preventDefault();
      event.stopImmediatePropagation();
    }}
  }}, {{ capture: true, passive: false }});

  const shamanApi = Object.freeze({{
    isPreview: false,
    get appearance() {{ return currentAppearance; }},
    ready() {{}},
  }});
  try {{
    Object.defineProperty(globalThis, 'shaman', {{
      value: shamanApi,
      writable: false,
      enumerable: true,
      configurable: false,
    }});
  }} catch (_) {{
    globalThis.shaman = shamanApi;
  }}
}})();"#
        )
    }

    /// JavaScript snippet evaluated in an already-loaded visual when the
    /// viewing window's theme or light/dark appearance changes, updating every
    /// CSS variable live without reloading or losing interaction state.
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", test)),
        allow(dead_code)
    )]
    pub(crate) fn live_update_script(&self) -> String {
        let css_json = escape_js_string(&self.stylesheet());
        let appearance = self.appearance();
        format!(
            r#"(() => {{
  if (typeof globalThis.__shamanApplyTheme === 'function') {{
    globalThis.__shamanApplyTheme({css_json}, '{appearance}');
    return;
  }}
  const STYLE_ID = 'shaman-theme-vars';
  const root = document.documentElement;
  if (root) {{
    root.dataset.shamanTheme = '{appearance}';
  }}
  let style = document.getElementById(STYLE_ID);
  if (!style) {{
    style = document.createElement('style');
    style.id = STYLE_ID;
    const target = document.head || root;
    if (target) target.insertBefore(style, target.firstChild);
  }}
  if (style) style.textContent = {css_json};
}})();"#
        )
    }

    /// JavaScript snippet updating wheel-input capture inside an already-loaded
    /// visual (`false` while unfocused inline so transcript scrolling keeps
    /// priority; `true` once deliberately focused or expanded).
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", test)),
        allow(dead_code)
    )]
    pub(crate) fn input_capture_script(capture: bool) -> &'static str {
        if capture {
            "if (typeof globalThis.__shamanSetInputCapture === 'function') globalThis.__shamanSetInputCapture(true);"
        } else {
            "if (typeof globalThis.__shamanSetInputCapture === 'function') globalThis.__shamanSetInputCapture(false);"
        }
    }
}

fn appearance_name(form: Form) -> &'static str {
    match form {
        Form::Light => "light",
        Form::Dark => "dark",
    }
}

/// Formats a Rune [`Color`] as a standard CSS colour (`#rrggbb` when opaque,
/// `rgba(r, g, b, a)` when translucent) using only `Color::hex()` so no colour
/// is constructed outside `src/theme.rs`.
fn format_css_color(color: Color) -> String {
    let hex = color.hex();
    let bytes = hex.as_bytes();
    if bytes.len() == 9 && bytes[0] == b'#' {
        if &hex[7..9] == "ff" {
            return hex[0..7].to_owned();
        }
        let r = u8::from_str_radix(&hex[1..3], 16).unwrap_or(0);
        let g = u8::from_str_radix(&hex[3..5], 16).unwrap_or(0);
        let b = u8::from_str_radix(&hex[5..7], 16).unwrap_or(0);
        let a = u8::from_str_radix(&hex[7..9], 16).unwrap_or(255);
        let alpha = (f32::from(a) / 255.0 * 1000.0).round() / 1000.0;
        return format!("rgba({r}, {g}, {b}, {alpha})");
    }
    hex
}

fn format_px(value: f32) -> String {
    let rounded = (value * 100.0).round() / 100.0;
    if (rounded - rounded.round()).abs() < 1e-4 {
        format!("{}px", rounded.round() as i32)
    } else {
        format!("{rounded}px")
    }
}

fn escape_js_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            '<' => out.push_str(r"\u003c"),
            '>' => out.push_str(r"\u003e"),
            '\u{2028}' => out.push_str(r"\u2028"),
            '\u{2029}' => out.push_str(r"\u2029"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{self, Form, Theme};

    #[test]
    fn documented_theme_variables_cover_every_required_category_in_light_and_dark() {
        let light_styles = theme::styles(Theme::NEUTRAL, Form::Light);
        let dark_styles = theme::styles(Theme::NEUTRAL, Form::Dark);
        let light = VisualThemeCss::from_styles(&light_styles, Theme::NEUTRAL, Form::Light);
        let dark = VisualThemeCss::from_styles(&dark_styles, Theme::NEUTRAL, Form::Dark);

        for &var in DOCUMENTED_THEME_VARIABLES {
            assert!(
                light.get(var).is_some_and(|v| !v.is_empty()),
                "light missing {var}"
            );
            assert!(
                dark.get(var).is_some_and(|v| !v.is_empty()),
                "dark missing {var}"
            );
        }

        assert_eq!(light.appearance(), "light");
        assert_eq!(dark.appearance(), "dark");
        assert_ne!(light.get("--shaman-bg"), dark.get("--shaman-bg"));
        assert_ne!(light.get("--shaman-fg"), dark.get("--shaman-fg"));
        assert_ne!(light.get("--shaman-chart-1"), dark.get("--shaman-chart-1"));

        let css = dark.stylesheet();
        assert!(
            !css.contains("color-scheme"),
            "theme stylesheet must not force color-scheme on :root"
        );
        assert!(
            !css.contains("body {"),
            "theme stylesheet must only inject :root custom properties without overriding body styles"
        );
        for &var in DOCUMENTED_THEME_VARIABLES {
            assert!(css.contains(var), "stylesheet missing {var}");
        }

        let bootstrap = light.bootstrap_script();
        assert!(bootstrap.contains("isPreview: false"));
        assert!(bootstrap.contains("Object.freeze"));
        assert!(bootstrap.contains("__shamanSetInputCapture"));
        assert!(!bootstrap.contains("colorScheme"));
        assert!(!bootstrap.contains("token"));

        let update = dark.live_update_script();
        assert!(update.contains("__shamanApplyTheme"));
        assert!(update.contains("'dark'"));
        assert!(!update.contains("colorScheme"));

        assert!(VisualThemeCss::input_capture_script(true).contains("true"));
        assert!(VisualThemeCss::input_capture_script(false).contains("false"));
    }
}
