use crate::discovery::PeerTable;
use crate::identity::IdentityState;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use uuid::Uuid;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
const IO_BUF_SIZE: usize = 64 * 1024;

// ---- Wire protocol -------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMeta {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TransferManifest {
    transfer_id: Uuid,
    from_device_name: String,
    files: Vec<FileMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TransferDecision {
    transfer_id: Uuid,
    accepted: bool,
    data_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileHeader {
    file_name: String,
    file_size: u64,
}

async fn write_framed<T: Serialize>(stream: &mut TcpStream, msg: &T) -> std::io::Result<()> {
    let payload = serde_json::to_vec(msg)?;
    let len = payload.len() as u32;
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(&payload).await?;
    Ok(())
}

async fn read_framed<T: DeserializeOwned>(stream: &mut TcpStream) -> std::io::Result<T> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await?;
    serde_json::from_slice(&buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

// ---- Frontend-facing event payloads --------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IncomingRequestDto {
    pub transfer_id: Uuid,
    pub from_device_name: String,
    pub files: Vec<FileMeta>,
    pub total_size: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransferDecisionDto {
    transfer_id: Uuid,
    accepted: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProgressDto {
    transfer_id: Uuid,
    file_name: String,
    bytes_done: u64,
    total_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileDoneDto {
    transfer_id: Uuid,
    file_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransferBatchDto {
    transfer_id: Uuid,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransferErrorDto {
    transfer_id: Uuid,
    file_name: Option<String>,
    message: String,
}

// ---- Shared state ---------------------------------------------------------

pub struct QuickModeSettings {
    pub enabled: bool,
    pub max_parallel: u32,
}

pub struct QuickModeState(pub std::sync::Mutex<QuickModeSettings>);

impl Default for QuickModeState {
    fn default() -> Self {
        Self(std::sync::Mutex::new(QuickModeSettings {
            enabled: true,
            max_parallel: 4,
        }))
    }
}

struct PendingEntry {
    stream: TcpStream,
    manifest: TransferManifest,
}

#[derive(Default)]
pub struct PendingIncoming(Mutex<HashMap<Uuid, PendingEntry>>);

// ---- Control listener (inbound transfer requests) -------------------------

/// Binds an OS-assigned TCP port for the control+data protocol and returns
/// it so the caller can advertise it via the discovery beacon.
pub async fn start(app: AppHandle) -> std::io::Result<u16> {
    let listener = TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], 0))).await?;
    let port = listener.local_addr()?.port();
    tauri::async_runtime::spawn(control_accept_loop(app, listener));
    Ok(port)
}

async fn control_accept_loop(app: AppHandle, listener: TcpListener) {
    loop {
        let (stream, _addr) = match listener.accept().await {
            Ok(v) => v,
            Err(_) => continue,
        };
        tauri::async_runtime::spawn(handle_incoming_control(app.clone(), stream));
    }
}

async fn handle_incoming_control(app: AppHandle, mut stream: TcpStream) {
    let manifest: TransferManifest = match read_framed(&mut stream).await {
        Ok(m) => m,
        Err(_) => return,
    };

    let dto = IncomingRequestDto {
        transfer_id: manifest.transfer_id,
        from_device_name: manifest.from_device_name.clone(),
        files: manifest.files.clone(),
        total_size: manifest.files.iter().map(|f| f.size).sum(),
    };

    {
        let pending = app.state::<PendingIncoming>();
        pending
            .0
            .lock()
            .await
            .insert(manifest.transfer_id, PendingEntry { stream, manifest });
    }

    let _ = app.emit("incoming-transfer-request", dto);
}

/// Called from the `respond_to_transfer` command once the user accepts or
/// rejects on the receiving device.
pub async fn respond(app: AppHandle, transfer_id: Uuid, accept: bool) -> std::io::Result<()> {
    let entry = {
        let pending = app.state::<PendingIncoming>();
        let mut map = pending.0.lock().await;
        map.remove(&transfer_id)
    };
    let Some(PendingEntry {
        mut stream,
        manifest,
    }) = entry
    else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "unknown or already-resolved transfer",
        ));
    };

    if !accept {
        let decision = TransferDecision {
            transfer_id,
            accepted: false,
            data_port: 0,
        };
        write_framed(&mut stream, &decision).await?;
        return Ok(());
    }

    let data_listener = TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], 0))).await?;
    let data_port = data_listener.local_addr()?.port();

    let decision = TransferDecision {
        transfer_id,
        accepted: true,
        data_port,
    };
    write_framed(&mut stream, &decision).await?;

    let save_folder = {
        let state = app.state::<IdentityState>();
        let guard = state.0.lock().unwrap();
        guard.save_folder.clone()
    };
    let _ = tokio::fs::create_dir_all(&save_folder).await;

    tauri::async_runtime::spawn(receive_files(
        app,
        transfer_id,
        manifest,
        data_listener,
        save_folder,
    ));
    Ok(())
}

