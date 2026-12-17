//! Copy buttons for Markdown Code Blocks, `diff`/`patch` fences, and block quotes.
//!
//! Shared across all three Markdown surfaces in the desktop app: Agent Messages, inline Reasoning
//! blocks, and Issue bodies/comments. Each button floats in the top-right corner of its block,
//! stays hidden at rest via Rune's paint-only `hover_group` / `group_opacity`, reveals on hover
//! (or keyboard focus where focusable), and stays visible while showing its transient "Copied"
//! confirmation.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use rune::{El, LiveRegion, Tx, col, icon};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit, Markdown};

use crate::window::Window;

/// Size of the `ControlSize::Small` `IconButton` glyph (`IconButtonMetrics::kit` small icon).
const SMALL_BUTTON_ICON_SIZE: f32 = 16.0;

/// Top and right inset for the floating copy button inside a code or diff card.
const CODE_INSET: (f32, f32) = (6.0, 6.0);

/// Top and right inset for the floating copy button on a block quote.
const QUOTE_INSET: (f32, f32) = (0.0, 0.0);

/// Accessible label and tooltip while the copied confirmation is active.
pub(crate) const COPIED_LABEL: &str = "Copied";

/// Accessible label and tooltip at rest for a Code Block or `diff` fence.
pub(crate) const COPY_CODE_LABEL: &str = "Copy code";

/// Accessible label and tooltip at rest for a block quote.
pub(crate) const COPY_QUOTE_LABEL: &str = "Copy quote";

/// Which kind of Markdown block a copy button belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CopyBlockKind {
    Code,
    Diff,
    Quote,
}

impl CopyBlockKind {
    fn key_segment(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Diff => "diff",
            Self::Quote => "quote",
        }
    }

    fn rest_label(self) -> &'static str {
        match self {
            Self::Code | Self::Diff => COPY_CODE_LABEL,
            Self::Quote => COPY_QUOTE_LABEL,
        }
    }

    fn inset(self) -> (f32, f32) {
        match self {
            Self::Code | Self::Diff => CODE_INSET,
            Self::Quote => QUOTE_INSET,
        }
    }
}

/// Identifies a specific block within one Markdown owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ActiveBlock {
    pub(crate) kind: CopyBlockKind,
    pub(crate) index: usize,
}

impl ActiveBlock {
    fn matches(self, kind: CopyBlockKind, index: usize) -> bool {
        self.kind == kind && self.index == index
    }

    fn index_for(self, kind: CopyBlockKind) -> Option<usize> {
        (self.kind == kind).then_some(self.index)
    }
}

/// Identifies one copyable Markdown block across the window.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CopiedBlock {
    /// Key of the outer memoized row or body that must rebuild when this block's state flips.
    pub(crate) memo_key: String,
    /// Key of the Markdown owner (row or nested unit key) used to namespace the button key.
    pub(crate) owner: String,
    /// Kind and 0-based index of the block within `owner`.
    pub(crate) target: ActiveBlock,
}

impl CopiedBlock {
    pub(crate) fn new(
        memo_key: impl Into<String>,
        owner: impl Into<String>,
        kind: CopyBlockKind,
        index: usize,
    ) -> Self {
        Self {
            memo_key: memo_key.into(),
            owner: owner.into(),
            target: ActiveBlock { kind, index },
        }
    }

    /// Shorthand when the Markdown owner is itself the outer memoized row or body.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn same_owner(owner: impl Into<String>, kind: CopyBlockKind, index: usize) -> Self {
        let owner = owner.into();
        Self::new(owner.clone(), owner, kind, index)
    }

    fn button_key(&self) -> String {
        copy_key(&self.owner, self.target.kind, self.target.index)
    }
}

fn copy_key(owner: &str, kind: CopyBlockKind, index: usize) -> String {
    format!("{owner}-{}-{index}-copy", kind.key_segment())
}

/// Key of the copy button for the `index`-th Code Block inside Markdown owned by `owner`.
pub(crate) fn code_copy_key(owner: &str, index: usize) -> String {
    copy_key(owner, CopyBlockKind::Code, index)
}

/// Key of the copy button for the `index`-th Markdown `diff`/`patch` fence inside Markdown owned by `owner`.
#[cfg(test)]
pub(crate) fn diff_copy_key(owner: &str, index: usize) -> String {
    copy_key(owner, CopyBlockKind::Diff, index)
}

