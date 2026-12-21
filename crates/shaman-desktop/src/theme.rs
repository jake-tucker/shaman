//! The theme the window is drawn in, built in one place.
//!
//! The app has one [`Theme`], Rune's neutral kit, with a light [`Form`] and a dark one. `appearance.mode` pins a form or
//! has the window follow the OS's ([`form`]). Each time the view runs, [`styles`] builds what it draws in, [`Styles`],
//! from the theme and the form: Rune's kit whole, the syntax theme and Markdown style the Transcript takes, and the
//! roles Rune lacks. Views read Rune's role names off it (`kit.c.text_muted`, `kit.c.layer_01`, `kit.c.warning.icon`)
//! and build no kit and no colour of their own: this is the one module that does, and a test over the crate's source
//! holds every other file to it. Taking a theme's colour at an alpha is not building one.
//!
//! Nothing here follows the OS's accent colour, which Rune reads on macOS alone: the same test holds every file to
//! that, and the view gives Rune the kit's focus ring in place of the one Rune draws in the accent. The test is
//! `tests/source.rs`, whose doc names the ways of building a colour it knows.

use rune::{Color, oklch};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{Kit, MarkdownStyle, StateColors};
use shaman_client_model::pull_request_work::PullRequestLook;
use shaman_client_model::status::StatusRole;
use shaman_client_model::transcript::RunColour;
use shaman_protocol::{AppearanceMode, SettingsDiagnosticSeverity};

/// A form of a theme: light or dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    Light,
    Dark,
}

impl Form {
    /// The dark form where `dark`, as Rune says the OS's appearance is.
    pub(crate) fn of_dark(dark: bool) -> Form {
        if dark { Form::Dark } else { Form::Light }
    }

    pub(crate) fn is_dark(self) -> bool {
        self == Form::Dark
    }

    /// The other form.
    #[cfg(test)]
    pub(crate) fn other(self) -> Form {
        match self {
            Form::Light => Form::Dark,
            Form::Dark => Form::Light,
        }
    }
}

/// A theme: the kit each of its two forms builds. A later theme is another pair.
#[derive(Clone, Copy)]
pub(crate) struct Theme {
    /// The theme's own name, which tells it from every other: what a drawing kept by the theme it was drawn in is kept
    /// by.
    name: &'static str,
    kit: fn(Form) -> Kit,
}

impl Theme {
    /// The app's one theme, Rune's neutral kit.
    pub(crate) const NEUTRAL: Theme = Theme {
        name: "neutral",
        kit: |form| Kit::neutral(form.is_dark()),
    };

    /// What tells this theme from another, for a drawing kept by the theme it was drawn in.
    pub(crate) fn identity(self) -> &'static str {
        self.name
    }
}

/// What a view draws in: a theme in one form.
pub(crate) struct Styles {
    /// Rune's kit, whole: its palette's roles, its type and the rest, which Rune's components take as they are.
    pub(crate) kit: Kit,
    /// The colours of code, a diff's lines among them, derived from the kit.
    pub(crate) syntax: SyntaxTheme,
    /// How a Message's Markdown is drawn, derived from the kit.
    pub(crate) markdown: MarkdownStyle,
    /// How a Reasoning block's Markdown is drawn: the same typography, subdued to `text_muted`.
    pub(crate) reasoning_markdown: MarkdownStyle,
    /// How release notes' Markdown is drawn in the split update sheet: body typography with tightened headings and
    /// spacing so each release's version heading remains dominant.
    pub(crate) release_notes_markdown: MarkdownStyle,
    /// How release notes' Markdown is drawn in the compact band popover: small typography and tighter spacing.
    pub(crate) release_notes_compact_markdown: MarkdownStyle,
    /// The 16 ANSI colours a Command's output names, derived from the kit.
    pub(crate) ansi: Ansi,
    /// Chart series, token-mix, and heatmap colours derived from the kit for the Metrics view.
    pub(crate) charts: ChartPalette,
}

/// What a view draws in, built from `theme` in `form`: the one function that builds it, run each time the view runs,
/// since Rune keeps no kit for a view and its colours depend on how the window blends.
pub(crate) fn styles(theme: Theme, form: Form) -> Styles {
    let kit = (theme.kit)(form);
    Styles {
        syntax: SyntaxTheme::from_kit(&kit),
        markdown: MarkdownStyle::from_kit(&kit),
        reasoning_markdown: reasoning_markdown(&kit),
        release_notes_markdown: release_notes_markdown(&kit),
        release_notes_compact_markdown: release_notes_compact_markdown(&kit),
        ansi: Ansi::of(&kit),
        charts: ChartPalette::of(&kit),
        kit,
    }
}

/// Subdued Markdown style for inline Reasoning blocks: body typography with all text, links, and
/// code drained to `text_muted` so Reasoning never competes with the answer it led to.
fn reasoning_markdown(kit: &Kit) -> MarkdownStyle {
    let muted = kit.c.text_muted;
    MarkdownStyle::from_kit(kit)
        .text(muted)
        .muted(muted)
        .link(muted)
        .inline_code_text(muted)
        .code_block_text(muted)
        .plain_code_text(muted)
        .syntax_highlight(false)
}

