use myplot_contract::{AxisConfig, YAxisSlot};

/// Numeric axis range `[min, max]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AxisRange {
    pub min: f64,
    pub max: f64,
}

impl AxisRange {
    pub fn new(min: f64, max: f64) -> Self {
        if (max - min).abs() < 1e-12 {
            let pad = min.abs().max(1.0) * 0.1;
            Self {
                min: min - pad,
                max: max + pad,
            }
        } else if min < max {
            Self { min, max }
        } else {
            Self { min: max, max: min }
        }
    }

    pub fn span(self) -> f64 {
        (self.max - self.min).max(1e-12)
    }

    /// Map data value `v` to normalized vertical screen fraction `[0.0 = top, 1.0 = bottom]`.
    pub fn value_to_norm_y(self, v: f64) -> f64 {
        1.0 - (v - self.min) / self.span()
    }

    /// Map normalized vertical fraction `[0.0 = top, 1.0 = bottom]` back to data value.
    pub fn norm_y_to_value(self, ny: f64) -> f64 {
        self.min + (1.0 - ny) * self.span()
    }

    pub fn pan(&mut self, delta_norm_y: f64) {
        let delta_val = delta_norm_y * self.span();
        self.min += delta_val;
        self.max += delta_val;
    }

    pub fn zoom_around(&mut self, anchor_norm_y: f64, factor: f64) {
        let anchor_val = self.norm_y_to_value(anchor_norm_y);
        let new_min = anchor_val - (anchor_val - self.min) * factor;
        let new_max = anchor_val + (self.max - anchor_val) * factor;
        *self = AxisRange::new(new_min, new_max);
    }
}

/// Shared viewport state with dual Y1/Y2 coordinate mapping and single X1 baseline time span.
#[derive(Debug, Clone)]
pub struct ViewportState {
    pub x_start_ms: i64,
    pub x_end_ms: i64,
    pub y1: AxisRange,
    pub y2: AxisRange,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self {
            x_start_ms: 0,
            x_end_ms: 3_600_000,
            y1: AxisRange::new(-2.5, 10.0),
            y2: AxisRange::new(46.0, 48.5),
        }
    }
}

impl ViewportState {
    pub fn x_span_ms(&self) -> i64 {
        (self.x_end_ms - self.x_start_ms).max(10)
    }

    /// Map aligned timestamp `t_ms` to normalized X `[0.0 = left, 1.0 = right]`.
    pub fn time_to_norm_x(&self, t_ms: i64) -> f64 {
        (t_ms - self.x_start_ms) as f64 / self.x_span_ms() as f64
    }

    /// Map normalized X `[0.0 = left, 1.0 = right]` to aligned timestamp `t_ms`.
    pub fn norm_x_to_time(&self, nx: f64) -> i64 {
        self.x_start_ms + (nx * self.x_span_ms() as f64).round() as i64
    }

    pub fn y_range(&self, slot: YAxisSlot) -> AxisRange {
        match slot {
            YAxisSlot::Y1 => self.y1,
            YAxisSlot::Y2 => self.y2,
        }
    }

    pub fn y_range_mut(&mut self, slot: YAxisSlot) -> &mut AxisRange {
        match slot {
            YAxisSlot::Y1 => &mut self.y1,
            YAxisSlot::Y2 => &mut self.y2,
        }
    }

    /// Pan X by normalized delta (positive `dx_norm` moves viewport right -> earlier timestamps move right).
    pub fn pan_x(&mut self, dx_norm: f64) {
        let dt = (dx_norm * self.x_span_ms() as f64).round() as i64;
        self.x_start_ms -= dt;
        self.x_end_ms -= dt;
    }

