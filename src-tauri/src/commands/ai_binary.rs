//! 本地 llama-server binary 的下载 / 删除 / 打开目录命令（Phase 1B-α）。
//!
//! `download_binary` 触发后通过 [`ENGINE_DOWNLOAD_PROGRESS_EVENT`] 流式推送进度给前端；
//! 命令本身在下载完成（或失败）后才 resolve。
//! 整目录覆盖删除前都会主动 stop 引擎，避免 Windows 锁文件。

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::ai::binary::{self, DownloadPhase};
use crate::ai::engine::EngineSupervisor;
use crate::ai::ocr::OcrEngine;
use crate::ai::{ocr_supervisor, onnx_runtime};
use crate::error::Error;
use crate::memory::digest;

/// 进度事件 payload。前端 listen 这条事件名拿到。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadProgressPayload {
    phase: DownloadPhase,
    /// 已下载字节数；只在 phase=downloading 有意义，其它阶段是 0
    downloaded: u64,
    /// 总字节数；服务端不一定给，所以是 Option
    total: Option<u64>,
    /// "engine"（llama.cpp binary）或 "runtime"（onnxruntime dylib）。
    /// 让前端知道当前在下两阶段中的哪一段，可显示不同的提示文字。
    stage: &'static str,
}

const ENGINE_DOWNLOAD_PROGRESS_EVENT: &str = "ai://engine-download-progress";

/// 引擎下载失败时发，内容是错误文字。点下载的页面可能已经关掉，收不到命令的返回值。
const ENGINE_DOWNLOAD_FAILED_EVENT: &str = "ai://engine-download-failed";

/// 下载 llama.cpp 引擎(按平台 ~50-500MB)。**只管 llama.cpp**——OCR 的
/// onnxruntime 是独立组件,走 [`download_ocr_runtime`]。
///
/// 已安装且版本与 PIN 一致时幂等快速返回;`force=true`(「重新下载」按钮)
/// 强制重下,修复损坏安装用。
///
/// 进度通过 [`ENGINE_DOWNLOAD_PROGRESS_EVENT`] 事件流式推送(stage="engine"),
/// 命令在下载结束后才 resolve。失败时返回错误字符串(前端 toast 展示)。
///
/// 更新失败时旧引擎还在,照样能用。下载期间也能用,换成新引擎的那一刻才停掉它。
#[tauri::command]
pub async fn download_binary(
    app: AppHandle,
    pool: State<'_, crate::storage::DbPool>,
    supervisor: State<'_, Arc<EngineSupervisor>>,
    force: Option<bool>,
) -> Result<(), String> {
    let force = force.unwrap_or(false);
    let binary_ok = !force
        && binary::status()
            .map(|s| s.installed && s.installed_version.as_deref() == Some(s.current_pin.as_str()))
            .unwrap_or(false);
    if binary_ok {
        log::info!("llama.cpp 已是 PIN 版本,跳过下载");
        return Ok(());
    }
    let cfg = crate::repo::settings::load(&pool)
        .await
        .map_err(String::from)?;
    let app_for_engine = app.clone();
    let result = binary::download(
        &cfg.download_sources,
        supervisor.keep_stopped(),
        move |phase, downloaded, total| {
            emit_progress(&app_for_engine, phase, downloaded, total, "engine");
        },
    )
    .await;
    match &result {
        // 被拒绝的不算：先来的那次还在更新
        Ok(()) | Err(Error::EngineUpdating) => {}
        Err(e) => {
            if let Err(e) = app.emit(ENGINE_DOWNLOAD_FAILED_EVENT, e.to_string()) {
                log::warn!("emit {ENGINE_DOWNLOAD_FAILED_EVENT} 失败: {e}");
            }
        }
    }
    result.map_err(Into::into)
}