/// Typography and spacing parameters for a release-notes Markdown surface.
struct ReleaseNotesMetrics {
    body_line_height: f32,
    headings: [(f32, f32); 3],
    heading_margins: [(f32, f32); 3],
    paragraph_bottom: f32,
    code_margin: (f32, f32),
    list: (f32, f32),
}

fn release_notes_markdown_with(
    kit: &Kit,
    base_body: rune::TextStyle,
    metrics: ReleaseNotesMetrics,
) -> MarkdownStyle {
    let body = rune::TextStyle {
        line_height: kit.text_size(metrics.body_line_height),
        ..base_body
    };
    let heading = |(size, lh)| rune::TextStyle {
        size: kit.text_size(size),
        weight: 600.0,
        line_height: kit.text_size(lh),
        ..body
    };
    MarkdownStyle::from_kit(kit)
        .body_font(body)
        .heading_font(1, heading(metrics.headings[0]))
        .heading_font(2, heading(metrics.headings[1]))
        .heading_font(3, heading(metrics.headings[2]))
        .heading_color(kit.c.text_muted)
        .heading_margin(
            1,
            metrics.heading_margins[0].0,
            metrics.heading_margins[0].1,
        )
        .heading_margin(
            2,
            metrics.heading_margins[1].0,
            metrics.heading_margins[1].1,
        )
        .heading_margin(
            3,
            metrics.heading_margins[2].0,
            metrics.heading_margins[2].1,
        )
        .paragraph_margin(0.0, metrics.paragraph_bottom)
        .code_margin(metrics.code_margin.0, metrics.code_margin.1)
        .list(metrics.list.0, metrics.list.1)
}

/// Tightened Markdown style for the split update sheet so `###` section headings stay subordinate to each release's
/// `vX.Y.Z` heading.
fn release_notes_markdown(kit: &Kit) -> MarkdownStyle {
    release_notes_markdown_with(
        kit,
        kit.ty.body,
        ReleaseNotesMetrics {
            body_line_height: 20.0,
            headings: [(14.0, 20.0), (13.0, 19.0), (12.0, 18.0)],
            heading_margins: [(10.0, 4.0), (10.0, 4.0), (8.0, 4.0)],
            paragraph_bottom: 6.0,
            code_margin: (6.0, 8.0),
            list: (20.0, 3.0),
        },
    )
}

/// Compact Markdown style for the `380 pt` wide band popover's release notes preview.
fn release_notes_compact_markdown(kit: &Kit) -> MarkdownStyle {
    release_notes_markdown_with(
        kit,
        kit.ty.small,
        ReleaseNotesMetrics {
            body_line_height: 17.5,
            headings: [(12.0, 16.0), (11.5, 16.0), (11.0, 15.0)],
            heading_margins: [(8.0, 3.0), (8.0, 3.0), (6.0, 3.0)],
            paragraph_bottom: 5.0,
            code_margin: (5.0, 6.0),
            list: (16.0, 2.0),
        },
    )
}

/// The form the window paints in: the one `pinned`, or, where none is (under "system", and before any Settings have
/// arrived where the window opened pinned to none), the OS's, which `system` reads only then.
pub(crate) fn form(pinned: Option<Form>, system: impl FnOnce() -> Form) -> Form {
    pinned.unwrap_or_else(system)
}

/// The form `mode` pins, where it pins one: what the native frame is forced into. "system", and no Settings yet, pin
/// none, so nothing is forced.
pub(crate) fn pinned(mode: Option<AppearanceMode>) -> Option<Form> {
    match mode? {
        AppearanceMode::System => None,
        AppearanceMode::Light => Some(Form::Light),
        AppearanceMode::Dark => Some(Form::Dark),
    }
}

/// The 16 ANSI colours, by their numbers: black, red, green, yellow, blue, magenta, cyan and white, then the bright
/// eight.
///
/// None is picked by hand. They are derived from the kit, as Rune derives its syntax colours
/// (`SyntaxTheme::from_kit`): six fixed hues at one lightness a step from the text's, the bright six a step further
/// from the background and more vivid, and four greys from partway between the background and the text out to the
/// text. Each is then floored by contrast: where it would not read against a surface a Command's output may stand on,
/// it moves away from the background, past the text's own lightness where it must, toward the end of the lightness
/// range (white in a dark form, black in a light one) until it does. The greys move together, in order and at least
/// [`GREY_STEP`] apart. So any theme's colours read without its choosing them, wherever some lightness reads against
/// both its surfaces; where none does, each colour stands at that end of the range, which reads best of all there is,
/// and the greys meet there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Ansi([Color; 16]);

/// The hues of red, green, yellow, blue, magenta and cyan, in OKLCH degrees.
const HUES: [f32; 6] = [25.0, 145.0, 95.0, 255.0, 330.0, 195.0];

/// How much further from the background a bright colour stands than its plain one, in OKLab lightness.
const BRIGHT_STEP: f32 = 0.06;

/// How much more chroma a bright colour has than its plain one.
const BRIGHT_CHROMA: f32 = 0.04;

