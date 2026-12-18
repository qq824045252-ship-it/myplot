use crate::plot_canvas::{
    PlotFrame, PlottedSeries, hit_test_curve, paint_ruler_ticks, paint_scientific_plot,
};
use crate::state::{DrawerMode, OpenDropdown, WorkbenchState};
use crate::tokens::{Palette, hex_to_hsla, with_alpha};
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Bounds, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render,
    ScrollDelta, ScrollEvent, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Window, canvas, div, px,
};
use myplot_contract::*;
use myplot_viewport::{
    crosshair_lookup, format_epoch_ms_hms, format_epoch_ms_hms_tenth, format_offset_ms,
    m4_downsample, nice_ticks,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone, Copy)]
enum DragKind {
    PlotPan {
        start_pos: Point<Pixels>,
        last_pos: Point<Pixels>,
        moved: bool,
    },
    PlotBoxSelect {
        start_nx: f64,
    },
    Y1AxisPan {
        last_y: Pixels,
    },
    Y2AxisPan {
        last_y: Pixels,
    },
    XAxisPan {
        last_x: Pixels,
    },
    X2Scrub {
        last_x: Pixels,
    },
}

/// Main GPUI Kit 1.0.0 MyPlot Workbench View.
pub struct MyPlotWorkbench {
    pub state: Arc<Mutex<WorkbenchState>>,
    pub filter_input: Entity<InputState>,

    // Data cleaning editable parameter inputs
    pub clean_subnormal_eps_input: Entity<InputState>,
    pub clean_trim_head_input: Entity<InputState>,
    pub clean_trim_tail_input: Entity<InputState>,
    pub clean_bound_min_input: Entity<InputState>,
    pub clean_bound_max_input: Entity<InputState>,
    pub clean_rolling_win_input: Entity<InputState>,
    pub clean_spike_factor_input: Entity<InputState>,
    pub clean_derived_name_input: Entity<InputState>,
    pub clean_derived_div_input: Entity<InputState>,

    // Analysis calculation editable parameter inputs
    pub tc_k2_input: Entity<InputState>,
    pub tc_k1_input: Entity<InputState>,
    pub tc_d_input: Entity<InputState>,
    pub tc_ref_temp_input: Entity<InputState>,
    pub tc_manual_pairs_input: Entity<InputState>,
    pub cum_manual_weight_input: Entity<InputState>,
    pub dev_deadzone_input: Entity<InputState>,
    pub dev_tolerance_input: Entity<InputState>,

    _subscriptions: Vec<Subscription>,
    drag: Option<DragKind>,
    last_plot_bounds: Rc<Cell<Bounds<Pixels>>>,
    last_x2_bounds: Rc<Cell<Bounds<Pixels>>>,
    last_frame: Rc<RefCell<Option<PlotFrame>>>,
}

