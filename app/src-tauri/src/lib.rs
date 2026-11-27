//! Tauri entry: windows + IPC wiring only. All logic lives in
//! [`commands`] and [`hcflasher_core`].

mod commands;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            commands::spawn_watcher(app.handle().clone());
            Ok(())
        });
    commands::register(builder)
        .run(tauri::generate_context!())
        .expect("error while running HCFlasher");
}
