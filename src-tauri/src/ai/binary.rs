//! `llama-server` binary 的下载、校验、解压、安装。
//!
//! 流程：[`download`] 流式 GET → 写到 `<asset>.partial` → 可选 SHA256 →
//! 解压（zip 或 tar.gz）→ 写版本文件 → 换掉旧引擎的目录。
//!
//! 安装目录：`<data_root>/ai/bin/<platform_id>/llama-server[.exe]`。下载和解压在旁边的
//! `<platform_id>.new` 里做。
//! 沿用 `bootstrap::data_root` 控制的根；用户改 data_root 后下载位置自然跟着搬。
//!
//! 下载源由设置选择；失败后保留半成品，重试时尝试续传。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::Mutex;

use crate::ai::download_sources::DownloadSources;
use crate::ai::engine::EngineStopGuard;
use crate::ai::platform::{self, Platform};
use crate::error::{Error, Result};

const ENGINE_SUBDIR: &str = "ai/bin";

/// 引擎目录里记版本号的文件。
const VERSION_FILE: &str = ".llama-cpp-version";

/// 更新或卸载时拿着它。两个同时做的话，会互相删对方的文件。
static CHANGING: Mutex<()> = Mutex::const_new(());

/// 进度回调每次最少间隔 120ms，避免一秒钟刷上千次事件搞爆前端。
/// 完成态（done / total 命中）会立即发，不受节流。
const EMIT_INTERVAL: Duration = Duration::from_millis(120);

/// 大文件给 30 分钟超时；llama-server CUDA binary 解压前 ~150MB，
/// 国内网络慢的话十几分钟很正常
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// 这么久没收到数据就算断线。
const STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// 给前端展示当前安装状态。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineBinaryStatus {
    /// 当前主机对应的 binary 是否已安装（文件存在）
    pub installed: bool,
    /// 已安装版本（PIN tag 字符串），来自版本标记文件；不存在 = `None`
    pub installed_version: Option<String>,
    /// Hindsight 当前 PIN 的 llama.cpp 版本
    pub current_pin: String,
    /// 当前主机被路由到的变体（"win-cuda-12.4-x64" 等）
    pub platform_id: String,
    /// 该 binary 的 asset 完整文件名（前端展示下载链接 / 调试用）
    pub asset_name: String,
    /// 估算下载体积（字节），UI 给用户显示"约 NN MB"用；
    /// 不精确，仅给量级。
    pub estimated_bytes: u64,
}

/// 下载流程进度阶段。
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadPhase {
    Downloading,
    Verifying,
    Extracting,
    Done,
}

/// 拉当前主机对应的 binary 安装状态。不联网，纯本地文件系统检查。
pub fn status() -> Result<EngineBinaryStatus> {
    let p = platform::detect();
    let tag = platform::PINNED_TAG;
    Ok(EngineBinaryStatus {
        installed: is_installed(p),
        installed_version: read_installed_version(p).ok(),
        current_pin: tag.to_string(),
        platform_id: platform_id(p).to_string(),
        asset_name: platform::release_asset_name(p, tag),
        estimated_bytes: platform::estimated_bytes(p),
    })
}

/// 当前主机 binary 完整路径（不保证存在；用 [`is_installed`] 判存在性）。
pub fn binary_path() -> Result<PathBuf> {
    let p = platform::detect();
    Ok(platform_dir(p)?.join(platform::binary_relative_path(p)))
}

/// 当前主机的 binary 是否已落到磁盘上。
pub fn is_installed(p: Platform) -> bool {
    platform_dir(p).is_ok_and(|dir| has_engine(&dir, p))
}

/// `dir` 里有没有能在 `p` 上用的引擎。
///
/// CUDA 平台需要的不只是 `llama-server.exe` + `ggml-cuda.dll`，还要 NVIDIA 的
/// runtime DLL（`cudart64_*.dll` / `cublas64_*.dll`）。runtime 缺失会导致
/// `ggml-cuda.dll` 加载静默失败，模型退回 CPU 跑。所以 CUDA 平台额外要求
/// 目录里存在任意版本的 `cudart64_*.dll`。
fn has_engine(dir: &Path, p: Platform) -> bool {
    if !dir.join(platform::binary_relative_path(p)).exists() {
        return false;
    }
    if matches!(p, Platform::WindowsX64Cuda12 | Platform::WindowsX64Cuda13)
        && !has_cudart_runtime(dir)
    {
        return false;
    }
    true
}

/// 目录里是否能找到 NVIDIA cudart runtime DLL。
///
/// llama.cpp 主 zip 里有 `ggml-cuda.dll`，但 `cudart64_*.dll` 单独打成
/// `cudart-llama-bin-win-cuda-X.Y-x64.zip` 由 [`download`] 解压进同一目录。
/// 检测的是 `cudart64_` 前缀（版本号字段会变，比如 `cudart64_12.dll` /
/// `cudart64_13.dll`），不锁死后缀版本。
fn has_cudart_runtime(dir: &Path) -> bool {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return false,
    };
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            let lower = name.to_lowercase();
            if lower.starts_with("cudart64_") && lower.ends_with(".dll") {
                return true;
            }
        }
    }
    false
}

