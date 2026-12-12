use std::sync::Arc;

use tauri::State;

use crate::sync::engine::{generate_passphrase, SyncEngine, SyncStatus};

/// 拉同步引擎当前状态（最近一次成功 / 失败时间、下次计划、是否在 push/pull 中）。
/// 前端「设备」页面用来展示同步指示器。
#[tauri::command]
pub async fn sync_status(engine: State<'_, Arc<SyncEngine>>) -> Result<SyncStatus, String> {
    Ok(engine.status().await)
}

/// 立刻触发一次 push + pull（用户在「设备」页点"立刻同步"）。
/// 未登录时为 no-op；正常引擎背景循环也会推，本命令只是给用户一个手动钩子。
#[tauri::command]
pub async fn sync_now(engine: State<'_, Arc<SyncEngine>>) -> Result<(), String> {
    engine.sync_now().await.map_err(Into::into)
}

/// Uploads the rows that have failed now, without waiting for their next try:
/// the Retry button on the Devices page.
#[tauri::command]
pub async fn sync_retry_failed(engine: State<'_, Arc<SyncEngine>>) -> Result<(), String> {
    engine.retry_failed().await.map_err(Into::into)
}

/// Pauses or resumes background sync on this device: the cloud in the sidebar.
#[tauri::command]
pub async fn set_sync_paused(
    engine: State<'_, Arc<SyncEngine>>,
    paused: bool,
) -> Result<(), String> {
    engine.set_sync_paused(paused).await.map_err(Into::into)
}

/// 生成一组 140-bit 熵的可读随机同步口令，供前端「开启 / 更换口令」弹窗展示。
#[tauri::command]
pub fn new_sync_passphrase() -> String {
    generate_passphrase()
}

/// 开启本机同步端到端加密，或更换同步口令（仅影响本机云端文件）。
#[tauri::command]
pub async fn enable_sync_encryption(
    engine: State<'_, Arc<SyncEngine>>,
    passphrase: String,
) -> Result<(), String> {
    engine
        .enable_encryption(passphrase)
        .await
        .map_err(Into::into)
}

/// 关闭本机同步端到端加密（清空本机云端密文并重传明文，不影响其他设备）。
#[tauri::command]
pub async fn disable_sync_encryption(engine: State<'_, Arc<SyncEngine>>) -> Result<(), String> {
    engine.disable_encryption().await.map_err(Into::into)
}
