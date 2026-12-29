//! ONNX Runtime 动态库的下载、安装和状态。
//!
//! OCR 用 ort 的 load-dynamic 在运行时加载这个库。它不打进安装包，用户要用 OCR 时才下载。
//! 库文件都取自 NuGet 包，只下载包里要的那几个文件的压缩数据，见 [`artifacts`]。
//!
//! 安装目录：`<data_root>/ai/runtime/`，和放 llama.cpp 的 `<data_root>/ai/bin/` 同级。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use flate2::read::DeflateDecoder;
use serde::Serialize;

use crate::ai::binary::DownloadPhase;
use crate::ai::download_sources::DownloadSources;
use crate::ai::platform::{self, Platform};
use crate::download::{self, Part};
use crate::error::{Error, Result};

const RUNTIME_SUBDIR: &str = "ai/runtime";

/// 安装目录里记版本号的文件。
const VERSION_FILE: &str = ".onnxruntime-version";

/// 当前 PIN 的 onnxruntime 版本。升级时，[`artifacts`] 清单里的地址、位置、大小、sha256 都要重查。
pub const PINNED_VERSION: &str = "1.22.0";

/// 每个请求最多 10 分钟。最大的一段约 10 MB，网速 30 KB/s 也下得完。
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// 给前端展示推理库安装状态。跟 [`super::binary::EngineBinaryStatus`] 平行。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    /// 清单里的文件是否都在安装目录里
    pub installed: bool,
    /// 已安装版本（来自版本标记文件）；不存在 = `None`
    pub installed_version: Option<String>,
    /// Hindsight 当前 PIN 的 onnxruntime 版本
    pub current_pin: String,
    /// 要下载的字节数
    pub estimated_bytes: u64,
}

/// 拉当前推理库安装状态。不联网。
pub fn status() -> Result<RuntimeStatus> {
    Ok(RuntimeStatus {
        installed: is_installed()?,
        installed_version: read_installed_version().ok(),
        current_pin: PINNED_VERSION.to_string(),
        estimated_bytes: packed_total(artifacts(platform::detect())),
    })
}

/// dylib 完整路径（不保证存在）。[`init_dylib_path`] 启动时调来设 `ORT_DYLIB_PATH`。
pub fn dylib_path() -> Result<PathBuf> {
    Ok(install_root()?.join(default_dylib_name()))
}

/// 启动时调用：把 lazy-download 落盘的 onnxruntime dylib 塞进 `ORT_DYLIB_PATH`，
/// 让 ort 的 load-dynamic feature 在 dlopen 时定位到正确路径（OCR 引擎依赖）。
///
/// 文件不存在 → 不设环境变量、log info 提示；OCR 首次调用会返回
/// [`Error::OnnxRuntimeMissing`]，前端弹框引导下载。
pub fn init_dylib_path() {
    let path = match dylib_path() {
        Ok(p) => p,
        Err(e) => {
            log::warn!("init_dylib_path: 算 dylib 路径失败: {e}");
            return;
        }
    };
    if path.exists() {
        std::env::set_var("ORT_DYLIB_PATH", &path);
        log::info!("ORT_DYLIB_PATH = {}", path.display());
    } else {
        log::info!(
            "onnxruntime 未安装（{}）；首次使用 OCR 时会引导下载",
            path.display()
        );
    }
}

/// 清单里的文件是不是都在安装目录里。
///
/// Windows 上旧版装的是 CPU 构建，没有 DirectML.dll，所以算没装，重下一次就换成 DirectML 构建。
pub fn is_installed() -> Result<bool> {
    Ok(is_installed_in(
        &install_root()?,
        artifacts(platform::detect()),
    ))
}

/// 装好了，而且就是 [`PINNED_VERSION`]。读不出状态时返回 `false`。
pub fn is_current() -> bool {
    status().is_ok_and(|s| s.installed && s.installed_version.as_deref() == Some(PINNED_VERSION))
}

/// 当前平台要用的 NuGet 包的官方地址。
pub fn packages() -> Vec<&'static str> {
    artifacts(platform::detect())
        .iter()
        .map(|a| a.package)
        .collect()
}

