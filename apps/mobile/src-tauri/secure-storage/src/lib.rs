//! Rust-only access to the Android code prompt and Keystore.
use serde::Deserialize;
use tauri::{
    Manager, Runtime, Webview,
    plugin::{Builder, PluginHandle, TauriPlugin},
};

pub struct Secure<R: Runtime>(PluginHandle<R>);

#[derive(Deserialize)]
struct Code {
    code: Option<String>,
}
#[derive(Deserialize)]
struct Payload {
    payload: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Scan {
    Captured { text: String },
    Cancelled,
    Denied,
    TimedOut,
    Unavailable,
    Invalid,
}

impl<R: Runtime> Secure<R> {
    pub async fn scan_pairing(
        &self,
        webview: &Webview<R>,
    ) -> Result<Scan, tauri::plugin::mobile::PluginInvokeError> {
        self.0
            .run_mobile_plugin_with_webview_async(webview, "scanPairing", ())
            .await
    }

    pub async fn prompt(&self) -> Result<Option<String>, tauri::plugin::mobile::PluginInvokeError> {
        let result: Code = self.0.run_mobile_plugin_async("promptCode", ()).await?;
        Ok(result.code)
    }

    pub async fn load(&self) -> Result<Option<String>, tauri::plugin::mobile::PluginInvokeError> {
        let result: Payload = self.0.run_mobile_plugin_async("loadCredential", ()).await?;
        Ok(result.payload)
    }

    pub async fn save(
        &self,
        payload: &str,
    ) -> Result<(), tauri::plugin::mobile::PluginInvokeError> {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            payload: &'a str,
        }
        self.0
            .run_mobile_plugin_async("saveCredential", Args { payload })
            .await
    }

    pub async fn clear(&self) -> Result<(), tauri::plugin::mobile::PluginInvokeError> {
        self.0.run_mobile_plugin_async("clearCredential", ()).await
    }
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("localhub-secure")
        .setup(|app, api| {
            let plugin = api.register_android_plugin("io.localhub.secure", "SecurePlugin")?;
            app.manage(Secure(plugin));
            Ok(())
        })
        .build()
}
