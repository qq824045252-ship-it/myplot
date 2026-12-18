use crate::detect::detect_header_and_time;
use crate::time_parse::parse_timestamp_ms;
use crate::writer::StreamingParquetWriter;
use crate::{ProgressCallback, TableImporter};
use anyhow::{Context, Result, anyhow};
use chrono::NaiveDate;
use myplot_contract::{IngestOptions, PreviewTable, SheetInfo, SourceFormat, SourceMeta};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use zip::ZipArchive;

/// Streaming `.xlsx` importer using `zip` + `quick-xml` event stream.
/// - Completely skips `xl/styles.xml`.
/// - Normalizes `xl/_rels/workbook.xml.rels` targets (strips leading `/` and ensures `xl/` prefix).
/// - Flushes 65,536-row Parquet Row Groups (< 100 MB peak RAM).
pub struct XlsxImporter;

impl TableImporter for XlsxImporter {
    fn supports(&self, path: &Path) -> bool {
        path.extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("xlsx") || e.eq_ignore_ascii_case("xlsm"))
    }

    fn format(&self) -> SourceFormat {
        SourceFormat::Xlsx
    }

    fn preview(&self, path: &Path, sheet_name: Option<&str>) -> Result<PreviewTable> {
        let file = File::open(path)
            .with_context(|| format!("failed to open xlsx {}", path.display()))?;
        let mut archive = ZipArchive::new(file)?;
        let sheets = list_sheets(&mut archive)?;
        if sheets.is_empty() {
            return Err(anyhow!("no worksheets found in {}", path.display()));
        }

        let target_sheet = match sheet_name {
            Some(name) => sheets
                .iter()
                .find(|s| s.name == name)
                .with_context(|| format!("sheet '{name}' not found"))?,
            None => &sheets[0],
        };

        let shared_strings = read_shared_strings(&mut archive).unwrap_or_default();
        let sample_rows = read_sheet_preview_rows(
            &mut archive,
            &target_sheet.target_path,
            &shared_strings,
            50,
        )?;
        let detected = detect_header_and_time(&sample_rows);

        Ok(PreviewTable {
            path: path.to_path_buf(),
            format: SourceFormat::Xlsx,
            selected_sheet: Some(target_sheet.name.clone()),
            sheets,
            sample_rows,
            detected_header_row: detected.header_row,
            detected_time_col: detected.time_col,
            detected_headers: detected.headers,
            detected_delimiter: None,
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
        let file = File::open(&opts.path)
            .with_context(|| format!("failed to open xlsx {}", opts.path.display()))?;
        let mut archive = ZipArchive::new(file)?;
        let sheets = list_sheets(&mut archive)?;
        let target_sheet = match &opts.sheet_name {
            Some(name) => sheets
                .iter()
                .find(|s| &s.name == name)
                .with_context(|| format!("sheet '{name}' not found"))?,
            None => sheets
                .first()
                .ok_or_else(|| anyhow!("no worksheets found in {}", opts.path.display()))?,
        }
        .clone();

        let shared_strings = read_shared_strings(&mut archive).unwrap_or_default();
        let entry = archive
            .by_name(&target_sheet.target_path)
            .with_context(|| format!("missing zip entry {}", target_sheet.target_path))?;

        let mut reader = Reader::from_reader(BufReader::new(entry));
        reader.config_mut().trim_text(false);

        let mut buf = Vec::with_capacity(8192);
        let mut in_row = false;
        let mut cur_row: Vec<String> = Vec::new();
        let mut cur_col_idx: usize = 0;
        let mut cur_cell_type = String::new();
        let mut in_v = false;
        let mut in_inline_t = false;
        let mut cell_text = String::new();

        let mut logical_row_idx: usize = 0;
        let mut writer: Option<StreamingParquetWriter> = None;
        let mut time_col_original = String::from("Time");
        let mut val_buf: Vec<Option<f64>> = Vec::new();
        let mut synthetic_t_ms: i64 = NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis();
        let fallback_date = infer_date_from_filename(&opts.path);

        loop {
            buf.clear();
            match reader.read_event_into(&mut buf)? {
                Event::Start(e) => match local_name(e.name().as_ref()) {
                    b"row" => {
                        in_row = true;
                        cur_row.clear();
                        cur_col_idx = 0;
                    }
                    b"c" if in_row => {
                        cur_cell_type.clear();
                        cell_text.clear();
                        let mut explicit_col = None;
                        for attr in e.attributes().flatten() {
                            match local_name(attr.key.as_ref()) {
                                b"r" => {
                                    if let Ok(r_str) = std::str::from_utf8(&attr.value) {
                                        explicit_col = parse_col_index(r_str);
                                    }
                                }
                                b"t" => {
                                    if let Ok(t_str) = std::str::from_utf8(&attr.value) {
                                        cur_cell_type.push_str(t_str);
                                    }
                                }
                                _ => {}
                            }
                        }
                        if let Some(c) = explicit_col {
                            cur_col_idx = c;
                        }
                    }
                    b"v" if in_row => {
                        in_v = true;
                        cell_text.clear();
                    }
                    b"t" if in_row => {
                        in_inline_t = true;
                    }
                    _ => {}
                },
                Event::Text(e) => {
                    if in_v || in_inline_t {
                        if let Ok(txt) = e.unescape() {
                            cell_text.push_str(&txt);
                        }
                    }
                }
                Event::CData(e) => {
                    if in_v || in_inline_t {
                        if let Ok(txt) = std::str::from_utf8(e.as_ref()) {
                            cell_text.push_str(txt);
                        }
                    }
                }
                Event::End(e) => match local_name(e.name().as_ref()) {
                    b"v" => in_v = false,
                    b"t" => in_inline_t = false,
                    b"c" if in_row => {
                        let resolved = if cur_cell_type == "s" {
                            cell_text
                                .trim()
                                .parse::<usize>()
                                .ok()
                                .and_then(|idx| shared_strings.get(idx))
                                .cloned()
                                .unwrap_or_default()
                        } else {
                            std::mem::take(&mut cell_text)
                        };
                        if cur_col_idx >= cur_row.len() {
                            cur_row.resize(cur_col_idx + 1, String::new());
                        }
                        cur_row[cur_col_idx] = resolved;
                        cur_col_idx += 1;
                    }
                    b"row" if in_row => {
                        in_row = false;
                        if logical_row_idx == opts.header_row {
                            time_col_original = cur_row
                                .get(opts.time_col)
                                .cloned()
                                .unwrap_or_else(|| "Time".to_string());
                            let w = StreamingParquetWriter::create(
                                out_parquet,
                                &cur_row,
                                opts.time_col,
                            )?;
                            val_buf.resize(w.num_value_columns(), None);
                            writer = Some(w);
                        } else if logical_row_idx > opts.header_row {
                            if let Some(w) = writer.as_mut() {
                                if cur_row.iter().any(|c| !c.trim().is_empty()) {
                                    let t_raw = cur_row
                                        .get(opts.time_col)
                                        .map(|s| s.as_str())
                                        .unwrap_or("");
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
                                    let mut vi = 0usize;
                                    let n_val_cols = w.num_value_columns();
                                    for c_idx in 0..=n_val_cols {
                                        if c_idx == opts.time_col {
                                            continue;
                                        }
                                        if vi >= n_val_cols {
                                            break;
                                        }
                                        let parsed = cur_row
                                            .get(c_idx)
                                            .and_then(|s| s.trim().parse::<f64>().ok());
                                        val_buf.push(parsed);
                                        vi += 1;
                                    }
                                    w.push_row(t_ms, &val_buf)?;
                                    if let Some(cb) = progress.as_mut() {
                                        if w.total_rows() % 4096 == 0 {
                                            cb(w.total_rows());
                                        }
                                    }
                                }
                            }
                        }
                        logical_row_idx += 1;
                    }
                    _ => {}
                },
                Event::Eof => break,
                _ => {}
            }
        }

        let w = writer.ok_or_else(|| {
            anyhow!(
                "header row {} was never reached in sheet '{}'",
                opts.header_row,
                target_sheet.name
            )
        })?;
        if let Some(cb) = progress.as_mut() {
            cb(w.total_rows());
        }

        let display_name = opts.display_name.clone().unwrap_or_else(|| {
            let fname = opts
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("sheet.xlsx");
            if sheets.len() > 1 {
                format!("{fname} · {}", target_sheet.name)
            } else {
                fname.to_string()
            }
        });

        w.finish(
            fingerprint.to_string(),
            display_name,
            opts.path.clone(),
            Some(target_sheet.name),
            SourceFormat::Xlsx,
            out_parquet.to_path_buf(),
            time_col_original,
        )
    }
}

/// Normalize a relationship `Target` from `xl/_rels/workbook.xml.rels`.
/// Handles `/xl/worksheets/sheet1.xml`, `xl/worksheets/sheet1.xml`, and `worksheets/sheet1.xml`.
pub fn normalize_xlsx_target(raw_target: &str) -> String {
    let trimmed = raw_target.trim().trim_start_matches('/');
    let stripped = trimmed.strip_prefix("./").unwrap_or(trimmed);
    if stripped.starts_with("xl/") {
        stripped.to_string()
    } else {
        format!("xl/{stripped}")
    }
}

/// Read `xl/workbook.xml` and `xl/_rels/workbook.xml.rels` to list all sheets and zip sizes instantly.
fn list_sheets<R: Read + std::io::Seek>(archive: &mut ZipArchive<R>) -> Result<Vec<SheetInfo>> {
    // 1. Parse rels map: rId -> normalized target path
    let mut rels: HashMap<String, String> = HashMap::new();
    if let Ok(rels_entry) = archive.by_name("xl/_rels/workbook.xml.rels") {
        let mut reader = Reader::from_reader(BufReader::new(rels_entry));
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_event_into(&mut buf)? {
                Event::Empty(e) | Event::Start(e)
                    if local_name(e.name().as_ref()) == b"Relationship" =>
                {
                    let mut id = None;
                    let mut target = None;
                    for attr in e.attributes().flatten() {
                        match local_name(attr.key.as_ref()) {
                            b"Id" => id = String::from_utf8(attr.value.to_vec()).ok(),
                            b"Target" => target = String::from_utf8(attr.value.to_vec()).ok(),
                            _ => {}
                        }
                    }
                    if let (Some(id), Some(target)) = (id, target) {
                        rels.insert(id, normalize_xlsx_target(&target));
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
    }

    // 2. Parse workbook.xml for sheet names & r:id
    let mut raw_sheets: Vec<(String, String, String)> = Vec::new();
    {
        let wb_entry = archive
            .by_name("xl/workbook.xml")
            .context("missing xl/workbook.xml")?;
        let mut reader = Reader::from_reader(BufReader::new(wb_entry));
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_event_into(&mut buf)? {
                Event::Empty(e) | Event::Start(e) if local_name(e.name().as_ref()) == b"sheet" => {
                    let mut name = None;
                    let mut sheet_id = String::new();
                    let mut rid = None;
                    for attr in e.attributes().flatten() {
                        let key = attr.key.as_ref();
                        match local_name(key) {
                            b"name" => name = String::from_utf8(attr.value.to_vec()).ok(),
                            b"sheetId" => {
                                sheet_id =
                                    String::from_utf8(attr.value.to_vec()).unwrap_or_default()
                            }
                            b"id" => rid = String::from_utf8(attr.value.to_vec()).ok(),
                            _ => {}
                        }
                    }
                    if let Some(name) = name {
                        let target = rid
                            .and_then(|r| rels.get(&r).cloned())
                            .unwrap_or_else(|| {
                                format!("xl/worksheets/sheet{}.xml", raw_sheets.len() + 1)
                            });
                        raw_sheets.push((name, sheet_id, target));
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
    }

    // 3. Collect zip compressed & uncompressed byte sizes without decompressing sheets
    let mut infos = Vec::with_capacity(raw_sheets.len());
    for (name, sheet_id, target_path) in raw_sheets {
        let (compressed_bytes, uncompressed_bytes) = match archive.by_name(&target_path) {
            Ok(entry) => (entry.compressed_size(), entry.size()),
            Err(_) => (0, 0),
        };
        infos.push(SheetInfo {
            name,
            sheet_id,
            target_path,
            compressed_bytes,
            uncompressed_bytes,
        });
    }
    Ok(infos)
}

/// Stream `xl/sharedStrings.xml` if present.
fn read_shared_strings<R: Read + std::io::Seek>(archive: &mut ZipArchive<R>) -> Result<Vec<String>> {
    let entry = match archive.by_name("xl/sharedStrings.xml") {
        Ok(e) => e,
        Err(_) => return Ok(Vec::new()),
    };
    let mut reader = Reader::from_reader(BufReader::new(entry));
    reader.config_mut().trim_text(false);
    let mut buf = Vec::with_capacity(4096);
    let mut strings = Vec::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut current = String::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf)? {
            Event::Start(e) => match local_name(e.name().as_ref()) {
                b"si" => {
                    in_si = true;
                    current.clear();
                }
                b"t" if in_si => {
                    in_t = true;
                }
                _ => {}
            },
            Event::Text(e) if in_t => {
                if let Ok(txt) = e.unescape() {
                    current.push_str(&txt);
                }
            }
            Event::CData(e) if in_t => {
                if let Ok(txt) = std::str::from_utf8(e.as_ref()) {
                    current.push_str(txt);
                }
            }
            Event::End(e) => match local_name(e.name().as_ref()) {
                b"t" => in_t = false,
                b"si" if in_si => {
                    in_si = false;
                    strings.push(std::mem::take(&mut current));
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(strings)
}

fn read_sheet_preview_rows<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    target_path: &str,
    shared_strings: &[String],
    max_rows: usize,
) -> Result<Vec<Vec<String>>> {
    let entry = archive
        .by_name(target_path)
        .with_context(|| format!("missing worksheet {target_path}"))?;
    let mut reader = Reader::from_reader(BufReader::new(entry));
    reader.config_mut().trim_text(false);

    let mut buf = Vec::with_capacity(4096);
    let mut rows = Vec::with_capacity(max_rows);
    let mut in_row = false;
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_col_idx: usize = 0;
    let mut cur_cell_type = String::new();
    let mut in_v = false;
    let mut in_t = false;
    let mut cell_text = String::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf)? {
            Event::Start(e) => match local_name(e.name().as_ref()) {
                b"row" => {
                    in_row = true;
                    cur_row.clear();
                    cur_col_idx = 0;
                }
                b"c" if in_row => {
                    cur_cell_type.clear();
                    cell_text.clear();
                    let mut explicit_col = None;
                    for attr in e.attributes().flatten() {
                        match local_name(attr.key.as_ref()) {
                            b"r" => {
                                if let Ok(r_str) = std::str::from_utf8(&attr.value) {
                                    explicit_col = parse_col_index(r_str);
                                }
                            }
                            b"t" => {
                                if let Ok(t_str) = std::str::from_utf8(&attr.value) {
                                    cur_cell_type.push_str(t_str);
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Some(c) = explicit_col {
                        cur_col_idx = c;
                    }
                }
                b"v" if in_row => {
                    in_v = true;
                    cell_text.clear();
                }
                b"t" if in_row => in_t = true,
                _ => {}
            },
            Event::Text(e) if in_v || in_t => {
                if let Ok(txt) = e.unescape() {
                    cell_text.push_str(&txt);
                }
            }
            Event::CData(e) if in_v || in_t => {
                if let Ok(txt) = std::str::from_utf8(e.as_ref()) {
                    cell_text.push_str(txt);
                }
            }
            Event::End(e) => match local_name(e.name().as_ref()) {
                b"v" => in_v = false,
                b"t" => in_t = false,
                b"c" if in_row => {
                    let resolved = if cur_cell_type == "s" {
                        cell_text
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|idx| shared_strings.get(idx))
                            .cloned()
                            .unwrap_or_default()
                    } else {
                        std::mem::take(&mut cell_text)
                    };
                    if cur_col_idx >= cur_row.len() {
                        cur_row.resize(cur_col_idx + 1, String::new());
                    }
                    cur_row[cur_col_idx] = resolved;
                    cur_col_idx += 1;
                }
                b"row" if in_row => {
                    in_row = false;
                    rows.push(std::mem::take(&mut cur_row));
                    if rows.len() >= max_rows {
                        break;
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }

    Ok(rows)
}

fn local_name(full: &[u8]) -> &[u8] {
    match full.iter().rposition(|&b| b == b':') {
        Some(pos) => &full[pos + 1..],
        None => full,
    }
}

/// Convert Excel cell reference like `"AA12"` to 0-based column index (`26`).
fn parse_col_index(cell_ref: &str) -> Option<usize> {
    let mut col: usize = 0;
    let mut found = false;
    for b in cell_ref.bytes() {
        if b.is_ascii_alphabetic() {
            found = true;
            let upper = b.to_ascii_uppercase();
            col = col * 26 + (upper - b'A') as usize + 1;
        } else {
            break;
        }
    }
    if found { Some(col - 1) } else { None }
}

pub(crate) fn infer_date_from_filename(path: &Path) -> NaiveDate {
    let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    // Simple scan for YYYYMMDD or MM.DD patterns
    let digits: String = name.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 8 {
        if let (Ok(y), Ok(m), Ok(d)) = (
            digits[0..4].parse::<i32>(),
            digits[4..6].parse::<u32>(),
            digits[6..8].parse::<u32>(),
        ) {
            if let Some(date) = NaiveDate::from_ymd_opt(y, m, d) {
                return date;
            }
        }
    }
    chrono::Utc::now().date_naive()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn normalizes_leading_slash_and_relative_targets() {
        assert_eq!(
            normalize_xlsx_target("/xl/worksheets/sheet1.xml"),
            "xl/worksheets/sheet1.xml"
        );
        assert_eq!(
            normalize_xlsx_target("worksheets/sheet2.xml"),
            "xl/worksheets/sheet2.xml"
        );
        assert_eq!(
            normalize_xlsx_target("xl/worksheets/sheet3.xml"),
            "xl/worksheets/sheet3.xml"
        );
    }

    #[test]
    fn streams_multisheet_xlsx_with_leading_slash_and_banner() {
        let dir = tempfile::tempdir().unwrap();
        let xlsx_path = dir.path().join("12.16(1).xlsx");
        {
            let f = File::create(&xlsx_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();

            zw.start_file("xl/workbook.xml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
          xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="MainLog" sheetId="1" r:id="rId1"/>
    <sheet name="Summary" sheetId="2" r:id="rId2"/>
  </sheets>
</workbook>"#,
            )
            .unwrap();

            zw.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Target="/xl/worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Target="worksheets/sheet2.xml"/>
</Relationships>"#,
            )
            .unwrap();

            zw.start_file("xl/sharedStrings.xml", opts).unwrap();
            zw.write_all(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <si><t>Export Banner 12.16</t></si>
  <si><t>Time</t></si>
  <si><t>Density (kg/m3)</t></si>
  <si><t>Core Temp (°C)</t></si>
</sst>"#.as_bytes(),
            )
            .unwrap();

            zw.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1" t="s"><v>0</v></c></row>
    <row r="2"></row>
    <row r="3">
      <c r="A3" t="s"><v>1</v></c>
      <c r="B3" t="s"><v>2</v></c>
      <c r="C3" t="s"><v>3</v></c>
    </row>
    <row r="4">
      <c r="A4" t="inlineStr"><is><t>2026-12-16 08:14:01</t></is></c>
      <c r="B4"><v>5.605E-45</v></c>
      <c r="C4"><v>46.8</v></c>
    </row>
    <row r="5">
      <c r="A5" t="inlineStr"><is><t>2026-12-16 08:14:02</t></is></c>
      <c r="B5"><v>7.284</v></c>
      <c r="C5"><v>46.9</v></c>
    </row>
  </sheetData>
</worksheet>"#,
            )
            .unwrap();

            zw.start_file("xl/worksheets/sheet2.xml", opts).unwrap();
            zw.write_all(br#"<worksheet><sheetData/></worksheet>"#)
                .unwrap();
            zw.finish().unwrap();
        }

        let imp = XlsxImporter;
        let preview = imp.preview(&xlsx_path, None).unwrap();
        assert_eq!(preview.sheets.len(), 2);
        assert_eq!(preview.detected_header_row, 2);
        assert_eq!(preview.detected_time_col, 0);

        let out_pq = dir.path().join("out.parquet");
        let opts = IngestOptions {
            path: xlsx_path,
            sheet_name: Some("MainLog".into()),
            header_row: preview.detected_header_row,
            time_col: preview.detected_time_col,
            ..Default::default()
        };
        let meta = imp.ingest_to_parquet(&opts, "fp_test", &out_pq, None).unwrap();
        assert_eq!(meta.row_count, 2);
        assert_eq!(meta.columns.len(), 2);
        assert_eq!(meta.columns[0].display_name, "Density");
        assert_eq!(meta.columns[0].unit.as_deref(), Some("kg/m3"));
        assert_eq!(meta.columns[0].subnormal_count, 1);
        assert_eq!(meta.median_dt_ms, 1000);
    }
}
