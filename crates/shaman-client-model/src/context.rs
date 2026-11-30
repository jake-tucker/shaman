//! Context Breakdown state and row projection shared by the TUI and the desktop
//! app (ADR-0084): read once as the surface opens and not again, dividing
//! context occupancy by source, up to five items per source plus `"N more"`,
//! then what is reserved and free (or unoccupied), or explaining when the
//! Provider cannot attribute its context beside the Session's Context Fill.

use shaman_protocol::{
    ContextBreakdown, ContextFill, ContextItem, ContextSource, SessionReference,
};

use crate::figures::compact_count;
use crate::remotes::RemoteRenames;

/// How many of a source's items are named before the rest are summed into one row.
pub const NAMED_ITEMS: usize = 5;

/// What the Context Breakdown says while awaiting the Provider's answer.
pub const READING_TEXT: &str = "Asking the provider what fills this session's context…";

/// Why a Session's Provider gave no Context Breakdown, as the surface explains it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextBreakdownRefusal {
    /// The Provider attributes none of its context.
    Unsupported,
    /// The request failed, for the reason given.
    Failed(String),
}

/// One row of a breakdown, already reduced to the text it shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextRow {
    /// The occupancy the breakdown divides, against its window where known.
    Fill(String),
    Blank,
    /// A source's share, with its percentage of the window where known.
    Part {
        label: String,
        tokens: String,
        share: Option<String>,
    },
    /// An item of the source above.
    Item {
        label: String,
        tokens: String,
    },
    /// The window held back, left free, or merely not occupied.
    Capacity {
        label: &'static str,
        tokens: String,
        share: String,
    },
}

/// What the Context Breakdown surface shows right now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextBreakdownView<'a> {
    Reading,
    Rows(Vec<ContextRow>),
    Unsupported {
        provider: Option<&'a str>,
        fill: Option<String>,
    },
    Failed(&'a str),
}

/// What the surface says when a Provider does not attribute its context.
pub fn unsupported_sentence(provider: Option<&str>) -> String {
    let provider = provider.unwrap_or("This session's provider");
    format!("{provider} does not say what fills its context.")
}

/// Model state of the Context Breakdown dialog/overlay, generic over the
/// request identifier type `Id` (a `uuid::Uuid` in both Clients).
#[derive(Clone, Debug)]
pub struct ContextBreakdownDialog<Id> {
    state: DialogState<Id>,
    /// Which Session this breakdown was opened on, if known.
    session: Option<SessionReference>,
    /// The Session's own Context Fill when the reader asked: what a Provider
    /// that attributes none of it still reports.
    fill: Option<ContextFill>,
    /// The display name of the Provider asked, where the Client knows it.
    provider: Option<String>,
}

impl<Id> Default for ContextBreakdownDialog<Id> {
    fn default() -> Self {
        Self {
            state: DialogState::Closed,
            session: None,
            fill: None,
            provider: None,
        }
    }
}

#[derive(Clone, Debug)]
enum DialogState<Id> {
    Closed,
    Reading { request_id: Id },
    Read(ContextBreakdown),
    Refused(ContextBreakdownRefusal),
}

impl<Id: Copy + Eq> ContextBreakdownDialog<Id> {
    /// Opens the surface awaiting `request_id` for `session`.
    pub fn open(
        &mut self,
        session: Option<SessionReference>,
        request_id: Id,
        fill: Option<ContextFill>,
        provider: Option<String>,
    ) {
        self.state = DialogState::Reading { request_id };
        self.session = session;
        self.fill = fill;
        self.provider = provider;
    }

    pub fn close(&mut self) {
        self.state = DialogState::Closed;
        self.session = None;
    }

    pub fn is_open(&self) -> bool {
        !matches!(self.state, DialogState::Closed)
    }

    /// The Session this dialog was opened on, while open.
    pub fn session(&self) -> Option<&SessionReference> {
        self.is_open().then_some(self.session.as_ref()).flatten()
    }

    /// Re-keys the tracked Session origin when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Some(session) = &mut self.session {
            renames.apply_reference(session);
        }
    }

    /// Takes the Provider's answer, unless the reader has since closed the
    /// surface or asked again. Once answered, later answers are ignored.
    pub fn receive(
        &mut self,
        request_id: Id,
        result: Result<ContextBreakdown, ContextBreakdownRefusal>,
    ) -> bool {
        if !matches!(self.state, DialogState::Reading { request_id: asked } if asked == request_id)
        {
            return false;
        }
        self.state = match result {
            Ok(breakdown) => DialogState::Read(breakdown),
            Err(refusal) => DialogState::Refused(refusal),
        };
        true
    }

    /// What the surface shows right now.
    pub fn view(&self) -> ContextBreakdownView<'_> {
        match &self.state {
            DialogState::Closed | DialogState::Reading { .. } => ContextBreakdownView::Reading,
            DialogState::Read(breakdown) => ContextBreakdownView::Rows(rows(breakdown)),
            DialogState::Refused(ContextBreakdownRefusal::Unsupported) => {
                ContextBreakdownView::Unsupported {
                    provider: self.provider.as_deref(),
                    fill: self.fill.map(|fill| fill_text(fill, fill.capacity_tokens)),
                }
            }
            DialogState::Refused(ContextBreakdownRefusal::Failed(message)) => {
                ContextBreakdownView::Failed(message)
            }
        }
    }
}

