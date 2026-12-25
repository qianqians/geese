//! 工程文件监听与热重载事件分类。
//!
//! 用 `asset::hot_reload::HotReloadManager`（notify）监听 `<project>/assets`：
//! 变更路径按类型归类成 [`HotReloadBatch`]，由 `GameState::poll_hot_reload` 决定重载什么。
//!
//! 开启方式：环境变量 `GEESE_WATCH=1`（`geese run --watch` 会把它传给子进程）。
//! 未开启时不创建 watcher。
//!
//! 着色器 `.wesl` 由 `render::shader` 自己的 watcher 处理（generation 变更 → 重建 pipeline），
//! 不在这里重复处理。

use std::path::{Path, PathBuf};

use asset::hot_reload::HotReloadManager;

/// 开启监听的环境变量名。
pub const WATCH_ENV: &str = "GEESE_WATCH";

/// `GEESE_WATCH` 是否表示开启（`1`/`true`/`yes`/`on`，忽略大小写与空白）。
pub fn watch_enabled_from_env() -> bool {
    std::env::var(WATCH_ENV)
        .ok()
        .is_some_and(|value| parse_flag(&value))
}

/// 解析环境变量里的开关值。
pub fn parse_flag(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// 一次监听到的变更批次。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HotReloadBatch {
    /// 变更文件（相对工程根，`/` 分隔；用于日志）。
    pub changed: Vec<String>,
    /// `.material.json` 或贴图变化 → 重载材质库。
    pub materials: bool,
    /// 当前场景文件 / glTF / prefab 变化 → 重载场景。
    pub scene: bool,
    /// `.py` 脚本变化 → 重新实例化 behavior。
    pub scripts: bool,
    /// `assets/ui/*.ui.json` 变化 → 重新加载 HUD 文档。
    pub ui: bool,
}

impl HotReloadBatch {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty()
    }

    /// 有需要真正应用的重载动作吗（纯无关文件变化时为 false）。
    pub fn has_actions(&self) -> bool {
        self.materials || self.scene || self.scripts || self.ui
    }
}

/// 工程 `assets/` 的监听器。
pub struct ProjectWatcher {
    manager: HotReloadManager,
    project_root: PathBuf,
}

impl ProjectWatcher {
    /// 开始监听 `<project_root>/assets` 与 `<project_root>/scripts`（递归）。
    ///
    /// 扩展名按路径后缀过滤：`.material.json` / `.scene.json` 的扩展名是 `json`。
    /// 场景里引用的脚本在 `scripts/` 下（不在 `assets/` 里），所以脚本目录也要监听。
    pub fn start(project_root: &Path) -> Result<Self, String> {
        Self::start_with_dirs(project_root, &[])
    }

    /// 同 [`Self::start`]，并额外监听 `extra_dirs`（例如场景里声明的其它脚本目录）。
    /// 不存在的目录会被忽略。
    pub fn start_with_dirs(
        project_root: &Path,
        extra_dirs: &[PathBuf],
    ) -> Result<Self, String> {
        let assets = project_root.join("assets");
        if !assets.is_dir() {
            return Err(format!("找不到 assets 目录：{}", assets.display()));
        }
        let mut dirs = vec![assets];
        let scripts = project_root.join("scripts");
        if scripts.is_dir() {
            dirs.push(scripts);
        }
        for dir in extra_dirs {
            if dir.is_dir() && !dirs.contains(dir) {
                dirs.push(dir.clone());
            }
        }
        let mut manager = HotReloadManager::new();
        manager
            .enable(
                &dirs,
                &["json", "py", "png", "jpg", "jpeg", "gltf", "glb"],
            )
            .map_err(|error| format!("启动文件监听失败：{error}"))?;
        Ok(Self {
            manager,
            project_root: project_root.to_path_buf(),
        })
    }

    /// 轮询变更并按当前场景分类。
    pub fn poll(&mut self, scene_file: &str) -> HotReloadBatch {
        let paths = self.manager.poll_changes();
        classify_changes(&self.project_root, scene_file, &paths)
    }
}

