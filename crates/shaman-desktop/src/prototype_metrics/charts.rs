//! Reusable GPU-rendered chart primitives for the desktop metrics view prototype.
//!
//! Each variant chooses its own layout and visualization mix; these helpers only render
//! individual chart graphics (stacked bars, smooth trend area, donut ring, 7×24 heatmap,
//! turn-duration histogram, token-mix ribbon, and sparklines) using `styles.kit` and
//! `styles.charts` exclusively.

use rune::{Color, Cursor, El, LineCap, Path, Shape, canvas_with, col, el, row, text};
use rune_kit::Kit;

use crate::theme::Styles;
use crate::window::Window;

use super::data::{
    DAY_NAMES, DURATION_BIN_LABELS, HeatCell, MetricsDataset, MetricsMeasure, TokenMix,
    format_count, format_measure_compact, format_usd,
};

/// Computes per-bucket stacked totals across visible (non-hidden) series and the nice ceiling.
fn visible_stack_max(data: &MetricsDataset, hidden: &[usize]) -> f32 {
    let n = data.buckets.len();
    let mut peak = 0.0f32;
    for b in 0..n {
        let mut sum = 0.0f32;
        for (s_idx, s) in data.series.iter().enumerate() {
            if !hidden.contains(&s_idx) {
                sum += s.values.get(b).copied().unwrap_or(0.0);
            }
        }
        peak = peak.max(sum);
    }
    nice_ceil(peak.max(0.01))
}

fn nice_ceil(v: f32) -> f32 {
    let exp = v.log10().floor();
    let mag = 10.0f32.powf(exp);
    let norm = v / mag;
    let nice = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.5 {
        2.5
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * mag
}

/// Interactive stacked vertical bar chart with subtle horizontal gridlines, Y-axis labels,
/// clickable bar columns (to select/deselect a bucket), and X-axis tick labels.
pub(crate) fn stacked_bar_chart(
    data: &MetricsDataset,
    hidden: &[usize],
    selected_bucket: Option<usize>,
    height: f32,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let charts = &styles.charts;
    let max_val = visible_stack_max(data, hidden);
    let n = data.buckets.len().max(1);

    // Pre-extract visible series values & colors for the plot.
    let visible_series: Vec<(Color, Vec<f32>)> = data
        .series
        .iter()
        .enumerate()
        .filter(|(i, _)| !hidden.contains(i))
        .map(|(_, s)| (s.tone.color(charts), s.values.clone()))
        .collect();

    let grid_color = c.border_muted;
    let axis_color = c.border_base;
    let highlight_fill = c.layer_02;
    let selected_ring = c.border_focus;

    // Background gridlines + bars drawn via interactive flex columns over a canvas grid.
    let grid_canvas = canvas_with(move |size, _| {
        let [w, h] = size;
        let mut shape = Shape::new();
        for step in 0..=3 {
            let y = h * (step as f32 / 3.0);
            let col = if step == 3 { axis_color } else { grid_color };
            shape = shape.line([0.0, y], [w, y], 1.0, LineCap::Butt, col);
        }
        shape
    })
    .w_full()
    .h(height);

    let bar_gap = if n > 20 {
        3.0
    } else if n > 10 {
        6.0
    } else {
        10.0
    };
    let mut columns = row().w_full().h(height).gap(bar_gap).items_end().px(2.0);

    for b in 0..n {
        let is_selected = selected_bucket == Some(b);
        let bucket_total: f32 = visible_series
            .iter()
            .map(|(_, vals)| vals.get(b).copied().unwrap_or(0.0))
            .sum();
        let bar_h = ((bucket_total / max_val) * (height - 4.0)).clamp(0.0, height - 4.0);
        let tip = format!(
            "{} · {} · {} turns",
            data.buckets[b].full_label,
            format_measure_compact(data.measure, bucket_total),
            data.buckets[b].turns
        );

        let mut stack = col()
            .w_full()
            .h(bar_h.max(if bucket_total > 0.0 { 2.0 } else { 0.0 }))
            .radius(if n > 20 { 2.0 } else { 3.0 })
            .clip_rounded(if n > 20 { 2.0 } else { 3.0 });

        // Stack top-to-bottom so the largest series (index 0) anchors at the bottom.
        for (color, vals) in visible_series.iter().rev() {
            let v = vals.get(b).copied().unwrap_or(0.0);
            if v > 0.0001 {
                let seg_h = (v / bucket_total.max(0.0001)) * bar_h;
                let fill = if selected_bucket.is_some() && !is_selected {
                    color.alpha(0.45)
                } else {
                    *color
                };
                stack = stack.child(el().w_full().h(seg_h.max(1.5)).fill(fill));
            }
        }

        let mut col_slot = col()
            .grow(1.0)
            .min_w(0.0)
            .h(height)
            .justify_end()
            .items_center()
            .cursor(Cursor::Pointer)
            .help(tip)
            .on_press(move |w: &mut Window| {
                w.prototype_metrics.toggle_bucket(b);
            });

        if is_selected {
            col_slot = col_slot
                .fill(highlight_fill)
                .radius(4.0)
                .border(1.0, selected_ring);
        }

        columns = columns.child(col_slot.child(stack));
    }

    // Y-axis ticks on left.
    let y_ticks = col()
        .w(44.0)
        .h(height)
        .justify_between()
        .items_end()
        .pr(8.0)
        .child(
            text(format_measure_compact(data.measure, max_val))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        )
        .child(
            text(format_measure_compact(data.measure, max_val * 2.0 / 3.0))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        )
        .child(
            text(format_measure_compact(data.measure, max_val / 3.0))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        )
        .child(text("0").font(kit.ty.small).color(c.text_faint).nowrap());

    let plot_area = el()
        .grow(1.0)
        .min_w(0.0)
        .h(height)
        .child(grid_canvas)
        .child(columns.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)));

    // X-axis labels aligned under the plot area.
    let mut x_labels = row().w_full().pl(44.0).pt(6.0).justify_between();
    let ticks: Vec<&str> = data
        .buckets
        .iter()
        .filter(|b| !b.short_label.is_empty())
        .map(|b| b.short_label.as_str())
        .collect();
    for tick in ticks {
        x_labels = x_labels.child(
            text(tick.to_owned())
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        );
    }

    col()
        .w_full()
        .min_w(0.0)
        .child(row().w_full().min_w(0.0).child(y_ticks).child(plot_area))
        .child(x_labels)
}