/// The breakdown's rows. Shares are only of the window the breakdown itself
/// names: the Session's own Context Fill may have been measured under another
/// Model by the time the answer arrives, so it is never borrowed.
pub fn rows(breakdown: &ContextBreakdown) -> Vec<ContextRow> {
    let capacity = window(breakdown.fill.capacity_tokens);
    let mut rows = vec![
        ContextRow::Fill(fill_text(breakdown.fill, capacity)),
        ContextRow::Blank,
    ];
    for part in breakdown.parts.iter().filter(|part| part.tokens > 0) {
        rows.push(ContextRow::Part {
            label: source_label(&part.source).to_owned(),
            tokens: compact_count(part.tokens),
            share: capacity.map(|capacity| share(part.tokens, capacity)),
        });
        rows.extend(item_rows(&part.items));
    }
    if let Some(capacity) = capacity {
        rows.push(ContextRow::Blank);
        let unoccupied = capacity.saturating_sub(breakdown.fill.occupied_tokens);
        // What is free is what neither fills nor is held back, so it is known
        // only where the reserve is; otherwise the remainder is only said to
        // be unoccupied, since some of it may be held back.
        match breakdown.reserved_tokens {
            Some(reserved) => {
                if reserved > 0 {
                    rows.push(ContextRow::Capacity {
                        label: "Reserved",
                        tokens: compact_count(reserved),
                        share: share(reserved, capacity),
                    });
                }
                let free = unoccupied.saturating_sub(reserved);
                rows.push(ContextRow::Capacity {
                    label: "Free",
                    tokens: compact_count(free),
                    share: share(free, capacity),
                });
            }
            None => rows.push(ContextRow::Capacity {
                label: "Unoccupied",
                tokens: compact_count(unoccupied),
                share: share(unoccupied, capacity),
            }),
        }
    }
    rows
}

fn item_rows(items: &[ContextItem]) -> Vec<ContextRow> {
    let mut items = items
        .iter()
        .filter(|item| item.tokens > 0)
        .collect::<Vec<_>>();
    items.sort_by_key(|item| std::cmp::Reverse(item.tokens));
    let rest = items.split_off(items.len().min(NAMED_ITEMS));
    let mut rows = items
        .into_iter()
        .map(|item| ContextRow::Item {
            label: item.label.clone(),
            tokens: compact_count(item.tokens),
        })
        .collect::<Vec<_>>();
    if !rest.is_empty() {
        rows.push(ContextRow::Item {
            label: format!("{} more", rest.len()),
            tokens: compact_count(rest.iter().map(|item| item.tokens).sum()),
        });
    }
    rows
}

fn source_label(source: &ContextSource) -> &str {
    match source {
        ContextSource::SystemPrompt => "System prompt",
        ContextSource::SystemTools => "System tools",
        ContextSource::McpTools => "MCP tools",
        ContextSource::Instructions => "Instructions",
        ContextSource::Skills => "Skills",
        ContextSource::Agents => "Agents",
        ContextSource::Messages => "Messages",
        ContextSource::Other { label } => label,
        ContextSource::Unknown => "Other",
    }
}

/// A window to measure against: zero is no window at all.
fn window(capacity: Option<u64>) -> Option<u64> {
    capacity.filter(|capacity| *capacity > 0)
}

pub fn fill_text(fill: ContextFill, capacity: Option<u64>) -> String {
    let occupied = compact_count(fill.occupied_tokens);
    match window(capacity) {
        Some(capacity) => format!(
            "{occupied} of {} tokens ({})",
            compact_count(capacity),
            share(fill.occupied_tokens, capacity)
        ),
        None => format!("{occupied} tokens"),
    }
}

