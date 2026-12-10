//! The Integrations tab's subviews, each in the sheet's own body under its breadcrumb: a personal access token, typed
//! masked, checked live against its host before it may be saved, and removed once confirmed; a host to add; the account
//! `gh` is asked for; and the SSH aliases a remote may name the host by. Each is one column over a footer of "Cancel"
//! and what it is for.

use rune::{El, LiveRegion, ScrollSpec, col, el, row, text};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit,
    Spinner, TextInput,
};
use shaman_client_model::integrations::{
    ADD_GITHUB_HOST_ABOUT, ADD_GITHUB_HOST_TITLE, AddHostSheet, AuthBadge, HostBusy, INTEGRATIONS,
    IntegrationsSheet, PERSONAL_ACCESS_TOKEN, PREFERRED_GH_USER, PREFERRED_GH_USER_ABOUT,
    PreferredUserSheet, SAVING, SSH_ALIASES, SSH_ALIASES_ABOUT, SshAliasesSheet, TOKEN_SCOPES,
    TokenCheck, TokenSheet,
};

use super::detail::{Confirm, confirm};
use super::{IntegrationsAct, does, hosts};
use crate::controls::busy_button;
use crate::settings::breadcrumb_header;
use crate::settings::split::Geometry;
use crate::window::Window;

/// Widest the column of a subview grows.
const SHEET_MAX_WIDTH: f32 = 560.0;
const SHEET_FOOTER_HEIGHT: f32 = 56.0;

/// Element keys of the subviews. Only one is ever open, so its field, its footer and what it says share theirs. Focusing
/// [`FIELD_KEY`] focuses the field in the box it keys.
pub(crate) const SUBVIEW_KEY: &str = "settings-integrations-subview";
pub(crate) const SCROLL_KEY: &str = "settings-integrations-subview-scroll";
pub(crate) const FIELD_KEY: &str = "settings-integrations-field";
pub(crate) const SAID_KEY: &str = "settings-integrations-said";
pub(crate) const SUBMIT_KEY: &str = "settings-integrations-submit";
pub(crate) const CANCEL_KEY: &str = "settings-integrations-cancel";
pub(crate) const GUIDANCE_KEY: &str = "settings-integrations-guidance";
pub(crate) const SAVED_TOKEN_KEY: &str = "settings-integrations-saved-token";
pub(crate) const SAVED_TOKEN_TIER_KEY: &str = "settings-integrations-saved-token-tier";
pub(crate) const REMOVE_TOKEN_KEY: &str = "settings-integrations-remove-token";
pub(crate) const REMOVE_TOKEN_BOX_KEY: &str = "settings-integrations-remove-token-box";
pub(crate) const REMOVE_TOKEN_QUESTION_KEY: &str = "settings-integrations-remove-token-question";
pub(crate) const REMOVE_TOKEN_CONFIRM_KEY: &str = "settings-integrations-remove-token-confirm";
pub(crate) const REMOVE_TOKEN_CANCEL_KEY: &str = "settings-integrations-remove-token-cancel";
pub(crate) const ADD_ALIAS_KEY: &str = "settings-integrations-add-alias";

/// Element keys of an alias's row, of what removes it, and of why it was refused.
pub(crate) fn alias_key(index: usize) -> String {
    format!("settings-integrations-alias-{index}")
}
pub(crate) fn remove_alias_key(index: usize) -> String {
    format!("settings-integrations-alias-remove-{index}")
}
pub(crate) fn alias_refused_key(index: usize) -> String {
    format!("settings-integrations-alias-refused-{index}")
}

/// The header a subview stands under: `← Integrations / <host> / <subview>`.
pub(crate) fn breadcrumb(sheet: &IntegrationsSheet, kit: &Kit, close: El) -> El {
    breadcrumb_header(
        (INTEGRATIONS, does(IntegrationsAct::Leave)),
        sheet.host().map(str::to_owned),
        sheet.title(),
        close,
        kit,
    )
}

