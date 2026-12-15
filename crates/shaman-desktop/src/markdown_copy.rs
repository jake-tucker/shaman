//! Copy buttons for Markdown Code Blocks, `diff`/`patch` fences, and block quotes.
//!
//! Shared across all three Markdown surfaces in the desktop app: Agent Messages, inline Reasoning
//! blocks, and Issue bodies/comments. Each button floats in the top-right corner of its block,
//! stays hidden at rest via Rune's paint-only `hover_group` / `group_opacity`, reveals on hover
//! (or keyboard focus where focusable), and stays visible while showing its transient "Copied"
//! confirmation.

use std::cell::Cell;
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

/// Identifies one copyable Markdown block across the window.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CopiedBlock {
    /// Key of the outer memoized row or body that must rebuild when this block's state flips.
    pub(crate) memo_key: String,
    /// Key of the Markdown owner (row or nested unit key) used to namespace the button key.
    pub(crate) owner: String,
    /// Kind of block within `owner`.
    pub(crate) kind: CopyBlockKind,
    /// 0-based index among blocks of `kind` within `owner`.
    pub(crate) index: usize,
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
            kind,
            index,
        }
    }

    fn button_key(&self) -> String {
        match self.kind {
            CopyBlockKind::Code => code_copy_key(&self.owner, self.index),
            CopyBlockKind::Diff => diff_copy_key(&self.owner, self.index),
            CopyBlockKind::Quote => quote_copy_key(&self.owner, self.index),
        }
    }

    fn rest_label(&self) -> &'static str {
        match self.kind {
            CopyBlockKind::Code | CopyBlockKind::Diff => COPY_CODE_LABEL,
            CopyBlockKind::Quote => COPY_QUOTE_LABEL,
        }
    }
}

/// Key of the copy button for the `index`-th Code Block inside Markdown owned by `owner`.
pub(crate) fn code_copy_key(owner: &str, index: usize) -> String {
    format!("{owner}-code-{index}-copy")
}

/// Key of the copy button for the `index`-th Markdown `diff`/`patch` fence inside Markdown owned by `owner`.
pub(crate) fn diff_copy_key(owner: &str, index: usize) -> String {
    format!("{owner}-diff-{index}-copy")
}

/// Key of the copy button for the `index`-th block quote inside Markdown owned by `owner`.
pub(crate) fn quote_copy_key(owner: &str, index: usize) -> String {
    format!("{owner}-quote-{index}-copy")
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
    pub(crate) fn active_in(&self, memo_key: &str) -> Option<(String, CopyBlockKind, usize)> {
        let active = self.active.as_ref()?;
        (active.block.memo_key == memo_key).then(|| {
            (
                active.block.owner.clone(),
                active.block.kind,
                active.block.index,
            )
        })
    }

    /// Returns which `(kind, index)` within `owner` is currently showing its copied confirmation.
    pub(crate) fn active_for_owner(&self, owner: &str) -> Option<(CopyBlockKind, usize)> {
        let active = self.active.as_ref()?;
        (active.block.owner == owner).then_some((active.block.kind, active.block.index))
    }
}

/// Parameters for wiring copy frames onto one `rune_kit::Markdown` instance.
pub(crate) struct CopyFrames<'a> {
    /// Outer memoized row/body key (`m-...`, `tf-...`, `issue-body`, etc.).
    pub(crate) memo_key: &'a str,
    /// Markdown owner key used to namespace button keys.
    pub(crate) owner: &'a str,
    /// Active copied `(kind, index)` for `owner`, if any.
    pub(crate) active: Option<(CopyBlockKind, usize)>,
    /// Whether copy buttons participate in Tab focus (`false` in Transcript, `true` in Issues).
    pub(crate) focusable: bool,
    /// Theme/style version so `code_frame_key` invalidates when colours change.
    pub(crate) version: u64,
    pub(crate) kit: &'a Kit,
}