/// Where each grey is derived, from the background (0) to the text (1), in OKLab lightness: nearest the background
/// first. In a dark form that is black, bright black, white and bright white; a light form runs them the other way,
/// so black is always the darkest.
const GREYS: [f32; 4] = [0.6, 0.7, 0.88, 1.0];

/// The least OKLab lightness between one grey and the next, so the four stay told apart however far they are pushed.
const GREY_STEP: f32 = 0.04;

/// The contrast an ANSI colour holds against each surface: WCAG 2.2's 4.5 to 1 for text (success criterion 1.4.3, level
/// AA), with room for the rounding to 8 bits a display is given.
const ANSI_CONTRAST: f32 = 4.6;

impl Ansi {
    /// The colours of `kit`. Where the Transcript stands a Command's output is not yet decided, so they read against
    /// both the window's fill and the fill Rune gives a code block (`layer_01`).
    fn of(kit: &Kit) -> Ansi {
        let surfaces = [kit.c.bg_base, kit.c.layer_01];
        let reads = |colour: Color| {
            surfaces
                .iter()
                .all(|surface| contrast(colour, *surface) >= ANSI_CONTRAST)
        };
        let text = kit.c.text_base.to_oklab()[0];
        let background = kit.c.bg_base.to_oklab()[0];
        // Rune's own lightness for syntax colours, from the text's.
        let (lightness, chroma) = if kit.dark {
            ((text - 0.16).clamp(0.62, 0.84), 0.1)
        } else {
            ((text + 0.3).clamp(0.38, 0.52), 0.12)
        };
        // The end of the lightness range away from the background, and which way it lies.
        let (far_end, away) = if text >= background {
            (1.0, 1.0)
        } else {
            (0.0, -1.0)
        };
        // The first lightness from `from` toward the far end at which `paint` reads, or the far end where none does.
        let first_reading = |from: f32, paint: &dyn Fn(f32) -> Color| {
            let from = from.clamp(0.0, 1.0);
            if reads(paint(from)) {
                return from;
            }
            if !reads(paint(far_end)) {
                return far_end;
            }
            let (mut short, mut reaching) = (from, far_end);
            for _ in 0..24 {
                let mid = (short + reaching) / 2.0;
                if reads(paint(mid)) {
                    reaching = mid;
                } else {
                    short = mid;
                }
            }
            reaching
        };
        let painted = |chroma: f32, hue: f32| move |l: f32| oklch(l, chroma, hue);
        let mut plain = [Color::BLACK; 6];
        let mut bright = [Color::BLACK; 6];
        for (n, hue) in HUES.into_iter().enumerate() {
            let at = first_reading(lightness, &painted(chroma, hue));
            plain[n] = painted(chroma, hue)(at);
            let vivid = painted(chroma + BRIGHT_CHROMA, hue);
            bright[n] = vivid(first_reading(at + away * BRIGHT_STEP, &vivid));
        }
        // The greys keep their spacing out from the first that reads, at least a step apart, short of the far end.
        let grey = |l: f32| oklch(l, 0.0, 0.0);
        let derived = GREYS.map(|g| background + (text - background) * g);
        let first = first_reading(derived[0], &grey);
        let span = ((derived[3] - first) * away).max(3.0 * GREY_STEP);
        let greys = GREYS.map(|g| {
            let out = span * (g - GREYS[0]) / (GREYS[3] - GREYS[0]);
            grey((first + away * out).clamp(0.0, 1.0))
        });
        let [black, bright_black, white, bright_white] = if away > 0.0 {
            greys
        } else {
            let [a, b, c, d] = greys;
            [d, c, b, a]
        };
        let mut colours = [black; 16];
        colours[1..7].copy_from_slice(&plain);
        colours[7] = white;
        colours[8] = bright_black;
        colours[9..15].copy_from_slice(&bright);
        colours[15] = bright_white;
        Ansi(colours)
    }

    /// The colour numbered `number`, 0 to 15.
    pub(crate) fn color(&self, number: u8) -> Color {
        self.0[usize::from(number)]
    }

    /// The colour a run of a Command's output names, as a terminal paints it: one of the 16 by its number from these,
    /// and so the first 16 a terminal indexes; the rest of the 256 from the cube and the ramp of greys every terminal
    /// shares; and one given outright as given. Only the 16 are the theme's.
    pub(crate) fn painted(&self, colour: RunColour) -> Color {
        match colour {
            RunColour::Ansi(number) | RunColour::Indexed(number @ 0..16) => self.color(number % 16),
            RunColour::Indexed(index @ 16..232) => {
                // The 6 by 6 by 6 cube, each step's level as xterm gives it.
                let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
                let at = index - 16;
                srgb(level(at / 36), level(at / 6 % 6), level(at % 6))
            }
            RunColour::Indexed(index) => {
                let grey = 8 + 10 * (index - 232);
                srgb(grey, grey, grey)
            }
            RunColour::Rgb(red, green, blue) => srgb(red, green, blue),
        }
    }
}

/// A colour given in 8-bit sRGB, as a terminal names one.
fn srgb(red: u8, green: u8, blue: u8) -> Color {
    let linear = |channel: u8| rune::color::srgb_decode(f32::from(channel) / 255.0);
    Color {
        r: linear(red),
        g: linear(green),
        b: linear(blue),
        a: 1.0,
    }
}

