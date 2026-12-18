use crate::tokens::SERIES_COLORS;
use anyhow::Result;
use myplot_contract::*;
use myplot_engine::calc::SourceRuntimeInfo;
use myplot_engine::{
    DiscoveredPlugin, SourceContext, apply_cleaning_pipeline, discover_plugins, execute_calc,
    export_parquet_to_csv, load_or_init_presets, match_column_hint, run_external_plugin,
    write_derived_parquet,
};
use myplot_ingest::IngestRegistry;
use myplot_viewport::{
    ColumnLruCache, TablePage, ViewportState, compute_auto_range, compute_start_align_offset_ms,
};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawerMode {
    Calc,
    Clean,
}

/// Which floating dropdown menu is currently open (at most one at a time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenDropdown {
    Y1Axis,
    Y2Axis,
    XAxis,
    X1Source,
    X2Source,
    CleanSource,
    CleanColumns,
    CleanOperator,
    CalcAlgorithm,
    CalcPreset,
    TempCompColA,
    TempCompColB,
    CumTestCol,
    CumRefCol,
    CumUnitMode,
    DevTestCol,
    DevRefCol,
}

/// Cleaning operator kind selected in the Data Cleaning builder form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanOpKind {
    SubnormalToZero,
    TrimEdges,
    BoundsFilter,
    ClampNegativeZero,
    RollingFilter,
    SpikeRemoval,
    DerivedColumn,
}

impl CleanOpKind {
    pub const ALL: &'static [CleanOpKind] = &[
        Self::SubnormalToZero,
        Self::TrimEdges,
        Self::BoundsFilter,
        Self::ClampNegativeZero,
        Self::RollingFilter,
        Self::SpikeRemoval,
        Self::DerivedColumn,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::SubnormalToZero => "极小浮点归零 (|v| < ε)",
            Self::TrimEdges => "掐头去尾 (剔除首尾 N 行)",
            Self::BoundsFilter => "上下界处理 (置空 / 截断)",
            Self::ClampNegativeZero => "负值归零 (< 0 → 0.0)",
            Self::RollingFilter => "滑动平滑滤波 (均值/中值/EMA)",
            Self::SpikeRemoval => "尖峰剔除 (3σ / IQR)",
            Self::DerivedColumn => "衍生列 (差分 / 变化率 / 积分)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DerivedBuilderKind {
    Diff,
    DiffPerSec,
    Integral,
}

/// Measurement mode + time divisor choices for Cumulative Comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CumUnitChoice {
    PerHour,        // kg/h -> ÷3600
    PerMinute,      // kg/min -> ÷60
    PerSecond,      // kg/s -> ÷1
    CumulativeDiff, // end - start of cumulative counter
}

impl CumUnitChoice {
    pub const ALL: &'static [CumUnitChoice] = &[
        Self::PerHour,
        Self::PerMinute,
        Self::PerSecond,
        Self::CumulativeDiff,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::PerHour => "流量积分 (每小时 ÷3600，如 kg/h → kg)",
            Self::PerMinute => "流量积分 (每分钟 ÷60，如 L/min → L)",
            Self::PerSecond => "流量积分 (每秒 ÷1，如 kg/s → kg)",
            Self::CumulativeDiff => "累计列首尾差 (末值 − 初值)",
        }
    }

    pub fn measure_mode(self) -> CumMeasureMode {
        match self {
            Self::CumulativeDiff => CumMeasureMode::CumulativeDiff,
            _ => CumMeasureMode::TrapezoidalIntegral,
        }
    }

    pub fn divisor_secs(self) -> f64 {
        match self {
            Self::PerHour => 3600.0,
            Self::PerMinute => 60.0,
            Self::PerSecond | Self::CumulativeDiff => 1.0,
        }
    }
}

/// Runtime metadata + active Parquet path for one loaded data source.
#[derive(Debug, Clone)]
pub struct LoadedSource {
    pub meta: SourceMeta,
    pub active_parquet: PathBuf,
    pub cleaned_columns: HashSet<String>,
    pub expanded: bool,
}

/// State of the 50-row import preview dialog.
#[derive(Debug, Clone)]
pub struct ImportPreviewState {
    pub preview: PreviewTable,
    pub selected_sheet: Option<String>,
    pub header_row: usize,
    pub time_col: usize,
}

/// Descriptor for a currently checked/visible curve (used by Y1/Y2 pickers & legend).
#[derive(Debug, Clone)]
pub struct CheckedCurveEntry {
    pub key: SeriesKey,
    pub label: String,
    pub short_name: String,
    pub unit: Option<String>,
    pub y_axis: YAxisSlot,
    pub color_hex: String,
}

/// A recorded step in the step-by-step analysis workflow.
#[derive(Debug, Clone)]
pub struct CalcStepRecord {
    pub step_no: usize,
    pub tab: CalcTab,
    pub expanded: bool,
    pub result: CalcResult,
}

/// Core workbench state shared across UI rendering and IPC command execution.
pub struct WorkbenchState {
    pub paths: AppPaths,
    pub registry: IngestRegistry,
    pub cache: ColumnLruCache,
    pub session: SessionState,
    pub loaded: Vec<LoadedSource>,
    pub viewport: ViewportState,
    pub presets: CalcPresetStore,
    pub plugins: Vec<DiscoveredPlugin>,

    // UI state
    pub sidebar_collapsed: bool,
    pub view_mode: WorkspaceViewMode,
    pub tool_mode: PlotToolMode,
    pub wheel_zoom_mode: WheelZoomMode,
    pub drawer_mode: Option<DrawerMode>,
    pub calc_tab: CalcTab,
    pub selected_curve: Option<SelectedCurve>,
    pub open_dropdown: Option<OpenDropdown>,
    pub hover_x_norm: Option<f64>,
    pub box_select_drag: Option<(f64, f64)>,
    /// Safe two-step source close confirmation (prevents accidental clicks on ×).
    pub pending_close_source: Option<SourceId>,

    // Data Cleaning builder state (per-source, multi-column, adjustable params)
    pub clean_target_source_idx: usize,
    /// Multi-selected column IDs; empty means "全部数值列".
    pub clean_target_cols: Vec<String>,
    pub clean_op_kind: CleanOpKind,
    pub clean_bounds_action: BoundsAction,
    pub clean_rolling_kind: RollingKind,
    pub clean_window_unit: WindowUnit,
    pub clean_rolling_new_col: bool,
    pub clean_outlier_method: OutlierMethod,
    pub clean_derived_kind: DerivedBuilderKind,

    // Calculation form state (all explicit SeriesKey, supports chaining derived layers!)
    pub temp_comp_use_manual: bool,
    pub temp_comp_mode: TempCompMode,
    pub temp_comp_degree: PolyDegree,
    pub temp_col_key: Option<SeriesKey>,
    pub signal_col_key: Option<SeriesKey>,

    pub cum_test_key: Option<SeriesKey>,
    pub cum_ref_use_manual: bool,
    pub cum_ref_key: Option<SeriesKey>,
    pub cum_unit_choice: CumUnitChoice,
    pub cum_ignore_negative: bool,
    pub cum_calibration: Option<PolyDegree>,

    pub corr_method: CorrelationMethod,
    pub corr_selected_keys: Vec<SeriesKey>,

    pub dev_test_key: Option<SeriesKey>,
    pub dev_ref_key: Option<SeriesKey>,

    pub selected_preset_id: Option<String>,
    pub selected_plugin_idx: usize,
    pub calc_steps: Vec<CalcStepRecord>,
    pub last_calc_result: Option<CalcResult>,
    pub last_error: Option<String>,
    pub status_message: Option<String>,

