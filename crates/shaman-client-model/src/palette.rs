//! The Command Palette's state, matcher, and row projection (ADR-0084, spec E11).
//!
//! The palette and the composer's `/` list are two surfaces over one command
//! catalog and one matcher ([`crate::matching::fuzzy_score`]). With nothing
//! typed the five groups stand in order under small headers the list keys pass
//! over, and dimmed rows keep their place. With a query there are no headers
//! and rows are ordered by score: commands that can act, then dimmed listed
//! commands, then matches exclusive to the other client, last and dimmed.

use shaman_protocol::ClientKind;

use crate::{
    client::{
        AvailabilityContext, ClientModel, CommandAvailability, PaneVisibility, operates_sessions,
    },
    commands::{
        CommandGroup, SemanticCommandDescriptor, SemanticCommandId, catalog::TERMINAL_LISTINGS,
        descriptor, listed_commands,
    },
    keys::FocusedSurface,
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
    /// A listed command, or a command from the other client matching a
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
    /// Whether this row is a TUI-only command on desktop, shown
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

    /// Both clients search the same catalog. Entries exclusive to the
    /// other client only appear on a match, after all the local entries.
    pub fn palette_rows(
        &self,
        query: &str,
        ctx: &AvailabilityContext<'_>,
        panes: PaneVisibility,
    ) -> Vec<PaletteRow> {
        self.palette_rows_with_focus(query, ctx, panes, self.focused_surface())
    }

    /// In a terminal a visible column takes focus before it can be hidden.
    /// Search its current title, including when the palette covers that focus.
    pub fn palette_rows_with_focus(
        &self,
        query: &str,
        ctx: &AvailabilityContext<'_>,
        panes: PaneVisibility,
        focus: FocusedSurface,
    ) -> Vec<PaletteRow> {
        let trimmed = query.trim();
        let slash_query = trimmed
            .strip_prefix('/')
            .filter(|rest| !rest.is_empty())
            .unwrap_or(trimmed);
        let entries = listed_commands()
            .filter_map(|cmd| Some((cmd, cmd.group()?)))
            .chain(TERMINAL_LISTINGS.iter().filter_map(|&(id, group)| {
                let cmd = descriptor(id);
                (ctx.client == ClientKind::Tui || cmd.only == Some(ClientKind::Tui))
                    .then_some((cmd, group))
            }));
        let mut groups = CommandGroup::ALL.map(|_| Vec::new());
        let mut matched = Vec::new();
        for (command, group) in entries {
            let id = command.id;
            if id == SemanticCommandId::CommandPaletteOpen || !command.offered_on(ctx.platform) {
                continue;
            }
            let foreign = !command.offered_to(ctx.client);
            if foreign && trimmed.is_empty() {
                continue;
            }
            let title = match (ctx.client, id) {
                (ClientKind::Tui, SemanticCommandId::SidebarToggle)
                    if panes.sidebar_shown && focus != FocusedSurface::Sidebar =>
                {
                    "Focus sidebar"
                }
                (ClientKind::Tui, SemanticCommandId::AsideToggle)
                    if panes.aside_shown
                        && focus != FocusedSurface::Aside
                        && (self.open().route().is_some() || self.provisional().is_some()) =>
                {
                    "Focus aside"
                }
                _ => self.command_title(id, ctx.client, panes),
            };
            let row = || PaletteCommand {
                id,
                title,
                description: self.command_description(id),
                availability: self.palette_availability(id, ctx),
                tui_only: foreign && ctx.client == ClientKind::Desktop,
            };
            if trimmed.is_empty() {
                let index = CommandGroup::ALL
                    .iter()
                    .position(|g| *g == group)
                    .expect("catalog group");
                groups[index].push(PaletteRow::Command(row()));
            } else if let Some(score) = palette_score(trimmed, slash_query, command, title) {
                let cmd = row();
                let tier = if foreign {
                    2
                } else {
                    u8::from(cmd.is_dimmed())
                };
                matched.push((tier, score, PaletteRow::Command(cmd)));
            }
        }
        if trimmed.is_empty() {
            let mut rows = Vec::new();
            for (group, commands) in CommandGroup::ALL.into_iter().zip(groups) {
                if !commands.is_empty() {
                    rows.push(PaletteRow::Header(group));
                    rows.extend(commands);
                }
            }
            return rows;
        }
        matched.sort_by_key(|(tier, score, _)| (*tier, *score));
        matched.into_iter().map(|(_, _, row)| row).collect()
    }

    /// Keep the terminal's read-only subagent view intact. A pending
    /// intervention belongs to the child itself and remains answerable there.
    fn palette_availability(
        &self,
        id: SemanticCommandId,
        ctx: &AvailabilityContext<'_>,
    ) -> CommandAvailability {
        let availability = self.command_availability(id, ctx);
        if ctx.client != ClientKind::Tui || !availability.is_available() {
            return availability;
        }
        if self.is_subagent_session()
            && operates_sessions(id)
            && !matches!(
                id,
                SemanticCommandId::ApprovalOpen | SemanticCommandId::QuestionnaireOpen
            )
        {
            return CommandAvailability::Unavailable(
                "This command is unavailable in a subagent session".to_owned(),
            );
        }
        if self.selection_update_pending()
            && matches!(
                id,
                SemanticCommandId::SessionNew
                    | SemanticCommandId::SessionSidekick
                    | SemanticCommandId::SessionList
            )
        {
            return CommandAvailability::Unavailable(
                "Wait for the agent selection to finish changing".to_owned(),
            );
        }
        availability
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
