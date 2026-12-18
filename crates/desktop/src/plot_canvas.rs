use crate::tokens::{Palette, with_alpha};
use gpui_kit::{
    Bounds, Hsla, PathBuilder, Pixels, Point, Window, fill, point, px, quad, size,
};
use myplot_contract::{SeriesKey, TimeWindow, YAxisSlot};
use myplot_viewport::{M4Segment, ViewportState};

/// Render-ready downsampled curve passed into the GPUI `canvas` paint closure.
#[derive(Clone)]
pub struct PlottedSeries {
    pub key: SeriesKey,
    pub legend_label: String,
    pub short_label: String,
    pub unit: Option<String>,
    pub y_axis: YAxisSlot,
    pub color: Hsla,
    pub dashed: bool,
    pub selected: bool,
    pub stale: bool,
    pub fill_area: bool,
    pub segments: Vec<M4Segment>,
    pub crosshair_value: Option<(usize, i64, f64)>,
}

/// Complete snapshot painted in a single GPU pass inside `ScientificPlot`.
#[derive(Clone)]
pub struct PlotFrame {
    pub palette: Palette,
    pub viewport: ViewportState,
    pub series: Vec<PlottedSeries>,
    pub work_window: Option<TimeWindow>,
    pub box_drag: Option<(f64, f64)>,
    pub hover_x_norm: Option<f64>,
}