    // Stale offset backup when unlocking & dragging X2 while derived layers exist
    pub pre_drag_x2_offset: Option<(SourceId, i64)>,

    // Virtualized DataTable paging
    pub table_source_idx: usize,
    pub table_page_start: usize,
    pub cached_table_page: Option<TablePage>,

    // Import preview modal
    pub import_modal: Option<ImportPreviewState>,

    // Performance & IPC telemetry
    pub last_render_ms: f64,
    pub ipc_connected: bool,
}

impl WorkbenchState {
    pub fn initialize(initial_files: &[PathBuf]) -> Self {
        let paths = AppPaths::discover();
        let _ = paths.ensure_dirs();
        let presets =
            load_or_init_presets(&paths).unwrap_or_else(|_| CalcPresetStore::builtin_defaults());
        let plugins = discover_plugins(&paths).unwrap_or_default();

        let mut state = Self {
            paths,
            registry: IngestRegistry::new(),
            cache: ColumnLruCache::default(),
            session: SessionState::default(),
            loaded: Vec::new(),
            viewport: ViewportState::default(),
            presets,
            plugins,
            sidebar_collapsed: false,
            view_mode: WorkspaceViewMode::Plot,
            tool_mode: PlotToolMode::Pan,
            wheel_zoom_mode: WheelZoomMode::XY,
            drawer_mode: None,
            calc_tab: CalcTab::TempComp,
            selected_curve: None,
            open_dropdown: None,
            hover_x_norm: Some(0.60),
            box_select_drag: None,
            pending_close_source: None,

            clean_target_source_idx: 0,
            clean_target_cols: Vec::new(),
            clean_op_kind: CleanOpKind::RollingFilter,
            clean_bounds_action: BoundsAction::SetNull,
            clean_rolling_kind: RollingKind::Mean,
            clean_window_unit: WindowUnit::Points,
            clean_rolling_new_col: false,
            clean_outlier_method: OutlierMethod::Sigma3,
            clean_derived_kind: DerivedBuilderKind::Integral,

            temp_comp_use_manual: false,
            temp_comp_mode: TempCompMode::FitCoefficients,
            temp_comp_degree: PolyDegree::Linear,
            temp_col_key: None,
            signal_col_key: None,

            cum_test_key: None,
            cum_ref_use_manual: false,
            cum_ref_key: None,
            cum_unit_choice: CumUnitChoice::PerHour,
            cum_ignore_negative: true,
            cum_calibration: None,

            corr_method: CorrelationMethod::Pearson,
            corr_selected_keys: Vec::new(),

            dev_test_key: None,
            dev_ref_key: None,

            selected_preset_id: None,
            selected_plugin_idx: 0,
            calc_steps: Vec::new(),
            last_calc_result: None,
            last_error: None,
            status_message: None,
            pre_drag_x2_offset: None,
            table_source_idx: 0,
            table_page_start: 0,
            cached_table_page: None,
            import_modal: None,
            last_render_ms: 0.4,
            ipc_connected: false,
        };

        if !initial_files.is_empty() {
            for file in initial_files {
                if let Err(e) = state.quick_import_path(file) {
                    state.last_error = Some(format!("导入 {} 失败: {e}", file.display()));
                }
            }
        }

        if state.loaded.is_empty() {
            let _ = state.load_builtin_demo_session();
        }

        state.sync_calc_defaults();
        state.reset_viewport();
        state
    }