/// 用 `files` 里用户自己下载好的 NuGet 包，安装当前平台的 ONNX Runtime。
///
/// [`packages`] 列的包要一次给齐，缺一个就返回 [`Error::OcrFilesMissing`]，什么都不装。
///
/// `stop_worker` 停掉识别进程，见 [`download`]。
pub async fn import<G>(files: &[PathBuf], stop_worker: impl Future<Output = G>) -> Result<()> {
    install_from_files(
        &install_root()?,
        artifacts(platform::detect()),
        files,
        stop_worker,
    )
    .await
}

/// 下载并安装当前平台的 ONNX Runtime。
///
/// `progress` 的阶段和 [`super::binary::download`] 一样，只是没有 `Verifying`：
/// sha256 在下载时就核对了。
///
/// `stop_worker` 停掉识别进程，返回的守卫活着时它不会再起来：新文件要盖掉旧的 dll，
/// 理由同 [`delete`]。下载完、要换文件了才执行它。下载时就停的话，网络卡住会让识别
/// 和 [`import`] 一直等。
pub async fn download<F, G>(
    sources: &DownloadSources,
    stop_worker: impl Future<Output = G>,
    progress: F,
) -> Result<()>
where
    F: FnMut(DownloadPhase, u64, Option<u64>) + Send,
{
    install(
        &install_root()?,
        artifacts(platform::detect()),
        sources,
        stop_worker,
        progress,
    )
    .await
}

/// 删除推理库安装目录。
///
/// 调用方要先停掉识别进程（[`crate::ai::ocr_supervisor::OcrSupervisor::stop_worker`]）：
/// Windows 不让删正在被加载的 dll。
pub async fn delete() -> Result<()> {
    let dir = install_root()?;
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| Error::EngineBinary {
            stage: "cleanup",
            details: format!("remove_dir_all 失败: path={} err={e}", dir.display()),
        })?;
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────
//  内部辅助
// ─────────────────────────────────────────────────────────

/// 组件里的一个文件：在哪个 NuGet 包的哪一段，装成什么名字。
///
/// 位置和大小是从包的 zip 目录里读出来的。NuGet 包发布后不能再改，所以可以写死。
/// 这几个文件在包里都用 deflate 压缩。
struct Artifact {
    /// NuGet 包的官方地址，换镜像交给 [`DownloadSources::url`]
    package: &'static str,
    /// 压缩数据在包里的位置
    offset: u64,
    /// 压缩数据的字节数，也就是要下载的字节数
    packed_size: u64,
    /// 压缩数据的 sha256
    sha256: &'static str,
    /// 装进安装目录用的文件名
    dest: &'static str,
}

impl Artifact {
    /// 压缩数据是包的哪一段。
    fn part(&self) -> Part {
        Part::Range {
            offset: self.offset,
            len: self.packed_size,
        }
    }
}

const ORT_PACKAGE: &str = "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.22.0/microsoft.ml.onnxruntime.1.22.0.nupkg";
const ORT_DIRECTML_PACKAGE: &str = "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime.directml/1.22.0/microsoft.ml.onnxruntime.directml.1.22.0.nupkg";
/// ORT_DIRECTML_PACKAGE 依赖的 DirectML 版本，见它的 nuspec。
const DIRECTML_PACKAGE: &str = "https://api.nuget.org/v3-flatcontainer/microsoft.ai.directml/1.15.4/microsoft.ai.directml.1.15.4.nupkg";

/// Windows 用 DirectML 构建，OCR 才能用显卡。DirectML.dll 要和 onnxruntime.dll 放在
/// 同一个目录：onnxruntime.dll 加载它时先找自己所在的目录。
const WINDOWS_X64: &[Artifact] = &[
    // runtimes/win-x64/native/onnxruntime.dll
    Artifact {
        package: ORT_DIRECTML_PACKAGE,
        offset: 6_420_478,
        packed_size: 6_012_473,
        sha256: "561ae9b2618dba12f2d493c16039b3c36e6ca2c690ffe106c3ccd03489aeee45",
        dest: "onnxruntime.dll",
    },
    // bin/x64-win/DirectML.dll。包里还有 xbox 版和 Debug 版，要的是这个
    Artifact {
        package: DIRECTML_PACKAGE,
        offset: 142_873_434,
        packed_size: 9_332_741,
        sha256: "d0c0798ed5a3cfb114b590c99ca3c1062a45da1517b2bf5aab1dff9d60691bdd",
        dest: "DirectML.dll",
    },
];

