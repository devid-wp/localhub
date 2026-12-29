use localhub_viewer_client::{Failure, Monitor, ScannedPairing, VerifiedHub};
use serde_json::Value;
use tauri::{State, Webview, Wry};
use tauri_plugin_localhub_secure::{Scan, Secure};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Default)]
pub struct Connection(Mutex<Session>);

#[derive(Default)]
struct Session {
    monitor: Option<Monitor>,
    scanned: Option<ScannedPairing>,
}

impl Session {
    async fn save(&mut self, secure: &Secure<Wry>, monitor: Monitor) -> Result<String, Failure> {
        secure
            .save(&monitor.credential_payload()?)
            .await
            .map_err(|_| Failure::Storage)?;
        let origin = monitor.origin().to_owned();
        self.monitor = Some(monitor);
        Ok(origin)
    }
}

#[derive(serde::Serialize)]
pub struct Confirmation {
    origin: String,
    fingerprint: String,
}

#[tauri::command]
pub async fn scan_viewer(
    connection: State<'_, Connection>,
    secure: State<'_, Secure<Wry>>,
    webview: Webview<Wry>,
) -> Result<Confirmation, Failure> {
    let mut session = connection.0.lock().await;
    if session.monitor.is_some() {
        return Err(Failure::AlreadyPaired);
    }
    session.scanned = None;
    let text = match secure
        .scan_pairing(&webview)
        .await
        .map_err(|_| Failure::CameraUnavailable)?
    {
        Scan::Captured { text } => text,
        Scan::Denied => return Err(Failure::CameraDenied),
        Scan::Unavailable => return Err(Failure::CameraUnavailable),
        Scan::Invalid => return Err(Failure::InvalidQr),
        Scan::TimedOut => return Err(Failure::ScanTimedOut),
        Scan::Cancelled => return Err(Failure::Cancelled),
    };
    let scanned = ScannedPairing::parse(&text)?;
    let summary = Confirmation {
        origin: scanned.origin().into(),
        fingerprint: scanned.fingerprint(),
    };
    session.scanned = Some(scanned);
    Ok(summary)
}

#[tauri::command]
pub async fn confirm_viewer(
    connection: State<'_, Connection>,
    secure: State<'_, Secure<Wry>>,
) -> Result<String, Failure> {
    let mut session = connection.0.lock().await;
    if session.monitor.is_some() {
        return Err(Failure::AlreadyPaired);
    }
    let scanned = session.scanned.take().ok_or(Failure::InvalidQr)?;
    let paired = scanned.enroll("Android phone").await?;
    session.save(&secure, paired).await
}

#[tauri::command]
pub async fn discard_scan(connection: State<'_, Connection>) -> Result<(), Failure> {
    connection.0.lock().await.scanned = None;
    Ok(())
}

#[tauri::command]
pub async fn connection_status(
    connection: State<'_, Connection>,
    secure: State<'_, Secure<Wry>>,
) -> Result<Option<String>, Failure> {
    let mut session = connection.0.lock().await;
    if session.monitor.is_none()
        && let Some(payload) = secure.load().await.map_err(|_| Failure::Storage)?
    {
        session.monitor = Some(Monitor::restore(&payload)?);
    }
    Ok(session.monitor.as_ref().map(|m| m.origin().to_owned()))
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
    let mut session = connection.0.lock().await;
    if session.monitor.is_some() {
        return Err(Failure::AlreadyPaired);
    }
    if label.trim().is_empty() || label.len() > 80 || label.contains(char::is_control) {
        return Err(Failure::PairingRejected);
    }
    session.scanned = None;
    let verified = VerifiedHub::connect(&origin, ca, &fingerprint).await?;
    let code = secure
        .prompt()
        .await
        .map_err(|_| Failure::Storage)?
        .ok_or(Failure::Cancelled)?;
    let paired = verified.pair(&label, &code).await?;
    session.save(&secure, paired).await
}

#[tauri::command]
pub async fn reconnect_viewer(
    connection: State<'_, Connection>,
    secure: State<'_, Secure<Wry>>,
    origin: String,
) -> Result<String, Failure> {
    let mut session = connection.0.lock().await;
    let current = session.monitor.as_ref().ok_or(Failure::Unauthorized)?;
    let verified = current.relocate(&origin).await?;
    if verified.origin() != current.origin() {
        return session.save(&secure, verified).await;
    }
    let origin = verified.origin().to_owned();
    session.monitor = Some(verified);
    Ok(origin)
}

