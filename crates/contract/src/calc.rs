use crate::ids::{DerivedRunId, SeriesKey, YAxisSlot};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Four built-in calculation tabs + external script plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalcTab {
    TempComp,
    CumCompare,
    Correlation,
    Deviation,
    /// Steady-state / zero-drift assessment (mean, σ, P-P, CV, least-squares drift rate).
    Stability,
    Plugin,
}

impl CalcTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::TempComp => "温度补偿",
            Self::CumCompare => "累计比对",
            Self::Correlation => "相关系数",
            Self::Deviation => "偏差分析",
            Self::Stability => "稳态与零漂",
            Self::Plugin => "插件",
        }
    }
}

/// Equal input abstraction: Curve source OR Manual measured points.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "input_kind", rename_all = "snake_case")]
pub enum CalcInput {
    Curve {
        series: SeriesKey,
        /// Optional friendly label.
        label: String,
    },
    Manual {
        label: String,
        points: Vec<ManualPoint>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualPoint {
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub label: Option<String>,
}

/// A manually recorded batch / weighing segment bound to a canvas time window.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualSegment {
    pub id: String,
    pub name: String,
    /// Aligned timeline window [t_start_ms, t_end_ms] on X1 baseline.
    pub t_start_ms: i64,
    pub t_end_ms: i64,
    /// Optional manually weighed reference mass/total for this segment.
    pub manual_ref_value: Option<f64>,
}

/// Explicit aligned work range on X1 baseline (never silently intersect raw timestamps).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeWindow {
    pub t_start_ms: i64,
    pub t_end_ms: i64,
}

impl TimeWindow {
    pub fn normalized(a: i64, b: i64) -> Self {
        if a <= b {
            Self {
                t_start_ms: a,
                t_end_ms: b,
            }
        } else {
            Self {
                t_start_ms: b,
                t_end_ms: a,
            }
        }
    }

