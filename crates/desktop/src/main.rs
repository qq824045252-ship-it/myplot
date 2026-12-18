mod drawer;
mod plot_canvas;
mod state;
mod tokens;
mod workbench;

use gpui_kit::{
    AppContext, Bounds, TaskExt as _, WindowBounds, WindowOptions, px, size,
};
use myplot_contract::{IpcCommand, IpcEvent, IpcRequest, IpcResponse, atomic_write_json};
use myplot_ipc::spawn_ipc_server_thread;
use state::WorkbenchState;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use workbench::MyPlotWorkbench;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let initial_files: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    let shared_state = Arc::new(Mutex::new(WorkbenchState::initialize(&initial_files)));

    // Start real Unix Domain Socket control plane ($XDG_RUNTIME_DIR/myplot/current.sock)
    let ipc_state = shared_state.clone();
    let _ipc_handle = match spawn_ipc_server_thread(
        None,
        Arc::new(move |req: IpcRequest| handle_ipc_request(&ipc_state, req)),
    ) {
        Ok(handle) => {
            tracing::info!("MyPlot UDS IPC listening at {}", handle.socket_path.display());
            shared_state.lock().unwrap().ipc_connected = true;
            Some(handle)
        }
        Err(e) => {
            tracing::warn!("Failed to start UDS IPC server: {e}");
            None
        }
    };

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::Theme::change(
                gpui_kit::component::ThemeMode::Dark,
                None,
                cx,
            );

            let bounds = Bounds::centered(None, size(px(1440.0), px(920.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };

            let st = shared_state.clone();
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| MyPlotWorkbench::new(st, window, cx))
            })
            .detach_and_log_err(cx);
        });
}

