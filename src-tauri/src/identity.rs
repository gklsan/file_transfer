use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    pub device_id: Uuid,
    pub device_name: String,
    pub save_folder: PathBuf,
    /// JSON-encoded `FsUri` of a user-picked SAF directory tree to save
    /// received files into. Android only; `None` means "use the public
    /// Downloads directory" (the historical default). Ignored on desktop,
    /// where `save_folder` is a real, writable path.
    #[serde(default)]
    pub android_save_uri: Option<String>,
    /// Friendly display name for `android_save_uri`, shown in Settings
    /// instead of the raw content URI. Android only.
    #[serde(default)]
    pub android_save_display: Option<String>,
}

pub struct IdentityState(pub Mutex<Identity>);

fn default_device_name() -> String {
    hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Gklsan Wifi Transfer Device".to_string())
}

/// Local testing support: running two instances on the same machine (e.g. via
/// `GKLSAN_WIFI_TRANSFER_PROFILE=b`) needs two independent identities. TCP/UDP ports
/// don't need profile-specific offsets (control/data ports are OS-assigned,
/// and the discovery socket uses SO_REUSEPORT), so only the identity file
/// needs suffixing.
fn identity_file_name() -> String {
    match std::env::var("GKLSAN_WIFI_TRANSFER_PROFILE") {
        Ok(profile) if !profile.is_empty() => format!("identity-{profile}.json"),
        _ => "identity.json".to_string(),
    }
}

fn identity_file(app: &AppHandle) -> PathBuf {
    let dir = app.path().app_data_dir().expect("app data dir");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(identity_file_name())
}

fn default_save_folder(app: &AppHandle) -> PathBuf {
    // Mobile (Android + iOS): save into the app's own sandbox, since there's no
    // freely-writable user Downloads dir. Android further re-routes to a picked
    // SAF folder / public Downloads via MediaStore in `transfer::receive_one_file`.
    if cfg!(any(target_os = "android", target_os = "ios")) {
        return app
            .path()
            .app_data_dir()
            .expect("app data dir")
            .join("received");
    }
    app.path()
        .download_dir()
        .unwrap_or_else(|_| app.path().app_data_dir().expect("app data dir"))
        .join("gklsan_wifi_transfer")
}

pub fn load_or_create(app: &AppHandle) -> Identity {
    let path = identity_file(app);
    if let Ok(bytes) = std::fs::read(&path) {
        if let Ok(identity) = serde_json::from_slice::<Identity>(&bytes) {
            return identity;
        }
    }
    let identity = Identity {
        device_id: Uuid::new_v4(),
        device_name: default_device_name(),
        save_folder: default_save_folder(app),
        android_save_uri: None,
        android_save_display: None,
    };
    save(app, &identity);
    identity
}

pub fn save(app: &AppHandle, identity: &Identity) {
    let path = identity_file(app);
    if let Ok(bytes) = serde_json::to_vec_pretty(identity) {
        let _ = std::fs::write(path, bytes);
    }
}
