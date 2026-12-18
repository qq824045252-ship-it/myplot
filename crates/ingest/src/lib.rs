pub mod csv_importer;
pub mod detect;
pub mod merge;
pub mod parquet_importer;
pub mod time_parse;
pub mod writer;
pub mod xlsx_importer;

pub use merge::{merge_parquet_segments, read_parquet_column_names, SegmentMergeOutcome};

use anyhow::{Context, Result, bail};
use myplot_contract::{
    AppPaths, IngestOptions, PreviewTable, SourceFormat, SourceMeta, atomic_write_json,
    compute_source_fingerprint, tmp_path_for,
};
use std::fs;
use std::path::Path;
use std::sync::Arc;

/// Progress callback reporting `(rows_processed, bytes_or_estimated_total)`.
pub type ProgressCallback<'a> = &'a mut dyn FnMut(u64);

/// Pluggable streaming importer interface (`MYPLOT_SPEC.md` Section 3.2).
pub trait TableImporter: Send + Sync {
    fn supports(&self, path: &Path) -> bool;
    fn format(&self) -> SourceFormat;
    fn preview(&self, path: &Path, sheet_name: Option<&str>) -> Result<PreviewTable>;
    fn ingest_to_parquet(
        &self,
        opts: &IngestOptions,
        fingerprint: &str,
        out_parquet: &Path,
        progress: Option<ProgressCallback<'_>>,
    ) -> Result<SourceMeta>;
}

/// Result of importing a source (indicating whether local Parquet cache was hit).
#[derive(Debug, Clone)]
pub struct IngestOutcome {
    pub meta: SourceMeta,
    pub cache_hit: bool,
}

/// Registry of pluggable streaming importers with fingerprint caching and atomic writes.
pub struct IngestRegistry {
    importers: Vec<Arc<dyn TableImporter>>,
}

impl Default for IngestRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl IngestRegistry {
    pub fn new() -> Self {
        Self {
            importers: vec![
                Arc::new(xlsx_importer::XlsxImporter),
                Arc::new(csv_importer::CsvImporter),
                Arc::new(parquet_importer::ParquetImporter),
            ],
        }
    }

    /// Register a custom importer (e.g. instrument binary log or SQLite).
    pub fn register(&mut self, importer: Arc<dyn TableImporter>) {
        self.importers.push(importer);
    }

    pub fn find_importer(&self, path: &Path) -> Result<&Arc<dyn TableImporter>> {
        self.importers
            .iter()
            .find(|imp| imp.supports(path))
            .with_context(|| format!("unsupported file format: {}", path.display()))
    }

    /// Stream only the first 50 rows for fast preview and header auto-detection.
    pub fn preview(&self, path: &Path, sheet_name: Option<&str>) -> Result<PreviewTable> {
        let imp = self.find_importer(path)?;
        imp.preview(path, sheet_name)
    }

    /// Stream source into `~/.cache/myplot/raw/<fingerprint>.parquet` with atomic `.tmp -> rename`
    /// and instant fingerprint cache hits.
    pub fn ingest_cached(
        &self,
        paths: &AppPaths,
        opts: &IngestOptions,
        progress: Option<ProgressCallback<'_>>,
    ) -> Result<IngestOutcome> {
        paths.ensure_dirs()?;
        if !opts.path.exists() {
            bail!("source file does not exist: {}", opts.path.display());
        }
        let imp = self.find_importer(&opts.path)?;
        let fingerprint = compute_source_fingerprint(opts)?;
        let target_parquet = paths.raw_parquet(&fingerprint);
        let target_meta = paths.raw_meta(&fingerprint);

        // Cache hit check
        if target_parquet.exists() && target_meta.exists() {
            if let Ok(bytes) = fs::read(&target_meta) {
                if let Ok(mut meta) = serde_json::from_slice::<SourceMeta>(&bytes) {
                    meta.raw_parquet_path = target_parquet;
                    return Ok(IngestOutcome {
                        meta,
                        cache_hit: true,
                    });
                }
            }
        }

        // Zero-conversion direct mount for already-standardized Parquet files
        if imp.format() == SourceFormat::Parquet {
            if let Ok(meta) = parquet_importer::try_mount_direct(opts, &fingerprint) {
                atomic_write_json(&target_meta, &meta)?;
                return Ok(IngestOutcome {
                    meta,
                    cache_hit: false,
                });
            }
        }

        let tmp_parquet = tmp_path_for(&target_parquet);
        let res = imp.ingest_to_parquet(opts, &fingerprint, &tmp_parquet, progress);
        let mut meta = match res {
            Ok(m) => m,
            Err(e) => {
                let _ = fs::remove_file(&tmp_parquet);
                return Err(e);
            }
        };

        fs::rename(&tmp_parquet, &target_parquet).with_context(|| {
            format!(
                "failed to commit parquet {} -> {}",
                tmp_parquet.display(),
                target_parquet.display()
            )
        })?;
        meta.raw_parquet_path = target_parquet;
        atomic_write_json(&target_meta, &meta)?;

        Ok(IngestOutcome {
            meta,
            cache_hit: false,
        })
    }
}