/// 下载并安装当前平台的引擎。失败时，已装的旧引擎不变，照样能用。
///
/// `stop_engine` 停掉正在运行的引擎，返回的守卫活着时它不会再启动：旧引擎还在运行的话，
/// Windows 不让删它的文件，用户用的也还是旧版本。新引擎全部备好、要换目录时才执行它，
/// 所以下载期间旧引擎还能用。
///
/// 对 CUDA 平台会按顺序下两个 zip（主 binary + NVIDIA cudart runtime），
/// 解压到同一目录；进度按合计字节累计上报，前端只看到一条连续的进度条。
///
/// `progress` 在多个阶段被调用：
/// - `Downloading`: `(已下字节累计, 合计 content_length)`，节流到每 ~120ms 一次
/// - `Verifying` / `Extracting` / `Done`: `(0, None)` 单点信号
///
/// 调用方拿到 `Done` 即知安装完成。
///
/// # Errors
///
/// 已经有一个更新或卸载在进行时，返回 [`Error::EngineUpdating`]。
pub async fn download<F>(
    sources: &DownloadSources,
    stop_engine: impl Future<Output = EngineStopGuard>,
    progress: F,
) -> Result<()>
where
    F: FnMut(DownloadPhase, u64, Option<u64>) + Send,
{
    let p = platform::detect();
    let tag = platform::PINNED_TAG;
    let main_asset = platform::release_asset_name(p, tag);
    let main_url = sources.url(&release_url(tag, &main_asset))?;

    // 准备要下的 asset 列表：主 zip 必下；CUDA 平台再加一个 cudart runtime zip。
    let mut assets: Vec<(String, String)> = vec![(main_asset.clone(), main_url)];
    if let Some(cudart) = platform::cuda_runtime_asset_name(p) {
        let url = sources.url(&release_url(tag, cudart))?;
        assets.push((cudart.to_string(), url));
    }

    let dir = platform_dir(p)?;
    install(&CHANGING, &dir, p, tag, &assets, stop_engine, progress).await
}

/// 用 `assets` 换掉 `dir` 里的引擎。`assets` 的每一项是（文件名，下载地址）。
///
/// 新引擎先在 `<dir>.new` 里备好，全部成功了才动 `dir`。
async fn install<F, G>(
    changing: &Mutex<()>,
    dir: &Path,
    p: Platform,
    tag: &str,
    assets: &[(String, String)],
    stop_engine: impl Future<Output = G>,
    mut progress: F,
) -> Result<()>
where
    F: FnMut(DownloadPhase, u64, Option<u64>) + Send,
{
    let _changing = changing.try_lock().map_err(|_| Error::EngineUpdating)?;
    let old_dir = sibling(dir, ".old");
    if !dir.exists() && old_dir.exists() {
        // 上次换到一半程序就退出了，先把旧引擎放回来
        retry_while_locked("restore", &old_dir, || std::fs::rename(&old_dir, dir)).await?;
    }

    let new_dir = sibling(dir, ".new");
    // 上次备好了、只是没换成的，直接用，不再下载
    let ready = has_engine(&new_dir, p) && read_version(&new_dir).is_ok_and(|v| v == tag);
    if !ready {
        prepare(&new_dir, p, tag, assets, &mut progress).await?;
    }
    let _stopped = stop_engine.await;
    replace_dir(&new_dir, dir).await?;
    progress(DownloadPhase::Done, 0, None);
    Ok(())
}

