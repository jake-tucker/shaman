//! Input validation for inline HTML previews: size caps, viewport bounds, and
//! static rejection of viewport-height sizing feedback loops.

use std::collections::{HashMap, HashSet};

use super::{
    DEFAULT_VIEWPORT_WIDTH_PX, MAX_INLINE_HTML_BYTES, MAX_PREVIEW_VIEWPORTS,
    MAX_VIEWPORT_LABEL_CHARS, MAX_VIEWPORT_WIDTH_PX, MIN_VIEWPORT_WIDTH_PX, PreviewError,
    PreviewViewportInput, PreviewViewportSpec,
};
use crate::protocol::PreviewAppearance;

/// Viewport-height-dependent CSS units that create resizing feedback loops when
/// a visual's container sizes to its rendered content height.
pub(crate) const VIEWPORT_HEIGHT_UNITS: [&str; 10] = [
    "dvh", "svh", "lvh", "vh", "dvb", "svb", "lvb", "vb", "vmin", "vmax",
];

/// Human-readable list of rejected viewport-height CSS units, shared between
/// Broker tool schemas/descriptions and validation errors.
pub(crate) const VIEWPORT_HEIGHT_UNITS_DISPLAY: &str =
    "vh, dvh, svh, lvh, vb, dvb, svb, lvb, vmin, vmax";

/// Validates `viewport_width` against the supported CSS pixel bounds.
pub(crate) fn validate_viewport_width(viewport_width: u32) -> Result<(), PreviewError> {
    if !(MIN_VIEWPORT_WIDTH_PX..=MAX_VIEWPORT_WIDTH_PX).contains(&viewport_width) {
        return Err(PreviewError::InvalidInput(format!(
            "viewport_width must be between {MIN_VIEWPORT_WIDTH_PX} and {MAX_VIEWPORT_WIDTH_PX} \
             CSS pixels; got {viewport_width}."
        )));
    }
    Ok(())
}

/// Validates and normalises a caller's viewport list (or falls back to the
/// single default desktop viewport when empty).
pub(crate) fn resolve_viewports(
    requested: Vec<PreviewViewportInput>,
    default_appearance: PreviewAppearance,
) -> Result<Vec<PreviewViewportSpec>, PreviewError> {
    if requested.is_empty() {
        let label = match default_appearance {
            PreviewAppearance::Light => "desktop".to_owned(),
            PreviewAppearance::Dark => "desktop-dark".to_owned(),
        };
        return Ok(vec![PreviewViewportSpec {
            label,
            width: DEFAULT_VIEWPORT_WIDTH_PX,
            appearance: default_appearance,
        }]);
    }

    if requested.len() > MAX_PREVIEW_VIEWPORTS {
        return Err(PreviewError::InvalidInput(format!(
            "preview_visual accepts at most {MAX_PREVIEW_VIEWPORTS} viewports in a single call; \
             got {}.",
            requested.len()
        )));
    }

    let mut width_counts: HashMap<u32, usize> = HashMap::new();
    let mut has_dark = false;
    let mut has_light = false;
    let mut normalized_inputs = Vec::with_capacity(requested.len());

    for vp in requested {
        validate_viewport_width(vp.width)?;
        let appearance = vp.appearance.unwrap_or(default_appearance);
        *width_counts.entry(vp.width).or_insert(0) += 1;
        match appearance {
            PreviewAppearance::Light => has_light = true,
            PreviewAppearance::Dark => has_dark = true,
        }
        let explicit_label = match vp.label {
            Some(raw) => {
                let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
                if collapsed.is_empty() {
                    return Err(PreviewError::InvalidInput(
                        "viewport `label` must be a non-empty string when provided.".to_owned(),
                    ));
                }
                if collapsed.chars().count() > MAX_VIEWPORT_LABEL_CHARS {
                    return Err(PreviewError::InvalidInput(format!(
                        "viewport `label` must be at most {MAX_VIEWPORT_LABEL_CHARS} characters."
                    )));
                }
                Some(collapsed)
            }
            None => None,
        };
        normalized_inputs.push((vp.width, appearance, explicit_label));
    }

    let multi = normalized_inputs.len() > 1;
    let mixed_appearances = has_dark && has_light;
    let mut used_labels: HashSet<String> = HashSet::new();

    // Reserve explicit labels first so auto-generated labels never collide with
    // caller-chosen names.
    for (_, _, explicit_label) in &normalized_inputs {
        if let Some(label) = explicit_label {
            let key = label.to_ascii_lowercase();
            if !used_labels.insert(key) {
                return Err(PreviewError::InvalidInput(format!(
                    "duplicate viewport label `{label}`; give each viewport a distinct label."
                )));
            }
        }
    }

    let mut resolved = Vec::with_capacity(normalized_inputs.len());
    for (width, appearance, explicit_label) in normalized_inputs {
        let label = match explicit_label {
            Some(label) => label,
            None => {
                let base = if width == DEFAULT_VIEWPORT_WIDTH_PX {
                    "desktop".to_owned()
                } else {
                    format!("{width}px")
                };
                let include_appearance = appearance == PreviewAppearance::Dark
                    || width_counts.get(&width).copied().unwrap_or(0) > 1
                    || (multi && mixed_appearances);
                let candidate_base = if include_appearance {
                    format!("{base}-{appearance}")
                } else {
                    base
                };
                let mut candidate = candidate_base.clone();
                let mut suffix = 2usize;
                while !used_labels.insert(candidate.to_ascii_lowercase()) {
                    candidate = format!("{candidate_base}-{suffix}");
                    suffix += 1;
                }
                candidate
            }
        };
        resolved.push(PreviewViewportSpec {
            label,
            width,
            appearance,
        });
    }

    Ok(resolved)
}

