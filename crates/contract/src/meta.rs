use crate::ids::SourceId;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Reserved column names written into every standardized MyPlot Parquet file.
pub const COL_ROW_ID: &str = "_row_id";
pub const COL_T_MS: &str = "_t_ms";

/// Visual quality badge displayed alongside a column in the sidebar tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColumnQualityBadge {
    #[default]
    None,
    Cleaned,
    Anomaly,
}

/// Metadata for a single numeric channel inside a standardized Parquet source.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnMeta {
    /// Column name inside the Parquet file.
    pub col_id: String,
    /// Display name without parenthesized unit.
    pub display_name: String,
    /// Optional physical unit (parsed from header or manually edited by user).
    pub unit: Option<String>,
    /// Normalized column key for preset matching.
    pub normalized_key: String,
    /// Optional unit group name (columns without units fall into `"默认"`).
    pub unit_group: String,
    /// Number of non-null finite values.
    pub valid_count: u64,
    /// Number of null / NaN values.
    pub null_count: u64,
    /// Number of subnormal floats (`0 < |v| < 1e-12`) detected at ingest.
    pub subnormal_count: u64,
    /// Basic statistics computed during streaming ingest.
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// Approximate P1/P99 or anomaly hint.
    pub has_anomaly_hint: bool,
}

/// Standardized metadata persisted alongside `raw/<fingerprint>.parquet` as `.meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceMeta {
    pub source_id: SourceId,
    pub fingerprint: String,
    pub display_name: String,
    pub original_path: PathBuf,
    pub sheet_name: Option<String>,
    pub format: SourceFormat,
    pub raw_parquet_path: PathBuf,
    pub row_count: u64,
    pub t_min_ms: i64,
    pub t_max_ms: i64,
    pub median_dt_ms: i64,
    pub time_col_original: String,
    pub columns: Vec<ColumnMeta>,
    pub created_at_utc: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFormat {
    Xlsx,
    Csv,
    Tsv,
    Txt,
    Parquet,
    Arrow,
    Custom,
}

/// Metadata for a single worksheet discovered during fast `.xlsx` inspection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SheetInfo {
    pub name: String,
    pub sheet_id: String,
    pub target_path: String,
    pub compressed_bytes: u64,
    pub uncompressed_bytes: u64,
}

/// Result of streaming 50-row pre-inspection for any file format.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewTable {
    pub path: PathBuf,
    pub format: SourceFormat,
    pub sheets: Vec<SheetInfo>,
    pub selected_sheet: Option<String>,
    /// Up to 50 raw preview rows (each cell stringified).
    pub sample_rows: Vec<Vec<String>>,
    /// 0-based index of the automatically detected header row within `sample_rows`.
    pub detected_header_row: usize,
    /// 0-based column index of the detected timestamp/time column.
    pub detected_time_col: usize,
    /// Detected column headers (from `detected_header_row`).
    pub detected_headers: Vec<String>,
    /// Detected delimiter for text formats.
    pub detected_delimiter: Option<char>,
    /// Key-value metadata banner lines above the header (e.g. `202612.17数据.xlsx` R1~R3).
    pub banner_kv: Vec<(String, String)>,
}

/// User-confirmed options when streaming a source into `raw/<fingerprint>.parquet`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestOptions {
    pub path: PathBuf,
    pub sheet_name: Option<String>,
    /// 0-based header row index in the source file.
    pub header_row: usize,
    /// 0-based time column index.
    pub time_col: usize,
    /// Optional explicit delimiter override for CSV/TSV/TXT.
    pub delimiter: Option<char>,
    /// Optional encoding name (default auto UTF-8 / GB18030 fallback).
    pub encoding: Option<String>,
    /// Optional friendly display name override.
    pub display_name: Option<String>,
}

impl Default for IngestOptions {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            sheet_name: None,
            header_row: 0,
            time_col: 0,
            delimiter: None,
            encoding: None,
            display_name: None,
        }
    }
}