    /// Generate & load a real Parquet-backed demo session (`0903.xlsx` + `对照采集表`).
    pub fn load_builtin_demo_session(&mut self) -> Result<()> {
        self.paths.ensure_dirs()?;
        let demo_a_pq = self.paths.raw_dir.join("demo_0903.parquet");
        let demo_b_pq = self.paths.raw_dir.join("demo_ref_flow.parquet");

        let n = 6731usize;
        let t0_ms: i64 = 1_797_495_241_000;
        let dt_ms: i64 = 1000;

        if !demo_a_pq.exists() {
            let mut ts = Vec::with_capacity(n);
            let mut density = Vec::with_capacity(n);
            let mut base_signal = Vec::with_capacity(n);
            let mut cap_dc = Vec::with_capacity(n);
            let mut cond_dc = Vec::with_capacity(n);
            let mut proc_temp = Vec::with_capacity(n);
            let mut core_temp = Vec::with_capacity(n);

            for i in 0..n {
                let frac = i as f64 / (n - 1) as f64;
                ts.push(t0_ms + (i as i64) * dt_ms);
                let env = (frac * std::f64::consts::PI * 1.1).sin() * 2.2;
                let peaks = (-((frac - 0.34) / 0.045).powi(2)).exp() * 2.8
                    + (-((frac - 0.49) / 0.040).powi(2)).exp() * 3.6
                    + (-((frac - 0.60) / 0.050).powi(2)).exp() * 4.1
                    + (-((frac - 0.76) / 0.045).powi(2)).exp() * 4.4;
                let noise = (i as f64 * 0.17).sin() * 0.12 + (i as f64 * 0.43).cos() * 0.07;
                let d_val = if i % 600 == 17 {
                    5.605e-45
                } else {
                    (0.6 + env + peaks + noise).max(0.0)
                };
                let ct = 46.1
                    + frac * 2.1
                    + (frac * std::f64::consts::PI).sin() * 0.18
                    + (i as f64 * 0.11).sin() * 0.03;
                let bs = 0.03812 * ct - 1.75402
                    + env * 0.015
                    + peaks * 0.012
                    + (i as f64 * 0.23).sin() * 0.004;
                let pt = if i == 1240 || i == 1241 {
                    -273.15
                } else {
                    26.5 + frac * 1.4
                };
                density.push(d_val);
                base_signal.push(bs);
                cap_dc.push(12.4 + bs * 8.0);
                cond_dc.push(0.45 + d_val * 0.03);
                proc_temp.push(pt);
                core_temp.push(ct);
            }

            write_derived_parquet(
                &demo_a_pq,
                &ts,
                &[
                    ("Density (kg/m3)", &density),
                    ("Base Signal (fF)", &base_signal),
                    ("Capacitance DC (fF)", &cap_dc),
                    ("Conductance DC (nS)", &cond_dc),
                    ("Process Temp (°C)", &proc_temp),
                    ("Core Temp (°C)", &core_temp),
                ],
            )?;
        }

        if !demo_b_pq.exists() {
            let nb = n / 2;
            let mut ts_b = Vec::with_capacity(nb);
            let mut ref_flow = Vec::with_capacity(nb);
            let mut cum_weight = Vec::with_capacity(nb);
            let mut amb_temp = Vec::with_capacity(nb);
            let mut total_kg = 0.0;

            for j in 0..nb {
                let i = j * 2;
                let frac = i as f64 / (n - 1) as f64;
                ts_b.push(t0_ms + (i as i64) * dt_ms - 12_400);
                let env = (frac * std::f64::consts::PI * 1.1).sin() * 2.05;
                let peaks = (-((frac - 0.34) / 0.045).powi(2)).exp() * 2.65
                    + (-((frac - 0.49) / 0.040).powi(2)).exp() * 3.45
                    + (-((frac - 0.60) / 0.050).powi(2)).exp() * 3.92
                    + (-((frac - 0.76) / 0.045).powi(2)).exp() * 4.20;
                let noise = (j as f64 * 0.29).sin() * 0.10;
                let flow = (0.55 + env + peaks + noise).max(0.0);
                total_kg += flow * (2.0 / 3600.0);
                ref_flow.push(flow);
                cum_weight.push(total_kg);
                amb_temp.push(22.4 + frac * 0.9);
            }

            write_derived_parquet(
                &demo_b_pq,
                &ts_b,
                &[
                    ("对照流量 (kg/h)", &ref_flow),
                    ("称重累计 (kg)", &cum_weight),
                    ("环境温度 (°C)", &amb_temp),
                ],
            )?;
        }

        let opts_a = IngestOptions {
            path: demo_a_pq.clone(),
            display_name: Some("数据源 A · 0903.xlsx".into()),
            ..Default::default()
        };
        let opts_b = IngestOptions {
            path: demo_b_pq.clone(),
            display_name: Some("数据源 B · 对照采集表".into()),
            ..Default::default()
        };

        let mut meta_a = myplot_ingest::parquet_importer::try_mount_direct(&opts_a, "demo_0903")?;
        let meta_b = myplot_ingest::parquet_importer::try_mount_direct(&opts_b, "demo_ref_flow")?;

        for c in &mut meta_a.columns {
            if c.col_id.contains("Process Temp") {
                c.has_anomaly_hint = true;
            }
            if c.col_id.contains("Density") {
                c.subnormal_count = 12;
            }
        }

        let cleaning_a = CleaningPipeline {
            steps: vec![
                CleaningStep {
                    id: "subnormal_zero".into(),
                    enabled: true,
                    label: "[全部列] 极小浮点归零 (|v| < 1e-12)".into(),
                    op: CleaningOp::SubnormalToZero {
                        threshold: 1e-12,
                        columns: vec![],
                    },
                },
                CleaningStep {
                    id: "ptemp_guard".into(),
                    enabled: true,
                    label: "[Process Temp] 上下界置空 [-200, 300]".into(),
                    op: CleaningOp::BoundsFilter {
                        column: "Process Temp (°C)".into(),
                        min: Some(-200.0),
                        max: Some(300.0),
                        action: BoundsAction::SetNull,
                    },
                },
            ],
        };

        let clean_out = apply_cleaning_pipeline(
            &self.paths,
            &meta_a.fingerprint,
            &meta_a.raw_parquet_path,
            meta_a.median_dt_ms,
            &cleaning_a,
        )?;

        let mut vis_a = BTreeMap::new();
        vis_a.insert(
            "Density (kg/m3)".into(),
            SeriesDisplayConfig {
                visible: true,
                y_axis: YAxisSlot::Y1,
                color_hex: "#4C8DFF".into(),
                dashed: false,
            },
        );
        vis_a.insert(
            "Base Signal (fF)".into(),
            SeriesDisplayConfig {
                visible: false,
                y_axis: YAxisSlot::Y1,
                color_hex: "#10B981".into(),
                dashed: false,
            },
        );
        vis_a.insert(
            "Core Temp (°C)".into(),
            SeriesDisplayConfig {
                visible: true,
                y_axis: YAxisSlot::Y2,
                color_hex: "#F59E0B".into(),
                dashed: false,
            },
        );
        vis_a.insert(
            "Process Temp (°C)".into(),
            SeriesDisplayConfig {
                visible: false,
                y_axis: YAxisSlot::Y2,
                color_hex: "#F43F5E".into(),
                dashed: false,
            },
        );

        let mut vis_b = BTreeMap::new();
        vis_b.insert(
            "对照流量 (kg/h)".into(),
            SeriesDisplayConfig {
                visible: true,
                y_axis: YAxisSlot::Y1,
                color_hex: "#FBBF24".into(),
                dashed: true,
            },
        );
        vis_b.insert(
            "称重累计 (kg)".into(),
            SeriesDisplayConfig {
                visible: false,
                y_axis: YAxisSlot::Y2,
                color_hex: "#A855F7".into(),
                dashed: false,
            },
        );

        let sid_a = meta_a.source_id.clone();
        let sid_b = meta_b.source_id.clone();

        self.session.project_name = "0903.xlsx".into();
        self.session.x1_baseline_source = Some(sid_a.clone());
        self.session.x2_active_source = Some(sid_b.clone());
        self.session.x2_locked = false;

        self.session.sources = vec![
            SourceSessionEntry {
                source_id: sid_a.clone(),
                display_name: meta_a.display_name.clone(),
                ingest: opts_a,
                raw_fingerprint: meta_a.fingerprint.clone(),
                offset_ms: 0,
                axis_role: XAxisRole::X1Baseline,
                cleaning: cleaning_a,
                visible_columns: vis_a,
                unit_overrides: BTreeMap::new(),
            },
            SourceSessionEntry {
                source_id: sid_b.clone(),
                display_name: meta_b.display_name.clone(),
                ingest: opts_b,
                raw_fingerprint: meta_b.fingerprint.clone(),
                offset_ms: 12_400,
                axis_role: XAxisRole::X2Active,
                cleaning: CleaningPipeline::default(),
                visible_columns: vis_b,
                unit_overrides: BTreeMap::new(),
            },
        ];

        self.loaded = vec![
            LoadedSource {
                meta: meta_a,
                active_parquet: clean_out.cleaned_parquet_path,
                cleaned_columns: clean_out.affected_columns.into_iter().collect(),
                expanded: true,
            },
            LoadedSource {
                meta: meta_b,
                active_parquet: demo_b_pq,
                cleaned_columns: HashSet::new(),
                expanded: true,
            },
        ];

        self.selected_curve = Some(SelectedCurve {
            key: SeriesKey::source(sid_a, "Density (kg/m3)"),
            y_axis: YAxisSlot::Y1,
        });

        Ok(())
    }

    /// Close / remove a single imported data source by index and free its cached columns.
    pub fn close_source(&mut self, source_idx: usize) {
        if source_idx >= self.session.sources.len() || source_idx >= self.loaded.len() {
            return;
        }
        let removed_entry = self.session.sources.remove(source_idx);
        let removed_loaded = self.loaded.remove(source_idx);
        let sid = removed_entry.source_id;

        // Free LRU memory for the closed source immediately
        self.cache.invalidate_file(&removed_loaded.active_parquet);
        self.cache
            .invalidate_file(&removed_loaded.meta.raw_parquet_path);

        // Clear selected curve if it belonged to this source
        if self
            .selected_curve
            .as_ref()
            .and_then(|s| s.key.source_id())
            == Some(&sid)
        {
            self.selected_curve = None;
        }

        // Reassign X1 / X2 cleanly to remaining sources
        if self.session.x1_baseline_source.as_ref() == Some(&sid) {
            self.session.x1_baseline_source = self
                .session
                .sources
                .first()
                .map(|s| s.source_id.clone());
            if let Some(first) = self.session.sources.first_mut() {
                first.offset_ms = 0;
                first.axis_role = XAxisRole::X1Baseline;
            }
        }
        if self.session.x2_active_source.as_ref() == Some(&sid) {
            let x1 = self.session.x1_baseline_source.clone();
            self.session.x2_active_source = self
                .session
                .sources
                .iter()
                .find(|s| Some(&s.source_id) != x1.as_ref())
                .map(|s| s.source_id.clone());
        }

        // Remove derived layers that depended on this closed source
        self.session
            .derived_layers
            .retain(|l| !l.source_offsets_snapshot.contains_key(&sid.0));

        // Update project name & clamp indices
        self.session.project_name = self
            .session
            .sources
            .first()
            .map(|s| s.display_name.clone())
            .unwrap_or_else(|| "未导入数据源".into());

        let max_idx = self.session.sources.len().saturating_sub(1);
        self.table_source_idx = self.table_source_idx.min(max_idx);
        self.clean_target_source_idx = self.clean_target_source_idx.min(max_idx);
        self.clean_target_cols.clear();
        self.pending_close_source = None;
        self.cached_table_page = None;
        self.open_dropdown = None;

        // Prune calc keys pointing to the closed source
        let keep_key = |k: &Option<SeriesKey>| match k {
            Some(sk) => sk.source_id() != Some(&sid),
            None => true,
        };
        if !keep_key(&self.temp_col_key) {
            self.temp_col_key = None;
        }
        if !keep_key(&self.signal_col_key) {
            self.signal_col_key = None;
        }
        if !keep_key(&self.cum_test_key) {
            self.cum_test_key = None;
        }
        if !keep_key(&self.cum_ref_key) {
            self.cum_ref_key = None;
        }
        if !keep_key(&self.dev_test_key) {
            self.dev_test_key = None;
        }
        if !keep_key(&self.dev_ref_key) {
            self.dev_ref_key = None;
        }
        self.corr_selected_keys
            .retain(|k| k.source_id() != Some(&sid));

        self.status_message = Some(format!("已关闭数据源「{}」", removed_entry.display_name));
        self.sync_calc_defaults();
        self.reset_viewport();
    }

