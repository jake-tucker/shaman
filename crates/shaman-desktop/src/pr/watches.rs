//! Active watches of the open session, including pull requests that are quiet.
use rune::{El, col, row, text};
use rune_kit::{ButtonVariant, Kit};
use shaman_client_model::pull_request_work::WorkSheet;

use super::{
    WorkAct,
    parts::{Sheet, WATCHED_ICON, act, notice},
};
use crate::{issues::parts::quiet, window::Window};

pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let work = window.model.work();
    let Some(WorkSheet::Watches(sheet)) = work.sheet() else {
        return;
    };
    let mut body = col().w_full().min_w(0.0).padding(14.0).gap(8.0);
    if let Some(words) = sheet.empty_message() {
        body = body.child(quiet(words, kit).wrap());
    }
    if let Some(message) = work.notice() {
        body = body.child(notice(message, "watches-notice", kit));
    }
    for (at, watch) in sheet.rows.iter().enumerate() {
        let mut item = row().center_y().w_full().min_w(0.0).gap(6.0).py(5.0).child(
            col()
                .min_w(0.0)
                .grow(1.0)
                .gap(4.0)
                .child(
                    text(watch.description.clone())
                        .font(kit.ty.ui_medium)
                        .color(kit.c.text_base)
                        .wrap(),
                )
                .child(quiet(&watch.status, kit).wrap()),
        );
        if watch.url.is_some() {
            item = item.child(act(
                "Open",
                ButtonVariant::Ghost,
                format!("watch-{at}-open"),
                WorkAct::OpenWatch(watch.id.clone()),
                kit,
            ));
        }
        if sheet.can_stop && !sheet.busy() {
            item = item.child(act(
                "Stop watching",
                ButtonVariant::Ghost,
                format!("watch-{at}-stop"),
                WorkAct::StopWatch(watch.id.clone()),
                kit,
            ));
        }
        body = body.child(item);
    }
    let foot = row()
        .w_full()
        .center_y()
        .px(14.0)
        .py(8.0)
        .gap(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted)
        .child(quiet(sheet.hint(), kit).grow(1.0).min_w(0.0).wrap())
        .child(if sheet.busy() {
            quiet("Updating…", kit)
        } else {
            act(
                "Refresh",
                ButtonVariant::Ghost,
                "watches-refresh",
                WorkAct::RefreshWatches,
                kit,
            )
        });
    Sheet {
        prefix: "watches",
        title: "Watches",
        mark: &WATCHED_ICON,
        about: None,
        width: 560.0,
        window: window.viewport[1],
        body,
        foot,
        on_key: |window, ev, tx| super::sheet_key(window, ev, tx, WorkAct::Back),
        shut_outside: true,
    }
    .draw(kit, layer);
}
