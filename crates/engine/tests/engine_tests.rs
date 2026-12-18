use myplot_contract::*;
use myplot_engine::calc::SourceRuntimeInfo;
use myplot_engine::*;
use myplot_ingest::IngestRegistry;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;

#[test]
fn end_to_end_clean_and_all_four_calcs_plus_plugin() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_roots(tmp.path().join("cache"), tmp.path().join("config"));
    paths.ensure_dirs().unwrap();

    // Create synthetic source A (1 Hz, 200 rows) with subnormals, startup anomaly, spike
    let csv_a = tmp.path().join("source_a.csv");
    {
        let mut f = File::create(&csv_a).unwrap();
        writeln!(
            f,
            "Time,Density (kg/m3),Base Signal (fF),Core Temp (°C),Process Temp (°C)"
        )
        .unwrap();
        let base_t = 1_766_000_000_000i64;
        for i in 0..200i64 {
            let t = base_t + i * 1000;
            let temp = 45.0 + (i as f64) * 0.02;
            let base = 0.038 * temp - 1.65;
            let density = if i == 5 {
                5.605e-45 // subnormal pseudo-zero
            } else if i == 50 {
                21200.0 // burst spike
            } else {
                6.0 + (i as f64 * 0.05).sin() * 2.0
            };
            let ptemp = if i == 20 { -999.0 } else { 25.0 };
            writeln!(f, "{t},{density},{base:.6},{temp:.4},{ptemp:.2}").unwrap();
        }
    }

    // Create synthetic source B (0.2 Hz = 5s period, shifted by -5s offset)
    let csv_b = tmp.path().join("source_b.csv");
    {
        let mut f = File::create(&csv_b).unwrap();
        writeln!(f, "Time,RefFlow (kg/h)").unwrap();
        let base_t = 1_766_000_000_000i64 - 5000;
        for i in 0..40i64 {
            let t = base_t + i * 5000;
            let flow = 6.0 + ((i * 5) as f64 * 0.05).sin() * 1.95;
            writeln!(f, "{t},{flow:.6}").unwrap();
        }
    }

    let reg = IngestRegistry::new();
    let out_a = reg
        .ingest_cached(
            &paths,
            &IngestOptions {
                path: csv_a,
                header_row: 0,
                time_col: 0,
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let out_b = reg
        .ingest_cached(
            &paths,
            &IngestOptions {
                path: csv_b,
                header_row: 0,
                time_col: 0,
                ..Default::default()
            },
            None,
        )
        .unwrap();

    // 1. Test non-destructive cleaning pipeline
    let pipeline = CleaningPipeline {
        steps: vec![
            CleaningStep {
                id: "s1".into(),
                enabled: true,
                label: "Subnormal zero".into(),
                op: CleaningOp::SubnormalToZero {
                    threshold: 1e-12,
                    columns: vec![],
                },
            },
            CleaningStep {
                id: "s2".into(),
                enabled: true,
                label: "Density spike null".into(),
                op: CleaningOp::BoundsFilter {
                    column: "Density (kg/m3)".into(),
                    min: Some(0.0),
                    max: Some(1000.0),
                    action: BoundsAction::SetNull,
                },
            },
            CleaningStep {
                id: "s3".into(),
                enabled: true,
                label: "Trim head".into(),
                op: CleaningOp::TrimEdges {
                    head_rows: 1,
                    tail_rows: 0,
                },
            },
        ],
    };
    let clean_a = apply_cleaning_pipeline(
        &paths,
        &out_a.meta.fingerprint,
        &out_a.meta.raw_parquet_path,
        out_a.meta.median_dt_ms,
        &pipeline,
    )
    .unwrap();
    assert_eq!(clean_a.row_count, 199);

    let (_, dens_cleaned) =
        load_aligned_series(&clean_a.cleaned_parquet_path, "Density (kg/m3)", 0, None).unwrap();
    // Row 5 (now index 4 after trimming head 1) was subnormal -> 0.0
    assert_eq!(dens_cleaned[4], 0.0);
    // Row 50 (now index 49) was 21200 -> NaN/null
    assert!(dens_cleaned[49].is_nan());

    // Build SourceContext with aligned offset (+5000 ms for B)
    let mut ctx = SourceContext::default();
    ctx.sources.insert(
        out_a.meta.source_id.clone(),
        SourceRuntimeInfo {
            display_name: "A".into(),
            active_parquet: clean_a.cleaned_parquet_path.clone(),
            offset_ms: 0,
            median_dt_ms: 1000,
            segments: Vec::new(),
        },
    );
    ctx.sources.insert(
        out_b.meta.source_id.clone(),
        SourceRuntimeInfo {
            display_name: "B".into(),
            active_parquet: out_b.meta.raw_parquet_path.clone(),
            offset_ms: 5000,
            median_dt_ms: 5000,
            segments: Vec::new(),
        },
    );

    let win = TimeWindow {
        t_start_ms: out_a.meta.t_min_ms + 5000,
        t_end_ms: out_a.meta.t_max_ms - 5000,
    };

    // 2. TempComp
    let tc = execute_calc(
        &paths,
        &ctx,
        &CalcRequest::TempComp(TempCompRequest {
            mode: TempCompMode::FitCoefficients,
            degree: PolyDegree::Linear,
            temp_input: CalcInput::Curve {
                series: SeriesKey::source(out_a.meta.source_id.clone(), "Core Temp (°C)"),
                label: "Core Temp".into(),
            },
            signal_input: CalcInput::Curve {
                series: SeriesKey::source(out_a.meta.source_id.clone(), "Base Signal (fF)"),
                label: "Base Signal".into(),
            },
            ref_temp: None,
            known_coeffs: vec![],
            work_window: Some(win),
        }),
    )
    .unwrap();
    assert!(tc.derived_parquet.as_ref().unwrap().exists());
    assert!(tc.badge.as_deref().unwrap().contains("0.999") || tc.badge.as_deref().unwrap().contains("1.000"));

    // 3. CumCompare with 3 manual segments + quadratic calibration
    let base_t = out_a.meta.t_min_ms + 10_000;
    let cc = execute_calc(
        &paths,
        &ctx,
        &CalcRequest::CumCompare(CumCompareRequest {
            test_series: SeriesKey::source(out_a.meta.source_id.clone(), "Density (kg/m3)"),
            measure_mode: CumMeasureMode::TrapezoidalIntegral,
            time_divisor_secs: 3600.0,
            ignore_negative: true,
            ref_series: None,
            ref_measure_mode: CumMeasureMode::TrapezoidalIntegral,
            ref_time_divisor_secs: 3600.0,
            segments: vec![
                ManualSegment {
                    id: "seg1".into(),
                    name: "接料 1".into(),
                    t_start_ms: base_t,
                    t_end_ms: base_t + 30_000,
                    manual_ref_value: Some(0.051),
                },
                ManualSegment {
                    id: "seg2".into(),
                    name: "接料 2".into(),
                    t_start_ms: base_t + 40_000,
                    t_end_ms: base_t + 80_000,
                    manual_ref_value: Some(0.068),
                },
                ManualSegment {
                    id: "seg3".into(),
                    name: "接料 3".into(),
                    t_start_ms: base_t + 90_000,
                    t_end_ms: base_t + 140_000,
                    manual_ref_value: Some(0.085),
                },
            ],
            calibration_fit: Some(PolyDegree::Quadratic),
        }),
    )
    .unwrap();
    assert_eq!(cc.segment_rows.len(), 3);

    // 4. Cross-rate Correlation (1 Hz vs 0.2 Hz)
    let corr = execute_calc(
        &paths,
        &ctx,
        &CalcRequest::Correlation(CorrelationRequest {
            series_list: vec![
                SeriesKey::source(out_a.meta.source_id.clone(), "Density (kg/m3)"),
                SeriesKey::source(out_b.meta.source_id.clone(), "RefFlow (kg/h)"),
            ],
            method: CorrelationMethod::Pearson,
            work_window: Some(win),
        }),
    )
    .unwrap();
    assert_eq!(corr.matrix_values.len(), 2);
    assert!(corr.matrix_values[0][1] > 0.9);

    // 5. Deviation Analysis with deadzone
    let dev = execute_calc(
        &paths,
        &ctx,
        &CalcRequest::Deviation(DeviationRequest {
            test_series: SeriesKey::source(out_a.meta.source_id.clone(), "Density (kg/m3)"),
            ref_series: SeriesKey::source(out_b.meta.source_id.clone(), "RefFlow (kg/h)"),
            deadzone_eps: 0.05,
            tolerance_pct: 5.0,
            work_window: Some(win),
        }),
    )
    .unwrap();
    assert!(dev.derived_parquet.as_ref().unwrap().exists());

    // 6. Hot-mounted external script plugin
    let plug_dir = paths.plugins_dir.join("demo_echo");
    fs::create_dir_all(&plug_dir).unwrap();
    fs::write(
        plug_dir.join("manifest.json"),
        serde_json::to_string_pretty(&PluginManifest {
            id: "demo_echo".into(),
            name: "Demo Echo Plugin".into(),
            version: "0.1.0".into(),
            description: "Test external python plugin".into(),
            category: PluginCategory::Calc,
            entrypoint: "run.py".into(),
            interpreter: Some("python3".into()),
            params: vec![],
        })
        .unwrap(),
    )
    .unwrap();
    fs::write(
        plug_dir.join("run.py"),
        r#"import json, sys
idx = sys.argv.index("--input")
with open(sys.argv[idx + 1]) as f:
    payload = json.load(f)
res = {
    "run_id": payload["run_id"],
    "title": "Plugin OK",
    "badge": "PASS",
    "metrics": [{"label": "Sources", "value": str(len(payload["sources"])), "highlight": "emerald"}],
    "elapsed_ms": 1.0,
    "derived_parquet": None,
    "derived_layers": []
}
with open(payload["output_result_json"], "w") as f:
    json.dump(res, f)
"#,
    )
    .unwrap();

    let discovered = discover_plugins(&paths).unwrap();
    assert_eq!(discovered.len(), 1);
    let plug_res =
        run_external_plugin(&paths, &discovered[0], &ctx, Some(win), serde_json::json!({}))
            .unwrap();
    assert_eq!(plug_res.title, "Plugin OK");
    assert_eq!(plug_res.badge.as_deref(), Some("PASS"));
    let _ = BTreeMap::<String, i64>::new();
}