    /// Open 50-row pre-inspection modal for any dropped or picked file.
    pub fn open_import_preview(&mut self, path: &Path, sheet_name: Option<&str>) {
        match self.registry.preview(path, sheet_name) {
            Ok(preview) => {
                self.import_modal = Some(ImportPreviewState {
                    selected_sheet: preview.selected_sheet.clone(),
                    header_row: preview.detected_header_row,
                    time_col: preview.detected_time_col,
                    preview,
                });
            }
            Err(e) => {
                self.last_error = Some(format!("预检文件失败: {e}"));
            }
        }
    }

    /// Confirm the import preview modal and stream into Parquet cache.
    pub fn confirm_import_modal(&mut self) -> Result<()> {
        let Some(modal) = self.import_modal.take() else {
            return Ok(());
        };
        let opts = IngestOptions {
            path: modal.preview.path,
            sheet_name: modal.selected_sheet,
            header_row: modal.header_row,
            time_col: modal.time_col,
            delimiter: modal.preview.detected_delimiter,
            ..Default::default()
        };
        self.ingest_with_options(opts)
    }

    /// Fast one-shot import using auto-detected header & time column.
    pub fn quick_import_path(&mut self, path: &Path) -> Result<()> {
        let preview = self.registry.preview(path, None)?;
        let opts = IngestOptions {
            path: path.to_path_buf(),
            sheet_name: preview.selected_sheet,
            header_row: preview.detected_header_row,
            time_col: preview.detected_time_col,
            delimiter: preview.detected_delimiter,
            ..Default::default()
        };
        self.ingest_with_options(opts)
    }

    pub fn ingest_with_options(&mut self, opts: IngestOptions) -> Result<()> {
        let outcome = self.registry.ingest_cached(&self.paths, &opts, None)?;
        let meta = outcome.meta;

        // Replace built-in demo when user imports their first real table
        if !self.loaded.is_empty()
            && self
                .loaded
                .iter()
                .all(|s| s.meta.fingerprint.starts_with("demo_"))
        {
            self.loaded.clear();
            self.session.sources.clear();
            self.session.derived_layers.clear();
            self.session.x1_baseline_source = None;
            self.session.x2_active_source = None;
            self.selected_curve = None;
            self.last_calc_result = None;
        }

        let source_id = meta.source_id.clone();

        // IMPORTANT (User Feedback #2):
        // Do NOT auto-load or auto-check all columns on import!
        // Keep all columns unchecked (`visible: false`) until the user explicitly checks
        // the parameters they want in the sidebar list.
        let mut vis = BTreeMap::new();
        for (i, col) in meta.columns.iter().enumerate() {
            let color =
                SERIES_COLORS[(self.loaded.len() * 3 + i) % SERIES_COLORS.len()].to_string();
            vis.insert(
                col.col_id.clone(),
                SeriesDisplayConfig {
                    visible: false,
                    y_axis: YAxisSlot::Y1,
                    color_hex: color,
                    dashed: !self.loaded.is_empty(),
                },
            );
        }

        let role = if self.session.x1_baseline_source.is_none() {
            self.session.x1_baseline_source = Some(source_id.clone());
            self.session.project_name = meta.display_name.clone();
            XAxisRole::X1Baseline
        } else if self.session.x2_active_source.is_none() {
            self.session.x2_active_source = Some(source_id.clone());
            XAxisRole::X2Active
        } else {
            XAxisRole::Inactive
        };

        // Start with clean empty pipeline (non-destructive; user explicitly configures per-column steps)
        let cleaning = CleaningPipeline::default();

        self.session.sources.push(SourceSessionEntry {
            source_id: source_id.clone(),
            display_name: meta.display_name.clone(),
            ingest: opts,
            raw_fingerprint: meta.fingerprint.clone(),
            offset_ms: 0,
            axis_role: role,
            cleaning,
            visible_columns: vis,
            unit_overrides: BTreeMap::new(),
        });
        self.loaded.push(LoadedSource {
            meta: meta.clone(),
            active_parquet: meta.raw_parquet_path.clone(),
            cleaned_columns: HashSet::new(),
            expanded: true,
        });

        self.clean_target_source_idx = self.loaded.len().saturating_sub(1);
        self.clean_target_cols.clear();
        self.pending_close_source = None;
        self.cached_table_page = None;
        self.status_message = Some(format!(
            "已导入 {} ({} 行, {} 列{}) — 请在左侧勾选需要加载的参数",
            meta.display_name,
            meta.row_count,
            meta.columns.len(),
            if outcome.cache_hit { " · 缓存秒开" } else { "" }
        ));
        self.sync_calc_defaults();
        self.reset_viewport();
        Ok(())
    }

