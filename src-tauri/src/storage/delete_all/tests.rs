//! Tests for local data cleanup, split into two groups: completeness and safety boundaries.
//!
//! Each test builds an isolated mock machine under the temp directory: `config` acts as both the
//! config directory and default data root (matching Windows/macOS); `data` acts as a custom data
//! root; any other directories represent user-owned locations.

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::json;

use super::*;

const ALL: DeleteScope = DeleteScope {
    user_data: true,
    ai_models: true,
};
const USER_DATA: DeleteScope = DeleteScope {
    user_data: true,
    ai_models: false,
};
const AI_MODELS: DeleteScope = DeleteScope {
    user_data: false,
    ai_models: true,
};

/// Temporary mock machine directory, cleaned up on drop.
struct Computer {
    base: PathBuf,
}

impl Computer {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "hindsight-delete-all-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&base).unwrap();
        Self { base }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.base.join(rel)
    }

    fn paths(&self) -> AppPaths {
        AppPaths {
            config_dir: Some(self.path("config")),
            data_root: self.path("data"),
            default_data_root: self.path("config"),
            protected_dirs: Vec::new(),
        }
    }

    fn touch(&self, rel: &str) -> PathBuf {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "x").unwrap();
        path
    }

    /// Creates a mock main database with `settings_store` and `activities.screenshot_path`.
    fn main_db(&self, rel: &str, settings: serde_json::Value, shots: &[PathBuf]) -> PathBuf {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE settings_store (id INTEGER PRIMARY KEY, data TEXT NOT NULL);
             CREATE TABLE activities (screenshot_path TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO settings_store (id, data) VALUES (1, ?1)",
            [settings.to_string()],
        )
        .unwrap();
        for shot in shots {
            conn.execute(
                "INSERT INTO activities (screenshot_path) VALUES (?1)",
                [shot.to_string_lossy()],
            )
            .unwrap();
        }
        path
    }

    /// Creates a mock memory database with `frames.path`.
    fn memory_db(&self, rel: &str, frames: &[PathBuf]) -> PathBuf {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE frames (path TEXT);")
            .unwrap();
        for frame in frames {
            conn.execute(
                "INSERT INTO frames (path) VALUES (?1)",
                [frame.to_string_lossy()],
            )
            .unwrap();
        }
        path
    }

    fn delete_with(&self, paths: &AppPaths, scope: DeleteScope) -> Vec<PathBuf> {
        delete_planned(&find_app_data(paths, scope))
    }

    fn delete(&self, scope: DeleteScope) -> Vec<PathBuf> {
        self.delete_with(&self.paths(), scope)
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn assert_gone(paths: &[PathBuf]) {
    for path in paths {
        assert!(!path.exists(), "expected to be deleted: {}", path.display());
    }
}

fn assert_kept(paths: &[PathBuf]) {
    for path in paths {
        assert!(path.exists(), "expected to be kept: {}", path.display());
    }
}

// ── Completeness ──────────────────────────────────────────────────────

#[test]
fn deletes_the_three_identity_files() {
    let pc = Computer::new("identity");
    let files = [
        pc.touch("config/device.json"),
        pc.touch("config/bootstrap.json"),
        pc.touch("config/active_user.json"),
        pc.touch("config/device.json.tmp"),
    ];

    assert_eq!(pc.delete(USER_DATA), Vec::<PathBuf>::new());

    assert_gone(&files);
    assert_gone(&[pc.path("config")]);
}

#[test]
fn deletes_every_account_database_with_its_side_files() {
    let pc = Computer::new("databases");
    let files = [
        pc.touch("data/hindsight.sqlite"),
        pc.touch("data/hindsight.sqlite-wal"),
        pc.touch("data/hindsight.sqlite-shm"),
        pc.touch("data/hindsight.webdav-23cc0b98dfc64390.sqlite"),
        pc.touch("data/hindsight.webdav-23cc0b98dfc64390.sqlite-journal"),
        pc.touch("data/hindsight-memory.sqlite"),
        pc.touch("data/hindsight-memory.webdav-23cc0b98dfc64390.sqlite-wal"),
        // Legacy DB left in the default data root before moving `data_root`.
        pc.touch("config/hindsight.sqlite"),
    ];

    pc.delete(USER_DATA);

    assert_gone(&files);
}

#[test]
fn deletes_side_files_that_appear_while_reading_a_database() {
    let pc = Computer::new("wal");
    let db = pc.main_db("data/hindsight.sqlite", json!({}), &[]);
    // 改成 WAL 模式后关闭连接：最后一个连接关闭时，SQLite 会删掉 -wal 和 -shm。
    Connection::open(&db)
        .unwrap()
        .execute_batch("PRAGMA journal_mode = WAL;")
        .unwrap();
    let side_files = [
        pc.path("data/hindsight.sqlite-wal"),
        pc.path("data/hindsight.sqlite-shm"),
    ];
    assert!(
        side_files.iter().all(|path| !path.exists()),
        "前提不成立：关闭连接后附属文件应该已经不在了"
    );

    assert_eq!(pc.delete(USER_DATA), Vec::<PathBuf>::new());

    assert_gone(&side_files);
    assert_gone(&[db, pc.path("data")]);
}

#[test]
fn deletes_the_folders_and_files_the_app_owns() {
    let pc = Computer::new("app-owned");
    let paths = [
        pc.touch("data/icons/code.png"),
        pc.touch("data/site-icons/example.png"),
        pc.touch("data/plugins/focus/manifest.json"),
        pc.touch("data/plugin-zips/focus.zip"),
        pc.touch("data/themes/dark/theme.json"),
        pc.touch("data/island.json"),
        pc.touch("data/settings_store.corrupt.json"),
        pc.touch("data/.screen_recording_requested"),
    ];

    pc.delete(USER_DATA);

    assert_gone(&paths);
    assert_gone(&[pc.path("data")]);
}

#[test]
fn deletes_screenshots_in_every_folder_it_knows() {
    let pc = Computer::new("screenshots");
    let old = pc.path("shots-old/2026-12-01/101010_123.jpg");
    let in_memory = pc.path("shots-mem/2026-12-02/111111_456.jpg");
    pc.main_db(
        "data/hindsight.sqlite",
        json!({ "screenshotPath": pc.path("shots-now") }),
        std::slice::from_ref(&old),
    );
    pc.memory_db(
        "data/hindsight-memory.sqlite",
        std::slice::from_ref(&in_memory),
    );
    let shots = [
        pc.touch("shots-old/2026-12-01/101010_123.jpg"),
        pc.touch("shots-mem/2026-12-02/111111_456.jpg"),
        pc.touch("data/screenshots/2026-12-03/121212_789.jpg"),
        pc.touch("shots-now/2026-12-04/131313_000.jpg"),
        // OS thumbnail cache inside image folders; must be removed so the date folder empties.
        pc.touch("shots-now/2026-12-04/Thumbs.db"),
    ];

    assert_eq!(pc.delete(USER_DATA), Vec::<PathBuf>::new());

    assert_gone(&shots);
    assert_gone(&[
        pc.path("shots-old"),
        pc.path("shots-mem"),
        pc.path("shots-now"),
        pc.path("data/screenshots"),
    ]);
}

#[test]
fn deletes_ai_models_in_the_default_and_chosen_folders() {
    let pc = Computer::new("ai-models");
    let db = pc.main_db(
        "data/hindsight.sqlite",
        json!({ "ai": { "modelsPath": pc.path("my-models") } }),
        &[],
    );
    let paths = [
        pc.touch("data/ai/models/qwen.gguf"),
        pc.touch("data/ai/models/qwen-mmproj.GGUF"),
        pc.touch("data/ai/models/next.gguf.partial"),
        pc.touch("my-models/llama.gguf"),
        pc.touch("my-models/half.gguf.importing"),
        pc.touch("data/ai/bin/llama-server"),
        pc.touch("data/ai/runtime/onnxruntime.dylib"),
        pc.touch("data/ai/ocr/v6/det.onnx"),
    ];

    assert_eq!(pc.delete(AI_MODELS), Vec::<PathBuf>::new());

    assert_gone(&paths);
    assert_gone(&[pc.path("data/ai"), pc.path("my-models")]);
    assert_kept(&[db]);
}

#[test]
fn leaves_nothing_of_a_default_install() {
    let pc = Computer::new("default-install");
    let paths = AppPaths {
        data_root: pc.path("config"),
        ..pc.paths()
    };
    pc.touch("config/device.json");
    pc.touch("config/bootstrap.json");
    pc.main_db("config/hindsight.sqlite", json!({}), &[]);
    pc.touch("config/icons/code.png");
    pc.touch("config/screenshots/2026-12-01/101010_123.jpg");
    pc.touch("config/ai/models/qwen.gguf");
    pc.touch("config/ai/ocr/v6/det.onnx");

    assert_eq!(pc.delete_with(&paths, ALL), Vec::<PathBuf>::new());

    assert_gone(&[pc.path("config")]);
}

// ── Safety boundaries ─────────────────────────────────────────────────

#[test]
fn deletes_only_the_kind_that_was_ticked() {
    let pc = Computer::new("only-user-data");
    let db = pc.touch("data/hindsight.sqlite");
    let model = pc.touch("data/ai/models/qwen.gguf");
    pc.delete(USER_DATA);
    assert_gone(&[db]);
    assert_kept(&[model]);

    let pc = Computer::new("only-ai-models");
    let db = pc.touch("data/hindsight.sqlite");
    let model = pc.touch("data/ai/models/qwen.gguf");
    pc.delete(AI_MODELS);
    assert_gone(&[model]);
    assert_kept(&[db]);
}

#[test]
fn keeps_files_it_does_not_recognise() {
    let pc = Computer::new("unknown-files");
    let files = [
        pc.touch("data/notes.txt"),
        pc.touch("data/hindsight-backup.sqlite"),
        pc.touch("data/hindsight.sqlite.bak"),
        pc.touch("data/photos/1.jpg"),
        pc.touch("config/notes.txt"),
    ];

    pc.delete(ALL);

    assert_kept(&files);
}

#[test]
fn keeps_files_that_are_not_screenshots() {
    let pc = Computer::new("not-screenshots");
    let files = [
        pc.touch("data/screenshots/2026-12-04/photo.jpg"),
        pc.touch("data/screenshots/2026-12-04/123.jpg"),
        pc.touch("data/screenshots/2026-12-04/131313_000.png"),
        pc.touch("data/screenshots/holiday/131313_000.jpg"),
        pc.touch("data/screenshots/131313_000.jpg"),
    ];

    pc.delete(USER_DATA);

    assert_kept(&files);
}

#[test]
fn keeps_other_files_in_a_model_folder() {
    let pc = Computer::new("model-folder");
    pc.main_db(
        "data/hindsight.sqlite",
        json!({ "ai": { "modelsPath": pc.path("my-models") } }),
        &[],
    );
    let files = [
        pc.touch("my-models/readme.txt"),
        pc.touch("my-models/sub/inner.gguf"),
    ];

    pc.delete(AI_MODELS);

    assert_kept(&files);
}

#[test]
fn keeps_a_personal_folder_even_when_empty() {
    let pc = Computer::new("personal-folder");
    let pictures = pc.path("Pictures");
    pc.main_db(
        "data/hindsight.sqlite",
        json!({ "screenshotPath": pictures }),
        &[],
    );
    let shot = pc.touch("Pictures/2026-12-01/101010_123.jpg");
    let paths = AppPaths {
        protected_dirs: vec![pictures.clone()],
        ..pc.paths()
    };

    pc.delete_with(&paths, USER_DATA);

    assert_gone(&[shot, pc.path("Pictures/2026-12-01")]);
    assert_kept(&[pictures]);
}

#[test]
fn does_not_empty_app_folders_inside_a_personal_data_folder() {
    let pc = Computer::new("personal-data-root");
    let home = pc.path("home");
    let db = pc.touch("home/hindsight.sqlite");
    let plugin = pc.touch("home/plugins/focus/manifest.json");
    let paths = AppPaths {
        data_root: home.clone(),
        protected_dirs: vec![home.clone()],
        ..pc.paths()
    };

    let leftovers = pc.delete_with(&paths, USER_DATA);

    assert_gone(&[db]);
    assert_kept(&[plugin, home.clone()]);
    assert_eq!(leftovers, vec![home.join("plugins")]);
}

#[test]
fn a_drive_root_counts_as_protected() {
    let pc = Computer::new("drive-root");
    assert!(pc.paths().is_protected(Path::new("/")));
    assert!(!pc.paths().is_protected(&pc.path("data")));
}

#[cfg(unix)]
#[test]
fn does_not_follow_links() {
    use std::os::unix::fs::symlink;

    let pc = Computer::new("links");
    let outside = [
        pc.touch("outside/2026-12-05/141414_000.jpg"),
        pc.touch("outside/keep.png"),
        pc.touch("outside/model.gguf"),
    ];
    fs::create_dir_all(pc.path("data/screenshots")).unwrap();
    fs::create_dir_all(pc.path("data/icons")).unwrap();
    fs::create_dir_all(pc.path("data/ai/models")).unwrap();
    symlink(
        pc.path("outside/2026-12-05"),
        pc.path("data/screenshots/2026-12-05"),
    )
    .unwrap();
    symlink(pc.path("outside"), pc.path("data/icons/link")).unwrap();
    symlink(
        pc.path("outside/model.gguf"),
        pc.path("data/ai/models/link.gguf"),
    )
    .unwrap();

    pc.delete(ALL);

    assert_kept(&outside);
}

#[cfg(unix)]
#[test]
fn skips_files_it_cannot_delete_and_reports_them() {
    use std::os::unix::fs::PermissionsExt;

    let pc = Computer::new("cannot-delete");
    let stuck = pc.touch("data/screenshots/2026-12-06/151515_000.jpg");
    let island = pc.touch("data/island.json");
    let date_dir = pc.path("data/screenshots/2026-12-06");
    fs::set_permissions(&date_dir, fs::Permissions::from_mode(0o555)).unwrap();

    let leftovers = pc.delete(USER_DATA);

    fs::set_permissions(&date_dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(leftovers, vec![stuck]);
    assert_gone(&[island]);
}

#[test]
fn delete_scope_comes_from_the_uninstaller_args() {
    let args = |list: &[&str]| -> Vec<String> { list.iter().map(|a| a.to_string()).collect() };

    assert_eq!(DeleteScope::from_args(&args(&["hindsight.exe"])), None);
    assert_eq!(
        DeleteScope::from_args(&args(&["hindsight.exe", DELETE_USER_DATA_ARG])),
        Some(USER_DATA)
    );
    assert_eq!(
        DeleteScope::from_args(&args(&["hindsight.exe", DELETE_AI_MODELS_ARG])),
        Some(AI_MODELS)
    );
    assert_eq!(
        DeleteScope::from_args(&args(&[
            "hindsight.exe",
            DELETE_USER_DATA_ARG,
            DELETE_AI_MODELS_ARG
        ])),
        Some(ALL)
    );
}
