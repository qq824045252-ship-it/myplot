//! Schema-only Parquet reads.

use anyhow::{Context, Result};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use std::fs::File;
use std::path::Path;

/// Read only the Arrow schema of a Parquet file and return its column names.
/// Used to prune cleaning-derived columns that no longer exist after a step is
/// disabled or deleted (avoids dead columns lingering in the sidebar).
pub fn read_parquet_column_names(path: &Path) -> Result<Vec<String>> {
    let file =
        File::open(path).with_context(|| format!("cannot open parquet {}", path.display()))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)
        .with_context(|| format!("cannot read parquet schema {}", path.display()))?;
    Ok(builder
        .schema()
        .fields()
        .iter()
        .map(|f| f.name().clone())
        .collect())
}
