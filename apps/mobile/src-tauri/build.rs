fn main() {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "connection_status",
            "enroll_viewer",
            "scan_viewer",
            "confirm_viewer",
            "discard_scan",
            "reconnect_viewer",
            "logout_viewer",
            "viewer_devices",
            "viewer_device",
            "viewer_history",
        ]),
    ))
    .expect("unable to prepare LocalHub build");
}
