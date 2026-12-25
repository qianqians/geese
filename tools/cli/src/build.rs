//! `build` 子命令的构建计划：把「构建什么、在哪个目录跑 cargo、带哪些参数」规划出来，
//! 再交给 `main.rs` 逐个执行。
//!
//! 规划是纯逻辑（不启动进程），便于单测。
//!
//! 默认目标 `game`：
//! - 场景预览工程 → 在引擎仓库的 `crates/game_runtime` 里 `cargo build`（产物 `geese_game`）；
//! - Python 游戏工程（`[game].type = "python"`）→ 在工程根 `cargo build`（与 `geese run`
//!   的 `cargo run` 对应）。
//!
//! `editors` 目标：在仓库的 `tools/edit/{scene,material,animation,prefab}` 各自 `cargo build`。
//! 每个 crate 都用自己的目录作为 cargo 的当前目录——这样 `tools/.cargo/config.toml`
//! （工具静态 CRT）等按目录向上查找的配置才能生效。

use std::path::{Path, PathBuf};

use crate::binaries;
use crate::cli::{BuildOptions, BuildTarget};
use crate::project;

/// 一次 cargo 构建步骤。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildStep {
    /// 给用户看的名字。
    pub label: String,
    /// cargo 参数（不含程序名 `cargo`）。
    pub args: Vec<String>,
    /// 在哪个目录里运行 cargo。
    pub dir: PathBuf,
}

impl BuildStep {
    /// 构造 `cargo [build] [--release]` 步骤。
    pub fn new(label: impl Into<String>, dir: PathBuf, release: bool) -> Self {
        let mut args = vec!["build".to_string()];
        if release {
            args.push("--release".to_string());
        }
        Self {
            label: label.into(),
            args,
            dir,
        }
    }
}

/// 找引擎仓库根：先看 geese 自己所在的目录（`tools/cli/target/<profile>/` 往上），
/// 再看当前目录；向上第一个含 `tools/edit` 的目录就是仓库根。
pub fn locate_repo(cwd: &Path) -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    exe_dir
        .as_deref()
        .and_then(binaries::repo_root)
        .or_else(|| binaries::repo_root(cwd))
}

