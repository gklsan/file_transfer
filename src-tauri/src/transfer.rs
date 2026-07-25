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
use tokio::sync::{watch, Mutex};
use uuid::Uuid;

#[cfg(target_os = "android")]
use tauri_plugin_android_fs::{AndroidFsExt, FsUri, PublicGeneralPurposeDir};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
const IO_BUF_SIZE: usize = 1024 * 1024;
const SOCKET_BUF_SIZE: usize = 8 * 1024 * 1024;

/// Disables Nagle's algorithm and widens the kernel send/recv buffers so a
/// single TCP stream can keep more data in flight — this is the difference
/// that matters on WiFi, where RTT is higher than on wired LAN.
fn tune_stream(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let sock = socket2::SockRef::from(stream);
    let _ = sock.set_recv_buffer_size(SOCKET_BUF_SIZE);
    let _ = sock.set_send_buffer_size(SOCKET_BUF_SIZE);
}

// ---- Wire protocol -------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMeta {
    pub name: String,
    pub size: u64,
}

/// A file chosen via `pick_files`/`pick_folder_files`. `id` is opaque to the
/// frontend: on desktop it's a real filesystem path, on Android it's a
/// JSON-encoded `FsUri` (files picked via Storage Access Framework are
/// exposed only as `content://` URIs, which `std`/`tokio` fs calls cannot
/// open directly). `name` is normally just a file name, but when the file
/// came from a picked folder it's a `/`-joined relative path (folder name
/// included) so the receiver can reconstruct the folder structure.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickedFile {
    pub id: String,
    pub name: String,
}

/// Reads the size of a picked file, resolving Android content URIs via the
/// android-fs plugin and falling back to `std`/`tokio` fs elsewhere.
#[cfg_attr(not(target_os = "android"), allow(unused_variables))]
async fn source_len(app: &AppHandle, id: &str) -> std::io::Result<u64> {
    #[cfg(target_os = "android")]
    {
        if let Ok(uri) = FsUri::from_json_str(id) {
            return app
                .android_fs_async()
                .get_len(&uri)
                .await
                .map_err(std::io::Error::from);
        }
    }
    Ok(tokio::fs::metadata(id).await?.len())
}

/// Opens a picked file for reading, resolving Android content URIs via the
/// android-fs plugin and falling back to `tokio::fs` elsewhere.
#[cfg_attr(not(target_os = "android"), allow(unused_variables))]
async fn open_source(app: &AppHandle, id: &str) -> std::io::Result<tokio::fs::File> {
    #[cfg(target_os = "android")]
    {
        if let Ok(uri) = FsUri::from_json_str(id) {
            let std_file = app
                .android_fs_async()
                .open_file_readable(&uri)
                .await
                .map_err(std::io::Error::from)?;
            return Ok(tokio::fs::File::from_std(std_file));
        }
    }
    tokio::fs::File::open(id).await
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

// ---- Outgoing transfer pause/cancel control -------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlState {
    Running,
    Paused,
    Cancelled,
}

/// Pause/cancel signal for one outgoing transfer. Backed by a `watch` channel
/// so the streaming workers observe state changes race-free (a plain flag +
/// `Notify` can drop a wakeup that lands between the flag check and the await).
pub struct TransferControl {
    state: watch::Sender<ControlState>,
}

impl TransferControl {
    fn new() -> Self {
        Self {
            state: watch::channel(ControlState::Running).0,
        }
    }
    fn subscribe(&self) -> watch::Receiver<ControlState> {
        self.state.subscribe()
    }
    fn set(&self, s: ControlState) {
        let _ = self.state.send(s);
    }
    fn is_cancelled(&self) -> bool {
        *self.state.borrow() == ControlState::Cancelled
    }
}

fn rx_cancelled(rx: &watch::Receiver<ControlState>) -> bool {
    *rx.borrow() == ControlState::Cancelled
}