    pub fn duration_ms(self) -> i64 {
        (self.t_end_ms - self.t_start_ms).max(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolyDegree {
    Linear,
    Quadratic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TempCompMode {
    /// Fit b_hat = k*a + d (or k2*a^2 + k1*a + d) and compute compensated net signal r1 = b - (b_hat - b_hat(a_ref)).
    FitCoefficients,
    /// Apply known coefficients forward.
    ApplyKnown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TempCompRequest {
    pub mode: TempCompMode,
    pub degree: PolyDegree,
    pub temp_input: CalcInput,
    pub signal_input: CalcInput,
    /// Reference temperature a0 (default: mean of temp in window).
    pub ref_temp: Option<f64>,
    /// Known coefficients for `ApplyKnown`: `[d, k1]` or `[d, k1, k2]`.
    #[serde(default)]
    pub known_coeffs: Vec<f64>,
    pub work_window: Option<TimeWindow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CumMeasureMode {
    /// Trapezoidal integral ∑(v * Δt / time_divisor_secs).
    TrapezoidalIntegral,
    /// End value minus start value of an already cumulative counter column.
    CumulativeDiff,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CumCompareRequest {
    pub test_series: SeriesKey,
    pub measure_mode: CumMeasureMode,
    /// E.g. 3600.0 for kg/h -> kg, 60.0 for kg/min -> kg, 1.0 for kg/s -> kg.
    pub time_divisor_secs: f64,
    pub ignore_negative: bool,
    /// Reference side: either another aligned curve or manual weighed values per segment.
    pub ref_series: Option<SeriesKey>,
    pub ref_measure_mode: CumMeasureMode,
    pub ref_time_divisor_secs: f64,
    /// Explicit batch segments (at least 1; multiple segments enable linear/quadratic calibration fit).
    pub segments: Vec<ManualSegment>,
    /// Optional calibration polynomial fit degree across segments.
    pub calibration_fit: Option<PolyDegree>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrelationMethod {
    Pearson,
    Spearman,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorrelationRequest {
    pub series_list: Vec<SeriesKey>,
    pub method: CorrelationMethod,
    pub work_window: Option<TimeWindow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviationRequest {
    pub test_series: SeriesKey,
    pub ref_series: SeriesKey,
    /// Denominator deadzone: skip relative deviation when |y_ref| < deadzone_eps.
    pub deadzone_eps: f64,
    /// Acceptable relative error band (%) for pass-rate calculation (e.g. 1.0 for ±1%).
    pub tolerance_pct: f64,
    pub work_window: Option<TimeWindow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "calc_type", rename_all = "snake_case")]
pub enum CalcRequest {
    TempComp(TempCompRequest),
    CumCompare(CumCompareRequest),
    Correlation(CorrelationRequest),
    Deviation(DeviationRequest),
    Stability(StabilityRequest),
}

/// Which time range a calculation runs over.
///
/// `WorkWindow` uses the framed work interval; `Viewport` the currently visible X span;
/// `Full` the whole loaded series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalcScope {
    Viewport,
    WorkWindow,
    Full,
}

impl CalcScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Viewport => "当前视口",
            Self::WorkWindow => "框选区间",
            Self::Full => "全量",
        }
    }
}

/// Steady-state / zero-drift assessment over one or more curves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StabilityRequest {
    /// Curves to assess (each gets its own metric block).
    pub series_list: Vec<SeriesKey>,
    pub work_window: Option<TimeWindow>,
    /// Also write a least-squares trend baseline as a derived overlay curve.
    #[serde(default)]
    pub trend_overlay: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalcMetric {
    pub label: String,
    pub value: String,
    #[serde(default)]
    pub highlight: MetricTone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MetricTone {
    #[default]
    Normal,
    Primary,
    Emerald,
    Amber,
    Rose,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentComparisonRow {
    pub segment_id: String,
    pub segment_name: String,
    pub duration_s: f64,
    pub test_total: f64,
    pub ref_total: f64,
    pub abs_err: f64,
    pub rel_err_pct: Option<f64>,
    pub integral_x: f64,
    pub integral_x2: f64,
}

/// Output of any built-in calculation or external script plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalcResult {
    pub run_id: DerivedRunId,
    pub title: String,
    pub badge: Option<String>,
    pub metrics: Vec<CalcMetric>,
    pub elapsed_ms: f64,
    /// Optional derived Parquet file written to `derived/<run_id>.parquet` containing `_t_ms` + derived curves.
    pub derived_parquet: Option<PathBuf>,
    /// Columns inside `derived_parquet` to expose as overlay layers.
    pub derived_layers: Vec<DerivedLayerMeta>,
    /// Optional correlation matrix `[row][col]` with labels.
    #[serde(default)]
    pub matrix_labels: Vec<String>,
    #[serde(default)]
    pub matrix_values: Vec<Vec<f64>>,
    /// Optional per-segment cumulative table.
    #[serde(default)]
    pub segment_rows: Vec<SegmentComparisonRow>,
    /// Polynomial coefficients `[d, k1, k2]` when the calculation produced a fit, so a result
    /// card can be re-applied as known coefficients without re-reading the numbers from text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coefficients: Vec<f64>,
    /// Warnings (e.g. missing data in range, deadzone skipped points).
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Metadata for a single derived overlay curve shown in the sidebar & canvas.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DerivedLayerMeta {
    pub run_id: DerivedRunId,
    pub col_id: String,
    pub display_name: String,
    pub unit: Option<String>,
    pub y_axis: YAxisSlot,
    pub visible: bool,
    pub dashed: bool,
    pub color_hex: String,
    pub parquet_path: PathBuf,
    /// Snapshot of source offsets (`source_id -> offset_ms`) used to compute this layer.
    /// If X2 is unlocked and moved, layers depending on that source turn stale instead of silently overwriting.
    #[serde(default)]
    pub source_offsets_snapshot: BTreeMap<String, i64>,
    #[serde(default)]
    pub stale: bool,
}

/// Pure-data JSON preset stored in `calc_presets.json` (zero script logic, zero UI layout).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalcPreset {
    pub id: String,
    pub name: String,
    pub tab: CalcTab,
    /// Normalized column hints (matched ignoring case, whitespace, and parenthesized units).
    #[serde(default)]
    pub column_hints: BTreeMap<String, String>,
    /// Numeric / enum configuration parameters.
    #[serde(default)]
    pub params: serde_json::Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CalcPresetStore {
    pub version: u32,
    pub presets: Vec<CalcPreset>,
}

impl CalcPresetStore {
    pub fn builtin_defaults() -> Self {
        Self {
            version: 1,
            presets: vec![
                CalcPreset {
                    id: "temp_comp_field_v2".to_string(),
                    name: "温度补偿 · 现场标定 v2".to_string(),
                    tab: CalcTab::TempComp,
                    column_hints: BTreeMap::from([
                        ("temp".to_string(), "Core Temp".to_string()),
                        ("signal".to_string(), "Base Signal".to_string()),
                    ]),
                    params: serde_json::json!({
                        "mode": "fit_coefficients",
                        "degree": "linear"
                    }),
                },
                CalcPreset {
                    id: "temp_comp_factory".to_string(),
                    name: "出厂默认系数 (k=0.038)".to_string(),
                    tab: CalcTab::TempComp,
                    column_hints: BTreeMap::from([
                        ("temp".to_string(), "Core Temp".to_string()),
                        ("signal".to_string(), "Base Signal".to_string()),
                    ]),
                    params: serde_json::json!({
                        "mode": "apply_known",
                        "degree": "linear",
                        "known_coeffs": [-1.754, 0.03812]
                    }),
                },
                CalcPreset {
                    id: "cum_compare_flow_kg_h".to_string(),
                    name: "累计比对 · kg/h 梯形积分".to_string(),
                    tab: CalcTab::CumCompare,
                    column_hints: BTreeMap::from([
                        ("test".to_string(), "Density".to_string()),
                        ("ref".to_string(), "对照流量".to_string()),
                    ]),
                    params: serde_json::json!({
                        "measure_mode": "trapezoidal_integral",
                        "time_divisor_secs": 3600.0,
                        "ignore_negative": true
                    }),
                },
                CalcPreset {
                    id: "deviation_standard_1pct".to_string(),
                    name: "偏差分析 · ±1.0% 合格带".to_string(),
                    tab: CalcTab::Deviation,
                    column_hints: BTreeMap::from([
                        ("test".to_string(), "Density".to_string()),
                        ("ref".to_string(), "对照流量".to_string()),
                    ]),
                    params: serde_json::json!({
                        "deadzone_eps": 0.05,
                        "tolerance_pct": 1.0
                    }),
                },
            ],
        }
    }
}

/// External script plugin manifest located at `~/.config/myplot/plugins/<name>/manifest.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub category: PluginCategory,
    /// Entry executable or script relative to plugin directory (e.g. `"run.py"`).
    pub entrypoint: String,
    /// Optional interpreter (e.g. `"python3"`); if omitted and entrypoint ends with `.py`, defaults to `python3`.
    #[serde(default)]
    pub interpreter: Option<String>,
    #[serde(default)]
    pub params: Vec<PluginParamSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginCategory {
    Clean,
    Calc,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginParamSpec {
    pub key: String,
    pub label: String,
    pub param_type: PluginParamType,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginParamType {
    Series,
    Number,
    Integer,
    Boolean,
    String,
}

/// Standardized JSON payload passed to an external plugin via `--input <path>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginInvocationPayload {
    pub run_id: DerivedRunId,
    pub plugin_id: String,
    /// Map of `source_id -> { parquet_path, offset_ms, display_name }`.
    pub sources: BTreeMap<String, PluginSourceRef>,
    pub work_window: Option<TimeWindow>,
    pub params: serde_json::Value,
    pub output_parquet: PathBuf,
    pub output_result_json: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginSourceRef {
    pub display_name: String,
    pub parquet_path: PathBuf,
    pub offset_ms: i64,
}