const LINUX_X64: &[Artifact] = &[
    // runtimes/linux-x64/native/libonnxruntime.so
    Artifact {
        package: ORT_PACKAGE,
        offset: 79_669_155,
        packed_size: 7_640_849,
        sha256: "d052b38a3c6dd5cf45a1e78e2a10c8dded1be07fd52801ca702ab01f576b5e51",
        dest: "libonnxruntime.so",
    },
];

const MACOS_ARM64: &[Artifact] = &[
    // runtimes/osx-arm64/native/libonnxruntime.dylib
    Artifact {
        package: ORT_PACKAGE,
        offset: 87_311_850,
        packed_size: 9_345_582,
        sha256: "68facd11a749d7e95994fab07641cc4329f5f623573158a5662931bd98cfe380",
        dest: "libonnxruntime.dylib",
    },
];

const MACOS_X64: &[Artifact] = &[
    // runtimes/osx-x64/native/libonnxruntime.dylib
    Artifact {
        package: ORT_PACKAGE,
        offset: 96_657_506,
        packed_size: 10_890_575,
        sha256: "3301f125246da6042c633a478b05e1399255fff3222bb8b56ea0c88f04f517f3",
        dest: "libonnxruntime.dylib",
    },
];

/// 平台要装的文件。
fn artifacts(p: Platform) -> &'static [Artifact] {
    match p {
        Platform::WindowsX64Cpu | Platform::WindowsX64Cuda12 | Platform::WindowsX64Cuda13 => {
            WINDOWS_X64
        }
        Platform::LinuxX64Cpu => LINUX_X64,
        Platform::MacOSArm64Metal => MACOS_ARM64,
        Platform::MacOSX64 => MACOS_X64,
    }
}

/// 要下载的字节数。
fn packed_total(artifacts: &[Artifact]) -> u64 {
    artifacts.iter().map(|a| a.packed_size).sum()
}

/// `dir` 里有没有 `artifacts` 的全部文件。
fn is_installed_in(dir: &Path, artifacts: &[Artifact]) -> bool {
    artifacts.iter().all(|a| dir.join(a.dest).exists())
}

/// 把 `artifacts` 装进 `dir`：全部下载、核对完才写文件，版本号最后写。
///
/// 下载或解压出错时，`dir` 里已装的文件不变。
async fn install<F, G>(
    dir: &Path,
    artifacts: &[Artifact],
    sources: &DownloadSources,
    stop_worker: impl Future<Output = G>,
    mut progress: F,
) -> Result<()>
where
    F: FnMut(DownloadPhase, u64, Option<u64>),
{
    let total = packed_total(artifacts);
    progress(DownloadPhase::Downloading, 0, Some(total));

    // 1. 下载。出错时磁盘上什么都还没写
    let client = reqwest::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .build()?;
    let mut packed = Vec::with_capacity(artifacts.len());
    let mut done = 0;
    for a in artifacts {
        let url = sources.url(a.package)?;
        packed.push(
            download::fetch(&client, &url, a.part(), a.sha256, |n| {
                progress(DownloadPhase::Downloading, done + n, Some(total))
            })
            .await?,
        );
        done += a.packed_size;
    }

    // 2. 解压，换上新文件
    progress(DownloadPhase::Extracting, total, Some(total));
    let _stopped = stop_worker.await;
    install_packed(dir, artifacts, packed).await?;
    progress(DownloadPhase::Done, 0, None);
    Ok(())
}

/// 从 `files` 里找齐 `artifacts` 的包，装进 `dir`。
///
/// 缺一个包就报错，`dir` 里已装的文件不变。不能只装找到的：旧版留下的 CPU 构建
/// 加上新的 DirectML.dll，会被 [`is_installed_in`] 当成装好了。
async fn install_from_files<G>(
    dir: &Path,
    artifacts: &[Artifact],
    files: &[PathBuf],
    stop_worker: impl Future<Output = G>,
) -> Result<()> {
    let mut packed = Vec::with_capacity(artifacts.len());
    let mut missing = Vec::new();
    for a in artifacts {
        match download::find_in_files(files, a.part(), a.sha256).await? {
            Some(bytes) => packed.push(bytes),
            None => missing.push(a.package.to_string()),
        }
    }
    if !missing.is_empty() {
        return Err(Error::OcrFilesMissing(missing));
    }
    let _stopped = stop_worker.await;
    install_packed(dir, artifacts, packed).await
}