/// Blocks while the transfer is paused, returning as soon as it's resumed or
/// cancelled. Holding here mid-file just leaves the TCP socket idle; the
/// receiver blocks on its read until bytes resume, so no protocol change or
/// partial-file bookkeeping is needed.
async fn wait_while_paused(rx: &mut watch::Receiver<ControlState>) {
    while *rx.borrow() == ControlState::Paused {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

/// Registry of in-flight outgoing transfers, keyed by transfer id, so the
/// pause/resume/cancel commands can reach the right `TransferControl`.
#[derive(Default)]
pub struct TransferControls(pub Mutex<HashMap<Uuid, Arc<TransferControl>>>);

/// Signals a running outgoing transfer to pause. No-op if it already finished.
pub async fn pause(app: &AppHandle, transfer_id: Uuid) {
    if let Some(c) = app.state::<TransferControls>().0.lock().await.get(&transfer_id) {
        c.set(ControlState::Paused);
    }
}

/// Resumes a paused outgoing transfer.
pub async fn resume(app: &AppHandle, transfer_id: Uuid) {
    if let Some(c) = app.state::<TransferControls>().0.lock().await.get(&transfer_id) {
        c.set(ControlState::Running);
    }
}

/// Cancels a running or paused outgoing transfer; its workers stop at the next
/// chunk boundary and drop their connections.
pub async fn cancel(app: &AppHandle, transfer_id: Uuid) {
    if let Some(c) = app.state::<TransferControls>().0.lock().await.get(&transfer_id) {
        c.set(ControlState::Cancelled);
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
        tune_stream(&stream);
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

    let data_listener = match TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], 0))).await {
        Ok(l) => l,
        Err(e) => {
            let decision = TransferDecision {
                transfer_id,
                accepted: false,
                data_port: 0,
            };
            let _ = write_framed(&mut stream, &decision).await;
            return Err(e);
        }
    };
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
        tune_stream(&stream);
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