    /// Zoom X around `anchor_nx` (`factor < 1.0` zooms in, `factor > 1.0` zooms out).
    pub fn zoom_x(&mut self, anchor_nx: f64, factor: f64) {
        let anchor_t = self.norm_x_to_time(anchor_nx);
        let new_start = anchor_t - ((anchor_t - self.x_start_ms) as f64 * factor).round() as i64;
        let new_end = anchor_t + ((self.x_end_ms - anchor_t) as f64 * factor).round() as i64;
        if new_end - new_start >= 100 {
            self.x_start_ms = new_start;
            self.x_end_ms = new_end;
        }
    }
}

/// Binary-search crosshair lookup result for one series at a hovered aligned timestamp.
#[derive(Debug, Clone, Copy)]
pub struct CrosshairHit {
    pub index: usize,
    pub aligned_t_ms: i64,
    pub value: f64,
}

/// Find nearest finite point in `(raw_t_ms + offset_ms, values)` to `target_t_ms` in O(log N).
pub fn crosshair_lookup(
    raw_t_ms: &[i64],
    values: &[f64],
    offset_ms: i64,
    target_t_ms: i64,
) -> Option<CrosshairHit> {
    let n = raw_t_ms.len().min(values.len());
    if n == 0 {
        return None;
    }
    let raw_target = target_t_ms.saturating_sub(offset_ms);
    let pos = raw_t_ms[..n].partition_point(|&t| t < raw_target);
    let cand = if pos == 0 {
        0
    } else if pos >= n {
        n - 1
    } else if (raw_t_ms[pos] - raw_target).abs() < (raw_target - raw_t_ms[pos - 1]).abs() {
        pos
    } else {
        pos - 1
    };

    // Search a tiny neighborhood if exact point is NaN
    for delta in 0..8usize {
        for idx in [cand.saturating_sub(delta), (cand + delta).min(n - 1)] {
            if values[idx].is_finite() {
                return Some(CrosshairHit {
                    index: idx,
                    aligned_t_ms: raw_t_ms[idx].saturating_add(offset_ms),
                    value: values[idx],
                });
            }
        }
    }
    None
}

/// Compute one-click "Align Start to X1" offset (`x1_start_ms - x2_raw_start_ms`).
/// Solves cross-day comparisons (e.g. 12/16 vs 12/17 with 23h offset) in one click.
pub fn compute_start_align_offset_ms(x1_t_min_ms: i64, x2_raw_t_min_ms: i64) -> i64 {
    x1_t_min_ms.saturating_sub(x2_raw_t_min_ms)
}

/// Compute Y axis range across visible series assigned to a Y slot, supporting both
/// standard Min/Max and spike-resistant P1..P99 quantile scaling (`MYPLOT_SPEC.md` Section 6.3).
pub fn compute_auto_range(
    series_slices: &[(&[i64], &[f64], i64)],
    t_start_ms: i64,
    t_end_ms: i64,
    cfg: &AxisConfig,
) -> AxisRange {
    if !cfg.auto_scale {
        if let (Some(lo), Some(hi)) = (cfg.manual_min, cfg.manual_max) {
            return AxisRange::new(lo, hi);
        }
    }

    if cfg.spike_resistant_p1_p99 {
        let mut samples = Vec::with_capacity(4096);
        for &(ts, vs, offset_ms) in series_slices {
            let n = ts.len().min(vs.len());
            if n == 0 {
                continue;
            }
            let lo = ts[..n].partition_point(|&t| t.saturating_add(offset_ms) < t_start_ms);
            let hi = ts[..n].partition_point(|&t| t.saturating_add(offset_ms) <= t_end_ms);
            let count = hi.saturating_sub(lo);
            if count == 0 {
                continue;
            }
            let stride = (count / 4096).max(1);
            for i in (lo..hi).step_by(stride) {
                let v = vs[i];
                if v.is_finite() {
                    samples.push(v);
                }
            }
        }
        if samples.len() >= 10 {
            samples.sort_by(|a, b| a.total_cmp(b));
            let p1 = samples[(samples.len() as f64 * 0.01) as usize];
            let p99 = samples[((samples.len() as f64 * 0.99) as usize).min(samples.len() - 1)];
            let pad = (p99 - p1).abs().max(1e-6) * 0.08;
            return AxisRange::new(p1 - pad, p99 + pad);
        }
    }

    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    for &(ts, vs, offset_ms) in series_slices {
        let n = ts.len().min(vs.len());
        if n == 0 {
            continue;
        }
        let lo = ts[..n].partition_point(|&t| t.saturating_add(offset_ms) < t_start_ms);
        let hi = ts[..n].partition_point(|&t| t.saturating_add(offset_ms) <= t_end_ms);
        for &v in &vs[lo..hi] {
            if v.is_finite() {
                if v < min_v {
                    min_v = v;
                }
                if v > max_v {
                    max_v = v;
                }
            }
        }
    }

    if !min_v.is_finite() || !max_v.is_finite() {
        return AxisRange::new(0.0, 10.0);
    }
    let pad = (max_v - min_v).abs().max(1e-6) * 0.08;
    AxisRange::new(min_v - pad, max_v + pad)
}

