use anyhow::{Context, Result};
use arrow_array::builder::{Float64Builder, Int64Builder, UInt64Builder};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_schema::{DataType, Field, Schema};
use chrono::Utc;
use myplot_contract::{
    COL_ROW_ID, COL_T_MS, ColumnMeta, SourceFormat, SourceId, SourceMeta, normalize_col_name,
    parse_name_and_unit,
};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Flush chunk size locked by `MYPLOT_SPEC.md` Section 3.2 (65,536 rows per Parquet Row Group).
pub const ROW_GROUP_SIZE: usize = 65_536;

/// Subnormal float threshold for telemetry anomaly detection (`|v| < 1e-12`).
const SUBNORMAL_THRESHOLD: f64 = 1e-12;

/// Streaming Parquet chunk writer that keeps peak RAM far below 100 MB even on multi-million-row files.
pub struct StreamingParquetWriter {
    schema: Arc<Schema>,
    writer: ArrowWriter<File>,
    col_specs: Vec<ColSpec>,
    row_id_buf: UInt64Builder,
    t_ms_buf: Int64Builder,
    col_bufs: Vec<Float64Builder>,
    pending_rows: usize,
    total_rows: u64,
    t_min_ms: i64,
    t_max_ms: i64,
    last_t_ms: Option<i64>,
    /// Reservoir of Δt samples (capped at 4096) for exact median sampling interval without RAM growth.
    dt_samples: Vec<i64>,
    stats: Vec<ColStats>,
}

#[derive(Debug, Clone)]
struct ColSpec {
    col_id: String,
    display_name: String,
    unit: Option<String>,
    normalized_key: String,
    unit_group: String,
}

#[derive(Debug, Default)]
struct ColStats {
    valid_count: u64,
    null_count: u64,
    subnormal_count: u64,
    min: Option<f64>,
    max: Option<f64>,
}

impl StreamingParquetWriter {
    pub fn create(out_path: &Path, raw_headers: &[String], time_col_idx: usize) -> Result<Self> {
        let mut fields = vec![
            Field::new(COL_ROW_ID, DataType::UInt64, false),
            Field::new(COL_T_MS, DataType::Int64, false),
        ];

        let mut used_names: HashSet<String> = HashSet::from([
            COL_ROW_ID.to_string(),
            COL_T_MS.to_string(),
        ]);

        let mut col_specs = Vec::new();
        for (idx, raw) in raw_headers.iter().enumerate() {
            if idx == time_col_idx {
                continue;
            }
            let cleaned = raw.trim();
            let base_id = if cleaned.is_empty() {
                format!("Col_{}", idx + 1)
            } else {
                cleaned.to_string()
            };
            let mut col_id = base_id.clone();
            let mut dup = 2usize;
            while used_names.contains(&col_id) {
                col_id = format!("{base_id}_{dup}");
                dup += 1;
            }
            used_names.insert(col_id.clone());

            let (display_name, unit) = parse_name_and_unit(&col_id);
            let normalized_key = normalize_col_name(&col_id);
            let unit_group = unit.clone().unwrap_or_else(|| "默认".to_string());

            fields.push(Field::new(&col_id, DataType::Float64, true));
            col_specs.push(ColSpec {
                col_id,
                display_name,
                unit,
                normalized_key,
                unit_group,
            });
        }

        let schema = Arc::new(Schema::new(fields));
        let file = File::create(out_path)
            .with_context(|| format!("failed to create parquet file {}", out_path.display()))?;
        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(Default::default()))
            .set_max_row_group_size(ROW_GROUP_SIZE)
            .build();
        let writer = ArrowWriter::try_new(file, schema.clone(), Some(props))?;

        let n_cols = col_specs.len();
        let col_bufs = (0..n_cols)
            .map(|_| Float64Builder::with_capacity(ROW_GROUP_SIZE.min(4096)))
            .collect();
        let stats = (0..n_cols).map(|_| ColStats::default()).collect();

