use crate::icons::{IconTone, UiIcon, app_logo, ui_icon};
use crate::plot_canvas::{CanvasEvent, PlotCanvasView, PlotTimings, paint_ruler_ticks};
use crate::state::{DrawerMode, ImportIntent, OpenDropdown, SegmentChip, WorkbenchState};
use crate::tokens::{Palette, hex_to_hsla, with_alpha};
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Bounds, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render, ScrollDelta,
    ScrollEvent, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, canvas,
    div, px,
};
use myplot_contract::*;
use myplot_viewport::{format_epoch_ms_hms, format_offset_ms, nice_ticks};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// Drags owned by the WORKBENCH (axis gutters and the X2 alignment dock).
/// Panning / box-selecting inside the plot itself lives in `PlotCanvasView`.
#[derive(Debug, Clone, Copy)]
enum DragKind {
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
    last_x2_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The scientific plot is a separate entity: pointer moves, drags and hover land on it only,
    /// so this workbench tree (toolbar / sidebar / drawer / dock) is no longer rebuilt per move.
    canvas: Entity<PlotCanvasView>,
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

        // The plot is its own entity. Events it emits mean "the surrounding UI is stale now":
        // a curve got selected, a box selection landed, or the viewport moved enough that the
        // axis gutters / dock rulers need new labels.
        let canvas = cx.new(|_cx| PlotCanvasView::new(state.clone()));
        let canvas_sub = cx.subscribe(&canvas, |_this, _, _ev: &CanvasEvent, cx| cx.notify());

