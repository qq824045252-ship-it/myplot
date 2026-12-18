use crate::io::{load_aligned_series, write_derived_parquet};
use anyhow::{Result, anyhow, bail};
use myplot_contract::{
    AppPaths, CalcInput, CalcMetric, CalcRequest, CalcResult, CorrelationMethod,
    CorrelationRequest, CumCompareRequest, CumMeasureMode, DerivedLayerMeta, DerivedRunId,
    DeviationRequest, MetricTone, PolyDegree, SegmentComparisonRow, SeriesKey, SourceId,
    StabilityRequest, TempCompMode, TempCompRequest, TimeWindow, YAxisSlot,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

/// Runtime source resolution context passed into the calculation engine.
#[derive(Debug, Clone, Default)]
pub struct SourceContext {
    pub sources: BTreeMap<SourceId, SourceRuntimeInfo>,
    pub derived_parquets: BTreeMap<DerivedRunId, PathBuf>,
}

#[derive(Debug, Clone)]
pub struct SourceRuntimeInfo {
    pub display_name: String,
    pub active_parquet: PathBuf,
    pub offset_ms: i64,
    pub median_dt_ms: i64,
    /// Recordings of this logical source. Empty means "just `active_parquet`".
    pub segments: Vec<SegmentRuntime>,
}

/// One spliced recording as the engine sees it: its own Parquet, its own shift onto the
/// strip, and the column names it actually carries.
#[derive(Debug, Clone)]
pub struct SegmentRuntime {
    pub parquet_path: PathBuf,
    pub column_map: BTreeMap<String, String>,
    pub display_offset_ms: i64,
}

impl SourceRuntimeInfo {
    /// Single-file source: no splicing, one Parquet, one offset.
    pub fn single(
        display_name: impl Into<String>,
        active_parquet: PathBuf,
        offset_ms: i64,
        median_dt_ms: i64,
    ) -> Self {
        Self {
            display_name: display_name.into(),
            active_parquet,
            offset_ms,
            median_dt_ms,
            segments: Vec::new(),
        }
    }
}

impl SourceContext {
    pub fn load_series(
        &self,
        key: &SeriesKey,
        window: Option<TimeWindow>,
    ) -> Result<(Vec<i64>, Vec<f64>, i64, String)> {
        match key {
            SeriesKey::SourceColumn { source_id, col_id } => {
                let info = self
                    .sources
                    .get(source_id)
                    .ok_or_else(|| anyhow!("unknown source_id: {source_id}"))?;
                let (ts, vs) = if info.segments.is_empty() {
                    load_aligned_series(&info.active_parquet, col_id, info.offset_ms, window)?
                } else {
                    load_spliced_series(info, col_id, window)?
                };
                Ok((
                    ts,
                    vs,
                    info.median_dt_ms.max(1),
                    format!("{} · {col_id}", info.display_name),
                ))
            }
            SeriesKey::Derived { run_id, col_id } => {
                let path = self
                    .derived_parquets
                    .get(run_id)
                    .ok_or_else(|| anyhow!("unknown derived run_id: {run_id}"))?;
                let (ts, vs) = load_aligned_series(path, col_id, 0, window)?;
                let dt = estimate_median_dt(&ts);
                Ok((ts, vs, dt, col_id.clone()))
            }
        }
    }

    pub fn offsets_snapshot(&self, keys: &[&SeriesKey]) -> BTreeMap<String, i64> {
        let mut map = BTreeMap::new();
        for k in keys {
            if let Some(sid) = k.source_id() {
                if let Some(info) = self.sources.get(sid) {
                    map.insert(sid.0.clone(), info.offset_ms);
                }
            }
        }
        map
    }
}

/// Read one column across every segment of a spliced source.
///
/// Segments are concatenated on the display clock and separated by a single `NaN`
/// break row: filters, differences and trapezoid integrals therefore never reach
/// across a seam, while timestamps stay truthful.
fn load_spliced_series(
    info: &SourceRuntimeInfo,
    col_id: &str,
    window: Option<TimeWindow>,
) -> Result<(Vec<i64>, Vec<f64>)> {
    let mut ts_out = Vec::new();
    let mut vs_out = Vec::new();
    for seg in &info.segments {
        // A segment only carries the columns its map lists; skip the others instead of
        // failing the whole calculation.
        if !seg.column_map.is_empty() && !seg.column_map.contains_key(col_id) {
            continue;
        }
        let col = seg
            .column_map
            .get(col_id)
            .map(|c| c.as_str())
            .unwrap_or(col_id);
        let offset = info.offset_ms.saturating_add(seg.display_offset_ms);
        let (ts, vs) = load_aligned_series(&seg.parquet_path, col, offset, window)?;
        if ts.is_empty() {
            continue;
        }
        if !ts_out.is_empty() {
            let seam = *ts_out.last().unwrap();
            ts_out.push(seam);
            vs_out.push(f64::NAN);
        }
        ts_out.extend_from_slice(&ts);
        vs_out.extend_from_slice(&vs);
    }
    Ok((ts_out, vs_out))
}

/// Dispatch any of the 4 built-in scientific calculations.
pub fn execute_calc(
    paths: &AppPaths,
    ctx: &SourceContext,
    req: &CalcRequest,
) -> Result<CalcResult> {
    paths.ensure_dirs()?;
    match req {
        CalcRequest::TempComp(r) => run_temp_comp(paths, ctx, r),
        CalcRequest::CumCompare(r) => run_cum_compare(ctx, r),
        CalcRequest::Correlation(r) => run_correlation(ctx, r),
        CalcRequest::Deviation(r) => run_deviation(paths, ctx, r),
        CalcRequest::Stability(r) => run_stability(paths, ctx, r),
    }
}

/// 1. Temperature Compensation (`temp_comp`):
///    - Fit linear `b_hat = k*a + d` or quadratic `b_hat = k2*a^2 + k1*a + d`
///    - Or apply known coefficients forward
///    - Produces fitted curve `b_hat` + compensated net signal `r1 = b - (b_hat - b_hat(a_ref))`
fn run_temp_comp(
    paths: &AppPaths,
    ctx: &SourceContext,
    req: &TempCompRequest,
) -> Result<CalcResult> {
    let t0 = Instant::now();
    let run_id = DerivedRunId::generate();

    // Load temperature (a) and signal (b) from Curve or Manual inputs
    let (ts, a_vals, b_vals, a_label, b_label, offsets) = match (&req.temp_input, &req.signal_input)
    {
        (
            CalcInput::Curve {
                series: sa,
                label: la,
            },
            CalcInput::Curve {
                series: sb,
                label: lb,
            },
        ) => {
            let (ta, va, dta, _) = ctx.load_series(sa, req.work_window)?;
            let (tb, vb, dtb, _) = ctx.load_series(sb, req.work_window)?;
            let (base_t, aligned_a, aligned_b) = align_pair_to_slower(&ta, &va, dta, &tb, &vb, dtb);
            let offsets = ctx.offsets_snapshot(&[sa, sb]);
            (base_t, aligned_a, aligned_b, la.clone(), lb.clone(), offsets)
        }
        (CalcInput::Manual { label: la, points }, _) => {
            let mut ts = Vec::with_capacity(points.len());
            let mut av = Vec::with_capacity(points.len());
            let mut bv = Vec::with_capacity(points.len());
            for (i, p) in points.iter().enumerate() {
                ts.push(i as i64 * 1000);
                av.push(p.x);
                bv.push(p.y);
            }
            (ts, av, bv, la.clone(), "手动信号".to_string(), BTreeMap::new())
        }
        (_, CalcInput::Manual { label: lb, points }) => {
            let mut ts = Vec::with_capacity(points.len());
            let mut av = Vec::with_capacity(points.len());
            let mut bv = Vec::with_capacity(points.len());
            for (i, p) in points.iter().enumerate() {
                ts.push(i as i64 * 1000);
                av.push(p.x);
                bv.push(p.y);
            }
            (ts, av, bv, "手动温度".to_string(), lb.clone(), BTreeMap::new())
        }
    };

    let pairs: Vec<(f64, f64)> = a_vals
        .iter()
        .zip(b_vals.iter())
        .filter(|(a, b)| a.is_finite() && b.is_finite())
        .map(|(&a, &b)| (a, b))
        .collect();
    if pairs.len() < 3 {
        bail!("温度补偿需要至少 3 个有效同步数据点（当前仅 {} 个）", pairs.len());
    }

    let deg = match req.degree {
        PolyDegree::Linear => 1usize,
        PolyDegree::Quadratic => 2usize,
    };

    let coeffs = match req.mode {
        TempCompMode::FitCoefficients => polyfit(&pairs, deg)?,
        TempCompMode::ApplyKnown => {
            if req.known_coeffs.len() < deg + 1 {
                bail!(
                    "套用已知系数需要 {} 个系数 [d, k1{}]",
                    deg + 1,
                    if deg == 2 { ", k2" } else { "" }
                );
            }
            req.known_coeffs[..=deg].to_vec()
        }
    };

    let a_ref = req.ref_temp.unwrap_or_else(|| {
        pairs.iter().map(|(a, _)| *a).sum::<f64>() / pairs.len() as f64
    });
    let b_ref_hat = eval_poly(&coeffs, a_ref);

    let mut b_hat = Vec::with_capacity(ts.len());
    let mut r1_net = Vec::with_capacity(ts.len());
    for (&a, &b) in a_vals.iter().zip(b_vals.iter()) {
        if a.is_finite() {
            let pred = eval_poly(&coeffs, a);
            b_hat.push(pred);
            if b.is_finite() {
                r1_net.push(b - (pred - b_ref_hat));
            } else {
                r1_net.push(f64::NAN);
            }
        } else {
            b_hat.push(f64::NAN);
            r1_net.push(f64::NAN);
        }
    }

    // Compute R² and RMSE on valid pairs
    let b_mean = pairs.iter().map(|(_, b)| *b).sum::<f64>() / pairs.len() as f64;
    let mut ss_res = 0.0;
    let mut ss_tot = 0.0;
    for &(a, b) in &pairs {
        let pred = eval_poly(&coeffs, a);
        ss_res += (b - pred).powi(2);
        ss_tot += (b - b_mean).powi(2);
    }
    let rmse = (ss_res / pairs.len() as f64).sqrt();
    let r2 = if ss_tot > 1e-18 {
        1.0 - ss_res / ss_tot
    } else {
        1.0
    };

    let out_parquet = paths.derived_parquet(run_id.as_str());
    let fit_col = "temp_comp_fit";
    let net_col = "temp_comp_net";
    write_derived_parquet(&out_parquet, &ts, &[(fit_col, &b_hat), (net_col, &r1_net)])?;

    let short_a = short_label(&a_label);
    let short_b = short_label(&b_label);
    let eq_str = if deg == 1 {
        format!("b̂ = {:.5} · a {:+.5}", coeffs[1], coeffs[0])
    } else {
        format!(
            "b̂ = {:.5} · a² {:+.5} · a {:+.5}",
            coeffs[2], coeffs[1], coeffs[0]
        )
    };

    let mut metrics = vec![CalcMetric {
        label: "回归方程".into(),
        value: eq_str,
        highlight: MetricTone::Primary,
    }];
    if deg == 1 {
        metrics.push(CalcMetric {
            label: "斜率 k".into(),
            value: format!("{:+.5}", coeffs[1]),
            highlight: MetricTone::Normal,
        });
    } else {
        metrics.push(CalcMetric {
            label: "二次项 k₂".into(),
            value: format!("{:+.6}", coeffs[2]),
            highlight: MetricTone::Normal,
        });
        metrics.push(CalcMetric {
            label: "一次项 k₁".into(),
            value: format!("{:+.5}", coeffs[1]),
            highlight: MetricTone::Normal,
        });
    }
    metrics.push(CalcMetric {
        label: "截距 d".into(),
        value: format!("{:+.5}", coeffs[0]),
        highlight: MetricTone::Normal,
    });
    metrics.push(CalcMetric {
        label: "残差 RMSE".into(),
        value: format!("{rmse:.5}"),
        highlight: MetricTone::Emerald,
    });
    metrics.push(CalcMetric {
        label: "基准温度 a₀".into(),
        value: format!("{a_ref:.2}"),
        highlight: MetricTone::Normal,
    });

    let derived_layers = vec![
        DerivedLayerMeta {
            run_id: run_id.clone(),
            col_id: fit_col.into(),
            display_name: format!("TempComp({short_a}→{short_b})"),
            unit: None,
            y_axis: YAxisSlot::Y1,
            visible: true,
            dashed: true,
            color_hex: "#34D399".into(),
            parquet_path: out_parquet.clone(),
            source_offsets_snapshot: offsets.clone(),
            stale: false,
        },
        DerivedLayerMeta {
            run_id: run_id.clone(),
            col_id: net_col.into(),
            display_name: format!("Net({short_b} - ΔT)"),
            unit: None,
            y_axis: YAxisSlot::Y1,
            visible: false,
            dashed: false,
            color_hex: "#60A5FA".into(),
            parquet_path: out_parquet.clone(),
            source_offsets_snapshot: offsets,
            stale: false,
        },
    ];

    Ok(CalcResult {
        run_id,
        title: format!("拟合结果 · TempComp({short_a}→{short_b})"),
        badge: Some(format!("R² = {r2:.4}")),
        metrics,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        derived_parquet: Some(out_parquet),
        derived_layers,
        coefficients: coeffs.clone(),
        matrix_labels: Vec::new(),
        matrix_values: Vec::new(),
        segment_rows: Vec::new(),
        warnings: Vec::new(),
    })
}

/// 5. Steady state & zero drift (`stability`):
///    - valid/point counts, duration, mean, σ, P-P, CV (%)
///    - least-squares linear drift rate per hour (zero drift)
///    - optional trend baseline overlay
fn run_stability(
    paths: &AppPaths,
    ctx: &SourceContext,
    req: &StabilityRequest,
) -> Result<CalcResult> {
    let t0 = Instant::now();
    let run_id = DerivedRunId::generate();
    if req.series_list.is_empty() {
        bail!("稳态与零漂需要至少选择 1 条曲线");
    }

    let mut metrics: Vec<CalcMetric> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut grid: Option<Vec<i64>> = None;
    let mut overlays: Vec<(String, Vec<f64>)> = Vec::new();
    let mut first_label = String::new();
    let mut snapshot: BTreeMap<String, i64> = BTreeMap::new();
    let mut spread_hours = 0.0f64;

    for (idx, key) in req.series_list.iter().enumerate() {
        let (ts, vs, _, label) = ctx.load_series(key, req.work_window)?;
        if idx == 0 {
            first_label = short_label(&label);
            grid = Some(ts.clone());
            snapshot = ctx.offsets_snapshot(&[key]);
        }
        let mut count = 0usize;
        let mut sum = 0.0f64;
        let mut sum_sq = 0.0f64;
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let mut first_t: Option<i64> = None;
        let mut last_t: Option<i64> = None;
        // Least squares on (hours since first sample, value).
        let mut n = 0.0f64;
        let mut s_x = 0.0f64;
        let mut s_y = 0.0f64;
        let mut s_xx = 0.0f64;
        let mut s_xy = 0.0f64;
        for (&t, &v) in ts.iter().zip(vs.iter()) {
            // Break rows between spliced segments carry NaN: they are not samples.
            if !v.is_finite() {
                continue;
            }
            count += 1;
            sum += v;
            sum_sq += v * v;
            lo = lo.min(v);
            hi = hi.max(v);
            first_t.get_or_insert(t);
            last_t = Some(t);
            let hours = (t - first_t.unwrap_or(t)) as f64 / 3_600_000.0;
            n += 1.0;
            s_x += hours;
            s_y += v;
            s_xx += hours * hours;
            s_xy += hours * v;
        }

        let short = short_label(&label);
        if count < 3 {
            warnings.push(format!("{short}: 区间内有效点不足（{count} 个），未评估"));
            continue;
        }
        let mean = sum / count as f64;
        let var = (sum_sq / count as f64) - mean * mean;
        let std = var.max(0.0).sqrt();
        let pp = hi - lo;
        let cv_pct = if mean.abs() > 1e-12 {
            std / mean.abs() * 100.0
        } else {
            f64::NAN
        };
        let spread_h = match (first_t, last_t) {
            (Some(a), Some(b)) => (b - a).max(0) as f64 / 3_600_000.0,
            _ => 0.0,
        };
        // Slope of the least-squares line: zero drift per hour.
        let denom = n * s_xx - s_x * s_x;
        let slope = if denom.abs() > 1e-12 {
            (n * s_xy - s_x * s_y) / denom
        } else {
            0.0
        };
        let base = (s_y - slope * s_x) / n;

        metrics.push(CalcMetric {
            label: format!("{short} · 均值"),
            value: format!("{mean:.4}"),
            highlight: MetricTone::Primary,
        });
        metrics.push(CalcMetric {
            label: format!("{short} · 标准差 σ"),
            value: format!("{std:.4}"),
            highlight: MetricTone::Normal,
        });
        metrics.push(CalcMetric {
            label: format!("{short} · 峰峰值 P-P"),
            value: format!("{pp:.4}"),
            highlight: MetricTone::Normal,
        });
        metrics.push(CalcMetric {
            label: format!("{short} · 相对波动 CV"),
            value: if cv_pct.is_finite() {
                format!("{cv_pct:.3} %")
            } else {
                "—".to_string()
            },
            highlight: MetricTone::Amber,
        });
        metrics.push(CalcMetric {
            label: format!("{short} · 漂移率"),
            value: format!("{slope:+.5} / 小时"),
            highlight: if slope.abs() * spread_h.max(0.01) > pp.abs().max(1e-9) * 0.5 {
                MetricTone::Rose
            } else {
                MetricTone::Emerald
            },
        });
        metrics.push(CalcMetric {
            label: format!("{short} · 区间 / 有效点"),
            value: format!("{spread_h:.2} h · {count}/{}", ts.len()),
            highlight: MetricTone::Normal,
        });
        spread_hours = spread_hours.max(spread_h);

        if req.trend_overlay {
            if let Some(grid_t) = &grid {
                let anchor_t = first_t.unwrap_or(0);
                let trend: Vec<f64> = grid_t
                    .iter()
                    .map(|t| base + slope * ((*t - anchor_t) as f64 / 3_600_000.0))
                    .collect();
                overlays.push((format!("Trend({short})"), trend));
            }
        }
    }

    if metrics.is_empty() {
        bail!("所选曲线在区间内没有足够有效点");
    }

    let mut derived_parquet = None;
    let mut derived_layers = Vec::new();
    if req.trend_overlay && !overlays.is_empty() {
        let out_parquet = paths.derived_parquet(run_id.as_str());
        let col_names: Vec<String> = (0..overlays.len())
            .map(|i| format!("stability_trend_{}", i + 1))
            .collect();
        let cols: Vec<(&str, &[f64])> = overlays
            .iter()
            .zip(col_names.iter())
            .map(|((_, data), name)| (name.as_str(), data.as_slice()))
            .collect();
        if let Some(grid_t) = &grid {
            write_derived_parquet(&out_parquet, grid_t, &cols)?;
            for (i, (display, _)) in overlays.iter().enumerate() {
                derived_layers.push(DerivedLayerMeta {
                    run_id: run_id.clone(),
                    col_id: col_names[i].clone(),
                    display_name: display.clone(),
                    unit: None,
                    y_axis: YAxisSlot::Y1,
                    visible: true,
                    dashed: true,
                    color_hex: "#F59E0B".into(),
                    parquet_path: out_parquet.clone(),
                    source_offsets_snapshot: snapshot.clone(),
                    stale: false,
                });
            }
            derived_parquet = Some(out_parquet);
        }
    }

    Ok(CalcResult {
        run_id,
        title: format!("稳态与零漂 · {first_label}"),
        badge: Some(format!("{spread_hours:.2} h")),
        metrics,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        derived_parquet,
        derived_layers,
        coefficients: Vec::new(),
        matrix_labels: Vec::new(),
        matrix_values: Vec::new(),
        segment_rows: Vec::new(),
        warnings,
    })
}

/// 2. Cumulative Comparison (`cum_compare`):
///    - Real Δt trapezoidal integration (with ignore_negative) or CumulativeDiff
///    - Reference side: aligned curve OR manual weighed values per segment
///    - Multi-segment linear / nonlinear-integral-consistent quadratic calibration fit
fn run_cum_compare(ctx: &SourceContext, req: &CumCompareRequest) -> Result<CalcResult> {
    let t0 = Instant::now();
    let run_id = DerivedRunId::generate();
    if req.segments.is_empty() {
        bail!("累计比对需要至少 1 个有效工作区间/接料分段");
    }

    let mut rows = Vec::with_capacity(req.segments.len());
    let mut warnings = Vec::new();
    let mut total_test = 0.0;
    let mut total_ref = 0.0;

    for seg in &req.segments {
        let win = TimeWindow::normalized(seg.t_start_ms, seg.t_end_ms);
        let (ts, vs, _, _) = ctx.load_series(&req.test_series, Some(win))?;
        if ts.len() < 2 {
            warnings.push(format!("分段「{}」内待测数据不足 2 点，已跳过", seg.name));
            continue;
        }
        let duration_s = ((ts[ts.len() - 1] - ts[0]).max(0) as f64) / 1000.0;
        let (test_val, int_x, int_x2) = integrate_segment(
            &ts,
            &vs,
            req.measure_mode,
            req.time_divisor_secs,
            req.ignore_negative,
        );

        let ref_val = if let Some(manual) = seg.manual_ref_value {
            manual
        } else if let Some(ref_key) = &req.ref_series {
            let (rts, rvs, _, _) = ctx.load_series(ref_key, Some(win))?;
            if rts.len() < 2 {
                warnings.push(format!("分段「{}」内参考曲线缺段", seg.name));
                continue;
            }
            let (rv, _, _) = integrate_segment(
                &rts,
                &rvs,
                req.ref_measure_mode,
                req.ref_time_divisor_secs,
                req.ignore_negative,
            );
            rv
        } else {
            warnings.push(format!("分段「{}」既无手动称重也无参考曲线", seg.name));
            continue;
        };

        let abs_err = test_val - ref_val;
        let rel_err_pct = if ref_val.abs() > 1e-9 {
            Some(abs_err / ref_val * 100.0)
        } else {
            None
        };
        total_test += test_val;
        total_ref += ref_val;

        rows.push(SegmentComparisonRow {
            segment_id: seg.id.clone(),
            segment_name: seg.name.clone(),
            duration_s,
            test_total: test_val,
            ref_total: ref_val,
            abs_err,
            rel_err_pct,
            integral_x: int_x,
            integral_x2: int_x2,
        });
    }

    if rows.is_empty() {
        bail!("所有分段均缺少有效数据，无法完成累计比对");
    }

    let total_abs = total_test - total_ref;
    let total_rel = if total_ref.abs() > 1e-9 {
        total_abs / total_ref * 100.0
    } else {
        0.0
    };

    let mut metrics = vec![
        CalcMetric {
            label: "有效分段数".into(),
            value: format!("{} 段", rows.len()),
            highlight: MetricTone::Normal,
        },
        CalcMetric {
            label: "待测累计总计".into(),
            value: format!("{total_test:.4}"),
            highlight: MetricTone::Primary,
        },
        CalcMetric {
            label: "参考累计总计".into(),
            value: format!("{total_ref:.4}"),
            highlight: MetricTone::Normal,
        },
        CalcMetric {
            label: "总绝对偏差".into(),
            value: format!("{total_abs:+.4}"),
            highlight: if total_rel.abs() <= 1.0 {
                MetricTone::Emerald
            } else {
                MetricTone::Amber
            },
        },
        CalcMetric {
            label: "总相对偏差".into(),
            value: format!("{total_rel:+.3}%"),
            highlight: if total_rel.abs() <= 1.0 {
                MetricTone::Emerald
            } else {
                MetricTone::Rose
            },
        },
    ];

    // Multi-segment linear / nonlinear-integral-consistent quadratic calibration fit
    if let Some(deg) = req.calibration_fit {
        let div = req.time_divisor_secs.max(1e-9);
        match deg {
            PolyDegree::Linear if rows.len() >= 2 => {
                // M_ref = c1 * (∫x dt / div) + c0 * (Δt / div)
                let a_rows: Vec<Vec<f64>> = rows
                    .iter()
                    .map(|r| vec![r.integral_x, r.duration_s / div])
                    .collect();
                let b_vec: Vec<f64> = rows.iter().map(|r| r.ref_total).collect();
                if let Ok(c) = solve_least_squares(&a_rows, &b_vec) {
                    metrics.push(CalcMetric {
                        label: "一次标定系数".into(),
                        value: format!("k₁ = {:.5}, k₀ = {:+.5}", c[0], c[1]),
                        highlight: MetricTone::Primary,
                    });
                }
            }
            PolyDegree::Quadratic if rows.len() >= 3 => {
                // Strictly solves M_ref = c2*(∫x² dt/div) + c1*(∫x dt/div) + c0*(Δt/div)
                let a_rows: Vec<Vec<f64>> = rows
                    .iter()
                    .map(|r| vec![r.integral_x2, r.integral_x, r.duration_s / div])
                    .collect();
                let b_vec: Vec<f64> = rows.iter().map(|r| r.ref_total).collect();
                if let Ok(c) = solve_least_squares(&a_rows, &b_vec) {
                    metrics.push(CalcMetric {
                        label: "二次积分等价标定".into(),
                        value: format!("c₂={:.6}, c₁={:.5}, c₀={:+.5}", c[0], c[1], c[2]),
                        highlight: MetricTone::Primary,
                    });
                }
            }
            _ => {
                warnings.push("分段数量不足以拟合所选阶次标定曲线".into());
            }
        }
    }

    Ok(CalcResult {
        run_id,
        title: "累计比对汇总".into(),
        badge: Some(format!("{total_rel:+.2}%")),
        metrics,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        derived_parquet: None,
        derived_layers: Vec::new(),
        coefficients: Vec::new(),
        matrix_labels: Vec::new(),
        matrix_values: Vec::new(),
        segment_rows: rows,
        warnings,
    })
}

/// 3. Correlation Matrix (`correlation`):
///    - Pearson or Spearman
///    - Cross-rate alignment onto slower table via trapezoidal window averaging
fn run_correlation(ctx: &SourceContext, req: &CorrelationRequest) -> Result<CalcResult> {
    let t0 = Instant::now();
    let run_id = DerivedRunId::generate();
    if req.series_list.len() < 2 {
        bail!("相关系数矩阵需要选择至少 2 条曲线");
    }

    let mut loaded = Vec::with_capacity(req.series_list.len());
    for key in &req.series_list {
        let (ts, vs, dt, label) = ctx.load_series(key, req.work_window)?;
        loaded.push((ts, vs, dt, label));
    }

    // Pick the slowest sampling rate table as the reference grid
    let base_idx = loaded
        .iter()
        .enumerate()
        .max_by_key(|(_, (_, _, dt, _))| *dt)
        .map(|(i, _)| i)
        .unwrap_or(0);
    let base_ts = &loaded[base_idx].0;
    if base_ts.len() < 3 {
        bail!("工作区间内有效样本点不足 3 个");
    }

    let mut aligned_cols: Vec<Vec<f64>> = Vec::with_capacity(loaded.len());
    let mut labels = Vec::with_capacity(loaded.len());
    for (idx, (ts, vs, _, label)) in loaded.iter().enumerate() {
        labels.push(short_label(label));
        if idx == base_idx {
            aligned_cols.push(vs.clone());
        } else {
            aligned_cols.push(window_trapezoidal_average(base_ts, ts, vs));
        }
    }

    let m = aligned_cols.len();
    let mut matrix = vec![vec![1.0f64; m]; m];
    let mut max_off_diag = (0usize, 1usize, 0.0f64);

    for i in 0..m {
        for j in (i + 1)..m {
            let r = match req.method {
                CorrelationMethod::Pearson => pearson_r(&aligned_cols[i], &aligned_cols[j]),
                CorrelationMethod::Spearman => spearman_r(&aligned_cols[i], &aligned_cols[j]),
            };
            matrix[i][j] = r;
            matrix[j][i] = r;
            if r.abs() > max_off_diag.2.abs() {
                max_off_diag = (i, j, r);
            }
        }
    }

    let method_name = match req.method {
        CorrelationMethod::Pearson => "Pearson",
        CorrelationMethod::Spearman => "Spearman",
    };

    let metrics = vec![
        CalcMetric {
            label: "相关性算法".into(),
            value: method_name.into(),
            highlight: MetricTone::Primary,
        },
        CalcMetric {
            label: "慢表对齐基准点数".into(),
            value: format!("{}", base_ts.len()),
            highlight: MetricTone::Normal,
        },
        CalcMetric {
            label: "最强相关对".into(),
            value: format!(
                "{} ↔ {} (r = {:+.4})",
                labels[max_off_diag.0], labels[max_off_diag.1], max_off_diag.2
            ),
            highlight: MetricTone::Emerald,
        },
    ];

    Ok(CalcResult {
        run_id,
        title: format!("{method_name} 相关性矩阵 ({m}×{m})"),
        badge: Some(format!("r_max = {:+.4}", max_off_diag.2)),
        metrics,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        derived_parquet: None,
        derived_layers: Vec::new(),
        matrix_labels: labels,
        matrix_values: matrix,
        segment_rows: Vec::new(),
        coefficients: Vec::new(),
        warnings: Vec::new(),
    })
}

/// 4. Deviation Analysis (`deviation`):
///    - Absolute Δ and Relative % curves with denominator deadzone `|y_ref| < eps`
///    - Bias, Max+, Max-, RMSE, StdDev, and tolerance band pass rate
fn run_deviation(
    paths: &AppPaths,
    ctx: &SourceContext,
    req: &DeviationRequest,
) -> Result<CalcResult> {
    let t0 = Instant::now();
    let run_id = DerivedRunId::generate();

    let (t_test, v_test, dt_test, lbl_test) = ctx.load_series(&req.test_series, req.work_window)?;
    let (t_ref, v_ref, dt_ref, lbl_ref) = ctx.load_series(&req.ref_series, req.work_window)?;
    let (base_t, y_test, y_ref) =
        align_pair_to_slower(&t_test, &v_test, dt_test, &t_ref, &v_ref, dt_ref);
    if base_t.len() < 2 {
        bail!("工作区间内待测与参考曲线无有效重叠样本");
    }

    let mut abs_dev = Vec::with_capacity(base_t.len());
    let mut rel_dev_pct = Vec::with_capacity(base_t.len());
    let mut valid_abs = Vec::new();
    let mut valid_rel_total = 0usize;
    let mut valid_rel_pass = 0usize;
    let mut deadzone_skipped = 0usize;

    for (&yt, &yr) in y_test.iter().zip(y_ref.iter()) {
        if yt.is_finite() && yr.is_finite() {
            let d = yt - yr;
            abs_dev.push(d);
            valid_abs.push(d);
            if yr.abs() < req.deadzone_eps {
                deadzone_skipped += 1;
                rel_dev_pct.push(f64::NAN);
            } else {
                let pct = d / yr * 100.0;
                rel_dev_pct.push(pct);
                valid_rel_total += 1;
                if pct.abs() <= req.tolerance_pct {
                    valid_rel_pass += 1;
                }
            }
        } else {
            abs_dev.push(f64::NAN);
            rel_dev_pct.push(f64::NAN);
        }
    }

    if valid_abs.is_empty() {
        bail!("有效偏差样本数为 0");
    }

    let n = valid_abs.len() as f64;
    let bias = valid_abs.iter().sum::<f64>() / n;
    let max_pos = valid_abs
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let max_neg = valid_abs.iter().copied().fold(f64::INFINITY, f64::min);
    let rmse = (valid_abs.iter().map(|d| d * d).sum::<f64>() / n).sqrt();
    let std_dev = (valid_abs.iter().map(|d| (d - bias).powi(2)).sum::<f64>()
        / (n - 1.0).max(1.0))
    .sqrt();
    let pass_rate = if valid_rel_total > 0 {
        (valid_rel_pass as f64 / valid_rel_total as f64) * 100.0
    } else {
        0.0
    };

    let out_parquet = paths.derived_parquet(run_id.as_str());
    let abs_col = "dev_abs";
    let rel_col = "dev_rel_pct";
    write_derived_parquet(
        &out_parquet,
        &base_t,
        &[(abs_col, &abs_dev), (rel_col, &rel_dev_pct)],
    )?;

    let st = short_label(&lbl_test);
    let sr = short_label(&lbl_ref);
    let offsets = ctx.offsets_snapshot(&[&req.test_series, &req.ref_series]);

    let mut warnings = Vec::new();
    if deadzone_skipped > 0 {
        warnings.push(format!(
            "分母死区保护 (|y_ref| < {:.4}) 已跳过 {deadzone_skipped} 个近零点",
            req.deadzone_eps
        ));
    }

    let derived_layers = vec![
        DerivedLayerMeta {
            run_id: run_id.clone(),
            col_id: abs_col.into(),
            display_name: format!("Dev({st} - {sr})"),
            unit: None,
            y_axis: YAxisSlot::Y1,
            visible: true,
            dashed: false,
            color_hex: "#F43F5E".into(),
            parquet_path: out_parquet.clone(),
            source_offsets_snapshot: offsets.clone(),
            stale: false,
        },
        DerivedLayerMeta {
            run_id: run_id.clone(),
            col_id: rel_col.into(),
            display_name: format!("RelDev%({st}/{sr})"),
            unit: Some("%".into()),
            y_axis: YAxisSlot::Y2,
            visible: false,
            dashed: true,
            color_hex: "#FB7185".into(),
            parquet_path: out_parquet.clone(),
            source_offsets_snapshot: offsets,
            stale: false,
        },
    ];

    let metrics = vec![
        CalcMetric {
            label: "系统偏置 Bias".into(),
            value: format!("{bias:+.5}"),
            highlight: MetricTone::Primary,
        },
        CalcMetric {
            label: "RMSE / 标准差".into(),
            value: format!("{rmse:.5} / {std_dev:.5}"),
            highlight: MetricTone::Normal,
        },
        CalcMetric {
            label: "最大正 / 负偏差".into(),
            value: format!("{max_pos:+.4} / {max_neg:+.4}"),
            highlight: MetricTone::Rose,
        },
        CalcMetric {
            label: format!("±{:.2}% 误差带合格率", req.tolerance_pct),
            value: format!("{pass_rate:.2}% ({valid_rel_pass}/{valid_rel_total})"),
            highlight: if pass_rate >= 95.0 {
                MetricTone::Emerald
            } else {
                MetricTone::Amber
            },
        },
    ];

    Ok(CalcResult {
        run_id,
        title: format!("偏差分析 · Dev({st} - {sr})"),
        badge: Some(format!("合格率 {pass_rate:.1}%")),
        metrics,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        derived_parquet: Some(out_parquet),
        derived_layers,
        coefficients: Vec::new(),
        matrix_labels: Vec::new(),
        matrix_values: Vec::new(),
        segment_rows: Vec::new(),
        warnings,
    })
}

/// Align two time series onto the slower table's grid using exact trapezoidal window averaging
/// (never invents fake interpolated points; suppresses high-frequency sensor jitter).
pub fn align_pair_to_slower(
    ta: &[i64],
    va: &[f64],
    dta: i64,
    tb: &[i64],
    vb: &[f64],
    dtb: i64,
) -> (Vec<i64>, Vec<f64>, Vec<f64>) {
    if ta.len() == tb.len() && !ta.is_empty() && ta[0] == tb[0] && ta[ta.len() - 1] == tb[tb.len() - 1]
    {
        return (ta.to_vec(), va.to_vec(), vb.to_vec());
    }
    if dta >= dtb {
        let aligned_b = window_trapezoidal_average(ta, tb, vb);
        (ta.to_vec(), va.to_vec(), aligned_b)
    } else {
        let aligned_a = window_trapezoidal_average(tb, ta, va);
        (tb.to_vec(), aligned_a, vb.to_vec())
    }
}

/// For each timestamp `t_i` on the slow grid, compute the trapezoidal-weighted average of `(fast_t, fast_v)`
/// over the interval `[mid_prev, mid_next]`.
pub fn window_trapezoidal_average(slow_t: &[i64], fast_t: &[i64], fast_v: &[f64]) -> Vec<f64> {
    let n = slow_t.len();
    let mut out = vec![f64::NAN; n];
    if n == 0 || fast_t.is_empty() {
        return out;
    }
    let default_half = estimate_median_dt(slow_t) / 2;

    for i in 0..n {
        let left = if i > 0 {
            slow_t[i - 1] + (slow_t[i] - slow_t[i - 1]) / 2
        } else {
            slow_t[i] - default_half
        };
        let right = if i + 1 < n {
            slow_t[i] + (slow_t[i + 1] - slow_t[i]) / 2
        } else {
            slow_t[i] + default_half
        };

        let start = fast_t.partition_point(|&t| t < left);
        let end = fast_t.partition_point(|&t| t <= right);
        if start >= end {
            continue;
        }
        let slice_t = &fast_t[start..end];
        let slice_v = &fast_v[start..end];
        if slice_t.len() == 1 {
            out[i] = slice_v[0];
            continue;
        }
        let mut area = 0.0;
        let mut span = 0.0;
        let mut fallback_sum = 0.0;
        let mut fallback_cnt = 0usize;
        for k in 0..slice_t.len() {
            if slice_v[k].is_finite() {
                fallback_sum += slice_v[k];
                fallback_cnt += 1;
            }
            if k + 1 < slice_t.len() && slice_v[k].is_finite() && slice_v[k + 1].is_finite() {
                let dt = (slice_t[k + 1] - slice_t[k]).max(0) as f64;
                if dt > 0.0 {
                    area += 0.5 * (slice_v[k] + slice_v[k + 1]) * dt;
                    span += dt;
                }
            }
        }
        if span > 0.0 {
            out[i] = area / span;
        } else if fallback_cnt > 0 {
            out[i] = fallback_sum / fallback_cnt as f64;
        }
    }
    out
}

/// Integrate one segment: returns `(measure_total, ∫x dt / div, ∫x² dt / div)`.
fn integrate_segment(
    ts: &[i64],
    vs: &[f64],
    mode: CumMeasureMode,
    time_divisor_secs: f64,
    ignore_negative: bool,
) -> (f64, f64, f64) {
    let div = time_divisor_secs.max(1e-9);
    let mut int_x = 0.0;
    let mut int_x2 = 0.0;
    let mut first_valid: Option<f64> = None;
    let mut last_valid: Option<f64> = None;

    let mut prev: Option<(i64, f64)> = None;
    let mut diff_total = 0.0;
    for (&t, &raw_v) in ts.iter().zip(vs.iter()) {
        if !raw_v.is_finite() {
            // Seam between spliced segments: close the running chunk so the integral and
            // the cumulative difference never reach across it.
            if let (Some(a), Some(b)) = (first_valid, last_valid) {
                diff_total += b - a;
            }
            first_valid = None;
            last_valid = None;
            prev = None;
            continue;
        }
        let v = if ignore_negative && raw_v < 0.0 {
            0.0
        } else {
            raw_v
        };
        if first_valid.is_none() {
            first_valid = Some(v);
        }
        last_valid = Some(v);
        if let Some((pt, pv)) = prev {
            let dt = ((t - pt).max(0) as f64) / 1000.0;
            int_x += 0.5 * (pv + v) * dt / div;
            int_x2 += 0.5 * (pv * pv + v * v) * dt / div;
        }
        prev = Some((t, v));
    }

    let total = match mode {
        CumMeasureMode::TrapezoidalIntegral => int_x,
        CumMeasureMode::CumulativeDiff => {
            let open = match (first_valid, last_valid) {
                (Some(a), Some(b)) => b - a,
                _ => 0.0,
            };
            diff_total + open
        }
    };
    (total, int_x, int_x2)
}

fn estimate_median_dt(ts: &[i64]) -> i64 {
    if ts.len() < 2 {
        return 1000;
    }
    let mut dts: Vec<i64> = ts
        .windows(2)
        .take(512)
        .map(|w| w[1] - w[0])
        .filter(|&d| d > 0)
        .collect();
    if dts.is_empty() {
        return 1000;
    }
    dts.sort_unstable();
    dts[dts.len() / 2]
}

fn short_label(full: &str) -> String {
    let s = full.rsplit(" · ").next().unwrap_or(full);
    s.split('(').next().unwrap_or(s).trim().to_string()
}

fn eval_poly(coeffs: &[f64], x: f64) -> f64 {
    let mut acc = 0.0;
    let mut xp = 1.0;
    for &c in coeffs {
        acc += c * xp;
        xp *= x;
    }
    acc
}

/// Ordinary least squares polynomial fit returning `[c0, c1, ..., c_deg]`.
fn polyfit(pairs: &[(f64, f64)], degree: usize) -> Result<Vec<f64>> {
    let k = degree + 1;
    let a_rows: Vec<Vec<f64>> = pairs
        .iter()
        .map(|&(x, _)| {
            let mut row = Vec::with_capacity(k);
            let mut xp = 1.0;
            for _ in 0..k {
                row.push(xp);
                xp *= x;
            }
            row
        })
        .collect();
    let b_vec: Vec<f64> = pairs.iter().map(|&(_, y)| y).collect();
    solve_least_squares(&a_rows, &b_vec)
}

/// Solve normal equations `(A^T A) x = A^T b` via Gaussian elimination with partial pivoting.
fn solve_least_squares(a_rows: &[Vec<f64>], b_vec: &[f64]) -> Result<Vec<f64>> {
    let m = a_rows.len();
    if m == 0 || m != b_vec.len() {
        bail!("empty or mismatched least-squares system");
    }
    let k = a_rows[0].len();
    let mut ata = vec![vec![0.0f64; k + 1]; k];
    for r in 0..m {
        for i in 0..k {
            let ai = a_rows[r][i];
            for j in 0..k {
                ata[i][j] += ai * a_rows[r][j];
            }
            ata[i][k] += ai * b_vec[r];
        }
    }

    // Gaussian elimination with partial pivoting
    for col in 0..k {
        let mut pivot = col;
        let mut max_val = ata[col][col].abs();
        for r in (col + 1)..k {
            if ata[r][col].abs() > max_val {
                max_val = ata[r][col].abs();
                pivot = r;
            }
        }
        if max_val < 1e-18 {
            bail!("singular matrix during regression (col {col})");
        }
        ata.swap(col, pivot);
        let diag = ata[col][col];
        for j in col..=k {
            ata[col][j] /= diag;
        }
        for r in 0..k {
            if r != col {
                let factor = ata[r][col];
                for j in col..=k {
                    ata[r][j] -= factor * ata[col][j];
                }
            }
        }
    }

    Ok((0..k).map(|i| ata[i][k]).collect())
}

fn pearson_r(xs: &[f64], ys: &[f64]) -> f64 {
    let pairs: Vec<(f64, f64)> = xs
        .iter()
        .zip(ys.iter())
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .map(|(&x, &y)| (x, y))
        .collect();
    if pairs.len() < 2 {
        return f64::NAN;
    }
    let n = pairs.len() as f64;
    let mx = pairs.iter().map(|(x, _)| *x).sum::<f64>() / n;
    let my = pairs.iter().map(|(_, y)| *y).sum::<f64>() / n;
    let mut num = 0.0;
    let mut dx2 = 0.0;
    let mut dy2 = 0.0;
    for (x, y) in pairs {
        let dx = x - mx;
        let dy = y - my;
        num += dx * dy;
        dx2 += dx * dx;
        dy2 += dy * dy;
    }
    let den = (dx2 * dy2).sqrt();
    if den < 1e-18 { 0.0 } else { (num / den).clamp(-1.0, 1.0) }
}

fn spearman_r(xs: &[f64], ys: &[f64]) -> f64 {
    let pairs: Vec<(f64, f64)> = xs
        .iter()
        .zip(ys.iter())
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .map(|(&x, &y)| (x, y))
        .collect();
    if pairs.len() < 2 {
        return f64::NAN;
    }
    let rx = rank_values(&pairs.iter().map(|(x, _)| *x).collect::<Vec<_>>());
    let ry = rank_values(&pairs.iter().map(|(_, y)| *y).collect::<Vec<_>>());
    pearson_r(&rx, &ry)
}

fn rank_values(vals: &[f64]) -> Vec<f64> {
    let mut indexed: Vec<(usize, f64)> = vals.iter().copied().enumerate().collect();
    indexed.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut ranks = vec![0.0; vals.len()];
    let mut i = 0;
    while i < indexed.len() {
        let mut j = i + 1;
        while j < indexed.len() && (indexed[j].1 - indexed[i].1).abs() < 1e-15 {
            j += 1;
        }
        let avg_rank = (i + j - 1) as f64 / 2.0 + 1.0;
        for k in i..j {
            ranks[indexed[k].0] = avg_rank;
        }
        i = j;
    }
    ranks
}