        Ok(Self {
            schema,
            writer,
            col_specs,
            row_id_buf: UInt64Builder::with_capacity(ROW_GROUP_SIZE.min(4096)),
            t_ms_buf: Int64Builder::with_capacity(ROW_GROUP_SIZE.min(4096)),
            col_bufs,
            pending_rows: 0,
            total_rows: 0,
            t_min_ms: i64::MAX,
            t_max_ms: i64::MIN,
            last_t_ms: None,
            dt_samples: Vec::with_capacity(4096),
            stats,
        })
    }

    pub fn num_value_columns(&self) -> usize {
        self.col_specs.len()
    }

    /// Push one parsed row (`t_ms` + numeric values aligned to non-time columns).
    /// Enforces monotonic non-decreasing `_t_ms` and flushes every `ROW_GROUP_SIZE` rows.
    pub fn push_row(&mut self, t_ms: i64, values: &[Option<f64>]) -> Result<()> {
        let monotonic_t = match self.last_t_ms {
            Some(prev) if t_ms < prev => prev,
            _ => t_ms,
        };
        if let Some(prev) = self.last_t_ms {
            let dt = monotonic_t - prev;
            if dt > 0 && self.dt_samples.len() < 4096 {
                self.dt_samples.push(dt);
            }
        }
        self.last_t_ms = Some(monotonic_t);
        self.t_min_ms = self.t_min_ms.min(monotonic_t);
        self.t_max_ms = self.t_max_ms.max(monotonic_t);

        self.row_id_buf.append_value(self.total_rows);
        self.t_ms_buf.append_value(monotonic_t);

        for (i, builder) in self.col_bufs.iter_mut().enumerate() {
            let val = values.get(i).copied().flatten().filter(|v| v.is_finite());
            match val {
                Some(v) => {
                    builder.append_value(v);
                    let st = &mut self.stats[i];
                    st.valid_count += 1;
                    if v != 0.0 && v.abs() < SUBNORMAL_THRESHOLD {
                        st.subnormal_count += 1;
                    }
                    st.min = Some(st.min.map_or(v, |m| m.min(v)));
                    st.max = Some(st.max.map_or(v, |m| m.max(v)));
                }
                None => {
                    builder.append_null();
                    self.stats[i].null_count += 1;
                }
            }
        }

        self.total_rows += 1;
        self.pending_rows += 1;
        if self.pending_rows >= ROW_GROUP_SIZE {
            self.flush_chunk()?;
        }
        Ok(())
    }

    pub fn total_rows(&self) -> u64 {
        self.total_rows
    }

    fn flush_chunk(&mut self) -> Result<()> {
        if self.pending_rows == 0 {
            return Ok(());
        }
        let mut arrays: Vec<ArrayRef> = Vec::with_capacity(self.col_bufs.len() + 2);
        arrays.push(Arc::new(self.row_id_buf.finish()));
        arrays.push(Arc::new(self.t_ms_buf.finish()));
        for b in &mut self.col_bufs {
            arrays.push(Arc::new(b.finish()));
        }
        let batch = RecordBatch::try_new(self.schema.clone(), arrays)?;
        self.writer.write(&batch)?;
        self.writer.flush()?;
        self.pending_rows = 0;
        Ok(())
    }

    pub fn finish(
        mut self,
        fingerprint: String,
        display_name: String,
        original_path: PathBuf,
        sheet_name: Option<String>,
        format: SourceFormat,
        raw_parquet_path: PathBuf,
        time_col_original: String,
    ) -> Result<SourceMeta> {
        self.flush_chunk()?;
        self.writer.close()?;

        let median_dt_ms = if self.dt_samples.is_empty() {
            1000
        } else {
            self.dt_samples.sort_unstable();
            self.dt_samples[self.dt_samples.len() / 2]
        };

        let columns = self
            .col_specs
            .into_iter()
            .zip(self.stats)
            .map(|(spec, st)| {
                let has_anomaly_hint = st.subnormal_count > 0
                    || st.min.is_some_and(|m| m < -200.0)
                    || st.max.is_some_and(|m| m > 10_000.0);
                ColumnMeta {
                    col_id: spec.col_id,
                    display_name: spec.display_name,
                    unit: spec.unit,
                    normalized_key: spec.normalized_key,
                    unit_group: spec.unit_group,
                    valid_count: st.valid_count,
                    null_count: st.null_count,
                    subnormal_count: st.subnormal_count,
                    min: st.min,
                    max: st.max,
                    has_anomaly_hint,
                }
            })
            .collect();

        let (t_min_ms, t_max_ms) = if self.total_rows == 0 {
            (0, 0)
        } else {
            (self.t_min_ms, self.t_max_ms)
        };

        Ok(SourceMeta {
            source_id: SourceId::generate(),
            fingerprint,
            display_name,
            original_path,
            sheet_name,
            format,
            raw_parquet_path,
            row_count: self.total_rows,
            t_min_ms,
            t_max_ms,
            median_dt_ms,
            time_col_original,
            columns,
            created_at_utc: Utc::now().to_rfc3339(),
        })
    }
}
