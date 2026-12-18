use anyhow::Result;
use myplot_contract::{
    AppPaths, CalcPresetStore, SourceMeta, atomic_write_json, normalize_col_name,
};
use std::fs;

/// Load `calc_presets.json` from `~/.config/myplot/calc_presets.json` or initialize defaults.
pub fn load_or_init_presets(paths: &AppPaths) -> Result<CalcPresetStore> {
    paths.ensure_dirs()?;
    let file = paths.calc_presets_file();
    if file.exists() {
        let bytes = fs::read(&file)?;
        if let Ok(store) = serde_json::from_slice::<CalcPresetStore>(&bytes) {
            return Ok(store);
        }
    }
    let store = CalcPresetStore::builtin_defaults();
    atomic_write_json(&file, &store)?;
    Ok(store)
}

/// Atomically persist `calc_presets.json`.
pub fn save_presets(paths: &AppPaths, store: &CalcPresetStore) -> Result<()> {
    paths.ensure_dirs()?;
    atomic_write_json(&paths.calc_presets_file(), store)
}

/// Match a preset's column hint against available sources/columns using normalized column names
/// (ignoring case, whitespace, underscores, hyphens, and parenthesized units).
pub fn match_column_hint(sources: &[SourceMeta], hint: &str) -> Option<(usize, String)> {
    let target = normalize_col_name(hint);
    if target.is_empty() {
        return None;
    }
    // 1. Exact normalized match
    for (s_idx, src) in sources.iter().enumerate() {
        for col in &src.columns {
            if col.normalized_key == target {
                return Some((s_idx, col.col_id.clone()));
            }
        }
    }
    // 2. Substring normalized match fallback
    for (s_idx, src) in sources.iter().enumerate() {
        for col in &src.columns {
            if col.normalized_key.contains(&target) || target.contains(&col.normalized_key) {
                return Some((s_idx, col.col_id.clone()));
            }
        }
    }
    None
}
