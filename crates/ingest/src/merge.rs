//! Append / splice support for same-device multi-segment recordings.
//!
//! A device often writes one file per shift, so a single logical channel lives in
//! several files. `merge_parquet_segments` splices those standardized
//! `raw/<fingerprint>.parquet` files into ONE new raw Parquet:
//!
//! * a single `_t_ms` axis (`MYPLOT_SPEC.md` Section 3 — never resample, never merge by row number),
//! * rows ordered by `_t_ms` through a streaming k-way merge (each segment is already monotonic),
//! * the union of numeric columns (missing cells become null, never fabricated),
//! * peak RAM = one Arrow batch per segment (65,536 rows) instead of the whole table.
//!
//! Downstream the natural time gap between two segments exceeds
//! `gap_multiplier × median_dt`, so `m4_downsample` splits the polyline and the
//! canvas shows a clean blank between segments.

use anyhow::{Context, Result, bail};
use arrow_array::cast::AsArray;
use arrow_array::builder::{Float64Builder, Int64Builder, UInt64Builder};
use arrow_array::types::{Float32Type, Float64Type, Int64Type};
use arrow_array::{Array, RecordBatch};
use arrow_schema::{DataType, Field, Schema};
use myplot_contract::{COL_ROW_ID, COL_T_MS};
use parquet::arrow::ArrowWriter;
use parquet::arrow::arrow_reader::{ParquetRecordBatchReader, ParquetRecordBatchReaderBuilder};
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Flush size for the merged output (mirrors `writer::ROW_GROUP_SIZE`).
const MERGE_FLUSH_ROWS: usize = 65_536;

/// Result of splicing N raw segments into one continuous raw Parquet.
#[derive(Debug, Clone)]
pub struct SegmentMergeOutcome {
    pub parquet_path: PathBuf,
    pub row_count: u64,
    pub t_min_ms: i64,
    pub t_max_ms: i64,
    pub median_dt_ms: i64,
    /// Numeric (non `_row_id` / `_t_ms`) columns present in the merged file.
    pub columns: Vec<String>,
}

/// Read only the Arrow schema of a Parquet file and return its column names.
/// Used to prune cleaning-derived columns that no longer exist after a step is
/// disabled or deleted (avoids dead columns lingering in the sidebar).
pub fn read_parquet_column_names(path: &Path) -> Result<Vec<String>> {
    let file = File::open(path)
        .with_context(|| format!("cannot open parquet {}", path.display()))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)
        .with_context(|| format!("cannot read parquet schema {}", path.display()))?;
    Ok(builder
        .schema()
        .fields()
        .iter()
        .map(|f| f.name().clone())
        .collect())
}

/// How a single output column is fetched from a given segment batch.
#[derive(Debug, Clone, Copy)]
enum ColFetch {
    Missing,
    F64(usize),
    F32(usize),
    I64(usize),
}

fn fetch_value(batch: &RecordBatch, spec: ColFetch, row: usize) -> Option<f64> {
    match spec {
        ColFetch::Missing => None,
        ColFetch::F64(idx) => {
            let arr = batch.column(idx).as_primitive_opt::<Float64Type>()?;
            (!arr.is_null(row)).then(|| arr.value(row))
        }
        ColFetch::F32(idx) => {
            let arr = batch.column(idx).as_primitive_opt::<Float32Type>()?;
            (!arr.is_null(row)).then(|| arr.value(row) as f64)
        }
        ColFetch::I64(idx) => {
            let arr = batch.column(idx).as_primitive_opt::<Int64Type>()?;
            (!arr.is_null(row)).then(|| arr.value(row) as f64)
        }
    }
}

fn resolve_fetch(field: Option<&Field>) -> ColFetch {
    match field.map(|f| f.data_type()) {
        Some(DataType::Float64) => ColFetch::F64(0), // index patched by caller
        Some(DataType::Float32) => ColFetch::F32(0),
        Some(DataType::Int64) => ColFetch::I64(0),
        _ => ColFetch::Missing,
    }
}

fn fetch_kind(idx: usize, field: Option<&Field>) -> ColFetch {
    match resolve_fetch(field) {
        ColFetch::Missing => ColFetch::Missing,
        ColFetch::F64(_) => ColFetch::F64(idx),
        ColFetch::F32(_) => ColFetch::F32(idx),
        ColFetch::I64(_) => ColFetch::I64(idx),
    }
}

