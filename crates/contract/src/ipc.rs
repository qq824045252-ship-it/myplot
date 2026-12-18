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
    /// Append / splice one same-device recording into an existing source (one X axis, one
    /// column set, one cleaning pipeline — segments are ordered by `_t_ms` and stay disjoint).
    AppendSegment {
        target_source_id: SourceId,
        options: IngestOptions,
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
}