/// Validates a wire-provided file name (which may be a `/`-joined relative
/// path when the sender picked a folder) and rejects anything that could
/// escape `save_folder` — absolute paths, `..`, or empty paths. Every
/// remaining component is used as-is to reconstruct the sender's folder
/// structure on receive.
fn sanitize_relative_path(raw: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            std::path::Component::Normal(part) => out.push(part),
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

async fn receive_one_file(
    app: &AppHandle,
    transfer_id: Uuid,
    mut stream: TcpStream,
    save_folder: &Path,
) -> std::io::Result<()> {
    let _ = save_folder; // only used on desktop; see below
    let header: FileHeader = read_framed(&mut stream).await?;

    let relative_path = sanitize_relative_path(&header.file_name)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid file name"))?;

    #[cfg(target_os = "android")]
    receive_on_android(app, transfer_id, &mut stream, &header, &relative_path).await?;

    #[cfg(not(target_os = "android"))]
    {
        let dest_path = save_folder.join(&relative_path);
        if let Some(parent) = dest_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut file = tokio::fs::File::create(&dest_path).await?;
        stream_body(app, transfer_id, &mut stream, &mut file, &header).await?;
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

/// Streams the file body from `stream` into `file`, emitting progress events.
/// Shared by desktop (plain file) and Android (MediaStore-backed file) receive paths.
async fn stream_body(
    app: &AppHandle,
    transfer_id: Uuid,
    stream: &mut TcpStream,
    file: &mut tokio::fs::File,
    header: &FileHeader,
) -> std::io::Result<()> {
    // Double-buffer so disk writes overlap network reads: while the current
    // chunk is written to disk, the next is pulled off the socket concurrently.
    let mut cur = vec![0u8; IO_BUF_SIZE];
    let mut next = vec![0u8; IO_BUF_SIZE];
    let mut received: u64 = 0;
    let mut last_emit = Instant::now();
    let mut n = stream.read(&mut cur).await?;
    loop {
        if n == 0 {
            break;
        }
        received += n as u64;
        let done = received >= header.file_size;

        let next_n = if done {
            // Last chunk: don't speculatively read past the file body, or the
            // read would block until the sender drops the connection.
            file.write_all(&cur[..n]).await?;
            0
        } else {
            let (write_res, read_res) =
                tokio::join!(file.write_all(&cur[..n]), stream.read(&mut next));
            write_res?;
            read_res?
        };

        if last_emit.elapsed() >= PROGRESS_INTERVAL || done {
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
        if done {
            break;
        }
        std::mem::swap(&mut cur, &mut next);
        n = next_n;
    }
    Ok(())
}

/// Dispatches an incoming file to the user's chosen SAF directory
/// (`IdentityState::android_save_uri`, set via the `pick_folder` command) if
/// one is set, otherwise falls back to the public Downloads directory —
/// the historical default before folder selection was supported on Android.
#[cfg(target_os = "android")]
async fn receive_on_android(
    app: &AppHandle,
    transfer_id: Uuid,
    stream: &mut TcpStream,
    header: &FileHeader,
    relative_path: &Path,
) -> std::io::Result<()> {
    let custom_dir = {
        let state = app.state::<IdentityState>();
        let guard = state.0.lock().unwrap();
        guard.android_save_uri.clone()
    };

    match custom_dir {
        Some(uri_json) => {
            receive_to_custom_dir(app, transfer_id, stream, header, relative_path, &uri_json).await
        }
        None => receive_to_public_downloads(app, transfer_id, stream, header, relative_path).await,
    }
}

/// Saves an incoming file into a user-picked SAF directory tree, preserving
/// any subfolders from `relative_path`. `create_new_file` creates missing
/// parent directories automatically.
#[cfg(target_os = "android")]
async fn receive_to_custom_dir(
    app: &AppHandle,
    transfer_id: Uuid,
    stream: &mut TcpStream,
    header: &FileHeader,
    relative_path: &Path,
    dir_uri_json: &str,
) -> std::io::Result<()> {
    let afs = app.android_fs_async();
    let dir_uri = FsUri::from_json_str(dir_uri_json).map_err(std::io::Error::from)?;

    let uri = afs
        .create_new_file(&dir_uri, relative_path, None)
        .await
        .map_err(std::io::Error::from)?;

    let std_file = afs
        .open_file_writable(&uri)
        .await
        .map_err(std::io::Error::from)?;
    let mut file = tokio::fs::File::from_std(std_file);

    let result = stream_body(app, transfer_id, stream, &mut file, header).await;
    if result.is_err() {
        let _ = afs.remove_file(&uri).await;
    }
    result
}

/// Saves an incoming file into the device's public Downloads directory via
/// MediaStore, so it shows up in the Files app / Downloads app immediately —
/// unlike the app's private storage, which is invisible to other apps.
/// `relative_path` may include subfolders (e.g. a folder the sender picked);
/// MediaStore creates any missing parent directories under Downloads.
#[cfg(target_os = "android")]
async fn receive_to_public_downloads(
    app: &AppHandle,
    transfer_id: Uuid,
    stream: &mut TcpStream,
    header: &FileHeader,
    relative_path: &Path,
) -> std::io::Result<()> {
    let afs = app.android_fs_async();
    afs.public_storage()
        .request_permission()
        .await
        .map_err(std::io::Error::from)?;

    let uri = afs
        .public_storage()
        .create_new_file_with_pending(None, PublicGeneralPurposeDir::Download, relative_path, None)
        .await
        .map_err(std::io::Error::from)?;

    let std_file = afs
        .open_file_writable(&uri)
        .await
        .map_err(std::io::Error::from)?;
    let mut file = tokio::fs::File::from_std(std_file);

    let result = stream_body(app, transfer_id, stream, &mut file, header).await;
    match &result {
        Ok(()) => {
            let _ = afs.public_storage().set_pending(&uri, false).await;
        }
        Err(_) => {
            let _ = afs.remove_file(&uri).await;
        }
    }
    result
}

// ---- Sending ---------------------------------------------------------------

/// Kicks off a transfer to `peer_id` in the background and returns the
/// transfer id immediately; progress/decision/completion arrive as events.
pub async fn send(
    app: AppHandle,
    peer_id: Uuid,
    picked: Vec<PickedFile>,
) -> std::io::Result<(Uuid, Vec<FileMeta>)> {
    let peer = {
        let table = app.state::<PeerTable>();
        let map = table.0.lock().await;
        map.get(&peer_id)
            .cloned()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "peer not found"))?
    };

    let mut files = Vec::with_capacity(picked.len());
    for f in &picked {
        let size = source_len(&app, &f.id).await?;
        files.push(FileMeta {
            name: f.name.clone(),
            size,
        });
    }
    // Returned to the frontend so the sender's UI knows every file's size up
    // front (before any bytes move) and can show a correct total/percentage —
    // important for large folder sends where files start "queued".
    let files_dto = files.clone();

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
    let source_ids: Vec<String> = picked.into_iter().map(|f| f.id).collect();
    let app_task = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = run_send(app_task.clone(), control_addr, manifest, source_ids).await {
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

    Ok((transfer_id, files_dto))
}

async fn run_send(
    app: AppHandle,
    control_addr: SocketAddr,
    manifest: TransferManifest,
    source_ids: Vec<String>,
) -> std::io::Result<()> {
    let transfer_id = manifest.transfer_id;

    let mut control = TcpStream::connect(control_addr).await.map_err(|e| {
        std::io::Error::new(e.kind(), format!("connecting to {control_addr}: {e}"))
    })?;
    tune_stream(&control);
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
    let jobs: VecDeque<(String, FileMeta)> = source_ids.into_iter().zip(manifest.files).collect();
    let queue = Arc::new(Mutex::new(jobs));

    // Register the pause/cancel handle for the lifetime of the transfer.
    let control = Arc::new(TransferControl::new());
    app.state::<TransferControls>()
        .0
        .lock()
        .await
        .insert(transfer_id, control.clone());

    let mut handles = Vec::new();
    for _ in 0..max_parallel {
        let queue = queue.clone();
        let app = app.clone();
        let control = control.clone();
        handles.push(tokio::spawn(async move {
            let mut rx = control.subscribe();
            loop {
                // Pause between files, and stop pulling new work once cancelled.
                wait_while_paused(&mut rx).await;
                if rx_cancelled(&rx) {
                    break;
                }
                let next = { queue.lock().await.pop_front() };
                let Some((id, meta)) = next else { break };
                if let Err(e) = send_one_file(&app, transfer_id, data_addr, &id, &meta, &mut rx).await
                {
                    // A cancel surfaces as an error here too — don't report it as
                    // a failure, the cancel path emits its own terminal event.
                    if !rx_cancelled(&rx) {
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
            }
        }));
    }
    for h in handles {
        let _ = h.await;
    }

    app.state::<TransferControls>().0.lock().await.remove(&transfer_id);
    if control.is_cancelled() {
        let _ = app.emit("transfer-cancelled", TransferBatchDto { transfer_id });
    } else {
        let _ = app.emit("transfer-batch-complete", TransferBatchDto { transfer_id });
    }
    Ok(())
}

async fn send_one_file(
    app: &AppHandle,
    transfer_id: Uuid,
    data_addr: SocketAddr,
    id: &str,
    meta: &FileMeta,
    control: &mut watch::Receiver<ControlState>,
) -> std::io::Result<()> {
    let mut stream = TcpStream::connect(data_addr).await.map_err(|e| {
        std::io::Error::new(e.kind(), format!("connecting to {data_addr}: {e}"))
    })?;
    tune_stream(&stream);
    let header = FileHeader {
        file_name: meta.name.clone(),
        file_size: meta.size,
    };
    write_framed(&mut stream, &header).await?;

    let mut file = open_source(app, id).await?;
    // Double-buffer so the next disk read overlaps the current socket write.
    let mut cur = vec![0u8; IO_BUF_SIZE];
    let mut next = vec![0u8; IO_BUF_SIZE];
    let mut sent: u64 = 0;
    let mut last_emit = Instant::now();
    let mut n = file.read(&mut cur).await?;
    loop {
        if n == 0 {
            break;
        }
        // Honor pause/cancel at each chunk boundary. Pausing simply stops
        // writing (socket goes idle, receiver waits); cancelling aborts the
        // file by returning early and dropping the connection.
        wait_while_paused(control).await;
        if rx_cancelled(control) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "transfer cancelled",
            ));
        }
        let (write_res, read_res) =
            tokio::join!(stream.write_all(&cur[..n]), file.read(&mut next));
        write_res?;
        let next_n = read_res?;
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
        std::mem::swap(&mut cur, &mut next);
        n = next_n;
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
