use std::sync::Arc;

use tauri::State;

use crate::sync::encryption::generate_passphrase;
use crate::sync::engine::{EnableSource, SyncEngine, SyncStatus};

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

/// 生成一组 140-bit 熵的可读随机同步口令，供前端「开启 / 重置加密」弹窗展示。
#[tauri::command]
pub fn new_sync_passphrase() -> String {
    generate_passphrase()
}

/// 开启、重置或异常恢复后重新开启同步端到端加密。
/// `passphrase = Some(p)` 使用新口令；`None` 沿用本机原密钥（异常停止后重新开启用）。
#[tauri::command]
pub async fn enable_sync_encryption(
    engine: State<'_, Arc<SyncEngine>>,
    passphrase: Option<String>,
) -> Result<(), String> {
    let source = match passphrase {
        Some(p) => EnableSource::NewPassphrase(p),
        None => EnableSource::ReuseLocalKey,
    };
    engine.enable_encryption(source).await.map_err(Into::into)
}

/// 发起关闭端到端加密（清空云端密文并切回明文同步）。
#[tauri::command]
pub async fn disable_sync_encryption(engine: State<'_, Arc<SyncEngine>>) -> Result<(), String> {
    engine.disable_encryption().await.map_err(Into::into)
}

/// 在等待态输入口令解锁，校验通过后恢复加密同步。
#[tauri::command]
pub async fn unlock_sync_encryption(
    engine: State<'_, Arc<SyncEngine>>,
    passphrase: String,
) -> Result<(), String> {
    engine
        .unlock_encryption(passphrase)
        .await
        .map_err(Into::into)
}

/// 异常熔断停止后，用户明确选择仅在本机切回明文同步。
#[tauri::command]
pub async fn disable_sync_encryption_locally(
    engine: State<'_, Arc<SyncEngine>>,
) -> Result<(), String> {
    engine
        .disable_encryption_locally()
        .await
        .map_err(Into::into)
}
