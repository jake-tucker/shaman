//! How an Agent's Message is read as CommonMark wherever Shaman reads one:
//! the TUI drawing it, and the Server finding the pictures it names
//! (ADR-0086), so the two find the same images and links.

use pulldown_cmark::Options;

/// The extensions a Message is read under.
pub(crate) fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
}
