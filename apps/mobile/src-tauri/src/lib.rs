#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(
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
        )
        .run(tauri::generate_context!())
        .expect("unable to run LocalHub");
}
