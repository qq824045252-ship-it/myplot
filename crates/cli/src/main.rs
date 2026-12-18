use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use myplot_contract::{
    AppPaths, CalcRequest, CleaningPipeline, IngestOptions, IpcCommand, SessionState, SourceId,
    TimeWindow, atomic_write_json,
};
use myplot_engine::calc::{SegmentRuntime, SourceRuntimeInfo};
use myplot_engine::{
    SourceContext, apply_cleaning_pipeline, discover_plugins, execute_calc, run_external_plugin,
};
use myplot_ingest::IngestRegistry;
use myplot_ipc::send_ipc_command;
use std::fs;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "myplot-cli",
    version,
    about = "MyPlot headless batch engine & live UDS control CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Stream first 50 rows of an .xlsx/.csv/.parquet file and auto-detect header & time column.
    Preview {
        path: PathBuf,
        #[arg(long)]
        sheet: Option<String>,
    },
    /// Stream a file into `~/.cache/myplot/raw/<fingerprint>.parquet` and print SourceMeta JSON.
    Ingest {
        path: PathBuf,
        #[arg(long)]
        sheet: Option<String>,
        #[arg(long)]
        header_row: Option<usize>,
        #[arg(long)]
        time_col: Option<usize>,
    },
    /// Apply a cleaning pipeline JSON non-destructively onto an ingested source.
    Clean {
        path: PathBuf,
        #[arg(long)]
        sheet: Option<String>,
        #[arg(long)]
        pipeline_json: Option<PathBuf>,
    },
    /// Execute a built-in calculation request JSON against a saved `session.json`.
    Calc {
        #[arg(long)]
        session: PathBuf,
        #[arg(long)]
        request: PathBuf,
    },
    /// List all discovered external plugins in `~/.config/myplot/plugins/`.
    PluginList,
    /// Execute an external plugin against a `session.json`.
    PluginRun {
        plugin_id: String,
        #[arg(long)]
        session: PathBuf,
        #[arg(long, default_value = "{}")]
        params: String,
    },
    /// Export an offline self-contained archive directory (session.json + referenced Parquet caches).
    Archive {
        session: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Send a live control command to a running MyPlot desktop instance via Unix Domain Socket.
    Ctl {
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        action: CtlAction,
    },
}

