use crate::tokens::SERIES_COLORS;
use anyhow::Result;
use myplot_contract::*;
use myplot_engine::calc::{SegmentRuntime, SourceRuntimeInfo};
use myplot_engine::{
    DiscoveredPlugin, SourceContext, apply_cleaning_pipeline, discover_plugins, execute_calc,
    export_parquet_to_csv, load_or_init_presets, match_column_hint, run_external_plugin,
    write_derived_parquet,
};
use myplot_ingest::{IngestRegistry, read_parquet_column_names};
use myplot_viewport::{
    ColumnLruCache, TablePage, ViewportState, compute_auto_range, compute_start_align_offset_ms,
    format_epoch_ms_hms, format_epoch_ms_md, m4_downsample,
};
use uuid::Uuid;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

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

/// One recording of a source: its own read-only Parquet (raw or cleaned copy) plus the
/// column aliases that map the source's canonical columns onto what this file stores.
#[derive(Debug, Clone)]
pub struct LoadedSegment {
    pub meta: SourceMeta,
    pub active_parquet: PathBuf,
    pub cleaned_columns: HashSet<String>,
    /// canonical source column id -> column name inside this segment's Parquet.
    pub column_map: BTreeMap<String, String>,
}

impl LoadedSegment {
    pub fn from_meta(meta: SourceMeta) -> Self {
        let active_parquet = meta.raw_parquet_path.clone();
        Self {
            meta,
            active_parquet,
            cleaned_columns: HashSet::new(),
            column_map: BTreeMap::new(),
        }
    }

    /// Column name this segment actually stores for a canonical source column.
    pub fn column_for<'a>(&'a self, canonical: &'a str) -> &'a str {
        self.column_map
            .get(canonical)
            .map(|c| c.as_str())
            .unwrap_or(canonical)
    }
}

/// Runtime metadata + active Parquet path for one loaded data source.
///
/// `meta` / `active_parquet` / `cleaned_columns` mirror the FIRST segment (the source's
/// own column list and display name come from it); `segments` carries every recording.
#[derive(Debug, Clone)]
pub struct LoadedSource {
    pub meta: SourceMeta,
    pub active_parquet: PathBuf,
    pub cleaned_columns: HashSet<String>,
    pub segments: Vec<LoadedSegment>,
    pub expanded: bool,
}

impl LoadedSource {
    pub fn new(segments: Vec<LoadedSegment>, expanded: bool) -> Self {
        let mut out = Self {
            meta: segments[0].meta.clone(),
            active_parquet: segments[0].active_parquet.clone(),
            cleaned_columns: segments[0].cleaned_columns.clone(),
            segments,
            expanded,
        };
        out.sync_primary();
        out
    }

    /// Refresh the mirrored primary-segment fields after cleaning or re-import.
    ///
    /// `meta` deliberately stays put: it is the source's CANONICAL column list (cleaning adds
    /// manufactured columns there), while each segment keeps its own raw schema.
    pub fn sync_primary(&mut self) {
        if let Some(first) = self.segments.first() {
            self.active_parquet = first.active_parquet.clone();
            self.cleaned_columns = first.cleaned_columns.clone();
        }
    }

}

/// What the import dialog does with the picked file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImportIntent {
    /// A different device: its own source, its own offset, its own curve list.
    #[default]
    Standalone,
    /// The next recording of the SAME device: another segment of the source at this index.
    SpliceTo(usize),
}

/// Result of folding one source into another as extra segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeOutcome {
    /// The surviving (target) source id.
    pub source_id: SourceId,
    /// Recordings that were actually folded in (i.e. that carried an aligned parameter).
    pub moved_segments: usize,
    /// Segment count of the surviving source afterwards.
    pub total_segments: usize,
    /// Parameters aligned by normalized name.
    pub aligned_columns: usize,
}

/// State of the 50-row import preview dialog.
#[derive(Debug, Clone)]
pub struct ImportPreviewState {
    pub preview: PreviewTable,
    pub selected_sheet: Option<String>,
    pub header_row: usize,
    pub time_col: usize,
    /// Independent source vs. next segment of an existing one (chosen in the dialog footer).
    pub intent: ImportIntent,
}

impl ImportPreviewState {
    pub fn new(preview: PreviewTable) -> Self {
        Self {
            selected_sheet: preview.selected_sheet.clone(),
            header_row: preview.detected_header_row,
            time_col: preview.detected_time_col,
            preview,
            intent: ImportIntent::Standalone,
        }
    }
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

/// Cheap (Parquet-free) description of one painted curve.
#[derive(Debug, Clone)]
pub struct SeriesMetaLite {
    pub key: SeriesKey,
    pub legend_label: String,
    pub short_label: String,
    pub unit: Option<String>,
    /// One read job per segment; a single-segment source has exactly one.
    pub chunks: Vec<SeriesChunk>,
    pub y_axis: YAxisSlot,
    pub color_hex: String,
    pub dashed: bool,
    pub stale: bool,
    pub selected: bool,
}

/// One segment's read job inside a curve: its Parquet, the column it stores there, and the
/// shift that maps its raw clock onto the display strip.
#[derive(Debug, Clone)]
pub struct SeriesChunk {
    pub parquet_path: PathBuf,
    pub col_id: String,
    /// raw -> display shift, source offset already folded in.
    pub display_offset_ms: i64,
    pub median_dt_ms: i64,
    pub raw_t_start_ms: i64,
    pub raw_t_end_ms: i64,
    /// Segment label for the boundary ruler (`12.17 第二班`).
    pub label: String,
}

impl SeriesChunk {
    pub fn display_span(&self) -> (i64, i64) {
        (
            self.raw_t_start_ms.saturating_add(self.display_offset_ms),
            self.raw_t_end_ms.saturating_add(self.display_offset_ms),
        )
    }
}

/// One entry of the per-source segment bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentChip {
    pub index: usize,
    /// `MM.DD` of the recording's own first sample.
    pub date_label: String,
    pub label: String,
    pub offset_ms: i64,
    pub row_count: u64,
}

/// Read jobs for one canonical column of a source: one per segment, offsets already folded.
pub fn column_chunks(
    entry: &SourceSessionEntry,
    loaded: &LoadedSource,
    canonical_col: &str,
) -> Vec<SeriesChunk> {
    let mut out = Vec::new();
    for (idx, seg) in loaded.segments.iter().enumerate() {
        let Some(sess) = entry.segments.get(idx) else {
            continue;
        };
        out.push(SeriesChunk {
            parquet_path: seg.active_parquet.clone(),
            col_id: seg.column_for(canonical_col).to_string(),
            display_offset_ms: entry.offset_ms.saturating_add(sess.display_offset_ms),
            median_dt_ms: seg.meta.median_dt_ms.max(1),
            raw_t_start_ms: seg.meta.t_min_ms,
            raw_t_end_ms: seg.meta.t_max_ms,
            label: sess.display_name.clone(),
        });
    }
    out
}

/// A recorded step in the step-by-step analysis workflow.
#[derive(Debug, Clone)]
pub struct CalcStepRecord {
    pub step_no: usize,
    pub tab: CalcTab,
    pub expanded: bool,
    pub result: CalcResult,
}

/// Instant statistics of the currently visible curves inside a box-selected range.
#[derive(Debug, Clone, Copy)]
pub struct SelectionStats {
    pub duration_ms: i64,
    pub mean: f64,
    pub min: f64,
    pub max: f64,
    /// Number of visible curves that contributed samples.
    pub series_count: usize,
    /// Number of finite samples counted across those curves.
    pub point_count: usize,
}

/// Floating micro action bar anchored just above a box-selected range.
#[derive(Debug, Clone, Copy)]
pub struct BoxSelectionOverlay {
    pub window: TimeWindow,
    pub stats: Option<SelectionStats>,
    /// Set by “📌 设为计算区间” so the bar can render a confirmed state.
    pub pinned: bool,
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
    /// Live floating bar + stats for the last box selection (None = no floating bar).
    pub box_overlay: Option<BoxSelectionOverlay>,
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

    /// Time range every calculation runs over (switcher at the top of the calc drawer).
    pub calc_scope: CalcScope,

    // 稳态与零漂
    pub stability_keys: Vec<SeriesKey>,
    pub stability_trend_overlay: bool,

    pub selected_preset_id: Option<String>,
    pub selected_plugin_idx: usize,
    pub calc_steps: Vec<CalcStepRecord>,
    pub last_calc_result: Option<CalcResult>,
    pub last_error: Option<String>,
    pub status_message: Option<String>,

    // Stale offset backup when unlocking & dragging X2 while derived layers exist
    pub pre_drag_x2_offset: Option<(SourceId, i64)>,

    // Spliced-source segment bar (which segment the micro-adjust buttons edit)
    pub active_segment_idx: usize,
    pub segment_locked: bool,
    /// The dock's segment bar is shown while a source has 2+ recordings; the sidebar's `N段`
    /// badge toggles this.
    pub segment_bar_expanded: bool,

    // Virtualized DataTable paging
    pub table_source_idx: usize,
    pub table_page_start: usize,
    pub cached_table_page: Option<TablePage>,

    // Import preview modal
    pub import_modal: Option<ImportPreviewState>,

    // Performance & IPC telemetry
    pub ipc_connected: bool,
    /// Set by the IPC thread after a state-changing command; the GPUI side polls it and
    /// repaints, so an AI's mutation is visible immediately without touching the mouse.
    pub ipc_wake: Arc<AtomicBool>,
}

impl WorkbenchState {
    pub fn initialize(initial_files: &[PathBuf]) -> Self {
        Self::initialize_with_paths(AppPaths::discover(), initial_files)
    }

