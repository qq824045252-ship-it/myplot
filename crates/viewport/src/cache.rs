use anyhow::{Context, Result};
use arrow_array::Array;
use arrow_array::cast::AsArray;
use arrow_array::types::{Float32Type, Float64Type, Int64Type, UInt64Type};
use myplot_contract::{COL_ROW_ID, COL_T_MS};
use parquet::arrow::ProjectionMask;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Managed column vector backed by `Arc<[f64]>` (zero-copy sharing with UI render loop).
#[derive(Debug, Clone)]
pub struct ColumnData {
    pub values: Arc<[f64]>,
    pub bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    parquet_path: PathBuf,
    col_id: String,
}

struct TimeEntry {
    timestamps: Arc<[i64]>,
    bytes: usize,
    last_used: u64,
}

struct ColEntry {
    data: ColumnData,
    last_used: u64,
}

/// Page of rows for the virtualized `DataTable` view (reads only the visible row slice).
#[derive(Debug, Clone)]
pub struct TablePage {
    pub columns: Vec<String>,
    pub total_rows: u64,
    pub start_row: u64,
    pub rows: Vec<Vec<String>>,
}

/// On-demand per-column LRU cache keeping canvas resident memory strictly within budget
/// (default 384 MB, well inside the 500 MB canvas budget of `MYPLOT_SPEC.md`).
pub struct ColumnLruCache {
    max_bytes: usize,
    current_bytes: usize,
    tick: u64,
    time_cache: HashMap<PathBuf, TimeEntry>,
    col_cache: HashMap<CacheKey, ColEntry>,
}

impl Default for ColumnLruCache {
    fn default() -> Self {
        Self::new(384 * 1024 * 1024)
    }
}