/// Returns `true` when an HTML document's `<script>` bodies explicitly
/// reference `shaman.ready` (for example `shaman.ready()`, `window.shaman?.ready()`,
/// or `shaman['ready']`), indicating the preview should wait up to its bounded
/// readiness deadline for the page to signal readiness.
pub(crate) fn document_references_shaman_ready(html: &str) -> bool {
    let bytes = html.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            i = advance_past_html_comment(bytes, i);
            continue;
        }
        let tag_start = i + 1;
        if tag_start >= bytes.len() {
            break;
        }
        if matches!(bytes[tag_start], b'/' | b'!' | b'?') {
            i = advance_past_tag_end(bytes, tag_start);
            continue;
        }
        let mut name_end = tag_start;
        while name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphanumeric() || matches!(bytes[name_end], b'-' | b':'))
        {
            name_end += 1;
        }
        let tag_name = &html[tag_start..name_end];
        let tag_close = advance_past_tag_end(bytes, name_end);
        if tag_name.eq_ignore_ascii_case("script") {
            let body_start = tag_close;
            let body_end = find_closing_tag(html, body_start, "script").unwrap_or(html.len());
            if script_references_shaman_ready(&html[body_start..body_end]) {
                return true;
            }
            i = if body_end < html.len() {
                advance_past_tag_end(bytes, body_end + 2)
            } else {
                html.len()
            };
            continue;
        }
        i = tag_close;
    }

    false
}

fn script_references_shaman_ready(script: &str) -> bool {
    let bytes = script.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // Skip line and block comments.
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            if let Some(end) = find_subslice(&bytes[i + 2..], b"*/") {
                i += 2 + end + 2;
            } else {
                break;
            }
            continue;
        }
        // Skip string literals ('...', "...", `...`).
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            i = skip_js_string(bytes, i);
            continue;
        }

        if is_js_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                i += 1;
            }
            if &bytes[start..i] == b"shaman" && followed_by_ready_member(bytes, i) {
                return true;
            }
            continue;
        }

        i += 1;
    }

    false
}

fn followed_by_ready_member(bytes: &[u8], mut i: usize) -> bool {
    i = skip_js_ws_and_comments(bytes, i);
    // Optional chaining `?.`
    if i + 1 < bytes.len() && bytes[i] == b'?' && bytes[i + 1] == b'.' {
        i += 2;
        i = skip_js_ws_and_comments(bytes, i);
        // `?.ready` or `?.['ready']` / `?.["ready"]`
        if i < bytes.len() && bytes[i] == b'[' {
            return matches_bracket_ready(bytes, i);
        }
        return matches_ident(bytes, i, b"ready");
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        i = skip_js_ws_and_comments(bytes, i);
        return matches_ident(bytes, i, b"ready");
    }
    if i < bytes.len() && bytes[i] == b'[' {
        return matches_bracket_ready(bytes, i);
    }
    false
}