/// Key of the copy button for the `index`-th block quote inside Markdown owned by `owner`.
#[cfg(test)]
pub(crate) fn quote_copy_key(owner: &str, index: usize) -> String {
    copy_key(owner, CopyBlockKind::Quote, index)
}

/// Tracks the single Markdown block currently showing its transient "Copied" confirmation.
#[derive(Default)]
pub(crate) struct MarkdownCopyState {
    active: Option<ActiveCopy>,
}

struct ActiveCopy {
    block: CopiedBlock,
    due: f64,
}

impl MarkdownCopyState {
    /// Marks `block` as copied for `duration` seconds on Rune's frame clock, replacing any earlier
    /// confirmation.
    pub(crate) fn mark_copied(&mut self, block: CopiedBlock, duration: Duration, tx: &mut Tx) {
        let secs = duration.as_secs_f64();
        if !secs.is_finite() || secs <= 0.0 {
            self.active = None;
            return;
        }
        let due = tx.clock() + secs;
        if !due.is_finite() {
            self.active = None;
            return;
        }
        self.active = Some(ActiveCopy { block, due });
        tx.wake_at(due);
    }

    /// Advances the confirmation timer against Rune's frame `clock`, returning `true` when the
    /// active confirmation expired so the view rebuilds back to rest.
    pub(crate) fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        if !active.due.is_finite() {
            return false;
        }
        let left = active.due - clock;
        if left > 0.0 {
            tx.wake_after(Duration::from_secs_f64(left));
            return false;
        }
        self.active = None;
        true
    }

    /// Poses `block` in its "Copied" confirmation state indefinitely for visual scenes.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_copied(&mut self, block: CopiedBlock) {
        self.active = Some(ActiveCopy {
            block,
            due: f64::INFINITY,
        });
    }

    /// Returns the active copied block inside the memoized row/body keyed `memo_key`, if any.
    ///
    /// Included in row/body memo keys so flipping the copied state rebuilds only the one row or
    /// body that holds the pressed button.
    pub(crate) fn active_in(&self, memo_key: &str) -> Option<CopiedBlock> {
        let active = self.active.as_ref()?;
        (active.block.memo_key == memo_key).then(|| active.block.clone())
    }

    /// Returns which block within `owner` is currently showing its copied confirmation, if any.
    pub(crate) fn active_for_owner(&self, owner: &str) -> Option<ActiveBlock> {
        let active = self.active.as_ref()?;
        (active.block.owner == owner).then_some(active.block.target)
    }
}

/// Parameters for wiring copy frames onto one `rune_kit::Markdown` instance.
#[derive(Clone, Copy)]
pub(crate) struct CopyFrames<'a> {
    /// Outer memoized row/body key (`m-...`, `tf-...`, `issue-body`, etc.).
    pub(crate) memo_key: &'a str,
    /// Markdown owner key used to namespace button keys.
    pub(crate) owner: &'a str,
    /// Active copied block within `owner`, if any.
    pub(crate) active: Option<ActiveBlock>,
    /// Whether copy buttons participate in Tab focus (`false` in Transcript, `true` in Issues).
    pub(crate) focusable: bool,
    /// Theme/style version so `code_frame_key` invalidates when colours change.
    pub(crate) style_version: u64,
    pub(crate) kit: &'a Kit,
}

/// Shared context captured by the `code_frame`, `diff_frame`, and `quote_frame` closures for one
/// `Markdown` render.
struct BlockFramer {
    memo_key: String,
    owner: String,
    active: Option<ActiveBlock>,
    focusable: bool,
    kit: Kit,
}

