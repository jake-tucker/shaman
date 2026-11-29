//! What an Activity printed, read into the runs each Client paints it as: a
//! Command's output, a Tool Call's result, a Status or an Error, with the
//! colours and the bold, italic and underline its terminal escapes carry, and
//! the links it named.
//!
//! The reading is the model's and the painting each Client's: a run names an
//! ANSI colour by its number, one of the 256 a terminal indexes or a colour
//! outright, and says which of its attributes it turns on or off, all against
//! the style the Client draws the text in where the output says nothing. So
//! the TUI paints a run from its Theme's ANSI colours and the desktop app from
//! the 16 its theme derives, and both read one stream of escapes alike.
//!
//! Every escape or control sequence it does not read stays invisible, as
//! [`shaman_text::ansi::AnsiScanner`] leaves it: a run holds printable text
//! alone, a tab standing as four spaces.

use shaman_text::ansi::{AnsiScanner, FragmentRole, sgr_parameter_code, sgr_parameters};

/// A colour a run of output names.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RunColour {
    /// One of the 16 ANSI colours, by its number: black, red, green, yellow,
    /// blue, magenta, cyan and white from 0, then the bright eight from 8.
    /// What a Client paints these is its theme's.
    Ansi(u8),
    /// One of the 256 colours a terminal indexes (`38;5;n`), painted as the
    /// Client paints that index: its first 16 are a terminal's ANSI colours,
    /// the rest a fixed cube and ramp of greys.
    Indexed(u8),
    /// A colour given outright (`38;2;r;g;b`), in sRGB.
    Rgb(u8, u8, u8),
}

/// How a run of output is drawn, against the style the Client draws the text
/// in where the output says nothing: a colour where it named one, and for each
/// attribute whether it turned it on (`Some(true)`), turned it off
/// (`Some(false)`, as `22` does bold even where the Client's style is bold),
/// or left it as that style has it (`None`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct RunStyle {
    pub foreground: Option<RunColour>,
    pub background: Option<RunColour>,
    pub bold: Option<bool>,
    pub dim: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    /// The foreground and background swapped.
    pub reversed: Option<bool>,
}

/// One run of output: text drawn in one style, inside one link or none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputRun {
    pub text: String,
    pub style: RunStyle,
    /// What the hyperlink (OSC 8) around it names, as the output spelled it.
    /// Whether it is safe to follow is the Client's to judge.
    pub link: Option<String>,
}

/// One line of output, as the runs it is drawn in. A line with no run is
/// blank.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OutputLine {
    pub runs: Vec<OutputRun>,
}

impl OutputLine {
    /// The line's text, every run's joined.
    pub fn text(&self) -> String {
        self.runs.iter().map(|run| run.text.as_str()).collect()
    }
}

/// `output` as the lines it is drawn in, one a line it ends or breaks. A run
/// stands for each stretch of text between two sequences the reading takes,
/// so a Client drawing each as a span of its own sees the same spans whether
/// or not a sequence changed anything. Output ending in a line break ends
/// there, with no blank line after it.
pub fn output_lines(output: &str) -> Vec<OutputLine> {
    let mut lines = Vec::new();
    let mut line = OutputLine::default();
    let mut pen = Pen::default();
    let mut link: Option<String> = None;
    let mut has_content = false;
    for fragment in AnsiScanner::default().feed(output) {
        match fragment.into_role() {
            FragmentRole::Text(text) if !text.is_empty() => {
                line.runs.push(OutputRun {
                    text,
                    style: pen.style,
                    link: link.clone(),
                });
                has_content = true;
            }
            FragmentRole::Text(_) | FragmentRole::CarriageReturn | FragmentRole::Invisible => {}
            FragmentRole::Sgr(sequence) => pen.apply(&sequence),
            FragmentRole::Hyperlink(hyperlink) => {
                link = hyperlink.target().map(ToOwned::to_owned);
            }
            FragmentRole::Tab => {
                line.runs.push(OutputRun {
                    text: "    ".to_owned(),
                    style: pen.style,
                    link: link.clone(),
                });
                has_content = true;
            }
            FragmentRole::LineBreak => {
                lines.push(std::mem::take(&mut line));
                has_content = false;
            }
        }
    }
    if has_content {
        lines.push(line);
    }
    lines
}

