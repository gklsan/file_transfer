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
use tauri_plugin_android_fs::AndroidFsExt;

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
    // On Android, received files are saved to the public Downloads directory
    // via MediaStore (see transfer::receive_to_public_downloads), not to
    // `id.save_folder` (which is only used to size a now-unused private dir).
    let save_folder = if cfg!(target_os = "android") {
        "Downloads".to_string()
    } else {
        id.save_folder.display().to_string()
    };
    IdentityDto {
        device_id: id.device_id.to_string(),
        device_name: id.device_name.clone(),
        save_folder,
        is_android: cfg!(target_os = "android"),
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

#[tauri::command]
pub async fn send_files(app: AppHandle, peer_id: String, files: Vec<PickedFile>) -> Result<String, String> {
    let peer_uuid = Uuid::parse_str(&peer_id).map_err(|e| e.to_string())?;
    let transfer_id = transfer::send(app, peer_uuid, files)
        .await
        .map_err(|e| e.to_string())?;
    Ok(transfer_id.to_string())
}

#[tauri::command]
pub async fn respond_to_transfer(app: AppHandle, transfer_id: String, accept: bool) -> Result<(), String> {
    let id = Uuid::parse_str(&transfer_id).map_err(|e| e.to_string())?;
    transfer::respond(app, id, accept).await.map_err(|e| e.to_string())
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

/// Android has no native folder picker (would need Storage Access
/// Framework's document-tree flow, which the dialog plugin doesn't expose on
/// mobile); Android instead always saves to app-scoped storage, chosen
/// automatically in `identity::default_save_folder`. Desktop gets a real
/// folder picker.
#[cfg(not(mobile))]
#[tauri::command]
pub async fn pick_folder(app: AppHandle) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .pick_folder(move |result: Option<tauri_plugin_dialog::FilePath>| {
            let _ = tx.send(result);
        });
    rx.await.ok().flatten().map(|p| p.to_string())
}

#[cfg(mobile)]
#[tauri::command]
pub async fn pick_folder(_app: AppHandle) -> Option<String> {
    None
}