#[derive(Subcommand)]
enum CtlAction {
    Ping,
    GetSession,
    SetOffset { source_id: String, offset_ms: i64 },
    AlignStart { source_id: String },
    LockX2 { locked: bool },
    /// Statistics + M4-sampled points for one column (let an agent "see" the waveform).
    QuerySeries {
        source_id: String,
        col_id: String,
        /// Display-time window in epoch ms (`--start/--end` together, or neither).
        #[arg(long)]
        start: Option<i64>,
        #[arg(long)]
        end: Option<i64>,
        #[arg(long, default_value_t = 200)]
        max_points: usize,
    },
    /// Move the X viewport (and pin the work window) to an explicit range.
    SetWindow {
        #[arg(long)]
        start: Option<i64>,
        #[arg(long)]
        end: Option<i64>,
    },
    /// Import a file as a new source.
    Import {
        path: PathBuf,
        #[arg(long)]
        sheet: Option<String>,
        #[arg(long)]
        header_row: Option<usize>,
        #[arg(long)]
        time_col: Option<usize>,
    },
    /// Fold one source's recordings into another as extra segments and drop the donor
    /// (same device across days). Indices are positions in `get-session`'s `sources[]`.
    MergeSources {
        target_idx: usize,
        donor_idx: usize,
    },
    /// Apply a non-destructive cleaning pipeline (JSON body of `CleaningPipeline`).
    ApplyCleaning {
        source_id: String,
        #[arg(long)]
        json: String,
    },
    /// Run any calc request (JSON body of `CalcRequest`).
    RunCalc {
        #[arg(long)]
        json: String,
    },
    ExportCsv {
        source_id: String,
        out: PathBuf,
        #[arg(long, default_value_t = true)]
        cleaned: bool,
    },
    /// Escape hatch: send an arbitrary `IpcCommand` JSON (arg, file or stdin).
    Raw {
        #[arg(long)]
        json: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = AppPaths::discover();
    let registry = IngestRegistry::new();

    match cli.command {
        Commands::Preview { path, sheet } => {
            let preview = registry.preview(&path, sheet.as_deref())?;
            println!("{}", serde_json::to_string_pretty(&preview)?);
        }
        Commands::Ingest {
            path,
            sheet,
            header_row,
            time_col,
        } => {
            let preview = registry.preview(&path, sheet.as_deref())?;
            let opts = IngestOptions {
                path,
                sheet_name: sheet.or(preview.selected_sheet),
                header_row: header_row.unwrap_or(preview.detected_header_row),
                time_col: time_col.unwrap_or(preview.detected_time_col),
                delimiter: preview.detected_delimiter,
                ..Default::default()
            };
            let outcome = registry.ingest_cached(&paths, &opts, None)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "cache_hit": outcome.cache_hit,
                    "meta": outcome.meta,
                }))?
            );
        }
        Commands::Clean {
            path,
            sheet,
            pipeline_json,
        } => {
            let preview = registry.preview(&path, sheet.as_deref())?;
            let opts = IngestOptions {
                path,
                sheet_name: sheet.or(preview.selected_sheet),
                header_row: preview.detected_header_row,
                time_col: preview.detected_time_col,
                delimiter: preview.detected_delimiter,
                ..Default::default()
            };
            let ing = registry.ingest_cached(&paths, &opts, None)?;
            let pipeline = match pipeline_json {
                Some(p) => serde_json::from_slice(&fs::read(p)?)?,
                None => CleaningPipeline::recommended_default(),
            };
            let res = apply_cleaning_pipeline(
                &paths,
                &ing.meta.fingerprint,
                &ing.meta.raw_parquet_path,
                ing.meta.median_dt_ms,
                &pipeline,
            )?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "cleaned_fingerprint": res.cleaned_fingerprint,
                    "cleaned_parquet_path": res.cleaned_parquet_path,
                    "row_count": res.row_count,
                    "cache_hit": res.cache_hit,
                    "affected_columns": res.affected_columns,
                }))?
            );
        }
        Commands::Calc { session, request } => {
            let sess: SessionState = serde_json::from_slice(&fs::read(&session)?)?;
            let req: CalcRequest = serde_json::from_slice(&fs::read(&request)?)?;
            let ctx = build_session_context(&paths, &registry, &sess)?;
            let result = execute_calc(&paths, &ctx, &req)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        Commands::PluginList => {
            let list = discover_plugins(&paths)?;
            let manifests: Vec<_> = list.into_iter().map(|p| p.manifest).collect();
            println!("{}", serde_json::to_string_pretty(&manifests)?);
        }
        Commands::PluginRun {
            plugin_id,
            session,
            params,
        } => {
            let sess: SessionState = serde_json::from_slice(&fs::read(&session)?)?;
            let ctx = build_session_context(&paths, &registry, &sess)?;
            let plugins = discover_plugins(&paths)?;
            let plug = plugins
                .into_iter()
                .find(|p| p.manifest.id == plugin_id)
                .with_context(|| format!("plugin '{plugin_id}' not found"))?;
            let params_val: serde_json::Value = serde_json::from_str(&params)?;
            let res = run_external_plugin(&paths, &plug, &ctx, sess.work_window, params_val)?;
            println!("{}", serde_json::to_string_pretty(&res)?);
        }
        Commands::Archive { session, out } => {
            let sess: SessionState = serde_json::from_slice(&fs::read(&session)?)?;
            fs::create_dir_all(out.join("raw"))?;
            fs::create_dir_all(out.join("derived"))?;
            for entry in &sess.sources {
                for seg in &entry.segments {
                    let src_pq = paths.raw_parquet(&seg.raw_fingerprint);
                    if src_pq.exists() {
                        fs::copy(
                            &src_pq,
                            out.join("raw")
                                .join(format!("{}.parquet", seg.raw_fingerprint)),
                        )?;
                    }
                }
            }
            for layer in &sess.derived_layers {
                if layer.parquet_path.exists() {
                    if let Some(fname) = layer.parquet_path.file_name() {
                        fs::copy(&layer.parquet_path, out.join("derived").join(fname))?;
                    }
                }
            }
            atomic_write_json(&out.join("session.json"), &sess)?;
            println!("Archived session to {}", out.display());
        }
        Commands::Ctl { socket, action } => {
            let cmd = match action {
                CtlAction::Ping => IpcCommand::Ping,
                CtlAction::GetSession => IpcCommand::GetSession,
                CtlAction::SetOffset {
                    source_id,
                    offset_ms,
                } => IpcCommand::SetOffset {
                    source_id: SourceId::new(source_id),
                    offset_ms,
                },
                CtlAction::AlignStart { source_id } => IpcCommand::AlignStartToX1 {
                    source_id: SourceId::new(source_id),
                },
                CtlAction::LockX2 { locked } => IpcCommand::SetX2Locked { locked },
                CtlAction::QuerySeries {
                    source_id,
                    col_id,
                    start,
                    end,
                    max_points,
                } => IpcCommand::QuerySeries {
                    source_id: SourceId::new(source_id),
                    col_id,
                    window: match (start, end) {
                        (Some(a), Some(b)) => Some(TimeWindow {
                            t_start_ms: a,
                            t_end_ms: b,
                        }),
                        _ => None,
                    },
                    max_points: Some(max_points),
                },
                CtlAction::SetWindow { start, end } => IpcCommand::SetWindow {
                    window: match (start, end) {
                        (Some(a), Some(b)) => Some(TimeWindow {
                            t_start_ms: a,
                            t_end_ms: b,
                        }),
                        _ => None,
                    },
                },
                CtlAction::Import {
                    path,
                    sheet,
                    header_row,
                    time_col,
                } => {
                    let preview = registry.preview(&path, sheet.as_deref())?;
                    IpcCommand::ImportSource {
                        options: IngestOptions {
                            path,
                            sheet_name: sheet.or(preview.selected_sheet),
                            header_row: header_row.unwrap_or(preview.detected_header_row),
                            time_col: time_col.unwrap_or(preview.detected_time_col),
                            delimiter: preview.detected_delimiter,
                            ..Default::default()
                        },
                    }
                }
                CtlAction::MergeSources {
                    target_idx,
                    donor_idx,
                } => IpcCommand::MergeSources {
                    target_idx,
                    donor_idx,
                },
                CtlAction::ApplyCleaning { source_id, json } => IpcCommand::ApplyCleaning {
                    source_id: SourceId::new(source_id),
                    pipeline: serde_json::from_str(&json)
                        .context("--json must be a CleaningPipeline object")?,
                },
                CtlAction::RunCalc { json } => IpcCommand::RunCalc {
                    request: serde_json::from_str(&json)
                        .context("--json must be a CalcRequest object")?,
                },
                CtlAction::ExportCsv {
                    source_id,
                    out,
                    cleaned,
                } => IpcCommand::ExportCsv {
                    source_id: SourceId::new(source_id),
                    output_path: out,
                    use_cleaned: cleaned,
                },
                CtlAction::Raw { json, file } => {
                    let body = match (json, file) {
                        (Some(j), _) => j,
                        (None, Some(f)) => fs::read_to_string(&f)
                            .with_context(|| format!("read {}", f.display()))?,
                        (None, None) => {
                            let mut buf = String::new();
                            std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
                            buf
                        }
                    };
                    serde_json::from_str(body.trim())
                        .context("raw body must be an IpcCommand JSON object")?
                }
            };
            let resp = send_ipc_command(socket.as_deref(), cmd).await?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
        }
    }
    Ok(())
}