impl ColumnLruCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(16 * 1024 * 1024),
            current_bytes: 0,
            tick: 0,
            time_cache: HashMap::new(),
            col_cache: HashMap::new(),
        }
    }

    pub fn resident_bytes(&self) -> usize {
        self.current_bytes
    }

    pub fn resident_mb(&self) -> f64 {
        self.current_bytes as f64 / (1024.0 * 1024.0)
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn cached_column_count(&self) -> usize {
        self.col_cache.len()
    }

    /// Evict cached entries belonging to a Parquet file (e.g. when switching raw -> cleaned).
    pub fn invalidate_file(&mut self, parquet_path: &Path) {
        if let Some(te) = self.time_cache.remove(parquet_path) {
            self.current_bytes = self.current_bytes.saturating_sub(te.bytes);
        }
        let keys: Vec<CacheKey> = self
            .col_cache
            .keys()
            .filter(|k| k.parquet_path == parquet_path)
            .cloned()
            .collect();
        for k in keys {
            if let Some(ce) = self.col_cache.remove(&k) {
                self.current_bytes = self.current_bytes.saturating_sub(ce.data.bytes);
            }
        }
    }

    /// Load `_t_ms` for a Parquet file using projection pushdown and cache as `Arc<[i64]>`.
    pub fn get_timestamps(&mut self, parquet_path: &Path) -> Result<Arc<[i64]>> {
        self.tick += 1;
        if let Some(entry) = self.time_cache.get_mut(parquet_path) {
            entry.last_used = self.tick;
            return Ok(entry.timestamps.clone());
        }

        let ts = read_i64_column_projected(parquet_path, COL_T_MS)?;
        let bytes = ts.len() * std::mem::size_of::<i64>();
        let arc: Arc<[i64]> = Arc::from(ts.into_boxed_slice());
        self.current_bytes += bytes;
        self.time_cache.insert(
            parquet_path.to_path_buf(),
            TimeEntry {
                timestamps: arc.clone(),
                bytes,
                last_used: self.tick,
            },
        );
        self.evict_if_needed(Some(parquet_path), None);
        Ok(arc)
    }

    /// Load a single numeric column on demand using Parquet column projection and cache as `Arc<[f64]>`.
    pub fn get_column(&mut self, parquet_path: &Path, col_id: &str) -> Result<Arc<[f64]>> {
        self.tick += 1;
        let key = CacheKey {
            parquet_path: parquet_path.to_path_buf(),
            col_id: col_id.to_string(),
        };
        if let Some(entry) = self.col_cache.get_mut(&key) {
            entry.last_used = self.tick;
            return Ok(entry.data.values.clone());
        }

        let vals = read_f64_column_projected(parquet_path, col_id)?;
        let bytes = vals.len() * std::mem::size_of::<f64>();
        let arc: Arc<[f64]> = Arc::from(vals.into_boxed_slice());
        self.current_bytes += bytes;
        self.col_cache.insert(
            key.clone(),
            ColEntry {
                data: ColumnData {
                    values: arc.clone(),
                    bytes,
                },
                last_used: self.tick,
            },
        );
        self.evict_if_needed(None, Some(&key));
        Ok(arc)
    }

    /// Directly insert in-memory series (used for demo/synthetic data or unit tests).
    pub fn insert_in_memory(&mut self, key_path: PathBuf, ts: Vec<i64>, cols: Vec<(String, Vec<f64>)>) {
        self.tick += 1;
        let t_bytes = ts.len() * std::mem::size_of::<i64>();
        self.current_bytes += t_bytes;
        self.time_cache.insert(
            key_path.clone(),
            TimeEntry {
                timestamps: Arc::from(ts.into_boxed_slice()),
                bytes: t_bytes,
                last_used: self.tick,
            },
        );
        for (col_id, vals) in cols {
            let bytes = vals.len() * std::mem::size_of::<f64>();
            self.current_bytes += bytes;
            self.col_cache.insert(
                CacheKey {
                    parquet_path: key_path.clone(),
                    col_id,
                },
                ColEntry {
                    data: ColumnData {
                        values: Arc::from(vals.into_boxed_slice()),
                        bytes,
                    },
                    last_used: self.tick,
                },
            );
        }
    }

    fn evict_if_needed(&mut self, pin_time: Option<&Path>, pin_col: Option<&CacheKey>) {
        while self.current_bytes > self.max_bytes {
            // Prefer evicting the least-recently-used value column first
            let oldest_col = self
                .col_cache
                .iter()
                .filter(|(k, _)| pin_col != Some(*k))
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest_col {
                if let Some(removed) = self.col_cache.remove(&k) {
                    self.current_bytes = self.current_bytes.saturating_sub(removed.data.bytes);
                }
                continue;
            }
            // Fallback: evict oldest timestamp array
            let oldest_time = self
                .time_cache
                .iter()
                .filter(|(p, _)| pin_time != Some(p.as_path()))
                .min_by_key(|(_, v)| v.last_used)
                .map(|(p, _)| p.clone());
            if let Some(p) = oldest_time {
                if let Some(removed) = self.time_cache.remove(&p) {
                    self.current_bytes = self.current_bytes.saturating_sub(removed.bytes);
                }
            } else {
                break;
            }
        }
    }

    /// Read a virtualized page of rows (`offset..offset+limit`) from a Parquet file without loading the full table.
    pub fn read_table_page(
        parquet_path: &Path,
        start_row: usize,
        limit: usize,
        offset_ms: i64,
    ) -> Result<TablePage> {
        let file = File::open(parquet_path)
            .with_context(|| format!("failed to open parquet {}", parquet_path.display()))?;
        let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
        let total_rows = builder.metadata().file_metadata().num_rows() as u64;
        let schema = builder.schema().clone();
        let columns: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();

        let reader = builder
            .with_offset(start_row)
            .with_limit(limit)
            .with_batch_size(limit.max(64))
            .build()?;

        let mut rows = Vec::with_capacity(limit);
        for batch_res in reader {
            let batch = batch_res?;
            for r in 0..batch.num_rows() {
                let mut cells = Vec::with_capacity(batch.num_columns());
                for c in 0..batch.num_columns() {
                    let col_name = schema.field(c).name();
                    let arr = batch.column(c);
                    let text = if arr.is_null(r) {
                        "—".to_string()
                    } else if col_name == COL_ROW_ID {
                        arr.as_primitive_opt::<UInt64Type>()
                            .map(|a| a.value(r).to_string())
                            .unwrap_or_default()
                    } else if col_name == COL_T_MS {
                        arr.as_primitive_opt::<Int64Type>()
                            .map(|a| crate::viewport::format_epoch_ms_hms(a.value(r) + offset_ms))
                            .unwrap_or_default()
                    } else if let Some(a) = arr.as_primitive_opt::<Float64Type>() {
                        let v = a.value(r);
                        if v.is_finite() {
                            format!("{v:.5}")
                        } else {
                            "NaN".to_string()
                        }
                    } else if let Some(a) = arr.as_primitive_opt::<Float32Type>() {
                        format!("{:.5}", a.value(r))
                    } else if let Some(a) = arr.as_primitive_opt::<Int64Type>() {
                        a.value(r).to_string()
                    } else {
                        "—".to_string()
                    };
                    cells.push(text);
                }
                rows.push(cells);
            }
        }

        Ok(TablePage {
            columns,
            total_rows,
            start_row: start_row as u64,
            rows,
        })
    }
}

