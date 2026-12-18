use anyhow::{Result, anyhow};
use myplot_contract::{COL_ROW_ID, COL_T_MS, TimeWindow, tmp_path_for};
use polars::prelude::*;
use std::fs::{self, File};
use std::path::Path;

/// Scan a Parquet file lazily with Polars.
pub fn scan_parquet_lazy(path: &Path) -> Result<LazyFrame> {
    let pl_path = PlRefPath::try_from_path(path)
        .map_err(|e| anyhow!("invalid parquet path {}: {e}", path.display()))?;
    LazyFrame::scan_parquet(pl_path, ScanArgsParquet::default())
        .map_err(|e| anyhow!("failed to scan parquet {}: {e}", path.display()))
}

/// Write a DataFrame atomically to Parquet (`.tmp -> rename`) using ZSTD compression.
pub fn write_df_parquet_atomic(df: &mut DataFrame, target: &Path) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = tmp_path_for(target);
    let res = (|| -> Result<()> {
        let file = File::create(&tmp)?;
        ParquetWriter::new(file)
            .with_compression(ParquetCompression::Zstd(None))
            .finish(df)?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, target)?;
    Ok(())
}

/// Load only `_t_ms` (shifted by `offset_ms`) and one target Float64 column using Polars column pruning
/// and optional `TimeWindow` predicate pushdown.
pub fn load_aligned_series(
    parquet_path: &Path,
    col_id: &str,
    offset_ms: i64,
    window: Option<TimeWindow>,
) -> Result<(Vec<i64>, Vec<f64>)> {
    let mut lf = scan_parquet_lazy(parquet_path)?.select([
        (col(COL_T_MS) + lit(offset_ms)).alias(COL_T_MS),
        col(col_id).cast(DataType::Float64).alias("__val"),
    ]);

    if let Some(w) = window {
        lf = lf.filter(
            col(COL_T_MS)
                .gt_eq(lit(w.t_start_ms))
                .and(col(COL_T_MS).lt_eq(lit(w.t_end_ms))),
        );
    }

    let df = lf
        .collect()
        .map_err(|e| anyhow!("failed to collect column '{col_id}' from {}: {e}", parquet_path.display()))?;

    let t_col = df.column(COL_T_MS)?.i64()?;
    let v_col = df.column("__val")?.f64()?;

    let mut ts = Vec::with_capacity(df.height());
    let mut vs = Vec::with_capacity(df.height());
    for (t_opt, v_opt) in t_col.iter().zip(v_col.iter()) {
        if let Some(t) = t_opt {
            ts.push(t);
            vs.push(v_opt.unwrap_or(f64::NAN));
        }
    }
    Ok((ts, vs))
}

/// Write derived overlay series (`_row_id`, `_t_ms`, and named `Float64` columns) atomically to Parquet.
pub fn write_derived_parquet(
    target: &Path,
    timestamps_ms: &[i64],
    columns: &[(&str, &[f64])],
) -> Result<()> {
    let n = timestamps_ms.len();
    let row_ids: Vec<u64> = (0..n as u64).collect();
    let mut cols: Vec<Column> = Vec::with_capacity(columns.len() + 2);
    cols.push(Column::new(COL_ROW_ID.into(), row_ids));
    cols.push(Column::new(COL_T_MS.into(), timestamps_ms.to_vec()));
    for (name, data) in columns {
        let opt_vals: Vec<Option<f64>> = data
            .iter()
            .map(|&v| if v.is_finite() { Some(v) } else { None })
            .collect();
        cols.push(Column::new((*name).into(), opt_vals));
    }
    let mut df = DataFrame::new(n, cols)?;
    write_df_parquet_atomic(&mut df, target)
}

/// Load an XY scatter pair, automatically downsampling via Polars when rows exceed `max_points` (50,000).
pub fn load_scatter_sample(
    parquet_path: &Path,
    x_col: &str,
    y_col: &str,
    offset_ms: i64,
    window: Option<TimeWindow>,
    max_points: usize,
) -> Result<Vec<(f64, f64)>> {
    let mut lf = scan_parquet_lazy(parquet_path)?.select([
        (col(COL_T_MS) + lit(offset_ms)).alias(COL_T_MS),
        col(x_col).cast(DataType::Float64).alias("__x"),
        col(y_col).cast(DataType::Float64).alias("__y"),
    ]);
    if let Some(w) = window {
        lf = lf.filter(
            col(COL_T_MS)
                .gt_eq(lit(w.t_start_ms))
                .and(col(COL_T_MS).lt_eq(lit(w.t_end_ms))),
        );
    }
    lf = lf.filter(
        col("__x")
            .is_not_null()
            .and(col("__y").is_not_null())
            .and(col("__x").is_finite())
            .and(col("__y").is_finite()),
    );
    let df = lf.collect()?;
    let n = df.height();
    let step = if n > max_points && max_points > 0 {
        (n / max_points).max(1)
    } else {
        1
    };
    let xs = df.column("__x")?.f64()?;
    let ys = df.column("__y")?.f64()?;
    let mut out = Vec::with_capacity(n.min(max_points));
    for i in (0..n).step_by(step) {
        if let (Some(x), Some(y)) = (xs.get(i), ys.get(i)) {
            out.push((x, y));
        }
    }
    Ok(out)
}

/// Export a raw or cleaned Parquet file to CSV atomically.
pub fn export_parquet_to_csv(parquet_path: &Path, output_csv: &Path) -> Result<u64> {
    let mut df = scan_parquet_lazy(parquet_path)?.collect()?;
    let rows = df.height() as u64;
    if let Some(parent) = output_csv.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = tmp_path_for(output_csv);
    let res = (|| -> Result<()> {
        let mut f = File::create(&tmp)?;
        CsvWriter::new(&mut f).include_header(true).finish(&mut df)?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(anyhow!("csv export failed: {e}"));
    }
    fs::rename(&tmp, output_csv)?;
    Ok(rows)
}
