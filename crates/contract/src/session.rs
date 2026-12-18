use crate::calc::{DerivedLayerMeta, ManualSegment, TimeWindow};
use crate::cleaning::CleaningPipeline;
use crate::ids::{SeriesKey, SourceId, XAxisRole, YAxisSlot};
use crate::meta::IngestOptions;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Persistent project state (`session.json`) — small plain text, Git-friendly, never lost.
/// All Parquet caches can be losslessly reconstructed from this file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionState {
    pub schema_version: u32,
    pub project_name: String,
    pub sources: Vec<SourceSessionEntry>,
    pub x1_baseline_source: Option<SourceId>,
    pub x2_active_source: Option<SourceId>,
    pub x2_locked: bool,
    /// Explicit work range on X1 baseline (required before cross-source calculations).
    pub work_window: Option<TimeWindow>,
    /// Batch / weighing segments recorded on the canvas.
    #[serde(default)]
    pub segments: Vec<ManualSegment>,
    /// Active derived overlay layers.
    #[serde(default)]
    pub derived_layers: Vec<DerivedLayerMeta>,
    /// Plot axis & interaction settings.
    #[serde(default)]
    pub y1_axis: AxisConfig,
    #[serde(default)]
    pub y2_axis: AxisConfig,
    #[serde(default)]
    pub gap_multiplier: f64,
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default)]
    pub active_preset_id: Option<String>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            schema_version: 1,
            project_name: "Untitled Session".to_string(),
            sources: Vec::new(),
            x1_baseline_source: None,
            x2_active_source: None,
            x2_locked: false,
            work_window: None,
            segments: Vec::new(),
            derived_layers: Vec::new(),
            y1_axis: AxisConfig::default(),
            y2_axis: AxisConfig::default(),
            gap_multiplier: 5.0,
            theme: ThemeMode::Dark,
            active_preset_id: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceSessionEntry {
    pub source_id: SourceId,
    pub display_name: String,
    pub ingest: IngestOptions,
    pub raw_fingerprint: String,
    /// Table-level time offset in milliseconds relative to X1 baseline.
    pub offset_ms: i64,
    pub axis_role: XAxisRole,
    pub cleaning: CleaningPipeline,
    /// Checked / visible columns and their Y axis slot + color.
    #[serde(default)]
    pub visible_columns: BTreeMap<String, SeriesDisplayConfig>,
    /// Manual unit overrides for unitless columns.
    #[serde(default)]
    pub unit_overrides: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesDisplayConfig {
    pub visible: bool,
    pub y_axis: YAxisSlot,
    pub color_hex: String,
    #[serde(default)]
    pub dashed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AxisConfig {
    pub auto_scale: bool,
    /// Spike-resistant P1..P99 quantile scaling toggle.
    pub spike_resistant_p1_p99: bool,
    pub manual_min: Option<f64>,
    pub manual_max: Option<f64>,
    pub unit_label: Option<String>,
}

impl Default for AxisConfig {
    fn default() -> Self {
        Self {
            auto_scale: true,
            spike_resistant_p1_p99: false,
            manual_min: None,
            manual_max: None,
            unit_label: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PlotToolMode {
    #[default]
    Pan,
    BoxSelect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WheelZoomMode {
    #[default]
    XY,
    X,
    Y,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceViewMode {
    #[default]
    Plot,
    DataTable,
    XyScatter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

/// Optional UI selection reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectedCurve {
    pub key: SeriesKey,
    pub y_axis: YAxisSlot,
}
