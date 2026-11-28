//! What a command of the Usage Metrics view chooses among: a range, a
//! measure, a tab and a panel. The catalog names each, since a command
//! carries its choice; what the view makes of a choice, its words, its
//! figures and where it stands, is the drawing Client's.

/// The span of time a Usage Metrics view covers, ending with the present.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum MetricsRange {
    /// Today's local hours, a bucket each.
    Today,
    /// Today and the 6 local days before it, a bucket each.
    SevenDays,
    /// Today and the 29 local days before it, a bucket each.
    #[default]
    ThirtyDays,
    /// This calendar month and the 11 before it, a bucket each.
    Year,
    /// Every calendar month since the earliest timed work's, gathered into
    /// quarters and then into years past as many months as the view shows.
    AllTime,
}

impl MetricsRange {
    /// Every range, in the order the range bar lists them and `1`–`5` and
    /// `[`/`]` step through them.
    pub const ALL: [Self; 5] = [
        Self::Today,
        Self::SevenDays,
        Self::ThirtyDays,
        Self::Year,
        Self::AllTime,
    ];
}

/// What the y-axis measures. Every report carries them all, so choosing
/// one reads nothing.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum MetricsMeasure {
    /// Cost, in billionths of a dollar, as Cost Coverage counts it.
    #[default]
    Cost,
    /// The blended token figure every other surface shows.
    Tokens,
    /// The top-level Sessions that did any work, each counted once, its
    /// Subagents not among them.
    Sessions,
}

impl MetricsMeasure {
    /// Every measure, in the order the view offers them.
    pub const ALL: [Self; 3] = [Self::Cost, Self::Tokens, Self::Sessions];
}

/// A tab of the view, beneath its title bar and above the range bar.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum MetricsTab {
    /// The chart of what was consumed, where the view opens.
    #[default]
    Overview,
    /// Panels saying how the work went.
    Insights,
}

impl MetricsTab {
    /// Every tab, in the order the tab bar lists them.
    pub const ALL: [Self; 2] = [Self::Overview, Self::Insights];
}

/// A panel of the Insights tab.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum InsightsPanel {
    /// The Turns placed in each hour of the reader's week.
    WhenYouWork,
    /// How long Turns took to Settle, and how they ended.
    Turns,
    /// How often each Tool was used, and how many of those uses failed.
    Tools,
    /// How many Compactions there were, of each trigger and how many
    /// failed, and how much of the context they freed.
    Compactions,
    /// How much of the input was read from cache, and an estimate of
    /// what that saved.
    Cache,
    /// How many Approvals were asked, and how each was decided.
    Approvals,
    /// How Cost divides between the user's own Sessions and the work
    /// delegated to Subagents, Sidekicks, and Subsessions.
    Delegation,
    /// The Workspaces the range's work was done in, ranked by Cost, each
    /// opening its trend on Overview.
    Workspaces,
}

/// Why a Usage Metrics view has no fresh figures to show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MetricsReadRefusal {
    /// The Server answered, and refused the read, in its own words.
    Refused(String),
    /// The read never reached a Server that could answer it, for the reason
    /// given: an Origin that stopped answering, or a request that failed.
    Failed(String),
}

impl MetricsReadRefusal {
    /// The reason, in whoever's words gave it.
    pub fn reason(&self) -> &str {
        match self {
            Self::Refused(reason) | Self::Failed(reason) => reason,
        }
    }
}
