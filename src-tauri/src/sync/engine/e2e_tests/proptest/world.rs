//! 三台设备和一台 WebDAV 服务器：照步骤跑，恢复正常，再检查。

use std::sync::Arc;

use super::device::Device;
use super::step::Step;
use super::DEVICE_IDS;
use crate::sync::cloud::webdav::{Answer, Call, FakeDav};

pub(super) struct Outcome {
    /// 所有设备发过的请求，按先后。
    pub(super) requests: Vec<Call>,
    /// 哪里不对，一条一句；都对就是空的。
    pub(super) problems: Vec<String>,
}

pub(super) fn run(steps: &[Step]) -> Outcome {
    // 时间暂停：两次上传清单之间那一秒不用真的等
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut world = World::new().await;
        for step in steps {
            world.take(step).await;
        }
        world.recover().await;
        Outcome {
            requests: world.dav.calls().await,
            problems: world.problems().await,
        }
    })
}

struct World {
    dav: Arc<FakeDav>,
    devices: Vec<Device>,
}

impl World {
    async fn new() -> Self {
        let dav = Arc::new(FakeDav::new());
        let mut devices = Vec::new();
        for id in DEVICE_IDS {
            devices.push(Device::new(id, dav.clone()).await);
        }
        dav.hold_requests();
        Self { dav, devices }
    }

    async fn take(&mut self, step: &Step) {
        match *step {
            Step::Record { device, days_ago } => self.devices[device].record(days_ago).await,
            Step::StartSync { device } => self.devices[device].start_sync().await,
            Step::Continue {
                device,
                requests,
                then,
            } => {
                for _ in 0..requests {
                    self.devices[device].answer(Answer::Normal).await;
                }
                self.devices[device].answer(then).await;
            }
            Step::Restart { device } => self.devices[device].restart(),
            Step::HoldClock(hold) => self.dav.hold_clock(hold).await,
            Step::DeleteFolder => self.delete_folder().await,
            Step::DeleteManifest { device } => {
                self.dav.delete_manifest_of(DEVICE_IDS[device]).await;
            }
        }
    }

    /// 等每台设备手上的上传做完再删：上传到一半的时候删，刚传的文件可能漏，这种情况不处理
    /// （ADR-0027）。
    async fn delete_folder(&mut self) {
        for device in &mut self.devices {
            device.finish_sync().await;
            if device.is_in_its_first_upload().await {
                device.start_sync().await;
                device.finish_sync().await;
            }
        }
        self.dav.delete_sync_folder().await;
    }

    /// 一切恢复正常：做完停在半路的，每台设备再用一会儿、同步几轮，最后加入一台新设备。
    async fn recover(&mut self) {
        self.dav.hold_clock(false).await;
        for device in &mut self.devices {
            device.finish_sync().await;
            // 有新活动要上传时，设备才会发现自己的清单没了
            device.record(0).await;
        }
        for _ in 0..3 {
            for device in &mut self.devices {
                device.start_sync().await;
                device.finish_sync().await;
            }
        }
        let mut newcomer = Device::new("device-new", self.dav.clone()).await;
        newcomer.start_sync().await;
        newcomer.finish_sync().await;
        self.devices.push(newcomer);
    }

    async fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for reader in &self.devices {
            for file in reader.repeated_downloads() {
                problems.push(format!("{} 又下载了没变过的 {file}", reader.id()));
            }
            for owner in &self.devices {
                let (has, recorded) = (reader.count_from(owner.id()).await, owner.recorded());
                if has != recorded {
                    problems.push(format!(
                        "{} 有 {} 的 {has} 条活动，应该是 {recorded} 条",
                        reader.id(),
                        owner.id()
                    ));
                }
            }
        }
        problems
    }
}