fn matches_bracket_ready(bytes: &[u8], mut i: usize) -> bool {
    if i >= bytes.len() || bytes[i] != b'[' {
        return false;
    }
    i = skip_js_ws_and_comments(bytes, i + 1);
    if i >= bytes.len() || !matches!(bytes[i], b'\'' | b'"') {
        return false;
    }
    let quote = bytes[i];
    i += 1;
    if i + 5 >= bytes.len() || &bytes[i..i + 5] != b"ready" || bytes[i + 5] != quote {
        return false;
    }
    i = skip_js_ws_and_comments(bytes, i + 6);
    i < bytes.len() && bytes[i] == b']'
}

fn matches_ident(bytes: &[u8], start: usize, target: &[u8]) -> bool {
    let end = start + target.len();
    end <= bytes.len()
        && &bytes[start..end] == target
        && (end == bytes.len() || !is_js_ident_continue(bytes[end]))
}

fn skip_js_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            if let Some(end) = find_subslice(&bytes[i + 2..], b"*/") {
                i += 2 + end + 2;
            } else {
                return bytes.len();
            }
        } else {
            break;
        }
    }
    i
}

fn skip_js_string(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn is_js_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$')
}

fn is_js_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$')
}

/// Rejects CSS viewport-height units that create resizing feedback loops.
pub(crate) fn reject_viewport_height_units(html: &str) -> Result<(), PreviewError> {
    if let Some(offending) = find_viewport_height_unit_in_html(html) {
        return Err(PreviewError::ViewportHeightFeedbackLoop {
            detail: format!(
                "CSS uses viewport-height unit `{offending}` (rejected units: \
                 {VIEWPORT_HEIGHT_UNITS_DISPLAY}), which causes resizing feedback loops when \
                 visuals auto-size to their content height"
            ),
        });
    }
    Ok(())
}

/// Validates inline HTML content and viewport width before launching any
/// browser work.
pub(crate) fn validate_inline_request(html: &str, viewport_width: u32) -> Result<(), PreviewError> {
    validate_viewport_width(viewport_width)?;
    if html.trim().is_empty() {
        return Err(PreviewError::InvalidInput(
            "html must be a non-empty inline HTML document.".to_owned(),
        ));
    }
    let bytes = html.len();
    if bytes > MAX_INLINE_HTML_BYTES {
        return Err(PreviewError::HtmlTooLarge {
            bytes,
            limit: MAX_INLINE_HTML_BYTES,
        });
    }
    reject_viewport_height_units(html)
}