/// 把 `assets` 下载、解压到 `new_dir`。返回 `Ok` 时，里面是能用的引擎和版本号。
async fn prepare<F>(
    new_dir: &Path,
    p: Platform,
    tag: &str,
    assets: &[(String, String)],
    progress: &mut F,
) -> Result<()>
where
    F: FnMut(DownloadPhase, u64, Option<u64>) + Send,
{
    // 上次失败留下的，只保留这次要接着下的 `.partial`；解压出来的清掉，免得和这次的混在一起
    let keep: Vec<String> = assets
        .iter()
        .map(|(name, _)| format!("{name}.partial"))
        .collect();
    if new_dir.exists() {
        clear_dir_keep_partials(new_dir, &keep).await?;
    }
    std::fs::create_dir_all(new_dir).map_err(|e| Error::EngineBinary {
        stage: "mkdir",
        details: format!("path={} err={e}", new_dir.display()),
    })?;

    // 提前 HEAD 拿合计大小，前端进度条总数才能正确累计。
    let client = reqwest::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .read_timeout(STALL_TIMEOUT)
        .build()?;
    let mut sizes: Vec<Option<u64>> = Vec::with_capacity(assets.len());
    let mut combined_total: Option<u64> = Some(0);
    for (_, url) in assets {
        // TODO: HEAD 的响应没有正文，`content_length()` 总是 0，界面显示不出总大小。要改成读响应头
        let len = match client.head(url).send().await {
            Ok(resp) => resp.content_length(),
            Err(_) => None,
        };
        if let Some(l) = len {
            if let Some(t) = combined_total.as_mut() {
                *t += l;
            }
        } else {
            combined_total = None;
        }
        sizes.push(len);
    }

    let mut total_downloaded: u64 = 0;
    progress(DownloadPhase::Downloading, 0, combined_total);

    for ((asset_name, url), size_hint) in assets.iter().zip(sizes.iter()) {
        let temp_path = new_dir.join(format!("{asset_name}.partial"));

        // ── 下载 ─────────────────────────────────────────
        let base = total_downloaded;
        let total_for_progress = combined_total;
        let res = {
            let mut wrapped = |_phase: DownloadPhase, d: u64, _t: Option<u64>| {
                progress(DownloadPhase::Downloading, base + d, total_for_progress);
            };
            stream_download_with(&client, url, &temp_path, &mut wrapped).await
        };
        // 失败时**不删** .partial：再次点「下载」会按 Range 从断点继续，605MB 不必重头再来
        res?;
        total_downloaded = match size_hint {
            Some(s) => base + s,
            None => match std::fs::metadata(&temp_path) {
                Ok(m) => base + m.len(),
                Err(_) => base,
            },
        };
        progress(DownloadPhase::Downloading, total_downloaded, combined_total);

        // ── 校验（可选）─────────────────────────────────
        progress(DownloadPhase::Verifying, total_downloaded, combined_total);
        if let Some(expected) = platform::sha256(p, tag, asset_name) {
            let temp_clone = temp_path.clone();
            let expected = expected.to_string();
            let asset_clone = asset_name.clone();
            let res = tokio::task::spawn_blocking(move || {
                verify_sha256(&temp_clone, &expected, &asset_clone)
            })
            .await
            .map_err(|e| Error::EngineBinary {
                stage: "verify",
                details: format!("join: {e}"),
            })?;
            if let Err(e) = res {
                let _ = std::fs::remove_file(&temp_path);
                return Err(e);
            }
        } else {
            log::warn!(
                "ai engine sha256 未录入（platform={p:?} tag={tag} asset={asset_name}），跳过校验"
            );
        }

        // ── 解压 ─────────────────────────────────────────
        progress(DownloadPhase::Extracting, total_downloaded, combined_total);
        let temp_clone = temp_path.clone();
        let dir_clone = new_dir.to_path_buf();
        let asset_clone = asset_name.clone();
        let res = tokio::task::spawn_blocking(move || {
            extract_archive(&temp_clone, &asset_clone, &dir_clone)
        })
        .await
        .map_err(|e| Error::EngineBinary {
            stage: "extract",
            details: format!("join: {e}"),
        })?;
        if let Err(e) = res {
            let _ = std::fs::remove_file(&temp_path);
            return Err(e);
        }
        let _ = std::fs::remove_file(&temp_path);
    }

    if !has_engine(new_dir, p) {
        return Err(Error::EngineBinary {
            stage: "verify",
            details: format!(
                "解压后缺少 llama-server 或显卡运行库，可能被杀毒软件删了: path={}",
                new_dir.display()
            ),
        });
    }
    // 版本号最后写：有它，就说明这个目录已经备好
    std::fs::write(new_dir.join(VERSION_FILE), tag)?;
    Ok(())
}

/// 用 `new_dir` 换掉 `dir`。换不成就把原来的 `dir` 放回去。
///
/// 旧目录先改名挪开，不直接删：删到一半被拒绝的话，旧引擎就坏了。
async fn replace_dir(new_dir: &Path, dir: &Path) -> Result<()> {
    let old_dir = sibling(dir, ".old");
    remove_dir_all_retry(&old_dir).await?;
    let had_old = dir.exists();
    if had_old {
        retry_while_locked("replace", dir, || std::fs::rename(dir, &old_dir)).await?;
    }
    let placed = retry_while_locked("replace", new_dir, || std::fs::rename(new_dir, dir)).await;
    if placed.is_err() && had_old {
        // 放回也失败时，返回的仍是前面那个错误；这次的错误在日志里
        let _ = retry_while_locked("restore", &old_dir, || std::fs::rename(&old_dir, dir)).await;
    }
    placed?;
    // 新引擎已经能用了，旧目录删不掉不算失败，下次更新时再删
    if let Err(e) = remove_dir_all_retry(&old_dir).await {
        log::warn!("旧引擎没删掉: {e}");
    }
    Ok(())
}

/// `dir` 旁边的目录，名字是 `dir` 的名字加上 `suffix`。
///
/// 不用 `with_extension`：它会把 `win-cuda-12.4-x64` 里点号后面的部分换掉。
fn sibling(dir: &Path, suffix: &str) -> PathBuf {
    let mut path = dir.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

fn release_url(tag: &str, asset: &str) -> String {
    format!("https://github.com/ggml-org/llama.cpp/releases/download/{tag}/{asset}")
}

/// 执行 `op`，失败了等一会儿再试，一共 6 次、约 7 秒。全部失败时返回最后一次的错误。
///
/// llama-server 刚停时，Windows 还占着它的 exe 和 dll，Defender 也可能正在扫描，
/// 这时删除和改名会被拒绝（PermissionDenied），等几百毫秒就好。
async fn retry_while_locked(
    stage: &'static str,
    path: &Path,
    mut op: impl FnMut() -> std::io::Result<()>,
) -> Result<()> {
    const BACKOFFS_MS: [u64; 5] = [200, 500, 1000, 2000, 3000];
    let mut backoffs = BACKOFFS_MS.into_iter();
    loop {
        let Err(e) = op() else { return Ok(()) };
        let details = format!("path={} kind={:?} err={e}", path.display(), e.kind());
        log::warn!("引擎目录操作失败: stage={stage} {details}");
        match backoffs.next() {
            Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
            None => return Err(Error::EngineBinary { stage, details }),
        }
    }
}

/// 清空目录但保留 `keep` 里列出的文件名（本次要续传的 `.partial`）。
async fn clear_dir_keep_partials(dir: &Path, keep: &[String]) -> Result<()> {
    retry_while_locked("cleanup", dir, || try_clear_keep(dir, keep)).await
}

fn try_clear_keep(dir: &Path, keep: &[String]) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if keep.iter().any(|k| k == &name) {
            continue;
        }
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// 删除 `dir` 和里面的所有东西。`dir` 不存在也算成功。
async fn remove_dir_all_retry(dir: &Path) -> Result<()> {
    retry_while_locked("cleanup", dir, || match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    })
    .await
}

