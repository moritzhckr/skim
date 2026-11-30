//! Fork: pop-out reader. Double-clicking a row in the list opens the thread in
//! its own window (`read-<threadId>`), the same way compose windows work.

use crate::error::{Result, SkimError};
use tauri::{AppHandle, Manager};

#[tauri::command]
pub async fn fork_open_read_window(app: AppHandle, folder_id: i64, thread_id: i64) -> Result<()> {
    let label = format!("read-{thread_id}");
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.set_focus();
        return Ok(());
    }
    tauri::WebviewWindowBuilder::new(
        &app,
        label,
        tauri::WebviewUrl::App(format!("index.html#/read/{folder_id}/{thread_id}").into()),
    )
    .title("Skim")
    .inner_size(860.0, 760.0)
    .min_inner_size(480.0, 360.0)
    .decorations(false)
    .center()
    .build()
    .map_err(|e| SkimError::other("window", e.to_string()))?;
    Ok(())
}