/// Scans `<style>` blocks and inline `style="..."` / `style='...'` attributes
/// for CSS viewport-height units (`vh`, `dvh`, `svh`, `lvh`, `vb`, `dvb`,
/// `svb`, `lvb`, `vmin`, `vmax`), ignoring ordinary prose and quoted strings.
pub(crate) fn find_viewport_height_unit_in_html(html: &str) -> Option<String> {
    let bytes = html.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }

        // Skip HTML comments <!-- ... --> (including abrupt HTML5 closings
        // `<!-->`, `<!--->`, and `--!>`).
        if bytes[i..].starts_with(b"<!--") {
            i = advance_past_html_comment(bytes, i);
            continue;
        }

        // Parse tag name
        let tag_start = i + 1;
        if tag_start >= bytes.len() {
            break;
        }
        if matches!(bytes[tag_start], b'/' | b'!' | b'?') {
            i = advance_past_tag_end(bytes, tag_start);
            continue;
        }

        let mut name_end = tag_start;
        while name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphanumeric() || matches!(bytes[name_end], b'-' | b':'))
        {
            name_end += 1;
        }
        let tag_name = &html[tag_start..name_end];
        let tag_close = advance_past_tag_end(bytes, name_end);
        let attrs_end = if tag_close > name_end && bytes[tag_close - 1] == b'>' {
            tag_close - 1
        } else {
            tag_close
        };
        let tag_attrs = &html[name_end..attrs_end];

        // Inspect inline `style="..."` / `style='...'` attributes on any element.
        if let Some(found) = scan_style_attributes(tag_attrs) {
            return Some(found);
        }

        // For `<style ...>...</style>`, scan the CSS body.
        if tag_name.eq_ignore_ascii_case("style") {
            let body_start = tag_close;
            let body_end = find_closing_tag(html, body_start, "style").unwrap_or(html.len());
            if let Some(found) = find_viewport_height_unit_in_css(&html[body_start..body_end]) {
                return Some(found);
            }
            i = if body_end < html.len() {
                advance_past_tag_end(bytes, body_end + 2)
            } else {
                html.len()
            };
            continue;
        }

        // Skip `<script>...</script>` bodies so literal text inside JS isn't
        // misread as HTML tags. Dynamic JS viewport-height loops are caught by
        // the browser runtime's two-height probe.
        if tag_name.eq_ignore_ascii_case("script") {
            let body_start = tag_close;
            let body_end = find_closing_tag(html, body_start, "script").unwrap_or(html.len());
            i = if body_end < html.len() {
                advance_past_tag_end(bytes, body_end + 2)
            } else {
                html.len()
            };
            continue;
        }

        i = tag_close;
    }

    None
}

fn scan_style_attributes(attrs: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let iter_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || matches!(bytes[i], b'/' | b'>'))
        {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            if i == iter_start {
                i += 1;
            }
            continue;
        }
        i += 1; // skip '='
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let (value, next_i) = if matches!(bytes[i], b'"' | b'\'') {
            let quote = bytes[i];
            let val_start = i + 1;
            let mut end = val_start;
            while end < bytes.len() && bytes[end] != quote {
                end += 1;
            }
            let next = if end < bytes.len() { end + 1 } else { end };
            (&attrs[val_start..end], next)
        } else {
            let val_start = i;
            let mut end = val_start;
            while end < bytes.len() && !bytes[end].is_ascii_whitespace() && bytes[end] != b'>' {
                end += 1;
            }
            (&attrs[val_start..end], end)
        };
        i = next_i;

        if name.eq_ignore_ascii_case("style")
            && let Some(found) = find_viewport_height_unit_in_css(value)
        {
            return Some(found);
        }
    }
    None
}

/// Scans a CSS stylesheet or inline style declaration list for viewport-height
/// numeric dimensions, ignoring comments, quoted strings, and `url(...)`.
pub(crate) fn find_viewport_height_unit_in_css(css: &str) -> Option<String> {
    let bytes = css.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // Skip CSS comments /* ... */
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            if let Some(end) = find_subslice(&bytes[i + 2..], b"*/") {
                i += 2 + end + 2;
            } else {
                break;
            }
            continue;
        }

        // Skip quoted strings "..." and '...'
        if matches!(bytes[i], b'"' | b'\'') {
            let quote = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }

        // Skip url(...) arguments
        if i + 4 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
            && (i == 0 || !is_css_ident_char(bytes[i - 1]))
        {
            i += 4;
            while i < bytes.len() && bytes[i] != b')' {
                if matches!(bytes[i], b'"' | b'\'') {
                    let quote = bytes[i];
                    i += 1;
                    while i < bytes.len() && bytes[i] != quote {
                        if bytes[i] == b'\\' && i + 1 < bytes.len() {
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                }
                i += 1;
            }
            continue;
        }

        // Detect numeric CSS dimension: optional leading '.', digits, optional '.digits', then unit.
        if bytes[i].is_ascii_digit() && (i == 0 || !is_css_ident_char(bytes[i - 1])) {
            let num_start = if i > 0 && bytes[i - 1] == b'.' {
                i - 1
            } else {
                i
            };
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j + 1 < bytes.len() && bytes[j] == b'.' && bytes[j + 1].is_ascii_digit() {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
            }
            let unit_start = j;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            if unit_start < j {
                let followed_by_ident = j < bytes.len() && is_css_ident_char(bytes[j]);
                if !followed_by_ident {
                    let unit = &bytes[unit_start..j];
                    if VIEWPORT_HEIGHT_UNITS
                        .iter()
                        .any(|candidate| unit.eq_ignore_ascii_case(candidate.as_bytes()))
                    {
                        return Some(css[num_start..j].to_owned());
                    }
                }
            }
            i = j;
            continue;
        }

        i += 1;
    }

    None
}