/// The colour a status role is painted in, as an icon or a mark shows it: the kit's own for each.
pub(crate) fn role(kit: &Kit, role: StatusRole) -> Color {
    role_tone(kit, role).icon
}

/// [`role`]'s colour for a mark only a few points across, which stands on its own: thin strokes are drawn fainter than
/// their ink, so it contrasts as text does with every fill one may stand on.
pub(crate) fn mark(kit: &Kit, status: StatusRole) -> Color {
    let fills = badge_fills(kit);
    away_until(kit, role(kit, status), |ink| {
        fills
            .into_iter()
            .all(|fill| contrast(ink, fill) >= ANSI_CONTRAST)
    })
}

/// The colour a tracker gives a label, six hex digits, where `hex` is one: a dot's alone, beside the label's name in the
/// kit's own ink, since whoever named it may have chosen any.
pub(crate) fn label_dot(hex: &str) -> Option<Color> {
    let digits = u32::from_str_radix(hex, 16)
        .ok()
        .filter(|_| hex.len() == 6)?;
    let [_, red, green, blue] = digits.to_be_bytes();
    Some(srgb(red, green, blue))
}

/// The palette tone a status role paints a box in: its fill, border, ink and icon.
pub(crate) fn role_tone(kit: &Kit, role: StatusRole) -> &StateColors {
    let c = &kit.c;
    match role {
        StatusRole::Info => &c.info,
        StatusRole::Warning => &c.warning,
        StatusRole::Error => &c.danger,
        StatusRole::Success => &c.success,
    }
}

/// The palette tone for a Config Document diagnostic severity, shared by settings rail dots and inline row strips.
pub(crate) fn diagnostic_tone(kit: &Kit, severity: SettingsDiagnosticSeverity) -> &StateColors {
    let c = &kit.c;
    match severity {
        SettingsDiagnosticSeverity::Warning => &c.warning,
        SettingsDiagnosticSeverity::AtNextStart => &c.info,
        SettingsDiagnosticSeverity::Error => &c.danger,
    }
}

/// Chart colours derived from the kit's form for the desktop Metrics view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ChartPalette {
    /// Six primary series hues (cobalt, emerald, amber, violet, rose, sky).
    pub(crate) series: [Color; 6],
    /// Reserved muted slate hue for Shaman's own errands.
    pub(crate) errands: Color,
    /// Muted fallback hue for folded "Other" slices.
    pub(crate) other: Color,
    /// Four token-mix segments: `[fresh input, cache reads, cache writes, output]`.
    pub(crate) token_mix: [Color; 4],
    /// Five weekday × hour heatmap intensities: index 0 is empty, 1..=4 ascend to peak.
    pub(crate) heatmap: [Color; 5],
}

impl ChartPalette {
    fn of(kit: &Kit) -> Self {
        let (l, c) = if kit.dark { (0.71, 0.13) } else { (0.55, 0.14) };
        let series = [
            oklch(l, c, 252.0),        // cobalt blue
            oklch(l + 0.01, c, 158.0), // emerald teal
            oklch(l + 0.03, c, 78.0),  // warm amber
            oklch(l - 0.01, c, 302.0), // soft violet
            oklch(l - 0.01, c, 18.0),  // coral rose
            oklch(l + 0.02, c, 206.0), // cyan sky
        ];
        let errands = if kit.dark {
            oklch(0.60, 0.03, 260.0)
        } else {
            oklch(0.56, 0.03, 260.0)
        };
        let other = kit.c.text_faint;
        let token_mix = [
            series[0], // fresh input: cobalt
            series[1], // cache reads: emerald
            series[2], // cache writes: amber
            series[3], // output: violet
        ];
        let heatmap = if kit.dark {
            [
                kit.c.layer_02,
                oklch(0.36, 0.06, 252.0),
                oklch(0.49, 0.10, 252.0),
                oklch(0.62, 0.13, 252.0),
                oklch(0.75, 0.14, 245.0),
            ]
        } else {
            [
                kit.c.layer_02,
                oklch(0.87, 0.04, 252.0),
                oklch(0.74, 0.09, 252.0),
                oklch(0.60, 0.13, 252.0),
                oklch(0.47, 0.15, 250.0),
            ]
        };
        Self {
            series,
            errands,
            other,
            token_mix,
            heatmap,
        }
    }

    pub(crate) fn series_color(&self, index: usize) -> Color {
        self.series[index % self.series.len()]
    }
}

/// The ink a pull request's number and mark are drawn in, by how it stands: green open, grey a draft, violet merged
/// and red closed. Each reads as text against every fill a row of the Sidebar, the band and a card may stand on, and
/// against the tint of its own a badge is filled with there ([`PullRequestInks::TINT`]): where the kit's own colour
/// would not, it stands as far from the background as it must.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PullRequestInks {
    open: Color,
    draft: Color,
    merged: Color,
    closed: Color,
}

impl PullRequestInks {
    /// How much of its own ink a badge is filled with.
    pub(crate) const TINT: f32 = 0.11;

    /// Where the merged ink is derived from: the violet of [`ChartPalette`]'s, in OKLCH.
    const VIOLET: (f32, f32) = (0.14, 292.0);

