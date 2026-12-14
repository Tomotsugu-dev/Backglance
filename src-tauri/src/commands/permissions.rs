//! Tauri commands for checking and opening OS permission settings.

/// Returns whether macOS Accessibility permission is granted (always `true` on non-macOS).
#[tauri::command]
pub async fn get_accessibility_permission() -> Result<bool, String> {
    tokio::task::spawn_blocking(crate::permissions::is_accessibility_granted)
        .await
        .map_err(|e| format!("Accessibility check task failed: {e}"))
}

/// Prompts for macOS Accessibility permission if not granted and opens System Settings
/// (no-op returning `Ok(())` on non-macOS).
#[tauri::command]
pub async fn open_accessibility_settings() -> Result<(), String> {
    tokio::task::spawn_blocking(crate::permissions::open_accessibility_settings)
        .await
        .map_err(|e| format!("Failed to run accessibility settings task: {e}"))?
        .map_err(|e| e.to_string())
}