fn handle_ipc_request(state: &Arc<Mutex<WorkbenchState>>, req: IpcRequest) -> IpcResponse {
    let id = req.id.clone();
    match req.command {
        IpcCommand::Ping => IpcResponse::ok(
            id,
            IpcEvent::Pong {
                version: env!("CARGO_PKG_VERSION").to_string(),
                pid: std::process::id(),
            },
        ),
        IpcCommand::GetSession => {
            let st = state.lock().unwrap();
            IpcResponse::ok(
                id,
                IpcEvent::Session {
                    session: Box::new(st.session.clone()),
                },
            )
        }
        IpcCommand::SaveSession { path } => {
            let st = state.lock().unwrap();
            match atomic_write_json(&path, &st.session) {
                Ok(()) => IpcResponse::ok(
                    id,
                    IpcEvent::Ack {
                        message: format!("saved session to {}", path.display()),
                    },
                ),
                Err(e) => IpcResponse::err(id, e.to_string()),
            }
        }
        IpcCommand::LoadSession { path } => match std::fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(serde_json::from_slice(&b)?))
        {
            Ok(sess) => {
                let mut st = state.lock().unwrap();
                st.session = sess;
                IpcResponse::ok(
                    id,
                    IpcEvent::Ack {
                        message: format!("loaded session from {}", path.display()),
                    },
                )
            }
            Err(e) => IpcResponse::err(id, e.to_string()),
        },
        IpcCommand::PreviewFile { path, sheet_name } => {
            let st = state.lock().unwrap();
            match st.registry.preview(&path, sheet_name.as_deref()) {
                Ok(preview) => IpcResponse::ok(id, IpcEvent::Preview { preview }),
                Err(e) => IpcResponse::err(id, e.to_string()),
            }
        }
        IpcCommand::ImportSource { options } => {
            let mut st = state.lock().unwrap();
            match st.ingest_with_options(options) {
                Ok(()) => {
                    let meta = st.loaded.last().unwrap().meta.clone();
                    IpcResponse::ok(
                        id,
                        IpcEvent::SourceImported {
                            meta,
                            cache_hit: false,
                        },
                    )
                }
                Err(e) => IpcResponse::err(id, e.to_string()),
            }
        }
        IpcCommand::AppendSegment {
            target_source_id,
            options,
        } => {
            let mut st = state.lock().unwrap();
            match st.append_segment_to_source(options, &target_source_id) {
                Ok(()) => {
                    let idx = st
                        .session
                        .sources
                        .iter()
                        .position(|s| s.source_id == target_source_id);
                    match idx {
                        Some(i) => IpcResponse::ok(
                            id,
                            IpcEvent::SourceImported {
                                meta: st.loaded[i].meta.clone(),
                                cache_hit: false,
                            },
                        ),
                        None => IpcResponse::err(id, "target source vanished".to_string()),
                    }
                }
                Err(e) => IpcResponse::err(id, e.to_string()),
            }
        }
        IpcCommand::SetOffset {
            source_id,
            offset_ms,
        } => {
            let mut st = state.lock().unwrap();
            if let Some(ent) = st
                .session
                .sources
                .iter_mut()
                .find(|s| s.source_id == source_id)
            {
                ent.offset_ms = offset_ms;
                st.refresh_stale_derived_flags();
                IpcResponse::ok(
                    id,
                    IpcEvent::Ack {
                        message: format!("offset updated to {offset_ms} ms"),
                    },
                )
            } else {
                IpcResponse::err(id, format!("unknown source_id: {source_id}"))
            }
        }
        IpcCommand::AlignStartToX1 { source_id } => {
            let mut st = state.lock().unwrap();
            st.session.x2_active_source = Some(source_id);
            let prev_lock = st.session.x2_locked;
            st.session.x2_locked = false;
            st.align_x2_start_to_x1();
            st.session.x2_locked = prev_lock;
            IpcResponse::ok(
                id,
                IpcEvent::Ack {
                    message: "aligned start to X1".into(),
                },
            )
        }
        IpcCommand::SetX2Locked { locked } => {
            state.lock().unwrap().session.x2_locked = locked;
            IpcResponse::ok(
                id,
                IpcEvent::Ack {
                    message: format!("x2_locked = {locked}"),
                },
            )
        }
        IpcCommand::SetWorkWindow { window } => {
            state.lock().unwrap().session.work_window = window;
            IpcResponse::ok(
                id,
                IpcEvent::Ack {
                    message: "work_window updated".into(),
                },
            )
        }
        IpcCommand::ApplyCleaning {
            source_id,
            pipeline,
        } => {
            let mut st = state.lock().unwrap();
            if let Some(idx) = st
                .session
                .sources
                .iter()
                .position(|s| s.source_id == source_id)
            {
                st.session.sources[idx].cleaning = pipeline;
                match st.reapply_cleaning(idx) {
                    Ok(()) => IpcResponse::ok(
                        id,
                        IpcEvent::CleaningApplied {
                            source_id,
                            cleaned_parquet: st.loaded[idx].active_parquet.clone(),
                            row_count: st.loaded[idx].meta.row_count,
                        },
                    ),
                    Err(e) => IpcResponse::err(id, e.to_string()),
                }
            } else {
                IpcResponse::err(id, format!("unknown source_id: {source_id}"))
            }
        }
        IpcCommand::RunCalc { request } => {
            let mut st = state.lock().unwrap();
            let ctx = st.build_source_context();
            match myplot_engine::execute_calc(&st.paths, &ctx, &request) {
                Ok(result) => {
                    for layer in &result.derived_layers {
                        st.session.derived_layers.push(layer.clone());
                    }
                    st.last_calc_result = Some(result.clone());
                    IpcResponse::ok(
                        id,
                        IpcEvent::CalcCompleted {
                            result: Box::new(result),
                        },
                    )
                }
                Err(e) => IpcResponse::err(id, e.to_string()),
            }
        }
        IpcCommand::RunPlugin { plugin_id, params } => {
            let st = state.lock().unwrap();
            let ctx = st.build_source_context();
            let plug = st
                .plugins
                .iter()
                .find(|p| p.manifest.id == plugin_id)
                .cloned();
            match plug {
                Some(p) => match myplot_engine::run_external_plugin(
                    &st.paths,
                    &p,
                    &ctx,
                    st.session.work_window,
                    params,
                ) {
                    Ok(result) => IpcResponse::ok(
                        id,
                        IpcEvent::CalcCompleted {
                            result: Box::new(result),
                        },
                    ),
                    Err(e) => IpcResponse::err(id, e.to_string()),
                },
                None => IpcResponse::err(id, format!("plugin not found: {plugin_id}")),
            }
        }
        IpcCommand::ExportCsv {
            source_id,
            output_path,
            use_cleaned,
        } => {
            let st = state.lock().unwrap();
            if let Some(loaded) = st.loaded.iter().find(|l| l.meta.source_id == source_id) {
                let src = if use_cleaned {
                    &loaded.active_parquet
                } else {
                    &loaded.meta.raw_parquet_path
                };
                match myplot_engine::export_parquet_to_csv(src, &output_path) {
                    Ok(rows) => IpcResponse::ok(
                        id,
                        IpcEvent::Ack {
                            message: format!("exported {rows} rows to {}", output_path.display()),
                        },
                    ),
                    Err(e) => IpcResponse::err(id, e.to_string()),
                }
            } else {
                IpcResponse::err(id, format!("unknown source_id: {source_id}"))
            }
        }
    }
}
