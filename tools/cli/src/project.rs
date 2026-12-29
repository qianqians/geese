//! 工程定位与 `create proj`：向上找 `config/project.toml`，以及最小工程模板的写入规则。

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// 判定「这里是 Geese 工程」的标志文件（相对工程根）。
pub const PROJECT_FILE: &str = "config/project.toml";

/// 没配场景时的默认场景路径（相对工程根）。
pub const DEFAULT_SCENE: &str = "assets/scenes/default.scene.json";

/// 工程配置里本工具关心的部分；其余段落（camera/player…）不解析也不校验。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProjectConfig {
    #[serde(default)]
    pub project: ProjectSection,
    /// 只有 Python 游戏工程才有这一段。
    #[serde(default)]
    pub game: Option<GameSection>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProjectSection {
    #[serde(default)]
    pub name: String,
    /// 场景文件，相对工程根。
    #[serde(default)]
    pub scene: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct GameSection {
    /// `python` 时 `run` 走 `cargo run`。
    #[serde(default, rename = "type")]
    pub kind: String,
}

impl ProjectConfig {
    /// 场景文件（相对工程根）；配置没写就用 [`DEFAULT_SCENE`]。
    pub fn scene(&self) -> String {
        if self.project.scene.trim().is_empty() {
            DEFAULT_SCENE.to_string()
        } else {
            self.project.scene.clone()
        }
    }

    /// 是不是 Python 游戏工程。
    pub fn is_python_game(&self) -> bool {
        self.game
            .as_ref()
            .map(|game| game.kind.eq_ignore_ascii_case("python"))
            .unwrap_or(false)
    }
}

/// 从 `start` 向上逐级找工程根；`start` 自己也算。
pub fn find_root(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(current) = dir {
        if current.join(PROJECT_FILE).is_file() {
            return Some(current.to_path_buf());
        }
        dir = current.parent();
    }
    None
}

/// 当前工作目录所在的工程根；不在工程里时报错（给 `create proj` 的提示）。
pub fn require_root(start: &Path) -> Result<PathBuf, String> {
    find_root(start).ok_or_else(|| {
        format!(
            "{} 不在 Geese 工程内（向上找不到 {}）；先用 `geese create proj` 建一个工程",
            start.display(),
            PROJECT_FILE
        )
    })
}

/// 读工程配置。缺文件或解析失败都返回错误说明，不猜默认值。
pub fn load(root: &Path) -> Result<ProjectConfig, String> {
    let path = root.join(PROJECT_FILE);
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    toml::from_str::<ProjectConfig>(&text)
        .map_err(|e| format!("解析 {} 失败：{e}", path.display()))
}

/// `create proj` 的结果。
#[derive(Debug, PartialEq, Eq)]
pub enum CreateOutcome {
    /// 当前目录或上级已经是工程。
    AlreadyExists(PathBuf),
    /// 建好了，附上写了哪些文件（相对工程根）。
    Created { root: PathBuf, files: Vec<String> },
}

/// 在当前目录建最小工程。
///
/// - 已经是工程（自己或上级）→ [`CreateOutcome::AlreadyExists`]，什么都不动；
/// - 目录里有任何条目 → `Err`（要求空目录，免得覆盖别人的东西）；
/// - 否则只补缺失文件，绝不覆盖已存在的文件。
pub fn create(dir: &Path) -> Result<CreateOutcome, String> {
    if let Some(root) = find_root(dir) {
        return Ok(CreateOutcome::AlreadyExists(root));
    }

    let entries = fs::read_dir(dir)
        .map_err(|e| format!("读取目录 {} 失败：{e}", dir.display()))?;
    if entries.count() > 0 {
        return Err(format!(
            "目录非空：{}（`create proj` 只允许在空目录里创建工程）",
            dir.display()
        ));
    }

    let name = project_name(dir)?;
    let mut files = Vec::new();

    write_if_missing(dir, PROJECT_FILE, &project_toml(&name), &mut files)?;
    write_if_missing(
        dir,
        DEFAULT_SCENE,
        &default_scene_json(&name),
        &mut files,
    )?;
    write_if_missing(dir, "assets/models/.gitkeep", "", &mut files)?;
    write_if_missing(dir, ".gitignore", GITIGNORE, &mut files)?;

    Ok(CreateOutcome::Created {
        root: dir.to_path_buf(),
        files,
    })
}

/// 工程名 = 目录名；取不到（比如根目录）就用 `unnamed`。
pub fn project_name(dir: &Path) -> Result<String, String> {
    let absolute = std::path::absolute(dir)
        .map_err(|e| format!("解析目录 {} 的绝对路径失败：{e}", dir.display()))?;
    match absolute.file_name().and_then(|n| n.to_str()) {
        Some(name) if !name.is_empty() => Ok(name.to_string()),
        _ => Ok("unnamed".to_string()),
    }
}

fn write_if_missing(
    root: &Path,
    relative: &str,
    content: &str,
    written: &mut Vec<String>,
) -> Result<(), String> {
    let path = root.join(relative);
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
    }
    fs::write(&path, content).map_err(|e| format!("写入 {} 失败：{e}", path.display()))?;
    written.push(relative.to_string());
    Ok(())
}