/// 规划要执行的 cargo 步骤。
///
/// - `cwd`：用户当前目录，用于向上找 Geese 工程；
/// - `repo`：引擎仓库根；只有 `game`（非 Python 工程）或 `editors` 目标需要它。
pub fn plan(
    cwd: &Path,
    repo: Option<&Path>,
    options: &BuildOptions,
) -> Result<Vec<BuildStep>, String> {
    let project_root = project::find_root(cwd);
    let config = match &project_root {
        Some(root) => Some(project::load(root)?),
        None => None,
    };

    let mut steps = Vec::new();
    for target in &options.targets {
        match target {
            BuildTarget::Game => {
                let python_root = match (&project_root, &config) {
                    (Some(root), Some(cfg)) if cfg.is_python_game() => Some(root.clone()),
                    _ => None,
                };
                match python_root {
                    Some(root) => {
                        if !root.join("Cargo.toml").is_file() {
                            return Err(format!(
                                "工程声明了 Python 游戏（config/project.toml 里 [game].type = \"python\"），但 {} 下没有 Cargo.toml；`geese build` 没有可构建的工程入口，请补上工程入口或改回场景预览",
                                root.display()
                            ));
                        }
                        steps.push(BuildStep::new("Python 游戏工程", root, options.release));
                    }
                    None => {
                        let repo = repo.ok_or_else(|| {
                            "找不到引擎仓库根（向上寻找 tools/edit 目录）；`geese build` 需要从引擎仓库里构建的 geese，或在仓库目录内运行".to_string()
                        })?;
                        steps.push(BuildStep::new(
                            "geese_game",
                            existing_dir(&repo.join("crates").join("game_runtime"))?,
                            options.release,
                        ));
                    }
                }
            }
            BuildTarget::Editors => {
                let repo = repo.ok_or_else(|| {
                    "找不到引擎仓库根（向上寻找 tools/edit 目录）；`geese build editors` 需要从引擎仓库里构建的 geese，或在仓库目录内运行".to_string()
                })?;
                for (label, dir) in EDITORS {
                    steps.push(BuildStep::new(
                        *label,
                        existing_dir(&repo.join("tools").join("edit").join(dir))?,
                        options.release,
                    ));
                }
            }
            BuildTarget::Shaders => {
                let repo = repo.ok_or_else(|| {
                    "找不到引擎仓库根（向上寻找 tools/edit 目录）；`geese build shaders` 需要从引擎仓库里构建的 geese，或在仓库目录内运行".to_string()
                })?;
                let mut args = vec!["build".to_string()];
                if options.release {
                    args.push("--release".to_string());
                }
                args.extend([
                    "--bin".to_string(),
                    "geese-shader-check".to_string(),
                ]);
                steps.push(BuildStep {
                    label: "geese-shader-check".to_string(),
                    args,
                    dir: existing_dir(&repo.join("crates").join("render"))?,
                });
            }
            BuildTarget::Cook => {
                let repo = repo.ok_or_else(|| {
                    "找不到引擎仓库根（向上寻找 tools/edit 目录）；`geese build cook` 需要从引擎仓库里构建的 geese，或在仓库目录内运行".to_string()
                })?;
                let mut args = vec!["build".to_string()];
                if options.release {
                    args.push("--release".to_string());
                }
                args.extend([
                    "--bin".to_string(),
                    "geese-cook".to_string(),
                    "--features".to_string(),
                    "cooking".to_string(),
                ]);
                steps.push(BuildStep {
                    label: "geese-cook".to_string(),
                    args,
                    dir: existing_dir(&repo.join("crates").join("asset"))?,
                });
            }
        }
    }
    Ok(steps)
}

/// 编辑器目标：(显示名, `tools/edit/` 下的目录名)。
const EDITORS: &[(&str, &str)] = &[
    ("场景编辑器", "scene"),
    ("材质编辑器", "material"),
    ("动画预览", "animation"),
    ("Prefab 编辑器", "prefab"),
];

