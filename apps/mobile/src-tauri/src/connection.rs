use localhub_viewer_client::{Failure, Monitor, VerifiedHub};
use serde_json::Value;
use tauri::{State, Wry};
use tauri_plugin_localhub_secure::Secure;
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Default)]
pub struct Connection(Mutex<Option<Monitor>>);

#[tauri::command]
pub async fn connection_status(
    connection: State<'_, Connection>,
    secure: State<'_, Secure<Wry>>,
) -> Result<Option<String>, Failure> {
    let mut monitor = connection.0.lock().await;
    if monitor.is_none()
        && let Some(payload) = secure.load().await.map_err(|_| Failure::Storage)?
    {
        *monitor = Some(Monitor::restore(&payload)?);
    }
    Ok(monitor.as_ref().map(|m| m.origin().to_owned()))
}

#[tauri::command]
pub async fn enroll_viewer(
    connection: State<'_, Connection>,
    secure: State<'_, Secure<Wry>>,
    origin: String,
    ca: Vec<u8>,
    fingerprint: String,
    label: String,
) -> Result<String, Failure> {
    let mut monitor = connection.0.lock().await;
    if monitor.is_some() {
        return Err(Failure::AlreadyPaired);
    }
    if label.trim().is_empty() || label.len() > 80 || label.contains(char::is_control) {
        return Err(Failure::PairingRejected);
    }
    let verified = VerifiedHub::connect(&origin, ca, &fingerprint).await?;
    let code = secure
        .prompt()
        .await
        .map_err(|_| Failure::Storage)?
        .ok_or(Failure::Cancelled)?;
    let paired = verified.pair(&label, &code).await?;
    secure
        .save(&paired.credential_payload()?)
        .await
        .map_err(|_| Failure::Storage)?;
    let origin = paired.origin().to_owned();
    *monitor = Some(paired);
    Ok(origin)
}

#[tauri::command]
pub async fn reconnect_viewer(
    connection: State<'_, Connection>,
    secure: State<'_, Secure<Wry>>,
    origin: String,
) -> Result<String, Failure> {
    let mut monitor = connection.0.lock().await;
    let verified = monitor
        .as_ref()
        .ok_or(Failure::Unauthorized)?
        .relocate(&origin)
        .await?;
    if verified.origin() != monitor.as_ref().ok_or(Failure::Unauthorized)?.origin() {
        secure
            .save(&verified.credential_payload()?)
            .await
            .map_err(|_| Failure::Storage)?;
    }
    let origin = verified.origin().to_owned();
    *monitor = Some(verified);
    Ok(origin)
}

#[tauri::command]
pub async fn logout_viewer(
    connection: State<'_, Connection>,
    secure: State<'_, Secure<Wry>>,
) -> Result<(), Failure> {
    let mut monitor = connection.0.lock().await;
    *monitor = None;
    secure.clear().await.map_err(|_| Failure::Storage)
}

#[tauri::command]
pub async fn viewer_devices(connection: State<'_, Connection>) -> Result<Vec<Value>, Failure> {
    connection
        .0
        .lock()
        .await
        .as_ref()
        .ok_or(Failure::Unauthorized)?
        .devices()
        .await
}

#[tauri::command]
pub async fn viewer_device(connection: State<'_, Connection>, id: Uuid) -> Result<Value, Failure> {
    connection
        .0
        .lock()
        .await
        .as_ref()
        .ok_or(Failure::Unauthorized)?
        .device(id)
        .await
}

#[tauri::command]
pub async fn viewer_history(
    connection: State<'_, Connection>,
    id: Uuid,
) -> Result<Vec<Value>, Failure> {
    connection
        .0
        .lock()
        .await
        .as_ref()
        .ok_or(Failure::Unauthorized)?
        .history(id)
        .await
}