/// Paint the entire scientific plot canvas (grids, zero baseline, work window band, subtle density area fill,
/// M4 polylines with solid/dashed strokes, crosshair dashed line & crisp circular dots).
pub fn paint_scientific_plot(bounds: Bounds<Pixels>, frame: &PlotFrame, window: &mut Window) {
    let origin = bounds.origin;
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    if w <= 2.0 || h <= 2.0 {
        return;
    }

    let p = frame.palette;

    // 1. Canvas background
    window.paint_quad(fill(bounds, p.canvas));

    // 2. Subtle Minor Grid (1px hairline)
    {
        let mut pb = PathBuilder::stroke(px(1.0));
        for i in 0..5 {
            let fy = (i as f32 + 0.5) / 5.0 * h;
            pb.move_to(point(origin.x, origin.y + px(fy)));
            pb.line_to(point(origin.x + px(w), origin.y + px(fy)));
        }
        for i in 0..6 {
            let fx = (i as f32 + 0.5) / 6.0 * w;
            pb.move_to(point(origin.x + px(fx), origin.y));
            pb.line_to(point(origin.x + px(fx), origin.y + px(h)));
        }
        if let Ok(path) = pb.build() {
            window.paint_path(path, p.grid_minor);
        }
    }

    // 3. Major Grid (1px hairline)
    {
        let mut pb = PathBuilder::stroke(px(1.0));
        for i in 1..5 {
            let fy = (i as f32) / 5.0 * h;
            pb.move_to(point(origin.x, origin.y + px(fy)));
            pb.line_to(point(origin.x + px(w), origin.y + px(fy)));
        }
        for i in 1..6 {
            let fx = (i as f32) / 6.0 * w;
            pb.move_to(point(origin.x + px(fx), origin.y));
            pb.line_to(point(origin.x + px(fx), origin.y + px(h)));
        }
        if let Ok(path) = pb.build() {
            window.paint_path(path, p.grid_major);
        }
    }

    // 4. Zero Baseline (Y1 = 0.0) when visible in Y1 range
    let zero_ny = frame.viewport.y1.value_to_norm_y(0.0);
    if (0.0..=1.0).contains(&zero_ny) {
        let zy = origin.y + px((zero_ny as f32) * h);
        let mut pb = PathBuilder::stroke(px(1.0)).dash_array(&[px(4.0), px(4.0)]);
        pb.move_to(point(origin.x, zy));
        pb.line_to(point(origin.x + px(w), zy));
        if let Ok(path) = pb.build() {
            window.paint_path(path, p.zero_line);
        }
    }

    // 5. Explicit Work Window Band (or live box-selection preview)
    if let Some(win) = frame.work_window {
        let nx0 = frame.viewport.time_to_norm_x(win.t_start_ms).clamp(0.0, 1.0) as f32;
        let nx1 = frame.viewport.time_to_norm_x(win.t_end_ms).clamp(0.0, 1.0) as f32;
        if nx1 > nx0 {
            let band_bounds = Bounds::new(
                point(origin.x + px(nx0 * w), origin.y),
                size(px((nx1 - nx0) * w), px(h)),
            );
            window.paint_quad(fill(band_bounds, with_alpha(p.primary, 0.055)));
            let mut pb = PathBuilder::stroke(px(1.0));
            pb.move_to(point(origin.x + px(nx0 * w), origin.y));
            pb.line_to(point(origin.x + px(nx0 * w), origin.y + px(h)));
            pb.move_to(point(origin.x + px(nx1 * w), origin.y));
            pb.line_to(point(origin.x + px(nx1 * w), origin.y + px(h)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, with_alpha(p.primary, 0.45));
            }
        }
    }

    if let Some((a, b)) = frame.box_drag {
        let nx0 = a.min(b).clamp(0.0, 1.0) as f32;
        let nx1 = a.max(b).clamp(0.0, 1.0) as f32;
        if nx1 > nx0 {
            let drag_bounds = Bounds::new(
                point(origin.x + px(nx0 * w), origin.y),
                size(px((nx1 - nx0) * w), px(h)),
            );
            window.paint_quad(fill(drag_bounds, with_alpha(p.amber, 0.12)));
        }
    }

    // 6. Subtle Area Fill under primary Y1 curve (matching Stitch `area-density`)
    let baseline_y = if (0.0..=1.0).contains(&zero_ny) {
        origin.y + px((zero_ny as f32) * h)
    } else {
        origin.y + px(h)
    };

    for s in &frame.series {
        if !s.fill_area || s.segments.is_empty() {
            continue;
        }
        let y_range = frame.viewport.y_range(s.y_axis);
        for seg in &s.segments {
            if seg.points.len() < 2 {
                continue;
            }
            let mut pb = PathBuilder::fill();
            let first = seg.points[0];
            let fx0 = (frame.viewport.time_to_norm_x(first.t_ms) as f32) * w;
            pb.move_to(point(origin.x + px(fx0), baseline_y));
            for pt in &seg.points {
                let fx = (frame.viewport.time_to_norm_x(pt.t_ms) as f32) * w;
                let fy = (y_range.value_to_norm_y(pt.value) as f32) * h;
                pb.line_to(point(origin.x + px(fx), origin.y + px(fy)));
            }
            let last = *seg.points.last().unwrap();
            let fx_last = (frame.viewport.time_to_norm_x(last.t_ms) as f32) * w;
            pb.line_to(point(origin.x + px(fx_last), baseline_y));
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, with_alpha(s.color, 0.055));
            }
        }
    }

    // 7. Scientific Polylines (M4 downsampled, gap-split, solid or dashed)
    for s in &frame.series {
        let y_range = frame.viewport.y_range(s.y_axis);
        let stroke_w = if s.selected { 2.4 } else { 1.35 };
        let color = if s.stale {
            with_alpha(p.on_surface_subtle, 0.55)
        } else {
            s.color
        };

        for seg in &s.segments {
            if seg.points.len() < 2 {
                continue;
            }
            // Subtle selection halo behind the active curve
            if s.selected {
                let mut halo = PathBuilder::stroke(px(5.5));
                let first = seg.points[0];
                let fx0 = (frame.viewport.time_to_norm_x(first.t_ms) as f32) * w;
                let fy0 = (y_range.value_to_norm_y(first.value) as f32) * h;
                halo.move_to(point(origin.x + px(fx0), origin.y + px(fy0)));
                for pt in &seg.points[1..] {
                    let fx = (frame.viewport.time_to_norm_x(pt.t_ms) as f32) * w;
                    let fy = (y_range.value_to_norm_y(pt.value) as f32) * h;
                    halo.line_to(point(origin.x + px(fx), origin.y + px(fy)));
                }
                if let Ok(path) = halo.build() {
                    window.paint_path(path, with_alpha(color, 0.22));
                }
            }

            let mut pb = if s.dashed {
                PathBuilder::stroke(px(stroke_w)).dash_array(&[px(5.0), px(3.0)])
            } else {
                PathBuilder::stroke(px(stroke_w))
            };
            let first = seg.points[0];
            let fx0 = (frame.viewport.time_to_norm_x(first.t_ms) as f32) * w;
            let fy0 = (y_range.value_to_norm_y(first.value) as f32) * h;
            pb.move_to(point(origin.x + px(fx0), origin.y + px(fy0)));
            for pt in &seg.points[1..] {
                let fx = (frame.viewport.time_to_norm_x(pt.t_ms) as f32) * w;
                let fy = (y_range.value_to_norm_y(pt.value) as f32) * h;
                pb.line_to(point(origin.x + px(fx), origin.y + px(fy)));
            }
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
    }

    // 8. Vertical Crosshair Cursor & Crisp Circular Dots
    if let Some(hx) = frame.hover_x_norm {
        let clamped = hx.clamp(0.0, 1.0) as f32;
        let cx = origin.x + px(clamped * w);
        let mut pb = PathBuilder::stroke(px(1.0)).dash_array(&[px(3.0), px(3.0)]);
        pb.move_to(point(cx, origin.y));
        pb.line_to(point(cx, origin.y + px(h)));
        if let Ok(path) = pb.build() {
            window.paint_path(path, with_alpha(p.on_surface_muted, 0.85));
        }

        for s in &frame.series {
            if let Some((_, _, val)) = s.crosshair_value {
                let y_range = frame.viewport.y_range(s.y_axis);
                let ny = y_range.value_to_norm_y(val);
                if (0.0..=1.0).contains(&ny) {
                    let cy = origin.y + px((ny as f32) * h);
                    let r: f32 = if s.selected { 5.0 } else { 4.0 };
                    // Halo ring in canvas background color
                    paint_dot(window, point(cx, cy), r + 1.8, p.canvas);
                    // Crisp dot in curve color
                    paint_dot(window, point(cx, cy), r, s.color);
                }
            }
        }
    }
}