/// Generate evenly spaced readable ticks for an axis range.
pub fn nice_ticks(min: f64, max: f64, count: usize) -> Vec<f64> {
    let steps = count.max(2);
    let span = (max - min).max(1e-12);
    (0..steps)
        .map(|i| max - span * (i as f64 / (steps - 1) as f64))
        .collect()
}

/// Format epoch milliseconds as `HH:MM:SS` (UTC/local-neutral deterministic clock display).
pub fn format_epoch_ms_hms(ms: i64) -> String {
    let total_secs = ms.div_euclid(1000);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let h = secs_of_day / 3600;
    let m = (secs_of_day % 3600) / 60;
    let s = secs_of_day % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

/// Date part of an epoch-ms timestamp as `MM.DD` (same UTC-naive clock as the tick row).
pub fn format_epoch_ms_md(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{m:02}.{d:02}")
}

/// Format epoch milliseconds with tenths `HH:MM:SS.d`.
pub fn format_epoch_ms_hms_tenth(ms: i64) -> String {
    let tenth = ms.rem_euclid(1000) / 100;
    format!("{}.{tenth}", format_epoch_ms_hms(ms))
}

/// Format a signed offset in ms as `+12.4s` / `-0.5s` / `+0.0s`.
pub fn format_offset_ms(offset_ms: i64) -> String {
    let secs = offset_ms as f64 / 1000.0;
    if secs.abs() >= 3600.0 {
        let sign = if offset_ms >= 0 { "+" } else { "-" };
        let abs_s = secs.abs();
        let h = (abs_s / 3600.0).floor() as i64;
        let m = ((abs_s % 3600.0) / 60.0).floor() as i64;
        let s = abs_s % 60.0;
        format!("{sign}{h}h{m:02}m{s:04.1}s")
    } else {
        format!("{secs:+.1}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spike_resistant_p1_p99_ignores_21200_outlier() {
        let ts: Vec<i64> = (0..1000).map(|i| i * 1000).collect();
        let mut vs: Vec<f64> = (0..1000).map(|i| 5.0 + (i as f64 * 0.01).sin()).collect();
        vs[500] = 21_200.0;

        let mut cfg = AxisConfig::default();
        cfg.spike_resistant_p1_p99 = true;
        let r = compute_auto_range(&[(&ts, &vs, 0)], 0, 999_000, &cfg);
        assert!(r.max < 20.0, "P1..P99 should ignore 21200 spike, got max={}", r.max);

        cfg.spike_resistant_p1_p99 = false;
        let r_raw = compute_auto_range(&[(&ts, &vs, 0)], 0, 999_000, &cfg);
        assert!(r_raw.max > 20_000.0);
    }

    #[test]
    fn start_align_bridges_23h_cross_day_gap() {
        let day1 = 1_765_872_000_000i64;
        let day2 = day1 + 23 * 3_600_000;
        let offset = compute_start_align_offset_ms(day1, day2);
        assert_eq!(day2 + offset, day1);
    }
}
