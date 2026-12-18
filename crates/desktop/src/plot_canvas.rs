use crate::state::{SeriesMetaLite, WorkbenchState};
use crate::tokens::{Palette, hex_to_hsla, with_alpha};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Bounds, Context, EventEmitter, Hsla, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Path, PathBuilder, Pixels, Point,
    Render, ScrollDelta, ScrollEvent, Styled, Window, canvas, div,
    fill, point, px, quad, size,
};
use myplot_contract::{PlotToolMode, SeriesKey, TimeWindow, YAxisSlot, WheelZoomMode};
use myplot_viewport::{
    M4Segment, ViewportState, crosshair_lookup, format_epoch_ms_hms_tenth, m4_downsample,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Real per-stage frame costs, shared between the canvas (which measures them) and the
/// workbench status bar (which displays them).
#[derive(Debug, Default)]
pub struct PlotTimings {
    /// M4 downsampling of every visible column into screen-ready segments.
    pub m4_ms: Cell<f64>,
    /// `PathBuilder::build()` (lyon stroke tessellation) of the curve polylines.
    pub path_ms: Cell<f64>,
    /// `window.paint_path` + grid/overlay painting inside the canvas paint pass.
    pub paint_ms: Cell<f64>,
}

impl PlotTimings {
    pub fn m4(&self) -> f64 {
        self.m4_ms.get()
    }
    pub fn path(&self) -> f64 {
        self.path_ms.get()
    }
    pub fn paint(&self) -> f64 {
        self.paint_ms.get()
    }
}

/// Everything painted above/under the curves that is cheap enough to recompute each frame.
#[derive(Clone, Default)]
pub struct PlotOverlay {
    pub work_window: Option<TimeWindow>,
    pub box_drag: Option<(f64, f64)>,
    pub hover_x_norm: Option<f64>,
    /// `(curve index, value)` of the samples under the crosshair — empty while dragging.
    pub crosshair: Vec<(usize, f64)>,
}

/// One painted curve: cached geometry (segments + tessellated `Path`) plus the raw columns
/// used for the crosshair readout.
pub struct CurveGeometry {
    pub meta: SeriesMetaLite,
    pub color: Hsla,
    pub paint_color: Hsla,
    pub segments: Arc<Vec<M4Segment>>,
    pub paths: Vec<Path>,
    pub halo: Option<Path>,
    /// One entry per spliced segment: the readout resolves against the chunk that owns the
    /// hovered display time, so a seam never reports the wrong recording's clock.
    pub chunks: Vec<CurveChunk>,
}

/// Raw samples of ONE segment, on the display clock.
pub struct CurveChunk {
    pub ts: Arc<[i64]>,
    pub vs: Arc<[f64]>,
    pub display_offset_ms: i64,
    pub display_span: (i64, i64),
    /// Sampling interval of THIS recording: gap detection stays per segment.
    pub median_dt_ms: i64,
    pub label: String,
}

impl CurveGeometry {
    /// Segment owning `t_ms`; the nearest one when the time falls outside the strip.
    fn chunk_at(&self, t_ms: i64) -> Option<&CurveChunk> {
        self.chunks
            .iter()
            .min_by_key(|c| {
                if t_ms < c.display_span.0 {
                    c.display_span.0.saturating_sub(t_ms)
                } else if t_ms > c.display_span.1 {
                    t_ms.saturating_sub(c.display_span.1)
                } else {
                    0
                }
            })
            .or_else(|| self.chunks.first())
    }
}

/// Immutable, cacheable description of one painted frame of the scientific plot.
pub struct PlotGeometry {
    pub key: GeometryKey,
    pub palette: Palette,
    pub viewport: ViewportState,
    pub curves: Vec<CurveGeometry>,
    /// Segment seams: normalized X + the recording's short date label.
    pub seams: Vec<(f64, String)>,
}

/// Cache key for [`PlotGeometry`].
///
/// Covers exactly what changes pixels: the session scene revision (visible columns, per-source
/// offsets, parquet in use, derived layers, theme, selection), the viewport window/ranges, and
/// the canvas rectangle in device-independent pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeometryKey {
    pub scene_rev: u64,
    pub x_start: i64,
    pub x_end: i64,
    y_hash: u64,
    rect: (i32, i32, i32, i32),
    pixel_w: u32,
}

impl GeometryKey {
    fn new(scene_rev: u64, viewport: &ViewportState, bounds: Bounds<Pixels>) -> Self {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for r in [
            viewport.y1.min,
            viewport.y1.max,
            viewport.y2.min,
            viewport.y2.max,
        ] {
            r.to_bits().hash(&mut h);
        }
        let w: f32 = bounds.size.width.into();
        let hgt: f32 = bounds.size.height.into();
        let ox: f32 = bounds.origin.x.into();
        let oy: f32 = bounds.origin.y.into();
        Self {
            scene_rev,
            x_start: viewport.x_start_ms,
            x_end: viewport.x_end_ms,
            y_hash: h.finish(),
            rect: (
                (ox * 4.0) as i32,
                (oy * 4.0) as i32,
                (w * 4.0) as i32,
                (hgt * 4.0) as i32,
            ),
            pixel_w: (w.round() as u32).clamp(320, 2400),
        }
    }
}

