//! 一台设备。它的一轮同步停在每个请求上，回答一个才往下走一个，所以断网、退出、别的设备
//! 都能插在任何两个请求之间。

use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;

use chrono::{Duration, Local, TimeZone};

use super::super::fixtures::{count_for_device, insert_sealed, make_webdav_device, TestDevice};
use super::downloads::Downloads;
use crate::repo::sync::sync_cursor;
use crate::sync::cloud::webdav::{Answer, Call, FakeDav, WebDavClient};
use crate::sync::cloud::CloudBackend;
use crate::sync::engine::SyncEngine;

type SyncRound = Pin<Box<dyn Future<Output = crate::error::Result<()>>>>;

pub(super) struct Device {
    dav: Arc<FakeDav>,
    dev: TestDevice,
    /// 正在进行的一轮同步，停在某个请求上。
    round: Option<SyncRound>,
    /// 记过几条活动。
    recorded: i64,
    downloads: Downloads,
}

impl Device {
    pub(super) async fn new(id: &str, dav: Arc<FakeDav>) -> Self {
        Self {
            dev: make_webdav_device(id, dav.clone()).await,
            dav,
            round: None,
            recorded: 0,
            downloads: Downloads::default(),
        }
    }

    pub(super) fn id(&self) -> &str {
        &self.dev.self_id
    }

    pub(super) fn recorded(&self) -> i64 {
        self.recorded
    }

    /// 这台设备上有几条 `owner` 记的活动。
    pub(super) async fn count_from(&self, owner: &str) -> i64 {
        count_for_device(&self.dev, owner).await
    }

    /// 第一次上传还没做完：传过文件，清单还一次都没写。
    pub(super) async fn is_in_its_first_upload(&self) -> bool {
        let pool = &self.dev.pool;
        let pending = sync_cursor::read(pool, "webdav.fake.pending").await;
        let push_count = sync_cursor::read(pool, "webdav.fake.push_count").await;
        pending.unwrap().is_some() && push_count.unwrap().is_none()
    }

    pub(super) fn repeated_downloads(&self) -> &[String] {
        self.downloads.repeated()
    }

    pub(super) async fn record(&mut self, days_ago: i64) {
        self.recorded += 1;
        let noon = Local.with_ymd_and_hms(2026, 5, 15, 12, 0, 0).unwrap();
        let started = noon - Duration::days(days_ago) + Duration::minutes(self.recorded);
        insert_sealed(&self.dev, "Code", started, 30).await;
    }

    /// 开始一轮同步，停在第一个请求。上一轮还没结束就什么都不做。
    pub(super) async fn start_sync(&mut self) {
        if self.round.is_some() {
            return;
        }
        let engine = self.dev.engine.clone();
        // 用「重试失败的」来同步：不然上传失败过的文件要等真的时间过去才会再传
        self.round = Some(Box::pin(async move { engine.retry_failed().await }));
        self.run_to_next_request().await;
    }

    /// 回答停着的请求，跑到下一个请求。没有在同步就什么都不做。
    pub(super) async fn answer(&mut self, answer: Answer) {
        if self.round.is_none() {
            return;
        }
        self.dav.answer_next(answer);
        self.run_to_next_request().await;
        if answer != Answer::Normal {
            return;
        }
        if let Some(Call::Get(path)) = self.dav.last_call().await {
            if let Some(body) = self.dav.file(&path).await {
                self.downloads.note(&path, &body);
            }
        }
    }

    /// 剩下的请求都正常回答，做完这一轮。
    pub(super) async fn finish_sync(&mut self) {
        while self.round.is_some() {
            self.answer(Answer::Normal).await;
        }
    }

    pub(super) fn restart(&mut self) {
        self.round = None;
        let (pool, id) = (self.dev.pool.clone(), self.dev.self_id.clone());
        let client = WebDavClient::with_fake_server(self.dav.clone(), pool.clone(), id.clone());
        self.dev.engine = Arc::new(SyncEngine::with_backend(
            pool,
            crate::memory::MemoryHandle::new(Some(self.dev.mem.clone()), Default::default()),
            CloudBackend::from(client),
            id,
        ));
    }

    /// 停在下一个请求，或者做完这一轮。这一轮成功还是失败不用管，最后看数据对不对。
    async fn run_to_next_request(&mut self) {
        let Some(round) = self.round.as_mut() else {
            return;
        };
        let finished = poll_fn(|cx| match round.as_mut().poll(cx) {
            Poll::Ready(_) => Poll::Ready(true),
            Poll::Pending if self.dav.a_request_arrived() => Poll::Ready(false),
            // 在等数据库
            Poll::Pending => Poll::Pending,
        })
        .await;
        if finished {
            self.round = None;
        }
    }
}