/// 把核对过的压缩数据装进 `dir`，和 `artifacts` 一一对应。版本号最后写：有它才算装完。
///
/// 解压出错时，`dir` 里已装的文件不变，也不留 .partial。
async fn install_packed(dir: &Path, artifacts: &[Artifact], packed: Vec<Vec<u8>>) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let placed = place(dir, artifacts, packed).await;
    if placed.is_err() {
        for a in artifacts {
            let _ = std::fs::remove_file(partial_path(dir, a));
        }
    }
    placed?;
    std::fs::write(dir.join(VERSION_FILE), PINNED_VERSION)?;
    Ok(())
}

/// 把压缩数据解压成 `<dest>.partial`，全部写完再逐个改名成 `dest`。
async fn place(dir: &Path, artifacts: &[Artifact], packed: Vec<Vec<u8>>) -> Result<()> {
    let jobs: Vec<(PathBuf, Vec<u8>)> = artifacts
        .iter()
        .map(|a| partial_path(dir, a))
        .zip(packed)
        .collect();
    // 解压几十 MB 要占住 CPU 一阵，放到跑阻塞任务的线程上
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        for (path, bytes) in jobs {
            let mut file = std::fs::File::create(&path)?;
            std::io::copy(&mut DeflateDecoder::new(bytes.as_slice()), &mut file)?;
        }
        Ok(())
    })
    .await
    .map_err(std::io::Error::other)??;

    // 先删版本号：改名中途失败时，下次会重装
    let _ = std::fs::remove_file(dir.join(VERSION_FILE));
    for a in artifacts {
        std::fs::rename(partial_path(dir, a), dir.join(a.dest))?;
    }
    Ok(())
}

fn partial_path(dir: &Path, a: &Artifact) -> PathBuf {
    dir.join(format!("{}.partial", a.dest))
}

/// 库文件在安装目录里的名字，要和清单里库文件的 `dest` 一致。
fn default_dylib_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    }
}

fn install_root() -> Result<PathBuf> {
    Ok(crate::storage::db_path_dir()?.join(RUNTIME_SUBDIR))
}