/// The open subview: its column, scrolled where it outgrows the sheet, over its footer.
pub(crate) fn body(
    window: &Window,
    sheet: &IntegrationsSheet,
    kit: &Kit,
    geometry: Geometry,
) -> El {
    let (column, submit) = match sheet {
        IntegrationsSheet::Token(token) => token_sheet(window, token, kit),
        IntegrationsSheet::AddHost(add) => add_host_sheet(window, add, kit),
        IntegrationsSheet::PreferredUser(user) => preferred_user_sheet(window, user, kit),
        IntegrationsSheet::SshAliases(aliases) => ssh_aliases_sheet(window, aliases, kit),
    };
    let footer = row()
        .w_full()
        .h(SHEET_FOOTER_HEIGHT)
        .px(20.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_base)
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .on_press(does(IntegrationsAct::Leave))
                .build(kit)
                .key(CANCEL_KEY),
        )
        .child(submit.build(kit).key(SUBMIT_KEY));
    col()
        .key(SUBVIEW_KEY)
        .role("form")
        .label(sheet.title())
        .w_full()
        .h(geometry.body_height)
        .min_h(0.0)
        .fill(kit.c.bg_base)
        .child(
            col()
                .key(SCROLL_KEY)
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                // A grown viewport's own bound: a `max_h` alone collapses it to 0 pt in Rune.
                .h((geometry.body_height - SHEET_FOOTER_HEIGHT).max(0.0))
                .items_center()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    column
                        .w_full()
                        .max_w(SHEET_MAX_WIDTH)
                        .px(20.0)
                        .py(16.0)
                        .gap(12.0)
                        .min_w(0.0),
                ),
        )
        .child(footer)
}

