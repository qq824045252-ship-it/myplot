//! Cleaning-derived column lifecycle (`MYPLOT_SPEC.md` Section 5 + Requirement 5).
//!
//! The desktop `reapply_cleaning` reconciles `meta.columns` / `visible_columns` with the
//! REAL Parquet schema: a step that writes `output_col: Some(..)` must materialize that
//! column WITHOUT touching the source column (so the original and the filtered curve can be
//! drawn on the same axis), and disabling the step must make the column disappear from the
//! produced Parquet (so the UI can prune the dead column instead of showing an unreadable one).

use myplot_contract::*;
use myplot_engine::apply_cleaning_pipeline;
use myplot_ingest::{IngestRegistry, read_parquet_column_names};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

fn write_source_csv(path: &Path) {
    let mut f = File::create(path).unwrap();
    writeln!(f, "Time,Density (kg/m3)").unwrap();
    let base_t = 1_797_495_241_000i64;
    for i in 0..120i64 {
        // Alternating high/low blocks so a rolling mean is clearly different from the raw signal.
        let v = if i % 2 == 0 { 10.0 } else { 0.0 };
        writeln!(f, "{},{v:.6}", base_t + i * 1000).unwrap();
    }
}

fn rolling_step(output_col: Option<&str>) -> CleaningStep {
    CleaningStep {
        id: format!("step_rolling_{}", output_col.unwrap_or("inplace")),
        enabled: true,
        label: "Density rolling mean".into(),
        op: CleaningOp::RollingFilter {
            column: "Density (kg/m3)".into(),
            kind: RollingKind::Mean,
            window_size: 5.0,
            unit: WindowUnit::Points,
            output_col: output_col.map(|s| s.to_string()),
        },
    }
}

#[test]
fn output_col_is_materialized_alongside_source_column_and_pruned_when_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_roots(tmp.path().join("cache"), tmp.path().join("config"));
    paths.ensure_dirs().unwrap();

    let csv = tmp.path().join("device_segment.csv");
    write_source_csv(&csv);

    let registry = IngestRegistry::new();
    let ingested = registry
        .ingest_cached(
            &paths,
            &IngestOptions {
                path: csv,
                header_row: 0,
                time_col: 0,
                ..Default::default()
            },
            None,
        )
        .unwrap();

    // 1. Pipeline WITH output_col -> both the source column and the new column exist.
    let with_new_col = CleaningPipeline {
        steps: vec![rolling_step(Some("Density 平滑"))],
    };
    let out_new = apply_cleaning_pipeline(
        &paths,
        &ingested.meta.fingerprint,
        &ingested.meta.raw_parquet_path,
        ingested.meta.median_dt_ms,
        &with_new_col,
    )
    .unwrap();
    let cols_new = read_parquet_column_names(&out_new.cleaned_parquet_path).unwrap();
    assert!(
        cols_new.contains(&"Density (kg/m3)".to_string()),
        "original column must be preserved for side-by-side comparison: {cols_new:?}"
    );
    assert!(
        cols_new.contains(&"Density 平滑".to_string()),
        "output_col must be materialized: {cols_new:?}"
    );

    // 2. Pipeline WITHOUT that step -> the derived column disappears from the schema.
    let without_new_col = CleaningPipeline::default();
    let out_plain = apply_cleaning_pipeline(
        &paths,
        &ingested.meta.fingerprint,
        &ingested.meta.raw_parquet_path,
        ingested.meta.median_dt_ms,
        &without_new_col,
    )
    .unwrap();
    let cols_plain = read_parquet_column_names(&out_plain.cleaned_parquet_path).unwrap();
    assert!(
        !cols_plain.contains(&"Density 平滑".to_string()),
        "stale derived column must not survive a pipeline without it: {cols_plain:?}"
    );
    assert!(cols_plain.contains(&"Density (kg/m3)".to_string()));
    assert_ne!(
        out_new.cleaned_parquet_path, out_plain.cleaned_parquet_path,
        "different pipelines must not share a cleaned cache file"
    );

    // 3. Derived diff / integral columns behave exactly the same way.
    let derived_ops = [
        (
            "Δ(Density)",
            CleaningOp::DerivedDiff {
                output_col: "Δ(Density)".into(),
                column: "Density (kg/m3)".into(),
                per_second: true,
            },
        ),
        (
            "∫(Density)",
            CleaningOp::DerivedIntegral {
                output_col: "∫(Density)".into(),
                column: "Density (kg/m3)".into(),
                time_divisor_secs: 3600.0,
                ignore_negative: true,
            },
        ),
    ];
    for (label, op) in derived_ops {
        let pipeline = CleaningPipeline {
            steps: vec![CleaningStep {
                id: format!("step_{label}"),
                enabled: true,
                label: label.into(),
                op,
            }],
        };
        let out = apply_cleaning_pipeline(
            &paths,
            &ingested.meta.fingerprint,
            &ingested.meta.raw_parquet_path,
            ingested.meta.median_dt_ms,
            &pipeline,
        )
        .unwrap();
        let cols = read_parquet_column_names(&out.cleaned_parquet_path).unwrap();
        assert!(cols.contains(&label.to_string()), "{label} missing: {cols:?}");
    }

    fs::remove_dir_all(tmp.path()).ok();
}
