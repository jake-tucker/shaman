//! The model both Clients draw from, cut at what a terminal owns (ADR-0084):
//! it takes events and commands and returns transitions and readings, in its
//! own types, and a Client draws what a reading answers in its own way. It
//! names no cell, no key press and no colour, no async runtime, and nothing
//! that finds or starts a Server.
//!
//! What has moved here so far: the listing of Sessions, and the plan of a
//! Transcript with its units, their keys and each one's disclosure.

pub mod listing;
pub mod transcript;