    pub(crate) fn of(kit: &Kit) -> PullRequestInks {
        let c = &kit.c;
        let lightness = if kit.dark { 0.75 } else { 0.52 };
        let (chroma, hue) = Self::VIOLET;
        PullRequestInks {
            open: legible(kit, c.success.icon),
            draft: legible(kit, c.text_muted),
            merged: legible(kit, oklch(lightness, chroma, hue)),
            closed: legible(kit, c.danger.icon),
        }
    }

    pub(crate) fn look(&self, look: PullRequestLook) -> Color {
        match look {
            PullRequestLook::Open => self.open,
            PullRequestLook::Merged => self.merged,
            PullRequestLook::Closed => self.closed,
            PullRequestLook::Draft | PullRequestLook::Unknown => self.draft,
        }
    }
}

/// `ink`, moved away from the background until it reads as text on each fill the kit lays, plain and tinted by the ink
/// itself.
fn legible(kit: &Kit, ink: Color) -> Color {
    let fills = badge_fills(kit);
    away_until(kit, ink, |ink| {
        fills.into_iter().all(|fill| {
            contrast(ink, fill) >= ANSI_CONTRAST
                && contrast(ink, tinted(fill, ink, PullRequestInks::TINT)) >= ANSI_CONTRAST
        })
    })
}

/// How far the edge of a control that nothing else shows stands from what is under it: the 3:1 WCAG 2.2 asks (1.4.11),
/// and a little for what the screen rounds it to.
const EDGE_CONTRAST: f32 = 3.1;

/// The edge of a control with nothing in it, such as a choice not taken: seen against every fill one may stand on.
pub(crate) fn control_edge(kit: &Kit) -> Color {
    let under = kit.c.layer_01;
    let edge = kit.c.border_strong;
    let fills = badge_fills(kit);
    away_until(kit, tinted(under, edge, edge.a), |edge| {
        fills
            .into_iter()
            .all(|fill| contrast(edge, fill) >= EDGE_CONTRAST)
    })
}

/// `kit` as a checkbox is drawn with it: the box of one not ticked is nothing but its edge ([`control_edge`]).
pub(crate) fn checkbox_kit(kit: &Kit) -> Kit {
    let mut kit = kit.clone();
    kit.c.border_weak = control_edge(&kit);
    kit
}

/// `ink`, or where that does not read, the nearest to it away from the background that does.
fn away_until(kit: &Kit, ink: Color, reads: impl Fn(Color) -> bool) -> Color {
    if reads(ink) {
        return ink;
    }
    let [lightness, a, b, _] = ink.to_oklab();
    let (chroma, hue) = (a.hypot(b), b.atan2(a).to_degrees());
    let far = if kit.dark { 1.0 } else { 0.0 };
    let at = |part: f32| oklch(lightness + (far - lightness) * part, chroma, hue);
    let (mut short, mut reaching) = (0.0, 1.0);
    for _ in 0..16 {
        let middle = (short + reaching) / 2.0;
        if reads(at(middle)) {
            reaching = middle;
        } else {
            short = middle;
        }
    }
    at(reaching)
}

/// Every fill a badge may stand on, as a window shows it: the two the window lays whole, and on each the kit's veils that
/// mark a row, one chosen among them.
fn badge_fills(kit: &Kit) -> [Color; 6] {
    let c = &kit.c;
    let laid = |under: Color, veil: Color| tinted(under, veil, veil.a);
    [
        c.bg_base,
        c.layer_01,
        laid(c.bg_base, c.layer_02),
        laid(c.bg_base, c.layer_03),
        laid(c.layer_01, c.layer_02),
        laid(c.layer_01, c.layer_03),
    ]
}

/// `fill` with `part` of `ink` laid over it, as a window blends them: by what each channel is encoded as.
fn tinted(fill: Color, ink: Color, part: f32) -> Color {
    let blend = |under: f32, over: f32| {
        let encoded = |channel: f32| channel.clamp(0.0, 1.0).powf(1.0 / 2.2);
        (encoded(under) * (1.0 - part) + encoded(over) * part).powf(2.2)
    };
    Color {
        r: blend(fill.r, ink.r),
        g: blend(fill.g, ink.g),
        b: blend(fill.b, ink.b),
        a: 1.0,
    }
}

/// The contrast between two colours as WCAG 2.2 defines it, of their relative luminance.
fn contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (a.luminance(), b.luminance());
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// A derived kit for the network map's `NodeGraph` so built-in midpoint labels sit on an opaque
/// backing over wires while staying inside the active theme.
pub(crate) fn network_map_kit(kit: &Kit) -> Kit {
    let mut graph_kit = kit.clone();
    graph_kit.c.layer_02 = kit.c.bg_base;
    graph_kit.c.border_strong = kit.c.text_faint;
    graph_kit.c.border_muted = kit.c.text_faint.alpha(0.4);
    graph_kit.c.text_muted = kit.c.text_base;
    graph_kit
}

