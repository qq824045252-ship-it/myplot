use crate::icons::{IconTone, UiIcon, ui_icon};
use crate::state::{
    CalcStepRecord, CleanOpKind, CumUnitChoice, DerivedBuilderKind, DrawerMode, OpenDropdown,
    WorkbenchState,
};
use crate::tokens::{Palette, with_alpha};
use crate::workbench::{
    MyPlotWorkbench, exec_primary_button, exec_primary_icon_button, seg_icon_label_tab_primary,
    seg_tab_primary, step_btn,
};
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use myplot_contract::*;
use myplot_viewport::{format_epoch_ms_hms, format_offset_ms};

/// Reusable single-select dropdown selector rendered cleanly in vertical flow (zero layout collision).
pub fn render_dropdown_field(
    trigger_id: &'static str,
    current_label: String,
    is_open: bool,
    dropdown_kind: OpenDropdown,
    p: Palette,
    options: Vec<(
        String,
        bool,
        Box<dyn Fn(&mut MyPlotWorkbench, &mut Window, &mut Context<MyPlotWorkbench>)>,
    )>,
    cx: &mut Context<MyPlotWorkbench>,
) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .id(trigger_id)
                .w_full()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(4.0))
                .bg(p.canvas)
                .border_1()
                .border_color(if is_open { p.primary } else { p.border })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .cursor_pointer()
                .hover(|s| s.border_color(p.border_strong))
                // Keep the dropdown open when its own trigger is pressed (the root handler
                // otherwise collapses every open dropdown on any left press).
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut st = this.state.lock().unwrap();
                    // Single slot => opening any dropdown automatically closes the previous one.
                    st.open_dropdown = if st.open_dropdown == Some(dropdown_kind) {
                        None
                    } else {
                        Some(dropdown_kind)
                    };
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_color(p.on_surface)
                        .child(current_label),
                )
                .child(
                    div()
                        .text_color(p.on_surface_muted)
                        .child(if is_open { "▴" } else { "▾" }),
                ),
        )
        .when(is_open, |el| {
            let list_id = SharedString::from(format!("{trigger_id}-menu"));
            el.child(
                div()
                    .id(list_id)
                    .w_full()
                    .max_h(px(180.0))
                    .overflow_y_scroll()
                    .rounded(px(4.0))
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.primary)
                    .p(px(3.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    // The list scrolls itself ONLY: the wheel event never reaches the outer
                    // `drawer-clean-scroll` / `drawer-calc-scroll` container.
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(options.into_iter().enumerate().map(|(i, (lbl, selected, cb))| {
                        let oid = SharedString::from(format!("{trigger_id}-opt-{i}"));
                        div()
                            .id(oid)
                            .px(px(7.0))
                            .py(px(4.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .bg(if selected {
                                p.primary_soft
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .text_color(if selected {
                                p.on_primary_soft
                            } else {
                                p.on_surface
                            })
                            .hover(|s| s.bg(p.surface_elevated))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cb(this, window, cx);
                                this.state.lock().unwrap().open_dropdown = None;
                                cx.notify();
                            }))
                            .child(div().flex_1().min_w_0().overflow_hidden().child(lbl))
                            .when(selected, |s| s.child("✓"))
                    })),
            )
        })
}

fn calc_algorithm_label(tab: CalcTab) -> &'static str {
    match tab {
        CalcTab::TempComp => "温度补偿",
        CalcTab::CumCompare => "累计比对",
        CalcTab::Correlation => "相关系数",
        CalcTab::Deviation => "偏差分析",
        CalcTab::Stability => "稳态与零漂",
        CalcTab::Plugin => "外部插件",
    }
}