/// `tokens` as a whole-number percentage of `capacity`, rounding halves up
/// as the footer's Context Fill does, except that a share too small to round
/// to one percent still reads as more than nothing.
fn share(tokens: u64, capacity: u64) -> String {
    let rounded = (u128::from(tokens) * 100 + u128::from(capacity) / 2) / u128::from(capacity);
    if rounded == 0 && tokens > 0 {
        "<1%".to_owned()
    } else {
        format!("{rounded}%")
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{ContextPart, Outlook, SessionId};

    use super::*;

    #[test]
    fn rows_show_total_sources_top_five_items_plus_remainder_and_capacity() {
        let breakdown = ContextBreakdown {
            fill: ContextFill {
                occupied_tokens: 50_000,
                capacity_tokens: Some(200_000),
            },
            parts: vec![
                ContextPart {
                    source: ContextSource::SystemPrompt,
                    tokens: 500,
                    items: Vec::new(),
                },
                ContextPart {
                    source: ContextSource::Instructions,
                    tokens: 12_000,
                    items: vec![
                        ContextItem {
                            label: "zero.md".to_owned(),
                            tokens: 0,
                        },
                        ContextItem {
                            label: "a.md".to_owned(),
                            tokens: 1_000,
                        },
                        ContextItem {
                            label: "b.md".to_owned(),
                            tokens: 4_000,
                        },
                        ContextItem {
                            label: "c.md".to_owned(),
                            tokens: 2_500,
                        },
                        ContextItem {
                            label: "d.md".to_owned(),
                            tokens: 1_500,
                        },
                        ContextItem {
                            label: "e.md".to_owned(),
                            tokens: 1_200,
                        },
                        ContextItem {
                            label: "f.md".to_owned(),
                            tokens: 900,
                        },
                        ContextItem {
                            label: "g.md".to_owned(),
                            tokens: 900,
                        },
                    ],
                },
                ContextPart {
                    source: ContextSource::Messages,
                    tokens: 0,
                    items: Vec::new(),
                },
            ],
            reserved_tokens: Some(30_000),
        };
        let rows = rows(&breakdown);
        assert_eq!(
            rows,
            vec![
                ContextRow::Fill("50K of 200K tokens (25%)".to_owned()),
                ContextRow::Blank,
                ContextRow::Part {
                    label: "System prompt".to_owned(),
                    tokens: "500".to_owned(),
                    share: Some("<1%".to_owned()),
                },
                ContextRow::Part {
                    label: "Instructions".to_owned(),
                    tokens: "12K".to_owned(),
                    share: Some("6%".to_owned()),
                },
                ContextRow::Item {
                    label: "b.md".to_owned(),
                    tokens: "4K".to_owned(),
                },
                ContextRow::Item {
                    label: "c.md".to_owned(),
                    tokens: "2.5K".to_owned(),
                },
                ContextRow::Item {
                    label: "d.md".to_owned(),
                    tokens: "1.5K".to_owned(),
                },
                ContextRow::Item {
                    label: "e.md".to_owned(),
                    tokens: "1.2K".to_owned(),
                },
                ContextRow::Item {
                    label: "a.md".to_owned(),
                    tokens: "1K".to_owned(),
                },
                ContextRow::Item {
                    label: "2 more".to_owned(),
                    tokens: "1.8K".to_owned(),
                },
                ContextRow::Blank,
                ContextRow::Capacity {
                    label: "Reserved",
                    tokens: "30K".to_owned(),
                    share: "15%".to_owned(),
                },
                ContextRow::Capacity {
                    label: "Free",
                    tokens: "120K".to_owned(),
                    share: "60%".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn rows_without_reserve_show_unoccupied() {
        let breakdown = ContextBreakdown {
            fill: ContextFill {
                occupied_tokens: 40_000,
                capacity_tokens: Some(100_000),
            },
            parts: vec![],
            reserved_tokens: None,
        };
        assert_eq!(
            rows(&breakdown),
            vec![
                ContextRow::Fill("40K of 100K tokens (40%)".to_owned()),
                ContextRow::Blank,
                ContextRow::Blank,
                ContextRow::Capacity {
                    label: "Unoccupied",
                    tokens: "60K".to_owned(),
                    share: "60%".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn dialog_ignores_stale_and_duplicate_answers_and_shows_unsupported_with_fill() {
        let session = SessionReference::new(Outlook::Local, SessionId::new());
        let mut dialog = ContextBreakdownDialog::<u64>::default();
        dialog.open(
            Some(session.clone()),
            1,
            Some(ContextFill {
                occupied_tokens: 18_400,
                capacity_tokens: Some(128_000),
            }),
            Some("Codex".to_owned()),
        );
        assert!(dialog.is_open());
        assert_eq!(dialog.session(), Some(&session));
        assert_eq!(dialog.view(), ContextBreakdownView::Reading);

        // Stale request id is ignored.
        assert!(!dialog.receive(99, Err(ContextBreakdownRefusal::Failed("stale".to_owned()))));
        assert_eq!(dialog.view(), ContextBreakdownView::Reading);

        // Matching answer lands.
        assert!(dialog.receive(1, Err(ContextBreakdownRefusal::Unsupported)));
        assert_eq!(
            dialog.view(),
            ContextBreakdownView::Unsupported {
                provider: Some("Codex"),
                fill: Some("18.4K of 128K tokens (14%)".to_owned()),
            }
        );
        assert_eq!(
            unsupported_sentence(Some("Codex")),
            "Codex does not say what fills its context."
        );
        assert_eq!(
            unsupported_sentence(None),
            "This session's provider does not say what fills its context."
        );

        // Once answered, another answer for the same id is ignored.
        assert!(!dialog.receive(1, Err(ContextBreakdownRefusal::Failed("late".to_owned()))));
        assert!(matches!(
            dialog.view(),
            ContextBreakdownView::Unsupported { .. }
        ));
    }
}