fn build_session_context(
    paths: &AppPaths,
    registry: &IngestRegistry,
    sess: &SessionState,
) -> Result<SourceContext> {
    let mut ctx = SourceContext::default();
    for entry in &sess.sources {
        let mut segments = Vec::new();
        let mut first_active: Option<PathBuf> = None;
        let mut median_dt_ms = 1000;
        for seg in &entry.segments {
            let ing = registry.ingest_cached(paths, &seg.ingest, None)?;
            let active_parquet = if entry.cleaning.enabled_count() > 0 {
                apply_cleaning_pipeline(
                    paths,
                    &ing.meta.fingerprint,
                    &ing.meta.raw_parquet_path,
                    ing.meta.median_dt_ms,
                    &entry.cleaning,
                )?
                .cleaned_parquet_path
            } else {
                ing.meta.raw_parquet_path.clone()
            };
            if first_active.is_none() {
                median_dt_ms = ing.meta.median_dt_ms;
                first_active = Some(active_parquet.clone());
            }
            segments.push(SegmentRuntime {
                parquet_path: active_parquet,
                column_map: seg.column_map.clone(),
                display_offset_ms: seg.display_offset_ms,
            });
        }
        let Some(active_parquet) = first_active else {
            continue;
        };
        ctx.sources.insert(
            entry.source_id.clone(),
            SourceRuntimeInfo {
                display_name: entry.display_name.clone(),
                active_parquet,
                offset_ms: entry.offset_ms,
                median_dt_ms,
                segments,
            },
        );
    }
    for layer in &sess.derived_layers {
        ctx.derived_parquets
            .insert(layer.run_id.clone(), layer.parquet_path.clone());
    }
    Ok(ctx)
}
