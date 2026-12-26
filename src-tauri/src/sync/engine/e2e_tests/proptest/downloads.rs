//! 一台设备下载过什么，有没有把没变过的文件下载第二次。
//!
//! 变没变看清单里的推送次数：次数一样，就是同一份文件。

use std::collections::BTreeMap;

/// 文件路径 → 推送次数，照清单里的写法。
type PushCounts = BTreeMap<String, u64>;

#[derive(Default)]
pub(super) struct Downloads {
    /// 别的设备的清单，最近一次下载到的那一版：设备 id → 里面的文件。
    manifests: BTreeMap<String, PushCounts>,
    /// 下载过的数据文件：带设备 id 的路径 → 当时是第几次推送。
    files: PushCounts,
    repeated: Vec<String>,
}

impl Downloads {
    pub(super) fn repeated(&self) -> &[String] {
        &self.repeated
    }

    /// 记下一次成功的下载。
    pub(super) fn note(&mut self, path: &str, body: &[u8]) {
        if let Some(owner) = path
            .strip_prefix("manifest.")
            .and_then(|rest| rest.strip_suffix(".json"))
        {
            let manifest: serde_json::Value = serde_json::from_slice(body).unwrap();
            let files = serde_json::from_value(manifest["files"].clone()).unwrap();
            self.manifests.insert(owner.to_string(), files);
            return;
        }
        // 根目录下还有自己没传完的清单（`.tmp-`），不是别的设备的文件
        let Some((owner, file)) = path.split_once('/') else {
            return;
        };
        let push_count = self.manifests[owner][file];
        if self.files.insert(path.to_string(), push_count) == Some(push_count) {
            self.repeated
                .push(format!("{path}（第 {push_count} 次推送）"));
        }
    }
}
