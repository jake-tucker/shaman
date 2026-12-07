//! The Command Palette's state, matcher, and row projection (ADR-0084, spec E11).
//!
//! The palette and the composer's `/` list are two surfaces over one command
//! catalog and one matcher ([`crate::matching::fuzzy_score`]). With nothing
//! typed the five groups stand in order under small headers the list keys pass
//! over, and dimmed rows keep their place. With a query there are no headers
//! and rows are ordered by score: commands that can act, then dimmed listed
//! commands, then any matching TUI-only command, last and dimmed.

use shaman_protocol::ClientKind;

use crate::{
    client::{AvailabilityContext, ClientModel, CommandAvailability, PaneVisibility},
    commands::{
        CommandGroup, SemanticCommandDescriptor, SemanticCommandId, descriptor, listed_commands,
        tui_slash_commands,
    },
    matching::fuzzy_score,
};

#[cfg(test)]
mod tests;

/// One row drawn in the Command Palette: either a non-selectable group header
/// (shown while the query is empty) or a command row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaletteRow {
    /// A small group heading the list keys pass over.
    Header(CommandGroup),
    /// A listed command, or one of the six TUI-only commands matching a
    /// non-empty query.
    Command(PaletteCommand),
}

/// One command row in the Command Palette.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaletteCommand {
    pub id: SemanticCommandId,
    /// The command's display title as things stand (resolving toggle titles
    /// and desktop-specific titles).
    pub title: &'static str,
    /// What the command says of itself as things stand: `/update` what the
    /// updater stands at, and every other its catalog words.
    pub description: std::borrow::Cow<'static, str>,
    /// Whether the command can act right now, or why it cannot in one sentence.
    pub availability: CommandAvailability,
    /// Whether this row is one of the six TUI-only Slash Commands, shown
    /// only on a non-empty match, last and dimmed, reading `"in the terminal"`
    /// where a key would be.
    pub tui_only: bool,
}

impl PaletteCommand {
    /// Whether this row is dimmed (cannot act right now).
    pub const fn is_dimmed(&self) -> bool {
        !self.availability.is_available()
    }

    /// The refusal sentence when dimmed, or `None` when the command can act.
    pub fn reason(&self) -> Option<&str> {
        self.availability.reason()
    }
}

/// The Command Palette's open state, search query, and highlighted command.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandPalette {
    open: bool,
    query: String,
    selected: Option<SemanticCommandId>,
}

impl CommandPalette {
    /// Whether the Command Palette is currently open.
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// The current search query.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The currently highlighted command, if any has been picked or moved to;
    /// when `None` (or no longer present in the current rows), the first
    /// command row is active.
    pub const fn selected(&self) -> Option<SemanticCommandId> {
        self.selected
    }

    /// Opens the palette with an empty query and the first command highlighted.
    pub fn open(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected = None;
    }

    /// Closes the palette and clears its query and highlight.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected = None;
    }

    /// Replaces the search query from a toolkit's text field, resetting the
    /// highlight to the top match whenever the query changes.
    pub fn set_query(&mut self, query: &str) {
        if self.query == query {
            return;
        }
        self.query.clear();
        self.query.push_str(query);
        self.selected = None;
    }

    /// Highlights `id` directly (for example when the pointer hovers its row).
    pub fn select(&mut self, id: SemanticCommandId) {
        self.selected = Some(id);
    }
}