/// The style the output has set so far, with what `1` and `22` move with it: a
/// foreground named among the plain eight is drawn bright while bold is on, as
/// a terminal draws it.
#[derive(Clone, Copy, Debug, Default)]
struct Pen {
    style: RunStyle,
    /// The plain ANSI colour the foreground was named as, while bold may still
    /// brighten it: none once it was named any other way.
    plain: Option<u8>,
    bold: bool,
}

impl Pen {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn set_bold(&mut self) {
        self.bold = true;
        self.style.bold = Some(true);
        if let Some(number) = self.plain {
            self.style.foreground = Some(RunColour::Ansi(number + 8));
        }
    }

    fn reset_intensity(&mut self) {
        self.bold = false;
        self.style.bold = Some(false);
        self.style.dim = Some(false);
        if let Some(number) = self.plain {
            self.style.foreground = Some(RunColour::Ansi(number));
        }
    }

    fn set_plain_foreground(&mut self, number: u8) {
        self.plain = Some(number);
        self.style.foreground = Some(RunColour::Ansi(if self.bold { number + 8 } else { number }));
    }

    fn set_bright_foreground(&mut self, number: u8) {
        self.plain = None;
        self.style.foreground = Some(RunColour::Ansi(number + 8));
    }

    /// The foreground is no longer one bold brightens, whatever it is now.
    fn unpin_plain(&mut self) {
        self.plain = None;
    }

    /// Takes one SGR sequence, parameter by parameter.
    fn apply(&mut self, sequence: &str) {
        let Some(parameters) = sgr_parameters(sequence) else {
            return;
        };
        let parameters: Vec<&str> = parameters.collect();
        let mut index = 0;
        while index < parameters.len() {
            if parameters[index].contains(':') {
                if parameters[index].starts_with("38:") {
                    self.unpin_plain();
                }
                self.apply_colon_colour(parameters[index]);
                index += 1;
                continue;
            }
            let Some(parameter) = sgr_parameter_code(parameters[index]) else {
                index += 1;
                continue;
            };
            // Every arm below names a parameter in a range whose offset fits a byte.
            let offset = |from: u16| u8::try_from(parameter - from).unwrap_or_default();
            match parameter {
                0 => self.reset(),
                1 => self.set_bold(),
                2 => self.style.dim = Some(true),
                3 => self.style.italic = Some(true),
                4 => self.style.underline = Some(true),
                7 => self.style.reversed = Some(true),
                22 => self.reset_intensity(),
                23 => self.style.italic = Some(false),
                24 => self.style.underline = Some(false),
                27 => self.style.reversed = Some(false),
                30..=37 => self.set_plain_foreground(offset(30)),
                38 => {
                    self.unpin_plain();
                    let (next, colour) = extended_colour(&parameters, index);
                    if let Some(colour) = colour {
                        self.style.foreground = Some(colour);
                    }
                    index = next;
                    continue;
                }
                39 => {
                    self.unpin_plain();
                    self.style.foreground = None;
                }
                40..=47 => self.style.background = Some(RunColour::Ansi(offset(40))),
                48 => {
                    let (next, colour) = extended_colour(&parameters, index);
                    if let Some(colour) = colour {
                        self.style.background = Some(colour);
                    }
                    index = next;
                    continue;
                }
                49 => self.style.background = None,
                90..=97 => self.set_bright_foreground(offset(90)),
                100..=107 => self.style.background = Some(RunColour::Ansi(offset(100) + 8)),
                _ => {}
            }
            index += 1;
        }
    }

