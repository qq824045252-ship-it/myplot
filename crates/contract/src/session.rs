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
    /// Extra raw segments spliced (Append) into THIS source (same device, later/earlier run).
    /// Empty = the source is a single continuous recording.
    #[serde(default)]
    pub appended_segments: Vec<AppendedSegment>,
}

impl SourceSessionEntry {
    /// Number of raw segments backing this source (1 base file + N appended segments).
    pub fn segment_count(&self) -> usize {
        1 + self.appended_segments.len()
    }

    /// Short suffix for UI pills, e.g. ` · 3 段拼接` (empty for single-segment sources).
    pub fn segment_badge(&self) -> String {
        if self.appended_segments.is_empty() {
            String::new()
        } else {
            format!(" · {} 段拼接", self.segment_count())
        }
    }
}

/// One raw segment appended into an existing `Source` (same device, disjoint recording window).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendedSegment {
    pub display_name: String,
    pub raw_fingerprint: String,
    pub row_count: u64,
    pub t_min_ms: i64,
    pub t_max_ms: i64,
}

/// How a previewed file enters the project: a brand-new independent timeline,
/// or a segment spliced onto an existing same-device source (Append).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImportMode {
    /// Independent source with its own timeline (compare / align via X1 + X2).
    #[default]
    NewSource,
    /// Append: shares the target source's X axis, column set and `CleaningPipeline`.
    AppendToSource { target_source_id: SourceId },
}

impl ImportMode {
    pub fn is_append(&self) -> bool {
        matches!(self, Self::AppendToSource { .. })
    }

    pub fn append_target(&self) -> Option<&SourceId> {
        match self {
            Self::AppendToSource { target_source_id } => Some(target_source_id),
            Self::NewSource => None,
        }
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

/// Ratio of `new_keys` that already exist in `target_keys` (`0.0..=1.0`).
/// Drives the "same-device segment" (Append) recommendation in the import dialog.
pub fn normalized_key_overlap_ratio(new_keys: &[String], target_keys: &[String]) -> f64 {
    if new_keys.is_empty() {
        return 0.0;
    }
    let target: std::collections::HashSet<&String> = target_keys.iter().collect();
    let hits = new_keys
        .iter()
        .filter(|k| !k.is_empty() && target.contains(k))
        .count();
    hits as f64 / new_keys.len() as f64
}

/// `true` when two inclusive time windows do not intersect at all.
/// Non-overlapping windows are the safe case for splicing two recordings of one device.
pub fn time_windows_disjoint(a_start: i64, a_end: i64, b_start: i64, b_end: i64) -> bool {
    let (a_lo, a_hi) = if a_start <= a_end {
        (a_start, a_end)
    } else {
        (a_end, a_start)
    };
    let (b_lo, b_hi) = if b_start <= b_end {
        (b_start, b_end)
    } else {
        (b_end, b_start)
    };
    a_hi < b_lo || b_hi < a_lo
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_ratio_counts_normalized_hits() {
        let new_keys = vec![
            "density".to_string(),
            "base_signal".to_string(),
            "core_temp".to_string(),
            "".to_string(),
        ];
        let target = vec!["density".to_string(), "core_temp".to_string()];
        assert!((normalized_key_overlap_ratio(&new_keys, &target) - 0.5).abs() < 1e-9);

        let full = vec!["density".to_string(), "core_temp".to_string()];
        assert!((normalized_key_overlap_ratio(&full, &target) - 1.0).abs() < 1e-9);
        assert_eq!(normalized_key_overlap_ratio(&[], &target), 0.0);
    }

    #[test]
    fn disjoint_windows_do_not_intersect() {
        assert!(time_windows_disjoint(0, 100, 200, 300));
        assert!(time_windows_disjoint(200, 300, 0, 100));
        assert!(!time_windows_disjoint(0, 100, 50, 150));
        assert!(!time_windows_disjoint(0, 100, 100, 200));
        // Reversed bounds are normalized before comparison.
        assert!(time_windows_disjoint(100, 0, 300, 200));
    }

    #[test]
    fn import_mode_round_trips_and_reports_append() {
        let mode = ImportMode::NewSource;
        assert!(!mode.is_append());
        assert_eq!(mode.append_target(), None);

        let append = ImportMode::AppendToSource {
            target_source_id: SourceId::new("src_a"),
        };
        assert!(append.is_append());
        assert_eq!(append.append_target().map(|s| s.as_str()), Some("src_a"));

        let json = serde_json::to_string(&append).unwrap();
        assert!(json.contains("append_to_source"));
        let back: ImportMode = serde_json::from_str(&json).unwrap();
        assert_eq!(back, append);
    }

    #[test]
    fn segment_badge_reflects_appended_segments() {
        let mut entry = SourceSessionEntry {
            source_id: SourceId::new("src_a"),
            display_name: "设备 A".into(),
            ingest: IngestOptions::default(),
            raw_fingerprint: "raw_a".into(),
            offset_ms: 0,
            axis_role: XAxisRole::X1Baseline,
            cleaning: CleaningPipeline::default(),
            visible_columns: BTreeMap::new(),
            unit_overrides: BTreeMap::new(),
            appended_segments: Vec::new(),
        };
        assert_eq!(entry.segment_count(), 1);
        assert_eq!(entry.segment_badge(), "");

        entry.appended_segments.push(AppendedSegment {
            display_name: "设备 A 第二班".into(),
            raw_fingerprint: "raw_a2".into(),
            row_count: 10,
            t_min_ms: 1_000,
            t_max_ms: 2_000,
        });
        assert_eq!(entry.segment_count(), 2);
        assert_eq!(entry.segment_badge(), " · 2 段拼接");
    }
}