impl ClientModel {
    /// What `id` says of itself as things stand: `/update` what this
    /// machine's updater stands at, where it has a release to name, and every
    /// command its catalog words, wherever a Client lists it.
    pub fn command_description(&self, id: SemanticCommandId) -> std::borrow::Cow<'static, str> {
        match id {
            SemanticCommandId::UpdateOpen => self.update().command_description().map_or(
                std::borrow::Cow::Borrowed(descriptor(id).description),
                std::borrow::Cow::Owned,
            ),
            _ => std::borrow::Cow::Borrowed(descriptor(id).description),
        }
    }

    /// The Command Palette's state.
    pub const fn command_palette(&self) -> &CommandPalette {
        &self.command_palette
    }

    /// The Command Palette's state, to drive.
    pub fn command_palette_mut(&mut self) -> &mut CommandPalette {
        &mut self.command_palette
    }

    /// The rows the Command Palette presents for `query` under `ctx` and
    /// `panes`:
    /// - Empty (or whitespace-only) query: the five groups in order under
    ///   small headers, listing every listed command offered to `ctx.client`
    ///   except [`SemanticCommandId::CommandPaletteOpen`] (the palette never
    ///   lists itself), with dimmed commands kept in place and no TUI-only
    ///   commands.
    /// - Non-empty query: no headers, ordered by [`fuzzy_score`] across title,
    ///   slash name, and aliases: enabled listed commands first, then dimmed
    ///   listed commands, then matching TUI-only Slash Commands (on desktop).
    pub fn palette_rows(
        &self,
        query: &str,
        ctx: &AvailabilityContext<'_>,
        panes: PaneVisibility,
    ) -> Vec<PaletteRow> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            let mut rows = Vec::new();
            for group in CommandGroup::ALL {
                let mut group_commands = listed_commands()
                    .filter(|command| {
                        command.group() == Some(group)
                            && command.id != SemanticCommandId::CommandPaletteOpen
                            && command.offered_to_on(ctx.client, ctx.platform)
                    })
                    .peekable();
                if group_commands.peek().is_none() {
                    continue;
                }
                rows.push(PaletteRow::Header(group));
                for command in group_commands {
                    rows.push(PaletteRow::Command(PaletteCommand {
                        id: command.id,
                        title: self.command_title(command.id, ctx.client, panes),
                        description: self.command_description(command.id),
                        availability: self.command_availability(command.id, ctx),
                        tui_only: false,
                    }));
                }
            }
            return rows;
        }

        let slash_query = trimmed
            .strip_prefix('/')
            .filter(|rest| !rest.is_empty())
            .unwrap_or(trimmed);
        let mut matched: Vec<(u8, usize, usize, PaletteCommand)> = Vec::new();

        for (order, command) in listed_commands().enumerate() {
            if command.id == SemanticCommandId::CommandPaletteOpen
                || !command.offered_to_on(ctx.client, ctx.platform)
            {
                continue;
            }
            let title = self.command_title(command.id, ctx.client, panes);
            let Some(score) = palette_score(trimmed, slash_query, command, title) else {
                continue;
            };
            let availability = self.command_availability(command.id, ctx);
            let tier = if availability.is_available() { 0 } else { 1 };
            matched.push((
                tier,
                score,
                order,
                PaletteCommand {
                    id: command.id,
                    title,
                    description: self.command_description(command.id),
                    availability,
                    tui_only: false,
                },
            ));
        }

        if ctx.client == ClientKind::Desktop {
            for (order, command) in tui_slash_commands().enumerate() {
                if !command.offered_on(ctx.platform) {
                    continue;
                }
                let title = command.title;
                let Some(score) = palette_score(trimmed, slash_query, command, title) else {
                    continue;
                };
                let availability = self.command_availability(command.id, ctx);
                matched.push((
                    2,
                    score,
                    order,
                    PaletteCommand {
                        id: command.id,
                        title,
                        description: self.command_description(command.id),
                        availability,
                        tui_only: true,
                    },
                ));
            }
        }

        matched.sort_unstable_by_key(|(tier, score, order, _)| (*tier, *score, *order));
        matched
            .into_iter()
            .map(|(_, _, _, command)| PaletteRow::Command(command))
            .collect()
    }

    /// The rows for the Command Palette's current query.
    pub fn command_palette_rows(
        &self,
        ctx: &AvailabilityContext<'_>,
        panes: PaneVisibility,
    ) -> Vec<PaletteRow> {
        self.palette_rows(self.command_palette.query(), ctx, panes)
    }

    /// The command currently highlighted among `rows` (falling back to the first
    /// command row when none is selected or the previous selection left the
    /// list). Headers are never active.
    pub fn active_palette_command(&self, rows: &[PaletteRow]) -> Option<SemanticCommandId> {
        let mut first = None;
        for row in rows {
            let PaletteRow::Command(command) = row else {
                continue;
            };
            if first.is_none() {
                first = Some(command.id);
            }
            if self.command_palette.selected == Some(command.id) {
                return Some(command.id);
            }
        }
        first
    }

    /// Moves the Command Palette's highlight by `delta` command rows, passing
    /// over group headers and wrapping at either end, and reaching dimmed rows
    /// just like enabled ones.
    pub fn move_palette_selection(&mut self, rows: &[PaletteRow], delta: isize) -> bool {
        let commands: Vec<SemanticCommandId> = rows
            .iter()
            .filter_map(|row| match row {
                PaletteRow::Header(_) => None,
                PaletteRow::Command(command) => Some(command.id),
            })
            .collect();
        if commands.is_empty() {
            self.command_palette.selected = None;
            return false;
        }
        let current = self
            .command_palette
            .selected
            .and_then(|selected| commands.iter().position(|&id| id == selected))
            .unwrap_or(0);
        let len = commands.len() as isize;
        let next = (current as isize + delta).rem_euclid(len) as usize;
        self.command_palette.selected = Some(commands[next]);
        true
    }

    /// Pages the Command Palette's highlight by `delta` command rows, passing
    /// over group headers and clamping at the first or last command row.
    pub fn page_palette_selection(&mut self, rows: &[PaletteRow], delta: isize) -> bool {
        let commands: Vec<SemanticCommandId> = rows
            .iter()
            .filter_map(|row| match row {
                PaletteRow::Header(_) => None,
                PaletteRow::Command(command) => Some(command.id),
            })
            .collect();
        if commands.is_empty() {
            self.command_palette.selected = None;
            return false;
        }
        let current = self
            .command_palette
            .selected
            .and_then(|selected| commands.iter().position(|&id| id == selected))
            .unwrap_or(0);
        let max_index = (commands.len() - 1) as isize;
        let next = (current as isize + delta).clamp(0, max_index) as usize;
        self.command_palette.selected = Some(commands[next]);
        true
    }
}

/// How well `command` matches `query` (and `slash_query`, with an optional
/// leading `/` stripped) in the Command Palette: lowest [`fuzzy_score`] across
/// its displayed title, slash name, slash aliases, palette search aliases, and
/// base catalog title (where that differs from the displayed title).
fn palette_score(
    query: &str,
    slash_query: &str,
    command: &SemanticCommandDescriptor,
    active_title: &str,
) -> Option<usize> {
    let mut best = fuzzy_score(query, active_title);
    if let Some(slash) = command.slash {
        best = min_score(best, fuzzy_score(slash_query, slash.name).map(|s| s + 5));
        for alias in slash.aliases {
            best = min_score(best, fuzzy_score(slash_query, alias).map(|s| s + 10));
        }
    }
    if let Some(listed) = command.listed {
        for alias in listed.search_aliases {
            best = min_score(best, fuzzy_score(slash_query, alias).map(|s| s + 10));
        }
    }
    if command.title != active_title {
        best = min_score(best, fuzzy_score(query, command.title).map(|s| s + 15));
    }
    best
}

fn min_score(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}
