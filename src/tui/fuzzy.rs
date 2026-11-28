//! The matching a picker narrows its rows by, which is the model's.
//!
//! It is not the only matching Shaman does: the Command completion ranks its
//! candidates with the model's `fuzzy_score`, and the Sidebar asks the
//! stricter question of whether a Title plainly carries the query. This is
//! the loose one the pickers share.

pub(super) use shaman_client_model::matching::fuzzy_matches;