pub const GITIGNORE: &str = "\
# Geese 工程的运行数据与构建产物
.geese/
.data/
target/
__pycache__/
*.pyc
";

/// `config/project.toml` 模板：与 `projects/My` 同形，只留本工具与编辑器都认的字段。
pub fn project_toml(name: &str) -> String {
    format!(
        "\
# {name} 项目配置
# 由 `geese create proj` 生成

[project]
name = \"{name}\"
template = \"empty\"
scene = \"{DEFAULT_SCENE}\"

[camera]
type = \"Free\"
fov = 60
z_near = 0.1
z_far = 1000
eye_height = 1.7
follow_offset = [0, 5, 8]
follow_smooth = 0.1
"
    )
}

/// 默认场景模板：一块地面 + 一盏方向光，打开就有东西看。
///
/// 用 `serde_json` 序列化而不是手写字符串——默认场景的字段与 `SceneManifest` 一一对应，
/// 手写容易在改动后悄悄写坏。
pub fn default_scene_json(name: &str) -> String {
    let scene = serde_json::json!({
        "version": "1.0",
        "name": name,
        "models": [],
        "objects": [
            {
                "object_type": "plane",
                "position": [0.0, -1.0, 0.0],
                "scale": [10.0, 1.0, 10.0],
                "color": [0.35, 0.35, 0.38],
                "physics": { "body_kind": "fixed" }
            }
        ],
        "environment": {
            "ambient": [0.12, 0.12, 0.15],
            "directional_lights": [
                { "direction": [-0.3, -1.0, -0.5], "color": [1.0, 0.95, 0.85], "intensity": 1.2 }
            ]
        },
        "spawn_points": [],
        "prefab_instances": []
    });
    let mut text = serde_json::to_string_pretty(&scene).unwrap_or_else(|_| "{}".to_string());
    text.push('\n');
    text
}

fn as_finite_number(value: &toml::Value) -> Option<f64> {
    match value {
        toml::Value::Float(f) if f.is_finite() => Some(*f),
        toml::Value::Integer(i) => Some(*i as f64),
        _ => None,
    }
}

fn check_numeric_field(
    table: &toml::Table,
    field: &str,
    label: &str,
    issues: &mut Vec<String>,
    predicate: impl Fn(f64) -> bool,
    rule: &str,
) -> Option<f64> {
    let value = table.get(field)?;
    let Some(number) = as_finite_number(value) else {
        issues.push(format!("{label} 必须是有限数字"));
        return None;
    };
    if !predicate(number) {
        issues.push(format!("{label}={number} 不合法（{rule}）"));
    }
    Some(number)
}