/// Level-1 cache: the M4 segments only depend on the X window + pixel width + data, so a
/// vertical (Y-only) pan reuses them and only rebuilds the affected axis' `Path`s.
struct M4Key {
    scene_rev: u64,
    x_start: i64,
    x_end: i64,
    pixel_w: u32,
}

#[derive(Default)]
struct CanvasCache {
    geom: Option<Rc<PlotGeometry>>,
    m4: Option<(M4Key, Vec<(SeriesKey, Arc<Vec<M4Segment>>)>)>,
    last_scene_rev: u64,
}

/// What the canvas drags currently.
#[derive(Debug, Clone, Copy)]
pub enum CanvasDrag {
    /// Left-button pan in `Pan` tool mode: X always, Y on the selected axis (or both).
    Pan {
        start_pos: Point<Pixels>,
        last_pos: Point<Pixels>,
        moved: bool,
    },
    /// Middle-button pan: X + Y1 + Y2 together, ignoring tool mode and curve selection.
    PanAll { last_pos: Point<Pixels> },
    /// Horizontal box selection.
    BoxSelect { start_nx: f64 },
}

/// Signals the surrounding workbench that it has to re-render (and how urgently).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasEvent {
    /// Curve selection / box selection / status line changed: the sidebar and the floating
    /// bar must be rebuilt.
    StateChanged,
    /// Only the viewport moved: the axis gutters, dock rulers and status bar need new labels.
    SceneChanged,
}

/// Standalone GPUI entity that owns the scientific plot.
///
/// Pointer moves and drags notify ONLY this entity, so hovering or panning never rebuilds
/// the toolbar, the source tree, the right drawer or the bottom dock. Curve `Path`s are cached
/// by [`GeometryKey`], so a pointer move reuses the tessellated geometry instead of
/// re-triangulating thousands of vertices.
pub struct PlotCanvasView {
    state: Arc<Mutex<WorkbenchState>>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    cache: Rc<RefCell<CanvasCache>>,
    timings: Rc<PlotTimings>,
    drag: Option<CanvasDrag>,
    hover_x_norm: Option<f64>,
    last_emit: Cell<Instant>,
}

impl PlotCanvasView {
    pub fn new(state: Arc<Mutex<WorkbenchState>>) -> Self {
        Self {
            state,
            bounds: Rc::new(Cell::new(Bounds::default())),
            cache: Rc::new(RefCell::new(CanvasCache::default())),
            timings: Rc::new(PlotTimings::default()),
            drag: None,
            hover_x_norm: None,
            last_emit: Cell::new(Instant::now()),
        }
    }

    pub fn timings(&self) -> Rc<PlotTimings> {
        self.timings.clone()
    }

    /// Rectangle of the canvas in window coordinates (window resize changes it).
    pub fn plot_bounds(&self) -> Bounds<Pixels> {
        self.bounds.get()
    }

    /// Scene revision of the geometry currently cached (the workbench compares against
    /// `WorkbenchState::scene_revision()` to know whether it must poke the canvas).
    pub fn rendered_revision(&self) -> u64 {
        self.cache.borrow().last_scene_rev
    }

    pub fn has_active_drag(&self) -> bool {
        self.drag.is_some()
    }

    /// Drop the cached geometry; the next render rebuilds it.
    pub fn invalidate(&mut self) {
        let mut cache = self.cache.borrow_mut();
        cache.geom = None;
        cache.m4 = None;
    }

    /// Throttled "the viewport changed" signal, so the dock rulers and axis gutters stay live
    /// during a drag without rebuilding the whole window on every pointer event.
    fn emit_scene_changed(&mut self, cx: &mut Context<Self>) {
        let due = self.last_emit.get().elapsed().as_millis() >= 110;
        if due {
            self.last_emit.set(Instant::now());
            cx.emit(CanvasEvent::SceneChanged);
        }
    }

    fn plot_geom(&self) -> (Bounds<Pixels>, f32, f32) {
        let b = self.bounds.get();
        let w: f32 = b.size.width.into();
        let h: f32 = b.size.height.into();
        (b, w, h)
    }

    /// Build (or reuse) the cached geometry for the current state + canvas rectangle.
    fn geometry(&mut self) -> Rc<PlotGeometry> {
        build_geometry(&self.state, &self.cache, self.bounds.get(), &self.timings)
    }
}

