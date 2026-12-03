//! GPU-rendered vector charts and visual meters for the desktop Metrics view.
//!
//! All colours come strictly from [`Styles`] (`kit.c` and `charts`); no colour is ever
//! constructed directly in this module.

use std::collections::HashSet;

use rune::{Color, Cursor, El, LineCap, Path, Shape, canvas_with, col, el, row, text};
use rune_kit::Kit;
use shaman_client_model::metrics::MetricsMeasure;
use shaman_protocol::UsageMetricsAggregate;

use crate::theme::Styles;
use crate::window::Window;

use super::calendar::RangeBuckets;
use super::report::{
    DAY_NAMES, DURATION_BIN_LABELS, Heatmap, Series, SeriesId, compact_count, format_axis_tick,
    format_figure, grouped_count, share_label, stated_cost,
};

/// Computes a rounded chart y-axis ceiling across visible (non-hidden) series.
fn visible_stack_max(
    bucket_count: usize,
    series: &[Series],
    hidden: &HashSet<SeriesId>,
    measure: MetricsMeasure,
) -> f64 {
    let mut peak = 0u64;
    for b in 0..bucket_count {
        let mut sum = 0u64;
        for s in series {
            if !hidden.contains(&s.id) {
                sum = sum.saturating_add(s.figures.get(b).map_or(0, |f| f.value));
            }
        }
        peak = peak.max(sum);
    }
    let min_step = match measure {
        MetricsMeasure::Cost => 10_000_000.0, // $0.01
        MetricsMeasure::Tokens | MetricsMeasure::Sessions => 1.0,
    };
    nice_ceil((peak as f64).max(min_step))
}

fn nice_ceil(v: f64) -> f64 {
    let exp = v.log10().floor();
    let mag = 10.0f64.powf(exp);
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

/// Computes indices of x-axis ticks to label cleanly without crowding.
fn x_tick_indices(count: usize) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    if count <= 7 {
        return (0..count).collect();
    }
    let target = 5usize;
    let last = count - 1;
    let mut out = Vec::with_capacity(target);
    for step in 0..target {
        let idx = (step * last + (target - 1) / 2) / (target - 1);
        if out.last().copied() != Some(idx) {
            out.push(idx);
        }
    }
    out
}