    /// Takes a colour named with colons in one parameter (`38:5:n`, `38:2::r:g:b`).
    fn apply_colon_colour(&mut self, parameter: &str) {
        let parameters: Vec<Option<u16>> = parameter
            .split(':')
            .map(|parameter| {
                if parameter.is_empty() {
                    None
                } else {
                    parameter.parse().ok()
                }
            })
            .collect();
        let [Some(target @ (38 | 48)), Some(kind), values @ ..] = parameters.as_slice() else {
            return;
        };
        let byte = |value: Option<u16>| value.and_then(|value| u8::try_from(value).ok());
        let colour = match kind {
            5 => byte(values.first().copied().flatten()).map(RunColour::Indexed),
            2 => {
                // With a colour space named first, the three after it.
                let rgb = if values.len() >= 4 {
                    &values[1..]
                } else {
                    values
                };
                match (
                    byte(rgb.first().copied().flatten()),
                    byte(rgb.get(1).copied().flatten()),
                    byte(rgb.get(2).copied().flatten()),
                ) {
                    (Some(red), Some(green), Some(blue)) => Some(RunColour::Rgb(red, green, blue)),
                    _ => None,
                }
            }
            _ => None,
        };
        match (*target, colour) {
            (38, Some(colour)) => self.style.foreground = Some(colour),
            (48, Some(colour)) => self.style.background = Some(colour),
            _ => {}
        }
    }
}