impl BlockFramer {
    fn frame(&self, inner: El, kind: CopyBlockKind, index: usize, payload: &str) -> El {
        let block = CopiedBlock::new(self.memo_key.clone(), self.owner.clone(), kind, index);
        let copied = self
            .active
            .is_some_and(|active| active.matches(kind, index));
        let key = block.button_key();
        let label = if copied {
            COPIED_LABEL
        } else {
            kind.rest_label()
        };
        let (top, right) = kind.inset();
        let text = payload.to_owned();

        let button = if copied {
            IconButton::from_el(
                icon(self.kit.glyph.check, SMALL_BUTTON_ICON_SIZE)
                    .key("icon")
                    .color(self.kit.c.success.icon),
            )
        } else {
            IconButton::new(self.kit.glyph.copy)
        }
        .variant(IconButtonVariant::Neutral)
        .control_size(ControlSize::Small)
        .label(label)
        .help(label)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.copy_markdown_block(block.clone(), text.clone(), tx);
        })
        .build(&self.kit)
        .key(key)
        .pin(None, Some(top), Some(right), None);

        let button = if self.focusable {
            button
        } else {
            button.focusable(false).preserve_focus_on_press(true)
        };

        let button = if copied {
            button
        } else {
            button.group_opacity(0.0, 1.0)
        };

        col()
            .w_full()
            .min_w(0.0)
            .hover_group()
            .hover_alone()
            .child(inner)
            .child(button)
    }
}

/// Cache key for code-block copy frames so `code_frame_key` can be composed with other framers.
pub(crate) type CodeCopyCacheKey = (String, String, Option<usize>, bool, u64);

/// Reusable code-block copy framer so another `Markdown::code_frame` owner (such as Mermaid
/// fallback framing) can delegate ordinary code blocks without dropping their copy buttons.
#[derive(Clone)]
pub(crate) struct CodeCopyFramer(Rc<BlockFramer>);

impl CodeCopyFramer {
    pub(crate) fn frame_code(&self, card: El, frame: &rune_kit::CodeFrame<'_>) -> El {
        if frame.open || frame.source.trim().is_empty() {
            return card;
        }
        self.0
            .frame(card, CopyBlockKind::Code, frame.index, frame.source)
    }
}

/// Attaches floating top-right copy buttons to `diff`/`patch` fences and block quotes on
/// `markdown`, returning the cache key and framer needed to wire ordinary Code Blocks inside a
/// shared `code_frame` callback.
pub(crate) fn attach_non_code_copy_frames(
    markdown: Markdown,
    frames: CopyFrames<'_>,
) -> (Markdown, CodeCopyCacheKey, CodeCopyFramer) {
    let active_code = frames
        .active
        .and_then(|active| active.index_for(CopyBlockKind::Code));
    let code_cache_key = (
        frames.memo_key.to_owned(),
        frames.owner.to_owned(),
        active_code,
        frames.focusable,
        frames.style_version,
    );

    let framer = Rc::new(BlockFramer {
        memo_key: frames.memo_key.to_owned(),
        owner: frames.owner.to_owned(),
        active: frames.active,
        focusable: frames.focusable,
        kit: frames.kit.clone(),
    });
    let code_framer = CodeCopyFramer(framer.clone());
    let diff_framer = framer.clone();
    // `rune_kit::QuoteFrame` carries no block index; Rune currently builds every quote unmemoized
    // in post-order (inner quote before outer quote) on each render.
    let quote_index = Cell::new(0usize);

    let markdown = markdown
        .diff_frame(move |card, frame| {
            if frame.open || frame.source.trim().is_empty() {
                return card;
            }
            diff_framer.frame(card, CopyBlockKind::Diff, frame.index, frame.source)
        })
        .quote_frame(move |quote, frame| {
            let index = quote_index.get();
            quote_index.set(index + 1);
            if frame.text.trim().is_empty() {
                return quote;
            }
            framer.frame(quote, CopyBlockKind::Quote, index, frame.text)
        });
    (markdown, code_cache_key, code_framer)
}

/// Attaches floating top-right copy buttons to Code Blocks, `diff`/`patch` fences, and block
/// quotes on `markdown`.
pub(crate) fn attach_copy_frames(markdown: Markdown, frames: CopyFrames<'_>) -> Markdown {
    let (markdown, code_cache_key, code_framer) = attach_non_code_copy_frames(markdown, frames);
    markdown
        .code_frame_key(code_cache_key)
        .code_frame(move |card, frame| code_framer.frame_code(card, frame))
}

impl Window {
    /// Copies a Markdown block's plain text to the Clipboard and enters the transient "Copied"
    /// confirmation state for `block`.
    pub(crate) fn copy_markdown_block(&mut self, block: CopiedBlock, payload: String, tx: &mut Tx) {
        self.services.clipboard.copy(tx, payload);
        tx.announce(COPIED_LABEL, LiveRegion::Polite);
        self.markdown_copy
            .mark_copied(block, self.timings.markdown_copy_feedback, tx);
    }
}