/// Streaming cursor over one segment file.
struct SegmentCursor {
    path: PathBuf,
    reader: ParquetRecordBatchReader,
    batch: Option<RecordBatch>,
    row: usize,
    /// Per output column: how to fetch it from `batch`.
    fetches: Vec<ColFetch>,
    /// Index of `_t_ms` inside the current batch.
    t_idx: usize,
    finished: bool,
    last_t_ms: Option<i64>,
    dt_samples: Vec<i64>,
}

impl SegmentCursor {
    fn open(path: &Path, headers: &[String]) -> Result<Self> {
        let file = File::open(path)
            .with_context(|| format!("cannot open segment parquet {}", path.display()))?;
        let builder = ParquetRecordBatchReaderBuilder::try_new(file)
            .with_context(|| format!("cannot read segment schema {}", path.display()))?;
        let schema = builder.schema().clone();
        let t_idx = schema
            .index_of(COL_T_MS)
            .map_err(|_| anyhow::anyhow!("segment {} has no {COL_T_MS} column", path.display()))?;
        let fetches = headers
            .iter()
            .map(|h| {
                let field = schema.field_with_name(h).ok();
                let idx = schema.index_of(h).unwrap_or(0);
                fetch_kind(idx, field)
            })
            .collect();
        let reader = builder
            .with_batch_size(MERGE_FLUSH_ROWS)
            .build()
            .with_context(|| format!("cannot build reader for {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            reader,
            batch: None,
            row: 0,
            fetches,
            t_idx,
            finished: false,
            last_t_ms: None,
            dt_samples: Vec::new(),
        })
    }

    /// Pull the next Arrow batch; returns `false` once the file is exhausted.
    fn advance_batch(&mut self) -> Result<bool> {
        match self.reader.next() {
            Some(Ok(batch)) => {
                self.row = 0;
                self.batch = Some(batch);
                Ok(true)
            }
            Some(Err(e)) => Err(e).with_context(|| {
                format!("failed reading batch from segment {}", self.path.display())
            }),
            None => {
                self.batch = None;
                self.finished = true;
                Ok(false)
            }
        }
    }

    fn ensure_batch(&mut self) -> Result<bool> {
        loop {
            match &self.batch {
                Some(batch) if self.row < batch.num_rows() => return Ok(true),
                _ => {
                    if !self.advance_batch()? {
                        return Ok(false);
                    }
                }
            }
        }
    }

    fn current_t_ms(&self) -> Result<i64> {
        let batch = self
            .batch
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("segment {} has no batch", self.path.display()))?;
        let arr = batch
            .column(self.t_idx)
            .as_primitive_opt::<Int64Type>()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "segment {} column {COL_T_MS} is not Int64",
                    self.path.display()
                )
            })?;
        Ok(arr.value(self.row))
    }

    fn record_dt(&mut self, t_ms: i64) {
        if let Some(prev) = self.last_t_ms {
            let dt = t_ms - prev;
            if dt > 0 && self.dt_samples.len() < 4096 {
                self.dt_samples.push(dt);
            }
        }
        self.last_t_ms = Some(t_ms);
    }

    fn median_dt_ms(&self) -> Option<i64> {
        if self.dt_samples.is_empty() {
            return None;
        }
        let mut v = self.dt_samples.clone();
        v.sort_unstable();
        Some(v[v.len() / 2])
    }
}

fn median_of(values: &[i64]) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_unstable();
    Some(v[v.len() / 2])
}