/// The colour `38` or `48` at `index` names in the parameters after it
/// (`5;n`, `2;r;g;b`), if it names one, and where the parameters after it
/// begin.
fn extended_colour(parameters: &[&str], index: usize) -> (usize, Option<RunColour>) {
    let byte = |at: usize| {
        parameters
            .get(at)
            .and_then(|parameter| parameter.parse::<u8>().ok())
    };
    match parameters
        .get(index + 1)
        .and_then(|parameter| sgr_parameter_code(parameter))
    {
        Some(5) => {
            let colour = parameters
                .get(index + 2)
                .and_then(|parameter| sgr_parameter_code(parameter))
                .and_then(|value| u8::try_from(value).ok())
                .map(RunColour::Indexed);
            ((index + 3).min(parameters.len()), colour)
        }
        Some(2) => {
            let colour = match (byte(index + 2), byte(index + 3), byte(index + 4)) {
                (Some(red), Some(green), Some(blue)) => Some(RunColour::Rgb(red, green, blue)),
                _ => None,
            };
            ((index + 5).min(parameters.len()), colour)
        }
        Some(_) => ((index + 2).min(parameters.len()), None),
        None => (index + 1, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(edit: impl FnOnce(&mut RunStyle)) -> RunStyle {
        let mut style = RunStyle::default();
        edit(&mut style);
        style
    }

    fn runs(output: &str) -> Vec<(String, RunStyle)> {
        output_lines(output)
            .into_iter()
            .flat_map(|line| line.runs)
            .map(|run| (run.text, run.style))
            .collect()
    }

    #[test]
    fn plain_text_is_one_line_a_line_and_output_ending_in_a_break_ends_there() {
        let lines = output_lines("one\ntwo\n\nfour\n");
        let texts: Vec<String> = lines.iter().map(OutputLine::text).collect();
        assert_eq!(texts, ["one", "two", "", "four"]);
        assert!(lines[2].runs.is_empty(), "a blank line holds no run");
        assert!(output_lines("").is_empty());
        assert_eq!(output_lines("\n").len(), 1);
    }

    #[test]
    fn a_colour_is_named_by_its_number_and_a_given_one_as_given() {
        assert_eq!(
            runs(
                "\x1b[31;44mnormal\x1b[91;104mbright\x1b[38;5;208mindexed\x1b[38;2;1;2;3mrgb\x1b[39;49mplain"
            ),
            [
                (
                    "normal".to_owned(),
                    style(|s| {
                        s.foreground = Some(RunColour::Ansi(1));
                        s.background = Some(RunColour::Ansi(4));
                    })
                ),
                (
                    "bright".to_owned(),
                    style(|s| {
                        s.foreground = Some(RunColour::Ansi(9));
                        s.background = Some(RunColour::Ansi(12));
                    })
                ),
                (
                    "indexed".to_owned(),
                    style(|s| {
                        s.foreground = Some(RunColour::Indexed(208));
                        s.background = Some(RunColour::Ansi(12));
                    })
                ),
                (
                    "rgb".to_owned(),
                    style(|s| {
                        s.foreground = Some(RunColour::Rgb(1, 2, 3));
                        s.background = Some(RunColour::Ansi(12));
                    })
                ),
                ("plain".to_owned(), RunStyle::default()),
            ]
        );
        assert_eq!(
            runs("\x1b[38:2::4:5:6mcolon\x1b[48:5:17mback"),
            [
                (
                    "colon".to_owned(),
                    style(|s| s.foreground = Some(RunColour::Rgb(4, 5, 6)))
                ),
                (
                    "back".to_owned(),
                    style(|s| {
                        s.foreground = Some(RunColour::Rgb(4, 5, 6));
                        s.background = Some(RunColour::Indexed(17));
                    })
                ),
            ]
        );
    }

    #[test]
    fn bold_brightens_only_a_plain_foreground_and_twenty_two_turns_bold_and_dim_off() {
        let red = |number| Some(RunColour::Ansi(number));
        assert_eq!(
            runs(concat!(
                "\x1b[1;31ma ",
                "\x1b[22mb ",
                "\x1b[1mc ",
                "\x1b[22;91md\x1b[22m e ",
                "\x1b[0;1;41mf"
            )),
            [
                (
                    "a ".to_owned(),
                    style(|s| {
                        s.bold = Some(true);
                        s.foreground = red(9);
                    })
                ),
                (
                    "b ".to_owned(),
                    style(|s| {
                        s.bold = Some(false);
                        s.dim = Some(false);
                        s.foreground = red(1);
                    })
                ),
                (
                    "c ".to_owned(),
                    style(|s| {
                        s.bold = Some(true);
                        s.dim = Some(false);
                        s.foreground = red(9);
                    })
                ),
                (
                    "d".to_owned(),
                    style(|s| {
                        s.bold = Some(false);
                        s.dim = Some(false);
                        s.foreground = red(9);
                    })
                ),
                (
                    " e ".to_owned(),
                    style(|s| {
                        s.bold = Some(false);
                        s.dim = Some(false);
                        s.foreground = red(9);
                    })
                ),
                (
                    "f".to_owned(),
                    style(|s| {
                        s.bold = Some(true);
                        s.background = red(1);
                    })
                ),
            ]
        );
        // A colour named outright is not brightened, though the plain one it replaced would have been.
        assert_eq!(
            runs("\x1b[31;38;5;300;1mkept")[0].1.foreground,
            Some(RunColour::Ansi(1)),
            "a colour that could not be read leaves the one before it, which bold no longer brightens"
        );
    }

    #[test]
    fn attributes_turn_on_and_off_and_a_reset_leaves_the_clients_style() {
        assert_eq!(
            runs("\x1b[2;3;4;7mon\x1b[23;24;27moff\x1b[mreset"),
            [
                (
                    "on".to_owned(),
                    style(|s| {
                        s.dim = Some(true);
                        s.italic = Some(true);
                        s.underline = Some(true);
                        s.reversed = Some(true);
                    })
                ),
                (
                    "off".to_owned(),
                    style(|s| {
                        s.dim = Some(true);
                        s.italic = Some(false);
                        s.underline = Some(false);
                        s.reversed = Some(false);
                    })
                ),
                ("reset".to_owned(), RunStyle::default()),
            ]
        );
    }

    #[test]
    fn a_link_and_a_tab_are_runs_and_what_is_not_read_is_left_out() {
        let lines = output_lines(
            "\x1b]8;;https://example.com\x07a link\x1b]8;;\x07\ttab\r\x1b[2Kcut \x1b[1;4",
        );
        assert_eq!(lines.len(), 1);
        let runs = &lines[0].runs;
        assert_eq!(runs[0].text, "a link");
        assert_eq!(runs[0].link.as_deref(), Some("https://example.com"));
        assert_eq!(runs[1].text, "    ");
        assert_eq!(runs[1].link, None);
        assert_eq!(lines[0].text(), "a link    tabcut ");
    }
}