/// Smooth GPU-rendered vector trend / stacked area chart with crisp data line, subtle area
/// fill, horizontal gridlines, and clickable column overlay for bucket inspection.
pub(crate) fn trend_area_chart(
    data: &MetricsDataset,
    hidden: &[usize],
    selected_bucket: Option<usize>,
    height: f32,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let charts = &styles.charts;
    let max_val = visible_stack_max(data, hidden);
    let n = data.buckets.len().max(1);

    let visible_series: Vec<(Color, Vec<f32>)> = data
        .series
        .iter()
        .enumerate()
        .filter(|(i, _)| !hidden.contains(i))
        .map(|(_, s)| (s.tone.color(charts), s.values.clone()))
        .collect();

    // Compute cumulative bands for stacked area layers + top total curve.
    let mut cumulative: Vec<Vec<f32>> = Vec::with_capacity(visible_series.len());
    for (idx, (_, vals)) in visible_series.iter().enumerate() {
        let mut layer = vec![0.0f32; n];
        for b in 0..n {
            let prev = if idx == 0 {
                0.0
            } else {
                cumulative[idx - 1][b]
            };
            layer[b] = prev + vals.get(b).copied().unwrap_or(0.0);
        }
        cumulative.push(layer);
    }
    let layer_colors: Vec<Color> = visible_series.iter().map(|(col, _)| *col).collect();
    let grid_color = c.border_muted;
    let axis_color = c.border_base;
    let marker_color = c.text_base;
    let marker_bg = c.bg_base;

    let chart_canvas = canvas_with(move |size, _| {
        let [w, h] = size;
        let pad_top = 8.0f32;
        let usable_h = (h - pad_top).max(1.0);
        let mut shape = Shape::new();

        // Horizontal gridlines.
        for step in 0..=3 {
            let y = pad_top + usable_h * (step as f32 / 3.0);
            let col = if step == 3 { axis_color } else { grid_color };
            shape = shape.line([0.0, y], [w, y], 1.0, LineCap::Butt, col);
        }

        let x_of = |i: usize| -> f32 {
            if n <= 1 {
                w * 0.5
            } else {
                (i as f32 / (n - 1) as f32) * w
            }
        };
        let y_of =
            |val: f32| -> f32 { pad_top + usable_h * (1.0 - (val / max_val).clamp(0.0, 1.0)) };

        // Paint stacked smooth area bands top-down so lower layers paint cleanly over upper fills.
        for (layer_idx, layer) in cumulative.iter().enumerate().rev() {
            let color = layer_colors[layer_idx];
            let pts: Vec<[f32; 2]> = (0..n).map(|i| [x_of(i), y_of(layer[i])]).collect();
            if pts.len() >= 2 {
                // Area polygon down to baseline.
                let mut path = Path::new().move_to([pts[0][0], h]).line_to(pts[0]);
                for pair in pts.windows(2) {
                    let mid_x = (pair[0][0] + pair[1][0]) * 0.5;
                    path = path.cubic_to([mid_x, pair[0][1]], [mid_x, pair[1][1]], pair[1]);
                }
                path = path.line_to([pts[pts.len() - 1][0], h]).close();
                shape = shape.fill_path(
                    &path,
                    color.alpha(if layer_idx + 1 == cumulative.len() {
                        0.22
                    } else {
                        0.28
                    }),
                );

                // Smooth top stroke.
                let mut stroke_path = Path::new().move_to(pts[0]);
                for pair in pts.windows(2) {
                    let mid_x = (pair[0][0] + pair[1][0]) * 0.5;
                    stroke_path =
                        stroke_path.cubic_to([mid_x, pair[0][1]], [mid_x, pair[1][1]], pair[1]);
                }
                let stroke_w = if layer_idx + 1 == cumulative.len() {
                    2.0
                } else {
                    1.25
                };
                shape = shape.stroke_path(&stroke_path, stroke_w, LineCap::Round, color);
            }
        }

        // Selected vertical crosshair & dot.
        if let Some(sel) = selected_bucket
            && sel < n
            && let Some(top) = cumulative.last()
        {
            let sx = x_of(sel);
            let sy = y_of(top[sel]);
            shape = shape.line(
                [sx, pad_top],
                [sx, h],
                1.25,
                LineCap::Butt,
                marker_color.alpha(0.55),
            );
            shape = shape.rounded_rect([sx - 5.0, sy - 5.0, 10.0, 10.0], 5.0, marker_color);
            shape = shape.rounded_rect([sx - 2.5, sy - 2.5, 5.0, 5.0], 2.5, marker_bg);
        }

        shape
    })
    .w_full()
    .h(height);

    // Transparent interactive hit-strip columns over the canvas for click-to-inspect!
    let mut hit_cols = row().w_full().h(height);
    for b in 0..n {
        let bucket_total: f32 = visible_series
            .iter()
            .map(|(_, vals)| vals.get(b).copied().unwrap_or(0.0))
            .sum();
        let tip = format!(
            "{} · {} · {} turns",
            data.buckets[b].full_label,
            format_measure_compact(data.measure, bucket_total),
            data.buckets[b].turns
        );
        hit_cols = hit_cols.child(
            el().grow(1.0)
                .min_w(0.0)
                .h(height)
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |w: &mut Window| {
                    w.prototype_metrics.toggle_bucket(b);
                }),
        );
    }

    let y_ticks = col()
        .w(44.0)
        .h(height)
        .justify_between()
        .items_end()
        .pr(8.0)
        .child(
            text(format_measure_compact(data.measure, max_val))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        )
        .child(
            text(format_measure_compact(data.measure, max_val * 0.5))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        )
        .child(text("0").font(kit.ty.small).color(c.text_faint).nowrap());

    let plot = el()
        .grow(1.0)
        .min_w(0.0)
        .h(height)
        .child(chart_canvas)
        .child(hit_cols.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)));

    let mut x_labels = row().w_full().pl(44.0).pt(6.0).justify_between();
    for b in data.buckets.iter().filter(|b| !b.short_label.is_empty()) {
        x_labels = x_labels.child(
            text(b.short_label.clone())
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        );
    }

    col()
        .w_full()
        .min_w(0.0)
        .child(row().w_full().min_w(0.0).child(y_ticks).child(plot))
        .child(x_labels)
}