async fn receive_files(
    app: AppHandle,
    transfer_id: Uuid,
    manifest: TransferManifest,
    listener: TcpListener,
    save_folder: PathBuf,
) {
    let expected = manifest.files.len();
    let remaining = Arc::new(std::sync::atomic::AtomicUsize::new(expected));

    for _ in 0..expected {
        let (stream, _addr) = match listener.accept().await {
            Ok(v) => v,
            Err(_) => break,
        };
        let app = app.clone();
        let save_folder = save_folder.clone();
        let remaining = remaining.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = receive_one_file(&app, transfer_id, stream, &save_folder).await {
                let _ = app.emit(
                    "transfer-error",
                    TransferErrorDto {
                        transfer_id,
                        file_name: None,
                        message: e.to_string(),
                    },
                );
            }
            if remaining.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                let _ = app.emit("transfer-batch-complete", TransferBatchDto { transfer_id });
            }
        });
    }
}

async fn receive_one_file(
    app: &AppHandle,
    transfer_id: Uuid,
    mut stream: TcpStream,
    save_folder: &Path,
) -> std::io::Result<()> {
    let header: FileHeader = read_framed(&mut stream).await?;

    let safe_name = Path::new(&header.file_name)
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid file name"))?;
    let dest_path = save_folder.join(safe_name);
    let mut file = tokio::fs::File::create(&dest_path).await?;

    let mut buf = [0u8; IO_BUF_SIZE];
    let mut received: u64 = 0;
    let mut last_emit = Instant::now();
    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).await?;
        received += n as u64;
        if last_emit.elapsed() >= PROGRESS_INTERVAL || received >= header.file_size {
            let _ = app.emit(
                "transfer-progress",
                ProgressDto {
                    transfer_id,
                    file_name: header.file_name.clone(),
                    bytes_done: received,
                    total_bytes: header.file_size,
                },
            );
            last_emit = Instant::now();
        }
        if received >= header.file_size {
            break;
        }
    }

    let _ = app.emit(
        "transfer-complete",
        FileDoneDto {
            transfer_id,
            file_name: header.file_name,
        },
    );
    Ok(())
}

// ---- Sending ---------------------------------------------------------------

/// Kicks off a transfer to `peer_id` in the background and returns the
/// transfer id immediately; progress/decision/completion arrive as events.
pub async fn send(app: AppHandle, peer_id: Uuid, paths: Vec<String>) -> std::io::Result<Uuid> {
    let peer = {
        let table = app.state::<PeerTable>();
        let map = table.0.lock().await;
        map.get(&peer_id)
            .cloned()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "peer not found"))?
    };

    let mut files = Vec::with_capacity(paths.len());
    for p in &paths {
        let meta = tokio::fs::metadata(p).await?;
        let name = Path::new(p)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid path"))?
            .to_string();
        files.push(FileMeta {
            name,
            size: meta.len(),
        });
    }

    let transfer_id = Uuid::new_v4();
    let device_name = {
        let state = app.state::<IdentityState>();
        let guard = state.0.lock().unwrap();
        guard.device_name.clone()
    };

    let manifest = TransferManifest {
        transfer_id,
        from_device_name: device_name,
        files,
    };

    let control_addr = SocketAddr::new(peer.addr, peer.tcp_port);
    let app_task = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = run_send(app_task.clone(), control_addr, manifest, paths).await {
            let _ = app_task.emit(
                "transfer-error",
                TransferErrorDto {
                    transfer_id,
                    file_name: None,
                    message: e.to_string(),
                },
            );
        }
    });

    Ok(transfer_id)
}

