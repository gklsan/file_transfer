mod commands;
mod discovery;
mod identity;
mod transfer;

use identity::IdentityState;
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_android_fs::init())
        .invoke_handler(tauri::generate_handler![
            commands::get_identity,
            commands::set_device_name,
            commands::set_save_folder,
            commands::get_quick_mode,
            commands::set_quick_mode,
            commands::get_local_ips,
            commands::list_peers,
            commands::send_files,
            commands::respond_to_transfer,
            commands::pause_transfer,
            commands::resume_transfer,
            commands::cancel_transfer,
            commands::pick_files,
            commands::pick_folder_files,
            commands::pick_folder,
        ])
        .setup(|app| {
            let handle = app.handle().clone();

            let ident = identity::load_or_create(&handle);
            app.manage(IdentityState(std::sync::Mutex::new(ident)));
            app.manage(transfer::QuickModeState::default());
            app.manage(transfer::TransferControls::default());
            app.manage(discovery::PeerTable::default());
            app.manage(transfer::PendingIncoming::default());

            let setup_handle = handle.clone();
            tauri::async_runtime::spawn(async move {
                match transfer::start(setup_handle.clone()).await {
                    Ok(tcp_port) => discovery::spawn(setup_handle, tcp_port),
                    Err(e) => eprintln!("failed to start transfer listener: {e}"),
                }
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