impl MyPlotWorkbench {
    pub fn new(
        state: Arc<Mutex<WorkbenchState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("筛选数据源、列名或单位...")
        });
        let sub = cx.subscribe(&filter_input, |_this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });

        let clean_subnormal_eps_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("1e-12")
                .placeholder("如 1e-12")
        });
        let clean_trim_head_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("5")
                .placeholder("行数")
        });
        let clean_trim_tail_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("0")
                .placeholder("行数")
        });
        let clean_bound_min_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("无下界")
        });
        let clean_bound_max_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("无上界")
        });
        let clean_rolling_win_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("15")
                .placeholder("点数或秒数")
        });
        let clean_spike_factor_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("3.0")
                .placeholder("倍率 k")
        });
        let clean_derived_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("留空自动命名")
        });
        let clean_derived_div_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("3600")
                .placeholder("3600=小时")
        });

        let tc_k2_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("0.0")
                .placeholder("k2")
        });
        let tc_k1_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("0.03812")
                .placeholder("k1")
        });
        let tc_d_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("-1.75402")
                .placeholder("d")
        });
        let tc_ref_temp_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("留空=区间均值")
        });
        let tc_manual_pairs_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("45.0, -0.038; 46.5, 0.019; 47.8, 0.068; 48.5, 0.095")
                .placeholder("a1, b1; a2, b2; ...")
        });
        let cum_manual_weight_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入该段实测称重值 (如 12.50)")
        });
        let dev_deadzone_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("0.05")
                .placeholder("如 0.05")
        });
        let dev_tolerance_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("1.0")
                .placeholder("如 1.0")
        });

        Self {
            state,
            filter_input,
            clean_subnormal_eps_input,
            clean_trim_head_input,
            clean_trim_tail_input,
            clean_bound_min_input,
            clean_bound_max_input,
            clean_rolling_win_input,
            clean_spike_factor_input,
            clean_derived_name_input,
            clean_derived_div_input,
            tc_k2_input,
            tc_k1_input,
            tc_d_input,
            tc_ref_temp_input,
            tc_manual_pairs_input,
            cum_manual_weight_input,
            dev_deadzone_input,
            dev_tolerance_input,
            _subscriptions: vec![sub],
            drag: None,
            last_plot_bounds: Rc::new(Cell::new(Bounds::default())),
            last_x2_bounds: Rc::new(Cell::new(Bounds::default())),
            last_frame: Rc::new(RefCell::new(None)),
        }
    }

    fn build_plot_frame(&self) -> (PlotFrame, f64, usize) {
        let t0 = Instant::now();
        let mut st = self.state.lock().unwrap();
        let palette = Palette::for_mode(st.session.theme);
        let viewport = st.viewport.clone();
        let hover_x_norm = st.hover_x_norm;
        let hover_t_ms = hover_x_norm.map(|nx| viewport.norm_x_to_time(nx));
        let gap_mult = st.session.gap_multiplier.max(1.0);

        let plot_w: f32 = self.last_plot_bounds.get().size.width.into();
        let pixel_w = (plot_w.round() as usize).clamp(320, 2400);

        let mut plotted = Vec::new();
        let mut primary_filled = false;
        let mut total_visible_pts = 0usize;

        // Load ONLY checked/visible columns from Parquet into LRU cache!
        let mut jobs: Vec<(
            SeriesKey,
            String,
            String,
            Option<String>,
            std::path::PathBuf,
            String,
            i64,
            i64,
            YAxisSlot,
            String,
            bool,
            bool,
        )> = Vec::new();

        for (src_idx, (entry, loaded)) in
            st.session.sources.iter().zip(st.loaded.iter()).enumerate()
        {
            let prefix = (b'A' + (src_idx as u8 % 26)) as char;
            for col in &loaded.meta.columns {
                if let Some(cfg) = entry.visible_columns.get(&col.col_id) {
                    if cfg.visible {
                        let unit = entry
                            .unit_overrides
                            .get(&col.col_id)
                            .cloned()
                            .or_else(|| col.unit.clone());
                        jobs.push((
                            SeriesKey::source(entry.source_id.clone(), col.col_id.clone()),
                            format!("{prefix} · {}", col.display_name),
                            col.display_name.clone(),
                            unit,
                            loaded.active_parquet.clone(),
                            col.col_id.clone(),
                            entry.offset_ms,
                            loaded.meta.median_dt_ms,
                            cfg.y_axis,
                            cfg.color_hex.clone(),
                            cfg.dashed,
                            false,
                        ));
                    }
                }
            }
        }

        for layer in &st.session.derived_layers {
            if layer.visible {
                jobs.push((
                    SeriesKey::derived(layer.run_id.clone(), layer.col_id.clone()),
                    layer.display_name.clone(),
                    layer.display_name.clone(),
                    layer.unit.clone(),
                    layer.parquet_path.clone(),
                    layer.col_id.clone(),
                    0,
                    1000,
                    layer.y_axis,
                    layer.color_hex.clone(),
                    layer.dashed,
                    layer.stale,
                ));
            }
        }

        let selected_key = st.selected_curve.as_ref().map(|sc| sc.key.clone());

        for (
            key,
            legend_label,
            short_label,
            unit,
            pq_path,
            col_id,
            offset_ms,
            median_dt_ms,
            y_axis,
            color_hex,
            dashed,
            stale,
        ) in jobs
        {
            let Ok(ts) = st.cache.get_timestamps(&pq_path) else {
                continue;
            };
            let Ok(vs) = st.cache.get_column(&pq_path, &col_id) else {
                continue;
            };
            total_visible_pts = total_visible_pts.max(ts.len());
            let gap_ms = ((median_dt_ms.max(1) as f64) * gap_mult).round() as i64;
            let segments = m4_downsample(
                &ts,
                &vs,
                offset_ms,
                viewport.x_start_ms,
                viewport.x_end_ms,
                pixel_w,
                gap_ms,
            );
            let crosshair_value = hover_t_ms
                .and_then(|t| crosshair_lookup(&ts, &vs, offset_ms, t))
                .map(|h| (h.index, h.aligned_t_ms, h.value));

            let selected = selected_key.as_ref() == Some(&key);
            let fill_area = !primary_filled && y_axis == YAxisSlot::Y1 && !dashed;
            if fill_area {
                primary_filled = true;
            }

            plotted.push(PlottedSeries {
                key,
                legend_label,
                short_label,
                unit,
                y_axis,
                color: hex_to_hsla(&color_hex),
                dashed,
                selected,
                stale,
                fill_area,
                segments,
                crosshair_value,
            });
        }

        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        st.last_render_ms = elapsed_ms;

        let frame = PlotFrame {
            palette,
            viewport,
            series: plotted,
            work_window: st.session.work_window,
            box_drag: st.box_select_drag,
            hover_x_norm,
        };
        *self.last_frame.borrow_mut() = Some(frame.clone());
        (frame, elapsed_ms, total_visible_pts)
    }

    fn open_native_file_picker(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("导入数据文件 (.xlsx / .csv / .tsv / .txt / .parquet)")
            .add_filter(
                "MyPlot 支持的数据格式",
                &["xlsx", "xlsm", "csv", "tsv", "txt", "log", "parquet", "pq"],
            )
            .pick_file()
        {
            self.state.lock().unwrap().open_import_preview(&path, None);
            cx.notify();
        }
    }

    fn export_csv_dialog(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("导出当前数据源为 CSV")
            .set_file_name("myplot_export.csv")
            .add_filter("CSV", &["csv"])
            .save_file()
        {
            let mut st = self.state.lock().unwrap();
            match st.export_active_csv(&path) {
                Ok(rows) => {
                    st.status_message = Some(format!("已导出 {rows} 行至 {}", path.display()));
                }
                Err(e) => {
                    st.last_error = Some(format!("导出失败: {e}"));
                }
            }
            cx.notify();
        }
    }

    fn handle_plot_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ev.button != MouseButton::Left {
            return;
        }
        let bounds = self.last_plot_bounds.get();
        let w: f32 = bounds.size.width.into();
        let h: f32 = bounds.size.height.into();
        if w <= 1.0 || h <= 1.0 {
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
            cx.notify();
            return;
        }

        match tool {
            PlotToolMode::Pan => {
                // Direct curve hit-test on click so user can select any curve right on the canvas!
                if let Some(frame) = self.last_frame.borrow().as_ref() {
                    if let Some((hit_key, hit_y)) = hit_test_curve(frame, nx, ny, h, 14.0) {
                        let mut st = self.state.lock().unwrap();
                        let lbl = st.label_for_key(Some(&hit_key));
                        st.selected_curve = Some(SelectedCurve {
                            key: hit_key,
                            y_axis: hit_y,
                        });
                        st.status_message = Some(format!(
                            "已选中曲线「{lbl}」({}) — 纵向拖动与滚轮 Y 仅缩放该轴；点击空白处取消选中",
                            hit_y.label()
                        ));
                        cx.notify();
                    }
                }
                self.drag = Some(DragKind::PlotPan {
                    start_pos: ev.position,
                    last_pos: ev.position,
                    moved: false,
                });
            }
            PlotToolMode::BoxSelect => {
                self.drag = Some(DragKind::PlotBoxSelect { start_nx: nx });
                self.state.lock().unwrap().box_select_drag = Some((nx, nx));
                cx.notify();
            }
        }
    }

    fn handle_global_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plot_bounds = self.last_plot_bounds.get();
        let pw: f32 = plot_bounds.size.width.into();
        let ph: f32 = plot_bounds.size.height.into();

        if pw > 1.0
            && ph > 1.0
            && ev.position.x >= plot_bounds.origin.x
            && ev.position.x <= plot_bounds.origin.x + plot_bounds.size.width
            && ev.position.y >= plot_bounds.origin.y
            && ev.position.y <= plot_bounds.origin.y + plot_bounds.size.height
        {
            let rx: f32 = (ev.position.x - plot_bounds.origin.x).into();
            let nx = (rx / pw).clamp(0.0, 1.0) as f64;
            let mut st = self.state.lock().unwrap();
            st.hover_x_norm = Some(nx);
            drop(st);
            if self.drag.is_none() {
                cx.notify();
            }
        }

        let Some(drag) = self.drag else {
            return;
        };

        match drag {
            DragKind::PlotPan {
                start_pos,
                last_pos,
                mut moved,
            } => {
                if pw > 1.0 && ph > 1.0 {
                    let dx: f32 = (ev.position.x - last_pos.x).into();
                    let dy: f32 = (ev.position.y - last_pos.y).into();
                    let tot_dx: f32 = (ev.position.x - start_pos.x).into();
                    let tot_dy: f32 = (ev.position.y - start_pos.y).into();
                    if tot_dx.hypot(tot_dy) > 3.0 {
                        moved = true;
                    }
                    let dx_norm = (dx / pw) as f64;
                    let dy_norm = (dy / ph) as f64;

                    let mut st = self.state.lock().unwrap();
                    st.viewport.pan_x(dx_norm);
                    if let Some(sel) = &st.selected_curve {
                        let slot = sel.y_axis;
                        st.viewport.y_range_mut(slot).pan(dy_norm);
                    } else {
                        st.viewport.y1.pan(dy_norm);
                        st.viewport.y2.pan(dy_norm);
                    }
                    self.drag = Some(DragKind::PlotPan {
                        start_pos,
                        last_pos: ev.position,
                        moved,
                    });
                    cx.notify();
                }
            }
            DragKind::Y1AxisPan { last_y } => {
                if ph > 1.0 {
                    let dy: f32 = (ev.position.y - last_y).into();
                    self.state.lock().unwrap().viewport.y1.pan((dy / ph) as f64);
                    self.drag = Some(DragKind::Y1AxisPan {
                        last_y: ev.position.y,
                    });
                    cx.notify();
                }
            }
            DragKind::Y2AxisPan { last_y } => {
                if ph > 1.0 {
                    let dy: f32 = (ev.position.y - last_y).into();
                    self.state.lock().unwrap().viewport.y2.pan((dy / ph) as f64);
                    self.drag = Some(DragKind::Y2AxisPan {
                        last_y: ev.position.y,
                    });
                    cx.notify();
                }
            }
            DragKind::XAxisPan { last_x } => {
                if pw > 1.0 {
                    let dx: f32 = (ev.position.x - last_x).into();
                    self.state
                        .lock()
                        .unwrap()
                        .viewport
                        .pan_x((dx / pw) as f64);
                    self.drag = Some(DragKind::XAxisPan {
                        last_x: ev.position.x,
                    });
                    cx.notify();
                }
            }
            DragKind::PlotBoxSelect { start_nx } => {
                if pw > 1.0 {
                    let rx: f32 = (ev.position.x - plot_bounds.origin.x).into();
                    let cur_nx = (rx / pw).clamp(0.0, 1.0) as f64;
                    self.state.lock().unwrap().box_select_drag = Some((start_nx, cur_nx));
                    cx.notify();
                }
            }
            DragKind::X2Scrub { last_x } => {
                let x2_w: f32 = self.last_x2_bounds.get().size.width.into();
                if x2_w > 1.0 {
                    let dx: f32 = (ev.position.x - last_x).into();
                    let mut st = self.state.lock().unwrap();
                    let span_ms = st.viewport.x_span_ms();
                    let delta_ms = ((dx / x2_w) as f64 * span_ms as f64).round() as i64;
                    if delta_ms != 0 {
                        st.adjust_x2_offset_ms(delta_ms);
                        self.drag = Some(DragKind::X2Scrub {
                            last_x: ev.position.x,
                        });
                        cx.notify();
                    }
                }
            }
        }
    }

    fn handle_global_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.drag.take() {
            Some(DragKind::PlotBoxSelect { .. }) => {
                let mut st = self.state.lock().unwrap();
                if let Some((a, b)) = st.box_select_drag.take() {
                    if (b - a).abs() > 0.01 {
                        let t0 = st.viewport.norm_x_to_time(a.min(b));
                        let t1 = st.viewport.norm_x_to_time(a.max(b));
                        let win = TimeWindow::normalized(t0, t1);
                        st.session.work_window = Some(win);
                        st.status_message = Some(format!(
                            "已框选工作区间: {} — {}（分析计算将仅作用于此区间）",
                            format_epoch_ms_hms(win.t_start_ms),
                            format_epoch_ms_hms(win.t_end_ms)
                        ));
                    }
                }
                cx.notify();
            }
            Some(DragKind::PlotPan { moved: false, .. }) => {
                // Single click on empty plot canvas (no curve hit) clears curve selection
                let bounds = self.last_plot_bounds.get();
                let w: f32 = bounds.size.width.into();
                let h: f32 = bounds.size.height.into();
                if w > 1.0 && h > 1.0 {
                    let rx: f32 = (ev.position.x - bounds.origin.x).into();
                    let ry: f32 = (ev.position.y - bounds.origin.y).into();
                    let nx = (rx / w).clamp(0.0, 1.0) as f64;
                    let ny = (ry / h).clamp(0.0, 1.0) as f64;
                    if let Some(frame) = self.last_frame.borrow().as_ref() {
                        if hit_test_curve(frame, nx, ny, h, 14.0).is_none() {
                            let mut st = self.state.lock().unwrap();
                            if st.selected_curve.is_some() {
                                st.selected_curve = None;
                                st.status_message =
                                    Some("已取消曲线单选 — 拖动与滚轮作用于全部坐标轴".into());
                                cx.notify();
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_plot_scroll(
        &mut self,
        ev: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(factor) = scroll_zoom_factor(ev) else {
            return;
        };
        let bounds = self.last_plot_bounds.get();
        let w: f32 = bounds.size.width.into();
        let h: f32 = bounds.size.height.into();
        let anchor_nx = if w > 1.0 {
            let rx: f32 = (ev.position.x - bounds.origin.x).into();
            (rx / w).clamp(0.0, 1.0) as f64
        } else {
            0.5
        };
        let anchor_ny = if h > 1.0 {
            let ry: f32 = (ev.position.y - bounds.origin.y).into();
            (ry / h).clamp(0.0, 1.0) as f64
        } else {
            0.5
        };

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
        cx.notify();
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

impl Render for MyPlotWorkbench {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (frame, render_ms, total_pts) = self.build_plot_frame();
        let p = frame.palette;

        let (
            sidebar_collapsed,
            view_mode,
            tool_mode,
            wheel_mode,
            drawer_mode,
            calc_tab,
            x2_locked,
            clean_count,
            source_count,
            project_name,
            ipc_connected,
            resident_mb,
            selected_label,
            selected_y_slot,
            has_stale,
            open_dd,
            has_import_modal,
            status_toast,
            last_error,
        ) = {
            let mut st = self.state.lock().unwrap();
            if st.view_mode == WorkspaceViewMode::DataTable && st.cached_table_page.is_none() {
                st.ensure_table_page();
            }
            let (sel_lbl, sel_y) = match &st.selected_curve {
                Some(sc) => (
                    format!("{} [{}]", st.label_for_key(Some(&sc.key)), sc.y_axis.label()),
                    Some(sc.y_axis),
                ),
                None => ("未单选（全部轴联动）".into(), None),
            };
            (
                st.sidebar_collapsed,
                st.view_mode,
                st.tool_mode,
                st.wheel_zoom_mode,
                st.drawer_mode,
                st.calc_tab,
                st.session.x2_locked,
                st.total_enabled_cleaning_steps(),
                st.session.sources.len(),
                st.session.project_name.clone(),
                st.ipc_connected,
                st.cache.resident_mb(),
                sel_lbl,
                sel_y,
                st.has_stale_derived_layers(),
                st.open_dropdown,
                st.import_modal.is_some(),
                st.status_message.clone(),
                st.last_error.clone(),
            )
        };

        div()
            .id("myplot-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(p.canvas)
            .text_color(p.on_surface)
            .text_xs()
            .overflow_hidden()
            .on_mouse_move(cx.listener(Self::handle_global_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_global_mouse_up))
            .child(self.render_top_toolbar(
                p,
                view_mode,
                tool_mode,
                wheel_mode,
                drawer_mode,
                clean_count,
                source_count,
                &project_name,
                ipc_connected,
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .min_h_0()
                    .overflow_hidden()
                    .relative()
                    .when(!sidebar_collapsed, |el| {
                        el.child(self.render_left_sidebar(p, cx))
                    })
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .min_h_0()
                            .bg(p.canvas)
                            .child(match view_mode {
                                WorkspaceViewMode::DataTable => {
                                    self.render_data_table(p, cx).into_any_element()
                                }
                                WorkspaceViewMode::Plot | WorkspaceViewMode::XyScatter => self
                                    .render_hero_plot_stage(
                                        p,
                                        frame.clone(),
                                        open_dd,
                                        selected_y_slot,
                                        cx,
                                    )
                                    .into_any_element(),
                            })
                            .child(self.render_dual_time_dock(p, x2_locked, has_stale, open_dd, cx))
                            .child(self.render_status_bar(
                                p,
                                &frame,
                                &selected_label,
                                tool_mode,
                                resident_mb,
                                render_ms,
                                status_toast.as_deref(),
                                last_error.as_deref(),
                            )),
                    )
                    .when_some(drawer_mode, |el, mode| {
                        el.child(self.render_right_drawer(p, mode, calc_tab, total_pts, cx))
                    })
                    .when(has_import_modal, |el| {
                        el.child(self.render_import_preview_modal(p, cx))
                    }),
            )
    }
}

impl MyPlotWorkbench {
    #[allow(clippy::too_many_arguments)]
    fn render_top_toolbar(
        &self,
        p: Palette,
        view_mode: WorkspaceViewMode,
        tool_mode: PlotToolMode,
        wheel_mode: WheelZoomMode,
        drawer_mode: Option<DrawerMode>,
        clean_count: usize,
        source_count: usize,
        project_name: &str,
        ipc_connected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .h(px(40.0))
            .w_full()
            .bg(p.surface)
            .border_b_1()
            .border_color(p.border)
            .px(px(10.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .flex_shrink_0()
            // Left group
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("btn-toggle-sidebar")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(p.on_surface_muted)
                            .hover(|s| s.bg(p.surface_elevated).text_color(p.on_surface))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.sidebar_collapsed = !st.sidebar_collapsed;
                                cx.notify();
                            }))
                            .child("☰"),
                    )
                    .child(
                        div()
                            .h(px(28.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(p.primary))
                            .child(div().text_color(p.on_surface).font_semibold().child("MyPlot"))
                            .child(div().text_color(p.on_surface_subtle).child("/"))
                            .child(
                                div()
                                    .text_color(p.on_surface_muted)
                                    .child(format!("{source_count} 源 · {project_name}")),
                            )
                            .child(
                                div()
                                    .id("btn-import")
                                    .ml(px(4.0))
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.primary_soft)
                                    .border_1()
                                    .border_color(with_alpha(p.primary, 0.3))
                                    .text_color(p.on_primary_soft)
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(p.primary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_native_file_picker(cx);
                                    }))
                                    .child("+ 导入"),
                            ),
                    )
                    .child(div().w(px(1.0)).h(px(16.0)).bg(p.border))
                    .child(
                        div()
                            .h(px(28.0))
                            .p(px(2.0))
                            .rounded(px(6.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(seg_tab(
                                "tab-view-plot",
                                "曲线",
                                view_mode == WorkspaceViewMode::Plot,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().view_mode = WorkspaceViewMode::Plot;
                                    cx.notify();
                                }),
                            ))
                            .child(seg_tab(
                                "tab-view-table",
                                "数据表",
                                view_mode == WorkspaceViewMode::DataTable,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    st.view_mode = WorkspaceViewMode::DataTable;
                                    st.ensure_table_page();
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            // Center group: clear tool names (拖动平移 / 框选区间), wheel zoom axis, reset
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .h(px(28.0))
                            .p(px(2.0))
                            .rounded(px(6.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(seg_tab_primary(
                                "tool-pan",
                                "拖动平移",
                                tool_mode == PlotToolMode::Pan,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    st.tool_mode = PlotToolMode::Pan;
                                    st.status_message = Some(
                                        "拖动平移模式：点选曲线可单独缩放其 Y 轴；直接滚轮/拖拽坐标轴槽可单独调节 X / Y1 / Y2"
                                            .into(),
                                    );
                                    cx.notify();
                                }),
                            ))
                            .child(seg_tab_primary(
                                "tool-box",
                                "框选区间",
                                tool_mode == PlotToolMode::BoxSelect,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    st.tool_mode = PlotToolMode::BoxSelect;
                                    st.status_message = Some(
                                        "框选工作区间模式：在画布横向拖拽划定计算时间段（仅对该时间段执行分析）"
                                            .into(),
                                    );
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .h(px(28.0))
                            .p(px(2.0))
                            .rounded(px(6.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(seg_tab(
                                "wheel-xy",
                                "滚轮: XY",
                                wheel_mode == WheelZoomMode::XY,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().wheel_zoom_mode = WheelZoomMode::XY;
                                    cx.notify();
                                }),
                            ))
                            .child(seg_tab(
                                "wheel-x",
                                "仅 X",
                                wheel_mode == WheelZoomMode::X,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().wheel_zoom_mode = WheelZoomMode::X;
                                    cx.notify();
                                }),
                            ))
                            .child(seg_tab(
                                "wheel-y",
                                "仅 Y",
                                wheel_mode == WheelZoomMode::Y,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().wheel_zoom_mode = WheelZoomMode::Y;
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .id("btn-reset-view")
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded(px(6.0))
                            .bg(p.surface_elevated)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_color(p.on_surface_muted)
                            .hover(|s| s.text_color(p.on_surface).border_color(p.border_strong))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().reset_viewport();
                                cx.notify();
                            }))
                            .child("↺ 复位"),
                    ),
            )
            // Right group
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("btn-open-clean")
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded(px(6.0))
                            .bg(if drawer_mode == Some(DrawerMode::Clean) {
                                p.emerald_soft
                            } else {
                                p.surface_elevated
                            })
                            .border_1()
                            .border_color(if drawer_mode == Some(DrawerMode::Clean) {
                                p.emerald
                            } else {
                                p.border
                            })
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.drawer_mode = if st.drawer_mode == Some(DrawerMode::Clean) {
                                    None
                                } else {
                                    Some(DrawerMode::Clean)
                                };
                                st.open_dropdown = None;
                                cx.notify();
                            }))
                            .child(div().text_color(p.emerald).child("✦"))
                            .child(div().text_color(p.on_surface).child("数据清洗"))
                            .child(
                                div()
                                    .px(px(5.0))
                                    .rounded(px(4.0))
                                    .bg(p.emerald_soft)
                                    .text_color(p.on_emerald_soft)
                                    .child(format!("{clean_count}")),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-open-calc")
                            .h(px(28.0))
                            .px(px(12.0))
                            .rounded(px(6.0))
                            .bg(p.primary)
                            .text_color(p.on_primary)
                            .font_semibold()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.drawer_mode = if st.drawer_mode == Some(DrawerMode::Calc) {
                                    None
                                } else {
                                    Some(DrawerMode::Calc)
                                };
                                st.open_dropdown = None;
                                cx.notify();
                            }))
                            .child("ƒx 分析计算"),
                    )
                    .child(
                        div()
                            .id("btn-export")
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded(px(6.0))
                            .bg(p.surface_elevated)
                            .border_1()
                            .border_color(p.border)
                            .text_color(p.on_surface)
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .hover(|s| s.border_color(p.border_strong))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_csv_dialog(cx);
                            }))
                            .child("↓ 导出"),
                    )
                    .child(div().w(px(1.0)).h(px(16.0)).bg(p.border))
                    .child(
                        div()
                            .id("btn-theme")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(p.on_surface_muted)
                            .hover(|s| s.bg(p.surface_elevated).text_color(p.on_surface))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.session.theme = match st.session.theme {
                                    ThemeMode::Dark => ThemeMode::Light,
                                    ThemeMode::Light => ThemeMode::Dark,
                                };
                                cx.notify();
                            }))
                            .child("◐"),
                    )
                    .child(
                        div()
                            .w(px(18.0))
                            .h(px(28.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(
                                if ipc_connected {
                                    p.emerald
                                } else {
                                    p.on_surface_subtle
                                },
                            )),
                    ),
            )
    }

    fn render_left_sidebar(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let filter_query = self.filter_input.read(cx).value().trim().to_lowercase();
        let st = self.state.lock().unwrap();
        let x1_id = st.session.x1_baseline_source.clone();
        let x2_id = st.session.x2_active_source.clone();
        let selected_key = st.selected_curve.as_ref().map(|sc| sc.key.clone());
        let pending_close = st.pending_close_source.clone();

        let mut source_sections = Vec::new();
        for (src_idx, (entry, loaded)) in
            st.session.sources.iter().zip(st.loaded.iter()).enumerate()
        {
            let sid = entry.source_id.clone();
            let is_x1 = x1_id.as_ref() == Some(&sid);
            let is_x2 = x2_id.as_ref() == Some(&sid);
            let badge_text = if is_x1 {
                "X1".to_string()
            } else if is_x2 {
                format!("X2 {}", format_offset_ms(entry.offset_ms))
            } else {
                format_offset_ms(entry.offset_ms)
            };

            let mut col_rows = Vec::new();
            let src_matches = filter_query.is_empty()
                || entry.display_name.to_lowercase().contains(&filter_query);
            if loaded.expanded {
                for col in &loaded.meta.columns {
                    let col_id = col.col_id.clone();
                    if !src_matches
                        && !col.display_name.to_lowercase().contains(&filter_query)
                        && !col
                            .unit
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&filter_query)
                    {
                        continue;
                    }
                    let cfg = entry.visible_columns.get(&col_id).cloned().unwrap_or(
                        SeriesDisplayConfig {
                            visible: false,
                            y_axis: YAxisSlot::Y1,
                            color_hex: "#4C8DFF".into(),
                            dashed: false,
                        },
                    );
                    let is_cleaned = loaded.cleaned_columns.contains(&col_id);
                    let is_anomaly = col.has_anomaly_hint && !is_cleaned;
                    let skey = SeriesKey::source(sid.clone(), col_id.clone());
                    let is_selected = selected_key.as_ref() == Some(&skey);
                    let dot_color = if cfg.visible {
                        hex_to_hsla(&cfg.color_hex)
                    } else if is_anomaly {
                        p.rose
                    } else {
                        p.on_surface_subtle
                    };
                    let display_label = match &col.unit {
                        Some(u) => format!("{} ({u})", col.display_name),
                        None => col.display_name.clone(),
                    };

                    let chk_id = SharedString::from(format!("col-chk-{src_idx}-{col_id}"));
                    let lbl_id = SharedString::from(format!("col-sel-{src_idx}-{col_id}"));
                    let y_btn_id = SharedString::from(format!("col-y-{src_idx}-{col_id}"));
                    let cid_for_vis = col_id.clone();
                    let cid_for_sel = col_id.clone();
                    let cid_for_y = col_id.clone();
                    let sid_for_vis = sid.clone();
                    let sid_for_sel = sid.clone();
                    let y_slot = cfg.y_axis;

                    col_rows.push(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(4.0))
                            .px(px(6.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .bg(if is_selected {
                                p.surface_elevated
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .border_1()
                            .border_color(if is_selected {
                                p.primary
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .hover(|s| s.bg(p.surface_elevated))
                            // Left: Checkbox (ONLY toggles visibility/loading) + Label (selects curve for Y-axis zoom)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id(chk_id)
                                            .w(px(14.0))
                                            .h(px(14.0))
                                            .rounded(px(3.0))
                                            .bg(if cfg.visible { p.primary } else { p.canvas })
                                            .border_1()
                                            .border_color(if cfg.visible {
                                                p.primary
                                            } else {
                                                p.border_strong
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_color(p.on_primary)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let mut st = this.state.lock().unwrap();
                                                let mut newly_added_slot = None;
                                                if let Some(ent) =
                                                    st.session.sources.get_mut(src_idx)
                                                {
                                                    let c = ent
                                                        .visible_columns
                                                        .entry(cid_for_vis.clone())
                                                        .or_insert_with(|| SeriesDisplayConfig {
                                                            visible: false,
                                                            y_axis: YAxisSlot::Y1,
                                                            color_hex: "#4C8DFF".into(),
                                                            dashed: false,
                                                        });
                                                    let was_vis = c.visible;
                                                    let slot_now = c.y_axis;
                                                    c.visible = !was_vis;
                                                    if !was_vis {
                                                        newly_added_slot = Some(slot_now);
                                                    } else if st
                                                        .selected_curve
                                                        .as_ref()
                                                        .is_some_and(|sc| {
                                                            sc.key
                                                                == SeriesKey::source(
                                                                    sid_for_vis.clone(),
                                                                    cid_for_vis.clone(),
                                                                )
                                                        })
                                                    {
                                                        st.selected_curve = None;
                                                    }
                                                }
                                                // ONLY auto-scale an axis if this is the VERY FIRST curve on that axis!
                                                // Never reset the user's zoomed viewport when adding/removing other curves.
                                                if let Some(slot) = newly_added_slot {
                                                    let count_on_slot = st
                                                        .checked_curves()
                                                        .iter()
                                                        .filter(|c| c.y_axis == slot)
                                                        .count();
                                                    if count_on_slot == 1 {
                                                        st.auto_scale_single_y(slot);
                                                    }
                                                }
                                                cx.notify();
                                            }))
                                            .child(if cfg.visible { "✓" } else { "" }),
                                    )
                                    .child(
                                        div()
                                            .id(lbl_id)
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let mut st = this.state.lock().unwrap();
                                                let key = SeriesKey::source(
                                                    sid_for_sel.clone(),
                                                    cid_for_sel.clone(),
                                                );
                                                let mut became_visible_slot = None;
                                                let mut slot_now = YAxisSlot::Y1;
                                                if let Some(ent) =
                                                    st.session.sources.get_mut(src_idx)
                                                {
                                                    let c = ent
                                                        .visible_columns
                                                        .entry(cid_for_sel.clone())
                                                        .or_insert_with(|| SeriesDisplayConfig {
                                                            visible: true,
                                                            y_axis: YAxisSlot::Y1,
                                                            color_hex: "#4C8DFF".into(),
                                                            dashed: false,
                                                        });
                                                    slot_now = c.y_axis;
                                                    if !c.visible {
                                                        c.visible = true;
                                                        became_visible_slot = Some(slot_now);
                                                    }
                                                }
                                                if st.selected_curve.as_ref().map(|s| &s.key)
                                                    == Some(&key)
                                                {
                                                    st.selected_curve = None;
                                                } else {
                                                    st.selected_curve = Some(SelectedCurve {
                                                        key,
                                                        y_axis: slot_now,
                                                    });
                                                }
                                                // NEVER reset zoomed Y1/Y2 when merely switching/selecting a parameter!
                                                if let Some(slot) = became_visible_slot {
                                                    let count_on_slot = st
                                                        .checked_curves()
                                                        .iter()
                                                        .filter(|c| c.y_axis == slot)
                                                        .count();
                                                    if count_on_slot == 1 {
                                                        st.auto_scale_single_y(slot);
                                                    }
                                                }
                                                cx.notify();
                                            }))
                                            .child(
                                                div()
                                                    .w(px(6.0))
                                                    .h(px(6.0))
                                                    .rounded_full()
                                                    .bg(dot_color),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .text_color(if cfg.visible {
                                                        p.on_surface
                                                    } else {
                                                        p.on_surface_muted
                                                    })
                                                    .child(display_label),
                                            ),
                                    ),
                            )
                            // Right: badges + Y1/Y2 switch
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .flex_shrink_0()
                                    .when(is_cleaned, |el| {
                                        el.child(
                                            div()
                                                .px(px(4.0))
                                                .rounded(px(3.0))
                                                .bg(p.emerald_soft)
                                                .text_color(p.on_emerald_soft)
                                                .child("已洗"),
                                        )
                                    })
                                    .when(is_anomaly, |el| {
                                        el.child(
                                            div()
                                                .px(px(4.0))
                                                .rounded(px(3.0))
                                                .bg(p.rose_soft)
                                                .text_color(p.on_rose_soft)
                                                .child("异常"),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id(y_btn_id)
                                            .px(px(5.0))
                                            .rounded(px(3.0))
                                            .cursor_pointer()
                                            .bg(if !cfg.visible {
                                                p.canvas
                                            } else if y_slot == YAxisSlot::Y1 {
                                                p.primary_soft
                                            } else {
                                                p.amber_soft
                                            })
                                            .border_1()
                                            .border_color(if !cfg.visible {
                                                p.border
                                            } else if y_slot == YAxisSlot::Y1 {
                                                with_alpha(p.primary, 0.35)
                                            } else {
                                                with_alpha(p.amber, 0.35)
                                            })
                                            .text_color(if !cfg.visible {
                                                p.on_surface_subtle
                                            } else if y_slot == YAxisSlot::Y1 {
                                                p.on_primary_soft
                                            } else {
                                                p.on_amber_soft
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let mut st = this.state.lock().unwrap();
                                                let mut target_key_slot = None;
                                                if let Some(ent) =
                                                    st.session.sources.get(src_idx)
                                                {
                                                    let cur_slot = ent
                                                        .visible_columns
                                                        .get(&cid_for_y)
                                                        .map(|c| c.y_axis)
                                                        .unwrap_or(YAxisSlot::Y1);
                                                    target_key_slot = Some((
                                                        SeriesKey::source(
                                                            ent.source_id.clone(),
                                                            cid_for_y.clone(),
                                                        ),
                                                        cur_slot.toggle(),
                                                    ));
                                                }
                                                if let Some((k, new_slot)) = target_key_slot {
                                                    st.set_series_y_axis(&k, new_slot);
                                                }
                                                cx.notify();
                                            }))
                                            .child(y_slot.label()),
                                    ),
                            ),
                    );
                }
            }

            let hdr_id = SharedString::from(format!("src-hdr-{src_idx}"));
            let close_src_id = SharedString::from(format!("src-close-{src_idx}"));
            let confirm_close_id = SharedString::from(format!("src-confirm-close-{src_idx}"));
            let cancel_close_id = SharedString::from(format!("src-cancel-close-{src_idx}"));
            let is_pending_close = pending_close.as_ref() == Some(&sid);
            let sid_for_close = sid.clone();
            let sid_for_x2 = sid.clone();
            source_sections.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .when(src_idx > 0, |el| {
                        el.pt(px(8.0)).border_t_1().border_color(p.border)
                    })
                    .child(
                        div()
                            .px(px(4.0))
                            .py(px(3.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id(hdr_id)
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        if let Some(l) = st.loaded.get_mut(src_idx) {
                                            l.expanded = !l.expanded;
                                        }
                                        if st.session.x1_baseline_source.as_ref()
                                            != Some(&sid_for_x2)
                                        {
                                            st.session.x2_active_source = Some(sid_for_x2.clone());
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_color(p.on_surface_muted)
                                            .child(if loaded.expanded { "▾" } else { "▸" }),
                                    )
                                    .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(
                                        if is_x1 {
                                            p.primary
                                        } else if is_x2 {
                                            p.amber
                                        } else {
                                            p.on_surface_subtle
                                        },
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .font_medium()
                                            .text_color(p.on_surface)
                                            .child(entry.display_name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(3.0))
                                            .bg(if is_x1 {
                                                p.primary_soft
                                            } else {
                                                p.amber_soft
                                            })
                                            .border_1()
                                            .border_color(if is_x1 {
                                                with_alpha(p.primary, 0.3)
                                            } else {
                                                with_alpha(p.amber, 0.3)
                                            })
                                            .text_color(if is_x1 {
                                                p.on_primary_soft
                                            } else {
                                                p.on_amber_soft
                                            })
                                            .child(badge_text),
                                    )
                                    // Two-step safe close confirmation (prevents accidental clicks!)
                                    .child(if is_pending_close {
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(3.0))
                                            .child(
                                                div()
                                                    .id(confirm_close_id)
                                                    .px(px(5.0))
                                                    .py(px(1.0))
                                                    .rounded(px(3.0))
                                                    .bg(p.rose)
                                                    .text_color(p.on_primary)
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.state
                                                            .lock()
                                                            .unwrap()
                                                            .close_source(src_idx);
                                                        cx.notify();
                                                    }))
                                                    .child("关闭"),
                                            )
                                            .child(
                                                div()
                                                    .id(cancel_close_id)
                                                    .px(px(4.0))
                                                    .py(px(1.0))
                                                    .rounded(px(3.0))
                                                    .bg(p.surface_elevated)
                                                    .text_color(p.on_surface_muted)
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.state
                                                            .lock()
                                                            .unwrap()
                                                            .pending_close_source = None;
                                                        cx.notify();
                                                    }))
                                                    .child("取消"),
                                            )
                                            .into_any_element()
                                    } else {
                                        div()
                                            .id(close_src_id)
                                            .w(px(18.0))
                                            .h(px(18.0))
                                            .rounded(px(3.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_color(p.on_surface_subtle)
                                            .hover(|s| s.bg(p.rose_soft).text_color(p.on_rose_soft))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.state.lock().unwrap().pending_close_source =
                                                    Some(sid_for_close.clone());
                                                cx.notify();
                                            }))
                                            .child("×")
                                            .into_any_element()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .ml(px(8.0))
                            .pl(px(8.0))
                            .border_l_1()
                            .border_color(p.border)
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .children(col_rows),
                    ),
            );
        }

        // Bottom-pinned derived layers
        let derived_count = st.session.derived_layers.len();
        let mut derived_rows = Vec::new();
        for (idx, layer) in st.session.derived_layers.iter().enumerate() {
            let vis = layer.visible;
            let stale = layer.stale;
            let name = layer.display_name.clone();
            let y_lbl = layer.y_axis.label();
            let vis_id = SharedString::from(format!("der-vis-{idx}"));
            let del_id = SharedString::from(format!("der-del-{idx}"));

            derived_rows.push(
                div()
                    .rounded(px(4.0))
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(if stale {
                        p.amber
                    } else if vis {
                        with_alpha(p.primary, 0.4)
                    } else {
                        p.border
                    })
                    .px(px(8.0))
                    .py(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id(vis_id)
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                let mut added_slot = None;
                                if let Some(l) = st.session.derived_layers.get_mut(idx) {
                                    l.visible = !l.visible;
                                    if l.visible {
                                        added_slot = Some(l.y_axis);
                                    }
                                }
                                if let Some(slot) = added_slot {
                                    if st
                                        .checked_curves()
                                        .iter()
                                        .filter(|c| c.y_axis == slot)
                                        .count()
                                        == 1
                                    {
                                        st.auto_scale_single_y(slot);
                                    }
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_color(if vis {
                                        p.on_emerald_soft
                                    } else {
                                        p.on_surface_subtle
                                    })
                                    .child(if vis { "◉" } else { "○" }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_color(if stale {
                                        p.on_amber_soft
                                    } else if vis {
                                        p.on_surface
                                    } else {
                                        p.on_surface_muted
                                    })
                                    .child(if stale {
                                        format!("{name} (旧快照)")
                                    } else {
                                        name
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .px(px(4.0))
                                    .rounded(px(3.0))
                                    .bg(p.primary_soft)
                                    .text_color(p.on_primary_soft)
                                    .child(y_lbl),
                            )
                            .child(
                                div()
                                    .id(del_id)
                                    .cursor_pointer()
                                    .text_color(p.on_surface_subtle)
                                    .hover(|s| s.text_color(p.rose))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        if idx < st.session.derived_layers.len() {
                                            st.session.derived_layers.remove(idx);
                                        }
                                        cx.notify();
                                    }))
                                    .child("×"),
                            ),
                    ),
            );
        }
        drop(st);

        div()
            .w(px(264.0))
            .flex_shrink_0()
            .bg(p.surface)
            .border_r_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .min_h_0()
            .child(
                div()
                    .p(px(8.0))
                    .border_b_1()
                    .border_color(p.border)
                    .child(Input::new(&self.filter_input).xsmall()),
            )
            .child(
                div()
                    .id("sidebar-tree-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(if source_sections.is_empty() {
                        div()
                            .p(px(12.0))
                            .rounded(px(6.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.border)
                            .text_color(p.on_surface_muted)
                            .child("未导入数据源，请点击左上角「+ 导入」")
                            .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .children(source_sections)
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(p.border)
                    .p(px(8.0))
                    .bg(p.surface_subtle)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .px(px(4.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_color(p.on_surface_muted)
                                    .font_medium()
                                    .child("▤ 分析与派生图层"),
                            )
                            .child(
                                div()
                                    .text_color(p.on_surface_subtle)
                                    .child(format!("{derived_count}")),
                            ),
                    )
                    .child(if derived_rows.is_empty() {
                        div()
                            .px(px(6.0))
                            .py(px(6.0))
                            .text_color(p.on_surface_subtle)
                            .child("运行分析计算后自动叠加派生图层")
                            .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .children(derived_rows)
                            .into_any_element()
                    }),
            )
    }

    fn render_hero_plot_stage(
        &self,
        p: Palette,
        frame: PlotFrame,
        open_dd: Option<OpenDropdown>,
        selected_y_slot: Option<YAxisSlot>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (y1_btn_lbl, y1_sub_lbl, y1_has_data, y2_btn_lbl, y2_sub_lbl, y2_has_data) = {
            let st = self.state.lock().unwrap();
            let (a, b, c) = st.axis_header_summary(YAxisSlot::Y1);
            let (d, e, f) = st.axis_header_summary(YAxisSlot::Y2);
            (a, b, c, d, e, f)
        };

        let y1_ticks = nice_ticks(frame.viewport.y1.min, frame.viewport.y1.max, 6);
        let y2_ticks = nice_ticks(frame.viewport.y2.min, frame.viewport.y2.max, 6);

        let x_span = frame.viewport.x_span_ms();
        let x_ticks: Vec<String> = (0..7)
            .map(|i| format_epoch_ms_hms(frame.viewport.x_start_ms + (x_span * i) / 6))
            .collect();

        // Top-center floating legend pills
        let mut legend_items = Vec::new();
        for (idx, s) in frame.series.iter().enumerate() {
            let key_clone = s.key.clone();
            let y_slot = s.y_axis;
            let lid = SharedString::from(format!("legend-{idx}"));
            legend_items.push(
                div()
                    .id(lid)
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .cursor_pointer()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(if s.selected {
                        p.surface_elevated
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .border_1()
                    .border_color(if s.selected {
                        p.primary
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mut st = this.state.lock().unwrap();
                        if st.selected_curve.as_ref().map(|c| &c.key) == Some(&key_clone) {
                            st.selected_curve = None;
                        } else {
                            st.selected_curve = Some(SelectedCurve {
                                key: key_clone.clone(),
                                y_axis: y_slot,
                            });
                        }
                        cx.notify();
                    }))
                    .child(div().w(px(12.0)).h(px(2.0)).rounded_full().bg(s.color))
                    .child(div().text_color(p.on_surface).child(s.legend_label.clone()))
                    .child(
                        div()
                            .px(px(4.0))
                            .rounded(px(3.0))
                            .bg(if s.y_axis == YAxisSlot::Y1 {
                                p.primary_soft
                            } else {
                                p.amber_soft
                            })
                            .text_color(if s.y_axis == YAxisSlot::Y1 {
                                p.on_primary_soft
                            } else {
                                p.on_amber_soft
                            })
                            .child(s.y_axis.label()),
                    ),
            );
        }

        // Crosshair floating inspector card
        let inspector_card = frame.hover_x_norm.and_then(|hx| {
            let any_hit = frame.series.iter().find_map(|s| s.crosshair_value);
            let (row_idx, t_ms, _) = any_hit?;
            let rows: Vec<_> = frame
                .series
                .iter()
                .filter_map(|s| {
                    let (_, _, v) = s.crosshair_value?;
                    let unit_suffix = s
                        .unit
                        .as_deref()
                        .map(|u| format!(" {u}"))
                        .unwrap_or_default();
                    Some(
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
                                    .text_color(p.on_surface_muted)
                                    .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(s.color))
                                    .child(s.short_label.clone()),
                            )
                            .child(
                                div()
                                    .text_color(p.on_surface)
                                    .child(format!("{v:.3}{unit_suffix}")),
                            ),
                    )
                })
                .collect();
            if rows.is_empty() {
                return None;
            }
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
                            .child(format!("t = {}", format_epoch_ms_hms_tenth(t_ms)))
                            .child(div().text_color(p.on_surface_muted).child(format!("#{row_idx}"))),
                    )
                    .children(rows),
            )
        });

        let plot_bounds_ref = self.last_plot_bounds.clone();
        let frame_for_canvas = frame.clone();
        let no_curves_checked = frame.series.is_empty();

        let axis_popover_kind = match open_dd {
            Some(OpenDropdown::Y1Axis) => Some(OpenDropdown::Y1Axis),
            Some(OpenDropdown::Y2Axis) => Some(OpenDropdown::Y2Axis),
            Some(OpenDropdown::XAxis) => Some(OpenDropdown::XAxis),
            _ => None,
        };

        div()
            .flex_1()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(p.canvas)
            .relative()
            .overflow_hidden()
            .when(!legend_items.is_empty(), |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(8.0))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px(px(12.0))
                                .py(px(4.0))
                                .rounded_full()
                                .bg(with_alpha(p.surface, 0.88))
                                .border_1()
                                .border_color(p.border_strong)
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .children(legend_items),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .flex()
                    .min_h_0()
                    .pt(px(8.0))
                    // Left Y1 Axis Gutter (direct drag & wheel zoom ONLY Y1!)
                    .child(
                        div()
                            .id("y1-axis-gutter")
                            .w(px(66.0))
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .justify_between()
                            .pb(px(8.0))
                            .pr(px(6.0))
                            .border_r_1()
                            .border_color(if selected_y_slot == Some(YAxisSlot::Y1) {
                                p.primary
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .cursor_ns_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, _| {
                                    this.drag = Some(DragKind::Y1AxisPan {
                                        last_y: ev.position.y,
                                    });
                                }),
                            )
                            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                                if let Some(f) = scroll_zoom_factor(ev) {
                                    this.state.lock().unwrap().viewport.y1.zoom_around(0.5, f);
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .id("btn-y1-cfg")
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(p.primary_soft)
                                            .border_1()
                                            .border_color(with_alpha(p.primary, 0.45))
                                            .text_color(p.on_primary_soft)
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let mut st = this.state.lock().unwrap();
                                                st.open_dropdown =
                                                    if st.open_dropdown == Some(OpenDropdown::Y1Axis)
                                                    {
                                                        None
                                                    } else {
                                                        Some(OpenDropdown::Y1Axis)
                                                    };
                                                cx.notify();
                                            }))
                                            .child(y1_btn_lbl),
                                    )
                                    .child(
                                        div()
                                            .max_w(px(58.0))
                                            .overflow_hidden()
                                            .text_color(p.on_surface_subtle)
                                            .child(y1_sub_lbl),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .justify_between()
                                    .items_end()
                                    .py(px(10.0))
                                    .text_color(if y1_has_data {
                                        p.on_primary_soft
                                    } else {
                                        p.on_surface_subtle
                                    })
                                    .when(y1_has_data, |el| {
                                        el.children(y1_ticks.into_iter().map(|v| {
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .child(format_axis_tick(v))
                                                .child(
                                                    div()
                                                        .w(px(5.0))
                                                        .h(px(1.0))
                                                        .bg(with_alpha(p.primary, 0.5)),
                                                )
                                        }))
                                    }),
                            ),
                    )
                    // Center GPU ScientificPlot Canvas
                    .child(
                        div()
                            .id("scientific-plot-area")
                            .flex_1()
                            .relative()
                            .min_w_0()
                            .min_h_0()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.canvas)
                            .overflow_hidden()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(Self::handle_plot_mouse_down),
                            )
                            .on_scroll(cx.listener(Self::handle_plot_scroll))
                            .child(
                                canvas(
                                    move |bounds, _window, _cx| {
                                        plot_bounds_ref.set(bounds);
                                        bounds
                                    },
                                    move |bounds, _, window, _cx| {
                                        paint_scientific_plot(bounds, &frame_for_canvas, window);
                                    },
                                )
                                .size_full(),
                            )
                            .when(no_curves_checked, |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            div()
                                                .px(px(16.0))
                                                .py(px(10.0))
                                                .rounded(px(6.0))
                                                .bg(with_alpha(p.surface, 0.9))
                                                .border_1()
                                                .border_color(p.border_strong)
                                                .text_color(p.on_surface_muted)
                                                .child("按需加载模式：请在左侧参数列表勾选要显示的列（未勾选列不占内存）"),
                                        ),
                                )
                            })
                            .when_some(inspector_card, |el, card| el.child(card)),
                    )
                    // Right Y2 Axis Gutter (direct drag & wheel zoom ONLY Y2!)
                    .child(
                        div()
                            .id("y2-axis-gutter")
                            .w(px(66.0))
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .justify_between()
                            .pb(px(8.0))
                            .pl(px(6.0))
                            .border_l_1()
                            .border_color(if selected_y_slot == Some(YAxisSlot::Y2) {
                                p.amber
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .cursor_ns_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, _| {
                                    this.drag = Some(DragKind::Y2AxisPan {
                                        last_y: ev.position.y,
                                    });
                                }),
                            )
                            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                                if let Some(f) = scroll_zoom_factor(ev) {
                                    this.state.lock().unwrap().viewport.y2.zoom_around(0.5, f);
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_start()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .id("btn-y2-cfg")
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(p.amber_soft)
                                            .border_1()
                                            .border_color(with_alpha(p.amber, 0.45))
                                            .text_color(p.on_amber_soft)
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let mut st = this.state.lock().unwrap();
                                                st.open_dropdown =
                                                    if st.open_dropdown == Some(OpenDropdown::Y2Axis)
                                                    {
                                                        None
                                                    } else {
                                                        Some(OpenDropdown::Y2Axis)
                                                    };
                                                cx.notify();
                                            }))
                                            .child(y2_btn_lbl),
                                    )
                                    .child(
                                        div()
                                            .max_w(px(58.0))
                                            .overflow_hidden()
                                            .text_color(p.on_surface_subtle)
                                            .child(y2_sub_lbl),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .justify_between()
                                    .items_start()
                                    .py(px(10.0))
                                    .text_color(if y2_has_data {
                                        p.on_amber_soft
                                    } else {
                                        p.on_surface_subtle
                                    })
                                    .when(y2_has_data, |el| {
                                        el.children(y2_ticks.into_iter().map(|v| {
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .child(
                                                    div()
                                                        .w(px(5.0))
                                                        .h(px(1.0))
                                                        .bg(with_alpha(p.amber, 0.5)),
                                                )
                                                .child(format_axis_tick(v))
                                        }))
                                    }),
                            ),
                    ),
            )
            // Bottom X-Axis Tick Bar (direct drag & wheel zoom ONLY X!)
            .child(
                div()
                    .id("x-axis-tick-bar")
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .px(px(66.0))
                    .relative()
                    .cursor_ew_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, _| {
                            this.drag = Some(DragKind::XAxisPan {
                                last_x: ev.position.x,
                            });
                        }),
                    )
                    .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                        if let Some(f) = scroll_zoom_factor(ev) {
                            this.state.lock().unwrap().viewport.zoom_x(0.5, f);
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_color(p.on_surface_muted)
                            .children(x_ticks.into_iter().enumerate().map(|(i, lbl)| {
                                div()
                                    .text_color(if i == 3 {
                                        p.on_surface
                                    } else {
                                        p.on_surface_muted
                                    })
                                    .child(lbl)
                            })),
                    )
                    .child(
                        div()
                            .id("btn-x-cfg")
                            .absolute()
                            .right(px(8.0))
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(p.surface_elevated)
                            .border_1()
                            .border_color(p.border)
                            .text_color(p.on_emerald_soft)
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.open_dropdown = if st.open_dropdown == Some(OpenDropdown::XAxis)
                                {
                                    None
                                } else {
                                    Some(OpenDropdown::XAxis)
                                };
                                cx.notify();
                            }))
                            .child("X ▾"),
                    ),
            )
            // Axis popover mounted OUTSIDE scientific-plot-area so clicks inside NEVER bubble to plot!
            .when_some(axis_popover_kind, |el, pop| {
                el.child(self.render_axis_dropdown_popover(p, pop, cx))
            })
    }

    /// Y1 / Y2 axis popover: lets user switch WHICH checked parameters (ONLY checked ones!) bind to Y1/Y2 + P1~P99 scaling!
    fn render_axis_dropdown_popover(
        &self,
        p: Palette,
        pop: OpenDropdown,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let st = self.state.lock().unwrap();
        let checked = st.checked_curves();
        let (title, slot_opt, is_p99, gap_mult) = match pop {
            OpenDropdown::Y1Axis => (
                "Y1 左轴 · 切换已勾选参数",
                Some(YAxisSlot::Y1),
                st.session.y1_axis.spike_resistant_p1_p99,
                st.session.gap_multiplier,
            ),
            OpenDropdown::Y2Axis => (
                "Y2 右轴 · 切换已勾选参数",
                Some(YAxisSlot::Y2),
                st.session.y2_axis.spike_resistant_p1_p99,
                st.session.gap_multiplier,
            ),
            _ => ("X 时间轴 & 断采断线", None, false, st.session.gap_multiplier),
        };
        drop(st);

        div()
            .id("axis-dropdown-popover")
            .absolute()
            .when(pop == OpenDropdown::Y1Axis, |el| el.top(px(36.0)).left(px(72.0)))
            .when(pop == OpenDropdown::Y2Axis, |el| el.top(px(36.0)).right(px(72.0)))
            .when(pop == OpenDropdown::XAxis, |el| el.bottom(px(32.0)).right(px(16.0)))
            .w(px(270.0))
            .rounded(px(6.0))
            .bg(p.surface)
            .border_1()
            .border_color(p.border_strong)
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().font_semibold().text_color(p.on_surface).child(title))
                    .child(
                        div()
                            .id("close-axis-pop")
                            .cursor_pointer()
                            .text_color(p.on_surface_muted)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().open_dropdown = None;
                                cx.notify();
                            }))
                            .child("×"),
                    ),
            )
            // Checked-only parameter switcher for Y1 / Y2 (User Feedback #2!)
            .when_some(slot_opt, |el, slot| {
                let rows: Vec<_> = checked
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let on_this_axis = c.y_axis == slot;
                        let key_clone = c.key.clone();
                        let rid = SharedString::from(format!("axis-bind-{slot:?}-{i}"));
                        let target_slot = if on_this_axis { slot.toggle() } else { slot };
                        div()
                            .id(rid)
                            .px(px(7.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .bg(if on_this_axis {
                                if slot == YAxisSlot::Y1 {
                                    p.primary_soft
                                } else {
                                    p.amber_soft
                                }
                            } else {
                                p.canvas
                            })
                            .border_1()
                            .border_color(if on_this_axis {
                                if slot == YAxisSlot::Y1 {
                                    with_alpha(p.primary, 0.45)
                                } else {
                                    with_alpha(p.amber, 0.45)
                                }
                            } else {
                                p.border
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state
                                    .lock()
                                    .unwrap()
                                    .set_series_y_axis(&key_clone, target_slot);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .w(px(6.0))
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(hex_to_hsla(&c.color_hex)),
                                    )
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .text_color(p.on_surface)
                                            .child(c.label.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_color(if on_this_axis {
                                        p.on_emerald_soft
                                    } else {
                                        p.on_surface_subtle
                                    })
                                    .child(if on_this_axis {
                                        format!("✓ {}", slot.label())
                                    } else {
                                        format!("切到 {}", slot.label())
                                    }),
                            )
                    })
                    .collect();

                el.child(if rows.is_empty() {
                    div()
                        .text_color(p.on_surface_subtle)
                        .child("左侧列表尚未勾选任何参数")
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(rows)
                        .into_any_element()
                })
                .child(
                    div()
                        .id("toggle-p1-p99")
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(4.0))
                        .bg(if is_p99 {
                            p.emerald_soft
                        } else {
                            p.surface_elevated
                        })
                        .border_1()
                        .border_color(if is_p99 { p.emerald } else { p.border })
                        .text_color(if is_p99 {
                            p.on_emerald_soft
                        } else {
                            p.on_surface
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let mut st = this.state.lock().unwrap();
                            match slot {
                                YAxisSlot::Y1 => {
                                    st.session.y1_axis.spike_resistant_p1_p99 =
                                        !st.session.y1_axis.spike_resistant_p1_p99;
                                }
                                YAxisSlot::Y2 => {
                                    st.session.y2_axis.spike_resistant_p1_p99 =
                                        !st.session.y2_axis.spike_resistant_p1_p99;
                                }
                            }
                            st.auto_scale_single_y(slot);
                            cx.notify();
                        }))
                        .child(if is_p99 {
                            "☑ 抗尖峰自适应 (P1~P99)"
                        } else {
                            "☐ 抗尖峰自适应 (P1~P99)"
                        }),
                )
                .child(step_btn(
                    "btn-autofit-this-y",
                    "↺ 自动适配当前轴量程",
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.state.lock().unwrap().auto_scale_single_y(slot);
                        cx.notify();
                    }),
                ))
            })
            .when(pop == OpenDropdown::XAxis, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_color(p.on_surface_muted)
                                .child(format!("断采断线阈值: {:.0}×dt", gap_mult)),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(4.0))
                                .child(step_btn(
                                    "gap-dec",
                                    "-",
                                    p,
                                    cx.listener(|this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        st.session.gap_multiplier =
                                            (st.session.gap_multiplier - 2.0).max(2.0);
                                        cx.notify();
                                    }),
                                ))
                                .child(step_btn(
                                    "gap-inc",
                                    "+",
                                    p,
                                    cx.listener(|this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        st.session.gap_multiplier =
                                            (st.session.gap_multiplier + 5.0).min(50.0);
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
                .child(step_btn(
                    "clear-work-win",
                    "清除当前工作区间框选",
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.state.lock().unwrap().session.work_window = None;
                        cx.notify();
                    }),
                ))
            })
    }

    fn render_dual_time_dock(
        &self,
        p: Palette,
        x2_locked: bool,
        has_stale: bool,
        open_dd: Option<OpenDropdown>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let st = self.state.lock().unwrap();
        let all_sources: Vec<(SourceId, String)> = st
            .session
            .sources
            .iter()
            .map(|s| (s.source_id.clone(), s.display_name.clone()))
            .collect();
        let x1_id = st.session.x1_baseline_source.clone();
        let x2_id = st.session.x2_active_source.clone();

        let x1_name = x1_id
            .as_ref()
            .and_then(|id| all_sources.iter().find(|(sid, _)| sid == id))
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| "无基准源".into());

        let (x2_name, x2_offset_ms) = x2_id
            .as_ref()
            .and_then(|id| st.session.sources.iter().find(|s| &s.source_id == id))
            .map(|s| (s.display_name.clone(), s.offset_ms))
            .unwrap_or_else(|| ("无对齐源".into(), 0));

        let x1_meta = x1_id
            .as_ref()
            .and_then(|id| st.loaded.iter().find(|l| &l.meta.source_id == id))
            .map(|l| (l.meta.t_min_ms, l.meta.t_max_ms));

        let vp_start = st.viewport.x_start_ms;
        let vp_end = st.viewport.x_end_ms;
        let vp_span = st.viewport.x_span_ms();

        let (total_span_text, bracket) = if let Some((tmin, tmax)) = x1_meta {
            let full = (tmax - tmin).max(1) as f64;
            let b0 = ((vp_start - tmin) as f64 / full).clamp(0.0, 1.0) as f32;
            let b1 = ((vp_end - tmin) as f64 / full).clamp(0.0, 1.0) as f32;
            let mins = (tmax - tmin) / 60_000;
            let h = mins / 60;
            let m = mins % 60;
            (
                format!(
                    "{} — {} ({h}h {m:02}m)",
                    format_epoch_ms_hms(tmin),
                    format_epoch_ms_hms(tmax)
                ),
                Some((b0, b1)),
            )
        } else {
            ("—".into(), None)
        };

        let x1_labels: Vec<String> = (0..5)
            .map(|i| format_epoch_ms_hms(vp_start + (vp_span * i) / 4))
            .collect();
        let x2_labels: Vec<String> = (0..5)
            .map(|i| format_epoch_ms_hms(vp_start + (vp_span * i) / 4 - x2_offset_ms))
            .collect();
        drop(st);

        let x2_bounds_ref = self.last_x2_bounds.clone();

        div()
            .bg(p.surface)
            .border_t_1()
            .border_color(p.border)
            .px(px(10.0))
            .py(px(6.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .flex_shrink_0()
            .relative()
            // Floating source picker menu for X1 or X2
            .when(
                matches!(
                    open_dd,
                    Some(OpenDropdown::X1Source) | Some(OpenDropdown::X2Source)
                ),
                |el| {
                    let is_x1_menu = open_dd == Some(OpenDropdown::X1Source);
                    el.child(
                        div()
                            .rounded(px(4.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(if is_x1_menu { p.primary } else { p.amber })
                            .p(px(4.0))
                            .flex()
                            .flex_wrap()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(3.0))
                                    .text_color(p.on_surface_muted)
                                    .child(if is_x1_menu {
                                        "选择 X1 基准源:"
                                    } else {
                                        "选择 X2 对齐源:"
                                    }),
                            )
                            .children(all_sources.iter().enumerate().map(|(i, (sid, name))| {
                                let sid_c = sid.clone();
                                let sel = if is_x1_menu {
                                    x1_id.as_ref() == Some(sid)
                                } else {
                                    x2_id.as_ref() == Some(sid)
                                };
                                let oid = SharedString::from(format!("dock-src-opt-{i}"));
                                div()
                                    .id(oid)
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(3.0))
                                    .cursor_pointer()
                                    .bg(if sel {
                                        p.primary_soft
                                    } else {
                                        p.surface_elevated
                                    })
                                    .text_color(if sel {
                                        p.on_primary_soft
                                    } else {
                                        p.on_surface
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        if is_x1_menu {
                                            st.session.x1_baseline_source = Some(sid_c.clone());
                                        } else {
                                            st.session.x2_active_source = Some(sid_c.clone());
                                        }
                                        st.open_dropdown = None;
                                        cx.notify();
                                    }))
                                    .child(name.clone())
                            })),
                    )
                },
            )
            // Stale snapshot recovery banner
            .when(has_stale, |el| {
                el.child(
                    div()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(4.0))
                        .bg(p.amber_soft)
                        .border_1()
                        .border_color(with_alpha(p.amber, 0.5))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_color(p.on_amber_soft)
                                .child("⚠ X2 偏移已变动，依赖它的派生图层已保留为灰色旧快照"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(step_btn(
                                    "btn-restore-offset",
                                    "恢复原偏移",
                                    p,
                                    cx.listener(|this, _, _, cx| {
                                        this.state.lock().unwrap().restore_pre_drag_x2_offset();
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    div()
                                        .id("btn-recalc-new-offset")
                                        .px(px(8.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(p.primary)
                                        .text_color(p.on_primary)
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.run_calc_from_inputs(cx);
                                            cx.notify();
                                        }))
                                        .child("按新偏移重算"),
                                ),
                        ),
                )
            })
            // Top Row: X1 基准
            .child(
                div()
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(176.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(p.primary))
                            .child(div().text_color(p.on_primary_soft).child("X1 基准"))
                            .child(
                                div()
                                    .id("btn-pick-x1")
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border)
                                    .overflow_hidden()
                                    .cursor_pointer()
                                    .text_color(p.on_surface)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        st.open_dropdown =
                                            if st.open_dropdown == Some(OpenDropdown::X1Source) {
                                                None
                                            } else {
                                                Some(OpenDropdown::X1Source)
                                            };
                                        cx.notify();
                                    }))
                                    .child(format!("{x1_name} ▾")),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .rounded(px(4.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.border)
                            .relative()
                            .overflow_hidden()
                            .child(
                                canvas(
                                    |bounds, _, _| bounds,
                                    move |bounds, _, window, _| {
                                        paint_ruler_ticks(bounds, p.primary, true, bracket, window);
                                    },
                                )
                                .size_full(),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .px(px(12.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_color(p.on_primary_soft)
                                    .children(x1_labels.into_iter().map(|s| div().child(s))),
                            ),
                    )
                    .child(
                        div()
                            .w(px(230.0))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .text_color(p.on_surface_muted)
                            .child(total_span_text),
                    ),
            )
            // Bottom Row: X2 对齐
            .child(
                div()
                    .h(px(28.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(176.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(if x2_locked {
                                p.emerald
                            } else {
                                p.amber
                            }))
                            .child(
                                div()
                                    .text_color(if x2_locked {
                                        p.on_emerald_soft
                                    } else {
                                        p.on_amber_soft
                                    })
                                    .child("X2 对齐"),
                            )
                            .child(
                                div()
                                    .id("btn-pick-x2")
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border)
                                    .overflow_hidden()
                                    .cursor_pointer()
                                    .text_color(p.on_surface)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        st.open_dropdown =
                                            if st.open_dropdown == Some(OpenDropdown::X2Source) {
                                                None
                                            } else {
                                                Some(OpenDropdown::X2Source)
                                            };
                                        cx.notify();
                                    }))
                                    .child(format!("{x2_name} ▾")),
                            ),
                    )
                    .child(
                        div()
                            .id("x2-scrub-track")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .rounded(px(4.0))
                            .bg(if x2_locked {
                                p.emerald_soft
                            } else {
                                p.amber_soft
                            })
                            .border_1()
                            .border_color(if x2_locked {
                                with_alpha(p.emerald, 0.5)
                            } else {
                                with_alpha(p.amber, 0.65)
                            })
                            .relative()
                            .overflow_hidden()
                            .when(!x2_locked, |el| {
                                el.cursor_ew_resize().on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, ev: &MouseDownEvent, _, _| {
                                        this.drag = Some(DragKind::X2Scrub {
                                            last_x: ev.position.x,
                                        });
                                    }),
                                )
                            })
                            .child(
                                canvas(
                                    move |bounds, _, _| {
                                        x2_bounds_ref.set(bounds);
                                        bounds
                                    },
                                    move |bounds, _, window, _| {
                                        paint_ruler_ticks(
                                            bounds,
                                            if x2_locked { p.emerald } else { p.amber },
                                            false,
                                            None,
                                            window,
                                        );
                                    },
                                )
                                .size_full(),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .pl(px(8.0))
                                    .pr(px(88.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_color(if x2_locked {
                                        p.on_emerald_soft
                                    } else {
                                        p.on_amber_soft
                                    })
                                    .children(x2_labels.into_iter().map(|s| div().child(s))),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .right(px(6.0))
                                    .top(px(4.0))
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(3.0))
                                    .bg(with_alpha(p.canvas, 0.9))
                                    .border_1()
                                    .border_color(if x2_locked {
                                        with_alpha(p.emerald, 0.4)
                                    } else {
                                        with_alpha(p.amber, 0.4)
                                    })
                                    .text_color(if x2_locked {
                                        p.on_emerald_soft
                                    } else {
                                        p.on_amber_soft
                                    })
                                    .child(if x2_locked {
                                        "🔒 联动锁定"
                                    } else {
                                        "⇄ 拖动对齐"
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(step_btn(
                                "btn-align-start",
                                "起点对齐",
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().align_x2_start_to_x1();
                                    cx.notify();
                                }),
                            ))
                            .child(step_btn(
                                "btn-off-m1s",
                                "-1s",
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().adjust_x2_offset_ms(-1000);
                                    cx.notify();
                                }),
                            ))
                            .child(step_btn(
                                "btn-off-m01s",
                                "-0.1",
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().adjust_x2_offset_ms(-100);
                                    cx.notify();
                                }),
                            ))
                            .child(
                                div()
                                    .min_w(px(54.0))
                                    .flex()
                                    .justify_center()
                                    .text_color(if x2_locked {
                                        p.on_emerald_soft
                                    } else {
                                        p.on_amber_soft
                                    })
                                    .child(format_offset_ms(x2_offset_ms)),
                            )
                            .child(step_btn(
                                "btn-off-p01s",
                                "+0.1",
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().adjust_x2_offset_ms(100);
                                    cx.notify();
                                }),
                            ))
                            .child(step_btn(
                                "btn-off-p1s",
                                "+1s",
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().adjust_x2_offset_ms(1000);
                                    cx.notify();
                                }),
                            ))
                            .child(
                                div()
                                    .id("btn-lock-x2")
                                    .ml(px(2.0))
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .bg(if x2_locked {
                                        p.emerald_soft
                                    } else {
                                        p.amber_soft
                                    })
                                    .border_1()
                                    .border_color(if x2_locked { p.emerald } else { p.amber })
                                    .text_color(if x2_locked {
                                        p.on_emerald_soft
                                    } else {
                                        p.on_amber_soft
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        st.session.x2_locked = !st.session.x2_locked;
                                        cx.notify();
                                    }))
                                    .child(if x2_locked { "🔒 已锁定" } else { "🔓 锁定" }),
                            ),
                    ),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_status_bar(
        &self,
        p: Palette,
        frame: &PlotFrame,
        selected_label: &str,
        tool_mode: PlotToolMode,
        resident_mb: f64,
        render_ms: f64,
        status_toast: Option<&str>,
        last_error: Option<&str>,
    ) -> impl IntoElement {
        let right_hint = if let Some(err) = last_error {
            format!("错误: {err}")
        } else if let Some(msg) = status_toast {
            msg.to_string()
        } else {
            match tool_mode {
                PlotToolMode::Pan => {
                    "点选曲线单轴缩放 · 直接滚轮/拖左Y1/右Y2/底X轴可独立缩放".to_string()
                }
                PlotToolMode::BoxSelect => "横向拖拽框选分析工作区间".to_string(),
            }
        };

        div()
            .h(px(24.0))
            .bg(p.surface)
            .border_t_1()
            .border_color(p.border)
            .px(px(12.0))
            .flex()
            .items_center()
            .justify_between()
            .text_color(p.on_surface_muted)
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(format!(
                        "X1: {} — {}",
                        format_epoch_ms_hms(frame.viewport.x_start_ms),
                        format_epoch_ms_hms(frame.viewport.x_end_ms)
                    ))
                    .child(div().text_color(p.on_surface_subtle).child("|"))
                    .child(
                        div()
                            .text_color(p.on_surface)
                            .child(format!("已选: {selected_label}")),
                    )
                    .child(div().text_color(p.on_surface_subtle).child("|"))
                    .child(
                        div()
                            .text_color(p.on_emerald_soft)
                            .child(format!("16G 预算 · 常驻 {resident_mb:.1} MB")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_color(if last_error.is_some() {
                                p.on_rose_soft
                            } else {
                                p.on_surface_muted
                            })
                            .child(right_hint),
                    )
                    .child(div().text_color(p.on_surface_subtle).child("|"))
                    .child(
                        div()
                            .text_color(p.on_surface)
                            .child(format!("{render_ms:.2} ms · M4")),
                    ),
            )
    }

    fn render_data_table(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let st = self.state.lock().unwrap();
        let src_items: Vec<(SourceId, String)> = st
            .session
            .sources
            .iter()
            .map(|s| (s.source_id.clone(), s.display_name.clone()))
            .collect();
        let cur_idx = st.table_source_idx;
        let pending_close = st.pending_close_source.clone();
        let page = st.cached_table_page.clone();
        drop(st);

        let header_tabs: Vec<_> = src_items
            .into_iter()
            .enumerate()
            .map(|(i, (sid, name))| {
                let id = SharedString::from(format!("tbl-src-{i}"));
                let close_id = SharedString::from(format!("tbl-close-{i}"));
                let confirm_id = SharedString::from(format!("tbl-confirm-{i}"));
                let cancel_id = SharedString::from(format!("tbl-cancel-{i}"));
                let active = i == cur_idx;
                let is_pending = pending_close.as_ref() == Some(&sid);
                let sid_c = sid.clone();
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .bg(if active {
                        p.primary_soft
                    } else {
                        p.surface_elevated
                    })
                    .border_1()
                    .border_color(if active { p.primary } else { p.border })
                    .child(
                        div()
                            .id(id)
                            .cursor_pointer()
                            .text_color(if active {
                                p.on_primary_soft
                            } else {
                                p.on_surface_muted
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.table_source_idx = i;
                                st.table_page_start = 0;
                                st.ensure_table_page();
                                cx.notify();
                            }))
                            .child(name),
                    )
                    .child(if is_pending {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .id(confirm_id)
                                    .px(px(4.0))
                                    .rounded(px(3.0))
                                    .bg(p.rose)
                                    .text_color(p.on_primary)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        st.close_source(i);
                                        st.ensure_table_page();
                                        cx.notify();
                                    }))
                                    .child("关闭"),
                            )
                            .child(
                                div()
                                    .id(cancel_id)
                                    .px(px(4.0))
                                    .rounded(px(3.0))
                                    .bg(p.canvas)
                                    .text_color(p.on_surface_muted)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.state.lock().unwrap().pending_close_source = None;
                                        cx.notify();
                                    }))
                                    .child("取消"),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .id(close_id)
                            .cursor_pointer()
                            .text_color(p.on_surface_subtle)
                            .hover(|s| s.text_color(p.on_rose_soft))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.lock().unwrap().pending_close_source =
                                    Some(sid_c.clone());
                                cx.notify();
                            }))
                            .child("×")
                            .into_any_element()
                    })
            })
            .collect();

        let body = if let Some(pg) = page {
            let total = pg.total_rows;
            let start = pg.start_row;
            let end = (start + pg.rows.len() as u64).min(total);
            let col_count = pg.columns.len().min(8);

            div()
                .flex_1()
                .flex()
                .flex_col()
                .min_h_0()
                .child(
                    div()
                        .px(px(12.0))
                        .py(px(6.0))
                        .bg(p.surface)
                        .border_b_1()
                        .border_color(p.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_color(p.on_surface_muted)
                                .child(format!("虚拟化分页: 第 {start}..{end} 行 / 共 {total} 行")),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(6.0))
                                .child(step_btn(
                                    "tbl-prev",
                                    "← 上一页",
                                    p,
                                    cx.listener(|this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        st.table_page_start = st.table_page_start.saturating_sub(50);
                                        st.ensure_table_page();
                                        cx.notify();
                                    }),
                                ))
                                .child(step_btn(
                                    "tbl-next",
                                    "下一页 →",
                                    p,
                                    cx.listener(move |this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        if (st.table_page_start as u64 + 50) < total {
                                            st.table_page_start += 50;
                                            st.ensure_table_page();
                                        }
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .bg(p.surface_elevated)
                        .border_b_1()
                        .border_color(p.border)
                        .px(px(10.0))
                        .py(px(5.0))
                        .children(pg.columns.iter().take(col_count).map(|c| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .font_semibold()
                                .text_color(p.on_primary_soft)
                                .child(c.clone())
                        })),
                )
                .child(
                    div()
                        .id("tbl-rows-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(pg.rows.into_iter().enumerate().map(|(r_i, row)| {
                            div()
                                .flex()
                                .px(px(10.0))
                                .py(px(4.0))
                                .bg(if r_i % 2 == 0 {
                                    p.canvas
                                } else {
                                    p.surface_subtle
                                })
                                .border_b_1()
                                .border_color(with_alpha(p.border, 0.4))
                                .children(row.into_iter().take(col_count).map(|cell| {
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_color(p.on_surface)
                                        .child(cell)
                                }))
                        })),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(p.on_surface_muted)
                .child("暂无数据表")
                .into_any_element()
        };

        div()
            .flex_1()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(p.canvas)
            .child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .bg(p.surface)
                    .border_b_1()
                    .border_color(p.border)
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .children(header_tabs),
            )
            .child(body)
    }

    fn render_import_preview_modal(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let st = self.state.lock().unwrap();
        let Some(modal) = st.import_modal.clone() else {
            return div().into_any_element();
        };
        drop(st);

        let fname = modal
            .preview
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
            .to_string();

        let sheet_pills: Vec<_> = modal
            .preview
            .sheets
            .iter()
            .enumerate()
            .map(|(i, sh)| {
                let sname = sh.name.clone();
                let active = modal.selected_sheet.as_deref() == Some(sname.as_str());
                let kb = (sh.compressed_bytes as f64) / 1024.0;
                let sid = SharedString::from(format!("imp-sheet-{i}"));
                let path_clone = modal.preview.path.clone();
                div()
                    .id(sid)
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(4.0))
                    .bg(if active {
                        p.primary_soft
                    } else {
                        p.surface_elevated
                    })
                    .border_1()
                    .border_color(if active { p.primary } else { p.border })
                    .text_color(if active {
                        p.on_primary_soft
                    } else {
                        p.on_surface_muted
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .lock()
                            .unwrap()
                            .open_import_preview(&path_clone, Some(&sname));
                        cx.notify();
                    }))
                    .child(format!("{} ({kb:.0} KB)", sh.name))
            })
            .collect();

        let preview_rows: Vec<_> = modal
            .preview
            .sample_rows
            .iter()
            .take(12)
            .enumerate()
            .map(|(r_i, row)| {
                let is_hdr = r_i == modal.header_row;
                div()
                    .flex()
                    .gap(px(8.0))
                    .px(px(8.0))
                    .py(px(3.0))
                    .bg(if is_hdr {
                        p.primary_soft
                    } else if r_i % 2 == 0 {
                        p.canvas
                    } else {
                        p.surface_subtle
                    })
                    .child(
                        div()
                            .w(px(32.0))
                            .text_color(p.on_surface_subtle)
                            .child(format!("R{}", r_i + 1)),
                    )
                    .children(row.iter().take(6).map(|c| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_color(if is_hdr {
                                p.on_primary_soft
                            } else {
                                p.on_surface
                            })
                            .child(c.clone())
                    }))
            })
            .collect();

        div()
            .absolute()
            .inset_0()
            .bg(with_alpha(p.canvas, 0.78))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(740.0))
                    .max_h(px(560.0))
                    .rounded(px(8.0))
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border_strong)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(p.on_surface)
                                    .child(format!("前 50 行流式预检 · {fname}")),
                            )
                            .child(
                                div()
                                    .id("imp-close")
                                    .cursor_pointer()
                                    .text_color(p.on_surface_muted)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.state.lock().unwrap().import_modal = None;
                                        cx.notify();
                                    }))
                                    .child("×"),
                            ),
                    )
                    .when(!sheet_pills.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(div().text_color(p.on_surface_muted).child("工作表:"))
                                .children(sheet_pills),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(format!("表头行: R{}", modal.header_row + 1))
                                    .child(step_btn(
                                        "imp-hdr-m",
                                        "-",
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(m) =
                                                this.state.lock().unwrap().import_modal.as_mut()
                                            {
                                                m.header_row = m.header_row.saturating_sub(1);
                                            }
                                            cx.notify();
                                        }),
                                    ))
                                    .child(step_btn(
                                        "imp-hdr-p",
                                        "+",
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(m) =
                                                this.state.lock().unwrap().import_modal.as_mut()
                                            {
                                                m.header_row = (m.header_row + 1).min(48);
                                            }
                                            cx.notify();
                                        }),
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(format!("时间列: C{}", modal.time_col + 1))
                                    .child(step_btn(
                                        "imp-tcol-m",
                                        "-",
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(m) =
                                                this.state.lock().unwrap().import_modal.as_mut()
                                            {
                                                m.time_col = m.time_col.saturating_sub(1);
                                            }
                                            cx.notify();
                                        }),
                                    ))
                                    .child(step_btn(
                                        "imp-tcol-p",
                                        "+",
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(m) =
                                                this.state.lock().unwrap().import_modal.as_mut()
                                            {
                                                m.time_col += 1;
                                            }
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(p.border)
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .children(preview_rows),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(step_btn(
                                "imp-cancel",
                                "取消",
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().import_modal = None;
                                    cx.notify();
                                }),
                            ))
                            .child(
                                div()
                                    .id("imp-confirm")
                                    .px(px(14.0))
                                    .py(px(5.0))
                                    .rounded(px(4.0))
                                    .bg(p.primary)
                                    .text_color(p.on_primary)
                                    .font_semibold()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        if let Err(e) = st.confirm_import_modal() {
                                            st.last_error = Some(format!("流式导入失败: {e}"));
                                        }
                                        cx.notify();
                                    }))
                                    .child("流式入库（按需勾选加载）"),
                            ),
                    ),
            )
            .into_any_element()
    }
}

