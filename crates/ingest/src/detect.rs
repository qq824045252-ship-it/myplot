use crate::time_parse::{looks_like_header_text, looks_like_time_or_number, parse_timestamp_ms};
use chrono::NaiveDate;

#[derive(Debug, Clone)]
pub struct DetectedLayout {
    pub header_row: usize,
    pub time_col: usize,
    pub headers: Vec<String>,
    pub banner_kv: Vec<(String, String)>,
}

/// Automatically detect the header row and time column from up to 50 preview rows.
///
/// Compatible with real industrial samples from `MYPLOT_SPEC.md`:
/// - Standard CSV/XLSX (R0 header, R1 data)
/// - `12.16(1).xlsx` (R0 Banner title, R1 blank/sub, R2 header, R3 data)
/// - `202612.17数据.xlsx` (R0..R2 key-value metadata, R3 blank, R4 header, R5 data)
pub fn detect_header_and_time(sample_rows: &[Vec<String>]) -> DetectedLayout {
    let mut best_row = 0usize;
    let mut best_score = i64::MIN;

    for (idx, row) in sample_rows.iter().enumerate() {
        let non_empty: Vec<&str> = row
            .iter()
            .map(|c| c.trim())
            .filter(|c| !c.is_empty())
            .collect();
        if non_empty.len() < 2 {
            continue;
        }
        let text_cells = non_empty
            .iter()
            .filter(|c| looks_like_header_text(c))
            .count();

        // Must be mostly textual labels
        if text_cells * 2 < non_empty.len() {
            continue;
        }

        // Find next non-empty row after `idx`
        let next_row = sample_rows
            .iter()
            .skip(idx + 1)
            .find(|r| r.iter().any(|c| !c.trim().is_empty()));

        let mut score: i64 = (text_cells as i64) * 10;

        // Penalize typical 2-column key-value banner rows (e.g. "Device: FlowMeter") when wider tables follow
        if non_empty.len() <= 2 {
            score -= 15;
        }

        // Bonus for recognizing time-like header keywords
        if non_empty.iter().any(|h| is_time_header_keyword(h)) {
            score += 20;
        }

        if let Some(next) = next_row {
            let next_non_empty: Vec<&str> = next
                .iter()
                .map(|c| c.trim())
                .filter(|c| !c.is_empty())
                .collect();
            let numeric_or_time = next_non_empty
                .iter()
                .filter(|c| looks_like_time_or_number(c))
                .count();
            // Strong signal: next row has numeric/date values in most columns and first cell is date/numeric
            if !next.is_empty() && looks_like_time_or_number(&next[0]) {
                score += 45;
            }
            score += (numeric_or_time as i64) * 12;
            // Similar column count between header and data row
            if (non_empty.len() as isize - next_non_empty.len() as isize).abs() <= 2 {
                score += 15;
            }
        }

        if score > best_score {
            best_score = score;
            best_row = idx;
        }
    }

    let headers = sample_rows
        .get(best_row)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(i, h)| {
            let trimmed = h.trim();
            if trimmed.is_empty() {
                format!("Col_{}", i + 1)
            } else {
                trimmed.to_string()
            }
        })
        .collect::<Vec<_>>();

    // Extract banner key-value metadata lines above header_row
    let mut banner_kv = Vec::new();
    for row in sample_rows.iter().take(best_row) {
        let cells: Vec<&str> = row
            .iter()
            .map(|c| c.trim())
            .filter(|c| !c.is_empty())
            .collect();
        match cells.len() {
            0 => {}
            1 => {
                if let Some((k, v)) = cells[0].split_once(':').or_else(|| cells[0].split_once('：'))
                {
                    banner_kv.push((k.trim().to_string(), v.trim().to_string()));
                } else {
                    banner_kv.push(("Banner".to_string(), cells[0].to_string()));
                }
            }
            _ => {
                banner_kv.push((cells[0].to_string(), cells[1..].join(" ")));
            }
        }
    }

    // Pick time column: prioritize header keyword + parseable timestamps in data rows
    let time_col = detect_time_col(&headers, &sample_rows[(best_row + 1).min(sample_rows.len())..]);

    DetectedLayout {
        header_row: best_row,
        time_col,
        headers,
        banner_kv,
    }
}

fn is_time_header_keyword(h: &str) -> bool {
    let lower = h.to_lowercase();
    lower.contains("time")
        || lower.contains("date")
        || lower.contains("timestamp")
        || lower.contains("时间")
        || lower.contains("日期")
        || lower == "t"
        || lower == "ts"
}

fn detect_time_col(headers: &[String], data_rows: &[Vec<String>]) -> usize {
    let fb = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    let mut best_col = 0usize;
    let mut best_score = i64::MIN;

    for (col_idx, header) in headers.iter().enumerate() {
        let mut score: i64 = 0;
        if is_time_header_keyword(header) {
            score += 50;
        }
        if col_idx == 0 {
            score += 10;
        }
        let mut parsed = 0i64;
        for row in data_rows.iter().take(15) {
            if let Some(cell) = row.get(col_idx) {
                if parse_timestamp_ms(cell, fb).is_some() {
                    parsed += 1;
                }
            }
        }
        score += parsed * 5;
        if score > best_score {
            best_score = score;
            best_col = col_idx;
        }
    }
    best_col
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_banner_and_kv_header_rows() {
        // Mimics 202612.17数据.xlsx: R0..R2 KV, R3 blank, R4 header, R5 data
        let rows = vec![
            vec!["Device".into(), "Coriolis-01".into()],
            vec!["Batch".into(), "2026-12-17".into()],
            vec!["Operator".into(), "FieldEng".into()],
            vec![],
            vec![
                "Timestamp".into(),
                "Density".into(),
                "Core Temp".into(),
                "Base Signal".into(),
            ],
            vec![
                "2026-12-17 08:14:01".into(),
                "7.12".into(),
                "46.5".into(),
                "0.102".into(),
            ],
            vec![
                "2026-12-17 08:14:02".into(),
                "7.15".into(),
                "46.6".into(),
                "0.103".into(),
            ],
        ];
        let detected = detect_header_and_time(&rows);
        assert_eq!(detected.header_row, 4);
        assert_eq!(detected.time_col, 0);
        assert_eq!(detected.banner_kv.len(), 3);
        assert_eq!(detected.headers[1], "Density");
    }

    #[test]
    fn detects_r1_banner_plus_r3_header() {
        // Mimics 12.16(1).xlsx: R0 banner, R1 blank, R2 header, R3 data
        let rows = vec![
            vec!["Export Report 2026-12-16".into()],
            vec![],
            vec![
                "Date/Time".into(),
                "Density (kg/m3)".into(),
                "Process Temperature (°C)".into(),
            ],
            vec!["46372.343055".into(), "5.605E-45".into(), "25.4".into()],
        ];
        let detected = detect_header_and_time(&rows);
        assert_eq!(detected.header_row, 2);
        assert_eq!(detected.time_col, 0);
    }
}