/// Splice `segments` into one continuous raw Parquet written at `out_path`.
///
/// Column set = union of all segment columns (ordered by first appearance), values
/// come from the matching column of whichever segment owns the row, `null` when absent.
pub fn merge_parquet_segments(out_path: &Path, segments: &[PathBuf]) -> Result<SegmentMergeOutcome> {
    if segments.is_empty() {
        bail!("nothing to merge: empty segment list");
    }
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create directory {}", parent.display()))?;
    }

    // 1. Union of numeric column names, ordered by first appearance across segments.
    let mut headers: Vec<String> = Vec::new();
    let mut seen: HashMap<String, ()> = HashMap::new();
    for seg in segments {
        let names = read_parquet_column_names(seg)?;
        let numeric: Vec<String> = names
            .into_iter()
            .filter(|n| n != COL_ROW_ID && n != COL_T_MS)
            .collect();
        for n in &numeric {
            if seen.insert(n.clone(), ()).is_none() {
                headers.push(n.clone());
            }
        }
    }

    // 2. Output schema: _row_id, _t_ms, then all union columns as nullable Float64.
    let mut fields = vec![
        Field::new(COL_ROW_ID, DataType::UInt64, false),
        Field::new(COL_T_MS, DataType::Int64, false),
    ];
    for h in &headers {
        fields.push(Field::new(h, DataType::Float64, true));
    }
    let schema = Arc::new(Schema::new(fields));

    let tmp_path = myplot_contract::tmp_path_for(out_path);
    let file = File::create(&tmp_path)
        .with_context(|| format!("cannot create merge target {}", tmp_path.display()))?;
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(Default::default()))
        .set_max_row_group_size(MERGE_FLUSH_ROWS)
        .build();
    let mut writer = ArrowWriter::try_new(file, schema.clone(), Some(props))?;

    // 3. Streaming k-way merge ordered by `_t_ms`.
    let mut cursors: Vec<SegmentCursor> = Vec::with_capacity(segments.len());
    for seg in segments {
        cursors.push(SegmentCursor::open(seg, &headers)?);
    }

    let mut row_id_buf = UInt64Builder::with_capacity(MERGE_FLUSH_ROWS);
    let mut t_buf = Int64Builder::with_capacity(MERGE_FLUSH_ROWS);
    let mut col_bufs: Vec<Float64Builder> = headers
        .iter()
        .map(|_| Float64Builder::with_capacity(MERGE_FLUSH_ROWS))
        .collect();
    let mut pending = 0usize;
    let mut row_count: u64 = 0;
    let mut t_min = i64::MAX;
    let mut t_max = i64::MIN;
    let mut last_t: Option<i64> = None;

    let flush = |writer: &mut ArrowWriter<File>,
                 row_id_buf: &mut UInt64Builder,
                 t_buf: &mut Int64Builder,
                 col_bufs: &mut [Float64Builder]|
     -> Result<()> {
        let mut arrays: Vec<arrow_array::ArrayRef> = Vec::with_capacity(2 + col_bufs.len());
        arrays.push(Arc::new(row_id_buf.finish()));
        arrays.push(Arc::new(t_buf.finish()));
        for buf in col_bufs.iter_mut() {
            arrays.push(Arc::new(buf.finish()));
        }
        let batch = RecordBatch::try_new(schema.clone(), arrays)?;
        writer.write(&batch)?;
        Ok(())
    };

    loop {
        // Pick the cursor whose next `_t_ms` is the smallest.
        let mut best: Option<(usize, i64)> = None;
        for i in 0..cursors.len() {
            if !cursors[i].ensure_batch()? {
                continue;
            }
            let t = cursors[i].current_t_ms()?;
            if best.is_none_or(|(_, bt)| t < bt) {
                best = Some((i, t));
            }
        }
        let Some((idx, t_ms)) = best else {
            break;
        };

        row_id_buf.append_value(row_count);
        t_buf.append_value(t_ms);
        {
            let cursor = &cursors[idx];
            let batch = cursor
                .batch
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("segment {} lost its batch", cursor.path.display()))?;
            for (buf, spec) in col_bufs.iter_mut().zip(cursor.fetches.iter()) {
                match fetch_value(batch, *spec, cursor.row) {
                    Some(v) if v.is_finite() => buf.append_value(v),
                    _ => buf.append_null(),
                }
            }
        }
        cursors[idx].record_dt(t_ms);
        cursors[idx].row += 1;
        row_count += 1;
        pending += 1;
        t_min = t_min.min(t_ms);
        t_max = t_max.max(t_ms);
        last_t = Some(t_ms);

        if pending >= MERGE_FLUSH_ROWS {
            flush(&mut writer, &mut row_id_buf, &mut t_buf, &mut col_bufs)?;
            pending = 0;
        }
    }

    if pending > 0 {
        flush(&mut writer, &mut row_id_buf, &mut t_buf, &mut col_bufs)?;
    }
    writer.close()?;

    if row_count == 0 {
        let _ = std::fs::remove_file(&tmp_path);
        bail!("merged result is empty: no rows in any segment");
    }

    // 4. Median Δt = the tightest intra-segment sampling interval (gaps between segments are not sampling gaps).
    let per_segment: Vec<i64> = cursors.iter().filter_map(|c| c.median_dt_ms()).collect();
    let median_dt_ms = median_of(&per_segment).unwrap_or(1000).max(1);
    let _ = last_t;

    std::fs::rename(&tmp_path, out_path).with_context(|| {
        format!(
            "cannot commit merged parquet {} -> {}",
            tmp_path.display(),
            out_path.display()
        )
    })?;

    Ok(SegmentMergeOutcome {
        parquet_path: out_path.to_path_buf(),
        row_count,
        t_min_ms: t_min,
        t_max_ms: t_max,
        median_dt_ms,
        columns: headers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::builder::{Float64Builder, Int64Builder, UInt64Builder};
    use arrow_array::RecordBatch;

    fn write_segment(path: &Path, rows: &[(i64, f64, f64)]) {
        let schema = Arc::new(Schema::new(vec![
            Field::new(COL_ROW_ID, DataType::UInt64, false),
            Field::new(COL_T_MS, DataType::Int64, false),
            Field::new("Flow (kg/h)", DataType::Float64, true),
            Field::new("Core Temp (°C)", DataType::Float64, true),
        ]));
        let mut rid = UInt64Builder::new();
        let mut t = Int64Builder::new();
        let mut a = Float64Builder::new();
        let mut b = Float64Builder::new();
        for (i, (ts, va, vb)) in rows.iter().enumerate() {
            rid.append_value(i as u64);
            t.append_value(*ts);
            a.append_value(*va);
            b.append_value(*vb);
        }
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(rid.finish()),
                Arc::new(t.finish()),
                Arc::new(a.finish()),
                Arc::new(b.finish()),
            ],
        )
        .unwrap();
        let file = File::create(path).unwrap();
        let mut w = ArrowWriter::try_new(file, schema, None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
    }

    #[test]
    fn merges_two_disjoint_segments_in_time_order() {
        let dir = std::env::temp_dir().join(format!("myplot_merge_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s1 = dir.join("seg1.parquet");
        let s2 = dir.join("seg2.parquet");
        // Second segment starts AFTER the first one ends (same device, next shift).
        write_segment(
            &s1,
            &[(1000, 1.0, 10.0), (2000, 2.0, 11.0), (3000, 3.0, 12.0)],
        );
        write_segment(
            &s2,
            &[(500_000, 4.0, 13.0), (501_000, 5.0, 14.0)],
        );

        let out = dir.join("merged.parquet");
        let outcome = merge_parquet_segments(&out, &[s1.clone(), s2.clone()]).unwrap();
        assert_eq!(outcome.row_count, 5);
        assert_eq!(outcome.t_min_ms, 1000);
        assert_eq!(outcome.t_max_ms, 501_000);
        assert_eq!(outcome.columns.len(), 2);
        assert!(outcome.columns.contains(&"Flow (kg/h)".to_string()));
        // Median Δt must come from inside a segment, never from the 497 s splice gap.
        assert_eq!(outcome.median_dt_ms, 1000);

        let names = read_parquet_column_names(&out).unwrap();
        assert_eq!(names.len(), 4);
        assert!(names.contains(&COL_T_MS.to_string()));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn merge_is_order_independent() {
        let dir = std::env::temp_dir().join(format!("myplot_merge_ord_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s1 = dir.join("a.parquet");
        let s2 = dir.join("b.parquet");
        write_segment(&s1, &[(10_000, 9.0, 90.0)]);
        write_segment(&s2, &[(5_000, 8.0, 80.0)]);

        let out_a = dir.join("merged_ab.parquet");
        let out_b = dir.join("merged_ba.parquet");
        let a = merge_parquet_segments(&out_a, &[s1.clone(), s2.clone()]).unwrap();
        let b = merge_parquet_segments(&out_b, &[s2, s1]).unwrap();
        assert_eq!(a.row_count, b.row_count);
        assert_eq!(a.t_min_ms, b.t_min_ms);
        assert_eq!(a.t_max_ms, b.t_max_ms);
        assert_eq!(a.t_min_ms, 5_000);

        std::fs::remove_dir_all(&dir).ok();
    }
}