/// 把变更路径分类成重载批次（纯函数，便于单测）。
pub fn classify_changes(
    project_root: &Path,
    scene_file: &str,
    changed: &[PathBuf],
) -> HotReloadBatch {
    let current_scene = normalize_rel(scene_file);
    let mut batch = HotReloadBatch::default();
    for path in changed {
        let rel = path
            .strip_prefix(project_root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let rel = rel.trim_start_matches("./").to_string();
        if rel.is_empty() {
            continue;
        }
        batch.changed.push(rel.clone());
        let lower = rel.to_ascii_lowercase();
        if lower.ends_with(".py") {
            batch.scripts = true;
        } else if lower.starts_with("assets/materials/") && lower.ends_with(".material.json") {
            batch.materials = true;
        } else if is_texture(&lower) {
            // 贴图可能被材质槽引用：重载材质库时会重新读图。
            batch.materials = true;
        } else if lower.starts_with("assets/ui/") && lower.ends_with(".ui.json") {
            batch.ui = true;
        } else if lower.ends_with(".anim.json") {
            // 动画 sidecar（<model>.anim.json）：变了要重载场景重新导入动画
            batch.scene = true;
        } else if lower.ends_with(".scene.json") {
            if normalize_rel(&rel) == current_scene {
                batch.scene = true;
            }
        } else if lower.ends_with(".gltf")
            || lower.ends_with(".glb")
            || lower.ends_with(".prefab.json")
        {
            batch.scene = true;
        }
    }
    batch
}

fn is_texture(lower: &str) -> bool {
    lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg")
}

fn normalize_rel(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from("proj")
    }

    fn classify(paths: &[&str]) -> HotReloadBatch {
        let changed: Vec<PathBuf> = paths.iter().map(|path| root().join(path)).collect();
        classify_changes(&root(), "assets/scenes/default.scene.json", &changed)
    }

    #[test]
    fn parse_flag_values() {
        for value in ["1", "true", "TRUE", " yes ", "On"] {
            assert!(parse_flag(value), "{value}");
        }
        for value in ["0", "false", "", "no", "off", "2"] {
            assert!(!parse_flag(value), "{value}");
        }
    }

    #[test]
    fn material_and_texture_changes_reload_materials() {
        let batch = classify(&["assets/materials/default.material.json"]);
        assert!(batch.materials && !batch.scene && !batch.scripts, "{batch:?}");

        let batch = classify(&["assets/textures/red.png"]);
        assert!(batch.materials && !batch.scene && !batch.scripts, "{batch:?}");
    }

    #[test]
    fn only_current_scene_change_reloads_scene() {
        let batch = classify(&["assets/scenes/default.scene.json"]);
        assert!(batch.scene, "{batch:?}");
        for other in ["assets/scenes/other.scene.json", "assets/other.scene.json"] {
            let batch = classify(&[other]);
            assert!(!batch.scene, "{other}: {batch:?}");
            assert!(!batch.has_actions(), "非当前场景文件不应触发重载：{other}");
        }
    }

    #[test]
    fn animation_sidecar_change_reloads_scene() {
        let batch = classify(&["assets/models/hero.glb.anim.json"]);
        assert!(batch.scene, "动画 sidecar 变化应重载场景：{batch:?}");
    }

    #[test]
    fn model_prefab_and_script_changes_are_classified() {
        let batch = classify(&["assets/models/hero.glb"]);
        assert!(batch.scene && !batch.materials && !batch.scripts, "{batch:?}");

        let batch = classify(&["assets/prefabs/box.prefab.json"]);
        assert!(batch.scene, "{batch:?}");

        let batch = classify(&["scripts/cube.py"]);
        assert!(batch.scripts && !batch.scene && !batch.materials, "{batch:?}");
    }

    #[test]
    fn unrelated_files_are_ignored() {
        let batch = classify(&["assets/notes.txt", "assets/config/other.json"]);
        assert_eq!(batch.changed.len(), 2);
        assert!(!batch.has_actions(), "{batch:?}");
    }

    #[test]
    fn ui_document_change_reloads_ui() {
        let batch = classify(&["assets/ui/hud.ui.json"]);
        assert!(
            batch.ui && !batch.scene && !batch.materials && !batch.scripts,
            "{batch:?}"
        );
        assert!(batch.has_actions());
    }

    #[test]
    fn mixed_batch_accumulates_flags() {
        let batch = classify(&[
            "assets/materials/a.material.json",
            "scripts/x.py",
            "assets/models/hero.gltf",
        ]);
        assert!(batch.materials && batch.scripts && batch.scene, "{batch:?}");
        assert_eq!(batch.changed.len(), 3);
    }

    #[test]
    fn project_watcher_reports_script_change_outside_assets() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("hot_reload_watcher_scripts");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::create_dir_all(root.join("scripts")).unwrap();

        let mut watcher = ProjectWatcher::start(&root).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(150));
        std::fs::write(root.join("scripts/spin.py"), "x = 1").unwrap();

        let mut batch = HotReloadBatch::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            batch = watcher.poll("assets/scenes/default.scene.json");
            if !batch.changed.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        assert!(!batch.changed.is_empty(), "scripts/ 下的 .py 变更也应被监听到");
        assert!(batch.scripts, "{batch:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn project_watcher_reports_material_change() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("hot_reload_watcher");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("assets/materials")).unwrap();

        let mut watcher = ProjectWatcher::start(&root).unwrap();
        // 给 notify 一点就绪时间再写文件
        std::thread::sleep(std::time::Duration::from_millis(150));
        std::fs::write(root.join("assets/materials/default.material.json"), "{}").unwrap();

        let mut batch = HotReloadBatch::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            batch = watcher.poll("assets/scenes/default.scene.json");
            if !batch.changed.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        assert!(!batch.changed.is_empty(), "watcher 应报告变更");
        assert!(batch.materials, "材质文件变化应归为 materials：{batch:?}");

        let _ = std::fs::remove_dir_all(&root);
    }
}