/// GPU-drawn Donut / Ring chart rendered with filled annular-sector polygons (zero stroke-join
/// artifacts) showing proportional slices with a center total readout.
pub(crate) fn donut_chart(
    slices: Vec<(Color, f32)>,
    diameter: f32,
    thickness: f32,
    center_value: String,
    center_caption: String,
    kit: &Kit,
) -> El {
    let track = kit.c.layer_03;
    let total: f32 = slices
        .iter()
        .map(|(_, v)| v.max(0.0))
        .sum::<f32>()
        .max(0.001);

    let ring = canvas_with(move |size, _| {
        let [w, h] = size;
        let cx = w * 0.5;
        let cy = h * 0.5;
        let outer_r = (w.min(h) * 0.5 - 2.0).max(12.0);
        let inner_r = (outer_r - thickness).max(6.0);
        let mut shape = Shape::new();

        // Helper to build a clean closed annular sector polygon from `a0` to `a1`.
        let sector = |a0: f32, a1: f32| -> Vec<[f32; 2]> {
            let sweep = (a1 - a0).max(0.01);
            let steps = ((sweep / 0.06).ceil() as usize).clamp(4, 64);
            let mut pts = Vec::with_capacity((steps + 1) * 2);
            for i in 0..=steps {
                let a = a0 + sweep * (i as f32 / steps as f32);
                pts.push([cx + outer_r * a.cos(), cy + outer_r * a.sin()]);
            }
            for i in (0..=steps).rev() {
                let a = a0 + sweep * (i as f32 / steps as f32);
                pts.push([cx + inner_r * a.cos(), cy + inner_r * a.sin()]);
            }
            pts
        };

        // Subtle background ring track drawn in two half-annuli.
        shape = shape
            .fill(sector(0.0, std::f32::consts::PI), track)
            .fill(sector(std::f32::consts::PI, std::f32::consts::TAU), track);

        let mut start = -std::f32::consts::FRAC_PI_2;
        let gap_rad = if slices.len() > 1 { 0.045 } else { 0.0 };
        for &(color, value) in &slices {
            let frac = (value / total).clamp(0.0, 1.0);
            let sweep = (frac * std::f32::consts::TAU - gap_rad).max(0.025);
            shape = shape.fill(sector(start, start + sweep), color);
            start += frac * std::f32::consts::TAU;
        }
        shape
    })
    .size(diameter, diameter);

    let center_overlay = col()
        .size(diameter, diameter)
        .center()
        .gap(1.0)
        .child(
            text(center_value)
                .font(kit.ty.body_medium)
                .color(kit.c.text_base)
                .nowrap(),
        )
        .child(
            text(center_caption)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .nowrap(),
        );

    el().size(diameter, diameter)
        .child(ring)
        .child(center_overlay.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)))
}