/// What a subview's footer carries out, as its button says it.
enum Submit {
    Ready(&'static str),
    /// Nothing typed to carry it out on yet.
    Waiting(&'static str),
    UnderWay(&'static str),
}

impl Submit {
    fn build(self, kit: &Kit) -> El {
        let (words, waiting) = match self {
            Self::UnderWay(words) => return busy_button(words, ControlSize::Regular, kit),
            Self::Ready(words) => (words, false),
            Self::Waiting(words) => (words, true),
        };
        Button::new(words)
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Regular)
            .disabled(waiting)
            .on_press(does(IntegrationsAct::Submit))
            .build(kit)
    }
}

/// How a subview's field is drawn.
struct Field {
    /// What heads it, and names it to a screen reader.
    label: &'static str,
    placeholder: &'static str,
    secure: bool,
    /// Whether what it holds was refused.
    refused: bool,
    /// Whether it holds still while what it held is carried out.
    held: bool,
    /// What Enter in it does.
    enter: IntegrationsAct,
}

/// The open subview's field under its label, with `trailing` beside it.
fn field(window: &Window, field: Field, trailing: Option<El>, kit: &Kit) -> El {
    let mut input = TextInput::new(&window.settings.integrations.field)
        .label(field.label)
        .placeholder(field.placeholder)
        .text_style(kit.ty.mono)
        .width(None)
        .invalid(field.refused)
        .read_only(field.held)
        .on_edit(|window: &mut Window| &mut window.settings.integrations.field)
        .on_change(|window: &mut Window, _| window.integrations_field_edited())
        .on_submit(does(field.enter));
    if field.secure {
        input = input.secure();
    }
    let mut line = row().w_full().gap(8.0).center_y().child(
        input
            .build(kit)
            .key(FIELD_KEY)
            .grow(1.0)
            .shrink()
            .min_w(0.0),
    );
    if let Some(trailing) = trailing {
        line = line.child(trailing);
    }
    col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(
            // The field says its own name to a screen reader.
            text(field.label)
                .font(kit.ty.small_medium)
                .color(kit.c.text_muted)
                .a11y_hidden(),
        )
        .child(line)
}

/// How a line beneath the field is meant.
#[derive(Clone, Copy)]
enum Said {
    Working,
    Good,
    Refused,
}

/// What became of what the field holds, said beneath it and to a screen reader.
fn said(words: String, meant: Said, kit: &Kit) -> El {
    let c = &kit.c;
    let ink = match meant {
        Said::Working => c.text_muted,
        Said::Good => c.success.fg,
        Said::Refused => c.danger.fg,
    };
    let mut line = row().w_full().gap(6.0).center_y();
    if matches!(meant, Said::Working) {
        line = line.child(Spinner::new().size(12.0).color(ink).build(kit));
    }
    line.child(
        text(words)
            .key(SAID_KEY)
            .role("status")
            .live_region(LiveRegion::Polite)
            .font(kit.ty.small)
            .color(ink)
            .wrap()
            .grow(1.0)
            .min_w(0.0),
    )
}

/// What a subview says of what it asks for.
fn guidance(words: String, kit: &Kit) -> El {
    text(words)
        .key(GUIDANCE_KEY)
        .font(kit.ty.small)
        .color(kit.c.text_muted)
        .wrap()
}

fn token_sheet(window: &Window, sheet: &TokenSheet, kit: &Kit) -> (El, Submit) {
    let mut column = col().child(field(
        window,
        Field {
            label: PERSONAL_ACCESS_TOKEN,
            placeholder: "Paste a token",
            secure: true,
            refused: matches!(sheet.check, TokenCheck::Invalid { .. }),
            held: sheet.saving || sheet.removing,
            enter: IntegrationsAct::Submit,
        },
        None,
        kit,
    ));
    let words = match (&sheet.failure, &sheet.check) {
        (Some(failure), _) => Some((failure.clone(), Said::Refused)),
        (None, TokenCheck::Unchecked) => None,
        (None, TokenCheck::Checking { .. }) => Some((
            format!("Asking {} whose token this is…", sheet.host),
            Said::Working,
        )),
        (None, TokenCheck::Valid { login }) => Some((
            format!("{} knows this token as @{login}", sheet.host),
            Said::Good,
        )),
        (None, TokenCheck::Invalid { message }) => Some((message.clone(), Said::Refused)),
    };
    if let Some((words, meant)) = words {
        column = column.child(said(words, meant, kit));
    }
    column = column.child(guidance(
        format!(
            "{TOKEN_SCOPES}. It's checked with {} before it's saved, and never shown again.",
            sheet.host
        ),
        kit,
    ));
    if window.model.integrations().offers_token_removal() {
        column = column.child(saved_token(window, sheet, kit));
    }
    let submit = match sheet.check {
        _ if sheet.saving => Submit::UnderWay(SAVING),
        TokenCheck::Checking { .. } => Submit::UnderWay("Checking…"),
        TokenCheck::Valid { .. } => Submit::Ready("Save token"),
        _ if sheet.draft.is_empty() => Submit::Waiting("Check token"),
        _ => Submit::Ready("Check token"),
    };
    (column, submit)
}

/// The token saved already, by its hint and where it is kept, with what removes it once confirmed.
fn saved_token(window: &Window, sheet: &TokenSheet, kit: &Kit) -> El {
    const REMOVE: &str = "Remove saved token";
    let c = &kit.c;
    if sheet.remove_armed {
        return confirm(
            Confirm {
                key: REMOVE_TOKEN_BOX_KEY,
                question: (
                    REMOVE_TOKEN_QUESTION_KEY,
                    format!(
                        "Remove the token saved for {}? Shaman then signs in from your \
                         environment or gh, where either is signed in.",
                        sheet.host
                    ),
                ),
                cancel: REMOVE_TOKEN_CANCEL_KEY,
                yes: (
                    REMOVE_TOKEN_CONFIRM_KEY,
                    REMOVE,
                    IntegrationsAct::RemoveToken,
                ),
            },
            kit,
        );
    }
    let mut line = row()
        .key(SAVED_TOKEN_KEY)
        .role("group")
        .label("Saved token")
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .fill(c.layer_02)
        .border(1.0, c.border_muted);
    let saved = hosts(window.model.integrations())
        .into_iter()
        .find(|host| host.host == sheet.host)
        .and_then(|host| host.saved_token);
    if let Some(saved) = saved {
        line = line
            .child(
                text(saved.hint)
                    .font(kit.ty.mono)
                    .color(c.text_base)
                    .truncate()
                    .min_w(0.0),
            )
            .child(
                Badge::new(AuthBadge::SettingsToken(Some(saved.storage_tier)).label())
                    .variant(BadgeVariant::Neutral)
                    .build(kit)
                    .key(SAVED_TOKEN_TIER_KEY),
            );
    }
    let remove = if sheet.removing {
        busy_button(HostBusy::RemovingToken.label(), ControlSize::Small, kit)
    } else {
        Button::new(REMOVE)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(sheet.saving)
            .on_press(does(IntegrationsAct::RemoveToken))
            .build(kit)
    };
    line.child(el().grow(1.0))
        .child(remove.key(REMOVE_TOKEN_KEY))
}

fn add_host_sheet(window: &Window, sheet: &AddHostSheet, kit: &Kit) -> (El, Submit) {
    let refused = sheet.refusal.clone().or_else(|| sheet.failure.clone());
    let mut column = col().child(field(
        window,
        Field {
            label: "Host",
            placeholder: "ghe.example.com",
            secure: false,
            refused: refused.is_some(),
            held: sheet.adding.is_some(),
            enter: IntegrationsAct::Submit,
        },
        None,
        kit,
    ));
    if let Some(refused) = refused {
        column = column.child(said(refused, Said::Refused, kit));
    }
    let submit = if sheet.adding.is_some() {
        Submit::UnderWay("Adding…")
    } else if sheet.draft.trim().is_empty() {
        Submit::Waiting(ADD_GITHUB_HOST_TITLE)
    } else {
        Submit::Ready(ADD_GITHUB_HOST_TITLE)
    };
    (
        column.child(guidance(ADD_GITHUB_HOST_ABOUT.to_owned(), kit)),
        submit,
    )
}

fn preferred_user_sheet(window: &Window, sheet: &PreferredUserSheet, kit: &Kit) -> (El, Submit) {
    let mut column = col().child(field(
        window,
        Field {
            label: PREFERRED_GH_USER,
            placeholder: "octocat",
            secure: false,
            refused: sheet.failure.is_some(),
            held: sheet.saving,
            enter: IntegrationsAct::Submit,
        },
        None,
        kit,
    ));
    if let Some(failure) = &sheet.failure {
        column = column.child(said(failure.clone(), Said::Refused, kit));
    }
    (
        column.child(guidance(PREFERRED_GH_USER_ABOUT.to_owned(), kit)),
        save(sheet.saving),
    )
}

fn save(saving: bool) -> Submit {
    if saving {
        Submit::UnderWay(SAVING)
    } else {
        Submit::Ready("Save")
    }
}

/// The SSH aliases, edited as a list and saved together. It reads as a `TextList` Setting's row does
/// (`settings::text_list_controls`) and is not drawn by it: that one is bound to a Setting's descriptor, saves each
/// entry as it is added, and keeps its controls out of the Tab order until its row is chosen, none of which holds here.
fn ssh_aliases_sheet(window: &Window, sheet: &SshAliasesSheet, kit: &Kit) -> (El, Submit) {
    let view = &window.settings.integrations;
    let mut column = col();
    if !view.aliases.is_empty() {
        let mut entries = col().role("list").label(SSH_ALIASES).w_full().gap(6.0);
        for (index, alias) in view.aliases.iter().enumerate() {
            entries = entries.child(alias_row(index, alias, kit));
            if let Some(refusal) = sheet
                .refusal
                .as_ref()
                .filter(|refusal| refusal.index == index)
            {
                entries = entries.child(
                    text(refusal.reason.clone())
                        .key(alias_refused_key(index))
                        .role("status")
                        .live_region(LiveRegion::Polite)
                        .font(kit.ty.small)
                        .color(kit.c.danger.fg)
                        .wrap(),
                );
            }
        }
        column = column.child(entries);
    }
    let add = Button::new("Add")
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .disabled(view.field.text.trim().is_empty() || sheet.saving)
        .on_press(does(IntegrationsAct::AddAlias))
        .build(kit)
        .key(ADD_ALIAS_KEY);
    column = column.child(field(
        window,
        Field {
            label: "Add an alias",
            placeholder: "github-work",
            secure: false,
            refused: view.aliases_refused.is_some(),
            held: sheet.saving,
            enter: IntegrationsAct::AddAlias,
        },
        Some(add),
        kit,
    ));
    let refused = view
        .aliases_refused
        .clone()
        .or_else(|| sheet.failure.clone());
    if let Some(refused) = refused {
        column = column.child(said(refused, Said::Refused, kit));
    }
    (
        column.child(guidance(SSH_ALIASES_ABOUT.to_owned(), kit)),
        save(sheet.saving),
    )
}

/// One of the aliases being edited, with what takes it out.
fn alias_row(index: usize, alias: &str, kit: &Kit) -> El {
    let c = &kit.c;
    row()
        .key(alias_key(index))
        .role("listitem")
        .label(alias.to_owned())
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(
            text(alias.to_owned())
                .font(kit.ty.mono)
                .color(c.text_base)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label(format!("Remove {alias}"))
                .on_press(does(IntegrationsAct::RemoveAlias(index)))
                .build(kit)
                .key(remove_alias_key(index)),
        )
}