/// Four white modules on every edge, with whole pixels per module at native scale.
pub(crate) fn invite_pixels(invite: &str) -> Option<(f32, rune::Pixels)> {
    let code = shaman_invite::qr::encode_qr(invite).ok()?;
    let width = code.width();
    let modules = width + 8;
    let scale = (320 / modules).max(2);
    let side = modules * scale;
    let mut bytes = Vec::with_capacity(side * side * 4);
    for y in 0..side {
        for x in 0..side {
            let inside = 4..4 + width;
            let ink = inside.contains(&(x / scale))
                && inside.contains(&(y / scale))
                && code[(x / scale - 4, y / scale - 4)].select(true, false);
            let value = if ink { 0 } else { 255 };
            bytes.extend_from_slice(&[value, value, value, 255]);
        }
    }
    Some((
        side as f32,
        rune::Pixels::from_rgba(side as u32, side as u32, bytes),
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use rune::color::hex;
    use rune::{Runtime, SystemAccent};
    use rune_kit::PaletteSeed;

    use super::*;
    use crate::testing::{Opening, element, pose};
    use crate::window::Window;

    /// A kit from Rune's three seeds, each form's background and text as `light` and `dark` give them, with an orange
    /// accent.
    fn seeded(form: Form, light: [&str; 2], dark: [&str; 2]) -> Kit {
        let [bg, fg] = match form {
            Form::Light => light,
            Form::Dark => dark,
        }
        .map(|h| hex(h).unwrap());
        Kit::from_palette(PaletteSeed {
            bg,
            fg,
            accent: hex("#ff7a00").unwrap(),
        })
    }

    /// A second theme, which exists only in tests: three odd colours, its light form a pale lime under a deep purple
    /// and its dark form the other way about, with an orange accent. So the seam carries two themes.
    pub(crate) const ODD: Theme = Theme {
        name: "odd",
        kit: |form| seeded(form, ["#d4ff3a", "#3b0a57"], ["#3b0a57", "#d4ff3a"]),
    };

    /// Themes whose text only just reads, which hold the ANSI rule where it has least room: Solarized's two pairs,
    /// greys at the edge of reading, and a dusk of cream and slate.
    const SOLARIZED: Theme = Theme {
        name: "solarized",
        kit: |form| seeded(form, ["#fdf6e3", "#657b83"], ["#002b36", "#839496"]),
    };
    const EDGE_GREYS: Theme = Theme {
        name: "edge-greys",
        kit: |form| seeded(form, ["#ffffff", "#6a6a6a"], ["#202020", "#909090"]),
    };
    const DUSK: Theme = Theme {
        name: "dusk",
        kit: |form| seeded(form, ["#decfb4", "#494f67"], ["#494f67", "#decfb4"]),
    };

    /// Every theme the tests know, by name: a theme added here is held by every test that takes them all.
    const THEMES: [(&str, Theme); 5] = [
        ("neutral", Theme::NEUTRAL),
        ("odd", ODD),
        ("solarized", SOLARIZED),
        ("edge greys", EDGE_GREYS),
        ("dusk", DUSK),
    ];

    const FORMS: [Form; 2] = [Form::Light, Form::Dark];

    pub(crate) fn decode_invite(pixels: &rune::Pixels) -> String {
        let (w, h, bytes) = pixels.to_rgba().unwrap();
        let mut image =
            rqrr::PreparedImage::prepare_from_greyscale(w as usize, h as usize, |x, y| {
                bytes[4 * (y * w as usize + x)]
            });
        let grids = image.detect_grids();
        assert_eq!(grids.len(), 1);
        grids[0].decode().unwrap().1
    }

    #[test]
    fn invite_pixels_decode_to_the_complete_copyable_text_or_report_overflow() {
        for payload in ["ABCD2345".repeat(24), "Z".repeat(1000)] {
            let invite = format!("shaman-v2-{payload}");
            let (_, pixels) = invite_pixels(&invite).unwrap();
            assert_eq!(decode_invite(&pixels), invite);
        }
        let dense = format!("shaman-v2-{}", "ABCD2345".repeat(480));
        let modules = shaman_invite::qr::encode_qr(&dense).unwrap().width();
        assert!((157..=177).contains(&modules));
        let (side, pixels) = invite_pixels(&dense).unwrap();
        assert!(side >= 2.0 * (modules + 8) as f32);
        assert_eq!(decode_invite(&pixels), dense);
        assert!(invite_pixels(&format!("shaman-v2-{}", "A".repeat(5548))).is_none());
    }

    #[test]
    fn each_theme_is_told_from_every_other() {
        let mut identities = THEMES.map(|(_, theme)| theme.identity()).to_vec();
        identities.sort_unstable();
        identities.dedup();
        assert_eq!(identities.len(), THEMES.len(), "{identities:?}");
    }

    /// The `start-failed` scene drawn in `theme`, under an OS in `form`.
    fn drawn_in(theme: Theme, form: Form) -> Runtime<Window> {
        let mut rt = Opening::new().theme(theme).os(form).open().rt;
        pose(&mut rt, "start-failed");
        rt
    }

    // ---- The second theme ----

    #[test]
    fn a_scene_drawn_in_a_second_theme_takes_its_colours() {
        for form in FORMS {
            let odd = styles(ODD, form).kit;
            let neutral = styles(Theme::NEUTRAL, form).kit;
            assert_ne!(odd.c.bg_base, neutral.c.bg_base, "the themes differ");
            assert_eq!(odd.dark, form.is_dark(), "the odd theme's {form:?} form");
            let rt = drawn_in(ODD, form);
            for (key, fill) in [("window", odd.c.bg_base), ("band", odd.c.layer_01)] {
                assert_eq!(element(&rt, key).fill, fill, "{key} in the {form:?} form");
            }
            for (key, ink) in [
                ("band-title", odd.c.text_base),
                ("failure-title", odd.c.text_base),
                ("failure-cause", odd.c.text_muted),
                ("channel", odd.c.text_faint),
            ] {
                assert_eq!(
                    element(&rt, key).text_color,
                    Some(ink),
                    "{key} in the {form:?} form"
                );
            }
            // Rune's own components take the kit the view hands them.
            let try_again = element(&rt, "try-again");
            assert_ne!(
                try_again.fill,
                element(&drawn_in(Theme::NEUTRAL, form), "try-again").fill,
                "the button takes the odd theme's contrast fill"
            );
            assert_eq!(try_again.fill, odd.c.bg_contrast);
        }
    }

    #[test]
    fn code_and_markdown_take_their_colours_from_each_themes_kit() {
        for form in FORMS {
            for (name, theme) in THEMES {
                let styles = styles(theme, form);
                assert_eq!(
                    styles.syntax,
                    SyntaxTheme::from_kit(&styles.kit),
                    "{name} {form:?}"
                );
                assert_eq!(
                    format!("{:?}", styles.markdown),
                    format!("{:?}", MarkdownStyle::from_kit(&styles.kit)),
                    "{name} {form:?}"
                );
            }
            assert_ne!(
                styles(ODD, form).syntax,
                styles(Theme::NEUTRAL, form).syntax
            );
        }
    }

    // ---- The ANSI colours ----

    /// The contrast between two colours as WCAG 2.2 defines it (`(L1 + 0.05) / (L2 + 0.05)`, of relative luminance
    /// from 8-bit sRGB), computed here from each colour as a display is given it rather than taken from Rune.
    fn contrast(a: Color, b: Color) -> f64 {
        let luminance = |c: Color| {
            let hex = c.hex();
            let channel = |at: usize| {
                let v = f64::from(u8::from_str_radix(&hex[at..at + 2], 16).unwrap()) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// WCAG 2.2's success criterion 1.4.3, Contrast (Minimum), level AA: 4.5 to 1 for text of an ordinary size, which
    /// is what a Command's output is.
    const WCAG_AA_TEXT: f64 = 4.5;

    #[test]
    fn a_pull_requests_ink_reads_on_every_fill_a_badge_may_stand_on_and_on_its_own_tint() {
        for form in [Form::Light, Form::Dark] {
            let kit = styles(Theme::NEUTRAL, form).kit;
            let inks = PullRequestInks::of(&kit);
            for look in [
                PullRequestLook::Open,
                PullRequestLook::Draft,
                PullRequestLook::Merged,
                PullRequestLook::Closed,
                PullRequestLook::Unknown,
            ] {
                let ink = inks.look(look);
                for fill in badge_fills(&kit) {
                    for under in [fill, tinted(fill, ink, PullRequestInks::TINT)] {
                        let contrast = contrast(ink, under);
                        assert!(contrast >= WCAG_AA_TEXT, "{look:?} in {form:?}: {contrast}");
                    }
                }
            }
            assert_ne!(
                inks.look(PullRequestLook::Merged),
                inks.look(PullRequestLook::Open)
            );
        }
    }

    /// What a test's window is drawn with.
    pub(crate) fn neutral_kit() -> Kit {
        styles(Theme::NEUTRAL, Form::Light).kit.clone()
    }

    #[test]
    fn a_small_mark_is_seen_on_every_fill_it_may_stand_on() {
        for form in [Form::Light, Form::Dark] {
            let kit = styles(Theme::NEUTRAL, form).kit;
            for status in [StatusRole::Warning, StatusRole::Success, StatusRole::Error] {
                for fill in badge_fills(&kit) {
                    let contrast = contrast(mark(&kit, status), fill);
                    assert!(
                        contrast >= WCAG_AA_TEXT,
                        "{status:?} in {form:?}: {contrast}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_edge_of_a_control_not_chosen_is_seen_on_every_fill_it_may_stand_on() {
        for form in [Form::Light, Form::Dark] {
            let kit = styles(Theme::NEUTRAL, form).kit;
            let edge = control_edge(&kit);
            assert_eq!(checkbox_kit(&kit).c.border_weak, edge);
            for fill in badge_fills(&kit) {
                let contrast = contrast(edge, fill);
                assert!(contrast >= 3.0, "{form:?}: {contrast}");
            }
        }
    }

    #[test]
    fn the_16_ansi_colours_read_against_each_surface_a_commands_output_may_stand_on() {
        // Where the Transcript stands a Command's output is not yet decided: the window's fill, or the fill Rune
        // gives a code block. Both are held, in both forms of every theme.
        let mut low = Vec::new();
        for (name, theme) in THEMES {
            for form in FORMS {
                let styles = styles(theme, form);
                for (surface, fill) in [
                    ("the window", styles.kit.c.bg_base),
                    ("a code block", styles.kit.c.layer_01),
                ] {
                    assert_eq!(fill.a, 1.0, "{name} {form:?}: {surface} is opaque");
                    for number in 0..16 {
                        let colour = styles.ansi.color(number);
                        assert_eq!(colour.a, 1.0, "{number} is opaque");
                        let ratio = contrast(colour, fill);
                        if ratio < WCAG_AA_TEXT {
                            low.push(format!(
                                "{name} {form:?}, {number} {} on {surface} {}: {ratio:.2}",
                                colour.hex(),
                                fill.hex()
                            ));
                        }
                    }
                }
            }
        }
        assert!(low.is_empty(), "under WCAG AA:\n{}", low.join("\n"));
    }

    #[test]
    fn the_ansi_colours_are_told_apart_and_ordered_as_a_terminal_orders_them() {
        for (name, theme) in THEMES {
            for form in FORMS {
                let ansi = styles(theme, form).ansi;
                // As a display is given them, 8 bits a channel.
                let painted = |n: u8| ansi.color(n).hex();
                let lightness = |n: u8| ansi.color(n).to_oklab()[0];
                assert!(
                    lightness(0) < lightness(8)
                        && lightness(8) < lightness(7)
                        && lightness(7) < lightness(15),
                    "{name} {form:?}: black, bright black, white and bright white grow lighter"
                );
                for a in 0..16 {
                    for b in a + 1..16 {
                        assert_ne!(
                            painted(a),
                            painted(b),
                            "{name} {form:?}: {a} and {b} are painted alike"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_run_is_painted_from_the_16_by_its_number_and_any_other_colour_as_given() {
        for (name, theme) in THEMES {
            for form in FORMS {
                let ansi = styles(theme, form).ansi;
                for number in 0..16 {
                    assert_eq!(ansi.painted(RunColour::Ansi(number)), ansi.color(number));
                    assert_eq!(
                        ansi.painted(RunColour::Indexed(number)),
                        ansi.color(number),
                        "{name} {form:?}: the first 16 a terminal indexes are the theme's"
                    );
                }
                // The rest are every terminal's, whatever the theme.
                for (colour, given) in [
                    (RunColour::Rgb(12, 34, 56), "#0c2238ff"),
                    (RunColour::Indexed(16), "#000000ff"),
                    (RunColour::Indexed(196), "#ff0000ff"),
                    (RunColour::Indexed(110), "#87afd7ff"),
                    (RunColour::Indexed(231), "#ffffffff"),
                    (RunColour::Indexed(232), "#080808ff"),
                    (RunColour::Indexed(255), "#eeeeeeff"),
                ] {
                    assert_eq!(
                        ansi.painted(colour).hex(),
                        given,
                        "{name} {form:?}: {colour:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn where_no_lightness_reads_the_colours_stand_at_the_end_of_the_range() {
        // A dark form whose surfaces are so light that even white falls short: the greys meet at white.
        let kit = seeded(Form::Dark, ["#ffffff", "#000000"], ["#767676", "#8a8a8a"]);
        assert!(kit.dark);
        let ansi = Ansi::of(&kit);
        for number in [0, 7, 8, 15] {
            assert_eq!(ansi.color(number).hex(), "#ffffffff", "{number}");
        }
    }

    // ---- The form ----

    #[test]
    fn a_pinned_form_is_painted_without_reading_the_oss() {
        for (mode, form) in [
            (AppearanceMode::Light, Form::Light),
            (AppearanceMode::Dark, Form::Dark),
        ] {
            assert_eq!(
                super::form(pinned(Some(mode)), || panic!("{mode:?} read the OS's form")),
                form
            );
            assert_eq!(pinned(Some(mode)), Some(form));
        }
    }

    #[test]
    fn system_and_no_settings_paint_the_oss_form_and_force_nothing() {
        for mode in [Some(AppearanceMode::System), None] {
            assert_eq!(pinned(mode), None, "{mode:?} forces nothing");
            for os in FORMS {
                assert_eq!(form(pinned(mode), || os), os, "{mode:?}");
            }
        }
    }

    // ---- The accent ----

    /// Every colour a drawn element takes stays as it is under an odd accent. The focus ring, which the view gives the
    /// kit's colour in place of the accent's, is held by review alone: nothing headless has focus to ring, and Rune
    /// reports no ring's colour.
    #[test]
    fn the_oss_accent_colour_is_not_followed() {
        let colours = |rt: &Runtime<Window>| {
            rt.elements()
                .into_iter()
                .map(|e| (e.path, e.fill, e.border_color, e.text_color))
                .collect::<Vec<_>>()
        };
        for form in FORMS {
            let rt = drawn_in(Theme::NEUTRAL, form);
            let mut accented = drawn_in(Theme::NEUTRAL, form);
            let odd = styles(ODD, form).kit.c.bg_accent;
            accented.set_system_accent(SystemAccent::new(odd, odd));
            accented.frame(0.0);
            assert_eq!(colours(&accented), colours(&rt), "{form:?}");
        }
    }
}
