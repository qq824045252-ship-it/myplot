use crate::io::{scan_parquet_lazy, write_df_parquet_atomic};
use anyhow::{Result, anyhow};
use myplot_contract::{
    AppPaths, ArithmeticOp, BoundsAction, COL_ROW_ID, COL_T_MS, CleaningOp, CleaningPipeline,
    RollingKind, WindowUnit, compute_cleaned_fingerprint,
};
use polars::prelude::*;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct CleanOutcome {
    pub cleaned_fingerprint: String,
    pub cleaned_parquet_path: PathBuf,
    pub row_count: u64,
    pub cache_hit: bool,
    pub affected_columns: Vec<String>,
}

/// Execute a non-destructive `CleaningPipeline` on `raw_parquet` using Polars `LazyFrame`
/// and write the result atomically to `~/.cache/myplot/cleaned/<fingerprint>.parquet`.
/// Never modifies the original `raw/*.parquet`.
pub fn apply_cleaning_pipeline(
    paths: &AppPaths,
    raw_fingerprint: &str,
    raw_parquet: &Path,
    median_dt_ms: i64,
    pipeline: &CleaningPipeline,
) -> Result<CleanOutcome> {
    paths.ensure_dirs()?;
    let enabled_steps: Vec<_> = pipeline.steps.iter().filter(|s| s.enabled).cloned().collect();
    let pipeline_json = serde_json::to_string(&enabled_steps)?;
    let cleaned_fp = compute_cleaned_fingerprint(raw_fingerprint, &pipeline_json);
    let target_path = paths.cleaned_parquet(&cleaned_fp);

    // Inspect schema from raw parquet
    let mut lf = scan_parquet_lazy(raw_parquet)?;
    let schema = lf.collect_schema()?;
    let all_numeric_cols: Vec<String> = schema
        .iter_names_and_dtypes()
        .filter(|(name, dt)| {
            let n = name.as_str();
            n != COL_ROW_ID && n != COL_T_MS && dt.is_float()
        })
        .map(|(name, _)| name.to_string())
        .collect();

    let mut affected: Vec<String> = Vec::new();
    for step in &enabled_steps {
        match &step.op {
            CleaningOp::SubnormalToZero { columns, .. }
            | CleaningOp::ClampNegativeZero { columns } => {
                if columns.is_empty() {
                    affected.extend(all_numeric_cols.iter().cloned());
                } else {
                    affected.extend(columns.iter().cloned());
                }
            }
            CleaningOp::BoundsFilter { column, .. }
            | CleaningOp::SpikeRemoval { column, .. } => affected.push(column.clone()),
            CleaningOp::RollingFilter {
                column, output_col, ..
            } => affected.push(output_col.clone().unwrap_or_else(|| column.clone())),
            CleaningOp::DerivedArithmetic { output_col, .. }
            | CleaningOp::DerivedDiff { output_col, .. }
            | CleaningOp::DerivedIntegral { output_col, .. } => {
                affected.push(output_col.clone())
            }
            CleaningOp::TrimEdges { .. } => {}
        }
    }
    affected.sort();
    affected.dedup();

    if target_path.exists() {
        let existing_rows = scan_parquet_lazy(&target_path)?
            .select([len()])
            .collect()?
            .column("len")?
            .u32()?
            .get(0)
            .unwrap_or(0) as u64;
        return Ok(CleanOutcome {
            cleaned_fingerprint: cleaned_fp,
            cleaned_parquet_path: target_path,
            row_count: existing_rows,
            cache_hit: true,
            affected_columns: affected,
        });
    }

    // Track current known numeric columns as derived columns may be appended
    let mut known_cols = all_numeric_cols.clone();
    let dt_s = (median_dt_ms.max(1) as f64) / 1000.0;

    // Steps that can run purely lazily in Polars vs stateful steps (EMA, trapezoidal integral, trim tail)
    // We keep LazyFrame expressions grouped and only materialize if a stateful step requires it.
    let mut df_opt: Option<DataFrame> = None;

    for step in &enabled_steps {
        match &step.op {
            CleaningOp::SubnormalToZero { threshold, columns } => {
                let targets = if columns.is_empty() {
                    known_cols.clone()
                } else {
                    columns.clone()
                };
                let exprs: Vec<Expr> = targets
                    .iter()
                    .filter(|c| known_cols.contains(c))
                    .map(|c| {
                        when(col(c).abs().lt(lit(*threshold)))
                            .then(lit(0.0f64))
                            .otherwise(col(c))
                            .alias(c)
                    })
                    .collect();
                if !exprs.is_empty() {
                    lf = ensure_lazy(lf, &mut df_opt).with_columns(exprs);
                }
            }
            CleaningOp::TrimEdges {
                head_rows,
                tail_rows,
            } => {
                let df = materialize(lf, &mut df_opt)?;
                let h = df.height();
                let start = (*head_rows).min(h);
                let end = h.saturating_sub(*tail_rows);
                let sliced = if end > start {
                    df.slice(start as i64, end - start)
                } else {
                    df.head(Some(0))
                };
                df_opt = Some(sliced);
                lf = df_opt.as_ref().unwrap().clone().lazy();
            }
            CleaningOp::BoundsFilter {
                column,
                min,
                max,
                action,
            } => {
                if !known_cols.contains(column) {
                    continue;
                }
                let mut expr = col(column);
                if let Some(lo) = *min {
                    expr = match action {
                        BoundsAction::SetNull => when(expr.clone().lt(lit(lo)))
                            .then(lit(NULL).cast(DataType::Float64))
                            .otherwise(expr),
                        BoundsAction::Clamp => {
                            when(expr.clone().lt(lit(lo))).then(lit(lo)).otherwise(expr)
                        }
                    };
                }
                if let Some(hi) = *max {
                    expr = match action {
                        BoundsAction::SetNull => when(expr.clone().gt(lit(hi)))
                            .then(lit(NULL).cast(DataType::Float64))
                            .otherwise(expr),
                        BoundsAction::Clamp => {
                            when(expr.clone().gt(lit(hi))).then(lit(hi)).otherwise(expr)
                        }
                    };
                }
                lf = ensure_lazy(lf, &mut df_opt).with_column(expr.alias(column));
            }
            CleaningOp::ClampNegativeZero { columns } => {
                let targets = if columns.is_empty() {
                    known_cols.clone()
                } else {
                    columns.clone()
                };
                let exprs: Vec<Expr> = targets
                    .iter()
                    .filter(|c| known_cols.contains(c))
                    .map(|c| {
                        when(col(c).lt(lit(0.0f64)))
                            .then(lit(0.0f64))
                            .otherwise(col(c))
                            .alias(c)
                    })
                    .collect();
                if !exprs.is_empty() {
                    lf = ensure_lazy(lf, &mut df_opt).with_columns(exprs);
                }
            }
            CleaningOp::RollingFilter {
                column,
                kind,
                window_size,
                unit,
                output_col,
            } => {
                if !known_cols.contains(column) {
                    continue;
                }
                let win_pts = match unit {
                    WindowUnit::Points => (*window_size).round().max(1.0) as usize,
                    WindowUnit::Seconds => ((*window_size) / dt_s).round().max(1.0) as usize,
                };
                let target_col = output_col.as_deref().unwrap_or(column);
                match kind {
                    RollingKind::Mean => {
                        let opts = RollingOptionsFixedWindow {
                            window_size: win_pts,
                            min_periods: 1,
                            center: false,
                            ..Default::default()
                        };
                        lf = ensure_lazy(lf, &mut df_opt)
                            .with_column(col(column).rolling_mean(opts).alias(target_col));
                    }
                    RollingKind::Median => {
                        let opts = RollingOptionsFixedWindow {
                            window_size: win_pts,
                            min_periods: 1,
                            center: false,
                            ..Default::default()
                        };
                        lf = ensure_lazy(lf, &mut df_opt)
                            .with_column(col(column).rolling_median(opts).alias(target_col));
                    }
                    RollingKind::Ema => {
                        let mut df = materialize(lf, &mut df_opt)?;
                        let alpha = 2.0 / (win_pts as f64 + 1.0);
                        let series = df.column(column)?.f64()?;
                        let mut out = Vec::with_capacity(series.len());
                        let mut state: Option<f64> = None;
                        for v_opt in series.iter() {
                            match v_opt {
                                Some(v) if v.is_finite() => {
                                    let next = match state {
                                        Some(prev) => alpha * v + (1.0 - alpha) * prev,
                                        None => v,
                                    };
                                    state = Some(next);
                                    out.push(Some(next));
                                }
                                _ => out.push(None),
                            }
                        }
                        let new_col = Column::new(target_col.into(), out);
                        df.with_column(new_col)?;
                        df_opt = Some(df);
                        lf = df_opt.as_ref().unwrap().clone().lazy();
                    }
                }
                if !known_cols.iter().any(|c| c == target_col) {
                    known_cols.push(target_col.to_string());
                }
            }
            CleaningOp::SpikeRemoval {
                column,
                method,
                factor,
            } => {
                if !known_cols.contains(column) {
                    continue;
                }
                let mut df = materialize(lf, &mut df_opt)?;
                let ca = df.column(column)?.f64()?;
                let mut vals: Vec<f64> = ca
                    .iter()
                    .flatten()
                    .filter(|v| v.is_finite())
                    .collect();
                if vals.len() >= 4 {
                    let (lo, hi) = match method {
                        myplot_contract::OutlierMethod::Sigma3 => {
                            let k = factor.unwrap_or(3.0);
                            let mean = vals.iter().sum::<f64>() / vals.len() as f64;
                            let var = vals
                                .iter()
                                .map(|v| (v - mean).powi(2))
                                .sum::<f64>()
                                / (vals.len() as f64 - 1.0).max(1.0);
                            let std = var.sqrt();
                            (mean - k * std, mean + k * std)
                        }
                        myplot_contract::OutlierMethod::Iqr15 => {
                            let k = factor.unwrap_or(1.5);
                            vals.sort_by(|a, b| a.total_cmp(b));
                            let q1 = vals[vals.len() / 4];
                            let q3 = vals[(vals.len() * 3) / 4];
                            let iqr = q3 - q1;
                            (q1 - k * iqr, q3 + k * iqr)
                        }
                    };
                    let filtered: Vec<Option<f64>> = ca
                        .iter()
                        .map(|v_opt| match v_opt {
                            Some(v) if v.is_finite() && v >= lo && v <= hi => Some(v),
                            _ => None,
                        })
                        .collect();
                    df.with_column(Column::new(column.as_str().into(), filtered))?;
                }
                df_opt = Some(df);
                lf = df_opt.as_ref().unwrap().clone().lazy();
            }
            CleaningOp::DerivedArithmetic {
                output_col,
                left_col,
                op,
                right_col,
                right_scalar,
            } => {
                if !known_cols.contains(left_col) {
                    continue;
                }
                let rhs = if let Some(rc) = right_col {
                    col(rc)
                } else {
                    lit(right_scalar.unwrap_or(0.0))
                };
                let expr = match op {
                    ArithmeticOp::Add => col(left_col) + rhs,
                    ArithmeticOp::Sub => col(left_col) - rhs,
                    ArithmeticOp::Mul => col(left_col) * rhs,
                    ArithmeticOp::Div => when(rhs.clone().abs().lt(lit(1e-12)))
                        .then(lit(NULL).cast(DataType::Float64))
                        .otherwise(col(left_col) / rhs),
                };
                lf = ensure_lazy(lf, &mut df_opt).with_column(expr.alias(output_col));
                if !known_cols.contains(output_col) {
                    known_cols.push(output_col.clone());
                }
            }
            CleaningOp::DerivedDiff {
                output_col,
                column,
                per_second,
            } => {
                if !known_cols.contains(column) {
                    continue;
                }
                let dv = col(column) - col(column).shift(lit(1));
                let expr = if *per_second {
                    let dt = (col(COL_T_MS) - col(COL_T_MS).shift(lit(1))).cast(DataType::Float64)
                        / lit(1000.0f64);
                    when(dt.clone().gt(lit(1e-6)))
                        .then(dv / dt)
                        .otherwise(lit(NULL).cast(DataType::Float64))
                } else {
                    dv
                };
                lf = ensure_lazy(lf, &mut df_opt).with_column(expr.alias(output_col));
                if !known_cols.contains(output_col) {
                    known_cols.push(output_col.clone());
                }
            }
            CleaningOp::DerivedIntegral {
                output_col,
                column,
                time_divisor_secs,
                ignore_negative,
            } => {
                if !known_cols.contains(column) {
                    continue;
                }
                let mut df = materialize(lf, &mut df_opt)?;
                let ts = df.column(COL_T_MS)?.i64()?;
                let vs = df.column(column)?.f64()?;
                let div = time_divisor_secs.max(1e-9);
                let mut acc = 0.0f64;
                let mut out = Vec::with_capacity(df.height());
                let mut prev: Option<(i64, f64)> = None;
                for (t_opt, v_opt) in ts.iter().zip(vs.iter()) {
                    if let (Some(t), Some(mut v)) = (t_opt, v_opt) {
                        if !v.is_finite() {
                            out.push(Some(acc));
                            continue;
                        }
                        if *ignore_negative && v < 0.0 {
                            v = 0.0;
                        }
                        if let Some((pt, pv)) = prev {
                            let dt = ((t - pt).max(0) as f64) / 1000.0;
                            acc += 0.5 * (pv + v) * dt / div;
                        }
                        prev = Some((t, v));
                        out.push(Some(acc));
                    } else {
                        out.push(Some(acc));
                    }
                }
                df.with_column(Column::new(output_col.as_str().into(), out))?;
                df_opt = Some(df);
                lf = df_opt.as_ref().unwrap().clone().lazy();
                if !known_cols.contains(output_col) {
                    known_cols.push(output_col.clone());
                }
            }
        }
    }

    let mut final_df = lf
        .collect()
        .map_err(|e| anyhow!("failed to execute cleaning pipeline on {}: {e}", raw_parquet.display()))?;
    let row_count = final_df.height() as u64;
    write_df_parquet_atomic(&mut final_df, &target_path)?;

    Ok(CleanOutcome {
        cleaned_fingerprint: cleaned_fp,
        cleaned_parquet_path: target_path,
        row_count,
        cache_hit: false,
        affected_columns: affected,
    })
}

fn ensure_lazy(lf: LazyFrame, df_opt: &mut Option<DataFrame>) -> LazyFrame {
    if let Some(df) = df_opt.take() {
        df.lazy()
    } else {
        lf
    }
}

fn materialize(lf: LazyFrame, df_opt: &mut Option<DataFrame>) -> Result<DataFrame> {
    if let Some(df) = df_opt.take() {
        Ok(df)
    } else {
        Ok(lf.collect()?)
    }
}