/// Build (or reuse) the cached geometry. Kept as a free function so the paint pass can call it
/// with the REAL element bounds (the first render only knows the previous frame's rectangle).
fn build_geometry(
    state: &Arc<Mutex<WorkbenchState>>,
    cache_cell: &RefCell<CanvasCache>,
    bounds: Bounds<Pixels>,
    timings: &PlotTimings,
) -> Rc<PlotGeometry> {
    {
        let scene_rev = {
            let st = state.lock().unwrap();
            st.scene_revision()
        };
        let viewport = {
            let st = state.lock().unwrap();
            st.viewport.clone()
        };
        let key = GeometryKey::new(scene_rev, &viewport, bounds);

        if let Some(geom) = cache_cell.borrow().geom.clone() {
            if geom.key == key {
                return geom;
            }
        }

        let m4_key = M4Key {
            scene_rev,
            x_start: viewport.x_start_ms,
            x_end: viewport.x_end_ms,
            pixel_w: key.pixel_w,
        };

        let mut st = state.lock().unwrap();
        let palette = Palette::for_mode(st.session.theme);
        let jobs = st.visible_series_meta();
        let gap_mult = st.session.gap_multiplier.max(1.0);

        // ---- level 1: M4 segments (reused across vertical pans) -----------------------------
        let reuse_m4 = match cache_cell.borrow().m4.as_ref() {
            Some((k, _))
                if k.scene_rev == m4_key.scene_rev
                    && k.x_start == m4_key.x_start
                    && k.x_end == m4_key.x_end
                    && k.pixel_w == m4_key.pixel_w =>
            {
                true
            }
            _ => false,
        };
        let cached_m4: Vec<(SeriesKey, Arc<Vec<M4Segment>>)> = if reuse_m4 {
            cache_cell
                .borrow()
                .m4
                .as_ref()
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let seams = st.segment_seams(&viewport);
        let m4_t0 = Instant::now();
        let mut series: Vec<(SeriesMetaLite, Vec<CurveChunk>, Arc<Vec<M4Segment>>)> =
            Vec::with_capacity(jobs.len());
        for job in jobs {
            let mut chunks = Vec::with_capacity(job.chunks.len());
            for spec in &job.chunks {
                let (Ok(ts), Ok(vs)) = (
                    st.cache.get_timestamps(&spec.parquet_path),
                    st.cache.get_column(&spec.parquet_path, &spec.col_id),
                ) else {
                    continue;
                };
                chunks.push(CurveChunk {
                    ts,
                    vs,
                    display_offset_ms: spec.display_offset_ms,
                    display_span: spec.display_span(),
                    median_dt_ms: spec.median_dt_ms,
                    label: spec.label.clone(),
                });
            }
            if chunks.is_empty() {
                continue;
            }
            let segments = match cached_m4.iter().find(|(k, _)| k == &job.key) {
                Some((_, segs)) => segs.clone(),
                None => {
                    // Sampling runs per segment, so each recording keeps its own density
                    // resolution and the seam is always a break — never a bridge.
                    let mut all: Vec<M4Segment> = Vec::new();
                    for chunk in &chunks {
                        let gap_ms = ((chunk.median_dt_ms.max(1) as f64) * gap_mult).round() as i64;
                        all.extend(m4_downsample(
                            &chunk.ts,
                            &chunk.vs,
                            chunk.display_offset_ms,
                            viewport.x_start_ms,
                            viewport.x_end_ms,
                            key.pixel_w as usize,
                            gap_ms,
                        ));
                    }
                    Arc::new(all)
                }
            };
            series.push((job, chunks, segments));
        }
        let m4_ms = m4_t0.elapsed().as_secs_f64() * 1000.0;
        drop(st);

        if !reuse_m4 {
            cache_cell.borrow_mut().m4 = Some((
                m4_key,
                series
                    .iter()
                    .map(|(j, _, segs)| (j.key.clone(), segs.clone()))
                    .collect(),
            ));
        }

        // ---- level 2: tessellated Paths (rebuilt whenever the projection changes) ------------
        let path_t0 = Instant::now();
        let mut curves = Vec::with_capacity(series.len());
        for (meta, chunks, segments) in series {
            let y_axis = meta.y_axis;
            let color = hex_to_hsla(&meta.color_hex);
            let paint_color = if meta.stale {
                with_alpha(palette.on_surface_subtle, 0.55)
            } else {
                color
            };
            let stroke_w = if meta.selected { 2.4 } else { 1.35 };
            let total_pts: usize = segments.iter().map(|s| s.points.len()).sum();
            // Dashing a dense polyline makes lyon split every segment into dashes (tens of
            // thousands of extra triangles). Above 300 points the curve keeps its identity
            // through colour + width instead; low-density fits/baselines keep the dash.
            let dashed = meta.dashed && total_pts <= 300;
            let y_range = viewport.y_range(y_axis);
            let origin = bounds.origin;
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();

            let mut paths = Vec::with_capacity(segments.len());
            for seg in segments.iter() {
                if seg.points.len() < 2 {
                    continue;
                }
                let mut pb = if dashed {
                    PathBuilder::stroke(px(stroke_w)).dash_array(&[px(5.0), px(3.0)])
                } else {
                    PathBuilder::stroke(px(stroke_w))
                };
                let first = seg.points[0];
                pb.move_to(point(
                    origin.x + px((viewport.time_to_norm_x(first.t_ms) as f32) * w),
                    origin.y + px((y_range.value_to_norm_y(first.value) as f32) * h),
                ));
                for pt in &seg.points[1..] {
                    pb.line_to(point(
                        origin.x + px((viewport.time_to_norm_x(pt.t_ms) as f32) * w),
                        origin.y + px((y_range.value_to_norm_y(pt.value) as f32) * h),
                    ));
                }
                if let Ok(path) = pb.build() {
                    paths.push(path);
                }
            }

            // Subtle halo behind the selected curve (one extra stroke, same vertices).
            let halo = if meta.selected {
                let mut pb = PathBuilder::stroke(px(5.5));
                let mut started = false;
                for seg in segments.iter() {
                    if seg.points.len() < 2 {
                        continue;
                    }
                    for pt in &seg.points {
                        let p = point(
                            origin.x + px((viewport.time_to_norm_x(pt.t_ms) as f32) * w),
                            origin.y + px((y_range.value_to_norm_y(pt.value) as f32) * h),
                        );
                        if started {
                            pb.line_to(p);
                        } else {
                            pb.move_to(p);
                            started = true;
                        }
                    }
                }
                pb.build().ok()
            } else {
                None
            };

            curves.push(CurveGeometry {
                meta,
                color,
                paint_color,
                segments,
                paths,
                halo,
                chunks,
            });
        }
        let path_ms = path_t0.elapsed().as_secs_f64() * 1000.0;

        timings.m4_ms.set(m4_ms);
        timings.path_ms.set(path_ms);

        let geom = Rc::new(PlotGeometry {
            key,
            palette,
            viewport,
            curves,
            seams,
        });
        {
            let mut cache = cache_cell.borrow_mut();
            cache.geom = Some(geom.clone());
            cache.last_scene_rev = scene_rev;
        }
        geom
    }
}

impl PlotCanvasView {
    fn overlay(&self, geom: &PlotGeometry, dragging: bool) -> PlotOverlay {
        let (work_window, box_drag) = {
            let st = self.state.lock().unwrap();
            (st.session.work_window, st.box_select_drag)
        };
        let hover_x_norm = if dragging { None } else { self.hover_x_norm };
        // Requirement: no binary-search crosshair lookups while a drag is in flight.
        let crosshair = match hover_x_norm {
            Some(hx) if !dragging => {
                let t = geom.viewport.norm_x_to_time(hx);
                geom.curves
                    .iter()
                    .enumerate()
                    .filter_map(|(i, c)| {
                        let chunk = c.chunk_at(t)?;
                        crosshair_lookup(&chunk.ts, &chunk.vs, chunk.display_offset_ms, t)
                            .map(|hit| (i, hit.value))
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        PlotOverlay {
            work_window,
            box_drag,
            hover_x_norm,
            crosshair,
        }
    }

    /// Floating readout card that follows the crosshair (only while not dragging).
    fn readout_card(&self, geom: &PlotGeometry, overlay: &PlotOverlay) -> Option<gpui_kit::Div> {
        let hx = overlay.hover_x_norm?;
        let t_ms = geom.viewport.norm_x_to_time(hx);
        let first = overlay.crosshair.first()?;
        let rows: Vec<_> = overlay
            .crosshair
            .iter()
            .map(|(idx, v)| {
                let c = &geom.curves[*idx];
                let unit_suffix = c
                    .meta
                    .unit
                    .as_deref()
                    .map(|u| format!(" {u}"))
                    .unwrap_or_default();
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_color(geom.palette.on_surface_muted)
                            .child(
                                div()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded_full()
                                    .bg(c.paint_color),
                            )
                            .child(c.meta.short_label.clone()),
                    )
                    .child(
                        div()
                            .text_color(geom.palette.on_surface)
                            .child(format!("{v:.3}{unit_suffix}")),
                    )
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        let c0 = &geom.curves[first.0];
        let chunk0 = c0.chunk_at(t_ms);
        // Readouts report the RECORDING's own clock, not the folded strip clock.
        let (row_idx, real_t_ms, seg_tag) = match chunk0 {
            Some(chunk) => (
                crosshair_index(&chunk.ts, chunk.display_offset_ms, &geom.viewport, hx),
                t_ms.saturating_sub(chunk.display_offset_ms),
                chunk.label.clone(),
            ),
            None => (0, t_ms, String::new()),
        };
        let p = geom.palette;
        let place_right = hx < 0.72;
        Some(
            div()
                .absolute()
                .top(px(44.0))
                .when(place_right, |el| el.right(px(16.0)))
                .when(!place_right, |el| el.left(px(16.0)))
                .w(px(220.0))
                .rounded(px(6.0))
                .bg(with_alpha(p.surface, 0.92))
                .border_1()
                .border_color(p.border_strong)
                .p(px(8.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .pb(px(4.0))
                        .border_b_1()
                        .border_color(p.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_color(p.on_surface)
                        .child(format!("t = {}", format_epoch_ms_hms_tenth(real_t_ms)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_color(p.on_surface_muted)
                                .when(!seg_tag.is_empty(), |el| el.child(seg_tag))
                                .child(format!("#{row_idx}")),
                        ),
                )
                .children(rows),
        )
    }

    // =========================================================================
    // Pointer interaction (live only in this entity)
    // =========================================================================
    fn on_mouse_down(&mut self, ev: &MouseDownEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let (bounds, w, h) = self.plot_geom();
        if w <= 1.0 || h <= 1.0 || ev.button != MouseButton::Left {
            return;
        }
        let rel_x: f32 = (ev.position.x - bounds.origin.x).into();
        let rel_y: f32 = (ev.position.y - bounds.origin.y).into();
        let nx = (rel_x / w).clamp(0.0, 1.0) as f64;
        let ny = (rel_y / h).clamp(0.0, 1.0) as f64;

        let tool = {
            let mut st = self.state.lock().unwrap();
            st.open_dropdown = None;
            st.tool_mode
        };

        if ev.click_count >= 2 {
            self.state.lock().unwrap().reset_viewport();
            self.invalidate();
            cx.emit(CanvasEvent::SceneChanged);
            cx.notify();
            return;
        }

        let geom = self.geometry();
        match tool {
            PlotToolMode::Pan => {
                let hit = hit_test_curve(&geom, nx, ny, h, 14.0);
                if let Some((hit_key, hit_y)) = hit {
                    let mut st = self.state.lock().unwrap();
                    let lbl = st.label_for_key(Some(&hit_key));
                    st.selected_curve = Some(myplot_contract::SelectedCurve {
                        key: hit_key.clone(),
                        y_axis: hit_y,
                    });
                    // Clicking a curve also points the cleaning drawer at ITS source, so the
                    // sidebar "已洗" badge and the drawer chain can never disagree.
                    st.set_clean_target_for_key(&hit_key);
                    st.status_message = Some(format!("已选 {lbl} ({})", hit_y.label()));
                    drop(st);
                    self.drag = Some(CanvasDrag::Pan {
                        start_pos: ev.position,
                        last_pos: ev.position,
                        moved: false,
                    });
                    self.invalidate();
                    cx.emit(CanvasEvent::StateChanged);
                    cx.notify();
                    return;
                }
                self.drag = Some(CanvasDrag::Pan {
                    start_pos: ev.position,
                    last_pos: ev.position,
                    moved: false,
                });
            }
            PlotToolMode::BoxSelect => {
                self.drag = Some(CanvasDrag::BoxSelect { start_nx: nx });
                self.state.lock().unwrap().box_select_drag = Some((nx, nx));
                cx.notify();
            }
        }
    }

    /// Start a forced `X + Y1 + Y2` pan (middle button), ignoring tool mode and selection.
    pub fn start_forced_pan(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.drag = Some(CanvasDrag::PanAll { last_pos: position });
        // A forced all-axis pan deselects nothing, but it must not keep a box drag alive.
        self.state.lock().unwrap().box_select_drag = None;
        cx.notify();
    }

    /// Continuation of a plot drag / hover, forwarded by the workbench root so drags keep
    /// working even when the pointer leaves the canvas rectangle.
    pub fn handle_pointer_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let (bounds, w, h) = self.plot_geom();
        if w <= 1.0 || h <= 1.0 {
            return;
        }
        let inside = self.contains(ev.position);

        // ---- hover (skipped entirely while a drag is active: requirement 3) ----------------
        if self.drag.is_none() {
            if inside {
                let rel_x: f32 = (ev.position.x - bounds.origin.x).into();
                let nx = (rel_x / w).clamp(0.0, 1.0) as f64;
                if self.hover_x_norm != Some(nx) {
                    self.hover_x_norm = Some(nx);
                    self.state.lock().unwrap().hover_x_norm = Some(nx);
                    cx.notify();
                }
            } else if self.hover_x_norm.take().is_some() {
                self.state.lock().unwrap().hover_x_norm = None;
                cx.notify();
            }
            return;
        }

        let Some(drag) = self.drag else { return };
        match drag {
            CanvasDrag::Pan {
                start_pos,
                last_pos,
                moved,
            } => {
                let dx: f32 = (ev.position.x - last_pos.x).into();
                let dy: f32 = (ev.position.y - last_pos.y).into();
                let tot_dx: f32 = (ev.position.x - start_pos.x).into();
                let tot_dy: f32 = (ev.position.y - start_pos.y).into();
                let moved = moved || tot_dx.hypot(tot_dy) > 3.0;
                let dx_norm = (dx / w) as f64;
                let dy_norm = (dy / h) as f64;
                {
                    let mut st = self.state.lock().unwrap();
                    st.viewport.pan_x(dx_norm);
                    if let Some(sel) = &st.selected_curve {
                        let slot = sel.y_axis;
                        st.viewport.y_range_mut(slot).pan(dy_norm);
                    } else {
                        st.viewport.y1.pan(dy_norm);
                        st.viewport.y2.pan(dy_norm);
                    }
                }
                self.drag = Some(CanvasDrag::Pan {
                    start_pos,
                    last_pos: ev.position,
                    moved,
                });
                self.emit_scene_changed(cx);
                cx.notify();
            }
            CanvasDrag::PanAll { last_pos } => {
                let dx: f32 = (ev.position.x - last_pos.x).into();
                let dy: f32 = (ev.position.y - last_pos.y).into();
                {
                    let mut st = self.state.lock().unwrap();
                    st.viewport.pan_x((dx / w) as f64);
                    st.viewport.y1.pan((dy / h) as f64);
                    st.viewport.y2.pan((dy / h) as f64);
                }
                self.drag = Some(CanvasDrag::PanAll {
                    last_pos: ev.position,
                });
                self.emit_scene_changed(cx);
                cx.notify();
            }
            CanvasDrag::BoxSelect { start_nx } => {
                let rel_x: f32 = (ev.position.x - bounds.origin.x).into();
                let cur_nx = (rel_x / w).clamp(0.0, 1.0) as f64;
                self.state.lock().unwrap().box_select_drag = Some((start_nx, cur_nx));
                cx.notify();
            }
        }
    }

    pub fn handle_pointer_up(&mut self, ev: &MouseUpEvent, cx: &mut Context<Self>) {
        match self.drag.take() {
            Some(CanvasDrag::BoxSelect { .. }) => {
                let mut st = self.state.lock().unwrap();
                if let Some((a, b)) = st.box_select_drag.take() {
                    if (b - a).abs() > 0.01 {
                        let t0 = st.viewport.norm_x_to_time(a.min(b));
                        let t1 = st.viewport.norm_x_to_time(a.max(b));
                        let win = TimeWindow::normalized(t0, t1);
                        st.start_box_overlay(win);
                    }
                }
                drop(st);
                self.last_emit.set(Instant::now());
                cx.emit(CanvasEvent::StateChanged);
                cx.notify();
            }
            Some(CanvasDrag::Pan { moved: false, .. }) => {
                // Single click on empty canvas clears the curve selection.
                let (bounds, w, h) = self.plot_geom();
                let rel_x: f32 = (ev.position.x - bounds.origin.x).into();
                let rel_y: f32 = (ev.position.y - bounds.origin.y).into();
                let nx = (rel_x / w).clamp(0.0, 1.0) as f64;
                let ny = (rel_y / h).clamp(0.0, 1.0) as f64;
                let geom = self.geometry();
                let hit = hit_test_curve(&geom, nx, ny, h, 14.0);
                let mut cleared = false;
                if hit.is_none() {
                    let mut st = self.state.lock().unwrap();
                    if st.selected_curve.is_some() {
                        st.selected_curve = None;
                        st.status_message = None;
                        cleared = true;
                    }
                }
                if cleared {
                    self.invalidate();
                    cx.emit(CanvasEvent::StateChanged);
                }
                cx.notify();
            }
            Some(_) => {
                self.last_emit.set(Instant::now());
                cx.emit(CanvasEvent::SceneChanged);
                cx.notify();
            }
            None => {}
        }
    }

    /// End the forced pan (middle-button release).
    pub fn end_forced_pan(&mut self, cx: &mut Context<Self>) {
        if matches!(self.drag, Some(CanvasDrag::PanAll { .. })) {
            self.drag = None;
            self.last_emit.set(Instant::now());
            cx.emit(CanvasEvent::SceneChanged);
            cx.notify();
        }
    }

    fn on_scroll(&mut self, ev: &ScrollEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let Some(factor) = scroll_zoom_factor(ev) else {
            return;
        };
        let (bounds, w, h) = self.plot_geom();
        if w <= 1.0 || h <= 1.0 {
            return;
        }
        let rel_x: f32 = (ev.position.x - bounds.origin.x).into();
        let rel_y: f32 = (ev.position.y - bounds.origin.y).into();
        let anchor_nx = (rel_x / w).clamp(0.0, 1.0) as f64;
        let anchor_ny = (rel_y / h).clamp(0.0, 1.0) as f64;
        {
            let mut st = self.state.lock().unwrap();
            let mode = st.wheel_zoom_mode;
            if matches!(mode, WheelZoomMode::XY | WheelZoomMode::X) {
                st.viewport.zoom_x(anchor_nx, factor);
            }
            if matches!(mode, WheelZoomMode::XY | WheelZoomMode::Y) {
                if let Some(sel) = &st.selected_curve {
                    let slot = sel.y_axis;
                    st.viewport.y_range_mut(slot).zoom_around(anchor_ny, factor);
                } else {
                    st.viewport.y1.zoom_around(anchor_ny, factor);
                    st.viewport.y2.zoom_around(anchor_ny, factor);
                }
            }
        }
        self.last_emit.set(Instant::now());
        cx.emit(CanvasEvent::SceneChanged);
        cx.notify();
    }

    fn contains(&self, pos: Point<Pixels>) -> bool {
        let b = self.bounds.get();
        pos.x >= b.origin.x
            && pos.x <= b.origin.x + b.size.width
            && pos.y >= b.origin.y
            && pos.y <= b.origin.y + b.size.height
    }
}

impl EventEmitter<CanvasEvent> for PlotCanvasView {}

impl Render for PlotCanvasView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let geom = self.geometry();
        let dragging = self.drag.is_some();
        let overlay = self.overlay(&geom, dragging);
        let readout = if dragging {
            None
        } else {
            self.readout_card(&geom, &overlay)
        };

        let bounds = self.bounds.get();
        let plot_w: f32 = bounds.size.width.into();
        let seam_labels: Vec<_> = geom
            .seams
            .iter()
            .filter(|(nx, _)| *nx > 0.0 && *nx < 1.0)
            .map(|(nx, label)| {
                div()
                    .absolute()
                    .top(px(2.0))
                    .left(px((*nx as f32) * plot_w - 17.0))
                    .w(px(34.0))
                    .flex()
                    .justify_center()
                    .text_xs()
                    .text_color(with_alpha(geom.palette.on_surface_subtle, 0.95))
                    .child(label.clone())
            })
            .collect();

        let bounds_cell = self.bounds.clone();
        let timings_for_paint = self.timings.clone();
        let state_for_paint = self.state.clone();
        let cache_for_paint = self.cache.clone();
        let overlay_for_paint = overlay.clone();

        div()
            .id("scientific-plot-canvas")
            .size_full()
            .relative()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(
                canvas(
                    move |bounds, _window, _cx| {
                        bounds_cell.set(bounds);
                        bounds
                    },
                    move |bounds, _, window, _cx| {
                        // Build (or reuse) the geometry with the REAL element bounds so the very
                        // first frame and every window resize are pixel-correct, then paint it.
                        let geom = build_geometry(
                            &state_for_paint,
                            &cache_for_paint,
                            bounds,
                            &timings_for_paint,
                        );
                        let t0 = Instant::now();
                        paint_scientific_plot(bounds, &geom, &overlay_for_paint, window);
                        timings_for_paint
                            .paint_ms
                            .set(t0.elapsed().as_secs_f64() * 1000.0);
                    },
                )
                .size_full(),
            )
            .children(readout)
            .children(seam_labels)
    }
}

fn scroll_zoom_factor(ev: &ScrollEvent) -> Option<f64> {
    let dy: f32 = match ev.delta {
        ScrollDelta::Lines(pt) => pt.y,
        ScrollDelta::Pixels(pt) => {
            let py: f32 = pt.y.into();
            py / 24.0
        }
    };
    if dy.abs() < 0.001 {
        None
    } else if dy > 0.0 {
        Some(0.85)
    } else {
        Some(1.18)
    }
}

fn crosshair_index(
    ts: &[i64],
    offset_ms: i64,
    viewport: &ViewportState,
    hover_nx: f64,
) -> usize {
    let target = viewport.norm_x_to_time(hover_nx).saturating_sub(offset_ms);
    ts.partition_point(|&t| t < target).min(ts.len().saturating_sub(1))
}

/// Paint the plot: static overlays + CACHED curve `Path`s (no tessellation on pointer moves).
pub fn paint_scientific_plot(
    bounds: Bounds<Pixels>,
    geom: &PlotGeometry,
    ov: &PlotOverlay,
    window: &mut Window,
) {
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    if w <= 2.0 || h <= 2.0 {
        return;
    }
    let origin = bounds.origin;
    let p = geom.palette;
    let viewport = &geom.viewport;

    // 1. Canvas background
    window.paint_quad(fill(bounds, p.canvas));

    // 2. Minor grid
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

    // 3. Major grid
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

    // 4. Zero baseline
    let zero_ny = viewport.y1.value_to_norm_y(0.0);
    if (0.0..=1.0).contains(&zero_ny) {
        let zy = origin.y + px((zero_ny as f32) * h);
        let mut pb = PathBuilder::stroke(px(1.0)).dash_array(&[px(4.0), px(4.0)]);
        pb.move_to(point(origin.x, zy));
        pb.line_to(point(origin.x + px(w), zy));
        if let Ok(path) = pb.build() {
            window.paint_path(path, p.zero_line);
        }
    }

    // 5. Work window band / live box-selection preview
    if let Some(win) = ov.work_window {
        let nx0 = viewport.time_to_norm_x(win.t_start_ms).clamp(0.0, 1.0) as f32;
        let nx1 = viewport.time_to_norm_x(win.t_end_ms).clamp(0.0, 1.0) as f32;
        if nx1 > nx0 {
            let band = Bounds::new(
                point(origin.x + px(nx0 * w), origin.y),
                size(px((nx1 - nx0) * w), px(h)),
            );
            window.paint_quad(fill(band, with_alpha(p.primary, 0.055)));
            let mut pb = PathBuilder::stroke(px(1.0));
            for x in [nx0 * w, nx1 * w] {
                pb.move_to(point(origin.x + px(x), origin.y));
                pb.line_to(point(origin.x + px(x), origin.y + px(h)));
            }
            pb.move_to(point(origin.x + px(nx0 * w), origin.y));
            pb.line_to(point(origin.x + px(nx1 * w), origin.y));
            pb.move_to(point(origin.x + px(nx0 * w), origin.y + px(h)));
            pb.line_to(point(origin.x + px(nx1 * w), origin.y + px(h)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, with_alpha(p.primary, 0.55));
            }
        }
    }

    // 5b. Segment seams of a spliced source: a tight dashed rule marks the handover, and the
    // curves break there naturally because each segment is sampled on its own.
    if !geom.seams.is_empty() {
        let mut pb = PathBuilder::stroke(px(1.0)).dash_array(&[px(2.0), px(4.0)]);
        for (nx, _) in &geom.seams {
            let x = origin.x + px((nx.clamp(0.0, 1.0) as f32) * w);
            pb.move_to(point(x, origin.y));
            pb.line_to(point(x, origin.y + px(h)));
        }
        if let Ok(path) = pb.build() {
            window.paint_path(path, with_alpha(p.on_surface_muted, 0.4));
        }
    }

    if let Some((a, b)) = ov.box_drag {
        let nx0 = a.min(b).clamp(0.0, 1.0) as f32;
        let nx1 = a.max(b).clamp(0.0, 1.0) as f32;
        if nx1 > nx0 {
            let band = Bounds::new(
                point(origin.x + px(nx0 * w), origin.y),
                size(px((nx1 - nx0) * w), px(h)),
            );
            window.paint_quad(fill(band, with_alpha(p.amber, 0.12)));
            let mut pb = PathBuilder::stroke(px(1.0)).dash_array(&[px(4.0), px(3.0)]);
            pb.move_to(point(origin.x + px(nx0 * w), origin.y));
            pb.line_to(point(origin.x + px(nx0 * w), origin.y + px(h)));
            pb.move_to(point(origin.x + px(nx1 * w), origin.y));
            pb.line_to(point(origin.x + px(nx1 * w), origin.y + px(h)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, with_alpha(p.amber, 0.7));
            }
        }
    }

    // 6. Cached curves (zero tessellation on hover / box-select)
    for c in &geom.curves {
        if let Some(halo) = &c.halo {
            window.paint_path(halo.clone(), with_alpha(c.paint_color, 0.22));
        }
        for path in &c.paths {
            window.paint_path(path.clone(), c.paint_color);
        }
    }

    // 7. Crosshair + crisp dots
    if let Some(hx) = ov.hover_x_norm {
        let cx = origin.x + px((hx.clamp(0.0, 1.0) as f32) * w);
        let mut pb = PathBuilder::stroke(px(1.0)).dash_array(&[px(3.0), px(3.0)]);
        pb.move_to(point(cx, origin.y));
        pb.line_to(point(cx, origin.y + px(h)));
        if let Ok(path) = pb.build() {
            window.paint_path(path, with_alpha(p.on_surface_muted, 0.85));
        }
        for (idx, val) in &ov.crosshair {
            let Some(c) = geom.curves.get(*idx) else {
                continue;
            };
            let y_range = viewport.y_range(c.meta.y_axis);
            let ny = y_range.value_to_norm_y(*val);
            if !(0.0..=1.0).contains(&ny) {
                continue;
            }
            let cy = origin.y + px((ny as f32) * h);
            let r: f32 = if c.meta.selected { 5.0 } else { 4.0 };
            paint_dot(window, point(cx, cy), r + 1.8, p.canvas);
            paint_dot(window, point(cx, cy), r, c.color);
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
    geom: &PlotGeometry,
    nx: f64,
    ny: f64,
    plot_height_px: f32,
    max_pixel_dist: f32,
) -> Option<(SeriesKey, YAxisSlot)> {
    if plot_height_px <= 1.0 {
        return None;
    }
    let click_t = geom.viewport.norm_x_to_time(nx);
    let click_y_px = (ny as f32) * plot_height_px;
    let mut best: Option<(f32, SeriesKey, YAxisSlot)> = None;

    for s in &geom.curves {
        let y_range = geom.viewport.y_range(s.meta.y_axis);
        for seg in s.segments.iter() {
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
            let dt_norm =
                ((pt.t_ms - click_t).abs() as f64) / (geom.viewport.x_span_ms() as f64);
            if dt_norm > 0.03 {
                continue;
            }
            let pt_y_px = (y_range.value_to_norm_y(pt.value) as f32) * plot_height_px;
            let dist = (pt_y_px - click_y_px).abs();
            if dist <= max_pixel_dist && best.as_ref().is_none_or(|b| dist < b.0) {
                best = Some((dist, s.meta.key.clone(), s.meta.y_axis));
            }
        }
    }

    best.map(|(_, k, y)| (k, y))
}
