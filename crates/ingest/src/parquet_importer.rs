use crate::writer::StreamingParquetWriter;
use crate::{ProgressCallback, TableImporter};
use anyhow::{Context, Result, anyhow};
use arrow_array::Array;
use arrow_array::cast::AsArray;
use arrow_array::types::{Float32Type, Float64Type, Int64Type};
use arrow_schema::DataType;
use chrono::Utc;
use myplot_contract::{
    COL_ROW_ID, COL_T_MS, ColumnMeta, IngestOptions, PreviewTable, SourceFormat, SourceId,
    SourceMeta, normalize_col_name, parse_name_and_unit,
};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use std::fs::File;
use std::path::Path;

/// Zero-conversion Parquet mount (for already-standardized MyPlot Parquets) or streaming projection
/// (for arbitrary external Parquet files).
pub struct ParquetImporter;

impl TableImporter for ParquetImporter {
    fn supports(&self, path: &Path) -> bool {
        path.extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("parquet") || e.eq_ignore_ascii_case("pq"))
    }

    fn format(&self) -> SourceFormat {
        SourceFormat::Parquet
    }

    fn preview(&self, path: &Path, _sheet_name: Option<&str>) -> Result<PreviewTable> {
        let file = File::open(path)?;
        let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
        let schema = builder.schema().clone();
        let headers: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
        let reader = builder.with_batch_size(50).build()?;

        let mut sample_rows = vec![headers.clone()];
        for batch_res in reader {
            let batch = batch_res?;
            for row in 0..batch.num_rows().min(49) {
                let mut r = Vec::with_capacity(batch.num_columns());
                for c in 0..batch.num_columns() {
                    let col = batch.column(c);
                    let cell = if col.is_null(row) {
                        String::new()
                    } else if let Some(arr) = col.as_primitive_opt::<Int64Type>() {
                        arr.value(row).to_string()
                    } else if let Some(arr) = col.as_primitive_opt::<Float64Type>() {
                        format!("{:.6}", arr.value(row))
                    } else if let Some(arr) = col.as_primitive_opt::<Float32Type>() {
                        format!("{:.6}", arr.value(row))
                    } else {
                        "...".to_string()
                    };
                    r.push(cell);
                }
                sample_rows.push(r);
                if sample_rows.len() >= 50 {
                    break;
                }
            }
            if sample_rows.len() >= 50 {
                break;
            }
        }

        let detected_time_col = headers
            .iter()
            .position(|h| h == COL_T_MS || h.to_lowercase().contains("time"))
            .unwrap_or(0);

        Ok(PreviewTable {
            path: path.to_path_buf(),
            format: SourceFormat::Parquet,
            sheets: Vec::new(),
            selected_sheet: None,
            sample_rows,
            detected_header_row: 0,
            detected_time_col,
            detected_headers: headers,
            detected_delimiter: None,
            banner_kv: Vec::new(),
        })
    }

    fn ingest_to_parquet(
        &self,
        opts: &IngestOptions,
        fingerprint: &str,
        out_parquet: &Path,
        mut progress: Option<ProgressCallback<'_>>,
    ) -> Result<SourceMeta> {
        let file = File::open(&opts.path)?;
        let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
        let schema = builder.schema().clone();
        let headers: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
        let time_col_original = headers
            .get(opts.time_col)
            .cloned()
            .unwrap_or_else(|| COL_T_MS.to_string());

        let mut writer = StreamingParquetWriter::create(out_parquet, &headers, opts.time_col)?;
        let reader = builder.with_batch_size(16_384).build()?;
        let mut val_buf = Vec::with_capacity(writer.num_value_columns());
        let mut fallback_t = 0i64;

        for batch_res in reader {
            let batch = batch_res?;
            for row in 0..batch.num_rows() {
                let t_ms = extract_i64(batch.column(opts.time_col), row).unwrap_or_else(|| {
                    fallback_t += 1000;
                    fallback_t
                });
                val_buf.clear();
                for c in 0..batch.num_columns() {
                    if c == opts.time_col {
                        continue;
                    }
                    val_buf.push(extract_f64(batch.column(c), row));
                }
                writer.push_row(t_ms, &val_buf)?;
            }
            if let Some(cb) = progress.as_mut() {
                cb(writer.total_rows());
            }
        }

        let display_name = opts.display_name.clone().unwrap_or_else(|| {
            opts.path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("data.parquet")
                .to_string()
        });

        writer.finish(
            fingerprint.to_string(),
            display_name,
            opts.path.clone(),
            None,
            SourceFormat::Parquet,
            out_parquet.to_path_buf(),
            time_col_original,
        )
    }
}

