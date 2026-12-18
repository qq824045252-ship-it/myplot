use crate::detect::detect_header_and_time;
use crate::time_parse::parse_timestamp_ms;
use crate::writer::StreamingParquetWriter;
use crate::xlsx_importer::infer_date_from_filename;
use crate::{ProgressCallback, TableImporter};
use anyhow::{Context, Result, anyhow};
use chrono::NaiveDate;
use myplot_contract::{IngestOptions, PreviewTable, SourceFormat, SourceMeta};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// Streaming `.csv` / `.tsv` / `.txt` importer.
/// Supports GB-scale files, custom delimiters, UTF-8/GB18030 decoding, banner skipping,
/// and 65,536-row Parquet Row Group flushing (< 100 MB peak RAM).
pub struct CsvImporter;

impl TableImporter for CsvImporter {
    fn supports(&self, path: &Path) -> bool {
        path.extension().and_then(|s| s.to_str()).is_some_and(|e| {
            e.eq_ignore_ascii_case("csv")
                || e.eq_ignore_ascii_case("tsv")
                || e.eq_ignore_ascii_case("txt")
                || e.eq_ignore_ascii_case("log")
        })
    }

    fn format(&self) -> SourceFormat {
        SourceFormat::Csv
    }

    fn preview(&self, path: &Path, _sheet_name: Option<&str>) -> Result<PreviewTable> {
        let format = match path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref()
        {
            Some("tsv") => SourceFormat::Tsv,
            Some("txt") | Some("log") => SourceFormat::Txt,
            _ => SourceFormat::Csv,
        };

        let file =
            File::open(path).with_context(|| format!("failed to open text file {}", path.display()))?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut raw_lines: Vec<String> = Vec::with_capacity(50);
        let mut buf = Vec::with_capacity(4096);

        while raw_lines.len() < 50 {
            buf.clear();
            let n = reader.read_until(b'\n', &mut buf)?;
            if n == 0 {
                break;
            }
            raw_lines.push(decode_line(&buf, None));
        }

        let delimiter = if format == SourceFormat::Tsv {
            '\t'
        } else {
            detect_delimiter(&raw_lines)
        };

        let sample_rows: Vec<Vec<String>> = raw_lines
            .iter()
            .map(|line| split_delimited_line(line, delimiter))
            .collect();
        let detected = detect_header_and_time(&sample_rows);

        Ok(PreviewTable {
            path: path.to_path_buf(),
            format,
            sheets: Vec::new(),
            selected_sheet: None,
            sample_rows,
            detected_header_row: detected.header_row,
            detected_time_col: detected.time_col,
            detected_headers: detected.headers,
            detected_delimiter: Some(delimiter),
            banner_kv: detected.banner_kv,
        })
    }

    fn ingest_to_parquet(
        &self,
        opts: &IngestOptions,
        fingerprint: &str,
        out_parquet: &Path,
        mut progress: Option<ProgressCallback<'_>>,
    ) -> Result<SourceMeta> {
        let delimiter = match opts.delimiter {
            Some(d) => d,
            None => self.preview(&opts.path, None)?.detected_delimiter.unwrap_or(','),
        };

        let file = File::open(&opts.path)
            .with_context(|| format!("failed to open text file {}", opts.path.display()))?;
        let mut reader = BufReader::with_capacity(256 * 1024, file);
        let mut buf = Vec::with_capacity(8192);
        let mut line_idx: usize = 0;

        let mut writer: Option<StreamingParquetWriter> = None;
        let mut time_col_original = String::from("Time");
        let mut val_buf: Vec<Option<f64>> = Vec::new();
        let fallback_date = infer_date_from_filename(&opts.path);
        let mut synthetic_t_ms: i64 = NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis();

        loop {
            buf.clear();
            let n = reader.read_until(b'\n', &mut buf)?;
            if n == 0 {
                break;
            }
            let line = decode_line(&buf, opts.encoding.as_deref());
            if line_idx < opts.header_row {
                line_idx += 1;
                continue;
            }

            let fields = split_delimited_line(&line, delimiter);
            if line_idx == opts.header_row {
                time_col_original = fields
                    .get(opts.time_col)
                    .cloned()
                    .unwrap_or_else(|| "Time".to_string());
                let w = StreamingParquetWriter::create(out_parquet, &fields, opts.time_col)?;
                val_buf.reserve(w.num_value_columns());
                writer = Some(w);
            } else if let Some(w) = writer.as_mut() {
                if fields.iter().any(|c| !c.trim().is_empty()) {
                    let t_raw = fields.get(opts.time_col).map(|s| s.as_str()).unwrap_or("");
                    let t_ms = match parse_timestamp_ms(t_raw, fallback_date) {
                        Some(ms) => {
                            synthetic_t_ms = ms;
                            ms
                        }
                        None => {
                            synthetic_t_ms += 1000;
                            synthetic_t_ms
                        }
                    };

                    val_buf.clear();
                    let n_val_cols = w.num_value_columns();
                    let mut vi = 0usize;
                    for c_idx in 0..=n_val_cols {
                        if c_idx == opts.time_col {
                            continue;
                        }
                        if vi >= n_val_cols {
                            break;
                        }
                        let parsed = fields
                            .get(c_idx)
                            .and_then(|s| s.trim().parse::<f64>().ok());
                        val_buf.push(parsed);
                        vi += 1;
                    }
                    w.push_row(t_ms, &val_buf)?;
                    if let Some(cb) = progress.as_mut() {
                        if w.total_rows() % 8192 == 0 {
                            cb(w.total_rows());
                        }
                    }
                }
            }
            line_idx += 1;
        }

        let w = writer.ok_or_else(|| {
            anyhow!(
                "header row {} was not reached in {}",
                opts.header_row,
                opts.path.display()
            )
        })?;
        if let Some(cb) = progress.as_mut() {
            cb(w.total_rows());
        }

        let display_name = opts.display_name.clone().unwrap_or_else(|| {
            opts.path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("data.csv")
                .to_string()
        });

        let format = match opts
            .path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref()
        {
            Some("tsv") => SourceFormat::Tsv,
            Some("txt") | Some("log") => SourceFormat::Txt,
            _ => SourceFormat::Csv,
        };

        w.finish(
            fingerprint.to_string(),
            display_name,
            opts.path.clone(),
            None,
            format,
            out_parquet.to_path_buf(),
            time_col_original,
        )
    }
}