/// 删除当前平台的引擎，连同没下完的和没删掉的旧引擎。`stop_engine` 见 [`download`]。
///
/// # Errors
///
/// 已经有一个更新或卸载在进行时，返回 [`Error::EngineUpdating`]，不停引擎。
pub async fn delete(stop_engine: impl Future<Output = EngineStopGuard>) -> Result<()> {
    let dir = platform_dir(platform::detect())?;
    uninstall(&CHANGING, &dir, stop_engine).await
}

async fn uninstall<G>(
    changing: &Mutex<()>,
    dir: &Path,
    stop_engine: impl Future<Output = G>,
) -> Result<()> {
    let _changing = changing.try_lock().map_err(|_| Error::EngineUpdating)?;
    let _stopped = stop_engine.await;
    // `dir` 最后删。先删它的话，`.old` 没删干净时，[`install`] 会把残骸当成旧引擎放回来
    for suffix in [".old", ".new", ""] {
        remove_dir_all_retry(&sibling(dir, suffix)).await?;
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────
//  内部辅助
// ─────────────────────────────────────────────────────────

async fn stream_download_with<F>(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    progress: &mut F,
) -> Result<()>
where
    F: FnMut(DownloadPhase, u64, Option<u64>) + Send,
{
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;

    // 断点续传：dest（.partial）已有字节 → 带 Range 头接着下。
    // GitHub releases 支持 Range；服务器不认（返 200 而非 206）就 truncate 重头。
    let mut resume_from = tokio::fs::metadata(dest)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    let mut req = client.get(url);
    if resume_from > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={resume_from}-"));
    }
    let mut resp = req.send().await?;
    if resume_from > 0 && resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        // 后面没有内容了：上次已经下完，但没解压完程序就退出了。从头下载
        resume_from = 0;
        resp = client.get(url).send().await?;
    }
    let status = resp.status();
    if !status.is_success() {
        return Err(Error::EngineBinary {
            stage: "download",
            details: format!("HTTP {status} {url}"),
        });
    }
    let resuming = resume_from > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT;
    if resume_from > 0 && !resuming {
        log::info!("引擎下载：服务器未接受 Range（HTTP {status}），从头重下 {url}");
    }
    // 206 的 content_length 是**剩余**字节数，总量要补上已下的部分
    let total = match resp.content_length() {
        Some(len) if resuming => Some(resume_from + len),
        other => other,
    };

    let mut file = if resuming {
        tokio::fs::OpenOptions::new().append(true).open(dest).await
    } else {
        tokio::fs::File::create(dest).await
    }
    .map_err(|e| Error::EngineBinary {
        stage: "download",
        details: format!(
            "打开下载文件失败: path={} err={e}（kind={:?}）",
            dest.display(),
            e.kind()
        ),
    })?;
    let mut stream = resp.bytes_stream();
    let mut downloaded: u64 = resume_from;
    if resuming {
        log::info!("引擎下载：从 {resume_from} 字节断点续传 {url}");
    }
    let mut last_emit = std::time::Instant::now();
    progress(DownloadPhase::Downloading, downloaded, total);

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| Error::EngineBinary {
            stage: "download",
            details: format!(
                "网络中断（已下载 {downloaded} 字节，断点已保留，再次点击下载将从断点继续）：{e}"
            ),
        })?;
        file.write_all(&chunk).await.map_err(Error::from)?;
        downloaded += chunk.len() as u64;

        let now = std::time::Instant::now();
        let is_complete = total.map(|t| downloaded >= t).unwrap_or(false);
        if is_complete || now.duration_since(last_emit) >= EMIT_INTERVAL {
            progress(DownloadPhase::Downloading, downloaded, total);
            last_emit = now;
        }
    }
    file.flush().await.map_err(Error::from)?;
    Ok(())
}

fn install_root() -> Result<PathBuf> {
    Ok(crate::storage::db_path_dir()?.join(ENGINE_SUBDIR))
}

fn platform_dir(p: Platform) -> Result<PathBuf> {
    Ok(install_root()?.join(platform_id(p)))
}

/// 平台变体的目录名——跟 llama.cpp release asset 中部命名对齐，
/// 用户翻文件夹也能直观看出"我装的是哪个版本"。
fn platform_id(p: Platform) -> &'static str {
    match p {
        Platform::WindowsX64Cpu => "win-cpu-x64",
        Platform::WindowsX64Cuda12 => "win-cuda-12.4-x64",
        Platform::WindowsX64Cuda13 => "win-cuda-13.1-x64",
        Platform::MacOSArm64Metal => "macos-arm64",
        Platform::LinuxX64Cpu => "ubuntu-x64",
    }
}

fn read_installed_version(p: Platform) -> Result<String> {
    read_version(&platform_dir(p)?)
}

