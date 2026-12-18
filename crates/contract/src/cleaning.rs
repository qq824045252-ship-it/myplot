use serde::{Deserialize, Serialize};

/// Non-destructive ordered cleaning pipeline attached to a source.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CleaningPipeline {
    pub steps: Vec<CleaningStep>,
}

impl CleaningPipeline {
    /// Recommended starter recipe based on real industrial sensor samples (`12.16`, `202612.17`).
    pub fn recommended_default() -> Self {
        Self {
            steps: vec![CleaningStep {
                id: "step_subnormal_zero".to_string(),
                enabled: true,
                label: "极小浮点归零 (|v| < 1e-12)".to_string(),
                op: CleaningOp::SubnormalToZero {
                    threshold: 1e-12,
                    columns: vec![], // empty = all numeric columns
                },
            }],
        }
    }

    pub fn enabled_count(&self) -> usize {
        self.steps.iter().filter(|s| s.enabled).count()
    }
}

/// Named reusable cleaning recipe stored in `cleaning_recipes.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleaningRecipe {
    pub id: String,
    pub name: String,
    pub description: String,
    pub pipeline: CleaningPipeline,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleaningStep {
    pub id: String,
    pub enabled: bool,
    pub label: String,
    pub op: CleaningOp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundsAction {
    SetNull,
    Clamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollingKind {
    Mean,
    Median,
    Ema,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowUnit {
    Points,
    Seconds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlierMethod {
    Sigma3,
    Iqr15,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArithmeticOp {
    Add,
    Sub,
    Mul,
    Div,
}

/// Built-in high-frequency cleaning operators (`MYPLOT_SPEC.md` Section 5).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CleaningOp {
    /// 1. |v| < threshold -> 0.0 (removes float32 subnormal pseudo-zeroes like ±5.605E-45).
    SubnormalToZero {
        threshold: f64,
        /// Empty means apply to all numeric columns.
        #[serde(default)]
        columns: Vec<String>,
    },
    /// 2. Trim first N and/or last M rows (handles startup half-sample anomalies).
    TrimEdges {
        head_rows: usize,
        tail_rows: usize,
    },
    /// 3. Lower / upper bound nulling or clamping (e.g. Process Temp < -200 -> null, Density > 1000 -> null).
    BoundsFilter {
        column: String,
        min: Option<f64>,
        max: Option<f64>,
        action: BoundsAction,
    },
    /// 4. Negative values -> 0.0 (empty-load zero drift guard).
    ClampNegativeZero {
        #[serde(default)]
        columns: Vec<String>,
    },
    /// 5. Rolling mean / median / EMA filter by points or seconds.
    RollingFilter {
        column: String,
        kind: RollingKind,
        window_size: f64,
        unit: WindowUnit,
        /// If Some(name), writes into a new column; if None, replaces `column` in cleaned layer.
        #[serde(default)]
        output_col: Option<String>,
    },
    /// 6. 3-sigma or 1.5*IQR spike removal (sets spikes to null).
    SpikeRemoval {
        column: String,
        method: OutlierMethod,
        /// Optional custom multiplier (defaults to 3.0 for Sigma3, 1.5 for Iqr15).
        #[serde(default)]
        factor: Option<f64>,
    },
    /// 7a. Derived column from binary arithmetic between two columns or column + scalar.
    DerivedArithmetic {
        output_col: String,
        left_col: String,
        op: ArithmeticOp,
        right_col: Option<String>,
        right_scalar: Option<f64>,
    },
    /// 7b. First-order difference (optionally divided by Δt in seconds).
    DerivedDiff {
        output_col: String,
        column: String,
        per_second: bool,
    },
    /// 7c. Cumulative trapezoidal time integral ∫ v dt (with time scale divisor, e.g. 3600.0 for kg/h -> kg).
    DerivedIntegral {
        output_col: String,
        column: String,
        time_divisor_secs: f64,
        ignore_negative: bool,
    },
}
