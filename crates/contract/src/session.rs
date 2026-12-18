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
    /// Recordings backing this ONE logical source, ordered by their own clock. Every
    /// segment keeps its own read-only Parquet and its own display shift, so nothing is
    /// ever merged into a single file.
    #[serde(default)]
    pub segments: Vec<SourceSegment>,
    /// Source-level offset in milliseconds relative to the X1 baseline (X1/X2 alignment).
    pub offset_ms: i64,
    pub axis_role: XAxisRole,
    pub cleaning: CleaningPipeline,
    /// Checked / visible columns and their Y axis slot + color. Keyed by the source's
    /// canonical column id, so ONE checkbox drives every segment.
    #[serde(default)]
    pub visible_columns: BTreeMap<String, SeriesDisplayConfig>,
    /// Manual unit overrides for unitless columns.
    #[serde(default)]
    pub unit_overrides: BTreeMap<String, String>,
}

/// One recording (file) inside a logical source. Read-only: the raw Parquet is never
/// rewritten, only mapped onto the source's canonical columns.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceSegment {
    pub segment_id: String,
    /// Human label used by the boundary ruler, e.g. `12.17 第二班`.
    pub display_name: String,
    pub ingest: IngestOptions,
    pub raw_fingerprint: String,
    /// First / last sample of this recording, on its OWN raw clock.
    pub raw_t_start_ms: i64,
    pub raw_t_end_ms: i64,
    pub row_count: u64,
    pub median_dt_ms: i64,
    /// Shift laid over the raw clock so the segments read as one strip.
    /// `display_t = raw_t + display_offset_ms + source.offset_ms`.
    pub display_offset_ms: i64,
    /// Canonical source column id -> the column name actually stored in this segment.
    #[serde(default)]
    pub column_map: BTreeMap<String, String>,
}

impl SourceSegment {
    /// Display window of this recording (own shift + the source's offset).
    pub fn plot_span(&self, source_offset_ms: i64) -> (i64, i64) {
        let off = source_offset_ms.saturating_add(self.display_offset_ms);
        (
            self.raw_t_start_ms.saturating_add(off),
            self.raw_t_end_ms.saturating_add(off),
        )
    }
}

impl SourceSessionEntry {
    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    pub fn is_multi_segment(&self) -> bool {
        self.segments.len() >= 2
    }

    /// Display window of the whole strip: raw clock + per-segment shift + source offset.
    pub fn plot_span(&self) -> Option<(i64, i64)> {
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for seg in &self.segments {
            let off = self.offset_ms.saturating_add(seg.display_offset_ms);
            lo = lo.min(seg.raw_t_start_ms.saturating_add(off));
            hi = hi.max(seg.raw_t_end_ms.saturating_add(off));
        }
        (lo < hi).then_some((lo, hi))
    }

    /// Lay every segment end-to-end in chronological order, `gap_ms` apart, folding the
    /// real (possibly 21-hour) gaps away. The earliest segment anchors the strip at its
    /// own clock, so its timestamps stay truthful.
    pub fn recompact_segments(&mut self, gap_ms: i64) {
        if self.segments.len() < 2 {
            return;
        }
        self.segments.sort_by_key(|s| s.raw_t_start_ms);
        let mut cursor = self.segments[0].raw_t_end_ms;
        self.segments[0].display_offset_ms = 0;
        for seg in self.segments.iter_mut().skip(1) {
            seg.display_offset_ms = cursor
                .saturating_add(gap_ms.max(0))
                .saturating_sub(seg.raw_t_start_ms);
            cursor = seg.raw_t_end_ms.saturating_add(seg.display_offset_ms);
        }
    }

    /// Segment whose display window contains `display_t`.
    pub fn segment_at(&self, display_t: i64) -> Option<&SourceSegment> {
        self.segments.iter().find(|seg| {
            let off = self.offset_ms.saturating_add(seg.display_offset_ms);
            let lo = seg.raw_t_start_ms.saturating_add(off);
            let hi = seg.raw_t_end_ms.saturating_add(off);
            display_t >= lo && display_t <= hi
        })
    }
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