    /// Return ONLY the currently checked/visible curves (both source columns and visible derived layers).
    pub fn checked_curves(&self) -> Vec<CheckedCurveEntry> {
        let mut out = Vec::new();
        for (src_idx, (entry, loaded)) in
            self.session.sources.iter().zip(self.loaded.iter()).enumerate()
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
                        out.push(CheckedCurveEntry {
                            key: SeriesKey::source(entry.source_id.clone(), col.col_id.clone()),
                            label: format!("{prefix} · {}", col.display_name),
                            short_name: col.display_name.clone(),
                            unit,
                            y_axis: cfg.y_axis,
                            color_hex: cfg.color_hex.clone(),
                        });
                    }
                }
            }
        }
        for layer in &self.session.derived_layers {
            if layer.visible {
                out.push(CheckedCurveEntry {
                    key: SeriesKey::derived(layer.run_id.clone(), layer.col_id.clone()),
                    label: layer.display_name.clone(),
                    short_name: layer.display_name.clone(),
                    unit: layer.unit.clone(),
                    y_axis: layer.y_axis,
                    color_hex: layer.color_hex.clone(),
                });
            }
        }
        out
    }

    /// Assign a curve to Y1 or Y2 WITHOUT resetting existing zoomed axes unless the target axis was empty!
    pub fn set_series_y_axis(&mut self, key: &SeriesKey, slot: YAxisSlot) {
        let target_was_empty = !self.checked_curves().iter().any(|c| c.y_axis == slot);
        match key {
            SeriesKey::SourceColumn { source_id, col_id } => {
                if let Some(ent) = self
                    .session
                    .sources
                    .iter_mut()
                    .find(|s| &s.source_id == source_id)
                {
                    if let Some(cfg) = ent.visible_columns.get_mut(col_id) {
                        cfg.y_axis = slot;
                    }
                }
            }
            SeriesKey::Derived { run_id, col_id } => {
                if let Some(layer) = self
                    .session
                    .derived_layers
                    .iter_mut()
                    .find(|l| &l.run_id == run_id && &l.col_id == col_id)
                {
                    layer.y_axis = slot;
                }
            }
        }
        if let Some(sc) = self.selected_curve.as_mut() {
            if &sc.key == key {
                sc.y_axis = slot;
            }
        }
        if target_was_empty {
            self.auto_scale_single_y(slot);
        }
    }

    /// Auto-scale ONLY one Y axis (`Y1` or `Y2`) without disturbing the other axis or X zoom!
    pub fn auto_scale_single_y(&mut self, target_slot: YAxisSlot) {
        let mut loaded_series = Vec::new();
        let source_pairs: Vec<(PathBuf, String, i64)> = self
            .session
            .sources
            .iter()
            .zip(self.loaded.iter())
            .flat_map(|(entry, loaded)| {
                entry.visible_columns.iter().filter_map(move |(cid, cfg)| {
                    if cfg.visible && cfg.y_axis == target_slot {
                        Some((loaded.active_parquet.clone(), cid.clone(), entry.offset_ms))
                    } else {
                        None
                    }
                })
            })
            .collect();

        for (pq, cid, offset_ms) in source_pairs {
            if let (Ok(ts), Ok(vs)) = (
                self.cache.get_timestamps(&pq),
                self.cache.get_column(&pq, &cid),
            ) {
                loaded_series.push((ts, vs, offset_ms));
            }
        }

        let derived_pairs: Vec<(PathBuf, String)> = self
            .session
            .derived_layers
            .iter()
            .filter(|l| l.visible && l.y_axis == target_slot)
            .map(|l| (l.parquet_path.clone(), l.col_id.clone()))
            .collect();
        for (pq, cid) in derived_pairs {
            if let (Ok(ts), Ok(vs)) = (
                self.cache.get_timestamps(&pq),
                self.cache.get_column(&pq, &cid),
            ) {
                loaded_series.push((ts, vs, 0));
            }
        }

        if !loaded_series.is_empty() {
            let refs: Vec<(&[i64], &[f64], i64)> = loaded_series
                .iter()
                .map(|(t, v, o)| (t.as_ref(), v.as_ref(), *o))
                .collect();
            let cfg = match target_slot {
                YAxisSlot::Y1 => &self.session.y1_axis,
                YAxisSlot::Y2 => &self.session.y2_axis,
            };
            let range = compute_auto_range(
                &refs,
                self.viewport.x_start_ms,
                self.viewport.x_end_ms,
                cfg,
            );
            *self.viewport.y_range_mut(target_slot) = range;
        }
    }

    /// Dynamic axis summary label for Y1 or Y2 gutter (never hardcoded!).
    pub fn axis_header_summary(&self, slot: YAxisSlot) -> (String, String, bool) {
        let checked = self.checked_curves();
        let bound: Vec<&CheckedCurveEntry> =
            checked.iter().filter(|c| c.y_axis == slot).collect();
        if bound.is_empty() {
            return (format!("{} ▾", slot.label()), "未分配".into(), false);
        }
        let mut units: Vec<String> = Vec::new();
        for b in &bound {
            if let Some(u) = &b.unit {
                if !units.contains(u) {
                    units.push(u.clone());
                }
            }
        }
        let sub = if !units.is_empty() {
            units.join(" / ")
        } else if bound.len() == 1 {
            bound[0].short_name.clone()
        } else {
            format!("{} 项", bound.len())
        };
        (format!("{} ({}) ▾", slot.label(), bound.len()), sub, true)
    }

    /// Build `SourceContext` for calculation & plugin execution.
    pub fn build_source_context(&self) -> SourceContext {
        let mut ctx = SourceContext::default();
        for (entry, loaded) in self.session.sources.iter().zip(self.loaded.iter()) {
            ctx.sources.insert(
                entry.source_id.clone(),
                SourceRuntimeInfo {
                    display_name: entry.display_name.clone(),
                    active_parquet: loaded.active_parquet.clone(),
                    offset_ms: entry.offset_ms,
                    median_dt_ms: loaded.meta.median_dt_ms,
                },
            );
        }
        for layer in &self.session.derived_layers {
            ctx.derived_parquets
                .insert(layer.run_id.clone(), layer.parquet_path.clone());
        }
        ctx
    }

    /// Re-run Polars cleaning pipeline for a source without modifying raw Parquet.
    pub fn reapply_cleaning(&mut self, source_idx: usize) -> Result<()> {
        let Some(entry) = self.session.sources.get(source_idx) else {
            return Ok(());
        };
        let Some(loaded) = self.loaded.get_mut(source_idx) else {
            return Ok(());
        };
        let old_path = loaded.active_parquet.clone();
        if entry.cleaning.enabled_count() == 0 {
            loaded.active_parquet = loaded.meta.raw_parquet_path.clone();
            loaded.cleaned_columns.clear();
        } else {
            let out = apply_cleaning_pipeline(
                &self.paths,
                &loaded.meta.fingerprint,
                &loaded.meta.raw_parquet_path,
                loaded.meta.median_dt_ms,
                &entry.cleaning,
            )?;
            loaded.active_parquet = out.cleaned_parquet_path;
            loaded.cleaned_columns = out.affected_columns.into_iter().collect();

            // Register any newly derived columns from cleaning steps into metadata so they show in sidebar
            for step in &entry.cleaning.steps {
                if !step.enabled {
                    continue;
                }
                let new_col = match &step.op {
                    CleaningOp::RollingFilter {
                        output_col: Some(c),
                        ..
                    }
                    | CleaningOp::DerivedArithmetic { output_col: c, .. }
                    | CleaningOp::DerivedDiff { output_col: c, .. }
                    | CleaningOp::DerivedIntegral { output_col: c, .. } => Some(c.clone()),
                    _ => None,
                };
                if let Some(col_name) = new_col {
                    if !loaded.meta.columns.iter().any(|c| c.col_id == col_name) {
                        let (dn, unit) = parse_name_and_unit(&col_name);
                        loaded.meta.columns.push(ColumnMeta {
                            col_id: col_name.clone(),
                            display_name: dn,
                            unit: unit.clone(),
                            normalized_key: normalize_col_name(&col_name),
                            unit_group: unit.unwrap_or_else(|| "默认".into()),
                            valid_count: out.row_count,
                            null_count: 0,
                            subnormal_count: 0,
                            min: None,
                            max: None,
                            has_anomaly_hint: false,
                        });
                    }
                }
            }
        }
        self.cache.invalidate_file(&old_path);
        self.cached_table_page = None;
        self.auto_scale_y();
        Ok(())
    }

    /// Adjust X2 active source offset (only allowed when unlocked) and mark dependent derived layers stale.
    pub fn adjust_x2_offset_ms(&mut self, delta_ms: i64) {
        if self.session.x2_locked {
            return;
        }
        let Some(x2_id) = self.session.x2_active_source.clone() else {
            return;
        };
        if let Some(entry) = self
            .session
            .sources
            .iter_mut()
            .find(|s| s.source_id == x2_id)
        {
            if self.pre_drag_x2_offset.is_none()
                && self
                    .session
                    .derived_layers
                    .iter()
                    .any(|l| l.source_offsets_snapshot.contains_key(&x2_id.0))
            {
                self.pre_drag_x2_offset = Some((x2_id.clone(), entry.offset_ms));
            }
            entry.offset_ms = entry.offset_ms.saturating_add(delta_ms);
            self.refresh_stale_derived_flags();
        }
    }

    /// One-click "起点对齐到 X1": instantly brings cross-day datasets into the same viewport.
    pub fn align_x2_start_to_x1(&mut self) {
        if self.session.x2_locked {
            return;
        }
        let (Some(x1_id), Some(x2_id)) = (
            self.session.x1_baseline_source.clone(),
            self.session.x2_active_source.clone(),
        ) else {
            return;
        };
        let x1_min = self
            .loaded
            .iter()
            .find(|l| l.meta.source_id == x1_id)
            .map(|l| l.meta.t_min_ms);
        let x2_min = self
            .loaded
            .iter()
            .find(|l| l.meta.source_id == x2_id)
            .map(|l| l.meta.t_min_ms);
        if let (Some(t1), Some(t2)) = (x1_min, x2_min) {
            let new_offset = compute_start_align_offset_ms(t1, t2);
            if let Some(entry) = self
                .session
                .sources
                .iter_mut()
                .find(|s| s.source_id == x2_id)
            {
                entry.offset_ms = new_offset;
                self.refresh_stale_derived_flags();
                self.status_message = Some(format!(
                    "已将 X2 起点对齐至 X1 (偏移 {})",
                    myplot_viewport::format_offset_ms(new_offset)
                ));
            }
        }
    }

    pub fn restore_pre_drag_x2_offset(&mut self) {
        if let Some((sid, old_offset)) = self.pre_drag_x2_offset.take() {
            if let Some(entry) = self
                .session
                .sources
                .iter_mut()
                .find(|s| s.source_id == sid)
            {
                entry.offset_ms = old_offset;
                self.refresh_stale_derived_flags();
            }
        }
    }

    pub fn refresh_stale_derived_flags(&mut self) {
        let current_offsets: BTreeMap<String, i64> = self
            .session
            .sources
            .iter()
            .map(|s| (s.source_id.0.clone(), s.offset_ms))
            .collect();
        for layer in &mut self.session.derived_layers {
            layer.stale = layer.source_offsets_snapshot.iter().any(|(sid, &snap_off)| {
                current_offsets.get(sid).copied().unwrap_or(0) != snap_off
            });
        }
    }

    pub fn has_stale_derived_layers(&self) -> bool {
        self.session.derived_layers.iter().any(|l| l.stale)
    }

    /// List all selectable `(SeriesKey, display_label)` pairs across all loaded sources
    /// PLUS derived layers from previous analysis steps so calculations can be chained step-by-step!
    pub fn all_series_choices(&self) -> Vec<(SeriesKey, String)> {
        let mut out = Vec::new();
        for (idx, (entry, loaded)) in self
            .session
            .sources
            .iter()
            .zip(self.loaded.iter())
            .enumerate()
        {
            let prefix = (b'A' + (idx as u8 % 26)) as char;
            for col in &loaded.meta.columns {
                let lbl = match &col.unit {
                    Some(u) => format!("{prefix} · {} ({u})", col.display_name),
                    None => format!("{prefix} · {}", col.display_name),
                };
                out.push((
                    SeriesKey::source(entry.source_id.clone(), col.col_id.clone()),
                    lbl,
                ));
            }
        }
        for layer in &self.session.derived_layers {
            out.push((
                SeriesKey::derived(layer.run_id.clone(), layer.col_id.clone()),
                format!("[派生] {}", layer.display_name),
            ));
        }
        out
    }

    pub fn label_for_key(&self, key: Option<&SeriesKey>) -> String {
        let Some(k) = key else {
            return "请选择参数列...".into();
        };
        for (cand, lbl) in self.all_series_choices() {
            if &cand == k {
                return lbl;
            }
        }
        k.col_id().to_string()
    }

    pub fn sync_calc_defaults(&mut self) {
        let choices = self.all_series_choices();
        if choices.is_empty() {
            return;
        }
        let metas: Vec<SourceMeta> = self.loaded.iter().map(|l| l.meta.clone()).collect();
        let resolve = |hint: &str| -> Option<SeriesKey> {
            match_column_hint(&metas, hint)
                .map(|(si, cid)| SeriesKey::source(self.loaded[si].meta.source_id.clone(), cid))
        };

        if self.temp_col_key.is_none() {
            self.temp_col_key =
                resolve("Core Temp").or_else(|| choices.first().map(|(k, _)| k.clone()));
        }
        if self.signal_col_key.is_none() {
            self.signal_col_key = resolve("Base Signal")
                .or_else(|| choices.get(1).or(choices.first()).map(|(k, _)| k.clone()));
        }
        if self.dev_test_key.is_none() {
            self.dev_test_key =
                resolve("Density").or_else(|| choices.first().map(|(k, _)| k.clone()));
        }
        if self.dev_ref_key.is_none() {
            self.dev_ref_key = resolve("对照流量")
                .or_else(|| choices.get(1).or(choices.first()).map(|(k, _)| k.clone()));
        }
        if self.cum_test_key.is_none() {
            self.cum_test_key = self.dev_test_key.clone();
        }
        if self.cum_ref_key.is_none() {
            self.cum_ref_key = self.dev_ref_key.clone();
        }
        if self.corr_selected_keys.is_empty() {
            let vis: Vec<SeriesKey> = self
                .checked_curves()
                .into_iter()
                .filter(|c| c.key.source_id().is_some())
                .map(|c| c.key)
                .collect();
            if vis.len() >= 2 {
                self.corr_selected_keys = vis;
            } else {
                self.corr_selected_keys = choices.iter().take(3).map(|(k, _)| k.clone()).collect();
            }
        }
    }

    /// Check if two selected keys come from different sources while X2 is still unlocked.
    pub fn needs_x2_lock_for_keys(&self, keys: &[Option<&SeriesKey>]) -> bool {
        if self.session.x2_locked || self.session.sources.len() < 2 {
            return false;
        }
        let mut sids: HashSet<&SourceId> = HashSet::new();
        for k in keys.iter().flatten() {
            if let Some(sid) = k.source_id() {
                sids.insert(sid);
            }
        }
        sids.len() >= 2
    }

    /// Execute a built-in calculation using explicit user-configured parameters.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_calc_with_params(
        &mut self,
        known_k2: f64,
        known_k1: f64,
        known_d: f64,
        ref_temp_opt: Option<f64>,
        manual_pairs_text: &str,
        deadzone_eps: f64,
        tolerance_pct: f64,
    ) {
        self.last_error = None;
        if self.loaded.is_empty() {
            self.last_error = Some("请先导入至少一个数据源".into());
            return;
        }
        let ctx = self.build_source_context();

        let res = match self.calc_tab {
            CalcTab::TempComp => {
                let (temp_input, signal_input) = if self.temp_comp_use_manual {
                    match parse_manual_pairs(manual_pairs_text) {
                        Ok(pts) => (
                            CalcInput::Manual {
                                label: "手动温度 a".into(),
                                points: pts,
                            },
                            CalcInput::Manual {
                                label: "手动信号 b".into(),
                                points: vec![],
                            },
                        ),
                        Err(e) => {
                            self.last_error = Some(e.to_string());
                            return;
                        }
                    }
                } else {
                    let Some(tk) = self.temp_col_key.clone() else {
                        self.last_error = Some("请先选择温度/自变量列 a".into());
                        return;
                    };
                    let Some(sk) = self.signal_col_key.clone() else {
                        self.last_error = Some("请先选择待补偿信号列 b".into());
                        return;
                    };
                    let tl = self.label_for_key(Some(&tk));
                    let sl = self.label_for_key(Some(&sk));
                    (
                        CalcInput::Curve {
                            series: tk,
                            label: tl,
                        },
                        CalcInput::Curve {
                            series: sk,
                            label: sl,
                        },
                    )
                };

                let known_coeffs = match self.temp_comp_degree {
                    PolyDegree::Linear => vec![known_d, known_k1],
                    PolyDegree::Quadratic => vec![known_d, known_k1, known_k2],
                };

                execute_calc(
                    &self.paths,
                    &ctx,
                    &CalcRequest::TempComp(TempCompRequest {
                        mode: self.temp_comp_mode,
                        degree: self.temp_comp_degree,
                        temp_input,
                        signal_input,
                        ref_temp: ref_temp_opt,
                        known_coeffs,
                        work_window: self.session.work_window,
                    }),
                )
            }
            CalcTab::CumCompare => {
                let Some(test_k) = self.cum_test_key.clone() else {
                    self.last_error = Some("请先选择待测参数列".into());
                    return;
                };
                let ref_series = if self.cum_ref_use_manual {
                    None
                } else {
                    self.cum_ref_key.clone()
                };
                if !self.cum_ref_use_manual && ref_series.is_none() {
                    self.last_error = Some("请选择参考曲线列，或切换到「手动称重」模式".into());
                    return;
                }
                let segments = if !self.session.segments.is_empty() {
                    self.session.segments.clone()
                } else if !self.cum_ref_use_manual {
                    // Use explicit work_window (or current viewport if user hasn't box-selected yet)
                    let w = self.session.work_window.unwrap_or(TimeWindow {
                        t_start_ms: self.viewport.x_start_ms,
                        t_end_ms: self.viewport.x_end_ms,
                    });
                    vec![ManualSegment {
                        id: "seg_win".into(),
                        name: "当前区间".into(),
                        t_start_ms: w.t_start_ms,
                        t_end_ms: w.t_end_ms,
                        manual_ref_value: None,
                    }]
                } else {
                    self.last_error = Some(
                        "手动称重模式下，请先用「框选工作区间」框选时间段，填入实测称重值后点击「+ 添加分段」"
                            .into(),
                    );
                    return;
                };

                execute_calc(
                    &self.paths,
                    &ctx,
                    &CalcRequest::CumCompare(CumCompareRequest {
                        test_series: test_k,
                        measure_mode: self.cum_unit_choice.measure_mode(),
                        time_divisor_secs: self.cum_unit_choice.divisor_secs(),
                        ignore_negative: self.cum_ignore_negative,
                        ref_series,
                        ref_measure_mode: self.cum_unit_choice.measure_mode(),
                        ref_time_divisor_secs: self.cum_unit_choice.divisor_secs(),
                        segments,
                        calibration_fit: self.cum_calibration,
                    }),
                )
            }
            CalcTab::Correlation => {
                if self.corr_selected_keys.len() < 2 {
                    self.last_error = Some("请至少勾选 2 个参数列以计算相关性矩阵".into());
                    return;
                }
                execute_calc(
                    &self.paths,
                    &ctx,
                    &CalcRequest::Correlation(CorrelationRequest {
                        series_list: self.corr_selected_keys.clone(),
                        method: self.corr_method,
                        work_window: self.session.work_window,
                    }),
                )
            }
            CalcTab::Deviation => {
                let Some(tk) = self.dev_test_key.clone() else {
                    self.last_error = Some("请先选择待测参数列".into());
                    return;
                };
                let Some(rk) = self.dev_ref_key.clone() else {
                    self.last_error = Some("请先选择参考参数列".into());
                    return;
                };
                execute_calc(
                    &self.paths,
                    &ctx,
                    &CalcRequest::Deviation(DeviationRequest {
                        test_series: tk,
                        ref_series: rk,
                        deadzone_eps: deadzone_eps.max(0.0),
                        tolerance_pct: tolerance_pct.max(0.001),
                        work_window: self.session.work_window,
                    }),
                )
            }
            CalcTab::Plugin => {
                if let Some(plug) = self.plugins.get(self.selected_plugin_idx).cloned() {
                    run_external_plugin(
                        &self.paths,
                        &plug,
                        &ctx,
                        self.session.work_window,
                        serde_json::json!({}),
                    )
                } else {
                    Err(anyhow::anyhow!(
                        "未在 ~/.config/myplot/plugins/ 发现外部插件，可放置 manifest.json + run.py 免编译热挂"
                    ))
                }
            }
        };

        match res {
            Ok(calc_res) => {
                for layer in &calc_res.derived_layers {
                    self.session
                        .derived_layers
                        .retain(|l| l.display_name != layer.display_name);
                    self.session.derived_layers.push(layer.clone());
                }
                self.pre_drag_x2_offset = None;
                let step_no = self.calc_steps.len() + 1;
                // Collapse older step cards and expand the newest result cleanly
                for s in &mut self.calc_steps {
                    s.expanded = false;
                }
                self.calc_steps.push(CalcStepRecord {
                    step_no,
                    tab: self.calc_tab,
                    expanded: true,
                    result: calc_res.clone(),
                });
                self.status_message = Some(format!(
                    "步骤 #{step_no} · {} 完成 ({:.1} ms)",
                    calc_res.title, calc_res.elapsed_ms
                ));
                self.last_calc_result = Some(calc_res);
            }
            Err(e) => {
                self.last_error = Some(e.to_string());
            }
        }
    }

    /// Apply a preset matching the active calc tab, resolving normalized column hints and parameters.
    pub fn apply_preset_by_id(&mut self, preset_id: &str) -> Option<CalcPreset> {
        let preset = self
            .presets
            .presets
            .iter()
            .find(|pr| pr.id == preset_id)?
            .clone();
        self.selected_preset_id = Some(preset.id.clone());
        let metas: Vec<SourceMeta> = self.loaded.iter().map(|l| l.meta.clone()).collect();
        let resolve = |hint: &str| -> Option<SeriesKey> {
            match_column_hint(&metas, hint)
                .map(|(si, cid)| SeriesKey::source(self.loaded[si].meta.source_id.clone(), cid))
        };

        match preset.tab {
            CalcTab::TempComp => {
                if let Some(h) = preset.column_hints.get("temp") {
                    if let Some(k) = resolve(h) {
                        self.temp_col_key = Some(k);
                    }
                }
                if let Some(h) = preset.column_hints.get("signal") {
                    if let Some(k) = resolve(h) {
                        self.signal_col_key = Some(k);
                    }
                }
                if let Some(m) = preset.params.get("mode").and_then(|v| v.as_str()) {
                    self.temp_comp_mode = if m == "apply_known" {
                        TempCompMode::ApplyKnown
                    } else {
                        TempCompMode::FitCoefficients
                    };
                }
                if let Some(d) = preset.params.get("degree").and_then(|v| v.as_str()) {
                    self.temp_comp_degree = if d == "quadratic" {
                        PolyDegree::Quadratic
                    } else {
                        PolyDegree::Linear
                    };
                }
            }
            CalcTab::CumCompare => {
                if let Some(h) = preset.column_hints.get("test") {
                    if let Some(k) = resolve(h) {
                        self.cum_test_key = Some(k);
                    }
                }
                if let Some(h) = preset.column_hints.get("ref") {
                    if let Some(k) = resolve(h) {
                        self.cum_ref_key = Some(k);
                    }
                }
                if let Some(div) = preset
                    .params
                    .get("time_divisor_secs")
                    .and_then(|v| v.as_f64())
                {
                    self.cum_unit_choice = if (div - 3600.0).abs() < 1.0 {
                        CumUnitChoice::PerHour
                    } else if (div - 60.0).abs() < 1.0 {
                        CumUnitChoice::PerMinute
                    } else {
                        CumUnitChoice::PerSecond
                    };
                }
                if let Some(ign) = preset
                    .params
                    .get("ignore_negative")
                    .and_then(|v| v.as_bool())
                {
                    self.cum_ignore_negative = ign;
                }
            }
            CalcTab::Deviation => {
                if let Some(h) = preset.column_hints.get("test") {
                    if let Some(k) = resolve(h) {
                        self.dev_test_key = Some(k);
                    }
                }
                if let Some(h) = preset.column_hints.get("ref") {
                    if let Some(k) = resolve(h) {
                        self.dev_ref_key = Some(k);
                    }
                }
            }
            _ => {}
        }
        self.status_message = Some(format!("已套用预设「{}」", preset.name));
        Some(preset)
    }

    pub fn reset_viewport(&mut self) {
        let mut t_min = i64::MAX;
        let mut t_max = i64::MIN;
        for (entry, loaded) in self.session.sources.iter().zip(self.loaded.iter()) {
            if loaded.meta.row_count > 0 {
                t_min = t_min.min(loaded.meta.t_min_ms + entry.offset_ms);
                t_max = t_max.max(loaded.meta.t_max_ms + entry.offset_ms);
            }
        }
        if t_min < t_max {
            self.viewport.x_start_ms = t_min;
            self.viewport.x_end_ms = t_max;
        }
        self.auto_scale_y();
    }

    /// Compute auto-scale Y1 and Y2 ranges strictly from ONLY checked/visible curves.
    pub fn auto_scale_y(&mut self) {
        let mut y1_loaded = Vec::new();
        let mut y2_loaded = Vec::new();

        let source_pairs: Vec<(PathBuf, String, i64, YAxisSlot)> = self
            .session
            .sources
            .iter()
            .zip(self.loaded.iter())
            .flat_map(|(entry, loaded)| {
                entry.visible_columns.iter().filter_map(move |(cid, cfg)| {
                    if cfg.visible {
                        Some((
                            loaded.active_parquet.clone(),
                            cid.clone(),
                            entry.offset_ms,
                            cfg.y_axis,
                        ))
                    } else {
                        None
                    }
                })
            })
            .collect();

        for (pq, cid, offset_ms, slot) in source_pairs {
            if let (Ok(ts), Ok(vs)) = (
                self.cache.get_timestamps(&pq),
                self.cache.get_column(&pq, &cid),
            ) {
                match slot {
                    YAxisSlot::Y1 => y1_loaded.push((ts, vs, offset_ms)),
                    YAxisSlot::Y2 => y2_loaded.push((ts, vs, offset_ms)),
                }
            }
        }

        let derived_pairs: Vec<(PathBuf, String, YAxisSlot)> = self
            .session
            .derived_layers
            .iter()
            .filter(|l| l.visible)
            .map(|l| (l.parquet_path.clone(), l.col_id.clone(), l.y_axis))
            .collect();
        for (pq, cid, slot) in derived_pairs {
            if let (Ok(ts), Ok(vs)) = (
                self.cache.get_timestamps(&pq),
                self.cache.get_column(&pq, &cid),
            ) {
                match slot {
                    YAxisSlot::Y1 => y1_loaded.push((ts, vs, 0)),
                    YAxisSlot::Y2 => y2_loaded.push((ts, vs, 0)),
                }
            }
        }

        if !y1_loaded.is_empty() {
            let refs: Vec<(&[i64], &[f64], i64)> = y1_loaded
                .iter()
                .map(|(t, v, o)| (t.as_ref(), v.as_ref(), *o))
                .collect();
            self.viewport.y1 = compute_auto_range(
                &refs,
                self.viewport.x_start_ms,
                self.viewport.x_end_ms,
                &self.session.y1_axis,
            );
        }
        if !y2_loaded.is_empty() {
            let refs: Vec<(&[i64], &[f64], i64)> = y2_loaded
                .iter()
                .map(|(t, v, o)| (t.as_ref(), v.as_ref(), *o))
                .collect();
            self.viewport.y2 = compute_auto_range(
                &refs,
                self.viewport.x_start_ms,
                self.viewport.x_end_ms,
                &self.session.y2_axis,
            );
        }
    }

    pub fn ensure_table_page(&mut self) {
        let Some(loaded) = self.loaded.get(self.table_source_idx) else {
            self.cached_table_page = None;
            return;
        };
        let offset_ms = self
            .session
            .sources
            .get(self.table_source_idx)
            .map(|s| s.offset_ms)
            .unwrap_or(0);
        if let Ok(page) = ColumnLruCache::read_table_page(
            &loaded.active_parquet,
            self.table_page_start,
            50,
            offset_ms,
        ) {
            self.cached_table_page = Some(page);
        }
    }

    pub fn export_active_csv(&mut self, output_path: &Path) -> Result<u64> {
        let idx = self
            .table_source_idx
            .min(self.loaded.len().saturating_sub(1));
        let loaded = self
            .loaded
            .get(idx)
            .ok_or_else(|| anyhow::anyhow!("没有可导出的数据源"))?;
        export_parquet_to_csv(&loaded.active_parquet, output_path)
    }

    pub fn total_enabled_cleaning_steps(&self) -> usize {
        self.session
            .sources
            .iter()
            .map(|s| s.cleaning.enabled_count())
            .sum()
    }

    pub fn reload_presets_and_plugins(&mut self) {
        if let Ok(p) = load_or_init_presets(&self.paths) {
            self.presets = p;
        }
        if let Ok(plugs) = discover_plugins(&self.paths) {
            self.plugins = plugs;
        }
        self.status_message = Some(format!(
            "已热重载 {} 个预设、{} 个外部插件",
            self.presets.presets.len(),
            self.plugins.len()
        ));
    }
}

/// Parse lines or semicolon-separated `a, b` manual calibration pairs (e.g. `"45.0, 0.02; 46.5, 0.08; 48.0, 0.14"`).
pub fn parse_manual_pairs(raw: &str) -> Result<Vec<ManualPoint>> {
    let mut pts = Vec::new();
    for entry in raw.split(['\n', ';', '；']) {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed
            .split([',', '，', '\t', ' '])
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() < 2 {
            anyhow::bail!("手动数据格式错误: \"{trimmed}\"，请使用 `a, b`（如 `45.0, 0.02; 47.0, 0.09`）");
        }
        let x: f64 = parts[0]
            .parse()
            .map_err(|_| anyhow::anyhow!("无法解析温度值 a: \"{}\"", parts[0]))?;
        let y: f64 = parts[1]
            .parse()
            .map_err(|_| anyhow::anyhow!("无法解析信号值 b: \"{}\"", parts[1]))?;
        pts.push(ManualPoint { x, y, label: None });
    }
    if pts.len() < 3 {
        anyhow::bail!("手动标定至少需要 3 组 (a, b) 数据点（当前 {} 组）", pts.len());
    }
    Ok(pts)
}
