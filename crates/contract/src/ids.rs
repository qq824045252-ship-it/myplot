use serde::{Deserialize, Serialize};
use std::fmt;

/// Unique identifier for an imported data source (a file or a single sheet in an .xlsx).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SourceId(pub String);

impl SourceId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn generate() -> Self {
        Self(format!("src_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Unique identifier for a derived calculation / plugin run.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DerivedRunId(pub String);

impl DerivedRunId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn generate() -> Self {
        Self(format!("run_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DerivedRunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Global unique curve key preventing column-name collisions across multiple sources and derived layers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SeriesKey {
    SourceColumn {
        source_id: SourceId,
        col_id: String,
    },
    Derived {
        run_id: DerivedRunId,
        col_id: String,
    },
}

impl SeriesKey {
    pub fn source(source_id: SourceId, col_id: impl Into<String>) -> Self {
        Self::SourceColumn {
            source_id,
            col_id: col_id.into(),
        }
    }

    pub fn derived(run_id: DerivedRunId, col_id: impl Into<String>) -> Self {
        Self::Derived {
            run_id,
            col_id: col_id.into(),
        }
    }

    pub fn col_id(&self) -> &str {
        match self {
            Self::SourceColumn { col_id, .. } | Self::Derived { col_id, .. } => col_id,
        }
    }

    pub fn source_id(&self) -> Option<&SourceId> {
        match self {
            Self::SourceColumn { source_id, .. } => Some(source_id),
            Self::Derived { .. } => None,
        }
    }
}

/// Vertical axis assignment for a series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum YAxisSlot {
    #[default]
    Y1,
    Y2,
}

impl YAxisSlot {
    pub fn toggle(self) -> Self {
        match self {
            Self::Y1 => Self::Y2,
            Self::Y2 => Self::Y1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Y1 => "Y1",
            Self::Y2 => "Y2",
        }
    }
}

/// Time axis role of a source in the bottom dual-axis alignment dock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum XAxisRole {
    /// Reference baseline axis (offset = 0, cool blue).
    #[default]
    X1Baseline,
    /// Active alignment axis (independent offset_ms, warm amber).
    X2Active,
    /// Additional background source (retains its own offset_ms; click to promote to X2).
    Inactive,
}

/// Parse a header like `"Density (kg/m3)"` or `"Core Temp (°C)"` into `(display_name, Some(unit))`.
/// Handles both ASCII `(...)` and full-width `（...）` parentheses; unitless columns return `None`.
pub fn parse_name_and_unit(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    for (open, close) in [('(', ')'), ('（', '）')] {
        if trimmed.ends_with(close) {
            if let Some(idx) = trimmed.rfind(open) {
                let name = trimmed[..idx].trim();
                let unit = trimmed[idx + open.len_utf8()..trimmed.len() - close.len_utf8()].trim();
                if !name.is_empty() && !unit.is_empty() {
                    return (name.to_string(), Some(unit.to_string()));
                }
            }
        }
    }
    (trimmed.to_string(), None)
}

/// Normalize a column name for preset matching: strips parenthesized unit, lowercases,
/// removes whitespace, underscores, and hyphens.
pub fn normalize_col_name(raw: &str) -> String {
    let (base, _) = parse_name_and_unit(raw);
    base.chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
        .flat_map(|c| c.to_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ascii_and_cjk_units() {
        assert_eq!(
            parse_name_and_unit("Density (kg/m3)"),
            ("Density".to_string(), Some("kg/m3".to_string()))
        );
        assert_eq!(
            parse_name_and_unit("对照流量（kg/h）"),
            ("对照流量".to_string(), Some("kg/h".to_string()))
        );
        assert_eq!(
            parse_name_and_unit("Base Signal"),
            ("Base Signal".to_string(), None)
        );
    }

    #[test]
    fn normalizes_column_names() {
        assert_eq!(normalize_col_name("Base Signal (fF)"), "basesignal");
        assert_eq!(normalize_col_name("base_signal"), "basesignal");
        assert_eq!(normalize_col_name("Core Temp (°C)"), "coretemp");
    }
}
