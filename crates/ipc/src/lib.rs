use anyhow::{Context, Result};
use myplot_contract::{IpcCommand, IpcRequest, IpcResponse, default_socket_path};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::oneshot;

pub type CommandHandler = Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync + 'static>;

/// Handle to a running background Unix Domain Socket IPC server.
pub struct IpcServerHandle {
    pub socket_path: PathBuf,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for IpcServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

/// Start the Unix Domain Socket control plane at `$XDG_RUNTIME_DIR/myplot/current.sock`
/// on a dedicated background thread (works cleanly alongside GPUI's event loop).
pub fn spawn_ipc_server_thread(
    socket_path: Option<PathBuf>,
    handler: CommandHandler,
) -> Result<IpcServerHandle> {
    let path = socket_path.unwrap_or_else(default_socket_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create ipc dir {}", parent.display()))?;
    }
    if path.exists() {
        let _ = fs::remove_file(&path);
    }

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    let bind_path = path.clone();

    std::thread::Builder::new()
        .name("myplot-ipc-server".into())
        .spawn(move || {
            // Multi-thread runtime is REQUIRED: handlers call Polars (`apply_cleaning_pipeline`,
            // `execute_calc`), whose blocking bridges panic with "can call blocking only when
            // running on the multi-threaded runtime" — that would poison the shared state mutex
            // and take the UI down with it.
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(e.into()));
                    return;
                }
            };

            rt.block_on(async move {
                let listener = match UnixListener::bind(&bind_path) {
                    Ok(l) => {
                        let _ = ready_tx.send(Ok(()));
                        l
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.into()));
                        return;
                    }
                };

                let mut shutdown_rx = shutdown_rx;
                loop {
                    tokio::select! {
                        _ = &mut shutdown_rx => {
                            break;
                        }
                        accept_res = listener.accept() => {
                            match accept_res {
                                Ok((stream, _)) => {
                                    let h = handler.clone();
                                    tokio::spawn(async move {
                                        let _ = handle_connection(stream, h).await;
                                    });
                                }
                                Err(e) => {
                                    tracing::warn!("ipc accept error: {e}");
                                }
                            }
                        }
                    }
                }
            });
        })?;

    ready_rx
        .recv()
        .context("ipc server thread failed before binding")??;

    Ok(IpcServerHandle {
        socket_path: path,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn handle_connection(stream: UnixStream, handler: CommandHandler) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<IpcRequest>(trimmed) {
            Ok(req) => handler(req),
            Err(e) => IpcResponse::err("invalid", format!("invalid JSON request: {e}")),
        };
        let mut out = serde_json::to_string(&resp)?;
        out.push('\n');
        writer.write_all(out.as_bytes()).await?;
        writer.flush().await?;
    }
    Ok(())
}

/// Send one synchronous IPC command to a running MyPlot desktop instance over UDS.
pub async fn send_ipc_command(socket_path: Option<&Path>, command: IpcCommand) -> Result<IpcResponse> {
    let path = socket_path
        .map(PathBuf::from)
        .unwrap_or_else(default_socket_path);
    let stream = UnixStream::connect(&path)
        .await
        .with_context(|| format!("cannot connect to MyPlot UDS socket at {}", path.display()))?;
    let (reader, mut writer) = stream.into_split();

    let req = IpcRequest {
        id: "cli".to_string(),
        command,
    };
    let mut line = serde_json::to_string(&req)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;

    let mut lines = BufReader::new(reader).lines();
    let resp_line = lines
        .next_line()
        .await?
        .context("MyPlot IPC server closed connection without response")?;
    let resp: IpcResponse = serde_json::from_str(&resp_line)?;
    Ok(resp)
}