impl MyPlotWorkbench {
    pub fn render_right_drawer(
        &self,
        p: Palette,
        mode: DrawerMode,
        calc_tab: CalcTab,
        total_pts: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .w(px(400.0))
            .flex_shrink_0()
            .bg(p.surface)
            .border_l_1()
            .border_color(p.border_strong)
            .flex()
            .flex_col()
            .min_h_0()
            // Top segmented switch: 数据清洗 FIRST (LEFT), 分析计算 SECOND (RIGHT)!
            .child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(p.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .p(px(2.0))
                            .rounded(px(6.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(seg_icon_label_tab_primary(
                                "drawer-mode-clean",
                                UiIcon::CleanSparkle,
                                "数据清洗",
                                mode == DrawerMode::Clean,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    st.drawer_mode = Some(DrawerMode::Clean);
                                    st.open_dropdown = None;
                                    cx.notify();
                                }),
                            ))
                            .child(seg_icon_label_tab_primary(
                                "drawer-mode-calc",
                                UiIcon::CalcFx,
                                "分析计算",
                                mode == DrawerMode::Calc,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    st.drawer_mode = Some(DrawerMode::Calc);
                                    st.open_dropdown = None;
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .id("btn-close-drawer")
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded(px(4.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.surface_elevated))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.drawer_mode = None;
                                st.open_dropdown = None;
                                cx.notify();
                            }))
                            .child(ui_icon(UiIcon::Close, IconTone::Muted, p.mode, 12.0)),
                    ),
            )
            .child(match mode {
                DrawerMode::Clean => self.render_clean_drawer_body(p, cx).into_any_element(),
                DrawerMode::Calc => self
                    .render_calc_drawer_body(p, calc_tab, total_pts, cx)
                    .into_any_element(),
            })
    }

    // =========================================================================
    // 1. DATA CLEANING DRAWER (with multi-select target parameters!)
    // =========================================================================
    fn render_clean_drawer_body(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let st = self.state.lock().unwrap();
        let open_dd = st.open_dropdown;
        let src_count = st.session.sources.len();
        let src_idx = st.clean_target_source_idx.min(src_count.saturating_sub(1));
        let src_names: Vec<String> = st
            .session
            .sources
            .iter()
            .map(|s| s.display_name.clone())
            .collect();
        let cur_src_name = src_names
            .get(src_idx)
            .cloned()
            .unwrap_or_else(|| "请先导入数据源".into());

        let cols: Vec<(String, String, bool)> = st
            .loaded
            .get(src_idx)
            .map(|l| {
                let vis_map = st
                    .session
                    .sources
                    .get(src_idx)
                    .map(|s| &s.visible_columns);
                l.meta
                    .columns
                    .iter()
                    .map(|c| {
                        let lbl = match &c.unit {
                            Some(u) => format!("{} ({u})", c.display_name),
                            None => c.display_name.clone(),
                        };
                        let is_checked_on_plot = vis_map
                            .and_then(|m| m.get(&c.col_id))
                            .is_some_and(|cfg| cfg.visible);
                        (c.col_id.clone(), lbl, is_checked_on_plot)
                    })
                    .collect()
            })
            .unwrap_or_default();

        let selected_cols = st.clean_target_cols.clone();
        let target_cols_summary = if selected_cols.is_empty() {
            format!("全部数值列 ({} 列)", cols.len())
        } else if selected_cols.len() == 1 {
            cols.iter()
                .find(|(id, _, _)| id == &selected_cols[0])
                .map(|(_, l, _)| format!("已选 1 列: {l}"))
                .unwrap_or_else(|| selected_cols[0].clone())
        } else {
            let names: Vec<String> = selected_cols
                .iter()
                .take(2)
                .map(|cid| {
                    cols.iter()
                        .find(|(id, _, _)| id == cid)
                        .map(|(_, l, _)| l.clone())
                        .unwrap_or_else(|| cid.clone())
                })
                .collect();
            let suffix = if selected_cols.len() > 2 { " ..." } else { "" };
            format!("已选 {} 列: {}{suffix}", selected_cols.len(), names.join("、"))
        };

        let op_kind = st.clean_op_kind;
        let bounds_action = st.clean_bounds_action;
        let rolling_kind = st.clean_rolling_kind;
        let win_unit = st.clean_window_unit;
        let rolling_new_col = st.clean_rolling_new_col;
        let outlier_method = st.clean_outlier_method;
        let derived_kind = st.clean_derived_kind;

        let steps: Vec<CleaningStep> = st
            .session
            .sources
            .get(src_idx)
            .map(|s| s.cleaning.steps.clone())
            .unwrap_or_default();
        let last_err = st.last_error.clone();
        drop(st);

        let src_opts: Vec<_> = src_names
            .into_iter()
            .enumerate()
            .map(|(i, name)| {
                let sel = i == src_idx;
                let cb: Box<
                    dyn Fn(&mut MyPlotWorkbench, &mut Window, &mut Context<MyPlotWorkbench>),
                > = Box::new(move |this, _, _| {
                    let mut st = this.state.lock().unwrap();
                    st.clean_target_source_idx = i;
                    st.clean_target_cols.clear();
                });
                (name, sel, cb)
            })
            .collect();

        let op_opts: Vec<_> = CleanOpKind::ALL
            .iter()
            .map(|&kind| {
                let sel = kind == op_kind;
                let cb: Box<
                    dyn Fn(&mut MyPlotWorkbench, &mut Window, &mut Context<MyPlotWorkbench>),
                > = Box::new(move |this, _, _| {
                    this.state.lock().unwrap().clean_op_kind = kind;
                });
                (kind.label().to_string(), sel, cb)
            })
            .collect();

        let is_cols_open = open_dd == Some(OpenDropdown::CleanColumns);
        let all_col_ids: Vec<String> = cols.iter().map(|(id, _, _)| id.clone()).collect();
        let checked_col_ids: Vec<String> = cols
            .iter()
            .filter(|(_, _, vis)| *vis)
            .map(|(id, _, _)| id.clone())
            .collect();

        // Multi-select Target Parameters Dropdown
        let multi_col_picker = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .id("dd-clean-cols-multi")
                    .w_full()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(4.0))
                    .bg(p.canvas)
                    .border_1()
                    .border_color(if is_cols_open { p.primary } else { p.border })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .hover(|s| s.border_color(p.border_strong))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let mut st = this.state.lock().unwrap();
                        st.open_dropdown = if st.open_dropdown == Some(OpenDropdown::CleanColumns) {
                            None
                        } else {
                            Some(OpenDropdown::CleanColumns)
                        };
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_color(p.on_surface)
                            .child(target_cols_summary),
                    )
                    .child(
                        div()
                            .text_color(p.on_surface_muted)
                            .child(if is_cols_open { "▴" } else { "▾" }),
                    ),
            )
            .when(is_cols_open, |el| {
                el.child(
                    div()
                        .rounded(px(4.0))
                        .bg(p.surface)
                        .border_1()
                        .border_color(p.primary)
                        .p(px(5.0))
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // Quick multi-select bar
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(4.0))
                                        .child(step_btn(
                                            "clean-cols-all",
                                            "全选",
                                            p,
                                            cx.listener(move |this, _, _, cx| {
                                                this.state.lock().unwrap().clean_target_cols =
                                                    all_col_ids.clone();
                                                cx.notify();
                                            }),
                                        ))
                                        .child(step_btn(
                                            "clean-cols-vis",
                                            "同步左侧已选",
                                            p,
                                            cx.listener(move |this, _, _, cx| {
                                                this.state.lock().unwrap().clean_target_cols =
                                                    checked_col_ids.clone();
                                                cx.notify();
                                            }),
                                        ))
                                        .child(step_btn(
                                            "clean-cols-clear",
                                            "清空(全部)",
                                            p,
                                            cx.listener(|this, _, _, cx| {
                                                this.state.lock().unwrap().clean_target_cols.clear();
                                                cx.notify();
                                            }),
                                        )),
                                )
                                .child(step_btn(
                                    "clean-cols-done",
                                    "收起",
                                    p,
                                    cx.listener(|this, _, _, cx| {
                                        this.state.lock().unwrap().open_dropdown = None;
                                        cx.notify();
                                    }),
                                )),
                        )
                        // Scrollable multi-select checkbox list
                        .child(
                            div()
                                .id("clean-cols-multi-scroll")
                                .max_h(px(160.0))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                // Scroll isolation: wheel inside the list must not scroll the drawer.
                                .on_scroll(|_, _, cx| cx.stop_propagation())
                                .children(cols.iter().enumerate().map(|(i, (cid, lbl, _))| {
                                    let is_checked = selected_cols.contains(cid);
                                    let cid_c = cid.clone();
                                    let oid = SharedString::from(format!("clean-mcol-{i}"));
                                    div()
                                        .id(oid)
                                        .px(px(6.0))
                                        .py(px(4.0))
                                        .rounded(px(3.0))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .bg(if is_checked {
                                            p.primary_soft
                                        } else {
                                            gpui_kit::transparent_black()
                                        })
                                        .text_color(if is_checked {
                                            p.on_primary_soft
                                        } else {
                                            p.on_surface
                                        })
                                        .hover(|s| s.bg(p.surface_elevated))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let mut st = this.state.lock().unwrap();
                                            if let Some(pos) = st
                                                .clean_target_cols
                                                .iter()
                                                .position(|x| x == &cid_c)
                                            {
                                                st.clean_target_cols.remove(pos);
                                            } else {
                                                st.clean_target_cols.push(cid_c.clone());
                                            }
                                            cx.notify();
                                        }))
                                        .child(if is_checked { "☑" } else { "☐" })
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .child(lbl.clone()),
                                        )
                                })),
                        ),
                )
            });

        // Operator-specific configurable parameters
        let op_params_ui = match op_kind {
            CleanOpKind::SubnormalToZero => div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_color(p.on_surface_muted)
                        .child("绝对值归零阈值 ε（小于该值置 0.0）"),
                )
                .child(Input::new(&self.clean_subnormal_eps_input).xsmall())
                .into_any_element(),

            CleanOpKind::TrimEdges => div()
                .flex()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(div().text_color(p.on_surface_muted).child("去头行数"))
                        .child(Input::new(&self.clean_trim_head_input).xsmall()),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(div().text_color(p.on_surface_muted).child("去尾行数"))
                        .child(Input::new(&self.clean_trim_tail_input).xsmall()),
                )
                .into_any_element(),

            CleanOpKind::BoundsFilter => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(div().text_color(p.on_surface_muted).child("下界 Min（可留空）"))
                                .child(Input::new(&self.clean_bound_min_input).xsmall()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(div().text_color(p.on_surface_muted).child("上界 Max（可留空）"))
                                .child(Input::new(&self.clean_bound_max_input).xsmall()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().text_color(p.on_surface_muted).child("越界处理:"))
                        .child(seg_tab_primary(
                            "clean-bound-null",
                            "置空 (NaN)",
                            bounds_action == BoundsAction::SetNull,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().clean_bounds_action =
                                    BoundsAction::SetNull;
                                cx.notify();
                            }),
                        ))
                        .child(seg_tab_primary(
                            "clean-bound-clamp",
                            "截断 (Clamp)",
                            bounds_action == BoundsAction::Clamp,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().clean_bounds_action =
                                    BoundsAction::Clamp;
                                cx.notify();
                            }),
                        )),
                )
                .into_any_element(),

            CleanOpKind::ClampNegativeZero => div()
                .text_color(p.on_surface_muted)
                .child("将小于 0 的数值置为 0")
                .into_any_element(),

            CleanOpKind::RollingFilter => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(seg_tab_primary(
                            "clean-roll-mean",
                            "滑动平均",
                            rolling_kind == RollingKind::Mean,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().clean_rolling_kind = RollingKind::Mean;
                                cx.notify();
                            }),
                        ))
                        .child(seg_tab_primary(
                            "clean-roll-median",
                            "滑动中值",
                            rolling_kind == RollingKind::Median,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().clean_rolling_kind = RollingKind::Median;
                                cx.notify();
                            }),
                        ))
                        .child(seg_tab_primary(
                            "clean-roll-ema",
                            "指数 EMA",
                            rolling_kind == RollingKind::Ema,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().clean_rolling_kind = RollingKind::Ema;
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(div().text_color(p.on_surface_muted).child("平滑窗口大小"))
                                .child(Input::new(&self.clean_rolling_win_input).xsmall()),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(2.0))
                                .p(px(2.0))
                                .rounded(px(4.0))
                                .bg(p.canvas)
                                .border_1()
                                .border_color(p.border)
                                .child(seg_tab_primary(
                                    "clean-win-pts",
                                    "点数",
                                    win_unit == WindowUnit::Points,
                                    p,
                                    cx.listener(|this, _, _, cx| {
                                        this.state.lock().unwrap().clean_window_unit =
                                            WindowUnit::Points;
                                        cx.notify();
                                    }),
                                ))
                                .child(seg_tab_primary(
                                    "clean-win-sec",
                                    "秒数",
                                    win_unit == WindowUnit::Seconds,
                                    p,
                                    cx.listener(|this, _, _, cx| {
                                        this.state.lock().unwrap().clean_window_unit =
                                            WindowUnit::Seconds;
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .id("clean-roll-newcol-toggle")
                        .cursor_pointer()
                        .text_color(p.on_surface_muted)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let mut st = this.state.lock().unwrap();
                            st.clean_rolling_new_col = !st.clean_rolling_new_col;
                            cx.notify();
                        }))
                        .child(if rolling_new_col {
                            "☑ 输出为新列（保留原列对比）"
                        } else {
                            "☐ 原地平滑（直接更新清洗层所选列）"
                        }),
                )
                .into_any_element(),

            CleanOpKind::SpikeRemoval => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(seg_tab_primary(
                            "clean-spike-sigma",
                            "N·σ 标准差",
                            outlier_method == OutlierMethod::Sigma3,
                            p,
                            cx.listener(|this, _, window, cx| {
                                this.state.lock().unwrap().clean_outlier_method =
                                    OutlierMethod::Sigma3;
                                this.clean_spike_factor_input
                                    .update(cx, |s, cx| s.set_value("3.0", window, cx));
                                cx.notify();
                            }),
                        ))
                        .child(seg_tab_primary(
                            "clean-spike-iqr",
                            "k·IQR 四分位距",
                            outlier_method == OutlierMethod::Iqr15,
                            p,
                            cx.listener(|this, _, window, cx| {
                                this.state.lock().unwrap().clean_outlier_method =
                                    OutlierMethod::Iqr15;
                                this.clean_spike_factor_input
                                    .update(cx, |s, cx| s.set_value("1.5", window, cx));
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_color(p.on_surface_muted)
                                .child("倍率系数（如 3.0 表示 3σ，1.5 表示 1.5·IQR）"),
                        )
                        .child(Input::new(&self.clean_spike_factor_input).xsmall()),
                )
                .into_any_element(),

            CleanOpKind::DerivedColumn => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .gap(px(4.0))
                        .child(seg_tab_primary(
                            "clean-der-diff",
                            "一阶差分",
                            derived_kind == DerivedBuilderKind::Diff,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().clean_derived_kind =
                                    DerivedBuilderKind::Diff;
                                cx.notify();
                            }),
                        ))
                        .child(seg_tab_primary(
                            "clean-der-rate",
                            "变化率 dv/dt",
                            derived_kind == DerivedBuilderKind::DiffPerSec,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().clean_derived_kind =
                                    DerivedBuilderKind::DiffPerSec;
                                cx.notify();
                            }),
                        ))
                        .child(seg_tab_primary(
                            "clean-der-int",
                            "梯形积分",
                            derived_kind == DerivedBuilderKind::Integral,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().clean_derived_kind =
                                    DerivedBuilderKind::Integral;
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(div().text_color(p.on_surface_muted).child("新列名（可留空自动）"))
                                .child(Input::new(&self.clean_derived_name_input).xsmall()),
                        )
                        .when(derived_kind == DerivedBuilderKind::Integral, |el| {
                            el.child(
                                div()
                                    .w(px(110.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(div().text_color(p.on_surface_muted).child("时间除数 (s)"))
                                    .child(Input::new(&self.clean_derived_div_input).xsmall()),
                            )
                        }),
                )
                .into_any_element(),
        };

        let step_cards: Vec<_> = steps
            .into_iter()
            .enumerate()
            .map(|(i, step)| {
                let tog_id = SharedString::from(format!("clean-tog-{i}"));
                let del_id = SharedString::from(format!("clean-del-{i}"));
                div()
                    .rounded(px(4.0))
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(if step.enabled {
                        with_alpha(p.emerald, 0.45)
                    } else {
                        p.border
                    })
                    .px(px(8.0))
                    .py(px(6.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id(tog_id)
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                if let Some(ent) = st.session.sources.get_mut(src_idx) {
                                    if let Some(s) = ent.cleaning.steps.get_mut(i) {
                                        s.enabled = !s.enabled;
                                    }
                                }
                                let _ = st.reapply_cleaning(src_idx);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_color(if step.enabled {
                                        p.on_emerald_soft
                                    } else {
                                        p.on_surface_subtle
                                    })
                                    .child(if step.enabled { "☑" } else { "☐" }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_color(if step.enabled {
                                        p.on_surface
                                    } else {
                                        p.on_surface_muted
                                    })
                                    .child(step.label),
                            ),
                    )
                    .child(
                        div()
                            .id(del_id)
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(3.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.rose_soft))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                if let Some(ent) = st.session.sources.get_mut(src_idx) {
                                    if i < ent.cleaning.steps.len() {
                                        ent.cleaning.steps.remove(i);
                                    }
                                }
                                let _ = st.reapply_cleaning(src_idx);
                                cx.notify();
                            }))
                            .child(ui_icon(UiIcon::Close, IconTone::Muted, p.mode, 10.0)),
                    )
            })
            .collect();

        div()
            .id("clean-drawer-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .rounded(px(6.0))
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(p.border)
                    .p(px(10.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .font_semibold()
                            .text_color(p.on_surface)
                            .child("新增清洗规则"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(div().text_color(p.on_surface_muted).child("1. 目标数据源"))
                            .child(render_dropdown_field(
                                "dd-clean-src",
                                cur_src_name,
                                open_dd == Some(OpenDropdown::CleanSource),
                                OpenDropdown::CleanSource,
                                p,
                                src_opts,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(div().text_color(p.on_surface_muted).child("2. 目标参数（留空=全部列）"))
                            .child(multi_col_picker),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(div().text_color(p.on_surface_muted).child("3. 清洗算子"))
                            .child(render_dropdown_field(
                                "dd-clean-op",
                                op_kind.label().into(),
                                open_dd == Some(OpenDropdown::CleanOperator),
                                OpenDropdown::CleanOperator,
                                p,
                                op_opts,
                                cx,
                            )),
                    )
                    .child(op_params_ui)
                    .child(exec_primary_button(
                        "btn-add-clean-step",
                        "+ 添加并应用",
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.add_configured_cleaning_step(cx);
                            cx.notify();
                        }),
                    )),
            )
            .when_some(last_err, |el, err| {
                el.child(
                    div()
                        .rounded(px(4.0))
                        .bg(p.rose_soft)
                        .border_1()
                        .border_color(p.rose)
                        .p(px(8.0))
                        .text_color(p.on_rose_soft)
                        .child(err),
                )
            })
            .child(
                div()
                    .font_semibold()
                    .text_color(p.on_surface_muted)
                    .child(format!("当前数据源清洗链 ({} 步)", step_cards.len())),
            )
            .child(if step_cards.is_empty() {
                // An empty chain is ambiguous on its own: another source may well be carrying
                // enabled rules (that is exactly why its columns show "已洗"). Say so, and offer
                // a one-click switch instead of leaving the two panels contradicting each other.
                let other_cleaned = self.state.lock().unwrap().sources_with_enabled_cleaning();
                let switch_rows: Vec<_> = other_cleaned
                    .into_iter()
                    .filter(|(i, _, _)| *i != src_idx)
                    .map(|(i, name, n)| {
                        let btn_id = SharedString::from(format!("clean-switch-src-{i}"));
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .py(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_color(p.on_surface)
                                    .child(div().w(px(5.0)).h(px(5.0)).rounded_full().bg(p.emerald))
                                    .child(name)
                                    .child(
                                        div()
                                            .text_color(p.on_emerald_soft)
                                            .child(format!("({n} 步生效)")),
                                    ),
                            )
                            .child(
                                div()
                                    .id(btn_id)
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(3.0))
                                    .bg(p.emerald_soft)
                                    .border_1()
                                    .border_color(p.emerald)
                                    .text_color(p.on_emerald_soft)
                                    .cursor_pointer()
                                    .hover(|h| h.bg(p.emerald))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.state.lock().unwrap().set_clean_target_source(i);
                                        cx.notify();
                                    }))
                                    .child("切换到此源"),
                            )
                    })
                    .collect();
                div()
                    .p(px(10.0))
                    .rounded(px(4.0))
                    .bg(p.canvas)
                    .border_1()
                    .border_color(p.border)
                    .text_color(p.on_surface_subtle)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child("暂无清洗规则")
                    .when(!switch_rows.is_empty(), |el| {
                        el.child(
                            div()
                                .pt(px(6.0))
                                .border_t_1()
                                .border_color(p.border)
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_color(p.on_surface_muted)
                                        .child("其他数据源已有生效清洗规则（其列标着「已洗」）:"),
                                )
                                .children(switch_rows),
                        )
                    })
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .children(step_cards)
                    .into_any_element()
            })
    }

    fn add_configured_cleaning_step(&mut self, cx: &mut Context<Self>) {
        let eps_str = self.clean_subnormal_eps_input.read(cx).value().to_string();
        let head_str = self.clean_trim_head_input.read(cx).value().to_string();
        let tail_str = self.clean_trim_tail_input.read(cx).value().to_string();
        let min_str = self.clean_bound_min_input.read(cx).value().to_string();
        let max_str = self.clean_bound_max_input.read(cx).value().to_string();
        let win_str = self.clean_rolling_win_input.read(cx).value().to_string();
        let fac_str = self.clean_spike_factor_input.read(cx).value().to_string();
        let der_name = self.clean_derived_name_input.read(cx).value().to_string();
        let der_div_str = self.clean_derived_div_input.read(cx).value().to_string();

        let mut st = self.state.lock().unwrap();
        st.last_error = None;
        let src_idx = st
            .clean_target_source_idx
            .min(st.session.sources.len().saturating_sub(1));
        let Some(loaded) = st.loaded.get(src_idx) else {
            st.last_error = Some("请先导入数据源".into());
            return;
        };

        let all_cols: Vec<String> = loaded.meta.columns.iter().map(|c| c.col_id.clone()).collect();
        let chosen_cols = st.clean_target_cols.clone();
        // Effective columns for per-column ops (empty selection = apply to all columns!)
        let effective_cols: Vec<String> = if chosen_cols.is_empty() {
            all_cols
        } else {
            chosen_cols.clone()
        };
        let short_col = |cid: &str| {
            loaded
                .meta
                .columns
                .iter()
                .find(|c| c.col_id == cid)
                .map(|c| c.display_name.clone())
                .unwrap_or_else(|| cid.to_string())
        };
        let scope_label = if chosen_cols.is_empty() {
            "全部列".to_string()
        } else if chosen_cols.len() == 1 {
            short_col(&chosen_cols[0])
        } else {
            format!("{}列", chosen_cols.len())
        };

        let built: Result<Vec<(String, CleaningOp)>, String> = match st.clean_op_kind {
            CleanOpKind::SubnormalToZero => {
                let threshold = eps_str.trim().parse::<f64>().unwrap_or(1e-12).abs();
                Ok(vec![(
                    format!("[{scope_label}] 极小浮零归零 (|v| < {threshold:.1e})"),
                    CleaningOp::SubnormalToZero {
                        threshold,
                        columns: chosen_cols,
                    },
                )])
            }
            CleanOpKind::TrimEdges => {
                let head_rows = head_str.trim().parse::<usize>().unwrap_or(0);
                let tail_rows = tail_str.trim().parse::<usize>().unwrap_or(0);
                if head_rows == 0 && tail_rows == 0 {
                    Err("去头行数和去尾行数不能同时为 0".into())
                } else {
                    Ok(vec![(
                        format!("[整表] 掐头 {head_rows} 行 / 去尾 {tail_rows} 行"),
                        CleaningOp::TrimEdges {
                            head_rows,
                            tail_rows,
                        },
                    )])
                }
            }
            CleanOpKind::BoundsFilter => {
                let min = if min_str.trim().is_empty() {
                    None
                } else {
                    match min_str.trim().parse::<f64>() {
                        Ok(v) => Some(v),
                        Err(_) => {
                            st.last_error = Some("下界 Min 必须是有效数字".into());
                            return;
                        }
                    }
                };
                let max = if max_str.trim().is_empty() {
                    None
                } else {
                    match max_str.trim().parse::<f64>() {
                        Ok(v) => Some(v),
                        Err(_) => {
                            st.last_error = Some("上界 Max 必须是有效数字".into());
                            return;
                        }
                    }
                };
                if min.is_none() && max.is_none() {
                    Err("请至少填写下界 Min 或上界 Max 之一".into())
                } else {
                    let act = st.clean_bounds_action;
                    let act_lbl = match act {
                        BoundsAction::SetNull => "置空",
                        BoundsAction::Clamp => "截断",
                    };
                    let min_d = min.map(|v| format!("{v}")).unwrap_or_else(|| "-∞".into());
                    let max_d = max.map(|v| format!("{v}")).unwrap_or_else(|| "+∞".into());
                    Ok(effective_cols
                        .into_iter()
                        .map(|col| {
                            (
                                format!("[{}] 上下界{act_lbl} [{min_d}, {max_d}]", short_col(&col)),
                                CleaningOp::BoundsFilter {
                                    column: col,
                                    min,
                                    max,
                                    action: act,
                                },
                            )
                        })
                        .collect())
                }
            }
            CleanOpKind::ClampNegativeZero => Ok(vec![(
                format!("[{scope_label}] 负值归零 (< 0 → 0.0)"),
                CleaningOp::ClampNegativeZero {
                    columns: chosen_cols,
                },
            )]),
            CleanOpKind::RollingFilter => match win_str.trim().parse::<f64>() {
                Ok(window_size) if window_size > 0.0 => {
                    let kind = st.clean_rolling_kind;
                    let unit = st.clean_window_unit;
                    let new_col = st.clean_rolling_new_col;
                    let kind_lbl = match kind {
                        RollingKind::Mean => "滑动平均",
                        RollingKind::Median => "滑动中值",
                        RollingKind::Ema => "EMA平滑",
                    };
                    let unit_lbl = match unit {
                        WindowUnit::Points => "点",
                        WindowUnit::Seconds => "秒",
                    };
                    Ok(effective_cols
                        .into_iter()
                        .map(|col| {
                            let sc = short_col(&col);
                            let output_col = if new_col {
                                Some(format!("{sc}_{kind_lbl}{window_size}"))
                            } else {
                                None
                            };
                            (
                                format!("[{sc}] {kind_lbl} ({window_size}{unit_lbl})"),
                                CleaningOp::RollingFilter {
                                    column: col,
                                    kind,
                                    window_size,
                                    unit,
                                    output_col,
                                },
                            )
                        })
                        .collect())
                }
                _ => Err("平滑窗口大小必须是正数".into()),
            },
            CleanOpKind::SpikeRemoval => match fac_str.trim().parse::<f64>() {
                Ok(factor) if factor > 0.0 => {
                    let method = st.clean_outlier_method;
                    let m_lbl = match method {
                        OutlierMethod::Sigma3 => format!("{factor}σ"),
                        OutlierMethod::Iqr15 => format!("{factor}·IQR"),
                    };
                    Ok(effective_cols
                        .into_iter()
                        .map(|col| {
                            (
                                format!("[{}] {m_lbl} 尖峰剔除", short_col(&col)),
                                CleaningOp::SpikeRemoval {
                                    column: col,
                                    method,
                                    factor: Some(factor),
                                },
                            )
                        })
                        .collect())
                }
                _ => Err("尖峰剔除倍率系数必须是正数".into()),
            },
            CleanOpKind::DerivedColumn => {
                let kind = st.clean_derived_kind;
                let div = der_div_str.trim().parse::<f64>().unwrap_or(3600.0).max(1e-6);
                let multi = effective_cols.len() > 1;
                Ok(effective_cols
                    .into_iter()
                    .map(|col| {
                        let base_short = short_col(&col);
                        let out_name = if !multi && !der_name.trim().is_empty() {
                            der_name.trim().to_string()
                        } else {
                            match kind {
                                DerivedBuilderKind::Diff => format!("Δ({base_short})"),
                                DerivedBuilderKind::DiffPerSec => format!("d({base_short})/dt"),
                                DerivedBuilderKind::Integral => format!("∫({base_short})"),
                            }
                        };
                        match kind {
                            DerivedBuilderKind::Diff => (
                                format!("[{base_short}] 一阶差分 → {out_name}"),
                                CleaningOp::DerivedDiff {
                                    output_col: out_name,
                                    column: col,
                                    per_second: false,
                                },
                            ),
                            DerivedBuilderKind::DiffPerSec => (
                                format!("[{base_short}] 变化率 dv/dt → {out_name}"),
                                CleaningOp::DerivedDiff {
                                    output_col: out_name,
                                    column: col,
                                    per_second: true,
                                },
                            ),
                            DerivedBuilderKind::Integral => (
                                format!("[{base_short}] 梯形积分 (÷{div}) → {out_name}"),
                                CleaningOp::DerivedIntegral {
                                    output_col: out_name,
                                    column: col,
                                    time_divisor_secs: div,
                                    ignore_negative: true,
                                },
                            ),
                        }
                    })
                    .collect())
            }
        };

        match built {
            Ok(new_steps) => {
                let count = new_steps.len();
                if let Some(ent) = st.session.sources.get_mut(src_idx) {
                    for (label, op) in new_steps {
                        ent.cleaning.steps.push(CleaningStep {
                            id: format!("step_{}", uuid::Uuid::new_v4().simple()),
                            enabled: true,
                            label,
                            op,
                        });
                    }
                }
                if let Err(e) = st.reapply_cleaning(src_idx) {
                    st.last_error = Some(format!("执行清洗失败: {e}"));
                } else {
                    st.status_message = Some(format!("已添加并执行 {count} 条清洗规则"));
                }
            }
            Err(msg) => {
                st.last_error = Some(msg);
            }
        }
    }

    // =========================================================================
    // 2. ANALYSIS CALCULATION DRAWER
    //    Clean vertical layout identical to Data Cleaning:
    //      1. Algorithm dropdown (no cramped 5-tab collisions!)
    //      2. Preset dropdown (optional)
    //      3. Spacious vertical parameter inputs (zero overlap!)
    //      4. Step-by-step expandable Result Chain (derived outputs feed next steps!)
    // =========================================================================
    fn render_calc_drawer_body(
        &self,
        p: Palette,
        calc_tab: CalcTab,
        total_pts: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let st = self.state.lock().unwrap();
        let open_dd = st.open_dropdown;
        let x2_locked = st.session.x2_locked;
        let x2_offset = st
            .session
            .x2_active_source
            .as_ref()
            .and_then(|id| st.session.sources.iter().find(|s| &s.source_id == id))
            .map(|s| s.offset_ms)
            .unwrap_or(0);
        let calc_scope = st.calc_scope;
        let work_label = match st.session.work_window {
            Some(w) => format!(
                "{} — {}",
                format_epoch_ms_hms(w.t_start_ms),
                format_epoch_ms_hms(w.t_end_ms)
            ),
            None => format!("全量 ({total_pts} 点)"),
        };

        let choices = st.all_series_choices();
        let temp_a_lbl = st.label_for_key(st.temp_col_key.as_ref());
        let temp_b_lbl = st.label_for_key(st.signal_col_key.as_ref());
        let cum_test_lbl = st.label_for_key(st.cum_test_key.as_ref());
        let cum_ref_lbl = st.label_for_key(st.cum_ref_key.as_ref());
        let dev_test_lbl = st.label_for_key(st.dev_test_key.as_ref());
        let dev_ref_lbl = st.label_for_key(st.dev_ref_key.as_ref());

        let temp_a_key = st.temp_col_key.clone();
        let temp_b_key = st.signal_col_key.clone();
        let cum_test_key = st.cum_test_key.clone();
        let cum_ref_key = st.cum_ref_key.clone();
        let dev_test_key = st.dev_test_key.clone();
        let dev_ref_key = st.dev_ref_key.clone();

        let tab_presets: Vec<CalcPreset> = st
            .presets
            .presets
            .iter()
            .filter(|pr| pr.tab == calc_tab)
            .cloned()
            .collect();
        let active_preset_name = st
            .selected_preset_id
            .as_deref()
            .and_then(|id| tab_presets.iter().find(|pr| pr.id == id))
            .map(|pr| pr.name.clone())
            .unwrap_or_else(|| "不套用预设（手动配置）".into());

        let use_manual_tc = st.temp_comp_use_manual;
        let tc_mode = st.temp_comp_mode;
        let tc_deg = st.temp_comp_degree;
        let cum_ref_manual = st.cum_ref_use_manual;
        let cum_unit = st.cum_unit_choice;
        let cum_ignore_neg = st.cum_ignore_negative;
        let cum_cal = st.cum_calibration;
        let segments = st.session.segments.clone();
        let corr_method = st.corr_method;
        let corr_selected = st.corr_selected_keys.clone();
        let stability_selected = st.stability_keys.clone();
        let stability_overlay = st.stability_trend_overlay;
        let plugins: Vec<(String, String)> = st
            .plugins
            .iter()
            .map(|pl| (pl.manifest.name.clone(), pl.manifest.description.clone()))
            .collect();
        let selected_plugin = st.selected_plugin_idx;

        let needs_lock_warning = match calc_tab {
            CalcTab::TempComp if !use_manual_tc => {
                st.needs_x2_lock_for_keys(&[temp_a_key.as_ref(), temp_b_key.as_ref()])
            }
            CalcTab::CumCompare if !cum_ref_manual => {
                st.needs_x2_lock_for_keys(&[cum_test_key.as_ref(), cum_ref_key.as_ref()])
            }
            CalcTab::Correlation => {
                let refs: Vec<Option<&SeriesKey>> = corr_selected.iter().map(Some).collect();
                st.needs_x2_lock_for_keys(&refs)
            }
            CalcTab::Deviation => {
                st.needs_x2_lock_for_keys(&[dev_test_key.as_ref(), dev_ref_key.as_ref()])
            }
            CalcTab::Stability => {
                let refs: Vec<Option<&SeriesKey>> = stability_selected.iter().map(Some).collect();
                st.needs_x2_lock_for_keys(&refs)
            }
            _ => false,
        };

        let calc_steps = st.calc_steps.clone();
        let last_err = st.last_error.clone();
        drop(st);

        // 1. Algorithm dropdown options (clean vertical dropdown, identical to Data Cleaning!)
        // 「外部插件」 is only offered when a plugin is actually installed: an empty
        // entry that can only fail is worse than no entry.
        let has_plugins = !plugins.is_empty();
        let algo_opts: Vec<_> = [
            CalcTab::TempComp,
            CalcTab::CumCompare,
            CalcTab::Correlation,
            CalcTab::Deviation,
            CalcTab::Stability,
        ]
        .into_iter()
        .chain(has_plugins.then_some(CalcTab::Plugin))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|tab| {
            let sel = tab == calc_tab;
            let cb: Box<
                dyn Fn(&mut MyPlotWorkbench, &mut Window, &mut Context<MyPlotWorkbench>),
            > = Box::new(move |this, _, _| {
                let mut st = this.state.lock().unwrap();
                st.calc_tab = tab;
                st.selected_preset_id = None;
            });
            (calc_algorithm_label(tab).to_string(), sel, cb)
        })
        .collect();

        // Preset dropdown options
        let preset_opts: Vec<_> = tab_presets
            .iter()
            .map(|pr| {
                let pid = pr.id.clone();
                let name = pr.name.clone();
                let params = pr.params.clone();
                let sel = name == active_preset_name;
                let cb: Box<
                    dyn Fn(&mut MyPlotWorkbench, &mut Window, &mut Context<MyPlotWorkbench>),
                > = Box::new(move |this, window, cx| {
                    this.state.lock().unwrap().apply_preset_by_id(&pid);
                    if let Some(arr) = params.get("known_coeffs").and_then(|v| v.as_array()) {
                        if let Some(d) = arr.first().and_then(|v| v.as_f64()) {
                            this.tc_d_input
                                .update(cx, |s, cx| s.set_value(format!("{d}"), window, cx));
                        }
                        if let Some(k1) = arr.get(1).and_then(|v| v.as_f64()) {
                            this.tc_k1_input
                                .update(cx, |s, cx| s.set_value(format!("{k1}"), window, cx));
                        }
                        if let Some(k2) = arr.get(2).and_then(|v| v.as_f64()) {
                            this.tc_k2_input
                                .update(cx, |s, cx| s.set_value(format!("{k2}"), window, cx));
                        }
                    }
                    if let Some(eps) = params.get("deadzone_eps").and_then(|v| v.as_f64()) {
                        this.dev_deadzone_input
                            .update(cx, |s, cx| s.set_value(format!("{eps}"), window, cx));
                    }
                    if let Some(tol) = params.get("tolerance_pct").and_then(|v| v.as_f64()) {
                        this.dev_tolerance_input
                            .update(cx, |s, cx| s.set_value(format!("{tol}"), window, cx));
                    }
                });
                (name, sel, cb)
            })
            .collect();

        let make_series_opts = |current: Option<SeriesKey>,
                                setter: fn(&mut WorkbenchState, SeriesKey)| {
            choices
                .iter()
                .map(|(k, lbl)| {
                    let kc = k.clone();
                    let sel = current.as_ref() == Some(k);
                    let cb: Box<
                        dyn Fn(&mut MyPlotWorkbench, &mut Window, &mut Context<MyPlotWorkbench>),
                    > = Box::new(move |this, _, _| {
                        setter(&mut this.state.lock().unwrap(), kc.clone());
                    });
                    (lbl.clone(), sel, cb)
                })
                .collect::<Vec<_>>()
        };

        // Algorithm-specific clean vertical parameter fields (ZERO cramped rows!)
        let algo_params_ui = match calc_tab {
            CalcTab::TempComp => {
                let opts_a = make_series_opts(temp_a_key, |s, k| s.temp_col_key = Some(k));
                let opts_b = make_series_opts(temp_b_key, |s, k| s.signal_col_key = Some(k));
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    // Row 1: Input source
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_color(p.on_surface_muted).child("数据来源"))
                            .child(
                                div()
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border)
                                    .flex()
                                    .gap(px(2.0))
                                    .child(seg_tab_primary(
                                        "tc-src-curve",
                                        "来自曲线",
                                        !use_manual_tc,
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().temp_comp_use_manual = false;
                                            cx.notify();
                                        }),
                                    ))
                                    .child(seg_tab_primary(
                                        "tc-src-manual",
                                        "手动点对",
                                        use_manual_tc,
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().temp_comp_use_manual = true;
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    // Row 2: Mode
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_color(p.on_surface_muted).child("计算方式"))
                            .child(
                                div()
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border)
                                    .flex()
                                    .gap(px(2.0))
                                    .child(seg_tab_primary(
                                        "tc-mode-fit",
                                        "求系数拟合",
                                        tc_mode == TempCompMode::FitCoefficients,
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().temp_comp_mode =
                                                TempCompMode::FitCoefficients;
                                            cx.notify();
                                        }),
                                    ))
                                    .child(seg_tab_primary(
                                        "tc-mode-apply",
                                        "套用已知系数",
                                        tc_mode == TempCompMode::ApplyKnown,
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().temp_comp_mode =
                                                TempCompMode::ApplyKnown;
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    // Row 3: Polynomial degree
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_color(p.on_surface_muted).child("多项式阶次"))
                            .child(
                                div()
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border)
                                    .flex()
                                    .gap(px(2.0))
                                    .child(seg_tab_primary(
                                        "tc-deg-1",
                                        "一次 (k₁·a + d)",
                                        tc_deg == PolyDegree::Linear,
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().temp_comp_degree =
                                                PolyDegree::Linear;
                                            cx.notify();
                                        }),
                                    ))
                                    .child(seg_tab_primary(
                                        "tc-deg-2",
                                        "二次 (k₂·a²+k₁·a+d)",
                                        tc_deg == PolyDegree::Quadratic,
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().temp_comp_degree =
                                                PolyDegree::Quadratic;
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    // Curve dropdowns or Manual input
                    .when(!use_manual_tc, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(div().text_color(p.on_surface_muted).child("自变量 / 温度列 a"))
                                .child(render_dropdown_field(
                                    "dd-tc-a",
                                    temp_a_lbl,
                                    open_dd == Some(OpenDropdown::TempCompColA),
                                    OpenDropdown::TempCompColA,
                                    p,
                                    opts_a,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(div().text_color(p.on_surface_muted).child("因变量 / 待补偿信号列 b"))
                                .child(render_dropdown_field(
                                    "dd-tc-b",
                                    temp_b_lbl,
                                    open_dd == Some(OpenDropdown::TempCompColB),
                                    OpenDropdown::TempCompColB,
                                    p,
                                    opts_b,
                                    cx,
                                )),
                        )
                    })
                    .when(use_manual_tc, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_color(p.on_surface_muted)
                                        .child("手动 (a, b) 点对（分号分隔）"),
                                )
                                .child(Input::new(&self.tc_manual_pairs_input).xsmall()),
                        )
                    })
                    .when(tc_mode == TempCompMode::ApplyKnown, |el| {
                        el.child(
                            div()
                                .flex()
                                .gap(px(6.0))
                                .when(tc_deg == PolyDegree::Quadratic, |r| {
                                    r.child(
                                        div()
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(div().text_color(p.on_surface_muted).child("k₂"))
                                            .child(Input::new(&self.tc_k2_input).xsmall()),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(div().text_color(p.on_surface_muted).child("斜率 k₁"))
                                        .child(Input::new(&self.tc_k1_input).xsmall()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(div().text_color(p.on_surface_muted).child("截距 d"))
                                        .child(Input::new(&self.tc_d_input).xsmall()),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(div().text_color(p.on_surface_muted).child("基准温度 a₀（留空=区间均值）"))
                            .child(Input::new(&self.tc_ref_temp_input).xsmall()),
                    )
                    .into_any_element()
            }

            CalcTab::CumCompare => {
                let opts_test = make_series_opts(cum_test_key, |s, k| s.cum_test_key = Some(k));
                let opts_ref = make_series_opts(cum_ref_key, |s, k| s.cum_ref_key = Some(k));
                let unit_opts: Vec<_> = CumUnitChoice::ALL
                    .iter()
                    .map(|&u| {
                        let sel = u == cum_unit;
                        let cb: Box<
                            dyn Fn(&mut MyPlotWorkbench, &mut Window, &mut Context<MyPlotWorkbench>),
                        > = Box::new(move |this, _, _| {
                            this.state.lock().unwrap().cum_unit_choice = u;
                        });
                        (u.label().to_string(), sel, cb)
                    })
                    .collect();

                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(div().text_color(p.on_surface_muted).child("待测列（可选前序派生列）"))
                            .child(render_dropdown_field(
                                "dd-cum-test",
                                cum_test_lbl,
                                open_dd == Some(OpenDropdown::CumTestCol),
                                OpenDropdown::CumTestCol,
                                p,
                                opts_test,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(div().text_color(p.on_surface_muted).child("积分单位 / 累计方式"))
                            .child(render_dropdown_field(
                                "dd-cum-unit",
                                cum_unit.label().into(),
                                open_dd == Some(OpenDropdown::CumUnitMode),
                                OpenDropdown::CumUnitMode,
                                p,
                                unit_opts,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_color(p.on_surface_muted).child("参考基准侧"))
                            .child(
                                div()
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border)
                                    .flex()
                                    .gap(px(2.0))
                                    .child(seg_tab_primary(
                                        "cum-ref-curve",
                                        "对齐参考曲线",
                                        !cum_ref_manual,
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().cum_ref_use_manual = false;
                                            cx.notify();
                                        }),
                                    ))
                                    .child(seg_tab_primary(
                                        "cum-ref-manual",
                                        "手动称重值",
                                        cum_ref_manual,
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().cum_ref_use_manual = true;
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    .when(!cum_ref_manual, |el| {
                        el.child(render_dropdown_field(
                            "dd-cum-ref",
                            cum_ref_lbl,
                            open_dd == Some(OpenDropdown::CumRefCol),
                            OpenDropdown::CumRefCol,
                            p,
                            opts_ref,
                            cx,
                        ))
                    })
                    .child(
                        div()
                            .rounded(px(4.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.border)
                            .p(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_color(p.on_surface_muted)
                                            .child(format!("比对分段 ({} 段)", segments.len())),
                                    )
                                    .child(step_btn(
                                        "btn-add-segment",
                                        "+ 记录当前工作区间",
                                        p,
                                        cx.listener(|this, _, window, cx| {
                                            let w_str = this
                                                .cum_manual_weight_input
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_string();
                                            let manual_val = w_str.parse::<f64>().ok();
                                            let mut st = this.state.lock().unwrap();
                                            let win = st.session.work_window.unwrap_or(TimeWindow {
                                                t_start_ms: st.viewport.x_start_ms,
                                                t_end_ms: st.viewport.x_end_ms,
                                            });
                                            let idx = st.session.segments.len() + 1;
                                            st.session.segments.push(ManualSegment {
                                                id: format!("seg_{idx}"),
                                                name: format!("分段 {idx}"),
                                                t_start_ms: win.t_start_ms,
                                                t_end_ms: win.t_end_ms,
                                                manual_ref_value: manual_val,
                                            });
                                            drop(st);
                                            this.cum_manual_weight_input
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            cx.notify();
                                        }),
                                    )),
                            )
                            .when(cum_ref_manual, |el| {
                                el.child(Input::new(&self.cum_manual_weight_input).xsmall())
                            })
                            .children(segments.iter().enumerate().map(|(i, seg)| {
                                let del_id = SharedString::from(format!("del-seg-{i}"));
                                let ref_txt = seg
                                    .manual_ref_value
                                    .map(|v| format!(" · 称重 {v}"))
                                    .unwrap_or_default();
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_color(p.on_surface)
                                    .child(format!(
                                        "{}: {}—{}{ref_txt}",
                                        seg.name,
                                        format_epoch_ms_hms(seg.t_start_ms),
                                        format_epoch_ms_hms(seg.t_end_ms)
                                    ))
                                    .child(
                                        div()
                                            .id(del_id)
                                            .w(px(16.0))
                                            .h(px(16.0))
                                            .rounded(px(3.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(|s| s.bg(p.rose_soft))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let mut st = this.state.lock().unwrap();
                                                if i < st.session.segments.len() {
                                                    st.session.segments.remove(i);
                                                }
                                                cx.notify();
                                            }))
                                            .child(ui_icon(
                                                UiIcon::Close,
                                                IconTone::Muted,
                                                p.mode,
                                                10.0,
                                            )),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .id("btn-cum-neg")
                                    .cursor_pointer()
                                    .text_color(p.on_surface_muted)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let mut st = this.state.lock().unwrap();
                                        st.cum_ignore_negative = !st.cum_ignore_negative;
                                        cx.notify();
                                    }))
                                    .child(if cum_ignore_neg {
                                        "☑ 忽略负值"
                                    } else {
                                        "☐ 忽略负值"
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(2.0))
                                    .child(seg_tab_primary(
                                        "cum-cal-none",
                                        "不拟合",
                                        cum_cal.is_none(),
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().cum_calibration = None;
                                            cx.notify();
                                        }),
                                    ))
                                    .child(seg_tab_primary(
                                        "cum-cal-lin",
                                        "一次",
                                        cum_cal == Some(PolyDegree::Linear),
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().cum_calibration =
                                                Some(PolyDegree::Linear);
                                            cx.notify();
                                        }),
                                    ))
                                    .child(seg_tab_primary(
                                        "cum-cal-quad",
                                        "二次",
                                        cum_cal == Some(PolyDegree::Quadratic),
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.state.lock().unwrap().cum_calibration =
                                                Some(PolyDegree::Quadratic);
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    .into_any_element()
            }

            CalcTab::Correlation => div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_color(p.on_surface_muted).child("相关性算法"))
                        .child(
                            div()
                                .p(px(2.0))
                                .rounded(px(4.0))
                                .bg(p.canvas)
                                .border_1()
                                .border_color(p.border)
                                .flex()
                                .gap(px(2.0))
                                .child(seg_tab_primary(
                                    "corr-pearson",
                                    "Pearson",
                                    corr_method == CorrelationMethod::Pearson,
                                    p,
                                    cx.listener(|this, _, _, cx| {
                                        this.state.lock().unwrap().corr_method =
                                            CorrelationMethod::Pearson;
                                        cx.notify();
                                    }),
                                ))
                                .child(seg_tab_primary(
                                    "corr-spearman",
                                    "Spearman",
                                    corr_method == CorrelationMethod::Spearman,
                                    p,
                                    cx.listener(|this, _, _, cx| {
                                        this.state.lock().unwrap().corr_method =
                                            CorrelationMethod::Spearman;
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_color(p.on_surface_muted)
                                .child(format!("参与参数 ({} 项)", corr_selected.len())),
                        )
                        .child(step_btn(
                            "corr-sync-vis",
                            "同步左侧已选曲线",
                            p,
                            cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.corr_selected_keys = st
                                    .checked_curves()
                                    .into_iter()
                                    .map(|c| c.key)
                                    .collect();
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .id("corr-col-picker")
                        .max_h(px(150.0))
                        .overflow_y_scroll()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .rounded(px(4.0))
                        .bg(p.canvas)
                        .border_1()
                        .border_color(p.border)
                        .p(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(choices.iter().enumerate().map(|(i, (k, lbl))| {
                            let is_sel = corr_selected.contains(k);
                            let kc = k.clone();
                            let cid = SharedString::from(format!("corr-pick-{i}"));
                            div()
                                .id(cid)
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .bg(if is_sel {
                                    p.primary_soft
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .text_color(if is_sel {
                                    p.on_primary_soft
                                } else {
                                    p.on_surface_muted
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    if let Some(pos) =
                                        st.corr_selected_keys.iter().position(|x| x == &kc)
                                    {
                                        st.corr_selected_keys.remove(pos);
                                    } else {
                                        st.corr_selected_keys.push(kc.clone());
                                    }
                                    cx.notify();
                                }))
                                .child(if is_sel { "☑" } else { "☐" })
                                .child(lbl.clone())
                        })),
                )
                .into_any_element(),

            CalcTab::Stability => div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_color(p.on_surface_muted)
                                .child(format!("参与参数 ({} 项)", stability_selected.len())),
                        )
                        .child(step_btn(
                            "stab-sync-vis",
                            "同步左侧已选曲线",
                            p,
                            cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.stability_keys =
                                    st.checked_curves().into_iter().map(|c| c.key).collect();
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .id("stab-col-picker")
                        .max_h(px(150.0))
                        .overflow_y_scroll()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .rounded(px(4.0))
                        .bg(p.canvas)
                        .border_1()
                        .border_color(p.border)
                        .p(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(choices.iter().enumerate().map(|(i, (k, lbl))| {
                            let is_sel = stability_selected.contains(k);
                            let kc = k.clone();
                            let cid = SharedString::from(format!("stab-pick-{i}"));
                            div()
                                .id(cid)
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .bg(if is_sel {
                                    p.primary_soft
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .text_color(if is_sel {
                                    p.on_primary_soft
                                } else {
                                    p.on_surface_muted
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    if let Some(pos) =
                                        st.stability_keys.iter().position(|x| x == &kc)
                                    {
                                        st.stability_keys.remove(pos);
                                    } else {
                                        st.stability_keys.push(kc.clone());
                                    }
                                    cx.notify();
                                }))
                                .child(if is_sel { "☑" } else { "☐" })
                                .child(lbl.clone())
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_color(p.on_surface_muted)
                                .child("叠加趋势基准线 (最小二乘)"),
                        )
                        .child(
                            div()
                                .id("stab-overlay-tog")
                                .w(px(16.0))
                                .h(px(16.0))
                                .rounded(px(3.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .bg(if stability_overlay { p.primary } else { p.canvas })
                                .border_1()
                                .border_color(if stability_overlay {
                                    p.primary
                                } else {
                                    p.border_strong
                                })
                                .text_color(p.on_primary)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    st.stability_trend_overlay = !st.stability_trend_overlay;
                                    cx.notify();
                                }))
                                .child(if stability_overlay { "✓" } else { "" }),
                        ),
                )
                .into_any_element(),

            CalcTab::Deviation => {
                let opts_test = make_series_opts(dev_test_key, |s, k| s.dev_test_key = Some(k));
                let opts_ref = make_series_opts(dev_ref_key, |s, k| s.dev_ref_key = Some(k));
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(div().text_color(p.on_surface_muted).child("待测参数列 (Test，可选前序派生列)"))
                            .child(render_dropdown_field(
                                "dd-dev-test",
                                dev_test_lbl,
                                open_dd == Some(OpenDropdown::DevTestCol),
                                OpenDropdown::DevTestCol,
                                p,
                                opts_test,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(div().text_color(p.on_surface_muted).child("参考参数列 (Ref)"))
                            .child(render_dropdown_field(
                                "dd-dev-ref",
                                dev_ref_lbl,
                                open_dd == Some(OpenDropdown::DevRefCol),
                                OpenDropdown::DevRefCol,
                                p,
                                opts_ref,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(div().text_color(p.on_surface_muted).child("分母死区 ε"))
                                    .child(Input::new(&self.dev_deadzone_input).xsmall()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(div().text_color(p.on_surface_muted).child("合格误差带 (±%)"))
                                    .child(Input::new(&self.dev_tolerance_input).xsmall()),
                            ),
                    )
                    .into_any_element()
            }

            CalcTab::Plugin => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(if plugins.is_empty() {
                    div()
                        .p(px(8.0))
                        .rounded(px(4.0))
                        .bg(p.canvas)
                        .border_1()
                        .border_color(p.border)
                        .text_color(p.on_surface_muted)
                        .child("在 ~/.config/myplot/plugins/<name>/ 放入 manifest.json + run.py 后点击「{} 重载」即可热挂")
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(plugins.into_iter().enumerate().map(|(i, (name, desc))| {
                            let pid = SharedString::from(format!("plug-{i}"));
                            div()
                                .id(pid)
                                .p(px(6.0))
                                .rounded(px(4.0))
                                .bg(if i == selected_plugin {
                                    p.primary_soft
                                } else {
                                    p.canvas
                                })
                                .border_1()
                                .border_color(if i == selected_plugin {
                                    p.primary
                                } else {
                                    p.border
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.state.lock().unwrap().selected_plugin_idx = i;
                                    cx.notify();
                                }))
                                .child(div().text_color(p.on_surface).child(name))
                                .child(div().text_color(p.on_surface_muted).child(desc))
                        }))
                        .into_any_element()
                })
                .into_any_element(),
        };

        // Step-by-step expandable result chain (newest first, with step numbers!)
        let mut step_result_cards = Vec::with_capacity(calc_steps.len());
        for (idx, step) in calc_steps.iter().enumerate().rev() {
            step_result_cards.push(render_calc_step_card(p, idx, step, cx));
        }

        div()
            .id("drawer-calc-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            // Compact status strip (Work range + X2 status)
            .child(
                div()
                    .rounded(px(4.0))
                    .bg(p.canvas)
                    .border_1()
                    .border_color(p.border)
                    .px(px(8.0))
                    .py(px(5.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_color(p.on_surface_muted)
                            .child(format!("区间: {work_label}")),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .bg(if x2_locked {
                                p.emerald_soft
                            } else {
                                p.amber_soft
                            })
                            .text_color(if x2_locked {
                                p.on_emerald_soft
                            } else {
                                p.on_amber_soft
                            })
                            .child(if x2_locked {
                                format!("X2 锁 {}", format_offset_ms(x2_offset))
                            } else {
                                format!("X2 未锁 {}", format_offset_ms(x2_offset))
                            }),
                    ),
            )
            // Calculation scope: which time range the running algorithm sees.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .children([
                        (CalcScope::Viewport, "当前视口"),
                        (CalcScope::WorkWindow, "框选区间"),
                        (CalcScope::Full, "全量"),
                    ]
                    .into_iter()
                    .map(|(scope, lbl)| {
                        let sel = scope == calc_scope;
                        seg_tab_primary(
                            match scope {
                                CalcScope::Viewport => "calc-scope-viewport",
                                CalcScope::WorkWindow => "calc-scope-window",
                                CalcScope::Full => "calc-scope-full",
                            },
                            lbl,
                            sel,
                            p,
                            cx.listener(move |this, _, _, cx| {
                                this.state.lock().unwrap().calc_scope = scope;
                                cx.notify();
                            }),
                        )
                    })),
            )
            // Cross-source X2 lock warning
            .when(needs_lock_warning, |el| {
                el.child(
                    div()
                        .rounded(px(6.0))
                        .bg(p.amber_soft)
                        .border_1()
                        .border_color(with_alpha(p.amber, 0.55))
                        .p(px(8.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .text_color(p.on_amber_soft)
                                .child("跨表计算建议先锁定 X2 对齐"),
                        )
                        .child(step_btn(
                            "btn-quick-lock-x2",
                            "立即锁定 X2",
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.state.lock().unwrap().session.x2_locked = true;
                                cx.notify();
                            }),
                        )),
                )
            })
            // Unified vertical builder card (EXACT same structure as Data Cleaning!)
            .child(
                div()
                    .rounded(px(6.0))
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(p.border)
                    .p(px(10.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(p.on_surface)
                                    .child("分析配置"),
                            )
                            .child(step_btn(
                                "btn-reload-json",
                                "{} 重载预设",
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.state.lock().unwrap().reload_presets_and_plugins();
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(div().text_color(p.on_surface_muted).child("1. 选择分析算法"))
                            .child(render_dropdown_field(
                                "dd-calc-algo",
                                calc_algorithm_label(calc_tab).into(),
                                open_dd == Some(OpenDropdown::CalcAlgorithm),
                                OpenDropdown::CalcAlgorithm,
                                p,
                                algo_opts,
                                cx,
                            )),
                    )
                    .when(!preset_opts.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(div().text_color(p.on_surface_muted).child("2. 快捷预设（可选）"))
                                .child(render_dropdown_field(
                                    "dd-calc-preset",
                                    active_preset_name,
                                    open_dd == Some(OpenDropdown::CalcPreset),
                                    OpenDropdown::CalcPreset,
                                    p,
                                    preset_opts,
                                    cx,
                                )),
                        )
                    })
                    .child(
                        div()
                            .pt(px(4.0))
                            .border_t_1()
                            .border_color(p.border)
                            .child(algo_params_ui),
                    )
                    .child(exec_primary_icon_button(
                        "btn-exec-calc-step",
                        UiIcon::Play,
                        "执行分析",
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.run_calc_from_inputs(cx);
                            cx.notify();
                        }),
                    )),
            )
            .when_some(last_err, |el, err| {
                el.child(
                    div()
                        .rounded(px(4.0))
                        .bg(p.rose_soft)
                        .border_1()
                        .border_color(p.rose)
                        .p(px(8.0))
                        .text_color(p.on_rose_soft)
                        .child(err),
                )
            })
            // Step-by-step analysis results list
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_semibold()
                            .text_color(p.on_surface_muted)
                            .child(format!("分析步骤与分步结果 ({} 步)", step_result_cards.len())),
                    )
                    .when(!step_result_cards.is_empty(), |el| {
                        el.child(step_btn(
                            "btn-clear-calc-steps",
                            "清空记录",
                            p,
                            cx.listener(|this, _, _, cx| {
                                let mut st = this.state.lock().unwrap();
                                st.clear_result_cards();
                                st.last_calc_result = None;
                                cx.notify();
                            }),
                        ))
                    }),
            )
            .child(if step_result_cards.is_empty() {
                div()
                    .p(px(10.0))
                    .rounded(px(4.0))
                    .bg(p.canvas)
                    .border_1()
                    .border_color(p.border)
                    .text_color(p.on_surface_subtle)
                    .child("暂无分析结果")
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .children(step_result_cards)
                    .into_any_element()
            })
    }

    pub fn run_calc_from_inputs(&mut self, cx: &mut Context<Self>) {
        let k2 = self
            .tc_k2_input
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .unwrap_or(0.0);
        let k1 = self
            .tc_k1_input
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .unwrap_or(0.03812);
        let d = self
            .tc_d_input
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .unwrap_or(-1.75402);
        let ref_temp_str = self.tc_ref_temp_input.read(cx).value().trim().to_string();
        let ref_temp_opt = if ref_temp_str.is_empty() {
            None
        } else {
            ref_temp_str.parse::<f64>().ok()
        };
        let manual_pairs = self.tc_manual_pairs_input.read(cx).value().to_string();
        let deadzone_eps = self
            .dev_deadzone_input
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .unwrap_or(0.05);
        let tolerance_pct = self
            .dev_tolerance_input
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .unwrap_or(1.0);

        self.state.lock().unwrap().execute_calc_with_params(
            k2,
            k1,
            d,
            ref_temp_opt,
            &manual_pairs,
            deadzone_eps,
            tolerance_pct,
        );
    }
}

fn render_calc_step_card(
    p: Palette,
    idx: usize,
    step: &CalcStepRecord,
    cx: &mut Context<MyPlotWorkbench>,
) -> gpui_kit::AnyElement {
    let res = &step.result;
    let tog_id = SharedString::from(format!("calc-step-tog-{idx}"));
    let del_id = SharedString::from(format!("calc-step-del-{idx}"));
    let copy_id = SharedString::from(format!("calc-step-copy-{idx}"));
    let apply_id = SharedString::from(format!("calc-step-apply-{idx}"));

    div()
        .rounded(px(6.0))
        .bg(p.surface_elevated)
        .border_1()
        .border_color(if step.expanded {
            with_alpha(p.primary, 0.45)
        } else {
            p.border
        })
        .p(px(9.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        // Step Header (clickable to expand/collapse)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .id(tog_id)
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let mut st = this.state.lock().unwrap();
                            if let Some(s) = st.calc_steps.get_mut(idx) {
                                s.expanded = !s.expanded;
                            }
                            cx.notify();
                        }))
                        .child(
                            div()
                                .text_color(p.on_surface_muted)
                                .child(if step.expanded { "▾" } else { "▸" }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.0))
                                .rounded(px(3.0))
                                .bg(p.primary_soft)
                                .text_color(p.on_primary_soft)
                                .child(format!("#{}", step.step_no)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.0))
                                .rounded(px(3.0))
                                .bg(p.surface_subtle)
                                .text_color(p.on_surface_muted)
                                .child(step.tab.label()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .font_semibold()
                                .text_color(p.on_surface)
                                .child(res.title.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .flex_shrink_0()
                        .when_some(res.badge.clone(), |el, badge| {
                            el.child(
                                div()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(3.0))
                                    .bg(p.emerald_soft)
                                    .text_color(p.on_emerald_soft)
                                    .child(badge),
                            )
                        })
                        .child(
                            // Copy the whole finding as plain text: formula/coefficients,
                            // R², key metrics and the segment table survive a paste.
                            div()
                                .id(copy_id)
                                .w(px(18.0))
                                .h(px(18.0))
                                .rounded(px(3.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(p.surface_elevated))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let text = {
                                        let st = this.state.lock().unwrap();
                                        st.calc_steps
                                            .get(idx)
                                            .map(result_card_text)
                                            .unwrap_or_default()
                                    };
                                    cx.write_to_clipboard(
                                        gpui_kit::ClipboardItem::new_string(text),
                                    );
                                }))
                                .child(ui_icon(UiIcon::Copy, IconTone::Muted, p.mode, 12.0)),
                        )
                        .when(!step.result.coefficients.is_empty(), |el| {
                            // A fitted card can be replayed forward in one click: switch to
                            // 「套用已知系数」 and prefill k2/k1/d instead of retyping numbers.
                            el.child(
                                div()
                                    .id(apply_id)
                                    .px(px(4.0))
                                    .py(px(1.0))
                                    .rounded(px(3.0))
                                    .bg(p.surface_subtle)
                                    .text_color(p.on_surface_muted)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.primary_soft).text_color(p.on_primary_soft))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let coeffs = {
                                            let st = this.state.lock().unwrap();
                                            st.calc_steps
                                                .get(idx)
                                                .map(|s| s.result.coefficients.clone())
                                                .unwrap_or_default()
                                        };
                                        if coeffs.len() < 2 {
                                            return;
                                        }
                                        let d = coeffs[0];
                                        let k1 = coeffs[1];
                                        let k2 = coeffs.get(2).copied().unwrap_or(0.0);
                                        let degree = if coeffs.len() >= 3 {
                                            PolyDegree::Quadratic
                                        } else {
                                            PolyDegree::Linear
                                        };
                                        this.tc_k2_input.update(cx, |s, cx| {
                                            s.set_value(format!("{k2:.6}"), window, cx)
                                        });
                                        this.tc_k1_input.update(cx, |s, cx| {
                                            s.set_value(format!("{k1:.6}"), window, cx)
                                        });
                                        this.tc_d_input.update(cx, |s, cx| {
                                            s.set_value(format!("{d:.6}"), window, cx)
                                        });
                                        let mut st = this.state.lock().unwrap();
                                        st.calc_tab = CalcTab::TempComp;
                                        st.temp_comp_mode = TempCompMode::ApplyKnown;
                                        st.temp_comp_degree = degree;
                                        cx.notify();
                                    }))
                                    .child("套用系数"),
                            )
                        })
                        .child(
                            div()
                                .id(del_id)
                                .w(px(18.0))
                                .h(px(18.0))
                                .rounded(px(3.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(p.rose_soft))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut st = this.state.lock().unwrap();
                                    st.drop_result_card(idx);
                                    cx.notify();
                                }))
                                .child(ui_icon(UiIcon::Close, IconTone::Muted, p.mode, 10.0)),
                        ),
                ),
        )
        // Expanded result details
        .when(step.expanded, |el| {
            el.child(
                div()
                    .rounded(px(4.0))
                    .bg(p.canvas)
                    .border_1()
                    .border_color(p.border)
                    .p(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .children(res.metrics.iter().map(|m| {
                        let val_color = match m.highlight {
                            MetricTone::Normal => p.on_surface,
                            MetricTone::Primary => p.on_primary_soft,
                            MetricTone::Emerald => p.on_emerald_soft,
                            MetricTone::Amber => p.on_amber_soft,
                            MetricTone::Rose => p.on_rose_soft,
                        };
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(div().text_color(p.on_surface_muted).child(m.label.clone()))
                            .child(div().text_color(val_color).child(m.value.clone()))
                    })),
            )
            .when(!res.matrix_values.is_empty(), |el| {
                el.child(
                    div()
                        .rounded(px(4.0))
                        .bg(p.canvas)
                        .border_1()
                        .border_color(p.border)
                        .p(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .pb(px(3.0))
                                .border_b_1()
                                .border_color(p.border)
                                .child(div().w(px(64.0)).text_color(p.on_surface_subtle).child("列"))
                                .children(res.matrix_labels.iter().map(|lbl| {
                                    div()
                                        .flex_1()
                                        .overflow_hidden()
                                        .text_color(p.on_primary_soft)
                                        .child(lbl.clone())
                                })),
                        )
                        .children(res.matrix_values.iter().enumerate().map(|(i, row)| {
                            let lbl = res.matrix_labels.get(i).cloned().unwrap_or_default();
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .w(px(64.0))
                                        .overflow_hidden()
                                        .text_color(p.on_surface_muted)
                                        .child(lbl),
                                )
                                .children(row.iter().map(|&v| {
                                    div()
                                        .flex_1()
                                        .text_color(if v.abs() > 0.8 {
                                            p.on_emerald_soft
                                        } else if v.abs() > 0.5 {
                                            p.on_amber_soft
                                        } else {
                                            p.on_surface
                                        })
                                        .child(format!("{v:+.2}"))
                                }))
                        })),
                )
            })
            .when(!res.segment_rows.is_empty(), |el| {
                el.child(
                    div()
                        .rounded(px(4.0))
                        .bg(p.canvas)
                        .border_1()
                        .border_color(p.border)
                        .p(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(res.segment_rows.iter().map(|r| {
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(div().text_color(p.on_surface_muted).child(r.segment_name.clone()))
                                .child(div().text_color(p.on_surface).child(format!(
                                    "测 {:.3} / 参 {:.3} ({})",
                                    r.test_total,
                                    r.ref_total,
                                    r.rel_err_pct
                                        .map(|e| format!("{e:+.2}%"))
                                        .unwrap_or_else(|| "—".into())
                                )))
                        })),
                )
            })
            .when(!res.warnings.is_empty(), |el| {
                el.child(
                    div()
                        .text_color(p.on_amber_soft)
                        .child(res.warnings.join(" · ")),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_color(p.on_emerald_soft)
                    .child(if res.derived_layers.is_empty() {
                        "● 步骤已完成"
                    } else {
                        "● 已生成曲线"
                    })
                    .child(
                        div()
                            .text_color(p.on_surface_muted)
                            .child(format!("{:.1} ms", res.elapsed_ms)),
                    ),
            )
        })
        .into_any_element()
}

/// Plain-text rendition of one result card: every number an operator would retype into a
/// report, including the coefficient trio, R² and the per-segment comparison table.
pub fn result_card_text(step: &CalcStepRecord) -> String {
    let res = &step.result;
    let mut out = String::new();
    out.push_str(&format!(
        "#{} {} — {}\n",
        step.step_no,
        step.tab.label(),
        res.title
    ));
    if let Some(badge) = &res.badge {
        out.push_str(&format!("{badge}\n"));
    }
    for m in &res.metrics {
        out.push_str(&format!("{}: {}\n", m.label, m.value));
    }
    if !res.segment_rows.is_empty() {
        out.push_str("\n分段对比\n");
        out.push_str("分段\t时长(s)\t测试累计\t参考累计\t绝对误差\t相对误差(%)\n");
        for row in &res.segment_rows {
            out.push_str(&format!(
                "{}\t{:.1}\t{:.4}\t{:.4}\t{:.4}\t{}\n",
                row.segment_name,
                row.duration_s,
                row.test_total,
                row.ref_total,
                row.abs_err,
                row.rel_err_pct
                    .map(|v| format!("{v:.3}"))
                    .unwrap_or_else(|| "—".into()),
            ));
        }
    }
    if !res.matrix_values.is_empty() {
        out.push_str("\n矩阵\n");
        out.push_str(&res.matrix_labels.join("\t"));
        out.push('\n');
        for (i, row) in res.matrix_values.iter().enumerate() {
            let label = res
                .matrix_labels
                .get(i)
                .cloned()
                .unwrap_or_else(|| format!("#{i}"));
            out.push_str(&label);
            for v in row {
                out.push_str(&format!("\t{v:.4}"));
            }
            out.push('\n');
        }
    }
    for w in &res.warnings {
        out.push_str(&format!("注意: {w}\n"));
    }
    out
}