/// 读出 `dir` 里的引擎是哪个版本。
fn read_version(dir: &Path) -> Result<String> {
    let s = std::fs::read_to_string(dir.join(VERSION_FILE))?;
    Ok(s.trim().to_string())
}

fn verify_sha256(path: &Path, expected: &str, asset: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut file = std::fs::File::open(path).map_err(Error::from)?;
    std::io::copy(&mut file, &mut hasher).map_err(Error::from)?;
    let actual = format!("{:x}", hasher.finalize());
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(Error::EngineBinary {
            stage: "verify",
            details: format!("{asset} sha256 不匹配：期望 {expected}，实际 {actual}"),
        })
    }
}

/// 按 `asset_name` 的后缀（**不是 archive 路径的后缀**）决定压缩格式。
///
/// 实际下载文件路径会带 `.partial` 后缀作为"未完成"标记，所以靠路径
/// 判断会把 `.zip.partial` 误判成未识别格式。这里用上层透传的原始
/// asset 名（如 `llama-b9025-bin-win-cuda-13.1-x64.zip`）来做识别。
fn extract_archive(archive: &Path, asset_name: &str, dest: &Path) -> Result<()> {
    if asset_name.ends_with(".zip") {
        extract_zip(archive, dest)
    } else if asset_name.ends_with(".tar.gz") || asset_name.ends_with(".tgz") {
        extract_tar_gz(archive, dest)
    } else {
        Err(Error::EngineBinary {
            stage: "extract",
            details: format!("不识别的压缩格式：{asset_name}"),
        })
    }
}

fn extract_zip(archive: &Path, dest: &Path) -> Result<()> {
    let file = std::fs::File::open(archive).map_err(Error::from)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| Error::EngineBinary {
        stage: "extract",
        details: format!("zip open: {e}"),
    })?;

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| Error::EngineBinary {
            stage: "extract",
            details: format!("zip entry {i}: {e}"),
        })?;
        // enclosed_name 防 .. 路径逃逸；不安全条目直接跳过
        let outpath = match entry.enclosed_name() {
            Some(p) => dest.join(p),
            None => {
                log::warn!("跳过不安全的 zip 条目: {}", entry.name());
                continue;
            }
        };

        if entry.is_dir() {
            std::fs::create_dir_all(&outpath).map_err(Error::from)?;
        } else {
            if let Some(parent) = outpath.parent() {
                std::fs::create_dir_all(parent).map_err(Error::from)?;
            }
            let mut outfile = std::fs::File::create(&outpath).map_err(Error::from)?;
            std::io::copy(&mut entry, &mut outfile).map_err(Error::from)?;
        }

        // Unix 平台保留可执行位
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&outpath, std::fs::Permissions::from_mode(mode))
                .map_err(Error::from)?;
        }
    }
    Ok(())
}

fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<()> {
    // llama.cpp 的 macOS / Linux tar.gz 内部包了一层 `llama-<tag>/` 目录，
    // 但 binary_relative_path 假设解压后是扁平布局（直接 dest/llama-server）。
    // 先解到临时子目录，再判断是否需要剥掉单层 wrapper，把真正的内容平铺到 dest。
    let temp = dest.join("__tar_extract_tmp");
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).map_err(Error::from)?;

    let file = std::fs::File::open(archive).map_err(Error::from)?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    // tar::Archive::unpack 自带防 .. 逃逸（默认 follow_symlinks(false)）
    tar.unpack(&temp).map_err(Error::from)?;

    // 收集 temp 顶层条目；只有一项且是目录 → 剥掉，把它的内容移到 dest
    let mut top: Vec<std::fs::DirEntry> = std::fs::read_dir(&temp)
        .map_err(Error::from)?
        .filter_map(|e| e.ok())
        .collect();
    let strip_root = top.len() == 1 && top[0].file_type().map(|t| t.is_dir()).unwrap_or(false);
    let move_from = if strip_root {
        let inner = top.remove(0).path();
        std::fs::read_dir(&inner)
            .map_err(Error::from)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect::<Vec<_>>()
    } else {
        top.into_iter().map(|e| e.path()).collect()
    };
    for src in move_from {
        let name = match src.file_name() {
            Some(n) => n.to_owned(),
            None => continue,
        };
        let dst = dest.join(&name);
        // 用户已经装过一次 → 同名文件存在，先删后 rename。rename 跨目录在同卷上是 O(1)。
        if dst.exists() {
            if dst.is_dir() {
                let _ = std::fs::remove_dir_all(&dst);
            } else {
                let _ = std::fs::remove_file(&dst);
            }
        }
        std::fs::rename(&src, &dst).map_err(Error::from)?;
    }
    let _ = std::fs::remove_dir_all(&temp);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::write::SimpleFileOptions;

    use super::*;
    use crate::download::fake::{FakeServer, RangeSupport};

    /// 装引擎的目录名。带点号：拼临时目录名时不能把点号后面的部分丢掉。
    const DIR: &str = "win-cuda-12.4-x64";

    /// 一个测试一个空文件夹，测完删掉。
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "hindsight-engine-binary-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn with_old_engine() -> Self {
            let root = Self::new();
            root.put("", &old_engine());
            root
        }

        /// 在引擎目录（名字后面加上 `suffix`）里放这些文件。
        fn put(&self, suffix: &str, files: &[(String, String)]) {
            let dir = self.0.join(format!("{DIR}{suffix}"));
            std::fs::create_dir_all(&dir).unwrap();
            for (name, content) in files {
                std::fs::write(dir.join(name), content).unwrap();
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 文件夹里的名字和内容，按名字排好序。子文件夹的内容记成空。
    fn files(dir: &Path) -> Vec<(String, String)> {
        let mut files: Vec<(String, String)> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read_to_string(e.path()).unwrap_or_default(),
                )
            })
            .collect();
        files.sort();
        files
    }

    fn owned(files: &[(&str, &str)]) -> Vec<(String, String)> {
        files
            .iter()
            .map(|(name, content)| (name.to_string(), content.to_string()))
            .collect()
    }

    /// 装好的旧引擎：主程序、版本号，还有一个新版里没有的文件。
    fn old_engine() -> Vec<(String, String)> {
        owned(&[
            (VERSION_FILE, "b1"),
            ("llama-server.exe", "old"),
            ("only-in-old.dll", "old"),
        ])
    }

    fn new_engine() -> Vec<(String, String)> {
        owned(&[
            (VERSION_FILE, "b2"),
            ("cudart64_12.dll", "new"),
            ("llama-server.exe", "new"),
        ])
    }

    fn zip_of(name: &str, content: &str) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(content.as_bytes()).unwrap();
        writer.finish().unwrap().into_inner()
    }

    /// 上次下载 engine.zip 时，已经下到 `bytes`。
    fn put_partial(root: &TempDir, bytes: &[u8]) {
        root.put(".new", &[]);
        let partial = root.0.join(format!("{DIR}.new/engine.zip.partial"));
        std::fs::write(partial, bytes).unwrap();
    }

    /// 服务器上放 `engine` 和一个好的 cudart.zip，把版本 b2 装进 `root`。
    /// 返回安装的结果，和停引擎那一刻引擎目录里的文件；没停过是 `None`。
    async fn update(
        root: &TempDir,
        engine: Vec<u8>,
        runtime: &str,
    ) -> (Result<()>, Option<Vec<(String, String)>>) {
        let server = FakeServer::start(
            vec![
                ("engine.zip", engine),
                ("cudart.zip", zip_of("cudart64_12.dll", "new")),
            ],
            RangeSupport::Followed,
        )
        .await;
        let assets: Vec<(String, String)> = ["engine.zip", runtime]
            .iter()
            .map(|name| (name.to_string(), server.url(name)))
            .collect();
        let dir = root.0.join(DIR);
        let mut at_stop = None;
        let result = install(
            &Mutex::new(()),
            &dir,
            Platform::WindowsX64Cuda12,
            "b2",
            &assets,
            async { at_stop = Some(if dir.exists() { files(&dir) } else { vec![] }) },
            |_, _, _| {},
        )
        .await;
        (result, at_stop)
    }

    /// 第二个包下载失败：旧引擎一个文件都不动，也不用停。
    #[tokio::test]
    async fn a_failed_download_keeps_the_installed_engine() {
        let root = TempDir::with_old_engine();

        let engine = zip_of("llama-server.exe", "new");
        let (result, at_stop) = update(&root, engine, "missing.zip").await;

        assert!(result.is_err());
        assert_eq!(files(&root.0.join(DIR)), old_engine());
        assert_eq!(at_stop, None);
    }

    /// 下载到的包解不开：旧引擎同样不动。
    #[tokio::test]
    async fn a_broken_archive_keeps_the_installed_engine() {
        let root = TempDir::with_old_engine();

        let (result, at_stop) = update(&root, vec![0xFF; 64], "cudart.zip").await;

        assert!(result.is_err());
        assert_eq!(files(&root.0.join(DIR)), old_engine());
        assert_eq!(at_stop, None);
    }

    /// 包能解开，但里面没有主程序，或者没有显卡运行库：旧引擎同样不动。
    #[tokio::test]
    async fn an_incomplete_package_keeps_the_installed_engine() {
        let root = TempDir::with_old_engine();

        let no_server = zip_of("readme.txt", "new");
        let (result, at_stop) = update(&root, no_server, "cudart.zip").await;
        assert!(result.is_err());
        assert_eq!(files(&root.0.join(DIR)), old_engine());
        assert_eq!(at_stop, None);

        let engine = zip_of("llama-server.exe", "new");
        let (result, at_stop) = update(&root, engine, "engine.zip").await;
        assert!(result.is_err());
        assert_eq!(files(&root.0.join(DIR)), old_engine());
        assert_eq!(at_stop, None);
    }

    /// 更新成功：整个目录换成新的，旧版独有的文件不留下，旁边也没有多余的目录，
    /// 上次没删掉的 `.old` 也清掉。
    /// 停引擎时旧目录还没动过：旧引擎还在运行的话，Windows 不让删它的文件，所以要先停再换。
    #[tokio::test]
    async fn an_update_replaces_the_whole_folder() {
        let root = TempDir::with_old_engine();
        root.put(".old", &owned(&[("only-in-old.dll", "older")]));

        let engine = zip_of("llama-server.exe", "new");
        let (result, at_stop) = update(&root, engine, "cudart.zip").await;

        result.unwrap();
        assert_eq!(files(&root.0.join(DIR)), new_engine());
        assert_eq!(files(&root.0), owned(&[(DIR, "")]));
        assert_eq!(at_stop, Some(old_engine()));
    }

    /// 上次新引擎已经备好、只是没换成：直接换，不再下载。服务器上没有好的包，一下载就会失败。
    #[tokio::test]
    async fn a_ready_engine_is_not_downloaded_again() {
        let root = TempDir::with_old_engine();
        root.put(".new", &new_engine());

        let (result, at_stop) = update(&root, vec![], "missing.zip").await;

        result.unwrap();
        assert_eq!(files(&root.0.join(DIR)), new_engine());
        assert_eq!(files(&root.0), owned(&[(DIR, "")]));
        assert_eq!(at_stop, Some(old_engine()));
    }

    /// 备好的是别的版本，或者缺了文件：不能用，重新下载。
    #[tokio::test]
    async fn an_unusable_ready_engine_is_downloaded_again() {
        for leftover in [
            [
                (VERSION_FILE, "b0"),
                ("cudart64_12.dll", "b0"),
                ("llama-server.exe", "b0"),
            ]
            .as_slice(),
            [(VERSION_FILE, "b2"), ("cudart64_12.dll", "new")].as_slice(),
        ] {
            let root = TempDir::with_old_engine();
            root.put(".new", &owned(leftover));

            let engine = zip_of("llama-server.exe", "new");
            let (result, _) = update(&root, engine, "cudart.zip").await;

            result.unwrap();
            assert_eq!(files(&root.0.join(DIR)), new_engine());
        }
    }

    /// 包解压到一半出错，主程序已经解出来了：不能当成备好的。再更新时没有网，旧引擎还是不动。
    #[tokio::test]
    async fn a_half_unpacked_engine_is_not_ready() {
        let root = TempDir::with_old_engine();
        let dir = root.0.join(DIR);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("llama-server.exe", options).unwrap();
        writer.write_all(b"new").unwrap();
        writer.start_file("ggml.dll", options).unwrap();
        writer.write_all(b"GOOD-BYTES").unwrap();
        let mut package = writer.finish().unwrap().into_inner();
        // 第二个文件的内容跟包里记的校验值对不上
        let at = package
            .windows(10)
            .position(|bytes| bytes == b"GOOD-BYTES")
            .unwrap();
        package[at..at + 10].copy_from_slice(b"BAD--BYTES");
        let server = FakeServer::start(vec![("engine.zip", package)], RangeSupport::Followed).await;

        for name in ["engine.zip", "missing.zip"] {
            let result = install(
                &Mutex::new(()),
                &dir,
                Platform::WindowsX64Cpu,
                "b2",
                &[(name.to_string(), server.url(name))],
                async {},
                |_, _, _| {},
            )
            .await;
            assert!(result.is_err());
            assert_eq!(files(&dir), old_engine());
        }
    }

    /// 卸载把三个目录都删掉。
    #[tokio::test]
    async fn an_uninstall_removes_all_folders() {
        let root = TempDir::with_old_engine();
        root.put(".new", &new_engine());
        root.put(".old", &old_engine());

        uninstall(&Mutex::new(()), &root.0.join(DIR), async {})
            .await
            .unwrap();

        assert_eq!(files(&root.0), vec![]);
    }

    /// 更新做到一半时，又来一次更新和一次卸载：都拒绝，也不去停引擎。先来的那次照样装好，
    /// 做完以后可以卸载。
    #[tokio::test]
    async fn refuses_a_second_change_while_one_is_running() {
        let root = TempDir::with_old_engine();
        root.put(".new", &new_engine());
        let dir = root.0.join(DIR);
        let changing = Mutex::new(());
        let mut second = Vec::new();

        install(
            &changing,
            &dir,
            Platform::WindowsX64Cuda12,
            "b2",
            &[],
            async {
                let stop = async { panic!("被拒绝的不该停引擎") };
                second.push(uninstall::<()>(&changing, &dir, stop).await);
                let stop = async { panic!("被拒绝的不该停引擎") };
                let p = Platform::WindowsX64Cuda12;
                second.push(
                    install::<_, ()>(&changing, &dir, p, "b2", &[], stop, |_, _, _| {}).await,
                );
            },
            |_, _, _| {},
        )
        .await
        .unwrap();

        assert!(matches!(
            second[..],
            [Err(Error::EngineUpdating), Err(Error::EngineUpdating)]
        ));
        assert_eq!(files(&dir), new_engine());
        uninstall(&changing, &dir, async {}).await.unwrap();
        assert_eq!(files(&root.0), vec![]);
    }

    /// 连上了，但服务器一直不回话：几分钟内就要报错，不能等到 30 分钟的总超时。
    /// 下载期间拿着锁，等多久，用户就有多久不能重试、不能卸载。
    #[tokio::test(start_paused = true)]
    async fn a_silent_server_does_not_block_updates_for_long() {
        let root = TempDir::with_old_engine();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/engine.zip", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok(connection) = listener.accept().await {
                open.push(connection);
            }
        });

        let started = tokio::time::Instant::now();
        let result = install(
            &Mutex::new(()),
            &root.0.join(DIR),
            Platform::WindowsX64Cpu,
            "b2",
            &[("engine.zip".to_string(), url)],
            async {},
            |_, _, _| {},
        )
        .await;

        assert!(result.is_err());
        let waited = started.elapsed();
        assert!(waited < Duration::from_secs(5 * 60), "等了 {waited:?}");
    }

    /// 停引擎返回的守卫，要等目录换好、删好才放开：放早了，引擎可能又启动起来，占住旧目录。
    /// 这期间别的更新和卸载也要一直被拒绝。
    #[tokio::test]
    async fn the_engine_stays_stopped_until_the_folders_are_done() {
        struct OnDrop<F: FnMut()>(F);
        impl<F: FnMut()> Drop for OnDrop<F> {
            fn drop(&mut self) {
                (self.0)();
            }
        }
        let root = TempDir::with_old_engine();
        root.put(".new", &new_engine());
        let dir = root.0.join(DIR);
        let changing = Mutex::new(());

        let refusing = || changing.try_lock().is_err();

        let mut at_release = None;
        install(
            &changing,
            &dir,
            Platform::WindowsX64Cuda12,
            "b2",
            &[],
            async { OnDrop(|| at_release = Some((files(&dir), refusing()))) },
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(at_release, Some((new_engine(), true)));

        let mut at_release = None;
        uninstall(&changing, &dir, async {
            OnDrop(|| at_release = Some((files(&root.0), refusing())))
        })
        .await
        .unwrap();
        assert_eq!(at_release, Some((vec![], true)));
    }

    /// `.old` 删不掉、卸载失败时，引擎还要完整。先删引擎的话，剩下的 `.old` 残骸
    /// 下次安装会被当成换到一半的旧引擎放回来。
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_failed_uninstall_keeps_the_engine() {
        use std::os::unix::fs::PermissionsExt;
        let root = TempDir::with_old_engine();
        root.put(".old", &old_engine());
        let locked = root.0.join(format!("{DIR}.old"));
        let set_mode = |mode| {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode)).unwrap()
        };

        set_mode(0o500);
        let result = uninstall(&Mutex::new(()), &root.0.join(DIR), async {}).await;
        set_mode(0o700);

        assert!(result.is_err());
        assert_eq!(files(&root.0.join(DIR)), old_engine());
    }

    /// 上次换到一半程序就退出了，旧引擎还在 `.old` 里：先放回原处。这次又下载失败，旧引擎照样能用。
    #[tokio::test]
    async fn an_interrupted_replace_gets_the_old_engine_back() {
        let root = TempDir::new();
        root.put(".old", &old_engine());

        let engine = zip_of("llama-server.exe", "new");
        let (result, _) = update(&root, engine, "missing.zip").await;

        assert!(result.is_err());
        assert_eq!(files(&root.0.join(DIR)), old_engine());
    }

    /// 没装过引擎时，直接装好。
    #[tokio::test]
    async fn installs_when_there_is_no_engine() {
        let root = TempDir::new();

        let engine = zip_of("llama-server.exe", "new");
        let (result, _) = update(&root, engine, "cudart.zip").await;

        result.unwrap();
        assert_eq!(files(&root.0.join(DIR)), new_engine());
    }

    /// 新目录放不上去：旧引擎放回原处。这里让 `new_dir` 不存在，改名就会一直失败。
    #[tokio::test(start_paused = true)]
    async fn a_failed_replace_puts_the_old_engine_back() {
        let root = TempDir::with_old_engine();
        let dir = root.0.join(DIR);

        let result = replace_dir(&root.0.join("not-there"), &dir).await;

        assert!(result.is_err());
        assert_eq!(files(&dir), old_engine());
        assert_eq!(files(&root.0), owned(&[(DIR, "")]));
    }

    /// 上次下到一半的包接着下。服务器上的前半段是坏的，只有接着下才拼得出好的包。
    #[tokio::test]
    async fn a_retry_continues_the_partial_download() {
        let root = TempDir::with_old_engine();
        let mut engine = zip_of("llama-server.exe", "new");
        let half = engine.len() / 2;
        put_partial(&root, &engine[..half]);
        engine[..half].fill(0xFF);

        let (result, _) = update(&root, engine, "cudart.zip").await;

        result.unwrap();
        assert_eq!(files(&root.0.join(DIR)), new_engine());
    }

    /// 上次刚下完、还没解压完程序就退出了：没有剩下的可以接着下，服务器回 416。这次要能装好。
    #[tokio::test]
    async fn a_retry_works_after_a_finished_download() {
        let root = TempDir::new();
        let engine = zip_of("llama-server.exe", "new");
        put_partial(&root, &engine);

        let (result, _) = update(&root, engine, "cudart.zip").await;

        result.unwrap();
        assert_eq!(files(&root.0.join(DIR)), new_engine());
    }

    /// macOS 和 Linux 的包是 tar.gz，里面多一层 `llama-<版本>/`，装好以后没有这一层。
    #[tokio::test]
    async fn installs_a_tar_gz_package() {
        let root = TempDir::new();
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o755);
        tar.append_data(&mut header, "llama-b2/llama-server", "new".as_bytes())
            .unwrap();
        let package = tar.into_inner().unwrap().finish().unwrap();
        let server =
            FakeServer::start(vec![("engine.tar.gz", package)], RangeSupport::Followed).await;

        install(
            &Mutex::new(()),
            &root.0.join(DIR),
            Platform::MacOSArm64Metal,
            "b2",
            &[("engine.tar.gz".to_string(), server.url("engine.tar.gz"))],
            async {},
            |_, _, _| {},
        )
        .await
        .unwrap();

        assert_eq!(
            files(&root.0.join(DIR)),
            owned(&[(VERSION_FILE, "b2"), ("llama-server", "new")])
        );
    }
}