/// Interactive 7×24 weekday × hour heatmap. Clicking any cell selects it and displays its
/// exact weekday, hour, turns, tokens, and cost readout.
pub(crate) fn weekday_heatmap(
    cells: &[[HeatCell; 24]; 7],
    peak: (usize, usize, u32),
    selected: Option<(usize, usize)>,
    cell_radius: f32,
    cell_height: f32,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let ramp = &styles.charts.heatmap;
    let busiest = peak.2.max(1);

    // Hour header row (00, 04, 08, 12, 16, 20).
    let mut header = row().w_full().pl(34.0).pb(4.0).gap(3.0);
    for h in 0..24 {
        let label = if h % 4 == 0 {
            format!("{h:02}")
        } else {
            String::new()
        };
        header = header.child(
            el().grow(1.0)
                .min_w(0.0)
                .child(text(label).font(kit.ty.small).color(c.text_faint).nowrap()),
        );
    }

    let mut grid = col().w_full().gap(3.0).child(header);
    for (d, day_row) in cells.iter().enumerate() {
        let mut line = row().w_full().center_y().gap(3.0).child(
            el().w(31.0).child(
                text(DAY_NAMES[d])
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .nowrap(),
            ),
        );
        for (h, cell) in day_row.iter().enumerate() {
            let level = if cell.turns == 0 {
                0
            } else {
                (((cell.turns as f32 / busiest as f32) * 4.0).ceil() as usize).clamp(1, 4)
            };
            let is_sel = selected == Some((d, h));
            let tip = if cell.turns == 0 {
                format!("{} {h:02}:00–{:02}:00 · no turns", DAY_NAMES[d], h + 1)
            } else {
                format!(
                    "{} {h:02}:00–{:02}:00 · {} turns · {}K tokens · {}",
                    DAY_NAMES[d],
                    h + 1,
                    cell.turns,
                    cell.tokens_k,
                    format_usd(cell.cost_usd)
                )
            };
            let mut box_el = el()
                .grow(1.0)
                .min_w(0.0)
                .h(cell_height)
                .radius(cell_radius)
                .fill(ramp[level])
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |w: &mut Window| {
                    w.prototype_metrics.toggle_heatmap_cell(d, h);
                });
            if is_sel {
                box_el = box_el.border(1.5, c.text_base);
            }
            line = line.child(box_el);
        }
        grid = grid.child(line);
    }

    // Footer: either selected cell readout OR legend + peak callout.
    let footer = if let Some((d, h)) = selected {
        let cell = cells[d][h];
        let summary = if cell.turns == 0 {
            format!("{} {h:02}:00–{:02}:00 · no turns", DAY_NAMES[d], h + 1)
        } else {
            format!(
                "{} {h:02}:00–{:02}:00 · {} turns · {}K tokens · {}",
                DAY_NAMES[d],
                h + 1,
                format_count(cell.turns),
                format_count(cell.tokens_k),
                format_usd(cell.cost_usd)
            )
        };
        row()
            .w_full()
            .pt(6.0)
            .justify_between()
            .center_y()
            .child(text(summary).font(kit.ty.small_medium).color(c.text_base))
            .child(
                text("Clear")
                    .font(kit.ty.small)
                    .color(c.text_accent)
                    .cursor(Cursor::Pointer)
                    .on_press(|w: &mut Window| {
                        w.prototype_metrics.selected_heatmap = None;
                    }),
            )
    } else {
        let mut swatches = row()
            .gap(3.0)
            .center_y()
            .child(text("Fewer").font(kit.ty.small).color(c.text_faint).pr(2.0));
        for &color in ramp {
            swatches = swatches.child(el().size(10.0, 10.0).radius(2.0).fill(color));
        }
        swatches = swatches.child(text("More").font(kit.ty.small).color(c.text_faint).pl(2.0));

        let peak_text = format!(
            "Peak {} {:02}:00 ({} turns)",
            DAY_NAMES[peak.0], peak.1, peak.2
        );
        row()
            .w_full()
            .pt(6.0)
            .justify_between()
            .center_y()
            .child(swatches)
            .child(text(peak_text).font(kit.ty.small).color(c.text_muted))
    };

    grid.child(footer)
}