    /// Same as [`Self::initialize`], but with caller-provided storage roots.
    /// Tests use this so they never touch the user's real cache / config directories.
    pub fn initialize_with_paths(paths: AppPaths, initial_files: &[PathBuf]) -> Self {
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
            box_overlay: None,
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
            calc_scope: CalcScope::Viewport,
            stability_keys: Vec::new(),
            stability_trend_overlay: true, 

            selected_preset_id: None,
            selected_plugin_idx: 0,
            calc_steps: Vec::new(),
            last_calc_result: None,
            last_error: None,
            status_message: None,
            pre_drag_x2_offset: None,
            active_segment_idx: 0,
            segment_locked: false,
            segment_bar_expanded: true,
            table_source_idx: 0,
            table_page_start: 0,
            cached_table_page: None,
            import_modal: None,
            ipc_connected: false,
            ipc_wake: Arc::new(AtomicBool::new(false)),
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
                segments: vec![demo_segment(&opts_a, &meta_a, 0)],
                offset_ms: 0,
                axis_role: XAxisRole::X1Baseline,
                cleaning: cleaning_a,
                visible_columns: vis_a,
                unit_overrides: BTreeMap::new(),
            },
            SourceSessionEntry {
                source_id: sid_b.clone(),
                display_name: meta_b.display_name.clone(),
                segments: vec![demo_segment(&opts_b, &meta_b, 0)],
                offset_ms: 12_400,
                axis_role: XAxisRole::X2Active,
                cleaning: CleaningPipeline::default(),
                visible_columns: vis_b,
                unit_overrides: BTreeMap::new(),
            },
        ];

        let mut seg_a = LoadedSegment::from_meta(meta_a);
        seg_a.active_parquet = clean_out.cleaned_parquet_path;
        seg_a.cleaned_columns = clean_out.affected_columns.into_iter().collect();
        let mut seg_b = LoadedSegment::from_meta(meta_b);
        seg_b.active_parquet = demo_b_pq;
        self.loaded = vec![
            LoadedSource::new(vec![seg_a], true),
            LoadedSource::new(vec![seg_b], true),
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
        let removed = self.remove_source_at(source_idx, true);
        self.status_message = Some(format!("已关闭数据源「{}」", removed.display_name));
    }

    /// Remove one source and repair every pointer that referenced it (`x1_baseline_source`,
    /// `x2_active_source`, derived layers, calc bindings, table / cleaning targets). Returns
    /// the removed session entry.
    ///
    /// `purge_cache` frees the LRU columns of its Parquet files. A merge passes `false`: those
    /// recordings are still on screen, they simply belong to another source now.
    fn remove_source_at(&mut self, source_idx: usize, purge_cache: bool) -> SourceSessionEntry {
        let removed_entry = self.session.sources.remove(source_idx);
        let removed_loaded = self.loaded.remove(source_idx);
        let sid = removed_entry.source_id.clone();

        // Free LRU memory for the closed source immediately (every segment, raw + cleaned)
        if purge_cache {
            for seg in &removed_loaded.segments {
                self.cache.invalidate_file(&seg.active_parquet);
                self.cache.invalidate_file(&seg.meta.raw_parquet_path);
            }
        }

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
        // A single-source project has no alignment row at all: drop the lock state with it.
        if self.session.sources.len() <= 1 {
            self.session.x2_active_source = None;
            self.session.x2_locked = false;
            self.pre_drag_x2_offset = None;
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
        self.stability_keys.retain(|k| k.source_id() != Some(&sid));

        self.sync_calc_defaults();
        self.reset_viewport();
        removed_entry
    }

    /// Open 50-row pre-inspection modal for any dropped or picked file.
    pub fn open_import_preview(&mut self, path: &Path, sheet_name: Option<&str>) {
        match self.registry.preview(path, sheet_name) {
            Ok(preview) => {
                // Switching a sheet re-detects the header / time column, but it must NOT lose
                // the import mode the user already picked (independent vs. next segment).
                let previous_intent = self
                    .import_modal
                    .as_ref()
                    .map(|m| m.intent)
                    .unwrap_or_default();
                let mut modal = ImportPreviewState::new(preview);
                modal.intent = previous_intent;
                self.import_modal = Some(modal);
            }
            Err(e) => {
                self.last_error = Some(format!("预检文件失败: {e}"));
            }
        }
    }

    /// Confirm the import preview modal using the dialog's own `IngestOptions`:
    /// either a brand-new independent source, or the next segment of a chosen source.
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
        match modal.intent {
            ImportIntent::Standalone => self.ingest_with_options(opts),
            // Splice exactly what the dialog shows: sheet, header row, time column and
            // delimiter are taken from the modal, never re-detected.
            ImportIntent::SpliceTo(idx) => self.attach_segment_to_source(idx, opts).map(|_| ()),
        }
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
            // The demo session seeded the calc drawer's column bindings with demo source ids.
            // Those ids no longer exist, so every kept binding would only say
            // "unknown source_id" the moment the calc drawer runs.
            self.temp_col_key = None;
            self.signal_col_key = None;
            self.dev_test_key = None;
            self.dev_ref_key = None;
            self.cum_test_key = None;
            self.cum_ref_key = None;
            self.corr_selected_keys.clear();
            self.stability_keys.clear();
            self.table_source_idx = 0;
            // Stale calc/table errors belong to the dropped demo too.
            self.last_error = None;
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
            segments: vec![SourceSegment {
                segment_id: Uuid::new_v4().to_string(),
                display_name: segment_display_name(&meta),
                ingest: opts,
                raw_fingerprint: meta.fingerprint.clone(),
                raw_t_start_ms: meta.t_min_ms,
                raw_t_end_ms: meta.t_max_ms,
                row_count: meta.row_count,
                median_dt_ms: meta.median_dt_ms,
                display_offset_ms: 0,
                column_map: BTreeMap::new(),
            }],
            offset_ms: 0,
            axis_role: role,
            cleaning,
            visible_columns: vis,
            unit_overrides: BTreeMap::new(),
        });
        self.loaded.push(LoadedSource::new(
            vec![LoadedSegment::from_meta(meta.clone())],
            true,
        ));

        self.clean_target_source_idx = self.loaded.len().saturating_sub(1);
        self.clean_target_cols.clear();
        self.pending_close_source = None;
        self.cached_table_page = None;
        self.status_message = Some(format!(
            "已导入 {} ({} 行, {} 列)",
            meta.display_name,
            meta.row_count,
            meta.columns.len(),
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
        let mut source_pairs: Vec<(PathBuf, String, i64)> = Vec::new();
        for (entry, loaded) in self.session.sources.iter().zip(self.loaded.iter()) {
            for (cid, cfg) in &entry.visible_columns {
                if !cfg.visible || cfg.y_axis != target_slot {
                    continue;
                }
                // One read job per segment: a spliced source contributes several chunks.
                source_pairs.extend(
                    column_chunks(entry, loaded, cid)
                        .into_iter()
                        .map(|c| (c.parquet_path, c.col_id, c.display_offset_ms)),
                );
            }
        }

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
            let mut segments = Vec::new();
            for (idx, seg) in loaded.segments.iter().enumerate() {
                let display_offset_ms = entry
                    .segments
                    .get(idx)
                    .map(|s| s.display_offset_ms)
                    .unwrap_or(0);
                // The engine sees the SEGMENT's own names, so every spliced recording keeps
                // its own schema while canonical keys stay stable. Only columns this
                // segment actually provides are mapped; the rest are skipped by the engine
                // instead of failing the whole calculation.
                let mut column_map: BTreeMap<String, String> = BTreeMap::new();
                for col in &loaded.meta.columns {
                    let target = seg.column_for(&col.col_id).to_string();
                    let provided = seg.column_map.contains_key(&col.col_id)
                        || seg.meta.columns.iter().any(|c| c.col_id == col.col_id)
                        || seg.meta.columns.iter().any(|c| c.col_id == target);
                    if provided {
                        column_map.insert(col.col_id.clone(), target);
                    }
                }
                segments.push(SegmentRuntime {
                    parquet_path: seg.active_parquet.clone(),
                    column_map,
                    display_offset_ms,
                });
            }
            ctx.sources.insert(
                entry.source_id.clone(),
                SourceRuntimeInfo {
                    display_name: entry.display_name.clone(),
                    active_parquet: loaded.active_parquet.clone(),
                    offset_ms: entry.offset_ms,
                    median_dt_ms: loaded.meta.median_dt_ms,
                    segments,
                },
            );
        }
        for layer in &self.session.derived_layers {
            ctx.derived_parquets
                .insert(layer.run_id.clone(), layer.parquet_path.clone());
        }
        ctx
    }

    /// Re-run the Polars cleaning pipeline for a source without modifying the raw Parquet,
    /// then reconcile `loaded.meta.columns` + `entry.visible_columns` with the REAL output schema:
    ///
    /// * a cleaning step that manufactures a new `output_col` (rolling filter with
    ///   `output_col: Some(..)`, `DerivedArithmetic` / `DerivedDiff` / `DerivedIntegral`)
    ///   is registered as a visible curve on the SAME Y axis as its source column, so the
    ///   new column is painted immediately as a comparison overlay;
    /// * columns that no longer exist in the produced Parquet (step disabled / deleted) are
    ///   pruned from both `meta.columns` and `visible_columns`, so no dead column lingers in
    ///   the sidebar or the plot legend.
    pub fn reapply_cleaning(&mut self, source_idx: usize) -> Result<()> {
        if source_idx >= self.session.sources.len() || source_idx >= self.loaded.len() {
            return Ok(());
        }
        let cleaning = self.session.sources[source_idx].cleaning.clone();

        // (active parquet, cleaned columns, manufactured (new_col, source_col, row_count))
        let mut manufactured: Vec<(String, Option<String>)> = Vec::new();
        let mut row_count = self.loaded[source_idx].meta.row_count;
        for step in &cleaning.steps {
            if !step.enabled {
                continue;
            }
            if let Some(v) = cleaning_output_column(&step.op) {
                manufactured.push(v);
            }
        }

        // Every recording runs the SAME pipeline on its own Parquet: the ops are translated
        // onto that segment's column names and steps whose column it does not carry are
        // dropped, so no segment is ever forced to invent data.
        let mut old_paths: Vec<PathBuf> = Vec::new();
        let segment_count = self.loaded[source_idx].segments.len();
        for seg_idx in 0..segment_count {
            let seg = self.loaded[source_idx].segments[seg_idx].clone();
            old_paths.push(seg.active_parquet.clone());
            let pipeline = translate_cleaning(&cleaning, &seg);
            let (new_active, cleaned_columns) = if pipeline.enabled_count() == 0 {
                (seg.meta.raw_parquet_path.clone(), HashSet::new())
            } else {
                let out = apply_cleaning_pipeline(
                    &self.paths,
                    &seg.meta.fingerprint,
                    &seg.meta.raw_parquet_path,
                    seg.meta.median_dt_ms,
                    &pipeline,
                )?;
                row_count = out.row_count;
                (
                    out.cleaned_parquet_path,
                    out.affected_columns.into_iter().collect::<HashSet<String>>(),
                )
            };
            self.loaded[source_idx].segments[seg_idx].active_parquet = new_active;
            self.loaded[source_idx].segments[seg_idx].cleaned_columns = cleaned_columns;
        }
        let new_active = self.loaded[source_idx].segments[0].active_parquet.clone();

        // Real schema of the file the canvas will now read from.
        let actual_columns: HashSet<String> = match read_parquet_column_names(&new_active) {
            Ok(names) => names.into_iter().collect(),
            Err(_) => {
                // Unreadable output: fall back to raw schema rather than keeping phantom columns.
                read_parquet_column_names(&self.loaded[source_idx].meta.raw_parquet_path)
                    .unwrap_or_default()
                    .into_iter()
                    .collect()
            }
        };

        if !actual_columns.is_empty() {
            // 1. Prune dead columns (disabled / deleted cleaning outputs).
            let dead: Vec<String> = self.loaded[source_idx]
                .meta
                .columns
                .iter()
                .map(|c| c.col_id.clone())
                .filter(|cid| !actual_columns.contains(cid))
                .collect();
            if !dead.is_empty() {
                self.loaded[source_idx]
                    .meta
                    .columns
                    .retain(|c| actual_columns.contains(&c.col_id));
                let vis = &mut self.session.sources[source_idx].visible_columns;
                for cid in &dead {
                    vis.remove(cid);
                }
                if let Some(sel) = &self.selected_curve {
                    if sel.key.source_id() == Some(&self.session.sources[source_idx].source_id)
                        && dead.iter().any(|d| d == sel.key.col_id())
                    {
                        self.selected_curve = None;
                    }
                }
            }

            // 2. Register manufactured columns and immediately show them as overlays.
            for (col_name, source_col) in manufactured {
                if !actual_columns.contains(&col_name) {
                    continue;
                }
                let existed = self.loaded[source_idx]
                    .meta
                    .columns
                    .iter()
                    .any(|c| c.col_id == col_name);
                if !existed {
                    let (dn, unit) = parse_name_and_unit(&col_name);
                    let normalized_key = normalize_col_name(&col_name);
                    let unit_group = unit.clone().unwrap_or_else(|| "默认".to_string());
                    self.loaded[source_idx].meta.columns.push(ColumnMeta {
                        col_id: col_name.clone(),
                        display_name: dn,
                        unit,
                        normalized_key,
                        unit_group,
                        valid_count: row_count,
                        null_count: 0,
                        subnormal_count: 0,
                        min: None,
                        max: None,
                        has_anomaly_hint: false,
                    });
                }

                let entry = &mut self.session.sources[source_idx];
                if entry.visible_columns.contains_key(&col_name) {
                    continue; // user already toggled this column: keep their choice
                }
                let inherited_axis = source_col
                    .as_ref()
                    .and_then(|sc| entry.visible_columns.get(sc).map(|c| c.y_axis))
                    .unwrap_or(YAxisSlot::Y1);
                let used: HashSet<&str> = entry
                    .visible_columns
                    .values()
                    .map(|c| c.color_hex.as_str())
                    .collect();
                let color = SERIES_COLORS
                    .iter()
                    .find(|c| !used.contains(**c))
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| {
                        SERIES_COLORS[entry.visible_columns.len() % SERIES_COLORS.len()].to_string()
                    });
                entry.visible_columns.insert(
                    col_name.clone(),
                    SeriesDisplayConfig {
                        visible: true,
                        y_axis: inherited_axis,
                        color_hex: color,
                        dashed: true,
                    },
                );
            }
        }

        self.loaded[source_idx].sync_primary();
        for path in old_paths {
            self.cache.invalidate_file(&path);
        }
        self.cached_table_page = None;
        self.auto_scale_y();
        Ok(())
    }

    /// Instant statistics of the currently VISIBLE curves inside `window`
    /// (used by the floating box-selection action bar).
    pub fn compute_selection_stats(&mut self, window: TimeWindow) -> Option<SelectionStats> {
        let mut pairs: Vec<(PathBuf, String, i64)> = Vec::new();
        for (entry, loaded) in self.session.sources.iter().zip(self.loaded.iter()) {
            for (cid, cfg) in &entry.visible_columns {
                if !cfg.visible {
                    continue;
                }
                pairs.extend(
                    column_chunks(entry, loaded, cid)
                        .into_iter()
                        .map(|c| (c.parquet_path, c.col_id, c.display_offset_ms)),
                );
            }
        }
        let derived: Vec<(PathBuf, String)> = self
            .session
            .derived_layers
            .iter()
            .filter(|l| l.visible)
            .map(|l| (l.parquet_path.clone(), l.col_id.clone()))
            .collect();

        let mut series_count = 0usize;
        let mut point_count = 0usize;
        let mut sum = 0.0f64;
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;

        let mut all_pairs = pairs;
        all_pairs.extend(derived.into_iter().map(|(pq, cid)| (pq, cid, 0i64)));

        for (pq, cid, offset_ms) in all_pairs {
            let Ok(ts) = self.cache.get_timestamps(&pq) else {
                continue;
            };
            let Ok(vs) = self.cache.get_column(&pq, &cid) else {
                continue;
            };
            let n = ts.len().min(vs.len());
            if n == 0 {
                continue;
            }
            let lo = ts[..n].partition_point(|&t| t.saturating_add(offset_ms) < window.t_start_ms);
            let hi = ts[..n].partition_point(|&t| t.saturating_add(offset_ms) <= window.t_end_ms);
            let mut counted = 0usize;
            for &v in &vs[lo..hi] {
                if v.is_finite() {
                    counted += 1;
                    sum += v;
                    if v < min_v {
                        min_v = v;
                    }
                    if v > max_v {
                        max_v = v;
                    }
                }
            }
            if counted > 0 {
                series_count += 1;
                point_count += counted;
            }
        }

        if point_count == 0 || !min_v.is_finite() || !max_v.is_finite() {
            return None;
        }
        Some(SelectionStats {
            duration_ms: window.duration_ms(),
            mean: sum / point_count as f64,
            min: min_v,
            max: max_v,
            series_count,
            point_count,
        })
    }

    /// Box selection released: keep the highlighted band AND open the floating action bar
    /// (instant stats + zoom / pin / record-segment / clear).
    pub fn start_box_overlay(&mut self, window: TimeWindow) {
        let stats = self.compute_selection_stats(window);
        self.session.work_window = Some(window);
        self.calc_scope = CalcScope::WorkWindow;
        self.box_overlay = Some(BoxSelectionOverlay {
            window,
            stats,
            pinned: false,
        });
        self.status_message = Some(match stats {
            Some(st) => format!(
                "已框选 {} — {}（Δt {} · 均值 {:.3} · {} 条曲线）",
                format_epoch_ms_hms(window.t_start_ms),
                format_epoch_ms_hms(window.t_end_ms),
                format_duration_ms(st.duration_ms),
                st.mean,
                st.series_count
            ),
            None => format!(
                "已框选 {} — {}（区间内无可见采样点）",
                format_epoch_ms_hms(window.t_start_ms),
                format_epoch_ms_hms(window.t_end_ms)
            ),
        });
    }

    /// 🔍 Zoom to the given range on X and re-fit BOTH Y axes to the curves inside it.
    pub fn zoom_to_window(&mut self, window: TimeWindow) {
        if window.duration_ms() < 100 {
            return;
        }
        self.viewport.x_start_ms = window.t_start_ms;
        self.viewport.x_end_ms = window.t_end_ms;
        self.auto_scale_y();
        self.status_message = Some(format!(
            "已放大至 {} — {}（Y1/Y2 按区间自动量程）",
            format_epoch_ms_hms(window.t_start_ms),
            format_epoch_ms_hms(window.t_end_ms)
        ));
    }

    /// 📌 Lock the range as `session.work_window` (drives every analysis calculation).
    pub fn pin_work_window(&mut self, window: TimeWindow) {
        self.session.work_window = Some(window);
        self.calc_scope = CalcScope::WorkWindow;
        if let Some(ov) = self.box_overlay.as_mut() {
            if ov.window == window {
                ov.pinned = true;
            }
        }
        self.status_message = Some(format!(
            "已锁定计算区间 {} — {}（分析计算仅作用于此区间）",
            format_epoch_ms_hms(window.t_start_ms),
            format_epoch_ms_hms(window.t_end_ms)
        ));
    }

    /// ＋ Record the range as one more 接料 / weighing segment for cumulative comparison.
    /// Returns the total number of recorded segments.
    pub fn add_window_as_segment(&mut self, window: TimeWindow) -> usize {
        let no = self.session.segments.len() + 1;
        self.session.segments.push(ManualSegment {
            id: format!(
                "seg_{}_{}",
                no,
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            ),
            name: format!("接料分段 #{no}"),
            t_start_ms: window.t_start_ms,
            t_end_ms: window.t_end_ms,
            manual_ref_value: None,
        });
        let total = self.session.segments.len();
        self.status_message = Some(format!(
            "已记为接料分段 #{no}（{} — {}）· 累计 {total} 段",
            format_epoch_ms_hms(window.t_start_ms),
            format_epoch_ms_hms(window.t_end_ms)
        ));
        total
    }

    /// × Clear the explicit work window and close the floating bar.
    pub fn clear_selection(&mut self) {
        self.session.work_window = None;
        self.box_overlay = None;
        self.box_select_drag = None;
        self.status_message = Some("已清除框选与计算区间".into());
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

    /// Make `sid` the X2 active alignment track. Every other non-baseline source keeps
    /// its own `offset_ms` untouched (each source retains an independent offset).
    pub fn set_x2_active_source(&mut self, sid: SourceId) {
        let x1 = self.session.x1_baseline_source.clone();
        if x1.as_ref() == Some(&sid) {
            self.status_message = Some("基准源不能同时作为 X2 对齐源".into());
            return;
        }
        if !self.session.sources.iter().any(|s| s.source_id == sid) {
            return;
        }
        self.session.x2_active_source = Some(sid.clone());
        for s in &mut self.session.sources {
            s.axis_role = if Some(&s.source_id) == x1.as_ref() {
                XAxisRole::X1Baseline
            } else if s.source_id == sid {
                XAxisRole::X2Active
            } else {
                XAxisRole::Inactive
            };
        }
        if let Some(entry) = self.session.sources.iter().find(|s| s.source_id == sid) {
            self.status_message = Some(format!(
                "X2 活动对齐源已切换为「{}」(偏移 {})",
                entry.display_name,
                myplot_viewport::format_offset_ms(entry.offset_ms)
            ));
        }
        self.open_dropdown = None;
    }

    /// Switch the X1 baseline. Offsets are shifted so the new baseline becomes `0` while
    /// the relative alignment of every curve is preserved exactly.
    pub fn set_x1_baseline_source(&mut self, sid: SourceId) {
        if self.session.x1_baseline_source.as_ref() == Some(&sid) {
            return;
        }
        let Some(delta) = self
            .session
            .sources
            .iter()
            .find(|s| s.source_id == sid)
            .map(|s| s.offset_ms)
        else {
            return;
        };
        for s in &mut self.session.sources {
            s.offset_ms = s.offset_ms.saturating_sub(delta);
        }
        // The whole alignment shifted by the same amount, so derived layers stay valid:
        // shift their offset snapshots too instead of falsely marking them stale.
        for layer in &mut self.session.derived_layers {
            for (_, snap) in layer.source_offsets_snapshot.iter_mut() {
                *snap = snap.saturating_sub(delta);
            }
        }
        self.session.x1_baseline_source = Some(sid.clone());
        if self.session.x2_active_source.as_ref() == Some(&sid) {
            let new_x2 = self
                .session
                .sources
                .iter()
                .find(|s| s.source_id != sid)
                .map(|s| s.source_id.clone());
            self.session.x2_active_source = new_x2;
        }
        let x2 = self.session.x2_active_source.clone();
        for s in &mut self.session.sources {
            s.axis_role = if s.source_id == sid {
                XAxisRole::X1Baseline
            } else if Some(&s.source_id) == x2.as_ref() {
                XAxisRole::X2Active
            } else {
                XAxisRole::Inactive
            };
        }
        self.session.x2_locked = false;
        self.pre_drag_x2_offset = None;
        self.refresh_stale_derived_flags();
        self.reset_viewport();
        if let Some(entry) = self.session.sources.iter().find(|s| s.source_id == sid) {
            self.status_message = Some(format!("X1 基准源已切换为「{}」", entry.display_name));
        }
        self.open_dropdown = None;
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
        // Strip start on the display clock (segment shifts folded in, source offset excluded).
        let x1_min = self
            .session
            .sources
            .iter()
            .find(|s| s.source_id == x1_id)
            .and_then(|s| s.plot_span())
            .map(|(lo, _)| lo.saturating_sub(
                self.session
                    .sources
                    .iter()
                    .find(|s| s.source_id == x1_id)
                    .map(|s| s.offset_ms)
                    .unwrap_or(0),
            ));
        let x2_min = self
            .session
            .sources
            .iter()
            .find(|s| s.source_id == x2_id)
            .and_then(|s| s.plot_span())
            .map(|(lo, _)| lo.saturating_sub(
                self.session
                    .sources
                    .iter()
                    .find(|s| s.source_id == x2_id)
                    .map(|s| s.offset_ms)
                    .unwrap_or(0),
            ));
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
        if self.stability_keys.is_empty() {
            self.stability_keys = self
                .checked_curves()
                .into_iter()
                .filter(|c| c.key.source_id().is_some())
                .map(|c| c.key)
                .take(4)
                .collect();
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
    /// The time range calculations should use, honoring the drawer's scope switcher.
    ///
    /// 「框选区间」 falls back to the viewport when nothing was framed, so the switcher can
    /// never silently widen a calculation to the full series.
    pub fn calc_window(&self) -> Option<TimeWindow> {
        let viewport_window = || {
            TimeWindow::normalized(self.viewport.x_start_ms, self.viewport.x_end_ms)
        };
        match self.calc_scope {
            CalcScope::Full => None,
            CalcScope::Viewport => Some(viewport_window()),
            CalcScope::WorkWindow => Some(self.session.work_window.unwrap_or_else(viewport_window)),
        }
    }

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
                        work_window: self.calc_window(),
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
                        work_window: self.calc_window(),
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
                        work_window: self.calc_window(),
                    }),
                )
            }
            CalcTab::Stability => {
                if self.stability_keys.is_empty() {
                    self.last_error =
                        Some("稳态与零漂：请至少勾选一条曲线".into());
                    return;
                }
                execute_calc(
                    &self.paths,
                    &ctx,
                    &CalcRequest::Stability(StabilityRequest {
                        series_list: self.stability_keys.clone(),
                        work_window: self.calc_window(),
                        trend_overlay: self.stability_trend_overlay,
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
        for entry in self.session.sources.iter() {
            if let Some((lo, hi)) = entry.plot_span() {
                t_min = t_min.min(lo);
                t_max = t_max.max(hi);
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

        let mut source_pairs: Vec<(PathBuf, String, i64, YAxisSlot)> = Vec::new();
        for (entry, loaded) in self.session.sources.iter().zip(self.loaded.iter()) {
            for (cid, cfg) in &entry.visible_columns {
                if !cfg.visible {
                    continue;
                }
                source_pairs.extend(
                    column_chunks(entry, loaded, cid)
                        .into_iter()
                        .map(|c| (c.parquet_path, c.col_id, c.display_offset_ms, cfg.y_axis)),
                );
            }
        }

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
        let page = match (
            self.session.sources.get(self.table_source_idx),
            self.loaded.get(self.table_source_idx),
        ) {
            (Some(entry), Some(loaded)) => {
                read_spliced_table_page(entry, loaded, self.table_page_start, 50).ok()
            }
            _ => None,
        };
        self.cached_table_page = page;
    }

    pub fn export_active_csv(&mut self, output_path: &Path) -> Result<u64> {
        let idx = self
            .table_source_idx
            .min(self.loaded.len().saturating_sub(1));
        let loaded = self
            .loaded
            .get(idx)
            .ok_or_else(|| anyhow::anyhow!("没有可导出的数据源"))?;
        if loaded.segments.len() == 1 {
            return export_parquet_to_csv(&loaded.segments[0].active_parquet, output_path);
        }
        // Spliced source: export every segment on its own, then concatenate in strip order
        // so the CSV follows the same chronology as the plot.
        let tmp_dir = std::env::temp_dir().join(format!("myplot-export-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir)?;
        let mut total = 0u64;
        let mut out_text = String::new();
        let mut header_written = false;
        let mut order: Vec<usize> = (0..loaded.segments.len()).collect();
        order.sort_by_key(|&i| loaded.segments[i].meta.t_min_ms);
        for seg_idx in order {
            let seg = &loaded.segments[seg_idx];
            let part = tmp_dir.join(format!("seg{seg_idx}.csv"));
            total += export_parquet_to_csv(&seg.active_parquet, &part)?;
            let text = std::fs::read_to_string(&part)?;
            for (line_no, line) in text.lines().enumerate() {
                if line_no == 0 {
                    if !header_written {
                        out_text.push_str(line);
                        out_text.push('\n');
                        header_written = true;
                    }
                    continue;
                }
                out_text.push_str(line);
                out_text.push('\n');
            }
        }
        std::fs::write(output_path, out_text)?;
        let _ = std::fs::remove_dir_all(&tmp_dir);
        Ok(total)
    }

    /// Cheap structural fingerprint of everything the plot canvas paints.
    ///
    /// The canvas entity reuses this to decide whether its cached curve `Path`s are still valid
    /// instead of re-triangulating on every pointer move. MUST cover every input that changes
    /// pixels: viewport window, per-source offsets, the column/visibility set, the parquet the
    /// canvas would read, derived layers, theme and selection.
    pub fn scene_revision(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let vp = &self.viewport;
        vp.x_start_ms.hash(&mut h);
        vp.x_end_ms.hash(&mut h);
        for r in [vp.y1.min, vp.y1.max, vp.y2.min, vp.y2.max] {
            r.to_bits().hash(&mut h);
        }
        format!("{:?}", self.session.theme).hash(&mut h);
        self.session.gap_multiplier.to_bits().hash(&mut h);
        self.session.sources.len().hash(&mut h);
        for (entry, loaded) in self.session.sources.iter().zip(self.loaded.iter()) {
            entry.source_id.hash(&mut h);
            entry.offset_ms.hash(&mut h);
            entry.segments.len().hash(&mut h);
            for (idx, sess_seg) in entry.segments.iter().enumerate() {
                sess_seg.display_offset_ms.hash(&mut h);
                if let Some(seg) = loaded.segments.get(idx) {
                    seg.active_parquet.hash(&mut h);
                }
            }
            entry.visible_columns.len().hash(&mut h);
            for (cid, cfg) in &entry.visible_columns {
                cid.hash(&mut h);
                cfg.visible.hash(&mut h);
                cfg.y_axis.hash(&mut h);
                cfg.color_hex.hash(&mut h);
                cfg.dashed.hash(&mut h);
            }
        }
        self.session.derived_layers.len().hash(&mut h);
        for layer in &self.session.derived_layers {
            layer.run_id.hash(&mut h);
            layer.col_id.hash(&mut h);
            layer.parquet_path.hash(&mut h);
            layer.visible.hash(&mut h);
            layer.y_axis.hash(&mut h);
            layer.color_hex.hash(&mut h);
            layer.dashed.hash(&mut h);
            layer.stale.hash(&mut h);
        }
        self.selected_curve.as_ref().map(|s| &s.key).hash(&mut h);
        self.session
            .work_window
            .map(|w| (w.t_start_ms, w.t_end_ms))
            .hash(&mut h);
        self.box_select_drag
            .map(|(a, b)| (a.to_bits(), b.to_bits()))
            .hash(&mut h);
        h.finish()
    }

    /// Every curve the canvas would draw, WITHOUT touching Parquet: the cheap metadata the
    /// legend, the sidebar and the canvas' job list all share.
    pub fn visible_series_meta(&self) -> Vec<SeriesMetaLite> {
        let selected = self.selected_curve.as_ref().map(|s| s.key.clone());
        let mut out = Vec::new();
        for (src_idx, (entry, loaded)) in
            self.session.sources.iter().zip(self.loaded.iter()).enumerate()
        {
            let prefix = (b'A' + (src_idx as u8 % 26)) as char;
            for col in &loaded.meta.columns {
                let Some(cfg) = entry.visible_columns.get(&col.col_id) else {
                    continue;
                };
                if !cfg.visible {
                    continue;
                }
                let key = SeriesKey::source(entry.source_id.clone(), col.col_id.clone());
                let chunks = column_chunks(entry, loaded, &col.col_id);
                if chunks.is_empty() {
                    continue;
                }
                out.push(SeriesMetaLite {
                    selected: selected.as_ref() == Some(&key),
                    key,
                    legend_label: format!("{prefix} · {}", col.display_name),
                    short_label: col.display_name.clone(),
                    unit: entry
                        .unit_overrides
                        .get(&col.col_id)
                        .cloned()
                        .or_else(|| col.unit.clone()),
                    chunks,
                    y_axis: cfg.y_axis,
                    color_hex: cfg.color_hex.clone(),
                    dashed: cfg.dashed,
                    stale: false,
                });
            }
        }
        for layer in &self.session.derived_layers {
            if !layer.visible {
                continue;
            }
            let key = SeriesKey::derived(layer.run_id.clone(), layer.col_id.clone());
            out.push(SeriesMetaLite {
                selected: selected.as_ref() == Some(&key),
                key,
                legend_label: layer.display_name.clone(),
                short_label: layer.display_name.clone(),
                unit: layer.unit.clone(),
                chunks: vec![SeriesChunk {
                    parquet_path: layer.parquet_path.clone(),
                    col_id: layer.col_id.clone(),
                    display_offset_ms: 0,
                    median_dt_ms: 1000,
                    raw_t_start_ms: 0,
                    raw_t_end_ms: 0,
                    label: String::new(),
                }],
                y_axis: layer.y_axis,
                color_hex: layer.color_hex.clone(),
                dashed: layer.dashed,
                stale: layer.stale,
            });
        }
        out
    }

    /// Gap laid between spliced segments: ~2% of the current X span, never 0.
    pub fn segment_gap_ms(&self) -> i64 {
        ((self.viewport.x_span_ms().max(1) as f64) * 0.02)
            .round()
            .max(1.0) as i64
    }

    /// One display window covering every source (segment shifts already folded in).
    pub fn total_strip_span(&self) -> Option<(i64, i64)> {
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for entry in &self.session.sources {
            if let Some((a, b)) = entry.plot_span() {
                lo = lo.min(a);
                hi = hi.max(b);
            }
        }
        (lo < hi).then_some((lo, hi))
    }

    /// Read-only wave query for the AI control plane: statistics + M4-sampled points.
    ///
    /// Reads every segment of the source on the display clock, so a spliced source answers
    /// as one strip while each sample still carries its true recording.
    pub fn query_series(
        &mut self,
        source_id: &SourceId,
        col_id: &str,
        window: Option<TimeWindow>,
        max_points: usize,
    ) -> Result<myplot_contract::SeriesQueryResult> {
        let idx = self
            .session
            .sources
            .iter()
            .position(|s| &s.source_id == source_id)
            .ok_or_else(|| anyhow::anyhow!("unknown source_id: {}", source_id.0))?;
        let chunks = column_chunks(&self.session.sources[idx], &self.loaded[idx], col_id);
        if chunks.is_empty() {
            return Err(anyhow::anyhow!("column not found: {col_id}"));
        }
        let max_points = max_points.clamp(1, 2000);

        let mut ts: Vec<i64> = Vec::new();
        let mut vs: Vec<f64> = Vec::new();
        for chunk in &chunks {
            let Ok(chunk_ts) = self.cache.get_timestamps(&chunk.parquet_path) else {
                continue;
            };
            let Ok(chunk_vs) = self.cache.get_column(&chunk.parquet_path, &chunk.col_id) else {
                continue;
            };
            for (t, v) in chunk_ts.iter().zip(chunk_vs.iter()) {
                let dt = t.saturating_add(chunk.display_offset_ms);
                if let Some(w) = window {
                    if dt < w.t_start_ms || dt > w.t_end_ms {
                        continue;
                    }
                }
                ts.push(dt);
                vs.push(*v);
            }
        }
        if ts.is_empty() {
            return Err(anyhow::anyhow!("区间内没有采样点"));
        }

        let mut out = myplot_contract::SeriesQueryResult {
            source_id: source_id.clone(),
            col_id: col_id.to_string(),
            window,
            count: ts.len(),
            valid_count: 0,
            null_count: 0,
            min: None,
            max: None,
            mean: None,
            std: None,
            p01: None,
            p99: None,
            points: Vec::new(),
        };

        let mut valid: Vec<f64> = vs.iter().copied().filter(|v| v.is_finite()).collect();
        out.valid_count = valid.len();
        out.null_count = out.count.saturating_sub(out.valid_count);
        if !valid.is_empty() {
            let lo = *valid
                .iter()
                .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
                .unwrap_or(&0.0);
            let hi = *valid
                .iter()
                .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
                .unwrap_or(&0.0);
            let mean = valid.iter().sum::<f64>() / valid.len() as f64;
            let var = valid.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>()
                / valid.len() as f64;
            out.min = Some(lo);
            out.max = Some(hi);
            out.mean = Some(mean);
            out.std = Some(var.sqrt());
            // Percentiles without a full sort: two selection passes.
            let p01 = ((valid.len() as f64 - 1.0) * 0.01).round().max(0.0) as usize;
            let p99 = ((valid.len() as f64 - 1.0) * 0.99).round().max(0.0) as usize;
            let (_, p01_ref, _) = valid.select_nth_unstable_by(p01, |a, b| {
                a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
            });
            out.p01 = Some(*p01_ref);
            let (_, p99_ref, _) = valid.select_nth_unstable_by(p99, |a, b| {
                a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
            });
            out.p99 = Some(*p99_ref);
        }

        // M4 keeps spikes and zero drift visible instead of averaging them away.
        let median_dt = chunks
            .iter()
            .map(|c| c.median_dt_ms.max(1))
            .min()
            .unwrap_or(1);
        let buckets = (max_points / 4).max(8);
        let segments = m4_downsample(
            &ts,
            &vs,
            0,
            *ts.first().unwrap_or(&0),
            *ts.last().unwrap_or(&0),
            buckets,
            median_dt * 2,
        );
        for seg in segments {
            for pt in seg.points {
                out.points.push((pt.t_ms, pt.value));
            }
        }
        out.points.truncate(max_points);
        Ok(out)
    }

    /// Seam positions of every spliced source, as normalized X + the recording's short date.
    /// The canvas paints a thin dashed rule here and labels it (`12.16 | 12.17`).
    pub fn segment_seams(&self, viewport: &ViewportState) -> Vec<(f64, String)> {
        let mut out = Vec::new();
        for entry in &self.session.sources {
            for (idx, seg) in entry.segments.iter().enumerate() {
                if idx == 0 {
                    continue;
                }
                let offset = entry.offset_ms.saturating_add(seg.display_offset_ms);
                let x = viewport.time_to_norm_x(seg.raw_t_start_ms.saturating_add(offset));
                if x > 0.0 && x < 1.0 {
                    out.push((x, format_epoch_ms_md(seg.raw_t_start_ms)));
                }
            }
        }
        out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    /// Chips for the per-source segment bar (date label + shift, in strip order).
    pub fn segment_chips(&self, source_idx: usize) -> Vec<SegmentChip> {
        let Some(entry) = self.session.sources.get(source_idx) else {
            return Vec::new();
        };
        entry
            .segments
            .iter()
            .enumerate()
            .map(|(idx, seg)| SegmentChip {
                index: idx,
                date_label: format_epoch_ms_md(seg.raw_t_start_ms),
                label: seg.display_name.clone(),
                offset_ms: seg.display_offset_ms,
                row_count: seg.row_count,
            })
            .collect()
    }

    /// Splice a new recording onto an existing source.
    ///
    /// Columns are aligned by normalized parameter name, the recording is laid after the
    /// current strip end with a small gap, and nothing is ever merged into one Parquet.
    /// Returns the number of parameters that aligned.
    pub fn attach_segment_to_source(
        &mut self,
        source_idx: usize,
        opts: IngestOptions,
    ) -> Result<usize> {
        if source_idx >= self.session.sources.len() || source_idx >= self.loaded.len() {
            return Err(anyhow::anyhow!("目标数据源不存在"));
        }
        let outcome = self.registry.ingest_cached(&self.paths, &opts, None)?;
        let meta = outcome.meta;

        let mut column_map: BTreeMap<String, String> = BTreeMap::new();
        for canonical in &self.loaded[source_idx].meta.columns {
            if canonical.normalized_key.is_empty() {
                continue;
            }
            if let Some(src) = meta
                .columns
                .iter()
                .find(|c| c.normalized_key == canonical.normalized_key)
            {
                column_map.insert(canonical.col_id.clone(), src.col_id.clone());
            }
        }
        if column_map.is_empty() {
            return Err(anyhow::anyhow!(
                "「{}」与目标数据源没有可对齐的参数列",
                meta.display_name
            ));
        }
        let aligned = column_map.len();
        let gap_ms = self.segment_gap_ms();
        let display_name = segment_display_name(&meta);

        self.session.sources[source_idx]
            .segments
            .push(SourceSegment {
                segment_id: Uuid::new_v4().to_string(),
                display_name: display_name.clone(),
                ingest: opts,
                raw_fingerprint: meta.fingerprint.clone(),
                raw_t_start_ms: meta.t_min_ms,
                raw_t_end_ms: meta.t_max_ms,
                row_count: meta.row_count,
                median_dt_ms: meta.median_dt_ms,
                display_offset_ms: 0,
                column_map: column_map.clone(),
            });
        self.loaded[source_idx].segments.push(LoadedSegment {
            meta: meta.clone(),
            active_parquet: meta.raw_parquet_path.clone(),
            cleaned_columns: HashSet::new(),
            column_map,
        });

        // Session and runtime segment lists must stay index-aligned: reorder + re-stitch
        // through the one function that touches both.
        self.recompact_source_segments(source_idx, gap_ms);
        self.reapply_cleaning(source_idx)?;
        self.reset_viewport();
        self.auto_scale_y();
        let count = self.session.sources[source_idx].segments.len();
        self.status_message = Some(format!(
            "已把「{}」拼接到数据源 · 共 {} 段 · {} 个参数对齐",
            meta.display_name, count, aligned
        ));
        Ok(aligned)
    }

    /// Delete one result card AND the curves it produced.
    ///
    /// Removing only the record leaves "ghost" curves on the canvas: the plot keeps painting
    /// derived layers whose card no longer exists, and they cannot be turned off from the UI.
    pub fn drop_result_card(&mut self, step_idx: usize) -> usize {
        if step_idx >= self.calc_steps.len() {
            return 0;
        }
        let removed = self.calc_steps.remove(step_idx);
        let mut dropped = 0usize;
        for layer in &removed.result.derived_layers {
            self.cache.invalidate_file(&layer.parquet_path);
            if self.session.derived_layers.iter().any(|l| l.run_id == layer.run_id) {
                self.session.derived_layers.retain(|l| l.run_id != layer.run_id);
                dropped += 1;
            }
        }
        self.refresh_stale_derived_flags();
        dropped
    }

    /// Clear every result card together with every curve they produced.
    pub fn clear_result_cards(&mut self) -> usize {
        let mut dropped = 0usize;
        for step in std::mem::take(&mut self.calc_steps) {
            for layer in &step.result.derived_layers {
                self.cache.invalidate_file(&layer.parquet_path);
                if self.session.derived_layers.iter().any(|l| l.run_id == layer.run_id) {
                    self.session.derived_layers.retain(|l| l.run_id != layer.run_id);
                    dropped += 1;
                }
            }
        }
        self.refresh_stale_derived_flags();
        dropped
    }

    /// Splice `path` onto `source_idx` with auto-detected header / time column.
    pub fn quick_attach_segment(&mut self, source_idx: usize, path: &Path) -> Result<usize> {
        let preview = self.registry.preview(path, None)?;
        let opts = IngestOptions {
            path: path.to_path_buf(),
            sheet_name: preview.selected_sheet,
            header_row: preview.detected_header_row,
            time_col: preview.detected_time_col,
            delimiter: preview.detected_delimiter,
            ..Default::default()
        };
        self.attach_segment_to_source(source_idx, opts)
    }

    /// Lay the segments of one source end to end (`gap_ms` apart) on the display clock.
    ///
    /// `session.segments` and `loaded.segments` are two views of the same recordings, so
    /// both are permuted by the SAME chronologic order — never one without the other.
    pub fn recompact_source_segments(&mut self, source_idx: usize, gap_ms: i64) {
        if source_idx >= self.session.sources.len() || source_idx >= self.loaded.len() {
            return;
        }
        let order: Vec<usize> = {
            let segs = &self.session.sources[source_idx].segments;
            let mut order: Vec<usize> = (0..segs.len()).collect();
            order.sort_by_key(|&i| (segs[i].raw_t_start_ms, segs[i].raw_t_end_ms));
            order
        };
        reorder_by(&mut self.session.sources[source_idx].segments, &order);
        reorder_by(&mut self.loaded[source_idx].segments, &order);
        self.session.sources[source_idx].recompact_segments(gap_ms);
        self.refresh_stale_derived_flags();
    }

    /// Fold an independent source into another one as extra SEGMENTS.
    ///
    /// Use when two files are really the same device across days / a continued haul: every
    /// recording of the donor becomes a segment of the target, aligned by normalized parameter
    /// name. Nothing is concatenated on disk — each recording keeps its own read-only raw
    /// Parquet and only gains the target's canonical column ids through `column_map` — so the
    /// two files stay separate while the UI sees ONE source, one curve list and one checkbox per
    /// parameter. The donor source is then removed. Returns how many recordings were moved
    /// together with the surviving segment / aligned-column counts.
    ///
    /// The target's cleaning pipeline is what runs afterwards, on every segment; a donor with
    /// its own enabled steps does not keep them (its recordings revert to raw + target rules).
    pub fn merge_source_into_segments(
        &mut self,
        target_idx: usize,
        donor_idx: usize,
    ) -> Result<MergeOutcome> {
        if target_idx >= self.session.sources.len() || target_idx >= self.loaded.len() {
            return Err(anyhow::anyhow!("目标数据源不存在"));
        }
        if donor_idx >= self.session.sources.len() || donor_idx >= self.loaded.len() {
            return Err(anyhow::anyhow!("待合并的数据源不存在"));
        }
        if target_idx == donor_idx {
            return Err(anyhow::anyhow!("不能把数据源合并到它自己"));
        }

        let target_id = self.session.sources[target_idx].source_id.clone();
        let target_name = self.session.sources[target_idx].display_name.clone();
        let donor_name = self.session.sources[donor_idx].display_name.clone();
        let donor_had_cleaning = self.session.sources[donor_idx]
            .cleaning
            .steps
            .iter()
            .any(|s| s.enabled);

        // Align by normalized parameter name: donor canonical id -> target canonical id.
        let target_cols: BTreeMap<String, String> = self.loaded[target_idx]
            .meta
            .columns
            .iter()
            .filter(|c| !c.normalized_key.is_empty())
            .map(|c| (c.normalized_key.clone(), c.col_id.clone()))
            .collect();
        let mut canonical_map: BTreeMap<String, String> = BTreeMap::new();
        for dcol in &self.loaded[donor_idx].meta.columns {
            if dcol.normalized_key.is_empty() {
                continue;
            }
            if let Some(tcol) = target_cols.get(&dcol.normalized_key) {
                canonical_map.insert(dcol.col_id.clone(), tcol.clone());
            }
        }
        if canonical_map.is_empty() {
            return Err(anyhow::anyhow!(
                "「{donor_name}」与「{target_name}」没有可对齐的同名参数列，无法合并成分段"
            ));
        }

        // Build the segments to move BEFORE touching the donor, so a failure leaves both
        // sources exactly as they were (no half-merged state to undo).
        let aligned = canonical_map.len();
        let mut pending: Vec<(SourceSegment, LoadedSegment)> = Vec::new();
        let donor_sessions = self.session.sources[donor_idx].segments.clone();
        let donor_runtime = self.loaded[donor_idx].segments.clone();
        for (sess_seg, mut loaded_seg) in donor_sessions.into_iter().zip(donor_runtime) {
            let mut new_map: BTreeMap<String, String> = BTreeMap::new();
            for (donor_col, target_col) in &canonical_map {
                // The file column this recording actually stores for that parameter.
                let file_col = loaded_seg.column_for(donor_col).to_string();
                let provided = loaded_seg.column_map.contains_key(donor_col)
                    || loaded_seg.meta.columns.iter().any(|c| &c.col_id == donor_col)
                    || loaded_seg.meta.columns.iter().any(|c| c.col_id == file_col);
                if provided {
                    new_map.insert(target_col.clone(), file_col);
                }
            }
            if new_map.is_empty() {
                continue; // this recording carries none of the aligned parameters
            }
            let mut sess_seg = sess_seg;
            sess_seg.column_map = new_map.clone();
            loaded_seg.column_map = new_map;
            pending.push((sess_seg, loaded_seg));
        }
        if pending.is_empty() {
            return Err(anyhow::anyhow!(
                "「{donor_name}」的分段都不含可对齐的参数列，无法合并"
            ));
        }
        let moved = pending.len();
        for (sess_seg, loaded_seg) in pending {
            self.session.sources[target_idx].segments.push(sess_seg);
            self.loaded[target_idx].segments.push(loaded_seg);
        }

        // The donor source is gone. Its Parquet stays cached (`purge_cache = false`): those
        // files are exactly what the target now reads from.
        self.remove_source_at(donor_idx, false);

        // Indices may have shifted with the removal, so work by id from here on.
        let Some(target_idx) = self
            .session
            .sources
            .iter()
            .position(|s| s.source_id == target_id)
        else {
            return Err(anyhow::anyhow!("合并后目标数据源丢失"));
        };
        let gap_ms = self.segment_gap_ms();
        self.recompact_source_segments(target_idx, gap_ms);
        self.reapply_cleaning(target_idx)?;
        // One logical source means one axis: no X2 row, no residual offset.
        if self.session.sources.len() == 1 {
            self.session.sources[0].offset_ms = 0;
            self.session.sources[0].axis_role = XAxisRole::X1Baseline;
            self.session.x1_baseline_source = Some(target_id.clone());
            self.session.x2_active_source = None;
            self.session.x2_locked = false;
            self.pre_drag_x2_offset = None;
        } else if self.session.x1_baseline_source.is_none() {
            self.session.x1_baseline_source = Some(target_id.clone());
        }
        self.clean_target_source_idx = target_idx;
        self.clean_target_cols.clear();
        self.active_segment_idx = 0;
        self.cached_table_page = None;
        self.reset_viewport();
        self.auto_scale_y();
        let count = self.session.sources[target_idx].segments.len();
        self.status_message = Some(format!(
            "已把「{donor_name}」并入「{target_name}」· 共 {count} 段 · {aligned} 个参数对齐{}",
            if donor_had_cleaning {
                "（原数据源的清洗规则未保留，改由目标数据源的规则统一执行）"
            } else {
                ""
            }
        ));
        Ok(MergeOutcome {
            source_id: target_id,
            moved_segments: moved,
            total_segments: count,
            aligned_columns: aligned,
        })
    }

    /// Nudge one segment's display shift (the dock's ±1s / ±0.1s buttons).
    pub fn nudge_segment_offset(&mut self, source_idx: usize, seg_idx: usize, delta_ms: i64) -> i64 {
        let current = self
            .session
            .sources
            .get(source_idx)
            .and_then(|s| s.segments.get(seg_idx))
            .map(|s| s.display_offset_ms);
        match current {
            Some(cur) => self.set_segment_offset(source_idx, seg_idx, cur.saturating_add(delta_ms)),
            None => 0,
        }
    }

    /// Set one segment's display shift outright (drag). The viewport only re-fits when the
    /// strip no longer fits, so mid-drag zoom stays where the user put it.
    pub fn set_segment_offset(&mut self, source_idx: usize, seg_idx: usize, offset_ms: i64) -> i64 {
        let Some(seg) = self
            .session
            .sources
            .get_mut(source_idx)
            .and_then(|s| s.segments.get_mut(seg_idx))
        else {
            return 0;
        };
        seg.display_offset_ms = offset_ms;
        let now = seg.display_offset_ms;
        self.refresh_stale_derived_flags();
        if let Some((lo, hi)) = self.total_strip_span() {
            if self.viewport.x_start_ms < lo || self.viewport.x_end_ms > hi {
                self.reset_viewport();
            }
        }
        now
    }

    /// Point the Data-Cleaning drawer at `src_idx` (clearing the multi-column target on switch).
    /// Called whenever the user touches a source in the sidebar or picks one of its curves.
    pub fn set_clean_target_source(&mut self, src_idx: usize) -> bool {
        if src_idx >= self.session.sources.len() {
            return false;
        }
        if self.clean_target_source_idx == src_idx {
            return false;
        }
        self.clean_target_source_idx = src_idx;
        self.clean_target_cols.clear();
        true
    }

    /// Same, but derived from a curve key (canvas click / legend click), so clicking a curve
    /// can never leave the drawer showing a different source's cleaning chain.
    ///
    /// Returns `true` when the key resolved to an imported source (the drawer now targets it,
    /// whether or not it already did); `false` for derived layers and unknown sources.
    pub fn set_clean_target_for_key(&mut self, key: &SeriesKey) -> bool {
        let Some(sid) = key.source_id() else {
            return false;
        };
        let Some(idx) = self
            .session
            .sources
            .iter()
            .position(|s| &s.source_id == sid)
        else {
            return false;
        };
        self.set_clean_target_source(idx);
        true
    }

    /// `(src_idx, display_name, enabled_steps)` for every source that actually has active
    /// cleaning rules — used by the drawer's empty state to offer a one-click switch.
    pub fn sources_with_enabled_cleaning(&self) -> Vec<(usize, String, usize)> {
        self.session
            .sources
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let n = s.cleaning.enabled_count();
                (n > 0).then(|| (i, s.display_name.clone(), n))
            })
            .collect()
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

/// Return the newly manufactured column (and its source column) produced by a cleaning op, if any.
/// Used by `reapply_cleaning` to register overlays and to prune dead columns afterwards.
fn cleaning_output_column(op: &CleaningOp) -> Option<(String, Option<String>)> {
    match op {
        CleaningOp::RollingFilter {
            column,
            output_col: Some(out),
            ..
        } => Some((out.clone(), Some(column.clone()))),
        CleaningOp::DerivedArithmetic {
            output_col,
            left_col,
            ..
        } => Some((output_col.clone(), Some(left_col.clone()))),
        CleaningOp::DerivedDiff {
            output_col,
            column,
            ..
        } => Some((output_col.clone(), Some(column.clone()))),
        CleaningOp::DerivedIntegral {
            output_col,
            column,
            ..
        } => Some((output_col.clone(), Some(column.clone()))),
        _ => None,
    }
}

/// Compact `Δt` rendering for the box-selection stat bar (`12.4s` / `3m 04.0s`).
/// Reorder both copies of a segment list with one chronologic permutation.
fn reorder_by<T: Clone>(items: &mut Vec<T>, order: &[usize]) {
    if items.len() != order.len() {
        return;
    }
    let snapshot: Vec<T> = items.clone();
    *items = order.iter().map(|&i| snapshot[i].clone()).collect();
}

fn demo_segment(opts: &IngestOptions, meta: &SourceMeta, display_offset_ms: i64) -> SourceSegment {
    SourceSegment {
        segment_id: Uuid::new_v4().to_string(),
        display_name: segment_display_name(meta),
        ingest: opts.clone(),
        raw_fingerprint: meta.fingerprint.clone(),
        raw_t_start_ms: meta.t_min_ms,
        raw_t_end_ms: meta.t_max_ms,
        row_count: meta.row_count,
        median_dt_ms: meta.median_dt_ms,
        display_offset_ms,
        column_map: BTreeMap::new(),
    }
}

/// Boundary-ruler label for a recording: `9.03 第二班` style, trimmed to stay readable.
fn segment_display_name(meta: &SourceMeta) -> String {
    let date = format_epoch_ms_md(meta.t_min_ms);
    let stem = meta
        .display_name
        .split(['/', '\\'])
        .next_back()
        .unwrap_or(&meta.display_name)
        .trim()
        .to_string();
    let stem: String = stem.chars().take(14).collect();
    if stem.is_empty() || stem == date {
        date
    } else {
        format!("{date} {stem}")
    }
}

/// Translate one cleaning step onto a segment's own column names. Returns `false` when the
/// recording does not carry the column the step needs — such a step simply cannot run there.
fn translate_op(op: &mut CleaningOp, seg: &LoadedSegment) -> bool {
    match op {
        CleaningOp::SubnormalToZero { columns, .. } | CleaningOp::ClampNegativeZero { columns } => {
            let had = !columns.is_empty();
            columns.retain_mut(|c| translate_name(seg, c));
            !had || !columns.is_empty()
        }
        CleaningOp::TrimEdges { .. } => true,
        CleaningOp::BoundsFilter { column, .. } => translate_name(seg, column),
        CleaningOp::RollingFilter {
            column, output_col, ..
        } => {
            if !translate_name(seg, column) {
                return false;
            }
            if let Some(out) = output_col.as_mut() {
                let _ = translate_name(seg, out);
            }
            true
        }
        CleaningOp::SpikeRemoval { column, .. } => translate_name(seg, column),
        CleaningOp::DerivedArithmetic {
            output_col,
            left_col,
            right_col,
            ..
        } => {
            if !translate_name(seg, left_col) {
                return false;
            }
            if let Some(right) = right_col.as_mut() {
                if !translate_name(seg, right) {
                    return false;
                }
            }
            let _ = translate_name(seg, output_col);
            true
        }
        CleaningOp::DerivedDiff {
            output_col, column, ..
        } => {
            if !translate_name(seg, column) {
                return false;
            }
            let _ = translate_name(seg, output_col);
            true
        }
        CleaningOp::DerivedIntegral {
            output_col, column, ..
        } => {
            if !translate_name(seg, column) {
                return false;
            }
            let _ = translate_name(seg, output_col);
            true
        }
    }
}

/// Canonical column name -> the name this segment stores (identity when unchanged).
fn translate_name(seg: &LoadedSegment, name: &mut String) -> bool {
    if let Some(target) = seg.column_map.get(name) {
        *name = target.clone();
        return true;
    }
    seg.meta.columns.iter().any(|c| &c.col_id == name)
}

/// One pipeline per segment: same operations, this recording's own column names.
fn translate_cleaning(pipeline: &CleaningPipeline, seg: &LoadedSegment) -> CleaningPipeline {
    let mut out = CleaningPipeline {
        steps: Vec::with_capacity(pipeline.steps.len()),
    };
    for step in &pipeline.steps {
        if !step.enabled {
            out.steps.push(step.clone());
            continue;
        }
        let mut translated = step.clone();
        if translate_op(&mut translated.op, seg) {
            out.steps.push(translated);
        }
    }
    out
}

/// Table page that walks every segment as one continuous table.
fn read_spliced_table_page(
    entry: &SourceSessionEntry,
    loaded: &LoadedSource,
    start_row: usize,
    limit: usize,
) -> Result<TablePage> {
    let total_rows: u64 = loaded.segments.iter().map(|s| s.meta.row_count).sum();
    let mut order: Vec<usize> = (0..loaded.segments.len()).collect();
    order.sort_by_key(|&i| loaded.segments[i].meta.t_min_ms);

    let mut columns: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut remaining = limit;
    let mut cursor = start_row;
    for seg_idx in order {
        if remaining == 0 {
            break;
        }
        let seg = &loaded.segments[seg_idx];
        let rows_in = seg.meta.row_count as usize;
        if cursor >= rows_in {
            cursor -= rows_in;
            continue;
        }
        let offset_ms = entry.offset_ms.saturating_add(
            entry
                .segments
                .get(seg_idx)
                .map(|s| s.display_offset_ms)
                .unwrap_or(0),
        );
        let take = remaining.min(rows_in - cursor);
        let page = ColumnLruCache::read_table_page(&seg.active_parquet, cursor, take, offset_ms)?;
        if columns.is_empty() {
            columns = page.columns.clone();
        }
        // A spliced recording may name its columns differently: project its cells onto the
        // canonical header so one table stays readable across the seam.
        let projection: Vec<Option<usize>> = columns
            .iter()
            .map(|h| {
                let stored = seg.column_for(h);
                page.columns.iter().position(|c| c == stored)
            })
            .collect();
        for row in page.rows {
            let cells = projection
                .iter()
                .map(|idx| {
                    idx.and_then(|i| row.get(i).cloned())
                        .unwrap_or_else(|| "—".to_string())
                })
                .collect();
            rows.push(cells);
        }
        remaining -= take;
        cursor = 0;
    }
    Ok(TablePage {
        columns,
        total_rows,
        start_row: start_row as u64,
        rows,
    })
}

pub fn format_duration_ms(duration_ms: i64) -> String {
    let secs = (duration_ms.max(0) as f64) / 1000.0;
    if secs >= 3600.0 {
        let h = (secs / 3600.0).floor() as i64;
        format!("{h}h {:04.1}s", secs - (h as f64) * 3600.0)
    } else if secs >= 60.0 {
        let m = (secs / 60.0).floor() as i64;
        format!("{m}m {:04.1}s", secs - (m as f64) * 60.0)
    } else {
        format!("{secs:.1}s")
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
        // Excel two-column paste carries BOM/CR and often a header row; drop a row whose
        // first cell is not a number instead of failing the whole paste.
        let parts: Vec<&str> = trimmed
            .trim_start_matches('\u{feff}')
            .split([',', '，', '\t', ' '])
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() < 2 {
            anyhow::bail!("手动数据格式错误: \"{trimmed}\"，请使用 `a, b`（如 `45.0, 0.02; 47.0, 0.09`）");
        }
        let (Ok(x), Ok(y)) = (parts[0].parse::<f64>(), parts[1].parse::<f64>()) else {
            // A header like `a\tb` or `温度\t信号` is a label, not a data error.
            if pts.is_empty() && (parts[0].parse::<f64>().is_err() || parts[1].parse::<f64>().is_err()) {
                continue;
            }
            anyhow::bail!("无法解析数值: \"{}\"", trimmed);
        };
        pts.push(ManualPoint { x, y, label: None });
    }
    if pts.len() < 3 {
        anyhow::bail!("手动标定至少需要 3 组 (a, b) 数据点（当前 {} 组）", pts.len());
    }
    Ok(pts)
}

/// Headless integration tests for the interaction surfaces that cannot be exercised without
/// a real pointer: box-selection statistics, append splicing, derived-column lifecycle and
/// X2 reassignment. They drive the very same `WorkbenchState` methods the UI clicks into.
#[cfg(test)]
mod interaction_tests {
    use super::*;
    use myplot_contract::calc::TimeWindow;
    use myplot_contract::cleaning::{CleaningOp, CleaningPipeline, CleaningStep};

    struct TempRoots {
        dir: PathBuf,
    }

    impl TempRoots {
        fn new(tag: &str) -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "myplot-test-{tag}-{}-{stamp}",
                std::process::id()
            ));
            let _ = std::fs::create_dir_all(&dir);
            Self { dir }
        }

        fn paths(&self) -> AppPaths {
            AppPaths::from_roots(self.dir.join("cache"), self.dir.join("config"))
        }
    }

    impl Drop for TempRoots {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const T0_MS: i64 = 1_797_552_000_000;

    /// Write a 1 Hz CSV segment. `value_at(i)` produces the sample value for local row `i`.
    fn write_segment(
        roots: &TempRoots,
        name: &str,
        start_ms: i64,
        rows: usize,
        extra_cols: bool,
        value_at: impl Fn(usize) -> f64,
    ) -> PathBuf {
        let path = roots.dir.join(name);
        let mut lines = String::new();
        if extra_cols {
            lines.push_str("Time,Ramp,Ambient\n");
        } else {
            lines.push_str("Time,Ramp\n");
        }
        for i in 0..rows {
            let t = start_ms + (i as i64) * 1000;
            if extra_cols {
                lines.push_str(&format!("{t},{},{}\n", value_at(i), 22.5));
            } else {
                lines.push_str(&format!("{t},{}\n", value_at(i)));
            }
        }
        std::fs::write(&path, lines).expect("write csv segment");
        path
    }

    fn ingest_opts(path: &Path) -> IngestOptions {
        let mut opts = IngestOptions::default();
        opts.path = path.to_path_buf();
        opts.header_row = 0;
        opts.time_col = 0;
        opts
    }

    fn fresh_state(roots: &TempRoots) -> WorkbenchState {
        WorkbenchState::initialize_with_paths(roots.paths(), &[])
    }

    fn step(id: &str, op: CleaningOp) -> CleaningStep {
        CleaningStep {
            id: id.to_string(),
            enabled: true,
            label: id.to_string(),
            op,
        }
    }

    /// Excel two-column paste: a header row and CR/BOM noise must not abort the paste.
    #[test]
    fn manual_pairs_accept_excel_two_column_paste() {
        let raw = "\u{feff}a\tb\r\n45,0.02\r\n47.5\t0.09\r\n50 0.13\r\n";
        let pts = parse_manual_pairs(raw).expect("excel paste");
        assert_eq!(pts.len(), 3, "header row is not a data point");
        assert!((pts[0].x - 45.0).abs() < 1e-9 && (pts[0].y - 0.02).abs() < 1e-9);
        assert!((pts[2].x - 50.0).abs() < 1e-9 && (pts[2].y - 0.13).abs() < 1e-9);
        // A broken data row still reports a real error instead of being silently dropped.
        assert!(parse_manual_pairs("45,0.02\nbad,row\n47,0.09\n50,0.13").is_err());
    }

    /// The drawer's scope switcher decides which window the algorithm actually sees.
    #[test]
    fn calc_scope_switcher_resolves_the_expected_window() {
        let roots = TempRoots::new("calc-scope");
        let mut st = fresh_state(&roots);
        st.viewport.x_start_ms = 1_000;
        st.viewport.x_end_ms = 9_000;
        st.session.work_window = Some(TimeWindow::normalized(3_000, 5_000));

        st.calc_scope = CalcScope::Full;
        assert!(st.calc_window().is_none());
        st.calc_scope = CalcScope::Viewport;
        let w = st.calc_window().expect("viewport window");
        assert_eq!((w.t_start_ms, w.t_end_ms), (1_000, 9_000));
        st.calc_scope = CalcScope::WorkWindow;
        let w = st.calc_window().expect("work window");
        assert_eq!((w.t_start_ms, w.t_end_ms), (3_000, 5_000));

        // 「框选区间」 without a frame degrades to the viewport instead of the whole series.
        st.session.work_window = None;
        let w = st.calc_window().expect("viewport fallback");
        assert_eq!((w.t_start_ms, w.t_end_ms), (1_000, 9_000));
    }

    /// A second recording of the SAME device joins the existing source as its own segment:
    /// no extra source, no merged Parquet, one column set.
    #[test]
    fn spliced_recording_joins_the_source_as_its_own_segment() {
        let roots = TempRoots::new("splice");
        let mut st = fresh_state(&roots);

        let a = write_segment(&roots, "a.csv", T0_MS, 120, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&a)).expect("import a");
        let b = write_segment(&roots, "b.csv", T0_MS + 300_000, 120, false, |i| i as f64);
        let opts_b = ingest_opts(&b);

        let gap_before = st.segment_gap_ms();
        st.attach_segment_to_source(0, opts_b).expect("splice b");

        assert_eq!(st.session.sources.len(), 1, "splicing must not create a new source");
        assert_eq!(st.session.sources[0].segments.len(), 2);
        assert_eq!(st.loaded[0].segments.len(), 2);
        assert_eq!(
            st.session.sources[0].segments[0].raw_t_start_ms, T0_MS,
            "earliest recording anchors the strip"
        );

        // Segment 2 sits right after segment 1 plus a visible gap, not on its raw clock.
        let off = st.session.sources[0].offset_ms;
        let seg1_span = st.session.sources[0].segments[0].plot_span(off);
        let seg2_span = st.session.sources[0].segments[1].plot_span(off);
        assert_eq!(
            seg2_span.0,
            seg1_span.1 + gap_before,
            "segment 2 starts one gap after segment 1 ends"
        );

        let span = st.session.sources[0].plot_span().expect("strip span");
        assert_eq!(span.0, T0_MS);
        assert_eq!(span.1, seg2_span.1);

        // Nothing was hard-merged: each segment still reads its own Parquet.
        let chunks = column_chunks(&st.session.sources[0], &st.loaded[0], "Ramp");
        assert_eq!(chunks.len(), 2);
        assert_ne!(
            chunks[0].parquet_path, chunks[1].parquet_path,
            "segments must keep independent Parquet files"
        );
        assert!(chunks[1].display_offset_ms < 0, "cross-gap clock is folded, not stretched");
    }

    /// Per-segment micro-adjust moves exactly one recording, and 紧凑衔接 puts it back.
    #[test]
    fn segment_nudge_moves_one_recording_and_recompact_restores_the_seam() {
        let roots = TempRoots::new("seg-nudge");
        let mut st = fresh_state(&roots);
        let a = write_segment(&roots, "a.csv", T0_MS, 120, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&a)).expect("import a");
        let b = write_segment(&roots, "b.csv", T0_MS + 300_000, 120, false, |i| i as f64);
        st.attach_segment_to_source(0, ingest_opts(&b)).expect("splice b");

        let before = st.session.sources[0].segments[1].display_offset_ms;
        st.nudge_segment_offset(0, 1, 1_000);
        assert_eq!(st.session.sources[0].segments[1].display_offset_ms, before + 1_000);
        assert_eq!(
            st.session.sources[0].segments[0].display_offset_ms, 0,
            "other segments stay put"
        );

        let gap = st.segment_gap_ms();
        st.recompact_source_segments(0, gap);
        let off = st.session.sources[0].offset_ms;
        let s1 = st.session.sources[0].segments[0].plot_span(off);
        let s2 = st.session.sources[0].segments[1].plot_span(off);
        assert_eq!(
            s2.0,
            s1.1 + gap,
            "紧凑衔接 lays the second recording exactly one gap after the first"
        );
        assert_eq!(st.session.sources[0].segments[0].display_offset_ms, 0);
    }

    /// Cleaning runs per recording: ops are renamed onto that segment's own column spelling,
    /// and ops whose column the recording does not carry are dropped instead of failing.
    #[test]
    fn cleaning_steps_are_translated_per_segment() {
        let roots = TempRoots::new("clean-translate");
        let path = roots.dir.join("b.csv");
        let mut lines = String::from("Time,Ramp (A),Ambient\n");
        for i in 0..8 {
            let t = T0_MS + i * 1000;
            lines.push_str(&format!("{t},{},22.5\n", i as f64));
        }
        std::fs::write(&path, lines).expect("write csv");
        let meta = {
            let mut st = fresh_state(&roots);
            st.ingest_with_options(ingest_opts(&path)).expect("import");
            st.loaded[0].meta.clone()
        };
        let mut seg = LoadedSegment::from_meta(meta);
        seg.column_map
            .insert("Ramp".to_string(), "Ramp (A)".to_string());

        let pipeline = CleaningPipeline {
            steps: vec![
                step(
                    "bounds",
                    CleaningOp::BoundsFilter {
                        column: "Ramp".into(),
                        min: Some(-1.0),
                        max: Some(1_000.0),
                        action: BoundsAction::SetNull,
                    },
                ),
                step(
                    "missing",
                    CleaningOp::SpikeRemoval {
                        column: "不存在".into(),
                        method: OutlierMethod::Sigma3,
                        factor: None,
                    },
                ),
            ],
        };
        let translated = translate_cleaning(&pipeline, &seg);
        assert_eq!(translated.steps.len(), 1, "the step for a missing column is dropped");
        match &translated.steps[0].op {
            CleaningOp::BoundsFilter { column, .. } => {
                assert_eq!(column, "Ramp (A)", "renamed to the recording's own spelling")
            }
            other => panic!("unexpected op: {other:?}"),
        }
    }

    /// Requirement 1: a genuinely different device keeps a second independent source.
    #[test]
    fn independent_source_keeps_its_own_offset_and_x2_slot() {
        let roots = TempRoots::new("two-sources");
        let mut st = fresh_state(&roots);

        let a = write_segment(&roots, "a.csv", T0_MS, 120, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&a)).expect("import a");
        let b = write_segment(&roots, "b.csv", T0_MS + 300_000, 120, true, |i| i as f64 * 2.0);
        st.ingest_with_options(ingest_opts(&b)).expect("import b");

        assert_eq!(st.session.sources.len(), 2);
        let sid_b = st.session.sources[1].source_id.clone();
        st.session.x2_active_source = Some(sid_b.clone());
        st.session.sources[1].offset_ms = 4_200;

        assert_eq!(st.session.sources[0].offset_ms, 0, "baseline stays at offset 0");
        assert_eq!(st.session.sources[1].offset_ms, 4_200);
        let cols_a: Vec<String> = st.session.sources[0]
            .visible_columns
            .keys()
            .cloned()
            .collect();
        let cols_b: Vec<String> = st.session.sources[1]
            .visible_columns
            .keys()
            .cloned()
            .collect();
        assert_ne!(cols_a, cols_b, "independent sources keep their own column sets");
    }

    /// Requirement 2: the floating bar's Δt / mean / min / max must describe the visible
    /// samples inside the selected window (and only those).
    #[test]
    fn selection_stats_cover_visible_samples_inside_the_window() {
        let roots = TempRoots::new("stats");
        let mut st = fresh_state(&roots);

        let csv = write_segment(&roots, "ramp.csv", T0_MS, 100, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&csv)).expect("import ramp");

        // Import leaves every column unchecked: nothing to report yet.
        assert!(st.compute_selection_stats(window_ms(T0_MS, T0_MS + 9_000)).is_none());

        let key = st.session.sources[0]
            .visible_columns
            .keys()
            .next()
            .cloned()
            .expect("imported column");
        if let Some(cfg) = st.session.sources[0].visible_columns.get_mut(&key) {
            cfg.visible = true;
        }

        // Rows 0..=99 are 1000 ms apart: a 9 s window contains row 0..=9 (values 0..=9).
        let stats = st
            .compute_selection_stats(window_ms(T0_MS, T0_MS + 9_000))
            .expect("stats for the selected window");
        assert_eq!(stats.duration_ms, 9_000);
        assert_eq!(stats.point_count, 10);
        assert_eq!(stats.series_count, 1);
        assert!((stats.mean - 4.5).abs() < 1e-9, "mean was {}", stats.mean);
        assert!((stats.min - 0.0).abs() < 1e-9);
        assert!((stats.max - 9.0).abs() < 1e-9);

        // Hiding the curve must make the same window report nothing.
        if let Some(cfg) = st.session.sources[0].visible_columns.get_mut(&key) {
            cfg.visible = false;
        }
        assert!(st.compute_selection_stats(window_ms(T0_MS, T0_MS + 9_000)).is_none());
    }

    /// Requirement 5: a cleaning step that outputs a NEW column must show up immediately,
    /// and must be pruned everywhere once the step is deleted.
    #[test]
    fn manufactured_column_registers_then_prunes_when_step_is_deleted() {
        let roots = TempRoots::new("derived");
        let mut st = fresh_state(&roots);

        let csv = write_segment(&roots, "ramp.csv", T0_MS, 200, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&csv)).expect("import ramp");
        let source_col = st.session.sources[0]
            .visible_columns
            .keys()
            .next()
            .cloned()
            .expect("imported column");

        let out_col = "Ramp_平滑平均5";
        st.session.sources[0].cleaning = CleaningPipeline {
            steps: vec![CleaningStep {
                id: "sma".into(),
                enabled: true,
                label: "滑动平均".into(),
                op: CleaningOp::RollingFilter {
                    column: source_col.clone(),
                    kind: myplot_contract::cleaning::RollingKind::Mean,
                    window_size: 5.0,
                    unit: myplot_contract::cleaning::WindowUnit::Points,
                    output_col: Some(out_col.to_string()),
                },
            }],
        };
        st.reapply_cleaning(0).expect("apply cleaning");

        let meta_ids: Vec<String> = st.loaded[0].meta.columns.iter().map(|c| c.col_id.clone()).collect();
        assert!(meta_ids.contains(&out_col.to_string()), "column meta registered: {meta_ids:?}");
        let cfg = st.session.sources[0]
            .visible_columns
            .get(out_col)
            .expect("new column visible config");
        assert!(cfg.visible, "a freshly manufactured column must be visible");
        assert!(cfg.dashed, "derived overlay must be dashed");
        let base = st.session.sources[0]
            .visible_columns
            .get(&source_col)
            .expect("source column config");
        assert_eq!(cfg.y_axis, base.y_axis, "must inherit the source Y axis");
        assert_ne!(cfg.color_hex, base.color_hex, "must not reuse the source colour");

        // Deleting the step must remove the column from meta and from the visible set.
        st.session.sources[0].cleaning = CleaningPipeline::default();
        st.reapply_cleaning(0).expect("clear cleaning");
        assert!(
            !st.loaded[0].meta.columns.iter().any(|c| c.col_id == out_col),
            "dead derived column must be pruned from column meta"
        );
        assert!(
            !st.session.sources[0].visible_columns.contains_key(out_col),
            "dead derived column must be pruned from visible columns"
        );
    }

    /// Requirement 1: dropping back to one source must drop the whole X2 alignment row state.
    #[test]
    fn closing_a_source_resets_x2_for_a_single_source_project() {
        let roots = TempRoots::new("close");
        let mut st = fresh_state(&roots);

        let a = write_segment(&roots, "a.csv", T0_MS, 60, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&a)).expect("import a");
        let b = write_segment(&roots, "b.csv", T0_MS + 120_000, 60, true, |i| i as f64);
        st.ingest_with_options(ingest_opts(&b)).expect("import b");
        assert_eq!(st.session.sources.len(), 2);
        st.session.x2_locked = true;

        st.close_source(1);

        assert_eq!(st.session.sources.len(), 1);
        assert_eq!(st.session.x2_active_source, None, "no alignment row without a 2nd source");
        assert!(!st.session.x2_locked, "the lock dies with the alignment row");
        assert_eq!(st.session.sources[0].offset_ms, 0);
        assert_eq!(
            st.session.sources[0].axis_role,
            myplot_contract::ids::XAxisRole::X1Baseline
        );
        assert_eq!(
            st.session.x1_baseline_source,
            Some(st.session.sources[0].source_id.clone())
        );
    }
    /// Requirement 2 (part 2): touching a source in the sidebar / clicking one of its curves
    /// must re-target the cleaning drawer, and switching sources must clear the column target.
    #[test]
    fn clean_target_follows_sidebar_and_canvas_interaction() {
        let roots = TempRoots::new("clean-target");
        let mut st = fresh_state(&roots);

        let a = write_segment(&roots, "a.csv", T0_MS, 60, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&a)).expect("import a");
        let b = write_segment(&roots, "b.csv", T0_MS + 120_000, 60, true, |i| i as f64);
        st.ingest_with_options(ingest_opts(&b)).expect("import b");
        // Importing the second file leaves the drawer on the newest source.
        assert_eq!(st.clean_target_source_idx, 1);

        let col = st.session.sources[0]
            .visible_columns
            .keys()
            .next()
            .cloned()
            .expect("column of source A");
        st.clean_target_cols = vec![col.clone()];

        // Clicking a column of source A (checkbox / label) re-targets the drawer...
        assert!(st.set_clean_target_source(0));
        assert_eq!(st.clean_target_source_idx, 0);
        assert!(st.clean_target_cols.is_empty(), "switching source clears the column target");

        // ...and clicking one of B's curves on the canvas does the same.
        let key = SeriesKey::source(st.session.sources[1].source_id.clone(), col.clone());
        assert!(st.set_clean_target_for_key(&key), "a curve key resolves to its source");
        assert_eq!(st.clean_target_source_idx, 1);
        // A derived-layer key has no source, so it must not move the drawer at all.
        assert!(!st.set_clean_target_for_key(&SeriesKey::derived(DerivedRunId::new("run_1"), col.clone())));
        assert_eq!(st.clean_target_source_idx, 1);

        // No-op cases must not clear the user's column selection.
        st.clean_target_cols = vec![col.clone()];
        assert!(!st.set_clean_target_source(1), "same source is a no-op");
        assert_eq!(st.clean_target_cols, vec![col]);
        assert!(!st.set_clean_target_source(99), "out of range is a no-op");
        assert_eq!(st.clean_target_source_idx, 1);
    }

    /// The drawer's empty state must be able to name the sources that DO carry active rules.
    #[test]
    fn enabled_cleaning_sources_are_reported_for_the_empty_state() {
        let roots = TempRoots::new("enabled-clean");
        let mut st = fresh_state(&roots);
        let a = write_segment(&roots, "a.csv", T0_MS, 120, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&a)).expect("import a");
        assert!(st.sources_with_enabled_cleaning().is_empty());

        st.session.sources[0].cleaning = CleaningPipeline {
            steps: vec![CleaningStep {
                id: "trim".into(),
                enabled: true,
                label: "去首尾".into(),
                op: CleaningOp::TrimEdges {
                    head_rows: 2,
                    tail_rows: 2,
                },
            }],
        };
        st.reapply_cleaning(0).expect("apply");
        let reported = st.sources_with_enabled_cleaning();
        assert_eq!(reported.len(), 1);
        assert_eq!(reported[0].0, 0);
        assert_eq!(reported[0].2, 1, "one enabled step");
    }

    /// The canvas caches its curve `Path`s against `scene_revision`; if that fingerprint missed a
    /// change, the plot would silently keep painting stale geometry.
    #[test]
    fn scene_revision_tracks_every_pixel_affecting_change() {
        let roots = TempRoots::new("revision");
        let mut st = fresh_state(&roots);
        let a = write_segment(&roots, "a.csv", T0_MS, 120, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&a)).expect("import a");

        let base = st.scene_revision();
        let col = st.session.sources[0]
            .visible_columns
            .keys()
            .next()
            .cloned()
            .expect("column");

        // Unchecking a column changes what is painted.
        if let Some(cfg) = st.session.sources[0].visible_columns.get_mut(&col) {
            cfg.visible = true;
        }
        assert_ne!(base, st.scene_revision(), "visibility must change the revision");

        let after_vis = st.scene_revision();
        st.session.sources[0].offset_ms = 7_000;
        assert_ne!(after_vis, st.scene_revision(), "X2 offset must change the revision");

        let after_offset = st.scene_revision();
        st.viewport.zoom_x(0.5, 0.5);
        assert_ne!(after_offset, st.scene_revision(), "viewport must change the revision");

        // A colour change alone also repaints.
        let after_vp = st.scene_revision();
        if let Some(cfg) = st.session.sources[0].visible_columns.get_mut(&col) {
            cfg.color_hex = "#FF0000".into();
        }
        assert_ne!(after_vp, st.scene_revision(), "colour must change the revision");
    }

    /// Requirement: two independently imported files of the SAME device must be foldable into
    /// ONE logical source with two segments — one curve list, one checkbox per parameter —
    /// while each recording keeps its own read-only raw Parquet on disk.
    #[test]
    fn merge_folds_two_sources_into_one_segmented_source() {
        let roots = TempRoots::new("merge");
        let mut st = fresh_state(&roots);

        let a = write_segment(&roots, "a.csv", T0_MS, 120, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&a)).expect("import a");
        let b = write_segment(&roots, "b.csv", T0_MS + 300_000, 120, false, |i| i as f64 * 2.0);
        st.ingest_with_options(ingest_opts(&b)).expect("import b");

        assert_eq!(st.session.sources.len(), 2, "two files start out as two sources");
        let raw_a = st.loaded[0].segments[0].meta.raw_parquet_path.clone();
        let raw_b = st.loaded[1].segments[0].meta.raw_parquet_path.clone();
        assert_ne!(raw_a, raw_b, "each import writes its own raw Parquet");

        // Target source 0 carries one cleaning rule; it must end up running on BOTH segments.
        let col = st.session.sources[0]
            .visible_columns
            .keys()
            .next()
            .cloned()
            .expect("imported column");
        st.session.sources[0].cleaning = CleaningPipeline {
            steps: vec![step(
                "bounds",
                CleaningOp::BoundsFilter {
                    column: col.clone(),
                    min: Some(0.0),
                    max: Some(1_000.0),
                    action: BoundsAction::SetNull,
                },
            )],
        };
        st.reapply_cleaning(0).expect("apply cleaning to the target first");

        let gap_before = st.segment_gap_ms();
        let merged = st.merge_source_into_segments(0, 1).expect("merge b into a");
        assert_eq!(merged.moved_segments, 1, "one recording was folded in");
        assert_eq!(merged.total_segments, 2, "the surviving source reports two segments");
        assert_eq!(
            merged.aligned_columns, 1,
            "the shared `Ramp` parameter is the one that aligned"
        );
        assert_eq!(merged.source_id, st.session.sources[0].source_id);

        assert_eq!(st.session.sources.len(), 1, "the donor source is gone");
        assert_eq!(st.session.sources[0].segments.len(), 2, "one source, two segments");
        assert_eq!(st.loaded[0].segments.len(), 2, "runtime segments stay index-aligned");

        // Raw Parquet files are still two independent files, both readable.
        let seg0_raw = st.loaded[0].segments[0].meta.raw_parquet_path.clone();
        let seg1_raw = st.loaded[0].segments[1].meta.raw_parquet_path.clone();
        assert_ne!(seg0_raw, seg1_raw, "the recordings are never merged into one file");
        assert!(seg0_raw.exists() && seg1_raw.exists(), "both raw Parquets survive");

        // Segments are ordered chronologically and laid `gap` apart on the display clock.
        let segs = &st.session.sources[0].segments;
        assert!(segs[0].raw_t_start_ms < segs[1].raw_t_start_ms, "a then b");
        assert_eq!(segs[0].display_offset_ms, 0, "earliest segment anchors the strip");
        assert_eq!(
            segs[1].raw_t_start_ms + segs[1].display_offset_ms,
            segs[0].raw_t_end_ms + gap_before,
            "b starts exactly one gap after a ends"
        );

        // Every parameter of the folded recording maps onto the target's canonical column id.
        assert_eq!(
            st.loaded[0].segments[1].column_for(&col),
            "Ramp",
            "the second recording is read through the target's column id"
        );

        // Cleaning ran on both segments, not just the first one.
        for (idx, seg) in st.loaded[0].segments.iter().enumerate() {
            assert_ne!(
                seg.active_parquet, seg.meta.raw_parquet_path,
                "segment {idx} must read a cleaned copy"
            );
            assert!(seg.active_parquet.exists(), "segment {idx} cleaned Parquet exists");
        }

        // A single logical source has no X2 alignment track left.
        assert!(st.session.x2_active_source.is_none());
        assert_eq!(st.session.sources[0].offset_ms, 0);
    }

    /// A donor whose parameters share no normalized name with the target must be refused,
    /// and must still be there afterwards (no half-merged state).
    #[test]
    fn merge_without_aligned_columns_keeps_both_sources() {
        let roots = TempRoots::new("merge-mismatch");
        let mut st = fresh_state(&roots);

        let a = write_segment(&roots, "a.csv", T0_MS, 60, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&a)).expect("import a");

        let foreign = roots.dir.join("foreign.csv");
        let mut body = String::from("Time,Other\n");
        for i in 0..60 {
            body.push_str(&format!("{},{}\n", T0_MS + (i as i64) * 1000, i as f64));
        }
        std::fs::write(&foreign, body).expect("write foreign csv");
        st.ingest_with_options(ingest_opts(&foreign))
            .expect("import foreign");
        assert_eq!(st.session.sources.len(), 2);

        let err = st
            .merge_source_into_segments(0, 1)
            .expect_err("no shared parameter");
        assert!(err.to_string().contains("没有可对齐的同名参数列"), "{err}");
        assert_eq!(st.session.sources.len(), 2, "the donor is NOT removed");
        assert_eq!(st.loaded[1].segments.len(), 1, "donor keeps its recording");
        assert_eq!(st.session.sources[0].segments.len(), 1, "target is untouched");
    }

    /// Requirement: the import dialog itself can send the picked file straight into an existing
    /// source, so "import two files" is one click away from "one source, two segments".
    #[test]
    fn import_modal_can_splice_into_an_existing_source() {
        let roots = TempRoots::new("modal-splice");
        let mut st = fresh_state(&roots);

        let a = write_segment(&roots, "a.csv", T0_MS, 100, false, |i| i as f64);
        st.ingest_with_options(ingest_opts(&a)).expect("import a");
        assert_eq!(st.session.sources.len(), 1);

        let b = write_segment(&roots, "b.csv", T0_MS + 400_000, 100, false, |i| i as f64);
        st.open_import_preview(&b, None);
        {
            let modal = st.import_modal.as_mut().expect("preview modal opens");
            modal.intent = ImportIntent::SpliceTo(0);
            // The dialog's own choices are what gets ingested.
            modal.header_row = 0;
            modal.time_col = 0;
        }
        st.confirm_import_modal().expect("confirm splice import");

        assert_eq!(st.session.sources.len(), 1, "no second source was created");
        assert_eq!(st.session.sources[0].segments.len(), 2, "it became a second segment");
        assert_eq!(st.loaded[0].segments.len(), 2);
        assert_eq!(
            st.loaded[0].segments[1].column_for("Ramp"),
            "Ramp",
            "the dialog import was aligned onto the existing column ids"
        );
    }

    fn window_ms(start: i64, end: i64) -> TimeWindow {
        TimeWindow {
            t_start_ms: start,
            t_end_ms: end,
        }
    }
}