/// Zero-conversion direct mount when a Parquet file already contains `_row_id` and `_t_ms`.
pub fn try_mount_direct(opts: &IngestOptions, fingerprint: &str) -> Result<SourceMeta> {
    let file = File::open(&opts.path)
        .with_context(|| format!("failed to open parquet {}", opts.path.display()))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    let schema = builder.schema().clone();
    if schema.index_of(COL_ROW_ID).is_err() || schema.index_of(COL_T_MS).is_err() {
        return Err(anyhow!("parquet does not have standardized _row_id/_t_ms"));
    }

    let row_count = builder.metadata().file_metadata().num_rows() as u64;
    let mut columns = Vec::new();
    for field in schema.fields() {
        let name = field.name();
        if name == COL_ROW_ID || name == COL_T_MS {
            continue;
        }
        if matches!(
            field.data_type(),
            DataType::Float64 | DataType::Float32 | DataType::Int64 | DataType::Int32
        ) {
            let (display_name, unit) = parse_name_and_unit(name);
            let unit_group = unit.clone().unwrap_or_else(|| "默认".to_string());
            columns.push(ColumnMeta {
                col_id: name.clone(),
                display_name,
                unit,
                normalized_key: normalize_col_name(name),
                unit_group,
                valid_count: row_count,
                null_count: 0,
                subnormal_count: 0,
                min: None,
                max: None,
                has_anomaly_hint: false,
            });
        }
    }

    // Read only `_t_ms` to compute t_min/t_max/median_dt without loading data columns
    let t_idx = schema.index_of(COL_T_MS)?;
    let mask = parquet::arrow::ProjectionMask::roots(builder.parquet_schema(), [t_idx]);
    let reader = builder.with_projection(mask).with_batch_size(65_536).build()?;
    let mut t_min_ms = i64::MAX;
    let mut t_max_ms = i64::MIN;
    let mut prev_t: Option<i64> = None;
    let mut dts = Vec::with_capacity(4096);

    for batch_res in reader {
        let batch = batch_res?;
        if let Some(arr) = batch.column(0).as_primitive_opt::<Int64Type>() {
            for i in 0..arr.len() {
                if !arr.is_null(i) {
                    let t = arr.value(i);
                    t_min_ms = t_min_ms.min(t);
                    t_max_ms = t_max_ms.max(t);
                    if let Some(p) = prev_t {
                        let dt = t - p;
                        if dt > 0 && dts.len() < 4096 {
                            dts.push(dt);
                        }
                    }
                    prev_t = Some(t);
                }
            }
        }
    }

    let median_dt_ms = if dts.is_empty() {
        1000
    } else {
        dts.sort_unstable();
        dts[dts.len() / 2]
    };

    let display_name = opts.display_name.clone().unwrap_or_else(|| {
        opts.path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("data.parquet")
            .to_string()
    });

    Ok(SourceMeta {
        source_id: SourceId::generate(),
        fingerprint: fingerprint.to_string(),
        display_name,
        original_path: opts.path.clone(),
        sheet_name: None,
        format: SourceFormat::Parquet,
        raw_parquet_path: opts.path.clone(),
        row_count,
        t_min_ms: if row_count == 0 { 0 } else { t_min_ms },
        t_max_ms: if row_count == 0 { 0 } else { t_max_ms },
        median_dt_ms,
        time_col_original: COL_T_MS.to_string(),
        columns,
        created_at_utc: Utc::now().to_rfc3339(),
    })
}

fn extract_i64(col: &dyn arrow_array::Array, row: usize) -> Option<i64> {
    if col.is_null(row) {
        return None;
    }
    if let Some(arr) = col.as_primitive_opt::<Int64Type>() {
        return Some(arr.value(row));
    }
    if let Some(arr) = col.as_primitive_opt::<Float64Type>() {
        return Some(arr.value(row).round() as i64);
    }
    None
}

fn extract_f64(col: &dyn arrow_array::Array, row: usize) -> Option<f64> {
    if col.is_null(row) {
        return None;
    }
    if let Some(arr) = col.as_primitive_opt::<Float64Type>() {
        return Some(arr.value(row));
    }
    if let Some(arr) = col.as_primitive_opt::<Float32Type>() {
        return Some(arr.value(row) as f64);
    }
    if let Some(arr) = col.as_primitive_opt::<Int64Type>() {
        return Some(arr.value(row) as f64);
    }
    None
}