fn paint_dot(window: &mut Window, center: Point<Pixels>, radius: f32, color: Hsla) {
    let d = radius * 2.0;
    let b = Bounds::new(
        point(center.x - px(radius), center.y - px(radius)),
        size(px(d), px(d)),
    );
    window.paint_quad(quad(
        b,
        px(radius),
        color,
        px(0.0),
        gpui_kit::transparent_black(),
        gpui_kit::BorderStyle::Solid,
    ));
}

/// Paint ruler ticks for the bottom X1 (cool blue) or X2 (warm amber) alignment dock tracks.
pub fn paint_ruler_ticks(
    bounds: Bounds<Pixels>,
    color: Hsla,
    bottom_aligned: bool,
    bracket: Option<(f32, f32)>,
    window: &mut Window,
) {
    let origin = bounds.origin;
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    if w <= 4.0 || h <= 4.0 {
        return;
    }

    // Active zoomed viewport bracket on X1 ruler
    if let Some((b0, b1)) = bracket {
        let x0 = b0.clamp(0.0, 1.0) * w;
        let x1 = b1.clamp(0.0, 1.0) * w;
        if x1 > x0 {
            let bb = Bounds::new(
                point(origin.x + px(x0), origin.y),
                size(px(x1 - x0), px(h)),
            );
            window.paint_quad(fill(bb, with_alpha(color, 0.12)));
            let mut pb = PathBuilder::stroke(px(1.0));
            pb.move_to(point(origin.x + px(x0), origin.y));
            pb.line_to(point(origin.x + px(x0), origin.y + px(h)));
            pb.move_to(point(origin.x + px(x1), origin.y));
            pb.line_to(point(origin.x + px(x1), origin.y + px(h)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, with_alpha(color, 0.65));
            }
        }
    }

    // Major ticks every 28px, minor ticks every 7px (exact Stitch repeating-linear-gradient cadence)
    let mut major = PathBuilder::stroke(px(1.0));
    let mut minor = PathBuilder::stroke(px(1.0));
    let mut x = 0.0f32;
    let mut step = 0usize;
    while x < w {
        let (y0, y1) = if step % 4 == 0 {
            if bottom_aligned {
                (h - 7.0, h)
            } else {
                (0.0, 7.0)
            }
        } else if bottom_aligned {
            (h - 4.0, h)
        } else {
            (0.0, 4.0)
        };
        if step % 4 == 0 {
            major.move_to(point(origin.x + px(x), origin.y + px(y0)));
            major.line_to(point(origin.x + px(x), origin.y + px(y1)));
        } else {
            minor.move_to(point(origin.x + px(x), origin.y + px(y0)));
            minor.line_to(point(origin.x + px(x), origin.y + px(y1)));
        }
        x += 7.0;
        step += 1;
    }
    if let Ok(path) = major.build() {
        window.paint_path(path, with_alpha(color, 0.42));
    }
    if let Ok(path) = minor.build() {
        window.paint_path(path, with_alpha(color, 0.18));
    }
}

/// Hit-test visible curves against a pointer click `(nx, ny)` in normalized plot coordinates
/// and return the closest curve within `max_pixel_dist` pixels vertically.
pub fn hit_test_curve(
    frame: &PlotFrame,
    nx: f64,
    ny: f64,
    plot_height_px: f32,
    max_pixel_dist: f32,
) -> Option<(SeriesKey, YAxisSlot)> {
    if plot_height_px <= 1.0 {
        return None;
    }
    let click_t = frame.viewport.norm_x_to_time(nx);
    let click_y_px = (ny as f32) * plot_height_px;
    let mut best: Option<(f32, SeriesKey, YAxisSlot)> = None;

    for s in &frame.series {
        let y_range = frame.viewport.y_range(s.y_axis);
        for seg in &s.segments {
            if seg.points.is_empty() {
                continue;
            }
            let pos = seg.points.partition_point(|pt| pt.t_ms < click_t);
            let cand_idx = if pos == 0 {
                0
            } else if pos >= seg.points.len() {
                seg.points.len() - 1
            } else if (seg.points[pos].t_ms - click_t).abs()
                < (click_t - seg.points[pos - 1].t_ms).abs()
            {
                pos
            } else {
                pos - 1
            };
            let pt = seg.points[cand_idx];
            // Only match if timestamp is reasonably close horizontally (within 3% of viewport width)
            let dt_norm = ((pt.t_ms - click_t).abs() as f64) / (frame.viewport.x_span_ms() as f64);
            if dt_norm > 0.03 {
                continue;
            }
            let pt_y_px = (y_range.value_to_norm_y(pt.value) as f32) * plot_height_px;
            let dist = (pt_y_px - click_y_px).abs();
            if dist <= max_pixel_dist && best.as_ref().is_none_or(|b| dist < b.0) {
                best = Some((dist, s.key.clone(), s.y_axis));
            }
        }
    }

    best.map(|(_, k, y)| (k, y))
}