/// 8-bin vertical histogram of turn settle durations with clickable bin selection.
pub(crate) fn turn_duration_histogram(
    bins: [u32; 8],
    selected_bin: Option<usize>,
    height: f32,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let bar_color = styles.charts.series_color(0);
    let max_bin = bins.iter().copied().max().unwrap_or(1).max(1);
    let total: u32 = bins.iter().sum::<u32>().max(1);

    let mut bars = row().w_full().h(height).gap(5.0).items_end();
    for (idx, count) in bins.into_iter().enumerate() {
        let frac = count as f32 / max_bin as f32;
        let bar_h = (frac * (height - 4.0)).max(if count > 0 { 3.0 } else { 1.0 });
        let is_sel = selected_bin == Some(idx);
        let pct = ((count as f32 / total as f32) * 100.0).round() as u32;
        let tip = format!(
            "{} · {} turns ({pct}%)",
            DURATION_BIN_LABELS[idx],
            format_count(count)
        );
        let fill = if is_sel {
            c.text_base
        } else if selected_bin.is_some() {
            bar_color.alpha(0.45)
        } else {
            bar_color
        };
        bars = bars.child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .h(height)
                .justify_end()
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |w: &mut Window| {
                    w.prototype_metrics.selected_duration_bin =
                        if w.prototype_metrics.selected_duration_bin == Some(idx) {
                            None
                        } else {
                            Some(idx)
                        };
                })
                .child(el().w_full().h(bar_h).radius(2.5).fill(fill)),
        );
    }

    let mut labels = row().w_full().gap(5.0).pt(4.0);
    for (idx, lbl) in DURATION_BIN_LABELS.iter().enumerate() {
        let is_sel = selected_bin == Some(idx);
        labels = labels.child(
            row().grow(1.0).min_w(0.0).justify_center().child(
                text((*lbl).to_owned())
                    .font(kit.ty.small)
                    .color(if is_sel { c.text_base } else { c.text_faint })
                    .nowrap(),
            ),
        );
    }

    let mut out = col().w_full().child(bars).child(labels);
    if let Some(idx) = selected_bin {
        let count = bins[idx];
        let pct = ((count as f32 / total as f32) * 100.0).round() as u32;
        out = out.child(
            text(format!(
                "{} · {} turns ({pct}%)",
                DURATION_BIN_LABELS[idx],
                format_count(count)
            ))
            .font(kit.ty.small_medium)
            .color(c.text_base)
            .pt(4.0),
        );
    }
    out
}