/// 下载文字识别(OCR)组件——onnxruntime 运行时,与 llama.cpp 完全独立。
/// 屏幕记忆的 OCR 专用;Windows 上是 DirectML 构建,macOS 走系统
/// Vision 用不到本命令(前端 OCR 卡直接不显示下载入口)。
/// 已装且版本匹配时幂等快速返回(force 强制重下,修复损坏安装用)。
/// 进度复用 [`ENGINE_DOWNLOAD_PROGRESS_EVENT`],stage="runtime"。
#[tauri::command]
pub async fn download_ocr_runtime(
    app: AppHandle,
    pool: State<'_, crate::storage::DbPool>,
    force: Option<bool>,
) -> Result<(), String> {
    let force = force.unwrap_or(false);
    // Windows 上 installed 已含 DirectML.dll 检查:旧 CPU 构建即使版本号
    // 相同也判未装,迁移场景必然走到下载。
    if !force && onnx_runtime::is_current() {
        log::info!("onnxruntime 已是 PIN 版本,跳过下载");
        return Ok(());
    }
    let cfg = crate::repo::settings::load(&pool)
        .await
        .map_err(String::from)?;
    let app_for_runtime = app.clone();
    onnx_runtime::download(
        &cfg.download_sources,
        ocr_supervisor::global().stop_worker(),
        move |phase, downloaded, total| {
            emit_progress(&app_for_runtime, phase, downloaded, total, "runtime");
        },
    )
    .await
    .map_err(Into::into)
}

/// 用文字识别还缺的文件的下载地址,已按「下载源」设置换好:先是组件的 NuGet 包,再是模型。
///
/// 用户照着在浏览器里下载,再用 [`import_ocr_files`] 导入。空列表 = 不缺。
#[tauri::command]
pub async fn missing_ocr_files(
    pool: State<'_, crate::storage::DbPool>,
) -> Result<Vec<String>, String> {
    if !OcrEngine::needs_models() {
        return Ok(Vec::new());
    }
    let mut urls = Vec::new();
    if !onnx_runtime::is_current() {
        urls.extend(onnx_runtime::packages());
    }
    urls.extend(digest::missing_models());

    let cfg = crate::repo::settings::load(&pool)
        .await
        .map_err(String::from)?;
    urls.into_iter()
        .map(|url| cfg.download_sources.url(url).map_err(String::from))
        .collect()
}

/// 从用户选的文件里找出 [`missing_ocr_files`] 列的那些,装好。`paths` 是绝对路径。
///
/// 按内容认文件,不看文件名。组件的包要一次选齐才装;模型找到几个装几个。
/// 还有缺的就返回 `[OCR_FILES_MISSING]`。
#[tauri::command]
pub async fn import_ocr_files(paths: Vec<PathBuf>) -> Result<(), String> {
    if !OcrEngine::needs_models() {
        return Ok(());
    }
    let runtime = if onnx_runtime::is_current() {
        Ok(())
    } else {
        onnx_runtime::import(&paths, ocr_supervisor::global().stop_worker()).await
    };
    // 组件没选齐时，选中的模型也先装好
    let models = digest::import_models(&paths).await;
    runtime.and(models).map_err(String::from)
}

/// 删除文字识别(OCR)组件。先停掉识别进程:Windows 不让删正在被加载的 dll。
#[tauri::command]
pub async fn delete_ocr_runtime() -> Result<(), String> {
    let _stopped = ocr_supervisor::global().stop_worker().await;
    onnx_runtime::delete().await.map_err(String::from)
}

fn emit_progress(
    app: &AppHandle,
    phase: DownloadPhase,
    downloaded: u64,
    total: Option<u64>,
    stage: &'static str,
) {
    let payload = DownloadProgressPayload {
        phase,
        downloaded,
        total,
        stage,
    };
    if let Err(e) = app.emit(ENGINE_DOWNLOAD_PROGRESS_EVENT, &payload) {
        // emit 失败不致命，后端仍继续干活；只是前端会丢这一帧进度
        log::warn!("emit {ENGINE_DOWNLOAD_PROGRESS_EVENT} 失败: {e}");
    }
}

/// 删除已安装的 llama.cpp binary。OCR 组件独立,走 [`delete_ocr_runtime`]。
///
/// 要先 stop 引擎，否则 Windows 锁住 .exe 删不掉。
#[tauri::command]
pub async fn delete_binary(supervisor: State<'_, Arc<EngineSupervisor>>) -> Result<(), String> {
    binary::delete(supervisor.keep_stopped())
        .await
        .map_err(String::from)
}

/// 在系统文件管理器里打开 binary 所在目录。
///
/// 用 `open` crate（已在依赖里）调系统默认 file manager。
/// 未安装时也能开——目录可能存在（之前下载残留）但文件不全。
#[tauri::command]
pub async fn open_engine_dir() -> Result<(), String> {
    let bin = binary::binary_path().map_err(String::from)?;
    let dir = bin
        .parent()
        .ok_or_else(|| "binary 路径无父目录".to_string())?;
    open::that(dir).map_err(|e| format!("打开目录失败：{e}"))?;
    Ok(())
}