#[tauri::command]
pub async fn logout_viewer(
    connection: State<'_, Connection>,
    secure: State<'_, Secure<Wry>>,
) -> Result<(), Failure> {
    let mut session = connection.0.lock().await;
    *session = Session::default();
    secure.clear().await.map_err(|_| Failure::Storage)
}

#[tauri::command]
pub async fn viewer_devices(connection: State<'_, Connection>) -> Result<Vec<Value>, Failure> {
    connection
        .0
        .lock()
        .await
        .monitor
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
        .monitor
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
        .monitor
        .as_ref()
        .ok_or(Failure::Unauthorized)?
        .history(id)
        .await
}

mod clipboard {
    use super::{Connection, State, Webview, Wry};
    use localhub_core::{
        clipboard::{Peer, State as Inbox},
        clipboard_client::{Failure, Preview},
    };
    use tauri_plugin_localhub_secure::{Clipboard, ClipboardOperation, Secure};
    use uuid::Uuid;

    async fn native(
        secure: &Secure<Wry>,
        webview: &Webview<Wry>,
        operation: ClipboardOperation<'_>,
    ) -> Result<Option<String>, Failure> {
        match secure
            .clipboard(webview, operation)
            .await
            .map_err(|_| Failure::LocalClipboard)?
        {
            Clipboard::Ready => Ok(None),
            Clipboard::Captured { text } => Ok(Some(text)),
            Clipboard::Foreground => Err(Failure::Foreground),
            Clipboard::Unavailable => Err(Failure::LocalClipboard),
            Clipboard::Size => Err(Failure::TextSize),
        }
    }

    #[tauri::command]
    pub async fn clipboard_state(connection: State<'_, Connection>) -> Result<Inbox, Failure> {
        let session = connection.0.lock().await;
        let clipboard = session
            .monitor
            .as_ref()
            .ok_or(Failure::Unauthorized)?
            .clipboard();
        let mut state = clipboard.state().await?;
        state.send_window = None;
        Ok(state)
    }

    #[tauri::command]
    pub async fn clipboard_send(
        connection: State<'_, Connection>,
        secure: State<'_, Secure<Wry>>,
        webview: Webview<Wry>,
        to: Peer,
    ) -> Result<(), Failure> {
        let session = connection.0.lock().await;
        let clipboard = session
            .monitor
            .as_ref()
            .ok_or(Failure::Unauthorized)?
            .clipboard();
        let state = clipboard.state().await?;
        let window = state.window_for(to)?;
        let text = native(&secure, &webview, ClipboardOperation::Read)
            .await?
            .ok_or(Failure::LocalClipboard)?;
        clipboard.send(to, window, text).await?;
        Ok(())
    }

    #[tauri::command]
    pub async fn clipboard_preview(
        connection: State<'_, Connection>,
        id: Uuid,
    ) -> Result<Preview, Failure> {
        let session = connection.0.lock().await;
        session
            .monitor
            .as_ref()
            .ok_or(Failure::Unauthorized)?
            .clipboard()
            .preview(id)
            .await
    }

    #[tauri::command]
    pub async fn clipboard_accept(
        connection: State<'_, Connection>,
        secure: State<'_, Secure<Wry>>,
        webview: Webview<Wry>,
        id: Uuid,
    ) -> Result<(), Failure> {
        let session = connection.0.lock().await;
        let clipboard = session
            .monitor
            .as_ref()
            .ok_or(Failure::Unauthorized)?
            .clipboard();
        native(&secure, &webview, ClipboardOperation::Ready).await?;
        let text = clipboard.accept(id).await?;
        native(&secure, &webview, ClipboardOperation::Write(&text)).await?;
        Ok(())
    }

    #[tauri::command]
    pub async fn clipboard_dismiss(
        connection: State<'_, Connection>,
        id: Uuid,
    ) -> Result<(), Failure> {
        let session = connection.0.lock().await;
        session
            .monitor
            .as_ref()
            .ok_or(Failure::Unauthorized)?
            .clipboard()
            .dismiss(id)
            .await
    }
}
pub use clipboard::*;