/// Compact mini-sparkline bars for Bento stat cards (non-interactive visual accent).
pub(crate) fn mini_sparkline_bars(values: &[u32], height: f32, color: Color) -> El {
    let max_v = values.iter().copied().max().unwrap_or(1).max(1) as f32;
    let mut r = row().w_full().h(height).gap(2.5).items_end();
    for &v in values {
        let h = ((v as f32 / max_v) * height).max(if v > 0 { 2.0 } else { 1.0 });
        r = r.child(el().grow(1.0).min_w(0.0).h(h).radius(1.5).fill(color));
    }
    r
}

/// Token composition stacked ribbon bar + legend naming Fresh input, Cache reads, Cache writes,
/// and Output (with reasoning share).
pub(crate) fn token_mix_strip(mix: &TokenMix, compact: bool, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let colors = styles.charts.token_mix;
    let parts = [
        ("Fresh input", mix.fresh_input_pct, colors[0]),
        ("Cache reads", mix.cache_read_pct, colors[1]),
        ("Cache writes", mix.cache_write_pct, colors[2]),
        ("Output", mix.output_pct, colors[3]),
    ];

    let mut bar = row()
        .w_full()
        .h(if compact { 7.0 } else { 9.0 })
        .radius(999.0)
        .clip_rounded(999.0)
        .fill(c.layer_02)
        .gap(1.5);
    for &(_, pct, color) in &parts {
        if pct > 0.0 {
            bar = bar.child(el().grow(pct).h_full().fill(color));
        }
    }

    let mut legend = row()
        .w_full()
        .flex_wrap()
        .gap(if compact { 10.0 } else { 14.0 })
        .pt(6.0);
    for (idx, &(label, pct, color)) in parts.iter().enumerate() {
        let text_val = if idx == 3 {
            format!(
                "{label} {:.0}% ({:.0}% reasoning)",
                pct, mix.reasoning_of_output_pct
            )
        } else {
            format!("{label} {:.0}%", pct)
        };
        legend = legend.child(
            row()
                .gap(5.0)
                .center_y()
                .child(el().size(7.0, 7.0).radius(2.0).fill(color))
                .child(
                    text(text_val)
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .nowrap(),
                ),
        );
    }

    col().w_full().child(bar).child(legend)
}

/// Simple proportional horizontal bar (track + filled bar) for ranked breakdowns.
pub(crate) fn share_bar(fraction: f32, height: f32, fill: Color, kit: &Kit) -> El {
    let f = fraction.clamp(0.0, 1.0);
    let rem = (1.0 - f).max(0.0);
    let mut track = row()
        .w_full()
        .h(height)
        .radius(999.0)
        .clip_rounded(999.0)
        .fill(kit.c.layer_02);
    if f > 0.0 {
        track = track.child(el().grow(f).min_w(3.0).h(height).radius(999.0).fill(fill));
    }
    if rem > 0.001 {
        track = track.child(el().grow(rem).h(height));
    }
    track
}

/// Status pill badge for period-over-period delta (`▲ 18%`, `▼ 6%`, `▲ 4 pts`).
pub(crate) fn delta_badge(label: String, positive_is_good: bool, raw_delta: i32, kit: &Kit) -> El {
    let c = &kit.c;
    let (bg, fg) = if raw_delta == 0 {
        (c.layer_02, c.text_muted)
    } else {
        let is_good = (raw_delta > 0) == positive_is_good;
        if is_good {
            (c.success.bg, c.success.fg)
        } else {
            (c.warning.bg, c.warning.fg)
        }
    };
    row()
        .px(6.0)
        .py(1.5)
        .radius(999.0)
        .fill(bg)
        .center_y()
        .child(text(label).font(kit.ty.small_medium).color(fg).nowrap())
}

/// Helper to read the active bucket total for a given measure.
pub(crate) fn bucket_value(data: &MetricsDataset, bucket: usize, measure: MetricsMeasure) -> f32 {
    let b = &data.buckets[bucket];
    match measure {
        MetricsMeasure::Cost => b.cost_usd,
        MetricsMeasure::Tokens => b.tokens_m,
        MetricsMeasure::Sessions => b.sessions as f32,
    }
}
