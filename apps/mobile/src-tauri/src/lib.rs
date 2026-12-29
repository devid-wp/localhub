#[cfg(target_os = "android")]
mod connection;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default().plugin(
        tauri::plugin::Builder::<tauri::Wry>::new("localhub-navigation")
            .on_navigation(|_, url| {
                matches!(
                    (url.scheme(), url.host_str()),
                    ("tauri", Some("localhost")) | ("https", Some("tauri.localhost"))
                ) && url.port().is_none()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
            .build(),
    );
    #[cfg(target_os = "android")]
    let builder = builder
        .plugin(tauri_plugin_localhub_secure::init())
        .manage(connection::Connection::default())
        .invoke_handler(tauri::generate_handler![
            connection::connection_status,
            connection::enroll_viewer,
            connection::scan_viewer,
            connection::confirm_viewer,
            connection::discard_scan,
            connection::reconnect_viewer,
            connection::logout_viewer,
            connection::viewer_devices,
            connection::viewer_device,
            connection::viewer_history,
            connection::clipboard_state,
            connection::clipboard_send,
            connection::clipboard_preview,
            connection::clipboard_accept,
            connection::clipboard_dismiss,
        ]);
    builder
        .run(tauri::generate_context!())
        .expect("unable to run LocalHub");
}
