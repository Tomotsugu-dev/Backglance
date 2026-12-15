//! 一轮同步，以及定时跑一轮的后台循环。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use tokio::sync::MutexGuard;

use super::encryption::{self, SyncKey};
use super::pull::PullRound;
use super::push::PushRound;
use super::status::record_round_failure;
use super::Inner;
use crate::error::Result;
use crate::repo::outbox;
use crate::repo::settings::{self, Settings};
use crate::storage::DbPool;
use crate::sync::cloud::CloudBackend;
use crate::sync::file_name::Dataset;

/// 正在进行的一轮同步。拿到它时，锁已经持有，登录检查过，密钥也准备好了。
///
/// 从 [`Self::begin`] 到它被丢弃，一直持有 `flush_gate`，所以整轮用同一个后端和同一把密钥。
///
/// 每一步出错时，先把错误记到设备页，再返回给调用方。要不要继续，由调用方决定。
pub(super) struct Round<'a> {
    inner: &'a Arc<Inner>,
    cloud: Arc<CloudBackend>,
    key: Option<SyncKey>,
    _gate: MutexGuard<'a, ()>,
    _in_flight: InFlightGuard<'a>,
}

impl<'a> Round<'a> {
    /// 等到锁，再检查登录、准备密钥。没登录时返回 `None`。
    pub(super) async fn begin(inner: &'a Arc<Inner>) -> Result<Option<Self>> {
        let in_flight = InFlightGuard::set(&inner.sync_in_flight);
        let gate = inner.flush_gate.lock().await;
        let cloud = inner.cloud();
        match cloud.ensure_credential().await {
            Ok(true) => {}
            Ok(false) => return Ok(None),
            Err(e) => {
                record_round_failure(inner, "push", &e).await;
                return Err(e);
            }
        }
        let key = match encryption::prepare_round(inner, &cloud).await {
            Ok(key) => key,
            Err(e) => {
                record_round_failure(inner, "encryption", &e).await;
                return Err(e);
            }
        };
        Ok(Some(Self {
            inner,
            cloud,
            key,
            _gate: gate,
            _in_flight: in_flight,
        }))
    }

    /// 推送一批，返回从 outbox 删掉的行数。
    pub(super) async fn push(&self) -> Result<usize> {
        match PushRound::run(self.inner, &self.cloud, self.key.as_ref()).await {
            Ok(removed) => {
                clear_reupload_if_empty(&self.inner.pool).await;
                Ok(removed)
            }
            Err(e) => {
                record_round_failure(self.inner, "push", &e).await;
                Err(e)
            }
        }
    }

    /// 拉取一次。
    pub(super) async fn pull(&self) -> Result<()> {
        let pulled = PullRound::run(self.inner, &self.cloud, self.key.as_ref()).await;
        if let Err(e) = &pulled {
            record_round_failure(self.inner, "pull", e).await;
        }
        pulled
    }
}

/// Sets `sync_in_flight` while it lives and clears it when dropped, early
/// returns included.
struct InFlightGuard<'a>(&'a AtomicBool);

impl<'a> InFlightGuard<'a> {
    fn set(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::SeqCst);
        Self(flag)
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// 后台循环：每隔一个推送间隔跑一轮，暂停同步时跳过。
pub(super) async fn run_loop(inner: Arc<Inner>) {
    let mut last_pull: Option<DateTime<Utc>> = None;
    loop {
        let paused = settings::load(&inner.pool)
            .await
            .is_ok_and(|c| c.sync_paused);
        if !paused {
            run_background_round(&inner, &mut last_pull).await;
        }
        // Sleep until the next round, or until resuming sync wakes the loop.
        tokio::select! {
            _ = tokio::time::sleep(inner.cloud().push_interval()) => {}
            _ = inner.wake.notified() => {}
        }
    }
}

/// 跑后台循环的一轮：推送一批；距上次拉取满了拉取间隔，再拉取一次。
///
/// 返回时 [`Round`] 已经丢弃：循环睡着的时候不占着锁，设备页也不显示「同步中」。
async fn run_background_round(inner: &Arc<Inner>, last_pull: &mut Option<DateTime<Utc>>) {
    let Ok(Some(round)) = Round::begin(inner).await else {
        return;
    };
    // TODO: a push or pull that succeeds does not clear `last_error`. A
    // `[TRANSIENT]` error stays on the Devices page until a push uploads
    // something.
    //
    // 推送失败也接着拉取。
    let _ = round.push().await;

    // Check the interval on every round: the backend may have changed between rounds.
    let pull_every = chrono::Duration::from_std(round.cloud.pull_interval())
        .expect("a backend's pull interval is minutes, not centuries");
    let now = Utc::now();
    if last_pull.is_none_or(|t| now - t >= pull_every) {
        let _ = round.pull().await;
        *last_pull = Some(now);
    }
}

/// 若 outbox 与死信均已清零，清理 `On.reupload_total`，避免后续普通同步误显示重传进度条。
async fn clear_reupload_if_empty(pool: &DbPool) {
    let pending = outbox::count_pending(pool).await.unwrap_or(1);
    let dead = outbox::count_dead_letter(pool).await.unwrap_or(1);
    if pending == 0 && dead == 0 {
        if let Err(e) = encryption::clear_reupload_if_done(pool).await {
            log::warn!("sync encryption: clear reupload progress failed: {e}");
        }
    }
}

/// Returns the datasets that sync this round, for push and pull alike. Core,
/// website rules and super-categories always do; the optional ones follow their
/// switches, and chat and screen memory also need the memory database.
///
/// 版本也总在（ADR-0024）。
pub(super) fn enabled_datasets(cfg: &Settings, has_mem: bool) -> Vec<Dataset> {
    Dataset::ALL
        .into_iter()
        .filter(|dataset| match dataset {
            Dataset::Version | Dataset::Core | Dataset::SiteRules | Dataset::SuperCategories => {
                true
            }
            Dataset::AiSummaries => cfg.sync_ai_summaries,
            Dataset::Chat => cfg.sync_chat_history && has_mem,
            Dataset::Memory => cfg.sync_screen_memory && has_mem,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 开关和记忆库决定哪些数据集同步：版本和核心三类总在，版本排第一；聊天和屏幕记忆还要有记忆库。
    #[test]
    fn enabled_datasets_follow_the_switches() {
        use Dataset::{AiSummaries, Chat, Core, Memory, SiteRules, SuperCategories, Version};
        let mut cfg = Settings::default();
        assert_eq!(
            enabled_datasets(&cfg, true),
            vec![Version, Core, SiteRules, SuperCategories]
        );

        cfg.sync_ai_summaries = true;
        cfg.sync_chat_history = true;
        cfg.sync_screen_memory = true;
        assert_eq!(
            enabled_datasets(&cfg, true),
            vec![
                Version,
                Core,
                SiteRules,
                SuperCategories,
                AiSummaries,
                Chat,
                Memory
            ]
        );
        // 没有记忆库：聊天和屏幕记忆开着也不同步
        assert_eq!(
            enabled_datasets(&cfg, false),
            vec![Version, Core, SiteRules, SuperCategories, AiSummaries]
        );
    }
}