        let this = Self {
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
            _subscriptions: vec![sub, canvas_sub],
            drag: None,
            last_x2_bounds: Rc::new(Cell::new(Bounds::default())),
            canvas,
        };
        this.spawn_ipc_wake(cx);
        this
    }

    /// Poll the IPC wake flag: an AI-issued mutation (import / offset / cleaning / calc) must
    /// be on screen immediately, without the user having to move the mouse.
    fn spawn_ipc_wake(&self, cx: &mut Context<Self>) {
        let wake = self.state.lock().unwrap().ipc_wake.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(70))
                    .await;
                if !wake.load(std::sync::atomic::Ordering::Relaxed) {
                    continue;
                }
                wake.store(false, std::sync::atomic::Ordering::Relaxed);
                if this.update(cx, |view, cx| view.wake_from_ipc(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Repaint everything after an external (IPC) mutation: the canvas rebuilds its geometry
    /// because the scene revision changed, and the surrounding panes re-render.
    fn wake_from_ipc(&mut self, cx: &mut Context<Self>) {
        self.canvas.update(cx, |view, cx| {
            view.invalidate();
            cx.notify();
        });
        cx.notify();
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

    /// Pick another recording and splice it onto `src_idx` (never merged into one Parquet).
    fn attach_segment_dialog(&mut self, src_idx: usize, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("拼接到已有数据源 (.xlsx / .csv / .tsv / .txt / .parquet)")
            .add_filter(
                "MyPlot 支持的数据格式",
                &["xlsx", "xlsm", "csv", "tsv", "txt", "log", "parquet", "pq"],
            )
            .pick_file()
        {
            let mut st = self.state.lock().unwrap();
            match st.quick_attach_segment(src_idx, &path) {
                Ok(_) => st.last_error = None,
                Err(e) => {
                    st.last_error = Some(format!("拼接失败: {e}"));
                    st.status_message = None;
                }
            }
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

    fn handle_global_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Sole forwarder for pointer motion. The canvas has no `on_mouse_move` of its own,
        // so hover and every drag step reach it exactly once (it used to be called twice per
        // event), it re-renders ONLY itself (cached Paths, no tree rebuild), and this
        // workbench keeps handling the axis-gutter / X2-dock drags it owns.
        let plot_bounds = self.canvas.read(cx).plot_bounds();
        let pw: f32 = plot_bounds.size.width.into();
        let ph: f32 = plot_bounds.size.height.into();
        let inside_plot = pw > 1.0
            && ph > 1.0
            && ev.position.x >= plot_bounds.origin.x
            && ev.position.x <= plot_bounds.origin.x + plot_bounds.size.width
            && ev.position.y >= plot_bounds.origin.y
            && ev.position.y <= plot_bounds.origin.y + plot_bounds.size.height;
        if inside_plot || self.canvas.read(cx).has_active_drag() {
            self.canvas
                .update(cx, |view, cx| view.handle_pointer_move(ev, cx));
        }

        let Some(drag) = self.drag else {
            return;
        };

        match drag {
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
        // The canvas owns plot drags; the workbench owns gutter / dock drags. Releases are
        // handled HERE only (and, for the middle button, wherever the pointer happens to be),
        // so a drag that leaves the plot can never stay glued.
        match ev.button {
            MouseButton::Left => {
                self.canvas
                    .update(cx, |view, cx| view.handle_pointer_up(ev, cx));
            }
            MouseButton::Middle => {
                self.canvas.update(cx, |view, cx| view.end_forced_pan(cx));
            }
            _ => {}
        }
        self.drag = None;
    }

    /// Sole middle-button entry point: the canvas binds no `MouseButton::Middle` handler, so
    /// a press over the plot starts exactly one forced `X + Y1 + Y2` pan regardless of tool
    /// mode / curve selection (works over legend pills, the hint card and the box-selection
    /// bar too). `on_mouse_up(MouseButton::Middle)` ends it wherever the release lands.
    fn handle_root_middle_down(
        &mut self,
        ev: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ev.button != MouseButton::Middle {
            return;
        }
        let b = self.canvas.read(cx).plot_bounds();
        let inside = ev.position.x >= b.origin.x
            && ev.position.x <= b.origin.x + b.size.width
            && ev.position.y >= b.origin.y
            && ev.position.y <= b.origin.y + b.size.height;
        if inside {
            self.canvas
                .update(cx, |view, cx| view.start_forced_pan(ev.position, cx));
        }
    }

    /// Root-level left press: clicking anywhere outside an open dropdown collapses it
    /// (dropdown triggers / menus call `stop_propagation` so they are excluded).
    fn handle_root_mouse_down(
        &mut self,
        _ev: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut st = self.state.lock().unwrap();
        if st.open_dropdown.is_some() {
            st.open_dropdown = None;
            cx.notify();
        }
    }

}

/// Wheel zoom factor for the axis gutters (`< 1.0` zooms in, `> 1.0` zooms out).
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
        let p = Palette::for_mode(self.state.lock().unwrap().session.theme);

        // Anything the workbench changed (import, cleaning, visibility toggle, axis move,
        // X2 offset...) must reach the canvas entity, which owns the cached curve geometry.
        let scene_rev = self.state.lock().unwrap().scene_revision();
        if self.canvas.read(cx).rendered_revision() != scene_rev {
            self.canvas.update(cx, |view, cx| {
                view.invalidate();
                cx.notify();
            });
        }

        let (
            sidebar_collapsed,
            view_mode,
            tool_mode,
            wheel_mode,
            drawer_mode,
            calc_tab,
            x2_locked,
            drawer_open,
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
            viewport,
            legend,
            total_pts,
        ) = {
            let mut st = self.state.lock().unwrap();
            if st.view_mode == WorkspaceViewMode::DataTable && st.cached_table_page.is_none() {
                st.ensure_table_page();
            }
            let (sel_lbl, sel_y) = match &st.selected_curve {
                Some(sc) => (
                    Some(format!(
                        "{} [{}]",
                        st.label_for_key(Some(&sc.key)),
                        sc.y_axis.label()
                    )),
                    Some(sc.y_axis),
                ),
                None => (None, None),
            };
            (
                st.sidebar_collapsed,
                st.view_mode,
                st.tool_mode,
                st.wheel_zoom_mode,
                st.drawer_mode,
                st.calc_tab,
                st.session.x2_locked,
                st.drawer_mode.is_some(),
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
                st.viewport.clone(),
                st.visible_series_meta(),
                st.loaded
                    .iter()
                    .map(|l| l.meta.row_count as usize)
                    .max()
                    .unwrap_or(0),
            )
        };
        let timings = self.canvas.read(cx).timings();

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
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_root_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_global_mouse_up))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::handle_root_middle_down))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::handle_global_mouse_up))
            .child(self.render_top_toolbar(
                p,
                view_mode,
                tool_mode,
                wheel_mode,
                drawer_open,
                source_count,
                &project_name,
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
                                        &viewport,
                                        &legend,
                                        open_dd,
                                        selected_y_slot,
                                        cx,
                                    )
                                    .into_any_element(),
                            })
                            .child(self.render_dual_time_dock(p, x2_locked, has_stale, open_dd, cx))
                            .child(self.render_status_bar(
                                p,
                                cx,
                                &viewport,
                                selected_label.as_deref(),
                                resident_mb,
                                &timings,
                                ipc_connected,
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
        drawer_open: bool,
        source_count: usize,
        project_name: &str,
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
                            .child(ui_icon(UiIcon::Sidebar, IconTone::Muted, p.mode, 15.0)),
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
                            .child(app_logo(18.0))
                            .child(div().text_color(p.on_surface).font_semibold().child("MyPlot"))
                            .child(div().text_color(p.on_surface_subtle).child("/"))
                            .child(
                                div()
                                    .text_color(p.on_surface_muted)
                                    .child(format!("{source_count} 个数据源 · {project_name}")),
                            )
                            .child(
                                div()
                                    .id("btn-import")
                                    .ml(px(4.0))
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .rounded(px(4.0))
                                    .bg(p.primary_soft)
                                    .border_1()
                                    .border_color(with_alpha(p.primary, 0.3))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(p.primary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_native_file_picker(cx);
                                    }))
                                    .child(ui_icon(UiIcon::Plus, IconTone::Primary, p.mode, 12.0)),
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
                            .child(seg_icon_tab(
                                "tab-view-plot",
                                UiIcon::PlotChart,
                                view_mode == WorkspaceViewMode::Plot,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().view_mode = WorkspaceViewMode::Plot;
                                    cx.notify();
                                }),
                            ))
                            .child(seg_icon_tab(
                                "tab-view-table",
                                UiIcon::DataTable,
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
            // Center group: pan / box-select, wheel zoom axis, reset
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
                            .child(seg_icon_tab_primary(
                                "tool-pan",
                                UiIcon::PanMove,
                                tool_mode == PlotToolMode::Pan,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    st.tool_mode = PlotToolMode::Pan;
                                    st.status_message = Some("平移模式".into());
                                    cx.notify();
                                }),
                            ))
                            .child(seg_icon_tab_primary(
                                "tool-box",
                                UiIcon::BoxSelect,
                                tool_mode == PlotToolMode::BoxSelect,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    st.tool_mode = PlotToolMode::BoxSelect;
                                    st.status_message = Some("框选模式".into());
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
                            .child(seg_icon_tab(
                                "wheel-xy",
                                UiIcon::ZoomXy,
                                wheel_mode == WheelZoomMode::XY,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().wheel_zoom_mode = WheelZoomMode::XY;
                                    cx.notify();
                                }),
                            ))
                            .child(seg_icon_tab(
                                "wheel-x",
                                UiIcon::ZoomX,
                                wheel_mode == WheelZoomMode::X,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().wheel_zoom_mode = WheelZoomMode::X;
                                    cx.notify();
                                }),
                            ))
                            .child(seg_icon_tab(
                                "wheel-y",
                                UiIcon::ZoomY,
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
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(6.0))
                            .bg(p.surface_elevated)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.border_color(p.border_strong))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().reset_viewport();
                                cx.notify();
                            }))
                            .child(ui_icon(UiIcon::ResetView, IconTone::Muted, p.mode, 14.0)),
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
                            .id("btn-drawer")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(if drawer_open {
                                p.primary_soft
                            } else {
                                p.surface_elevated
                            })
                            .border_1()
                            .border_color(if drawer_open { p.primary } else { p.border })
                            .cursor_pointer()
                            .hover(|s| s.border_color(p.border_strong))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                // Both 数据清洗 and 分析计算 live in this drawer; the header
                                // switch chooses which one is shown.
                                st.drawer_mode = match st.drawer_mode {
                                    Some(_) => None,
                                    None => Some(DrawerMode::Clean),
                                };
                                st.open_dropdown = None;
                                cx.notify();
                            }))
                            .child(ui_icon(
                                UiIcon::CleanSparkle,
                                if drawer_open {
                                    IconTone::Primary
                                } else {
                                    IconTone::Muted
                                },
                                p.mode,
                                15.0,
                            )),
                    )
                    .child(
                        div()
                            .id("btn-export")
                            .h(px(28.0))
                            .w(px(28.0))
                            .rounded(px(6.0))
                            .bg(p.surface_elevated)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.border_color(p.border_strong))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_csv_dialog(cx);
                            }))
                            .child(ui_icon(
                                UiIcon::ExportDownload,
                                IconTone::Default,
                                p.mode,
                                15.0,
                            )),
                    )
            )
    }

    fn render_left_sidebar(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let filter_query = self.filter_input.read(cx).value().trim().to_lowercase();
        let st = self.state.lock().unwrap();
        let x1_id = st.session.x1_baseline_source.clone();
        let x2_id = st.session.x2_active_source.clone();
        let selected_key = st.selected_curve.as_ref().map(|sc| sc.key.clone());
        let pending_close = st.pending_close_source.clone();
        let segment_bar_open = st.segment_bar_expanded;
        // A single-source project has no X1/X2 distinction to advertise.
        let multi_source = st.session.sources.len() > 1;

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
                                                st.set_clean_target_source(src_idx);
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
                                                st.set_clean_target_source(src_idx);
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
                                        // Clicking the badge opens the cleaning drawer and
                                        // focuses THIS source, so "已洗" and the chain always match.
                                        let bid = SharedString::from(format!(
                                            "col-washed-{src_idx}-{col_id}"
                                        ));
                                        el.child(
                                            div()
                                                .id(bid)
                                                .px(px(4.0))
                                                .rounded(px(3.0))
                                                .bg(p.emerald_soft)
                                                .text_color(p.on_emerald_soft)
                                                .cursor_pointer()
                                                .hover(|h| h.bg(p.emerald))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    let mut st = this.state.lock().unwrap();
                                                    st.set_clean_target_source(src_idx);
                                                    st.drawer_mode = Some(DrawerMode::Clean);
                                                    cx.notify();
                                                }))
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
                                        // Clicking a source must also re-target the cleaning
                                        // drawer, otherwise it keeps showing another source's chain.
                                        st.set_clean_target_source(src_idx);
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
                                    // With ONE source there is no alignment to report, and the
                                    // 264 px sidebar needs every pixel for the file name, so the
                                    // X1/X2 badge only appears once a second source exists.
                                    .when(multi_source, |el| {
                                        el.child(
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
                                    })
                                    // Segment count of a spliced source: one click expands / collapses
                                    // the dock's segment bar, so the recordings are discoverable from
                                    // the sidebar too.
                                    .when(entry.is_multi_segment(), |el| {
                                        let badge_id =
                                            SharedString::from(format!("src-seg-badge-{src_idx}"));
                                        let seg_count = entry.segment_count();
                                        el.child(
                                            div()
                                                .id(badge_id)
                                                .h(px(16.0))
                                                .px(px(4.0))
                                                .rounded(px(3.0))
                                                .flex()
                                                .items_center()
                                                .gap(px(2.0))
                                                .bg(if segment_bar_open {
                                                    p.emerald_soft
                                                } else {
                                                    p.surface_elevated
                                                })
                                                .border_1()
                                                .border_color(if segment_bar_open {
                                                    p.emerald
                                                } else {
                                                    p.border
                                                })
                                                .text_color(if segment_bar_open {
                                                    p.on_emerald_soft
                                                } else {
                                                    p.on_surface_muted
                                                })
                                                .cursor_pointer()
                                                .hover(|h| h.border_color(p.emerald))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Ok(mut st) = this.state.lock() {
                                                        st.segment_bar_expanded =
                                                            !segment_bar_open;
                                                    }
                                                    cx.notify();
                                                }))
                                                .child(format!("{seg_count}段"))
                                                .child(if segment_bar_open { "▾" } else { "▸" }),
                                        )
                                    })
                                    // Splice another recording onto THIS source (named, because an
                                    // icon-only `+` was impossible to find).
                                    .child({
                                        let add_id =
                                            SharedString::from(format!("src-add-seg-{src_idx}"));
                                        div()
                                            .id(add_id)
                                            .h(px(16.0))
                                            .px(px(4.0))
                                            .rounded(px(3.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(2.0))
                                            .bg(p.surface_elevated)
                                            .border_1()
                                            .border_color(p.border)
                                            .text_color(p.on_surface_muted)
                                            .cursor_pointer()
                                            .hover(|h| {
                                                h.text_color(p.primary).border_color(p.primary)
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.attach_segment_dialog(src_idx, cx);
                                            }))
                                            .child(ui_icon(UiIcon::Plus, IconTone::Muted, p.mode, 9.0))
                                            .child("拼接")
                                    })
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
                                            .child(ui_icon(
                                                UiIcon::Close,
                                                IconTone::Muted,
                                                p.mode,
                                                10.0,
                                            ))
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
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(ui_icon(UiIcon::Close, IconTone::Muted, p.mode, 10.0)),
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
            // The derived-layer block appears only when a calc/analysis run actually produced
            // layers; an empty placeholder here is pure noise.
            .when(!derived_rows.is_empty(), |el| {
                el.child(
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
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .text_color(p.on_surface_muted)
                                        .font_medium()
                                        .child(ui_icon(
                                            UiIcon::Layers,
                                            IconTone::Muted,
                                            p.mode,
                                            13.0,
                                        ))
                                        .child("分析与派生图层"),
                                )
                                .child(
                                    div()
                                        .text_color(p.on_surface_subtle)
                                        .child(format!("{derived_count}")),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .children(derived_rows),
                        ),
                )
            })
    }

    fn render_hero_plot_stage(
        &self,
        p: Palette,
        viewport: &myplot_viewport::ViewportState,
        legend: &[crate::state::SeriesMetaLite],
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

        let y1_ticks = nice_ticks(viewport.y1.min, viewport.y1.max, 6);
        let y2_ticks = nice_ticks(viewport.y2.min, viewport.y2.max, 6);

        let x_span = viewport.x_span_ms();
        let x_ticks: Vec<String> = (0..7)
            .map(|i| format_epoch_ms_hms(viewport.x_start_ms + (x_span * i) / 6))
            .collect();

        // Top-center floating legend pills
        let mut legend_items = Vec::new();
        for (idx, s) in legend.iter().enumerate() {
            let key_clone = s.key.clone();
            let y_slot = s.y_axis;
            let series_color = hex_to_hsla(&s.color_hex);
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
                    .child(div().w(px(12.0)).h(px(2.0)).rounded_full().bg(series_color))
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

        // (The crosshair + floating readout card are painted by the canvas entity itself, so
        // hovering never re-renders this workbench tree.)

        // Box-selection floating action bar (instant stats + zoom / pin / record / clear).
        let box_overlay_info = {
            let st = self.state.lock().unwrap();
            st.box_overlay.map(|ov| {
                let nx0 = st.viewport.time_to_norm_x(ov.window.t_start_ms);
                let nx1 = st.viewport.time_to_norm_x(ov.window.t_end_ms);
                (ov, nx0, nx1)
            })
        };
        let plot_w_px: f32 = self.canvas.read(cx).plot_bounds().size.width.into();
        let box_overlay_bar = box_overlay_info.map(|(ov, nx0, nx1)| {
            let bar_w = 300.0_f32;
            let max_left = (plot_w_px - bar_w - 6.0).max(4.0);
            let left_px = if plot_w_px > 1.0 {
                ((nx0 as f32) * plot_w_px).clamp(4.0, max_left)
            } else {
                4.0
            };
            let _ = nx1;
            self.render_box_selection_overlay(p, ov, left_px, bar_w, cx)
                .into_any_element()
        });

        let no_curves_checked = legend.is_empty();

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
                            // The plot itself is a separate entity: it owns panning, box
                            // selection, hit-testing, hover and the crosshair readout, and it
                            // caches its tessellated curve Paths.
                            .child(self.canvas.clone())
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
                                                .child("在左侧勾选参数以显示曲线"),
                                        ),
                                )
                            })
                            .when_some(box_overlay_bar, |el, bar| el.child(bar)),
                    )
                    // Right Y2 Axis Gutter (direct drag & wheel zoom ONLY Y2!)
                    .child(
                        div()
                            .id("y2-axis-gutter")
                            .w(px(78.0))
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
                                            .min_w(px(58.0))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .flex()
                                            .items_center()
                                            .justify_center()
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
                    .pl(px(66.0))
                    .pr(px(78.0))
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

    /// Micro floating action bar rendered just above a box-selected range:
    /// instant Δt / mean / Min / Max of the visible curves plus zoom, pin, record-segment, clear.
    fn render_box_selection_overlay(
        &self,
        p: Palette,
        ov: crate::state::BoxSelectionOverlay,
        left_px: f32,
        bar_w: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let win = ov.window;
        let stat_line = match ov.stats {
            Some(st) => format!(
                "Δt {}   ·   均值 {:.3}",
                crate::state::format_duration_ms(st.duration_ms),
                st.mean
            ),
            None => format!("Δt {}", crate::state::format_duration_ms(win.duration_ms())),
        };
        let range_line = match ov.stats {
            Some(st) => format!(
                "Min {:.3}  ·  Max {:.3}  ·  {} 条曲线 / {} 点",
                st.min, st.max, st.series_count, st.point_count
            ),
            None => "区间内暂无可统计的可见曲线".to_string(),
        };
        let span_line = format!(
            "{} — {}",
            format_epoch_ms_hms(win.t_start_ms),
            format_epoch_ms_hms(win.t_end_ms)
        );

        div()
            .id("box-select-overlay")
            .absolute()
            .top(px(52.0))
            .left(px(left_px))
            .w(px(bar_w))
            .rounded(px(6.0))
            .bg(with_alpha(p.surface, 0.96))
            .border_1()
            .border_color(if ov.pinned { p.emerald } else { p.primary })
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(5.0))
            // Stop clicks inside the bar from reaching the canvas (no accidental re-selection).
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(div().w(px(8.0)).h(px(2.0)).rounded_full().bg(p.primary))
                            .when(ov.pinned, |el| {
                                el.child(ui_icon(UiIcon::Pin, IconTone::Emerald, p.mode, 12.0))
                            })
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(p.on_surface)
                                    .child(if ov.pinned {
                                        "计算区间已锁定"
                                    } else {
                                        "框选区间"
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("box-sel-clear")
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(3.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.rose_soft))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().clear_selection();
                                cx.notify();
                            }))
                            .child(ui_icon(UiIcon::Close, IconTone::Muted, p.mode, 10.0)),
                    ),
            )
            .child(
                div()
                    .text_color(p.on_surface_muted)
                    .font_family("JetBrains Mono")
                    .child(span_line),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .text_color(p.on_surface)
                    .font_family("JetBrains Mono")
                    .child(stat_line)
                    .child(div().text_color(p.on_surface_muted).child(range_line)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.0))
                    .child(step_icon_btn(
                        "box-sel-zoom",
                        UiIcon::ZoomIn,
                        "放大至此区间",
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.state.lock().unwrap().zoom_to_window(win);
                            cx.notify();
                        }),
                    ))
                    .child(step_icon_btn(
                        "box-sel-pin",
                        UiIcon::Pin,
                        "设为计算区间",
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.state.lock().unwrap().pin_work_window(win);
                            cx.notify();
                        }),
                    ))
                    .child(step_icon_btn(
                        "box-sel-segment",
                        UiIcon::Plus,
                        "记为接料分段",
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.state.lock().unwrap().add_window_as_segment(win);
                            cx.notify();
                        }),
                    )),
            )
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
                            .w(px(18.0))
                            .h(px(18.0))
                            .rounded(px(3.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.surface_elevated))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().open_dropdown = None;
                                cx.notify();
                            }))
                            .child(ui_icon(UiIcon::Close, IconTone::Muted, p.mode, 10.0)),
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
                .child(step_icon_btn(
                    "btn-autofit-this-y",
                    UiIcon::ResetView,
                    "自动适配当前轴量程",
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

    /// Bottom dock.
    ///
    /// * `sources.len() <= 1` → ONLY the `X1 基准` ruler is rendered (no X2 row, no lock
    ///   controls) so the freed height goes back to the canvas.
    /// * `sources.len() >= 2` → `X1 基准` row + ONE active alignment track that edits the
    ///   `offset_ms` of the currently selected non-baseline source, switchable through the
    ///   source capsules (every source keeps its own independent offset). The micro-adjust
    ///   button cluster shrinks and wraps, so `-1s / -0.1s` are never clipped in a narrow window.
    fn render_dual_time_dock(
        &self,
        p: Palette,
        x2_locked: bool,
        has_stale: bool,
        open_dd: Option<OpenDropdown>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sources: Vec<(SourceId, String)> = {
            let st = self.state.lock().unwrap();
            st.session
                .sources
                .iter()
                .map(|s| (s.source_id.clone(), s.display_name.clone()))
                .collect()
        };
        let multi_source = sources.len() >= 2;

        let (x1_id, x2_id, x1_label, x2_offset_ms, x1_meta, vp_start, vp_end, vp_span) = {
            let st = self.state.lock().unwrap();
            let x1_id = st.session.x1_baseline_source.clone();
            let x2_id = st.session.x2_active_source.clone();

            let name_of = |sid: Option<&SourceId>| -> String {
                sid.and_then(|id| sources.iter().find(|(s, _)| s == id))
                    .map(|(_, n)| n.clone())
                    .unwrap_or_else(|| "无基准源".into())
            };
            let x1_label = name_of(x1_id.as_ref());
            let x2_offset_ms = x2_id
                .as_ref()
                .and_then(|id| st.session.sources.iter().find(|s| &s.source_id == id))
                .map(|s| s.offset_ms)
                .unwrap_or(0);
            // The X1 ruler spans the source's WHOLE strip (all spliced segments), not just
            // its first recording.
            let x1_meta = x1_id
                .as_ref()
                .and_then(|id| st.session.sources.iter().find(|s| &s.source_id == id))
                .and_then(|s| s.plot_span());
            (
                x1_id,
                x2_id,
                x1_label,
                x2_offset_ms,
                x1_meta,
                st.viewport.x_start_ms,
                st.viewport.x_end_ms,
                st.viewport.x_span_ms(),
            )
        };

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

        // A spliced source exposes its segments as one compact micro-adjust bar (first
        // source that actually has 2+ recordings). The sidebar's `N段` badge collapses it.
        let segment_bar: Option<(usize, String, Vec<SegmentChip>, usize, bool)> = {
            let st = self.state.lock().unwrap();
            if !st.segment_bar_expanded {
                None
            } else {
                st.session
                    .sources
                    .iter()
                    .position(|s| s.is_multi_segment())
                    .map(|idx| {
                        let chips = st.segment_chips(idx);
                        let active = st.active_segment_idx.min(chips.len().saturating_sub(1));
                        (
                            idx,
                            st.session.sources[idx].display_name.clone(),
                            chips,
                            active,
                            st.segment_locked,
                        )
                    })
            }
        };

        let x2_bounds_ref = self.last_x2_bounds.clone();

        // 「首尾拼接」 folds the X2 source into the X1 source as extra segments, so the click
        // needs both indices (resolved inside the listener, where the session is current).
        let x1_for_stitch = x1_id.clone();
        let x2_for_stitch = x2_id.clone();

        // Source capsules of every NON-baseline source (one click switches the active X2 track).
        let pills: Vec<_> = sources
            .iter()
            .filter(|(sid, _)| Some(sid) != x1_id.as_ref())
            .enumerate()
            .map(|(i, (sid, name))| {
                let sid_c = sid.clone();
                let active = x2_id.as_ref() == Some(sid);
                let offset_of_source = {
                    let st = self.state.lock().unwrap();
                    st.session
                        .sources
                        .iter()
                        .find(|s| &s.source_id == sid)
                        .map(|s| s.offset_ms)
                        .unwrap_or(0)
                };
                let off_text = format_offset_ms(offset_of_source);
                let pid = SharedString::from(format!("dock-x2-pill-{i}"));
                div()
                    .id(pid)
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded_full()
                    .bg(if active { p.amber_soft } else { p.canvas })
                    .border_1()
                    .border_color(if active { p.amber } else { p.border })
                    .text_color(if active { p.on_amber_soft } else { p.on_surface_muted })
                    .cursor_pointer()
                    .hover(|s| s.border_color(p.amber))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .lock()
                            .unwrap()
                            .set_x2_active_source(sid_c.clone());
                        cx.notify();
                    }))
                    .child(format!("{name} · {off_text}"))
            })
            .collect();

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
            .min_w_0()
            .relative()
            // Floating X1 baseline picker menu (the X2 track is switched by its capsules).
            .when(open_dd == Some(OpenDropdown::X1Source), |el| {
                el.child(
                    div()
                        .rounded(px(4.0))
                        .bg(p.canvas)
                        .border_1()
                        .border_color(p.primary)
                        .p(px(4.0))
                        .flex()
                        .flex_wrap()
                        .gap(px(4.0))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(3.0))
                                .text_color(p.on_surface_muted)
                                .child("选择 X1 基准源:"),
                        )
                        .children(sources.iter().enumerate().map(|(i, (sid, name))| {
                            let sid_c = sid.clone();
                            let sel = x1_id.as_ref() == Some(sid);
                            let oid = SharedString::from(format!("dock-src-opt-{i}"));
                            div()
                                .id(oid)
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .bg(if sel { p.primary_soft } else { p.surface_elevated })
                                .text_color(if sel { p.on_primary_soft } else { p.on_surface })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    st.set_x1_baseline_source(sid_c.clone());
                                    st.open_dropdown = None;
                                    cx.notify();
                                }))
                                .child(name.clone())
                        })),
                )
            })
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
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_color(p.on_amber_soft)
                                .child(ui_icon(UiIcon::Warning, IconTone::Amber, p.mode, 13.0))
                                .child("X2 偏移已变动，派生曲线可能已失效"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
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
            // Top Row: X1 基准 (ALWAYS rendered, definite height so `.h_full()` canvas resolves)
            .child(
                div()
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .min_w_0()
                    .child(
                        div()
                            .w(px(168.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .min_w_0()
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
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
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
                                    .child(format!("{x1_label} ▾")),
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
                            .max_w(px(196.0))
                            .flex_shrink(1.0)
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .justify_end()
                            .text_color(p.on_surface_muted)
                            .child(total_span_text),
                    ),
            )
            // Segment bar of a spliced source: switch / nudge / re-compact a recording.
            .when(segment_bar.is_some(), |el| {
                let (src_idx, src_name, chips, active, locked) = segment_bar.clone().unwrap();
                let chip_count = chips.len();
                let chip_ui: Vec<_> = chips
                    .iter()
                    .enumerate()
                    .map(|(i, chip)| {
                        let is_active = i == active;
                        let id = SharedString::from(format!("btn-seg-chip-{i}"));
                        div()
                            .id(id)
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .bg(if is_active { p.primary_soft } else { p.surface_elevated })
                            .border_1()
                            .border_color(if is_active { p.primary } else { p.border })
                            .text_color(if is_active {
                                p.on_primary_soft
                            } else {
                                p.on_surface_muted
                            })
                            .cursor_pointer()
                            .child(format!("段{} {}", i + 1, chip.date_label))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Ok(mut st) = this.state.lock() {
                                    st.active_segment_idx = i;
                                }
                                cx.notify();
                            }))
                    })
                    .collect();
                let offset_text = chips
                    .get(active)
                    .map(|c| format_offset_ms(c.offset_ms))
                    .unwrap_or_default();
                el.child(
                    div()
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .min_w_0()
                        .child(
                            div()
                                .w(px(168.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .min_w_0()
                                .overflow_hidden()
                                .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(
                                    with_alpha(p.primary, 0.55),
                                ))
                                .child(
                                    div()
                                        .text_color(p.on_primary_soft)
                                        .child(format!("{chip_count} 段 · {src_name}")),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(3.0))
                                .children(chip_ui),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .min_w(px(52.0))
                                .px(px(3.0))
                                .flex()
                                .justify_center()
                                .text_color(p.on_surface)
                                .child(offset_text),
                        )
                        .child(compact_step_btn(
                            "btn-seg-m1s",
                            "−1s",
                            p,
                            cx.listener(move |this, _, _, cx| {
                                if let Ok(mut st) = this.state.lock() {
                                    if !st.segment_locked {
                                        st.nudge_segment_offset(src_idx, active, -1000);
                                    }
                                }
                                cx.notify();
                            }),
                        ))
                        .child(compact_step_btn(
                            "btn-seg-m01s",
                            "−0.1",
                            p,
                            cx.listener(move |this, _, _, cx| {
                                if let Ok(mut st) = this.state.lock() {
                                    if !st.segment_locked {
                                        st.nudge_segment_offset(src_idx, active, -100);
                                    }
                                }
                                cx.notify();
                            }),
                        ))
                        .child(compact_step_btn(
                            "btn-seg-p01s",
                            "+0.1",
                            p,
                            cx.listener(move |this, _, _, cx| {
                                if let Ok(mut st) = this.state.lock() {
                                    if !st.segment_locked {
                                        st.nudge_segment_offset(src_idx, active, 100);
                                    }
                                }
                                cx.notify();
                            }),
                        ))
                        .child(compact_step_btn(
                            "btn-seg-p1s",
                            "+1s",
                            p,
                            cx.listener(move |this, _, _, cx| {
                                if let Ok(mut st) = this.state.lock() {
                                    if !st.segment_locked {
                                        st.nudge_segment_offset(src_idx, active, 1000);
                                    }
                                }
                                cx.notify();
                            }),
                        ))
                        .child(compact_icon_btn(
                            "btn-seg-compact",
                            UiIcon::StitchEnd,
                            p,
                            cx.listener(move |this, _, _, cx| {
                                if let Ok(mut st) = this.state.lock() {
                                    if !st.segment_locked {
                                        let gap = st.segment_gap_ms();
                                        st.recompact_source_segments(src_idx, gap);
                                        st.reset_viewport();
                                    }
                                }
                                cx.notify();
                            }),
                        ))
                        .child(
                            div()
                                .id("btn-seg-lock")
                                .flex_shrink_0()
                                .w(px(22.0))
                                .h(px(20.0))
                                .rounded(px(3.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(if locked { p.emerald_soft } else { p.surface_elevated })
                                .border_1()
                                .border_color(if locked { p.emerald } else { p.border })
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Ok(mut st) = this.state.lock() {
                                        st.segment_locked = !st.segment_locked;
                                    }
                                    cx.notify();
                                }))
                                .child(ui_icon(
                                    if locked { UiIcon::Lock } else { UiIcon::Unlock },
                                    if locked {
                                        IconTone::Emerald
                                    } else {
                                        IconTone::Muted
                                    },
                                    p.mode,
                                    12.0,
                                )),
                        ),
                )
            })
            // Bottom: the single active X2 alignment track, ONLY when 2+ sources exist.
            .when(multi_source, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .min_w_0()
                        // Row A: active alignment source capsules (one click switches X2).
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(5.0))
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(
                                            if x2_locked { p.emerald } else { p.amber },
                                        ))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(if x2_locked {
                                                    p.on_emerald_soft
                                                } else {
                                                    p.on_amber_soft
                                                })
                                                .child(if x2_locked {
                                                    "X2 对齐（已锁定）"
                                                } else {
                                                    "X2 对齐"
                                                }),
                                        ),
                                )
                                .children(pills)
                                // No second picker button here: the capsules above ARE the
                                // switcher (one click promotes a source to the X2 track).
                                .when(x2_id.is_none(), |el| {
                                    el.child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .text_color(p.on_surface_muted)
                                            .child("未选择对齐源 — 点击胶囊选择"),
                                    )
                                }),
                        )
                        // Row B: adjustable alignment track + compact micro-adjust cluster.
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .min_w_0()
                                .child(
                                    div()
                                        .id("x2-scrub-track")
                                        .flex_1()
                                        .min_w(px(72.0))
                                        .h(px(24.0))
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
                                                .pr(px(76.0))
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .text_color(if x2_locked {
                                                    p.on_emerald_soft
                                                } else {
                                                    p.on_amber_soft
                                                })
                                                .children(
                                                    x2_labels.into_iter().map(|s| div().child(s)),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .absolute()
                                                .right(px(6.0))
                                                .top(px(3.0))
                                                .w(px(20.0))
                                                .h(px(16.0))
                                                .rounded(px(3.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .bg(with_alpha(p.canvas, 0.9))
                                                .border_1()
                                                .border_color(if x2_locked {
                                                    with_alpha(p.emerald, 0.4)
                                                } else {
                                                    with_alpha(p.amber, 0.4)
                                                })
                                                .child(ui_icon(
                                                    if x2_locked {
                                                        UiIcon::Lock
                                                    } else {
                                                        UiIcon::ScrubDrag
                                                    },
                                                    if x2_locked {
                                                        IconTone::Emerald
                                                    } else {
                                                        IconTone::Amber
                                                    },
                                                    p.mode,
                                                    11.0,
                                                )),
                                        ),
                                )
                                // Adaptive micro-adjust cluster: shrinks AND wraps, so no button is clipped.
                                .child(
                                    div()
                                        .flex_shrink(1.0)
                                        .min_w_0()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_end()
                                        .gap(px(3.0))
                                        .child(compact_icon_btn(
                                            "btn-align-start",
                                            UiIcon::AlignStart,
                                            p,
                                            cx.listener(|this, _, _, cx| {
                                                this.state.lock().unwrap().align_x2_start_to_x1();
                                                cx.notify();
                                            }),
                                        ))
                                        // Named on purpose: this merges the X2 source INTO the
                                        // X1 source and removes it, so a bare ⇥ glyph is too easy
                                        // to hit by mistake while comparing two different devices.
                                        .child(step_icon_btn(
                                            "btn-stitch",
                                            UiIcon::StitchEnd,
                                            "合并为分段",
                                            p,
                                            cx.listener(move |this, _, _, cx| {
                                                let mut st = this.state.lock().unwrap();
                                                let target = x1_for_stitch.as_ref().and_then(|sid| {
                                                    st.session
                                                        .sources
                                                        .iter()
                                                        .position(|s| &s.source_id == sid)
                                                });
                                                let donor = x2_for_stitch.as_ref().and_then(|sid| {
                                                    st.session
                                                        .sources
                                                        .iter()
                                                        .position(|s| &s.source_id == sid)
                                                });
                                                // One logical source with one curve list, not two
                                                // groups on one axis: the X2 recordings become
                                                // segments of the X1 source.
                                                match (target, donor) {
                                                    (Some(t), Some(d)) => {
                                                        match st.merge_source_into_segments(t, d) {
                                                            Ok(_) => st.last_error = None,
                                                            Err(e) => {
                                                                st.last_error = Some(format!(
                                                                    "拼接到同一数据源失败: {e}"
                                                                ));
                                                                st.status_message = None;
                                                            }
                                                        }
                                                    }
                                                    _ => {
                                                        st.last_error = Some(
                                                            "首尾拼接需要 X1 与 X2 各有一个数据源"
                                                                .into(),
                                                        );
                                                    }
                                                }
                                                cx.notify();
                                            }),
                                        ))
                                        .child(compact_step_btn(
                                            "btn-off-m1s",
                                            "−1s",
                                            p,
                                            cx.listener(|this, _, _, cx| {
                                                this.state.lock().unwrap().adjust_x2_offset_ms(-1000);
                                                cx.notify();
                                            }),
                                        ))
                                        .child(compact_step_btn(
                                            "btn-off-m01s",
                                            "−0.1",
                                            p,
                                            cx.listener(|this, _, _, cx| {
                                                this.state.lock().unwrap().adjust_x2_offset_ms(-100);
                                                cx.notify();
                                            }),
                                        ))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .min_w(px(50.0))
                                                .px(px(3.0))
                                                .flex()
                                                .justify_center()
                                                .text_color(if x2_locked {
                                                    p.on_emerald_soft
                                                } else {
                                                    p.on_amber_soft
                                                })
                                                .child(format_offset_ms(x2_offset_ms)),
                                        )
                                        .child(compact_step_btn(
                                            "btn-off-p01s",
                                            "+0.1",
                                            p,
                                            cx.listener(|this, _, _, cx| {
                                                this.state.lock().unwrap().adjust_x2_offset_ms(100);
                                                cx.notify();
                                            }),
                                        ))
                                        .child(compact_step_btn(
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
                                                .flex_shrink_0()
                                                .w(px(24.0))
                                                .h(px(20.0))
                                                .rounded(px(4.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .bg(if x2_locked {
                                                    p.emerald_soft
                                                } else {
                                                    p.amber_soft
                                                })
                                                .border_1()
                                                .border_color(if x2_locked {
                                                    p.emerald
                                                } else {
                                                    p.amber
                                                })
                                                .cursor_pointer()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let mut st = this.state.lock().unwrap();
                                                    st.session.x2_locked = !st.session.x2_locked;
                                                    cx.notify();
                                                }))
                                                .child(ui_icon(
                                                    if x2_locked {
                                                        UiIcon::Lock
                                                    } else {
                                                        UiIcon::Unlock
                                                    },
                                                    if x2_locked {
                                                        IconTone::Emerald
                                                    } else {
                                                        IconTone::Amber
                                                    },
                                                    p.mode,
                                                    13.0,
                                                )),
                                        ),
                                ),
                        ),
                )
            })
    }

    /// Bottom status bar: only concrete state, no permanent hints or dev-only metrics.
    fn render_status_bar(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
        viewport: &myplot_viewport::ViewportState,
        selected_label: Option<&str>,
        resident_mb: f64,
        timings: &PlotTimings,
        ipc_connected: bool,
        status_toast: Option<&str>,
        last_error: Option<&str>,
    ) -> impl IntoElement {
        let right: Option<(String, bool)> = if let Some(err) = last_error {
            Some((format!("错误: {err}"), true))
        } else {
            status_toast.map(|m| (m.to_string(), false))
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
            .gap(px(12.0))
            .text_color(p.on_surface_muted)
            .flex_shrink_0()
            .overflow_hidden()
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .whitespace_nowrap()
                    // Theme toggle lives at the bottom-left corner (the collapsed sidebar's
                    // edge), out of the toolbar's way.
                    .child(
                        div()
                            .id("btn-theme")
                            .w(px(20.0))
                            .h(px(18.0))
                            .rounded(px(4.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(p.surface_elevated)
                            .border_1()
                            .border_color(p.border)
                            .cursor_pointer()
                            .text_color(p.on_surface_muted)
                            .hover(|s| s.text_color(p.on_surface).border_color(p.border_strong))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.session.theme = match st.session.theme {
                                    ThemeMode::Dark => ThemeMode::Light,
                                    ThemeMode::Light => ThemeMode::Dark,
                                };
                                cx.notify();
                            }))
                            .child(ui_icon(
                                if p.mode == ThemeMode::Dark {
                                    UiIcon::ThemeMoon
                                } else {
                                    UiIcon::ThemeSun
                                },
                                IconTone::Muted,
                                p.mode,
                                12.0,
                            )),
                    )
                    .child(format!(
                        "X1: {} — {}",
                        format_epoch_ms_hms(viewport.x_start_ms),
                        format_epoch_ms_hms(viewport.x_end_ms)
                    ))
                    .when_some(selected_label, |el, lbl| {
                        el.child(div().text_color(p.on_surface_subtle).child("|"))
                            .child(
                                div()
                                    .max_w(px(320.0))
                                    .min_w_0()
                                    .truncate()
                                    .text_color(p.on_surface)
                                    .child(format!("已选: {lbl}")),
                            )
                    })
                    .child(div().text_color(p.on_surface_subtle).child("|"))
                    .child(
                        div()
                            .text_color(p.on_surface_subtle)
                            .child(format!("{resident_mb:.0} MB")),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(10.0))
                    // Per-stage timings stay available, but only in debug builds.
                    .when(cfg!(debug_assertions), |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_color(p.on_surface_subtle)
                                .child(format!(
                                    "M4 {:.2} · Path {:.2} · Paint {:.2} ms",
                                    timings.m4(),
                                    timings.path(),
                                    timings.paint()
                                )),
                        )
                    })
                    .when(!ipc_connected, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .text_color(p.on_surface_subtle)
                                .child("IPC 未连接"),
                        )
                    })
                    .when_some(right, |el, (msg, is_err)| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(if is_err {
                                    p.on_rose_soft
                                } else {
                                    p.on_surface_muted
                                })
                                .child(msg),
                        )
                    }),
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
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(3.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.rose_soft))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.lock().unwrap().pending_close_source =
                                    Some(sid_c.clone());
                                cx.notify();
                            }))
                            .child(ui_icon(UiIcon::Close, IconTone::Muted, p.mode, 10.0))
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
                                .child(format!("第 {start}–{end} 行 / 共 {total} 行")),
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
        let (modal, sources) = {
            let st = self.state.lock().unwrap();
            let Some(modal) = st.import_modal.clone() else {
                return div().into_any_element();
            };
            let sources: Vec<(usize, String)> = st
                .session
                .sources
                .iter()
                .enumerate()
                .map(|(i, s)| (i, s.display_name.clone()))
                .collect();
            (modal, sources)
        };

        // Where a "拼接为分段" import would land by default: the source the user was last
        // working on, so the common two-file case is one click, not a hunt.
        let default_target = {
            let st = self.state.lock().unwrap();
            (!sources.is_empty())
                .then(|| st.clean_target_source_idx.min(sources.len().saturating_sub(1)))
        };
        let active_splice_target = match modal.intent {
            ImportIntent::SpliceTo(idx) => Some(idx),
            ImportIntent::Standalone => None,
        };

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
            .take(10)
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

        // Import mode: an independent source (different device) or the next segment of an
        // existing one (same device across days). Only offered once a source exists.
        let source_pills: Vec<_> = if active_splice_target.is_some() {
            sources
                .iter()
                .take(8)
                .map(|(idx, name)| {
                    let idx = *idx;
                    let active = active_splice_target == Some(idx);
                    let prefix = (b'A' + (idx as u8 % 26)) as char;
                    let short: String = name.chars().take(12).collect();
                    let id = SharedString::from(format!("imp-splice-target-{idx}"));
                    div()
                        .id(id)
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(if active { p.primary_soft } else { p.surface_elevated })
                        .border_1()
                        .border_color(if active { p.primary } else { p.border })
                        .text_color(if active {
                            p.on_primary_soft
                        } else {
                            p.on_surface_muted
                        })
                        .cursor_pointer()
                        .hover(|h| h.border_color(p.primary))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(m) = this.state.lock().unwrap().import_modal.as_mut() {
                                m.intent = ImportIntent::SpliceTo(idx);
                            }
                            cx.notify();
                        }))
                        .child(format!("{prefix} · {short}"))
                })
                .collect()
        } else {
            Vec::new()
        };

        div()
            .absolute()
            .inset_0()
            .bg(with_alpha(p.canvas, 0.78))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(760.0))
                    .max_h(px(700.0))
                    .rounded(px(8.0))
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border_strong)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(9.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(p.on_surface)
                                    .child(format!("导入预览 · {fname}")),
                            )
                            .child(
                                div()
                                    .id("imp-close")
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(4.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.surface_elevated))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.state.lock().unwrap().import_modal = None;
                                        cx.notify();
                                    }))
                                    .child(ui_icon(UiIcon::Close, IconTone::Muted, p.mode, 12.0)),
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
                            .flex_wrap()
                            .items_center()
                            .gap(px(14.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(format!("表头行: R{}", modal.header_row + 1))
                                    .child(compact_step_btn(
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
                                    .child(compact_step_btn(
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
                                    .child(compact_step_btn(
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
                                    .child(compact_step_btn(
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
                            .min_h(px(120.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(p.border)
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .children(preview_rows),
                    )
                    // Import mode switch. `作为独立数据源` = other device; `拼接为分段` =
                    // another recording of an EXISTING source (same device, next day).
                    .when(!sources.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(div().text_color(p.on_surface_muted).child("导入方式:"))
                                .child(
                                    div()
                                        .id("imp-mode-standalone")
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(4.0))
                                        .bg(if active_splice_target.is_none() {
                                            p.primary_soft
                                        } else {
                                            p.surface_elevated
                                        })
                                        .border_1()
                                        .border_color(if active_splice_target.is_none() {
                                            p.primary
                                        } else {
                                            p.border
                                        })
                                        .text_color(if active_splice_target.is_none() {
                                            p.on_primary_soft
                                        } else {
                                            p.on_surface_muted
                                        })
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(m) =
                                                this.state.lock().unwrap().import_modal.as_mut()
                                            {
                                                m.intent = ImportIntent::Standalone;
                                            }
                                            cx.notify();
                                        }))
                                        .child("作为独立数据源"),
                                )
                                .when(default_target.is_some(), |el| {
                                    let fallback = default_target.unwrap_or(0);
                                    el.child(
                                        div()
                                            .id("imp-mode-splice")
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(if active_splice_target.is_some() {
                                                p.primary_soft
                                            } else {
                                                p.surface_elevated
                                            })
                                            .border_1()
                                            .border_color(if active_splice_target.is_some() {
                                                p.primary
                                            } else {
                                                p.border
                                            })
                                            .text_color(if active_splice_target.is_some() {
                                                p.on_primary_soft
                                            } else {
                                                p.on_surface_muted
                                            })
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(m) =
                                                    this.state.lock().unwrap().import_modal.as_mut()
                                                {
                                                    m.intent =
                                                        ImportIntent::SpliceTo(fallback);
                                                }
                                                cx.notify();
                                            }))
                                            .child("拼接为分段 →"),
                                    )
                                })
                                .children(source_pills),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(p.on_surface_subtle)
                                    .child(match active_splice_target {
                                        Some(idx) => format!(
                                            "拼接为分段 → {} · 同名参数自动对齐，各自保留原始数据",
                                            sources
                                                .iter()
                                                .find(|(i, _)| *i == idx)
                                                .map(|(_, n)| n.as_str())
                                                .unwrap_or("已选数据源")
                                        ),
                                        None => "作为独立数据源导入（异设备，各自独立曲线列表）"
                                            .to_string(),
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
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
                                                    st.last_error =
                                                        Some(format!("导入失败: {e}"));
                                                }
                                                cx.notify();
                                            }))
                                            .child("导入"),
                                    ),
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

pub fn seg_icon_tab(
    id: &'static str,
    icon: UiIcon,
    active: bool,
    p: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(26.0))
        .h(px(22.0))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .justify_center()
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
        .hover(|s| s.bg(p.surface_elevated))
        .on_click(on_click)
        .child(ui_icon(
            icon,
            if active {
                IconTone::Default
            } else {
                IconTone::Muted
            },
            p.mode,
            14.0,
        ))
}

pub fn seg_icon_tab_primary(
    id: &'static str,
    icon: UiIcon,
    active: bool,
    p: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(26.0))
        .h(px(22.0))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .justify_center()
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
        .hover(|s| s.bg(if active { p.primary_soft } else { p.surface_elevated }))
        .on_click(on_click)
        .child(ui_icon(
            icon,
            if active {
                IconTone::Primary
            } else {
                IconTone::Muted
            },
            p.mode,
            14.0,
        ))
}