/// Attaches floating top-right copy buttons to Code Blocks, `diff`/`patch` fences, and block
/// quotes on `markdown`.
pub(crate) fn attach_copy_frames(markdown: Markdown, cfg: CopyFrames<'_>) -> Markdown {
    let active_code = cfg
        .active
        .and_then(|(kind, index)| (kind == CopyBlockKind::Code).then_some(index));
    let active_diff = cfg
        .active
        .and_then(|(kind, index)| (kind == CopyBlockKind::Diff).then_some(index));
    let active_quote = cfg
        .active
        .and_then(|(kind, index)| (kind == CopyBlockKind::Quote).then_some(index));
    let focusable = cfg.focusable;
    let code_cache_key = (
        cfg.memo_key.to_owned(),
        cfg.owner.to_owned(),
        active_code,
        focusable,
        cfg.version,
    );

    let code_memo = cfg.memo_key.to_owned();
    let code_owner = cfg.owner.to_owned();
    let code_kit = cfg.kit.clone();

    let diff_memo = cfg.memo_key.to_owned();
    let diff_owner = cfg.owner.to_owned();
    let diff_kit = cfg.kit.clone();

    let quote_memo = cfg.memo_key.to_owned();
    let quote_owner = cfg.owner.to_owned();
    let quote_kit = cfg.kit.clone();
    let quote_index = Cell::new(0usize);

    markdown
        .code_frame_key(code_cache_key)
        .code_frame(move |card, frame| {
            if frame.open || frame.source.trim().is_empty() {
                return card;
            }
            let block = CopiedBlock::new(
                code_memo.clone(),
                code_owner.clone(),
                CopyBlockKind::Code,
                frame.index,
            );
            let copied = active_code == Some(frame.index);
            framed_block(
                card,
                block,
                frame.source,
                copied,
                focusable,
                CODE_INSET,
                &code_kit,
            )
        })
        .diff_frame(move |card, frame| {
            if frame.open || frame.source.trim().is_empty() {
                return card;
            }
            let block = CopiedBlock::new(
                diff_memo.clone(),
                diff_owner.clone(),
                CopyBlockKind::Diff,
                frame.index,
            );
            let copied = active_diff == Some(frame.index);
            framed_block(
                card,
                block,
                frame.source,
                copied,
                focusable,
                CODE_INSET,
                &diff_kit,
            )
        })
        .quote_frame(move |quote, frame| {
            let index = quote_index.get();
            quote_index.set(index + 1);
            if frame.text.trim().is_empty() {
                return quote;
            }
            let block = CopiedBlock::new(
                quote_memo.clone(),
                quote_owner.clone(),
                CopyBlockKind::Quote,
                index,
            );
            let copied = active_quote == Some(index);
            framed_block(
                quote,
                block,
                frame.text,
                copied,
                focusable,
                QUOTE_INSET,
                &quote_kit,
            )
        })
}

fn framed_block(
    inner: El,
    block: CopiedBlock,
    payload: &str,
    copied: bool,
    focusable: bool,
    (top, right): (f32, f32),
    kit: &Kit,
) -> El {
    let key = block.button_key();
    let label = if copied {
        COPIED_LABEL
    } else {
        block.rest_label()
    };
    let text = payload.to_owned();

    let button = if copied {
        IconButton::from_el(
            icon(kit.glyph.check, SMALL_BUTTON_ICON_SIZE)
                .key("icon")
                .color(kit.c.success.icon),
        )
    } else {
        IconButton::new(kit.glyph.copy)
    }
    .variant(IconButtonVariant::Neutral)
    .control_size(ControlSize::Small)
    .label(label)
    .help(label)
    .on_press(move |window: &mut Window, tx: &mut Tx| {
        window.copy_markdown_block(block.clone(), text.clone(), tx);
    })
    .build(kit)
    .key(key)
    .pin(None, Some(top), Some(right), None);

    let button = if focusable {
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
