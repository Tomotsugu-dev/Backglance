//! 可能发生的事，和怎么随机生成。

use proptest::prelude::*;

use super::DEVICE_IDS;
use crate::sync::cloud::webdav::Answer;

/// 一步。`device` 是 [`DEVICE_IDS`] 的下标。
#[derive(Debug, Clone)]
pub(super) enum Step {
    /// 记一条 `days_ago` 天前的活动。
    Record { device: usize, days_ago: i64 },
    /// 开始一轮同步，停在第一个请求。上一轮还没结束就什么都不做。
    StartSync { device: usize },
    /// 接着同步：先正常回答 `requests` 个请求，再下一个按 `then` 回答。
    Continue {
        device: usize,
        requests: usize,
        then: Answer,
    },
    /// 退出再打开 app。同步到一半的话，就断在那里。
    Restart { device: usize },
    /// 按住或放开服务器的时钟：按住时，上传的文件都在同一秒。
    HoldClock(bool),
    /// 用户在网页上删掉整个同步文件夹。
    DeleteFolder,
    /// 用户在网页上只删掉这台设备的清单。
    DeleteManifest { device: usize },
}

/// 随机的一步。`=>` 前面的数字越大，这一种出现得越多。
pub(super) fn any_step() -> impl Strategy<Value = Step> {
    let device = 0..DEVICE_IDS.len();
    let answer = prop_oneof![
        4 => Just(Answer::Normal),
        1 => Just(Answer::Refuse(500)),
        1 => Just(Answer::Refuse(503)),
        1 => Just(Answer::LoseReply),
    ];
    prop_oneof![
        3 => (device.clone(), 0..5i64)
            .prop_map(|(device, days_ago)| Step::Record { device, days_ago }),
        4 => device.clone().prop_map(|device| Step::StartSync { device }),
        8 => (device.clone(), 0..25usize, answer)
            .prop_map(|(device, requests, then)| Step::Continue { device, requests, then }),
        1 => device.clone().prop_map(|device| Step::Restart { device }),
        1 => any::<bool>().prop_map(Step::HoldClock),
        1 => Just(Step::DeleteFolder),
        1 => device.prop_map(|device| Step::DeleteManifest { device }),
    ]
}
