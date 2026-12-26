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
        }
    }

    /// 一切恢复正常：做完停在半路的，再让每台设备同步几轮。
    async fn recover(&mut self) {
        self.dav.hold_clock(false).await;
        for device in &mut self.devices {
            device.finish_sync().await;
        }
        for _ in 0..3 {
            for device in &mut self.devices {
                device.start_sync().await;
                device.finish_sync().await;
            }
        }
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
