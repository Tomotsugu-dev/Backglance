use crate::error::Result;
use crate::repo::sync::sync_versions;
use crate::storage::DbPool;
use crate::sync::payload::VersionPayload;

/// 处理 `device.<owner>.version.json`：记下那台设备的同步版本和 app 版本（ADR-0024）。
/// 解析不了就跳过，不让拉取卡在它前面。
pub(super) async fn merge(pool: &DbPool, owner_device_id: &str, body: &[u8]) -> Result<()> {
    match serde_json::from_slice::<VersionPayload>(body) {
        Ok(version) => sync_versions::save(pool, owner_device_id, version).await,
        Err(e) => {
            log::warn!("version file of device {owner_device_id}: does not parse: {e}");
            Ok(())
        }
    }
}