/// 校验 `config/project.toml` 文本：只检查已知字段/引用，未知段与未知字段原样保留不报错。
///
/// 被 `geese validate` 与 `geese config set`（写前校验）共用，返回所有 error 级问题说明。
pub fn validate_project_toml_text(root: &Path, text: &str) -> Vec<String> {
    let mut issues = Vec::new();
    let value: toml::Value = match toml::from_str(text) {
        Ok(value) => value,
        Err(error) => return vec![format!("TOML 解析失败：{error}")],
    };
    if let Err(error) = config::EngineConfig::load_toml_from_str(text) {
        issues.push(format!("引擎配置字段非法：{error}"));
    }
    let Some(table) = value.as_table() else {
        issues.push("顶层必须是 TOML 表".to_string());
        return issues;
    };

    match table.get("project") {
        Some(toml::Value::Table(project)) => {
            match project.get("name") {
                Some(toml::Value::String(name)) if !name.trim().is_empty() => {}
                Some(toml::Value::String(_)) => issues.push("project.name 不能为空".to_string()),
                Some(_) => issues.push("project.name 必须是字符串".to_string()),
                None => issues.push("缺少 project.name".to_string()),
            }
            if let Some(template) = project.get("template") {
                match template {
                    toml::Value::String(s) if !s.trim().is_empty() => {}
                    toml::Value::String(_) => issues.push("project.template 不能为空".to_string()),
                    _ => issues.push("project.template 必须是字符串".to_string()),
                }
            }
            let scene = match project.get("scene") {
                Some(toml::Value::String(scene)) if !scene.trim().is_empty() => {
                    Some(scene.clone())
                }
                Some(toml::Value::String(_)) => {
                    issues.push("project.scene 不能为空".to_string());
                    None
                }
                Some(_) => {
                    issues.push("project.scene 必须是字符串".to_string());
                    None
                }
                None => Some(DEFAULT_SCENE.to_string()),
            };
            if let Some(scene) = scene {
                let full = if Path::new(&scene).is_absolute() {
                    PathBuf::from(&scene)
                } else {
                    root.join(&scene)
                };
                if !full.is_file() {
                    issues.push(format!("project.scene 指向的场景文件不存在：{scene}"));
                }
            }
        }
        Some(_) => issues.push("project 必须是表（[project]）".to_string()),
        None => issues.push("缺少 [project] 段".to_string()),
    }

    if let Some(game) = table.get("game") {
        match game.as_table() {
            Some(game) => {
                let game_type = match game.get("type") {
                    None => "scene".to_string(),
                    Some(toml::Value::String(s)) if s.trim().is_empty() => "scene".to_string(),
                    Some(toml::Value::String(s)) => s.clone(),
                    Some(_) => {
                        issues.push("game.type 必须是字符串".to_string());
                        String::new()
                    }
                };
                let is_python = if game_type.is_empty() {
                    false
                } else if game_type.eq_ignore_ascii_case("python") {
                    true
                } else if game_type.eq_ignore_ascii_case("scene") {
                    false
                } else {
                    issues.push(format!(
                        "game.type 只支持 scene/python（收到：{game_type}）"
                    ));
                    false
                };
                if is_python {
                    for key in ["width", "height"] {
                        if let Some(value) = game.get(key) {
                            match value {
                                toml::Value::Integer(n) if *n > 0 => {}
                                _ => issues.push(format!("game.{key} 必须是正整数")),
                            }
                        }
                    }
                    for key in ["module", "class_name"] {
                        if let Some(value) = game.get(key) {
                            match value {
                                toml::Value::String(s) if !s.trim().is_empty() => {}
                                _ => issues.push(format!("game.{key} 必须是非空字符串")),
                            }
                        }
                    }
                    if game.get("title").is_some_and(|title| !title.is_str()) {
                        issues.push("game.title 必须是字符串".to_string());
                    }
                }
            }
            None => issues.push("game 必须是表（[game]）".to_string()),
        }
    }

    if let Some(camera) = table.get("camera") {
        match camera.as_table() {
            Some(camera) => {
                if let Some(kind) = camera.get("type") {
                    match kind {
                        toml::Value::String(s) if !s.trim().is_empty() => {}
                        toml::Value::String(_) => {
                            issues.push("camera.type 不能为空".to_string())
                        }
                        _ => issues.push("camera.type 必须是字符串".to_string()),
                    }
                }
                check_numeric_field(
                    camera,
                    "fov",
                    "camera.fov",
                    &mut issues,
                    |v| v > 0.0 && v < 180.0,
                    "需 0<fov<180",
                );
                let z_near = check_numeric_field(
                    camera,
                    "z_near",
                    "camera.z_near",
                    &mut issues,
                    |v| v > 0.0,
                    "需 >0",
                );
                let z_far = check_numeric_field(
                    camera,
                    "z_far",
                    "camera.z_far",
                    &mut issues,
                    |v| v > 0.0,
                    "需 >0",
                );
                if let (Some(z_near), Some(z_far)) = (z_near, z_far) {
                    if z_far <= z_near {
                        issues.push("camera.z_far 必须大于 camera.z_near".to_string());
                    }
                }
                check_numeric_field(
                    camera,
                    "eye_height",
                    "camera.eye_height",
                    &mut issues,
                    |v| v >= 0.0,
                    "需 >=0",
                );
                check_numeric_field(
                    camera,
                    "follow_smooth",
                    "camera.follow_smooth",
                    &mut issues,
                    |v| v >= 0.0,
                    "需 >=0",
                );
                if let Some(offset) = camera.get("follow_offset") {
                    let valid = offset
                        .as_array()
                        .map(|arr| {
                            arr.len() == 3 && arr.iter().all(|v| as_finite_number(v).is_some())
                        })
                        .unwrap_or(false);
                    if !valid {
                        issues.push("camera.follow_offset 必须是 3 个有限数字".to_string());
                    }
                }
            }
            None => issues.push("camera 必须是表（[camera]）".to_string()),
        }
    }

    if let Some(player) = table.get("player") {
        match player.as_table() {
            Some(player) => {
                for key in [
                    "move_speed",
                    "jump_impulse",
                    "capsule_radius",
                    "capsule_height",
                    "mouse_sensitivity",
                ] {
                    check_numeric_field(
                        player,
                        key,
                        &format!("player.{key}"),
                        &mut issues,
                        |v| v > 0.0,
                        "需 >0",
                    );
                }
            }
            None => issues.push("player 必须是表（[player]）".to_string()),
        }
    }

    if let Some(render) = table.get("render").and_then(toml::Value::as_table) {
        if let Some(msaa) = render.get("msaa_samples") {
            match msaa {
                toml::Value::Integer(n)
                    if *n > 0 && *n <= 16 && (*n as u64).is_power_of_two() => {}
                _ => issues.push("render.msaa_samples 必须是 1/2/4/8/16".to_string()),
            }
        }
        for key in ["shadow_map_size", "default_width", "default_height"] {
            if let Some(value) = render.get(key) {
                match value {
                    toml::Value::Integer(n) if *n > 0 => {}
                    _ => issues.push(format!("render.{key} 必须是正整数")),
                }
            }
        }
    }
    if let Some(physics) = table.get("physics").and_then(toml::Value::as_table) {
        check_numeric_field(
            physics,
            "fixed_timestep",
            "physics.fixed_timestep",
            &mut issues,
            |v| v >= 0.0,
            "需 >=0",
        );
        if let Some(gravity) = physics.get("gravity") {
            let valid = gravity
                .as_array()
                .map(|arr| arr.len() == 3 && arr.iter().all(|v| as_finite_number(v).is_some()))
                .unwrap_or(false);
            if !valid {
                issues.push("physics.gravity 必须是 3 个有限数字".to_string());
            }
        }
    }
    if let Some(audio) = table.get("audio").and_then(toml::Value::as_table) {
        check_numeric_field(
            audio,
            "master_volume",
            "audio.master_volume",
            &mut issues,
            |v| v >= 0.0,
            "需 >=0",
        );
        if let Some(value) = audio.get("max_sources") {
            match value {
                toml::Value::Integer(n) if *n > 0 => {}
                _ => issues.push("audio.max_sources 必须是正整数".to_string()),
            }
        }
    }
    if let Some(editor) = table.get("editor").and_then(toml::Value::as_table) {
        if let Some(value) = editor.get("undo_depth") {
            match value {
                toml::Value::Integer(n) if *n > 0 => {}
                _ => issues.push("editor.undo_depth 必须是正整数".to_string()),
            }
        }
        check_numeric_field(
            editor,
            "autosave_interval_secs",
            "editor.autosave_interval_secs",
            &mut issues,
            |v| v > 0.0,
            "需 >0",
        );
    }
    if let Some(log) = table.get("log").and_then(toml::Value::as_table) {
        if let Some(value) = log.get("level") {
            match value {
                toml::Value::String(level)
                    if matches!(
                        level.to_ascii_lowercase().as_str(),
                        "trace" | "debug" | "info" | "warn" | "error"
                    ) => {}
                _ => issues.push("log.level 必须是 trace/debug/info/warn/error".to_string()),
            }
        }
    }

    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        // 放在 crate 的 target/ 下：某些受限环境不允许写系统临时目录
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("geese-cli-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn find_root_walks_up_and_includes_itself() {
        let root = tmp("find");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join(PROJECT_FILE), "[project]\nname = \"t\"\n").unwrap();
        fs::create_dir_all(root.join("a/b/c")).unwrap();

        assert_eq!(find_root(&root).as_deref(), Some(root.as_path()));
        assert_eq!(find_root(&root.join("a/b/c")).as_deref(), Some(root.as_path()));
        assert!(find_root(&root.join("a")).is_some(), "上级也算");

        let outside = tmp("find-outside");
        assert!(find_root(&outside).is_none());
        assert!(require_root(&outside).is_err());
        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[test]
    fn create_writes_minimal_project_once() {
        let root = tmp("create");
        let outcome = create(&root).unwrap();
        let CreateOutcome::Created { files, .. } = outcome else {
            panic!("空目录应该创建工程");
        };
        assert!(files.contains(&PROJECT_FILE.to_string()));
        assert!(root.join(PROJECT_FILE).is_file());
        assert!(root.join(DEFAULT_SCENE).is_file());
        assert!(root.join("assets/models/.gitkeep").is_file());
        assert!(root.join(".gitignore").is_file());

        let config = load(&root).unwrap();
        assert_eq!(config.scene(), DEFAULT_SCENE);
        assert_eq!(config.project.name, root.file_name().unwrap().to_string_lossy());
        assert!(!config.is_python_game());

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn create_refuses_non_empty_dir_and_existing_project() {
        let root = tmp("create-nonempty");
        fs::write(root.join("README.md"), "hi").unwrap();
        let err = create(&root).unwrap_err();
        assert!(err.contains("目录非空"), "{err}");
        fs::remove_dir_all(&root).ok();

        // 已是工程：直接返回，不动任何文件
        let project = tmp("create-existing");
        fs::create_dir_all(project.join("config")).unwrap();
        fs::write(project.join(PROJECT_FILE), "[project]\nname = \"x\"\n").unwrap();
        fs::write(project.join("keep.txt"), "keep").unwrap();
        match create(&project).unwrap() {
            CreateOutcome::AlreadyExists(root) => assert_eq!(root, project),
            other => panic!("已有工程应直接返回，实际 {other:?}"),
        }
        assert_eq!(fs::read_to_string(project.join("keep.txt")).unwrap(), "keep");
        assert!(!project.join(".gitignore").exists(), "已有工程不该被补文件");
        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn created_files_are_usable_config_and_scene() {
        let config: ProjectConfig = toml::from_str(&project_toml("demo")).unwrap();
        assert_eq!(config.project.name, "demo");
        assert_eq!(config.scene(), DEFAULT_SCENE);

        let scene: serde_json::Value =
            serde_json::from_str(&default_scene_json("demo")).unwrap();
        assert_eq!(scene["version"], "1.0");
        assert_eq!(scene["name"], "demo");
        assert!(scene["objects"].as_array().unwrap().len() == 1);
        assert!(default_scene_json("demo").ends_with('\n'));
    }

    #[test]
    fn python_game_detection() {
        let toml = "[project]\nname = \"p\"\nscene = \"s.json\"\n\n[game]\ntype = \"python\"\nmodule = \"m\"\n";
        let config: ProjectConfig = toml::from_str(toml).unwrap();
        assert!(config.is_python_game());
        assert_eq!(config.scene(), "s.json");

        let other: ProjectConfig = toml::from_str("[project]\nname = \"p\"\n").unwrap();
        assert!(!other.is_python_game());
        assert_eq!(other.scene(), DEFAULT_SCENE);
    }
}