pub(super) fn is_css_ident_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

/// Advances past an HTML comment starting at `comment_start` (which must point
/// to `b"<!--"`), handling HTML5 abrupt closings (`<!-->` and `<!--->`) as well
/// as standard `-->` and `--!>` terminators.
pub(super) fn advance_past_html_comment(bytes: &[u8], comment_start: usize) -> usize {
    let after_open = comment_start + 4;
    if after_open >= bytes.len() {
        return bytes.len();
    }
    if bytes[after_open] == b'>' {
        return after_open + 1;
    }
    if bytes[after_open..].starts_with(b"->") {
        return after_open + 2;
    }
    let rest = &bytes[after_open..];
    let end_standard = find_subslice(rest, b"-->").map(|pos| after_open + pos + 3);
    let end_bang = find_subslice(rest, b"--!>").map(|pos| after_open + pos + 4);
    match (end_standard, end_bang) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => bytes.len(),
    }
}

pub(super) fn advance_past_tag_end(bytes: &[u8], mut i: usize) -> usize {
    let mut quote: Option<u8> = None;
    let mut after_eq = false;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => {
                quote = None;
                after_eq = false;
            }
            Some(_) => {}
            None if b == b'>' => return i + 1,
            None if b == b'=' => after_eq = true,
            None if b.is_ascii_whitespace() => {}
            None if after_eq && matches!(b, b'"' | b'\'') => {
                quote = Some(b);
                after_eq = false;
            }
            None => after_eq = false,
        }
        i += 1;
    }
    bytes.len()
}