/// Local cache & config directory layout matching MYPLOT_SPEC.md Section 4.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub cache_root: PathBuf,
    pub raw_dir: PathBuf,
    pub cleaned_dir: PathBuf,
    pub derived_dir: PathBuf,
    pub config_root: PathBuf,
    pub plugins_dir: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Self {
        let cache_root = dirs::cache_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("myplot");
        let config_root = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("myplot");
        Self::from_roots(cache_root, config_root)
    }

    pub fn from_roots(cache_root: PathBuf, config_root: PathBuf) -> Self {
        Self {
            raw_dir: cache_root.join("raw"),
            cleaned_dir: cache_root.join("cleaned"),
            derived_dir: cache_root.join("derived"),
            plugins_dir: config_root.join("plugins"),
            cache_root,
            config_root,
        }
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            &self.cache_root,
            &self.raw_dir,
            &self.cleaned_dir,
            &self.derived_dir,
            &self.config_root,
            &self.plugins_dir,
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create directory {}", dir.display()))?;
        }
        Ok(())
    }

    pub fn raw_parquet(&self, fingerprint: &str) -> PathBuf {
        self.raw_dir.join(format!("{fingerprint}.parquet"))
    }

    pub fn raw_meta(&self, fingerprint: &str) -> PathBuf {
        self.raw_dir.join(format!("{fingerprint}.meta.json"))
    }

    pub fn cleaned_parquet(&self, fingerprint: &str) -> PathBuf {
        self.cleaned_dir.join(format!("{fingerprint}.parquet"))
    }

    pub fn derived_parquet(&self, run_id: &str) -> PathBuf {
        self.derived_dir.join(format!("{run_id}.parquet"))
    }

    pub fn derived_result(&self, run_id: &str) -> PathBuf {
        self.derived_dir.join(format!("{run_id}.result.json"))
    }

    pub fn calc_presets_file(&self) -> PathBuf {
        self.config_root.join("calc_presets.json")
    }

    pub fn cleaning_recipes_file(&self) -> PathBuf {
        self.config_root.join("cleaning_recipes.json")
    }
}

/// Compute a fast deterministic cache fingerprint for a source file + ingest options.
/// Uses canonical path, file size, mtime, first/last 64 KB content sample, sheet, header_row, and time_col.
pub fn compute_source_fingerprint(opts: &IngestOptions) -> Result<String> {
    let meta = fs::metadata(&opts.path)
        .with_context(|| format!("cannot stat source file {}", opts.path.display()))?;
    let len = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"myplot-v1-source:");
    hasher.update(&len.to_le_bytes());
    hasher.update(&mtime_ns.to_le_bytes());
    if let Some(sheet) = &opts.sheet_name {
        hasher.update(sheet.as_bytes());
    }
    hasher.update(&(opts.header_row as u64).to_le_bytes());
    hasher.update(&(opts.time_col as u64).to_le_bytes());
    if let Some(delim) = opts.delimiter {
        hasher.update(&[delim as u8]);
    }

    // Sample head + tail 64KB to detect content changes without reading multi-GB files twice.
    let mut file = fs::File::open(&opts.path)?;
    let mut buf = vec![0u8; 65_536.min(len as usize)];
    if !buf.is_empty() {
        use std::io::{Read, Seek, SeekFrom};
        let n = file.read(&mut buf)?;
        hasher.update(&buf[..n]);
        if len > 65_536 {
            let tail_len = 65_536.min((len - 65_536) as usize);
            file.seek(SeekFrom::End(-(tail_len as i64)))?;
            let mut tail = vec![0u8; tail_len];
            let m = file.read(&mut tail)?;
            hasher.update(&tail[..m]);
        }
    }

    let hex = hasher.finalize().to_hex();
    Ok(hex[..24].to_string())
}

/// Compute a deterministic hash for a cleaning pipeline applied to a raw fingerprint.
pub fn compute_cleaned_fingerprint(raw_fingerprint: &str, pipeline_json: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"myplot-v1-cleaned:");
    hasher.update(raw_fingerprint.as_bytes());
    hasher.update(b":");
    hasher.update(pipeline_json.as_bytes());
    hasher.finalize().to_hex()[..24].to_string()
}

/// Atomically write bytes to `target` using a sibling `.tmp` file followed by `rename`.
pub fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = tmp_path_for(target);
    {
        let mut f = fs::File::create(&tmp)
            .with_context(|| format!("failed to create temp file {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, target)
        .with_context(|| format!("failed to rename {} -> {}", tmp.display(), target.display()))?;
    Ok(())
}

/// Atomically serialize a JSON payload with pretty formatting.
pub fn atomic_write_json<T: Serialize>(target: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    atomic_write_bytes(target, &bytes)
}

/// Generate a unique sibling `.tmp` path for atomic `.tmp -> rename` writes.
pub fn tmp_path_for(target: &Path) -> PathBuf {
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let mut os = target.as_os_str().to_os_string();
    os.push(format!(".{suffix}.tmp"));
    PathBuf::from(os)
}
