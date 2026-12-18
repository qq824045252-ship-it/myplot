use crate::calc::{CalcRequest, CalcResult, TimeWindow};
use crate::cleaning::CleaningPipeline;
use crate::ids::SourceId;
use crate::meta::{IngestOptions, PreviewTable, SourceMeta};
use crate::session::SessionState;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Default local Unix Domain Socket path: `$XDG_RUNTIME_DIR/myplot/current.sock`.
pub fn default_socket_path() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("myplot").join("current.sock")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcRequest {
    pub id: String,
    pub command: IpcCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcCommand {
    Ping,
    GetSession,
    SaveSession {
        path: PathBuf,
    },
    LoadSession {
        path: PathBuf,
    },
    PreviewFile {
        path: PathBuf,
        sheet_name: Option<String>,
    },
    ImportSource {
        options: IngestOptions,
    },
    /// Splice another recording onto an EXISTING source (never merged into one Parquet).
    AttachSegment {
        source_id: SourceId,
        options: IngestOptions,
    },
    /// Fold the recordings of `donor_idx` into `target_idx` as extra segments and drop the
    /// donor source (same device across days). Indices are positions in `sources[]`.
    MergeSources {
        target_idx: usize,
        donor_idx: usize,
    },
    SetOffset {
        source_id: SourceId,
        offset_ms: i64,
    },
    AlignStartToX1 {
        source_id: SourceId,
    },
    SetX2Locked {
        locked: bool,
    },
    SetWorkWindow {
        window: Option<TimeWindow>,
    },
    ApplyCleaning {
        source_id: SourceId,
        pipeline: CleaningPipeline,
    },
    RunCalc {
        request: CalcRequest,
    },
    RunPlugin {
        plugin_id: String,
        params: serde_json::Value,
    },
    ExportCsv {
        source_id: SourceId,
        output_path: PathBuf,
        use_cleaned: bool,
    },
    /// Read-only wave query: statistics + M4-downsampled points, so an AI can SEE the curve.
    QuerySeries {
        source_id: SourceId,
        col_id: String,
        window: Option<TimeWindow>,
        #[serde(default)]
        max_points: Option<usize>,
    },
    /// Move the X viewport to an explicit window (also pins the work window).
    SetWindow {
        window: Option<TimeWindow>,
    },
}

/// Answer to [`IpcCommand::QuerySeries`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesQueryResult {
    pub source_id: SourceId,
    pub col_id: String,
    /// Display window the samples were read from.
    pub window: Option<TimeWindow>,
    pub count: usize,
    pub valid_count: usize,
    pub null_count: usize,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub mean: Option<f64>,
    pub std: Option<f64>,
    pub p01: Option<f64>,
    pub p99: Option<f64>,
    /// `(display_t_ms, value)` after M4 downsampling; order follows the strip.
    pub points: Vec<(i64, f64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse {
    pub id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<IpcEvent>,
}

impl IpcResponse {
    pub fn ok(id: impl Into<String>, event: IpcEvent) -> Self {
        Self {
            id: id.into(),
            ok: true,
            error: None,
            event: Some(event),
        }
    }

    pub fn err(id: impl Into<String>, msg: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            ok: false,
            error: Some(msg.into()),
            event: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum IpcEvent {
    Pong {
        version: String,
        pid: u32,
    },
    Session {
        session: Box<SessionState>,
    },
    Preview {
        preview: PreviewTable,
    },
    SourceImported {
        meta: SourceMeta,
        cache_hit: bool,
    },
    /// One source was folded into another: `segments` is the surviving source's segment
    /// count, `aligned_columns` how many parameters matched by normalized name.
    SourcesMerged {
        source_id: SourceId,
        segments: usize,
        aligned_columns: usize,
        moved_segments: usize,
    },
    CleaningApplied {
        source_id: SourceId,
        cleaned_parquet: PathBuf,
        row_count: u64,
    },
    CalcCompleted {
        result: Box<CalcResult>,
    },
    Ack {
        message: String,
    },
    SeriesData {
        data: Box<SeriesQueryResult>,
    },
}