fn decode_line(bytes: &[u8], encoding_hint: Option<&str>) -> String {
    let trimmed = bytes
        .strip_suffix(b"\n")
        .unwrap_or(bytes)
        .strip_suffix(b"\r")
        .unwrap_or_else(|| bytes.strip_suffix(b"\n").unwrap_or(bytes));
    let no_bom = trimmed.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(trimmed);

    if let Some(enc_name) = encoding_hint {
        if let Some(enc) = encoding_rs::Encoding::for_label(enc_name.as_bytes()) {
            let (cow, _, _) = enc.decode(no_bom);
            return cow.into_owned();
        }
    }

    match std::str::from_utf8(no_bom) {
        Ok(s) => s.to_string(),
        Err(_) => {
            // Fallback to GB18030 for Chinese industrial instrument exports
            let (cow, _, _) = encoding_rs::GB18030.decode(no_bom);
            cow.into_owned()
        }
    }
}

fn detect_delimiter(lines: &[String]) -> char {
    let candidates = [',', '\t', ';', '|'];
    let mut best = ',';
    let mut best_score = 0usize;
    for &delim in &candidates {
        let mut total_fields = 0usize;
        for line in lines.iter().take(25) {
            let count = line.matches(delim).count();
            if count > 0 {
                total_fields += count;
            }
        }
        if total_fields > best_score {
            best_score = total_fields;
            best = delim;
        }
    }
    best
}

fn split_delimited_line(line: &str, delim: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' && cur.is_empty() {
            in_quotes = true;
        } else if c == delim {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn streams_large_csv_in_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let csv_path = dir.path().join("stress_100k.csv");
        {
            let mut f = std::io::BufWriter::new(File::create(&csv_path).unwrap());
            writeln!(f, "Time,Density (kg/m3),Core Temp (°C)").unwrap();
            for i in 0..100_000u64 {
                let sec = i % 60;
                let min = (i / 60) % 60;
                let hr = (i / 3600) % 24;
                writeln!(
                    f,
                    "2026-12-17 {:02}:{:02}:{:02},{:.3},{:.2}",
                    hr,
                    min,
                    sec,
                    5.0 + (i as f64 * 0.001).sin(),
                    46.0 + (i as f64 * 0.0001)
                )
                .unwrap();
            }
        }

        let imp = CsvImporter;
        let preview = imp.preview(&csv_path, None).unwrap();
        assert_eq!(preview.detected_header_row, 0);
        assert_eq!(preview.detected_time_col, 0);

        let out_pq = dir.path().join("out.parquet");
        let opts = IngestOptions {
            path: csv_path,
            header_row: 0,
            time_col: 0,
            ..Default::default()
        };
        let meta = imp.ingest_to_parquet(&opts, "fp_csv", &out_pq, None).unwrap();
        assert_eq!(meta.row_count, 100_000);
        assert_eq!(meta.columns.len(), 2);
        assert_eq!(meta.median_dt_ms, 1000);
    }
}
