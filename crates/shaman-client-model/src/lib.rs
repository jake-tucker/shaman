//! The model both Clients draw from, cut at what a terminal owns (ADR-0084):
//! it takes events and commands and returns transitions and readings, in its
//! own types, and a Client draws what a reading answers in its own way. It
//! names no cell, no key press and no colour, no async runtime, and nothing
//! that finds or starts a Server.
//!
//! What has moved here so far: the listing of Sessions; the plan of a
//! Transcript with its units, their keys and each one's disclosure; the
//! command catalog, with the keys that reach each command in the model's own
//! chord; the things bound to spans of a draft's text; and completion
//! filtering with the matching it ranks by.

pub mod chord;
pub mod commands;
pub mod completion;
pub mod figures;
pub mod listing;
pub mod matching;
pub mod metrics;
pub mod text_binding;
pub mod transcript;
