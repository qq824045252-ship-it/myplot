use crate::calc::SourceContext;
use anyhow::{Context, Result, bail};
use myplot_contract::{
    AppPaths, CalcResult, DerivedRunId, PluginInvocationPayload, PluginManifest, PluginSourceRef,
    TimeWindow, atomic_write_json,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// A hot-discovered external script plugin from `~/.config/myplot/plugins/<name>/`.
#[derive(Debug, Clone)]
pub struct DiscoveredPlugin {
    pub dir: PathBuf,
    pub manifest: PluginManifest,
}

/// Scan `~/.config/myplot/plugins/*/manifest.json` without recompiling MyPlot.
pub fn discover_plugins(paths: &AppPaths) -> Result<Vec<DiscoveredPlugin>> {
    paths.ensure_dirs()?;
    let mut plugins = Vec::new();
    if !paths.plugins_dir.exists() {
        return Ok(plugins);
    }
    for entry in fs::read_dir(&paths.plugins_dir)? {
        let entry = entry?;
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join("manifest.json");
        if !manifest_path.exists() {
            continue;
        }
        match fs::read(&manifest_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<PluginManifest>(&b).ok())
        {
            Some(manifest) => plugins.push(DiscoveredPlugin { dir, manifest }),
            None => {
                tracing::warn!("ignoring invalid plugin manifest at {}", manifest_path.display());
            }
        }
    }
    plugins.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
    Ok(plugins)
}

/// Execute an external plugin (`run.py` or arbitrary executable):
/// passes `--input <payload.json>`, and reads `result.json` + optional `derived/<run_id>.parquet`.
pub fn run_external_plugin(
    paths: &AppPaths,
    plugin: &DiscoveredPlugin,
    ctx: &SourceContext,
    work_window: Option<TimeWindow>,
    params: serde_json::Value,
) -> Result<CalcResult> {
    paths.ensure_dirs()?;
    let run_id = DerivedRunId::generate();
    let out_parquet = paths.derived_parquet(run_id.as_str());
    let out_result = paths.derived_result(run_id.as_str());
    let input_json = paths.derived_dir.join(format!("{}.input.json", run_id.as_str()));

    let mut sources = BTreeMap::new();
    for (sid, info) in &ctx.sources {
        sources.insert(
            sid.0.clone(),
            PluginSourceRef {
                display_name: info.display_name.clone(),
                parquet_path: info.active_parquet.clone(),
                offset_ms: info.offset_ms,
            },
        );
    }

    let payload = PluginInvocationPayload {
        run_id: run_id.clone(),
        plugin_id: plugin.manifest.id.clone(),
        sources,
        work_window,
        params,
        output_parquet: out_parquet.clone(),
        output_result_json: out_result.clone(),
    };
    atomic_write_json(&input_json, &payload)?;

    let entry_path = plugin.dir.join(&plugin.manifest.entrypoint);
    if !entry_path.exists() {
        bail!("plugin entrypoint missing: {}", entry_path.display());
    }

    let interpreter = plugin.manifest.interpreter.clone().or_else(|| {
        if plugin.manifest.entrypoint.ends_with(".py") {
            Some("python3".to_string())
        } else {
            None
        }
    });

    let mut cmd = if let Some(interp) = interpreter {
        let mut c = Command::new(interp);
        c.arg(&entry_path);
        c
    } else {
        Command::new(&entry_path)
    };
    cmd.arg("--input").arg(&input_json).current_dir(&plugin.dir);

    let output = cmd
        .output()
        .with_context(|| format!("failed to launch plugin '{}'", plugin.manifest.name))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        bail!(
            "plugin '{}' exited with {}: {}\n{}",
            plugin.manifest.name,
            output.status,
            stderr.trim(),
            stdout.trim()
        );
    }

    let result_bytes = fs::read(&out_result).with_context(|| {
        format!(
            "plugin '{}' did not produce {}",
            plugin.manifest.name,
            out_result.display()
        )
    })?;
    let mut calc_res: CalcResult = serde_json::from_slice(&result_bytes)
        .with_context(|| format!("invalid result.json from plugin '{}'", plugin.manifest.name))?;
    calc_res.run_id = run_id;
    if out_parquet.exists() && calc_res.derived_parquet.is_none() {
        calc_res.derived_parquet = Some(out_parquet);
    }
    Ok(calc_res)
}
