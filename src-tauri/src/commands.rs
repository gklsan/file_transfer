use crate::discovery::{PeerInfo, PeerTable};
use crate::identity::IdentityState;
use crate::transfer::{self, PickedFile, QuickModeState};
use serde::Serialize;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};
#[cfg(not(target_os = "android"))]
use tauri_plugin_dialog::DialogExt;
use uuid::Uuid;

#[cfg(target_os = "android")]
use tauri_plugin_android_fs::{AndroidFsExt, Entry};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityDto {
    pub device_id: String,
    pub device_name: String,
    pub save_folder: String,
    pub is_android: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickModeDto {
    pub enabled: bool,
    pub max_parallel: u32,
}

#[tauri::command]
pub fn get_identity(app: AppHandle) -> IdentityDto {
    let state = app.state::<IdentityState>();
    let id = state.0.lock().unwrap();
    // On Android, received files go to `id.android_save_uri` if the user
    // picked a folder (see transfer::receive_one_file), otherwise to the
    // public Downloads directory via MediaStore. `id.save_folder` is a real
    // filesystem path and is only meaningful on desktop.
    let save_folder = if cfg!(target_os = "android") {
        id.android_save_display.clone().unwrap_or_else(|| "Downloads".to_string())
    } else if cfg!(target_os = "ios") {
        "App storage".to_string()
    } else {
        id.save_folder.display().to_string()
    };
    IdentityDto {
        device_id: id.device_id.to_string(),
        device_name: id.device_name.clone(),
        save_folder,
        // True on any mobile OS; the frontend uses it to hide the desktop-only
        // folder picker and save-path UI (iOS behaves like Android here).
        is_android: cfg!(any(target_os = "android", target_os = "ios")),
    }
}

#[tauri::command]
pub fn set_device_name(app: AppHandle, name: String) -> Result<(), String> {
    let state = app.state::<IdentityState>();
    let mut id = state.0.lock().unwrap();
    id.device_name = name;
    crate::identity::save(&app, &id);
    Ok(())
}

#[tauri::command]
pub fn set_save_folder(app: AppHandle, path: String) -> Result<(), String> {
    let state = app.state::<IdentityState>();
    let mut id = state.0.lock().unwrap();
    id.save_folder = PathBuf::from(path);
    crate::identity::save(&app, &id);
    Ok(())
}

#[tauri::command]
pub fn get_quick_mode(app: AppHandle) -> QuickModeDto {
    let state = app.state::<QuickModeState>();
    let s = state.0.lock().unwrap();
    QuickModeDto {
        enabled: s.enabled,
        max_parallel: s.max_parallel,
    }
}

#[tauri::command]
pub fn set_quick_mode(app: AppHandle, enabled: bool, max_parallel: u32) -> Result<(), String> {
    let state = app.state::<QuickModeState>();
    let mut s = state.0.lock().unwrap();
    s.enabled = enabled;
    s.max_parallel = max_parallel.max(1);
    Ok(())
}

/// Non-loopback IPv4 addresses of this device, so the user can confirm which
/// LAN they're discoverable on (useful with multiple interfaces, e.g. WiFi + hotspot).
#[tauri::command]
pub fn get_local_ips() -> Vec<String> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|iface| !iface.is_loopback())
        .filter_map(|iface| match iface.addr {
            if_addrs::IfAddr::V4(v4) => Some(v4.ip.to_string()),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect()
}

#[tauri::command]
pub async fn list_peers(app: AppHandle) -> Vec<PeerInfo> {
    let table = app.state::<PeerTable>();
    let map = table.0.lock().await;
    map.values().cloned().collect()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendStartedDto {
    pub transfer_id: String,
    pub files: Vec<transfer::FileMeta>,
}

#[tauri::command]
pub async fn send_files(
    app: AppHandle,
    peer_id: String,
    files: Vec<PickedFile>,
) -> Result<SendStartedDto, String> {
    let peer_uuid = Uuid::parse_str(&peer_id).map_err(|e| e.to_string())?;
    let (transfer_id, metas) = transfer::send(app, peer_uuid, files)
        .await
        .map_err(|e| e.to_string())?;
    Ok(SendStartedDto {
        transfer_id: transfer_id.to_string(),
        files: metas,
    })
}

#[tauri::command]
pub async fn respond_to_transfer(app: AppHandle, transfer_id: String, accept: bool) -> Result<(), String> {
    let id = Uuid::parse_str(&transfer_id).map_err(|e| e.to_string())?;
    transfer::respond(app, id, accept).await.map_err(|e| e.to_string())
}

/// Pause / resume / cancel an outgoing transfer the user is sending. No-ops if
/// the transfer already finished.
#[tauri::command]
pub async fn pause_transfer(app: AppHandle, transfer_id: String) -> Result<(), String> {
    let id = Uuid::parse_str(&transfer_id).map_err(|e| e.to_string())?;
    transfer::pause(&app, id).await;
    Ok(())
}

#[tauri::command]
pub async fn resume_transfer(app: AppHandle, transfer_id: String) -> Result<(), String> {
    let id = Uuid::parse_str(&transfer_id).map_err(|e| e.to_string())?;
    transfer::resume(&app, id).await;
    Ok(())
}

#[tauri::command]
pub async fn cancel_transfer(app: AppHandle, transfer_id: String) -> Result<(), String> {
    let id = Uuid::parse_str(&transfer_id).map_err(|e| e.to_string())?;
    transfer::cancel(&app, id).await;
    Ok(())
}

/// Wraps the native file picker as a plain command so the bundler-less
/// vanilla frontend doesn't need to load `@tauri-apps/plugin-dialog`'s JS.
///
/// On Android the dialog plugin's file picker returns `content://` URIs,
/// which the transfer/save-picker plugins can't open as filesystem paths.
/// We instead use `tauri-plugin-android-fs`'s picker there, which resolves
/// the URI into a real, openable file descriptor.
#[tauri::command]
pub async fn pick_files(app: AppHandle) -> Vec<PickedFile> {
    #[cfg(target_os = "android")]
    {
        let afs = app.android_fs_async();
        let Ok(uris) = afs.picker().pick_files(None, &["*/*"], false).await else {
            return Vec::new();
        };
        let mut files = Vec::with_capacity(uris.len());
        for uri in uris {
            let name = afs.get_name_or_last_path_segment(&uri).await;
            let Ok(id) = uri.to_json_string() else { continue };
            files.push(PickedFile { id, name });
        }
        files
    }
    #[cfg(not(target_os = "android"))]
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.dialog().file().pick_files(move |result| {
            let _ = tx.send(result);
        });
        match rx.await {
            Ok(Some(paths)) => paths
                .into_iter()
                .map(|p| {
                    let id = p.to_string();
                    let name = std::path::Path::new(&id)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&id)
                        .to_string();
                    PickedFile { id, name }
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Lets the user pick a whole folder to send, recursively collecting every
/// file inside it. Each resulting `PickedFile.name` is a `/`-joined path
/// relative to (and including) the picked folder's own name, e.g.
/// `"Photos/vacation/img1.jpg"`, so the receiver can rebuild the folder
/// structure (see `transfer::sanitize_relative_path`).
///
/// On Android this uses the Storage Access Framework's document-tree picker
/// (`Picker::pick_dir`) and its recursive `read_dir`, since the dialog
/// plugin's folder picker isn't available on mobile. On desktop it reuses
/// the dialog plugin's folder picker and walks the real filesystem.
#[tauri::command]
#[cfg_attr(target_os = "ios", allow(unused_variables))]
pub async fn pick_folder_files(app: AppHandle) -> Vec<PickedFile> {
    #[cfg(target_os = "android")]
    {
        let afs = app.android_fs_async();
        let Ok(Some(root_uri)) = afs.picker().pick_dir(None, false).await else {
            return Vec::new();
        };
        let root_name = afs.get_name_or_last_path_segment(&root_uri).await;

        let mut files = Vec::new();
        let mut stack = vec![(root_uri, root_name)];
        while let Some((dir_uri, prefix)) = stack.pop() {
            let Ok(entries) = afs.read_dir(&dir_uri).await else { continue };
            for entry in entries {
                match entry {
                    Entry::Dir { uri, name, .. } => {
                        stack.push((uri, format!("{prefix}/{name}")));
                    }
                    Entry::File { uri, name, .. } => {
                        let Ok(id) = uri.to_json_string() else { continue };
                        files.push(PickedFile {
                            id,
                            name: format!("{prefix}/{name}"),
                        });
                    }
                }
            }
        }
        files
    }
    // iOS is mobile like Android but has no SAF-equivalent folder picker in the
    // dialog plugin, so recursive folder-send isn't wired up there yet; users
    // send individual files via `pick_files` instead.
    #[cfg(target_os = "ios")]
    {
        Vec::new()
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.dialog()
            .file()
            .pick_folder(move |result: Option<tauri_plugin_dialog::FilePath>| {
                let _ = tx.send(result);
            });
        let Ok(Some(folder)) = rx.await else { return Vec::new() };
        let Some(root) = folder.as_path() else { return Vec::new() };
        let root_name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.to_string_lossy().into_owned());

        let mut files = Vec::new();
        let mut stack = vec![(root.to_path_buf(), root_name)];
        while let Some((dir, prefix)) = stack.pop() {
            let Ok(mut rd) = tokio::fs::read_dir(&dir).await else { continue };
            while let Ok(Some(entry)) = rd.next_entry().await {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                let rel = format!("{prefix}/{name}");
                let Ok(file_type) = entry.file_type().await else { continue };
                if file_type.is_dir() {
                    stack.push((path, rel));
                } else if file_type.is_file() {
                    files.push(PickedFile {
                        id: path.to_string_lossy().into_owned(),
                        name: rel,
                    });
                }
            }
        }
        files
    }
}

/// Lets the user choose where received files are saved.
///
/// On Android this opens the Storage Access Framework's document-tree picker
/// (there is no plain filesystem folder picker on mobile), persists access
/// to it so it survives app restarts, and stores it directly on
/// `IdentityState` (see `transfer::receive_one_file`) since the returned URI
/// is opaque and can't be treated as a `PathBuf` the way `set_save_folder`
/// expects. The returned string is only a friendly display name for the
/// Settings UI — the frontend should not pass it back to `set_save_folder`.
///
/// On desktop this is a real folder picker; the frontend is expected to
/// follow up with `set_save_folder` using the returned path.
#[tauri::command]
#[cfg_attr(target_os = "ios", allow(unused_variables))]
pub async fn pick_folder(app: AppHandle) -> Option<String> {
    #[cfg(target_os = "android")]
    {
        let afs = app.android_fs_async();
        let uri = afs.picker().pick_dir(None, false).await.ok().flatten()?;
        let _ = afs.picker().persist_uri_permission(&uri).await;
        let display = afs.get_name_or_last_path_segment(&uri).await;
        let uri_json = uri.to_json_string().ok()?;

        let state = app.state::<IdentityState>();
        let mut ident = state.0.lock().unwrap();
        ident.android_save_uri = Some(uri_json);
        ident.android_save_display = Some(display.clone());
        crate::identity::save(&app, &ident);

        Some(display)
    }
    // iOS saves into the app's own sandbox (like Android's `received/` dir);
    // there's no user-facing folder picker, so there is nothing to choose.
    #[cfg(target_os = "ios")]
    {
        None
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.dialog()
            .file()
            .pick_folder(move |result: Option<tauri_plugin_dialog::FilePath>| {
                let _ = tx.send(result);
            });
        rx.await.ok().flatten().map(|p| p.to_string())
    }
}