async fn run_send(
    app: AppHandle,
    control_addr: SocketAddr,
    manifest: TransferManifest,
    paths: Vec<String>,
) -> std::io::Result<()> {
    let transfer_id = manifest.transfer_id;

    let mut control = TcpStream::connect(control_addr).await.map_err(|e| {
        std::io::Error::new(e.kind(), format!("connecting to {control_addr}: {e}"))
    })?;
    write_framed(&mut control, &manifest).await?;
    let decision: TransferDecision = read_framed(&mut control).await?;

    let _ = app.emit(
        "transfer-decision",
        TransferDecisionDto {
            transfer_id,
            accepted: decision.accepted,
        },
    );
    if !decision.accepted {
        return Ok(());
    }

    let max_parallel = {
        let state = app.state::<QuickModeState>();
        let s = state.0.lock().unwrap();
        if s.enabled {
            s.max_parallel.max(1)
        } else {
            1
        }
    };

    let data_addr = SocketAddr::new(control_addr.ip(), decision.data_port);
    let jobs: VecDeque<(String, FileMeta)> = paths.into_iter().zip(manifest.files).collect();
    let queue = Arc::new(Mutex::new(jobs));

    let mut handles = Vec::new();
    for _ in 0..max_parallel {
        let queue = queue.clone();
        let app = app.clone();
        handles.push(tokio::spawn(async move {
            loop {
                let next = { queue.lock().await.pop_front() };
                let Some((path, meta)) = next else { break };
                if let Err(e) = send_one_file(&app, transfer_id, data_addr, &path, &meta).await {
                    let _ = app.emit(
                        "transfer-error",
                        TransferErrorDto {
                            transfer_id,
                            file_name: Some(meta.name.clone()),
                            message: e.to_string(),
                        },
                    );
                }
            }
        }));
    }
    for h in handles {
        let _ = h.await;
    }

    let _ = app.emit("transfer-batch-complete", TransferBatchDto { transfer_id });
    Ok(())
}

async fn send_one_file(
    app: &AppHandle,
    transfer_id: Uuid,
    data_addr: SocketAddr,
    path: &str,
    meta: &FileMeta,
) -> std::io::Result<()> {
    let mut stream = TcpStream::connect(data_addr).await.map_err(|e| {
        std::io::Error::new(e.kind(), format!("connecting to {data_addr}: {e}"))
    })?;
    let header = FileHeader {
        file_name: meta.name.clone(),
        file_size: meta.size,
    };
    write_framed(&mut stream, &header).await?;

    let mut file = tokio::fs::File::open(path).await?;
    let mut buf = [0u8; IO_BUF_SIZE];
    let mut sent: u64 = 0;
    let mut last_emit = Instant::now();
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n]).await?;
        sent += n as u64;
        if last_emit.elapsed() >= PROGRESS_INTERVAL || sent >= meta.size {
            let _ = app.emit(
                "transfer-progress",
                ProgressDto {
                    transfer_id,
                    file_name: meta.name.clone(),
                    bytes_done: sent,
                    total_bytes: meta.size,
                },
            );
            last_emit = Instant::now();
        }
    }

    let _ = app.emit(
        "transfer-complete",
        FileDoneDto {
            transfer_id,
            file_name: meta.name.clone(),
        },
    );
    Ok(())
}