fn read_installed_version() -> Result<String> {
    let s = std::fs::read_to_string(install_root()?.join(VERSION_FILE))?;
    Ok(s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use sha2::{Digest, Sha256};
    use zip::write::SimpleFileOptions;
    use zip::CompressionMethod;

    use super::*;
    use crate::download::fake::{FakeServer, RangeSupport};

    const ALL_PLATFORMS: [Platform; 6] = [
        Platform::WindowsX64Cpu,
        Platform::WindowsX64Cuda12,
        Platform::WindowsX64Cuda13,
        Platform::LinuxX64Cpu,
        Platform::MacOSArm64Metal,
        Platform::MacOSX64,
    ];

    /// 一个测试一个空文件夹，测完删掉。
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "hindsight-onnx-runtime-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 文件夹里的文件名，排好序。
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// 清单的字段是 `&'static str`，测试里拼出来的地址和哈希要放到静态内存里。
    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    fn sha256_of(bytes: &[u8]) -> &'static str {
        leak(format!("{:x}", Sha256::digest(bytes)))
    }

    /// 随机字节，种子不同内容不同。
    fn noise(seed: u64, len: usize) -> Vec<u8> {
        use rand::{RngCore, SeedableRng};
        let mut bytes = vec![0; len];
        rand::rngs::StdRng::seed_from_u64(seed).fill_bytes(&mut bytes);
        bytes
    }

    /// 造一个包：`file` 用 deflate 压进去，前后各放 100 KB 不相干的数据。
    /// 返回包，和装 `file` 用的清单条目。条目的 `package` 要等服务器起来以后再填。
    fn package(file: &[u8], dest: &'static str) -> (Vec<u8>, Artifact) {
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("before.bin", stored).unwrap();
        writer.write_all(&noise(1, 100_000)).unwrap();
        writer.start_file("native/wanted", deflated).unwrap();
        writer.write_all(file).unwrap();
        writer.start_file("after.bin", stored).unwrap();
        writer.write_all(&noise(2, 100_000)).unwrap();
        let zip = writer.finish().unwrap().into_inner();

        let (offset, packed_size) = {
            let mut archive = zip::ZipArchive::new(Cursor::new(&zip)).unwrap();
            let wanted = archive.by_name("native/wanted").unwrap();
            (wanted.data_start(), wanted.compressed_size())
        };
        let packed = &zip[offset as usize..(offset + packed_size) as usize];
        let artifact = Artifact {
            package: "",
            offset,
            packed_size,
            sha256: sha256_of(packed),
            dest,
        };
        (zip, artifact)
    }

    /// 放着两个包的假服务器，装两个包里文件的清单，和这两个文件的内容。
    /// 服务器上还有 `broken.nupkg`：16 个字节，不是合法的 deflate 数据。
    async fn fixture() -> (FakeServer, Vec<Artifact>, [Vec<u8>; 2]) {
        let files = [noise(10, 300_000), noise(11, 200_000)];
        let (first, mut a) = package(&files[0], "onnxruntime.dll");
        let (second, mut b) = package(&files[1], "DirectML.dll");
        let server = FakeServer::start(
            vec![
                ("first.nupkg", first),
                ("second.nupkg", second),
                ("broken.nupkg", vec![0xFF; 16]),
            ],
            RangeSupport::Followed,
        )
        .await;
        a.package = leak(server.url("first.nupkg"));
        b.package = leak(server.url("second.nupkg"));
        (server, vec![a, b], files)
    }

    /// 用官方源把 `artifacts` 装进 `dir`，不看进度。
    async fn install_to(dir: &Path, artifacts: &[Artifact]) -> Result<()> {
        install(
            dir,
            artifacts,
            &DownloadSources::default(),
            std::future::ready(()),
            |_, _, _| {},
        )
        .await
    }

    /// 在 `dir` 里放一份旧的安装：只有 onnxruntime.dll，版本 1.21.0。
    fn old_install(dir: &Path) {
        std::fs::write(dir.join("onnxruntime.dll"), b"old dll").unwrap();
        std::fs::write(dir.join(VERSION_FILE), "1.21.0").unwrap();
    }

    /// `dir` 里还是 [`old_install`] 放的那些，没有多出别的文件。
    fn assert_old_install(dir: &Path) {
        assert_eq!(names(dir), [".onnxruntime-version", "onnxruntime.dll"]);
        assert_eq!(
            std::fs::read(dir.join("onnxruntime.dll")).unwrap(),
            b"old dll"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(VERSION_FILE)).unwrap(),
            "1.21.0"
        );
    }

    /// 假的停止守卫。放开得太早，识别进程会重新起来，Windows 上就换不了 dll，
    /// 所以放开时版本号（最后写的文件）必须已经写好。
    struct HeldUntilInstalled<'a>(&'a Path);

    impl Drop for HeldUntilInstalled<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                return;
            }
            let version = std::fs::read_to_string(self.0.join(VERSION_FILE)).unwrap_or_default();
            assert_eq!(version, PINNED_VERSION, "文件没换完就放开了识别进程");
        }
    }

    /// 用户下载好的两个包，存在 `dir` 里，文件名都不是原来的。
    /// 返回它们的路径、装包里文件的清单，和这两个文件的内容。
    fn downloaded_packages(dir: &Path) -> (Vec<PathBuf>, Vec<Artifact>, [Vec<u8>; 2]) {
        let files = [noise(10, 300_000), noise(11, 200_000)];
        let (first, mut a) = package(&files[0], "onnxruntime.dll");
        let (second, mut b) = package(&files[1], "DirectML.dll");
        a.package = "https://api.nuget.org/first.nupkg";
        b.package = "https://api.nuget.org/second.nupkg";
        let paths = vec![dir.join("renamed (1).zip"), dir.join("no-extension")];
        std::fs::write(&paths[0], first).unwrap();
        std::fs::write(&paths[1], second).unwrap();
        (paths, vec![a, b], files)
    }

    // #470：从本地文件装出来的，和下载装出来的一样。不看文件名和顺序，混进别的文件也不影响。
    #[tokio::test]
    async fn installs_from_files_the_user_downloaded() {
        let (downloads, dir) = (TempDir::new(), TempDir::new());
        let (mut paths, artifacts, files) = downloaded_packages(&downloads.0);
        paths.reverse();
        let unrelated = downloads.0.join("unrelated.txt");
        std::fs::write(&unrelated, b"short").unwrap();
        paths.insert(0, unrelated);
        paths.insert(0, downloads.0.join("deleted-since.nupkg"));

        old_install(&dir.0);
        let mut stopped = false;
        let stop_worker = async {
            assert_old_install(&dir.0);
            stopped = true;
            HeldUntilInstalled(&dir.0)
        };

        install_from_files(&dir.0, &artifacts, &paths, stop_worker)
            .await
            .unwrap();

        assert!(stopped, "换文件之前要停识别进程");

        assert_eq!(
            names(&dir.0),
            [".onnxruntime-version", "DirectML.dll", "onnxruntime.dll"]
        );
        assert_eq!(
            std::fs::read(dir.0.join("onnxruntime.dll")).unwrap(),
            files[0]
        );
        assert_eq!(std::fs::read(dir.0.join("DirectML.dll")).unwrap(), files[1]);
        assert_eq!(
            std::fs::read_to_string(dir.0.join(VERSION_FILE)).unwrap(),
            PINNED_VERSION
        );
    }

    // #470：少选一个包：报错只说缺的那个，一个文件也不装。
    // 装了的话，旧版的 CPU 构建加上新的 DirectML.dll 会被当成装好了。
    #[tokio::test]
    async fn a_missing_package_leaves_the_install_as_it_was() {
        let (downloads, dir) = (TempDir::new(), TempDir::new());
        let (paths, artifacts, _) = downloaded_packages(&downloads.0);
        old_install(&dir.0);

        // 什么都不换，就不该打断正在进行的识别
        let stop_worker = async { panic!("缺包时不该停识别进程") };
        let err = install_from_files(&dir.0, &artifacts, &paths[1..], stop_worker)
            .await
            .unwrap_err();

        assert!(err.to_string().starts_with("[OCR_FILES_MISSING]"), "{err}");
        assert!(
            matches!(&err, Error::OcrFilesMissing(urls) if *urls == [artifacts[0].package]),
            "{err}"
        );
        assert_old_install(&dir.0);
    }

    // #470：包没下载完：当成没选，已装的文件不变。
    #[tokio::test]
    async fn a_half_downloaded_package_counts_as_missing() {
        let (downloads, dir) = (TempDir::new(), TempDir::new());
        let (paths, artifacts, _) = downloaded_packages(&downloads.0);
        let whole = std::fs::read(&paths[0]).unwrap();
        std::fs::write(&paths[0], &whole[..whole.len() / 2]).unwrap();
        old_install(&dir.0);

        let err = install_from_files(&dir.0, &artifacts, &paths, std::future::ready(()))
            .await
            .unwrap_err();

        assert!(
            matches!(&err, Error::OcrFilesMissing(urls) if *urls == [artifacts[0].package]),
            "{err}"
        );
        assert_old_install(&dir.0);
    }

    // #470：下载时不停识别进程，全部下载完、要换文件了才停。
    // 停着识别进程就占着它的锁：网络卡住的下载会让本地导入一直等。
    #[tokio::test]
    async fn the_worker_is_stopped_after_the_download_and_before_the_files_change() {
        let (server, artifacts, _) = fixture().await;
        let dir = TempDir::new();
        old_install(&dir.0);
        let mut stopped = false;

        let stop_worker = async {
            assert_eq!(server.sent() as u64, packed_total(&artifacts));
            assert_old_install(&dir.0);
            stopped = true;
            HeldUntilInstalled(&dir.0)
        };
        install(
            &dir.0,
            &artifacts,
            &DownloadSources::default(),
            stop_worker,
            |_, _, _| {},
        )
        .await
        .unwrap();

        assert!(stopped);
    }

    // 验收 2：所有文件都从 NuGet 取，不访问 GitHub。
    #[test]
    fn every_artifact_comes_from_nuget() {
        for p in ALL_PLATFORMS {
            for a in artifacts(p) {
                assert!(
                    a.package
                        .starts_with("https://api.nuget.org/v3-flatcontainer/"),
                    "{}",
                    a.package
                );
            }
        }
    }

    // 验收 10、11：Windows 下载不超过 16 MiB，Linux 不超过 8 MiB。
    #[test]
    fn downloads_stay_under_the_limits() {
        assert!(packed_total(artifacts(Platform::WindowsX64Cpu)) <= 16 << 20);
        assert!(packed_total(artifacts(Platform::LinuxX64Cpu)) <= 8 << 20);
    }

    // `dylib_path` 指的文件要在清单里，不然装好了也找不到库。
    #[test]
    fn the_library_is_one_of_the_artifacts() {
        assert!(artifacts(platform::detect())
            .iter()
            .any(|a| a.dest == default_dylib_name()));
    }

    // 验收 9：已经装好 1.22.0 的 Windows 用户不用重下。旧版只有 onnxruntime.dll，算没装。
    #[test]
    fn an_install_with_every_file_needs_no_download() {
        let dir = TempDir::new();

        std::fs::write(dir.0.join("onnxruntime.dll"), b"dll").unwrap();
        assert!(!is_installed_in(&dir.0, WINDOWS_X64));

        std::fs::write(dir.0.join("DirectML.dll"), b"dll").unwrap();
        assert!(is_installed_in(&dir.0, WINDOWS_X64));
    }

    // 验收 1：只下载两个文件的压缩数据。装好的文件和原件逐字节相同，最后写版本号。
    #[tokio::test]
    async fn installs_only_the_packed_parts() {
        let (server, artifacts, files) = fixture().await;
        let dir = TempDir::new();

        install_to(&dir.0, &artifacts).await.unwrap();

        assert_eq!(
            names(&dir.0),
            [".onnxruntime-version", "DirectML.dll", "onnxruntime.dll"]
        );
        assert_eq!(
            std::fs::read(dir.0.join("onnxruntime.dll")).unwrap(),
            files[0]
        );
        assert_eq!(std::fs::read(dir.0.join("DirectML.dll")).unwrap(), files[1]);
        assert_eq!(
            std::fs::read_to_string(dir.0.join(VERSION_FILE)).unwrap(),
            PINNED_VERSION
        );
        assert_eq!(server.sent() as u64, packed_total(&artifacts));
    }

    // 验收 8：进度第一次就带总量，每次的总量都一样，下载的最后一次正好走到总量。
    #[tokio::test]
    async fn progress_has_the_total_from_the_start() {
        let (_server, artifacts, _) = fixture().await;
        let dir = TempDir::new();
        let mut seen = Vec::new();

        install(
            &dir.0,
            &artifacts,
            &DownloadSources::default(),
            std::future::ready(()),
            |phase, done, total| seen.push((phase, done, total)),
        )
        .await
        .unwrap();

        let total = Some(packed_total(&artifacts));
        let downloading: Vec<_> = seen
            .iter()
            .filter(|(phase, _, _)| matches!(phase, DownloadPhase::Downloading))
            .collect();
        assert_eq!(downloading[0].1, 0, "{seen:?}");
        assert!(downloading.iter().all(|(_, _, t)| *t == total), "{seen:?}");
        assert_eq!(Some(downloading.last().unwrap().1), total, "{seen:?}");
        assert!(matches!(seen.last(), Some((DownloadPhase::Done, _, _))));
    }

    // 验收 5：一个文件下载的内容不对：报错，已装的文件和版本号都不变。
    #[tokio::test]
    async fn a_bad_download_leaves_the_install_as_it_was() {
        let (_server, mut artifacts, _) = fixture().await;
        artifacts[1].sha256 = sha256_of(b"something else");
        let dir = TempDir::new();
        old_install(&dir.0);

        let err = install_to(&dir.0, &artifacts).await.unwrap_err();

        assert!(err.to_string().starts_with("[CHECKSUM_MISMATCH]"), "{err}");
        assert_old_install(&dir.0);
    }

    // 验收 5：下载对了但解不开：报错，已装的文件和版本号都不变，也不留 .partial。
    #[tokio::test]
    async fn a_file_that_cannot_be_unpacked_leaves_the_install_as_it_was() {
        let (server, mut artifacts, _) = fixture().await;
        artifacts[1] = Artifact {
            package: leak(server.url("broken.nupkg")),
            offset: 0,
            packed_size: 16,
            sha256: sha256_of(&[0xFF; 16]),
            dest: "DirectML.dll",
        };
        let dir = TempDir::new();
        old_install(&dir.0);

        install_to(&dir.0, &artifacts).await.unwrap_err();

        assert_old_install(&dir.0);
    }
}