/// Interactive stacked vertical bar chart over real `RangeBuckets` and `Series`.
pub(crate) fn stacked_bar_chart(
    buckets: &RangeBuckets,
    series: &[Series],
    hidden: &HashSet<SeriesId>,
    selected_bucket: Option<usize>,
    measure: MetricsMeasure,
    height: f32,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let charts = &styles.charts;
    let n = buckets.buckets.len().max(1);
    let max_val = visible_stack_max(n, series, hidden, measure);

    let visible: Vec<(Color, Vec<u64>)> = series
        .iter()
        .filter(|s| !hidden.contains(&s.id))
        .map(|s| {
            (
                s.tone.color(charts),
                s.figures.iter().map(|f| f.value).collect(),
            )
        })
        .collect();

    let grid_color = c.border_muted;
    let axis_color = c.border_base;
    let highlight_fill = c.layer_02;
    let selected_ring = c.border_focus;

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
    let radius = if n > 20 { 2.0 } else { 3.0 };
    let mut columns = row().w_full().h(height).gap(bar_gap).items_end().px(2.0);

    for b in 0..buckets.buckets.len() {
        let is_selected = selected_bucket == Some(b);
        let bucket_total: u64 = visible
            .iter()
            .map(|(_, vals)| vals.get(b).copied().unwrap_or(0))
            .sum();
        let bar_h =
            (((bucket_total as f64 / max_val) as f32) * (height - 4.0)).clamp(0.0, height - 4.0);
        let tip = format!(
            "{} · {}",
            buckets.full_label(b),
            format_axis_tick(measure, bucket_total as f64)
        );

        let mut stack = col()
            .w_full()
            .h(bar_h.max(if bucket_total > 0 { 2.0 } else { 0.0 }))
            .radius(radius)
            .clip_rounded(radius);

        for (color, vals) in visible.iter().rev() {
            let v = vals.get(b).copied().unwrap_or(0);
            if v > 0 {
                let seg_h = (v as f64 / bucket_total.max(1) as f64) as f32 * bar_h;
                let fill = if selected_bucket.is_some() && !is_selected {
                    color.alpha(0.42)
                } else {
                    *color
                };
                stack = stack.child(el().w_full().h(seg_h.max(1.5)).fill(fill));
            }
        }

        let mut slot = col()
            .key(format!("metrics-bucket-{b}"))
            .role("button")
            .label(tip.clone())
            .grow(1.0)
            .min_w(0.0)
            .h(height)
            .justify_end()
            .items_center()
            .cursor(Cursor::Pointer)
            .help(tip)
            .on_press(move |w: &mut Window| {
                w.metrics.toggle_bucket(b);
            });

        if is_selected {
            slot = slot
                .fill(highlight_fill)
                .radius(4.0)
                .border(1.0, selected_ring);
        }

        columns = columns.child(slot.child(stack));
    }

    let y_ticks = col()
        .w(46.0)
        .h(height)
        .justify_between()
        .items_end()
        .pr(8.0)
        .child(
            text(format_axis_tick(measure, max_val))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        )
        .child(
            text(format_axis_tick(measure, max_val * 2.0 / 3.0))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        )
        .child(
            text(format_axis_tick(measure, max_val / 3.0))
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

    let mut x_labels = row().w_full().pl(46.0).pt(6.0).justify_between();
    for idx in x_tick_indices(buckets.buckets.len()) {
        x_labels = x_labels.child(
            text(buckets.tick_label(idx))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        );
    }

    col()
        .key("metrics-chart-bars")
        .w_full()
        .min_w(0.0)
        .child(row().w_full().min_w(0.0).child(y_ticks).child(plot_area))
        .child(x_labels)
}

/// Smooth GPU-rendered vector stacked area chart with clickable bucket hit columns.
pub(crate) fn trend_area_chart(
    buckets: &RangeBuckets,
    series: &[Series],
    hidden: &HashSet<SeriesId>,
    selected_bucket: Option<usize>,
    measure: MetricsMeasure,
    height: f32,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let charts = &styles.charts;
    let n = buckets.buckets.len().max(1);
    let max_val = visible_stack_max(n, series, hidden, measure);

    let visible: Vec<(Color, Vec<u64>)> = series
        .iter()
        .filter(|s| !hidden.contains(&s.id))
        .map(|s| {
            (
                s.tone.color(charts),
                s.figures.iter().map(|f| f.value).collect(),
            )
        })
        .collect();

    let mut cumulative: Vec<Vec<f64>> = Vec::with_capacity(visible.len());
    for (idx, (_, vals)) in visible.iter().enumerate() {
        let mut layer = vec![0.0f64; n];
        for (b, slot) in layer.iter_mut().enumerate() {
            let prev = if idx == 0 {
                0.0
            } else {
                cumulative[idx - 1][b]
            };
            *slot = prev + vals.get(b).copied().unwrap_or(0) as f64;
        }
        cumulative.push(layer);
    }

    let layer_colors: Vec<Color> = visible.iter().map(|(col, _)| *col).collect();
    let grid_color = c.border_muted;
    let axis_color = c.border_base;
    let marker_color = c.text_base;
    let marker_bg = c.bg_base;

    let chart_canvas = canvas_with(move |size, _| {
        let [w, h] = size;
        let pad_top = 8.0f32;
        let usable_h = (h - pad_top).max(1.0);
        let mut shape = Shape::new();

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
        let y_of = |val: f64| -> f32 {
            pad_top + usable_h * (1.0 - (val / max_val).clamp(0.0, 1.0) as f32)
        };

        for (layer_idx, layer) in cumulative.iter().enumerate().rev() {
            let color = layer_colors[layer_idx];
            let pts: Vec<[f32; 2]> = (0..n).map(|i| [x_of(i), y_of(layer[i])]).collect();
            if pts.len() >= 2 {
                let mut path = Path::new().move_to([pts[0][0], h]).line_to(pts[0]);
                for pair in pts.windows(2) {
                    let mid_x = (pair[0][0] + pair[1][0]) * 0.5;
                    path = path.cubic_to([mid_x, pair[0][1]], [mid_x, pair[1][1]], pair[1]);
                }
                path = path.line_to([pts[pts.len() - 1][0], h]).close();
                let alpha = if layer_idx + 1 == cumulative.len() {
                    0.22
                } else {
                    0.28
                };
                shape = shape.fill_path(&path, color.alpha(alpha));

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
            } else if let Some(&pt) = pts.first() {
                // Single-bucket report (e.g. All time in first month): draw a clean pillar bar.
                let bar_w = (w * 0.14).clamp(16.0, 48.0);
                shape = shape.rounded_rect(
                    [pt[0] - bar_w * 0.5, pt[1], bar_w, (h - pt[1]).max(2.0)],
                    3.0,
                    color,
                );
            }
        }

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

    let mut hit_cols = row().w_full().h(height);
    for b in 0..buckets.buckets.len() {
        let bucket_total: u64 = visible
            .iter()
            .map(|(_, vals)| vals.get(b).copied().unwrap_or(0))
            .sum();
        let tip = format!(
            "{} · {}",
            buckets.full_label(b),
            format_axis_tick(measure, bucket_total as f64)
        );
        hit_cols = hit_cols.child(
            el().key(format!("metrics-bucket-{b}"))
                .role("button")
                .label(tip.clone())
                .grow(1.0)
                .min_w(0.0)
                .h(height)
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |w: &mut Window| {
                    w.metrics.toggle_bucket(b);
                }),
        );
    }

    let y_ticks = col()
        .w(46.0)
        .h(height)
        .justify_between()
        .items_end()
        .pr(8.0)
        .child(
            text(format_axis_tick(measure, max_val))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        )
        .child(
            text(format_axis_tick(measure, max_val * 0.5))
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

    let mut x_labels = row().w_full().pl(46.0).pt(6.0).justify_between();
    for idx in x_tick_indices(buckets.buckets.len()) {
        x_labels = x_labels.child(
            text(buckets.tick_label(idx))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap(),
        );
    }

    col()
        .key("metrics-chart-area")
        .w_full()
        .min_w(0.0)
        .child(row().w_full().min_w(0.0).child(y_ticks).child(plot))
        .child(x_labels)
}

/// Silky-smooth GPU annular Donut / Ring chart rendered from filled sector polygons.
pub(crate) fn donut_chart(
    slices: Vec<(Color, f64)>,
    diameter: f32,
    thickness: f32,
    center_value: String,
    center_caption: String,
    kit: &Kit,
) -> El {
    let track = kit.c.layer_03;
    let total: f64 = slices.iter().map(|(_, v)| v.max(0.0)).sum();

    let ring = canvas_with(move |size, _| {
        let [w, h] = size;
        let cx = w * 0.5;
        let cy = h * 0.5;
        let outer_r = (w.min(h) * 0.5 - 2.0).max(12.0);
        let inner_r = (outer_r - thickness).max(6.0);
        let mut shape = Shape::new();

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

        shape = shape
            .fill(sector(0.0, std::f32::consts::PI), track)
            .fill(sector(std::f32::consts::PI, std::f32::consts::TAU), track);

        if total > 0.0 {
            let non_zero = slices.iter().filter(|(_, v)| *v > 0.0).count();
            let gap_rad = if non_zero > 1 { 0.045 } else { 0.0 };
            let mut start = -std::f32::consts::FRAC_PI_2;
            for &(color, value) in &slices {
                if value <= 0.0 {
                    continue;
                }
                let frac = (value / total).clamp(0.0, 1.0) as f32;
                let sweep = (frac * std::f32::consts::TAU - gap_rad).max(0.025);
                shape = shape.fill(sector(start, start + sweep), color);
                start += frac * std::f32::consts::TAU;
            }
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

    el().key("metrics-donut")
        .size(diameter, diameter)
        .child(ring)
        .child(center_overlay.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)))
}

/// Interactive 7×24 weekday × hour heatmap.
pub(crate) fn weekday_heatmap(
    heatmap: &Heatmap,
    selected: Option<(usize, usize)>,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let ramp = &styles.charts.heatmap;
    let peak = heatmap.peak();
    let busiest = peak.2.max(1);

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

    let mut grid = col().key("metrics-heatmap").w_full().gap(3.0).child(header);
    for (d, day_row) in heatmap.cells.iter().enumerate() {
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
                (((cell.turns as f64 / busiest as f64) * 4.0).ceil() as usize).clamp(1, 4)
            };
            let is_sel = selected == Some((d, h));
            let tip = format_hour_cell(d, h, cell);
            let mut box_el = el()
                .key(format!("metrics-heat-{d}-{h}"))
                .role("button")
                .label(tip.clone())
                .grow(1.0)
                .min_w(0.0)
                .h(22.0)
                .radius(4.0)
                .fill(ramp[level])
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |w: &mut Window| {
                    w.metrics.toggle_heatmap(d, h);
                });
            if is_sel {
                box_el = box_el.border(1.5, c.text_base);
            }
            line = line.child(box_el);
        }
        grid = grid.child(line);
    }

    let footer = if let Some((d, h)) = selected {
        row()
            .w_full()
            .pt(6.0)
            .justify_between()
            .center_y()
            .child(
                text(format_hour_cell(d, h, &heatmap.cells[d][h]))
                    .font(kit.ty.small_medium)
                    .color(c.text_base),
            )
            .child(
                text("Clear")
                    .key("metrics-heatmap-clear")
                    .role("button")
                    .label("Clear selected hour")
                    .font(kit.ty.small)
                    .color(c.text_accent)
                    .cursor(Cursor::Pointer)
                    .on_press(|w: &mut Window| {
                        w.metrics.selected_heatmap = None;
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

        let peak_text = if peak.2 > 0 {
            format!(
                "Peak {} {:02}:00 ({} turns)",
                DAY_NAMES[peak.0],
                peak.1,
                grouped_count(peak.2)
            )
        } else {
            String::new()
        };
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

fn format_hour_cell(day: usize, hour: usize, cell: &super::report::HourCell) -> String {
    let mut parts = vec![format!(
        "{} {:02}:00–{:02}:00",
        DAY_NAMES[day],
        hour,
        hour + 1
    )];
    if cell.turns == 0 {
        parts.push("no turns".to_owned());
        return parts.join(" · ");
    }
    parts.push(if cell.turns == 1 {
        "1 turn".to_owned()
    } else {
        format!("{} turns", grouped_count(cell.turns))
    });
    if let Some(tokens) = cell.tokens {
        parts.push(format!("{} tokens", compact_count(tokens)));
    }
    if cell.cost.counts_work() {
        parts.push(stated_cost(cell.cost));
    }
    parts.join(" · ")
}

/// Interactive 8-bin vertical histogram of turn settle durations.
pub(crate) fn turn_duration_histogram(
    bins: [u64; 8],
    selected_bin: Option<usize>,
    height: f32,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let bar_color = styles.charts.series_color(0);
    let max_bin = bins.iter().copied().max().unwrap_or(1).max(1);
    let total: u64 = bins.iter().sum::<u64>().max(1);

    let mut bars = row().w_full().h(height).gap(5.0).items_end();
    for (idx, count) in bins.into_iter().enumerate() {
        let frac = (count as f64 / max_bin as f64) as f32;
        let bar_h = (frac * (height - 4.0)).max(if count > 0 { 3.0 } else { 1.0 });
        let is_sel = selected_bin == Some(idx);
        let tip = format!(
            "{} · {} turns ({})",
            DURATION_BIN_LABELS[idx],
            grouped_count(count),
            share_label(count, total)
        );
        let fill = if is_sel {
            c.text_base
        } else if selected_bin.is_some() {
            bar_color.alpha(0.42)
        } else {
            bar_color
        };
        bars = bars.child(
            col()
                .key(format!("metrics-duration-bin-{idx}"))
                .role("button")
                .label(tip.clone())
                .grow(1.0)
                .min_w(0.0)
                .h(height)
                .justify_end()
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |w: &mut Window| {
                    w.metrics.toggle_duration_bin(idx);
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
        out = out.child(
            text(format!(
                "{} · {} turns ({})",
                DURATION_BIN_LABELS[idx],
                grouped_count(count),
                share_label(count, total)
            ))
            .font(kit.ty.small_medium)
            .color(c.text_base)
            .pt(4.0),
        );
    }
    out
}

/// Token composition stacked ribbon bar + legend directly from a [`UsageMetricsAggregate`].
pub(crate) fn token_mix_strip(aggregate: &UsageMetricsAggregate, styles: &Styles) -> Option<El> {
    let kit = &styles.kit;
    let c = &kit.c;
    let colors = styles.charts.token_mix;
    let raw_parts: [(&str, Option<u64>, Color); 4] = [
        ("Fresh input", aggregate.fresh_input_tokens, colors[0]),
        ("Cache reads", aggregate.cache_read_tokens, colors[1]),
        ("Cache writes", aggregate.cache_write_tokens, colors[2]),
        ("Output", aggregate.output_tokens, colors[3]),
    ];
    let whole: u64 = raw_parts
        .iter()
        .filter_map(|(_, v, _)| *v)
        .fold(0u64, u64::saturating_add);
    if whole == 0 {
        return None;
    }

    let mut bar = row()
        .w_full()
        .h(7.0)
        .radius(999.0)
        .clip_rounded(999.0)
        .fill(c.layer_02)
        .gap(1.5);
    let mut legend = row().w_full().flex_wrap().gap(10.0).pt(6.0);

    for (idx, (label, part, color)) in raw_parts.into_iter().enumerate() {
        let Some(val) = part else { continue };
        if val > 0 {
            bar = bar.child(el().grow(val as f32).min_w(2.0).h_full().fill(color));
        }
        let mut caption = format!("{label} {}", share_label(val, whole));
        if idx == 3
            && val > 0
            && let Some(reasoning) = aggregate.reasoning_tokens
        {
            caption.push_str(&format!(
                " ({} reasoning)",
                share_label(reasoning.min(val), val)
            ));
        }
        legend = legend.child(
            row()
                .gap(5.0)
                .center_y()
                .child(el().size(7.0, 7.0).radius(2.0).fill(color))
                .child(
                    text(caption)
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .nowrap(),
                ),
        );
    }

    Some(
        col()
            .key("metrics-token-mix")
            .w_full()
            .child(bar)
            .child(legend),
    )
}

/// Simple proportional horizontal bar.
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

/// Compact pill badge for period-over-period deltas (`▲ 18%`, `▼ 6%`, `▲ 4 pts`).
pub(crate) fn delta_badge(label: String, positive_is_good: bool, raw_delta: i64, kit: &Kit) -> El {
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

/// Formats a series figure for tooltips and inspector rows.
pub(crate) fn format_series_figure(measure: MetricsMeasure, fig: super::report::Figure) -> String {
    format_figure(measure, fig)
}