fn read_i64_column_projected(parquet_path: &Path, col_name: &str) -> Result<Vec<i64>> {
    let file = File::open(parquet_path)
        .with_context(|| format!("failed to open parquet {}", parquet_path.display()))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    let total = builder.metadata().file_metadata().num_rows() as usize;
    let schema = builder.schema().clone();
    let idx = schema
        .index_of(col_name)
        .with_context(|| format!("column '{col_name}' not found in {}", parquet_path.display()))?;
    let mask = ProjectionMask::roots(builder.parquet_schema(), [idx]);
    let reader = builder.with_projection(mask).with_batch_size(65_536).build()?;

    let mut out = Vec::with_capacity(total);
    for batch_res in reader {
        let batch = batch_res?;
        let arr = batch
            .column(0)
            .as_primitive_opt::<Int64Type>()
            .context("timestamp column is not Int64")?;
        for i in 0..arr.len() {
            out.push(if arr.is_null(i) { 0 } else { arr.value(i) });
        }
    }
    Ok(out)
}

fn read_f64_column_projected(parquet_path: &Path, col_name: &str) -> Result<Vec<f64>> {
    let file = File::open(parquet_path)
        .with_context(|| format!("failed to open parquet {}", parquet_path.display()))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    let total = builder.metadata().file_metadata().num_rows() as usize;
    let schema = builder.schema().clone();
    let idx = schema
        .index_of(col_name)
        .with_context(|| format!("column '{col_name}' not found in {}", parquet_path.display()))?;
    let mask = ProjectionMask::roots(builder.parquet_schema(), [idx]);
    let reader = builder.with_projection(mask).with_batch_size(65_536).build()?;

    let mut out = Vec::with_capacity(total);
    for batch_res in reader {
        let batch = batch_res?;
        let col = batch.column(0);
        if let Some(arr) = col.as_primitive_opt::<Float64Type>() {
            for i in 0..arr.len() {
                out.push(if arr.is_null(i) { f64::NAN } else { arr.value(i) });
            }
        } else if let Some(arr) = col.as_primitive_opt::<Float32Type>() {
            for i in 0..arr.len() {
                out.push(if arr.is_null(i) {
                    f64::NAN
                } else {
                    arr.value(i) as f64
                });
            }
        } else if let Some(arr) = col.as_primitive_opt::<Int64Type>() {
            for i in 0..arr.len() {
                out.push(if arr.is_null(i) {
                    f64::NAN
                } else {
                    arr.value(i) as f64
                });
            }
        } else {
            out.resize(out.len() + col.len(), f64::NAN);
        }
    }
    Ok(out)
}