fn existing_dir(dir: &Path) -> Result<PathBuf, String> {
    if dir.is_dir() {
        Ok(dir.to_path_buf())
    } else {
        Err(format!(
            "找不到目录 {}；请确认 geese 是从 Geese 引擎仓库里构建的",
            dir.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn workspace(tag: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("geese-cli-build-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_repo(root: &Path) -> PathBuf {
        let repo = root.join("repo");
        for dir in [
            "crates/game_runtime",
            "crates/asset",
            "crates/render",
            "tools/edit",
            "tools/edit/scene",
            "tools/edit/material",
            "tools/edit/animation",
            "tools/edit/prefab",
        ] {
            fs::create_dir_all(repo.join(dir)).unwrap();
        }
        repo
    }

    fn scene_project(root: &Path) -> PathBuf {
        let project = root.join("proj");
        fs::create_dir_all(project.join("config")).unwrap();
        fs::write(
            project.join("config/project.toml"),
            "[project]\nname = \"p\"\nscene = \"assets/scenes/s.scene.json\"\n",
        )
        .unwrap();
        project
    }

    fn python_project(root: &Path, with_cargo: bool) -> PathBuf {
        let project = root.join("pygame");
        fs::create_dir_all(project.join("config")).unwrap();
        fs::write(
            project.join("config/project.toml"),
            "[project]\nname = \"p\"\n\n[game]\ntype = \"python\"\n",
        )
        .unwrap();
        if with_cargo {
            fs::write(project.join("Cargo.toml"), "[package]\nname = \"p\"\n").unwrap();
        }
        project
    }

    fn opts(release: bool, targets: &[BuildTarget]) -> BuildOptions {
        BuildOptions {
            release,
            targets: targets.to_vec(),
        }
    }

    #[test]
    fn scene_project_builds_engine_runtime() {
        let root = workspace("scene");
        let repo = fake_repo(&root);
        let project = scene_project(&root);

        let steps = plan(&project, Some(&repo), &opts(false, &[BuildTarget::Game])).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].dir, repo.join("crates/game_runtime"));
        assert_eq!(steps[0].args, vec!["build".to_string()]);

        let steps = plan(&project, Some(&repo), &opts(true, &[BuildTarget::Game])).unwrap();
        assert_eq!(steps[0].args, vec!["build".to_string(), "--release".to_string()]);
    }

    #[test]
    fn python_project_builds_its_own_cargo_entry() {
        let root = workspace("python");
        let repo = fake_repo(&root);
        let project = python_project(&root, true);

        let steps = plan(&project, Some(&repo), &opts(false, &[BuildTarget::Game])).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].dir, project);
        assert_eq!(steps[0].args, vec!["build".to_string()]);

        // 没有 Cargo.toml → 明确报错
        let bare = python_project(&root.join("bare"), false);
        let err = plan(&bare, Some(&repo), &opts(false, &[BuildTarget::Game])).unwrap_err();
        assert!(err.contains("Cargo.toml"), "{err}");
    }

    #[test]
    fn editors_build_four_tools_in_their_own_dirs() {
        let root = workspace("editors");
        let repo = fake_repo(&root);

        let steps = plan(&root, Some(&repo), &opts(true, &[BuildTarget::Editors])).unwrap();
        let dirs: Vec<_> = steps.iter().map(|step| step.dir.clone()).collect();
        assert_eq!(
            dirs,
            vec![
                repo.join("tools/edit/scene"),
                repo.join("tools/edit/material"),
                repo.join("tools/edit/animation"),
                repo.join("tools/edit/prefab"),
            ]
        );
        for step in &steps {
            assert_eq!(step.args, vec!["build".to_string(), "--release".to_string()]);
        }
    }

    #[test]
    fn cook_builds_geese_cook_binary_in_asset_dir() {
        let root = workspace("cook");
        let repo = fake_repo(&root);

        let steps = plan(&root, Some(&repo), &opts(true, &[BuildTarget::Cook])).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].dir, repo.join("crates/asset"));
        assert_eq!(
            steps[0].args,
            vec![
                "build".to_string(),
                "--release".to_string(),
                "--bin".to_string(),
                "geese-cook".to_string(),
                "--features".to_string(),
                "cooking".to_string(),
            ]
        );
    }

    #[test]
    fn shaders_build_geese_shader_check_in_render_dir() {
        let root = workspace("shaders");
        let repo = fake_repo(&root);
        let steps = plan(&root, Some(&repo), &opts(false, &[BuildTarget::Shaders])).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].dir, repo.join("crates/render"));
        assert_eq!(
            steps[0].args,
            vec![
                "build".to_string(),
                "--bin".to_string(),
                "geese-shader-check".to_string(),
            ]
        );
    }

    #[test]
    fn no_project_still_builds_game_runtime_from_repo_root() {
        let root = workspace("noproj");
        let repo = fake_repo(&root);
        let steps = plan(&repo, Some(&repo), &opts(false, &[BuildTarget::Game])).unwrap();
        assert_eq!(steps[0].dir, repo.join("crates/game_runtime"));
    }

    #[test]
    fn missing_repo_or_dir_is_a_clear_error() {
        let root = workspace("missing");
        let project = scene_project(&root);
        let err = plan(&project, None, &opts(false, &[BuildTarget::Game])).unwrap_err();
        assert!(err.contains("tools/edit"), "{err}");

        let fake = root.join("fake");
        fs::create_dir_all(&fake).unwrap();
        let err = plan(&project, Some(&fake), &opts(false, &[BuildTarget::Game])).unwrap_err();
        assert!(err.contains("game_runtime"), "{err}");
    }
}