pub fn seg_icon_label_tab_primary(
    id: &'static str,
    icon: UiIcon,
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
        .gap(px(5.0))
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
        .child(ui_icon(
            icon,
            if active {
                IconTone::Primary
            } else {
                IconTone::Muted
            },
            p.mode,
            13.0,
        ))
        .child(label)
}

#[allow(dead_code)]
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

/// Extra-compact button used by the bottom dock, so `-1s / -0.1` stay reachable
/// even when the window is narrow (the cluster wraps instead of clipping).
pub fn compact_step_btn(
    id: &'static str,
    label: &'static str,
    p: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_shrink_0()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .bg(p.surface_elevated)
        .border_1()
        .border_color(p.border)
        .text_color(p.on_surface_muted)
        .cursor_pointer()
        .hover(|s| s.text_color(p.on_surface).border_color(p.border_strong))
        .on_click(on_click)
        .child(label)
}

pub fn step_icon_btn(
    id: &'static str,
    icon: UiIcon,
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
        .flex()
        .items_center()
        .gap(px(4.0))
        .cursor_pointer()
        .hover(|s| s.text_color(p.on_surface).border_color(p.border_strong))
        .on_click(on_click)
        .child(ui_icon(icon, IconTone::Muted, p.mode, 12.0))
        .child(label)
}

pub fn compact_icon_btn(
    id: &'static str,
    icon: UiIcon,
    p: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_shrink_0()
        .w(px(22.0))
        .h(px(20.0))
        .rounded(px(3.0))
        .bg(p.surface_elevated)
        .border_1()
        .border_color(p.border)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.border_color(p.border_strong))
        .on_click(on_click)
        .child(ui_icon(icon, IconTone::Muted, p.mode, 12.0))
}

pub fn exec_primary_icon_button(
    id: &'static str,
    icon: UiIcon,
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
        .gap(px(6.0))
        .cursor_pointer()
        .hover(|s| s.opacity(0.9))
        .on_click(on_click)
        .child(ui_icon(icon, IconTone::OnPrimary, p.mode, 12.0))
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
