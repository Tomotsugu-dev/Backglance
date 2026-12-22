//! Tauri commands for website rules, used by the website classification page.

use std::sync::Arc;

use chrono::Local;
use tauri::State;

use crate::capture::CaptureService;
use crate::memory::MemoryHandle;
use crate::privacy::{purge_private_after_change, purge_with_sync_paused};
use crate::repo::classification::categories::PRIVATE_CATEGORY_ID;
use crate::repo::classification::site_rules::{self, SiteBrowser, SiteRow};
use crate::repo::purge::PurgeTarget;
use crate::storage::DbPool;
use crate::sync::engine::SyncEngine;

/// Lists websites, with their time and the category each counts toward.
///
/// - With `browser_group_id`: only that browser's websites and time, and the categories that
///   apply in it.
/// - Without it: the time in all browsers together, and the categories of the global rules.
#[tauri::command]
pub async fn list_sites(
    pool: State<'_, DbPool>,
    browser_group_id: Option<String>,
) -> Result<Vec<SiteRow>, String> {
    let browser_group_id = browser_group_id.unwrap_or_default();
    site_rules::list_for_browser(&pool, &browser_group_id, Local::now().date_naive())
        .await
        .map_err(Into::into)
}

/// Lists the browsers to choose from on the website classification page, most used in the last
/// 30 days first.
#[tauri::command]
pub async fn list_site_browsers(pool: State<'_, DbPool>) -> Result<Vec<SiteBrowser>, String> {
    site_rules::list_browsers(&pool, Local::now().date_naive())
        .await
        .map_err(Into::into)
}

/// Assigns a website to a category.
///
/// With `browser_group_id`, changes only that browser's rule; without it, the global rule.
///
/// When set to private, deletes private data after saving.
#[tauri::command]
pub async fn set_site_rule(
    pool: State<'_, DbPool>,
    mem: State<'_, MemoryHandle>,
    svc: State<'_, Arc<CaptureService>>,
    engine: State<'_, Arc<SyncEngine>>,
    host: String,
    category_id: String,
    browser_group_id: Option<String>,
) -> Result<(), String> {
    let browser_group_id = browser_group_id.unwrap_or_default();
    site_rules::set_for_browser(&pool, &host, &browser_group_id, &category_id)
        .await
        .map_err(String::from)?;
    if category_id == PRIVATE_CATEGORY_ID {
        purge_private_after_change(&pool, mem.settled().await, &svc, &engine).await?;
    }
    Ok(())
}

/// Removes a website's own rule. `browser_group_id` works as in [`set_site_rule`].
///
/// Deletes private data after saving.
#[tauri::command]
pub async fn remove_site_rule(
    pool: State<'_, DbPool>,
    mem: State<'_, MemoryHandle>,
    svc: State<'_, Arc<CaptureService>>,
    engine: State<'_, Arc<SyncEngine>>,
    host: String,
    browser_group_id: Option<String>,
) -> Result<(), String> {
    site_rules::remove_for_browser(&pool, &host, &browser_group_id.unwrap_or_default())
        .await
        .map_err(String::from)?;
    purge_private_after_change(&pool, mem.settled().await, &svc, &engine).await
}

/// Deletes all data for `host` and any subdomains that follow its rule, both locally and in
/// the cloud, while keeping the website's own rule.
///
/// With `browser_group_id`, deletes only that browser's data.
///
/// # Errors
///
/// Returns an error without deleting anything if the screen memory database is not open, so
/// activity rows are never removed while leaving their screen text behind.
#[tauri::command]
pub async fn purge_site_data(
    pool: State<'_, DbPool>,
    mem: State<'_, MemoryHandle>,
    svc: State<'_, Arc<CaptureService>>,
    engine: State<'_, Arc<SyncEngine>>,
    host: String,
    browser_group_id: Option<String>,
) -> Result<(), String> {
    let memdb = mem
        .settled()
        .await
        .ok_or_else(|| "屏幕记忆库不可用(打开或升级失败,详见日志)".to_string())?;
    let target = PurgeTarget::Site {
        host,
        browser_group_id: browser_group_id.unwrap_or_default(),
    };
    purge_with_sync_paused(&pool, Some(memdb), &svc, &engine, &target)
        .await
        .map(|_| ())
        .map_err(String::from)
}