pub(super) fn find_closing_tag(html: &str, start: usize, tag_name: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let tag_len = tag_name.len();
    let mut i = start;
    while i + 2 + tag_len <= bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + tag_len].eq_ignore_ascii_case(tag_name.as_bytes())
        {
            let after = i + 2 + tag_len;
            if after == bytes.len() || bytes[after].is_ascii_whitespace() || bytes[after] == b'>' {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

pub(super) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_oversized_inline_html_and_out_of_range_viewports() {
        assert!(matches!(
            validate_inline_request("   \n\t ", 760),
            Err(PreviewError::InvalidInput(_))
        ));
        assert!(matches!(
            validate_inline_request("<p>ok</p>", 239),
            Err(PreviewError::InvalidInput(_))
        ));
        assert!(matches!(
            validate_inline_request("<p>ok</p>", 1601),
            Err(PreviewError::InvalidInput(_))
        ));
        let exact = "a".repeat(MAX_INLINE_HTML_BYTES);
        assert!(validate_inline_request(&exact, 760).is_ok());

        let oversized = "a".repeat(MAX_INLINE_HTML_BYTES + 1);
        assert!(matches!(
            validate_inline_request(&oversized, 760),
            Err(PreviewError::HtmlTooLarge {
                bytes,
                limit
            }) if bytes == MAX_INLINE_HTML_BYTES + 1 && limit == MAX_INLINE_HTML_BYTES
        ));
    }

    #[test]
    fn rejects_viewport_height_units_in_style_blocks_and_inline_styles() {
        for html in [
            "<style>body { min-height: 100vh; }</style><div>hi</div>",
            "<style>.wrap { height: calc(100dvh - 16px); }</style>",
            "<STYLE>section { block-size: 50svh; }</STYLE>",
            "<div style=\"height: 100lvh\">tall</div>",
            "<div style='min-height: 80vmin'>square</div>",
            "<svg><style>svg { height: 100vb; }</style></svg>",
        ] {
            let err = validate_inline_request(html, 760)
                .expect_err(&format!("expected viewport-height rejection for: {html}"));
            assert!(
                matches!(err, PreviewError::ViewportHeightFeedbackLoop { .. }),
                "unexpected error for {html}: {err:?}"
            );
        }
    }

    #[test]
    fn allows_viewport_width_units_prose_comments_and_strings_containing_vh() {
        for html in [
            "<p>Use 100vh only in full-screen pages, not inline cards.</p>",
            "<style>/* 100vh comment */ .box { width: 100vw; height: 320px; content: '100vh'; }</style>",
            "<style>.v2vh-class { height: 24rem; max-width: 100%; }</style>",
            "<div class=\"chart-100vh\" data-note=\"50dvh\" style=\"height: 400px;\">ok</div>",
        ] {
            validate_inline_request(html, 760)
                .unwrap_or_else(|err| panic!("unexpected rejection for {html}: {err}"));
        }
    }

    #[test]
    fn handles_non_ascii_utf8_in_style_blocks_inline_styles_and_unclosed_tags_without_panicking() {
        for valid_html in [
            "<style>.x::before{content:\"→\"} .y{background:url('data:image/svg+xml,→🚀')}</style>",
            "<style>/* 日本語 🚀 → */ .arrow::after { content: '→'; height: 24px; }</style>",
            "<style>.x { font-family: \"日本語\", sans-serif; } /* </→→→ */</style>",
            "<div title=\"日本語→🚀\" style=\"content:'→'; height: 120px\">→</div>",
            "<div title=\"unclosed→\"",
            "<style>.a::before{content:\"→\"}</style><div data-emoji=\"🚀\"",
        ] {
            validate_inline_request(valid_html, 760)
                .unwrap_or_else(|err| panic!("unexpected rejection for {valid_html}: {err}"));
        }

        for rejected_html in [
            "<style>.x::before{content:\"→\"} body{height:100vh}</style>",
            "<div title=\"日本語→🚀\" style=\"content:'→'; block-size: 80dvb\">→</div>",
            "<style>/* 🚀 */ section { min-block-size: 50svb; }</style>",
            "<style>.card { max-block-size: 90lvb; }</style>",
        ] {
            let err = validate_inline_request(rejected_html, 760).expect_err(&format!(
                "expected viewport-height rejection for: {rejected_html}"
            ));
            assert!(
                matches!(err, PreviewError::ViewportHeightFeedbackLoop { .. }),
                "unexpected error for {rejected_html}: {err:?}"
            );
        }
    }

    #[test]
    fn terminates_on_malformed_and_unquoted_quote_attributes() {
        for valid_html in [
            "<p title=don't>text</p>",
            "<td width=5\" class=x>cell</td>",
            "<a href=foo\"bar>baz\">x</a>",
            "<div \"a>b\" x>y</div>",
            "<div === >ok</div>",
            "<div data-x=\"a>b\" class=\"ok\">ok</div>",
        ] {
            validate_inline_request(valid_html, 760)
                .unwrap_or_else(|err| panic!("unexpected rejection for {valid_html}: {err}"));
        }

        // Still detects viewport-height units inside or after malformed/unquoted-quote tags
        // and abrupt HTML5 comments (`<!-->`, `<!--->`, `--!>`).
        for rejected_html in [
            "<p title=don't>text</p><style>body { height: 100vh; }</style>",
            "<td width=5\" style=\"height: 100vh\">cell</td>",
            "<div data-x=\"a>b\" style=\"min-height: 80dvh\">tall</div>",
            "<!--><style>body { height: 100vh; }</style><!-- -->",
            "<!---><style>body { height: 100vh; }</style><!-- -->",
            "<!-- note --!><style>body { height: 100vh; }</style><!-- -->",
        ] {
            let err = validate_inline_request(rejected_html, 760).expect_err(&format!(
                "expected viewport-height rejection for: {rejected_html}"
            ));
            assert!(
                matches!(err, PreviewError::ViewportHeightFeedbackLoop { .. }),
                "unexpected error for {rejected_html}: {err:?}"
            );
        }
    }

    #[test]
    fn resolves_default_multi_viewport_labels_and_rejects_invalid_configs() {
        let default = resolve_viewports(vec![], PreviewAppearance::Light).unwrap();
        assert_eq!(
            default,
            vec![PreviewViewportSpec {
                label: "desktop".to_owned(),
                width: DEFAULT_VIEWPORT_WIDTH_PX,
                appearance: PreviewAppearance::Light,
            }]
        );

        let dark_default = resolve_viewports(vec![], PreviewAppearance::Dark).unwrap();
        assert_eq!(dark_default[0].label, "desktop-dark");
        assert_eq!(dark_default[0].appearance, PreviewAppearance::Dark);

        let multi = resolve_viewports(
            vec![
                PreviewViewportInput {
                    label: None,
                    width: 760,
                    appearance: Some(PreviewAppearance::Light),
                },
                PreviewViewportInput {
                    label: None,
                    width: 390,
                    appearance: Some(PreviewAppearance::Dark),
                },
                PreviewViewportInput {
                    label: Some("  Wide   Card  ".to_owned()),
                    width: 1200,
                    appearance: None,
                },
            ],
            PreviewAppearance::Light,
        )
        .unwrap();
        assert_eq!(multi[0].label, "desktop-light");
        assert_eq!(multi[1].label, "390px-dark");
        assert_eq!(multi[2].label, "Wide Card");
        assert_eq!(multi[2].appearance, PreviewAppearance::Light);

        // Duplicate explicit labels (case-insensitive) are rejected.
        assert!(matches!(
            resolve_viewports(
                vec![
                    PreviewViewportInput {
                        label: Some("Phone".to_owned()),
                        width: 390,
                        appearance: Some(PreviewAppearance::Light),
                    },
                    PreviewViewportInput {
                        label: Some("phone".to_owned()),
                        width: 390,
                        appearance: Some(PreviewAppearance::Dark),
                    },
                ],
                PreviewAppearance::Light,
            ),
            Err(PreviewError::InvalidInput(_))
        ));

        // Exceeding max viewport count is rejected.
        let too_many: Vec<_> = (0..=MAX_PREVIEW_VIEWPORTS)
            .map(|_| PreviewViewportInput {
                label: None,
                width: 760,
                appearance: None,
            })
            .collect();
        assert!(matches!(
            resolve_viewports(too_many, PreviewAppearance::Light),
            Err(PreviewError::InvalidInput(_))
        ));

        // Out-of-range width inside multi-viewport list is rejected.
        assert!(matches!(
            resolve_viewports(
                vec![
                    PreviewViewportInput {
                        label: None,
                        width: 760,
                        appearance: None,
                    },
                    PreviewViewportInput {
                        label: None,
                        width: 239,
                        appearance: None,
                    },
                ],
                PreviewAppearance::Light,
            ),
            Err(PreviewError::InvalidInput(_))
        ));
    }

    #[test]
    fn detects_shaman_ready_only_in_executable_script_code() {
        for expected_true in [
            "<script>shaman.ready();</script>",
            "<script>window.shaman?.ready();</script>",
            "<script>if (globalThis.shaman && shaman.ready) { setTimeout(() => shaman.ready(), 50); }</script>",
            "<script>shaman['ready']()</script>",
            "<script>shaman?.[\"ready\"]()</script>",
            "<script>/* 🚀 */ window.shaman /* note */ .ready()</script>",
        ] {
            assert!(
                document_references_shaman_ready(expected_true),
                "expected shaman.ready detection for: {expected_true}"
            );
        }

        for expected_false in [
            "<p>Call shaman.ready() when your chart finishes.</p>",
            "<!-- <script>shaman.ready()</script> --><div>ok</div>",
            "<script>// shaman.ready()\nconsole.log('shaman.ready()');</script>",
            "<script>/* shaman.ready() */ const ok = window.shaman?.isPreview; document.fonts.ready.then(() => {});</script>",
            "<script>const s = '→🚀'; console.log(s);</script>",
            "<div title=\"unclosed→\"",
        ] {
            assert!(
                !document_references_shaman_ready(expected_false),
                "unexpected shaman.ready detection for: {expected_false}"
            );
        }
    }
}