fn format_axis_tick(v: f64) -> String {
    let av = v.abs();
    if av >= 10_000.0 || (av > 0.0 && av < 0.01) {
        format!("{v:.2e}")
    } else if av >= 100.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

pub fn seg_tab(
    id: &'static str,
    label: &'static str,
    active: bool,
    p: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(22.0))
        .px(px(8.0))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .cursor_pointer()
        .bg(if active {
            p.surface_elevated
        } else {
            gpui_kit::transparent_black()
        })
        .border_1()
        .border_color(if active {
            p.border_strong
        } else {
            gpui_kit::transparent_black()
        })
        .text_color(if active {
            p.on_surface
        } else {
            p.on_surface_muted
        })
        .on_click(on_click)
        .child(label)
}

pub fn seg_tab_primary(
    id: &'static str,
    label: &'static str,
    active: bool,
    p: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(22.0))
        .px(px(8.0))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .cursor_pointer()
        .bg(if active {
            p.primary_soft
        } else {
            gpui_kit::transparent_black()
        })
        .border_1()
        .border_color(if active {
            with_alpha(p.primary, 0.35)
        } else {
            gpui_kit::transparent_black()
        })
        .text_color(if active {
            p.on_primary_soft
        } else {
            p.on_surface_muted
        })
        .on_click(on_click)
        .child(label)
}

pub fn step_btn(
    id: &'static str,
    label: &'static str,
    p: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(6.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .bg(p.surface_elevated)
        .border_1()
        .border_color(p.border)
        .text_color(p.on_surface_muted)
        .cursor_pointer()
        .hover(|s| s.text_color(p.on_surface).border_color(p.border_strong))
        .on_click(on_click)
        .child(label)
}

pub fn exec_primary_button(
    id: &'static str,
    label: &'static str,
    p: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w_full()
        .py(px(7.0))
        .px(px(12.0))
        .rounded(px(6.0))
        .bg(p.primary)
        .text_color(p.on_primary)
        .font_semibold()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.opacity(0.9))
        .on_click(on_click)
        .child(label)
}
