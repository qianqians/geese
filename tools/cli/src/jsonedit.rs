//! 工程 JSON 编辑公共能力：JSON 路径解析/赋值、规范化写回、`inspect` 摘要。
//!
//! 供 `geese set` / `geese format` / `geese inspect` 共用：
//! - 写回统一走「规范化 JSON（2 空格缩进、serde_json 固定键序）+ 只写变化 + 原子替换」；
//! - JSON 路径语法：`objects[0].position`、`textures.base_color.path`、`models[0].transform.rotation`。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// JSON 路径的一段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSegment {
    Key(String),
    Index(usize),
}

/// 解析点号 + 下标路径：`objects[0].position`。
pub fn parse_path(input: &str) -> Result<Vec<PathSegment>, String> {
    let path = input.trim().trim_start_matches('$').trim_start_matches('/');
    if path.is_empty() {
        return Err("JSON 路径不能为空（例：objects[0].position）".to_string());
    }
    let chars: Vec<char> = path.chars().collect();
    let mut segments = Vec::new();
    let mut i = 0usize;
    let mut expect_key = true;

    while i < chars.len() {
        match chars[i] {
            '.' => {
                if expect_key {
                    return Err(format!("JSON 路径格式错误（多余的 `.`）：{input}"));
                }
                i += 1;
                expect_key = true;
            }
            '[' => {
                if expect_key && !segments.is_empty() {
                    return Err(format!("JSON 路径格式错误（`.` 后缺键名）：{input}"));
                }
                i += 1;
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i == start || i >= chars.len() || chars[i] != ']' {
                    return Err(format!("JSON 路径下标格式错误（应为 [数字]）：{input}"));
                }
                let index: usize = path_or_input(&chars[start..i], input).parse().map_err(|_| {
                    format!("JSON 路径下标无效：{input}")
                })?;
                segments.push(PathSegment::Index(index));
                i += 1;
                expect_key = false;
            }
            _ => {
                if !expect_key {
                    return Err(format!("JSON 路径格式错误（缺少 `.` 或 `[`）：{input}"));
                }
                let start = i;
                while i < chars.len() && chars[i] != '.' && chars[i] != '[' && chars[i] != ']' {
                    i += 1;
                }
                if i == start {
                    return Err(format!("JSON 路径格式错误：{input}"));
                }
                segments.push(PathSegment::Key(path_or_input(&chars[start..i], input)));
                expect_key = false;
            }
        }
    }
    if expect_key {
        return Err(format!("JSON 路径不能以 `.` 结尾：{input}"));
    }
    Ok(segments)
}

fn path_or_input(chars: &[char], _input: &str) -> String {
    chars.iter().collect()
}

/// 在 Value 上按路径设值（缺失的键会创建；数组下标必须已存在）。
pub fn set_json_path(root: &mut Value, path: &[PathSegment], value: Value) -> Result<(), String> {
    if path.is_empty() {
        *root = value;
        return Ok(());
    }
    let mut current = root;
    for (position, segment) in path.iter().enumerate() {
        let is_last = position + 1 == path.len();
        match segment {
            PathSegment::Key(key) => {
                let Some(map) = current.as_object_mut() else {
                    return Err(format!(
                        "路径 `{}` 处不是对象，无法设置键 `{key}`",
                        describe_path(&path[..position])
                    ));
                };
                if is_last {
                    map.insert(key.clone(), value);
                    return Ok(());
                }
                current = map
                    .entry(key.clone())
                    .or_insert_with(|| Value::Object(serde_json::Map::new()));
            }
            PathSegment::Index(index) => {
                let Some(array) = current.as_array_mut() else {
                    return Err(format!(
                        "路径 `{}` 处不是数组，无法使用下标 [{index}]",
                        describe_path(&path[..position])
                    ));
                };
                if *index >= array.len() {
                    return Err(format!(
                        "数组下标越界：{} 只有 {} 个元素（请求 [{index}]）",
                        describe_path(&path[..position]),
                        array.len()
                    ));
                }
                if is_last {
                    array[*index] = value;
                    return Ok(());
                }
                current = &mut array[*index];
            }
        }
    }
    Ok(())
}

fn describe_path(segments: &[PathSegment]) -> String {
    if segments.is_empty() {
        return "$".to_string();
    }
    let mut out = String::from("$");
    for segment in segments {
        match segment {
            PathSegment::Key(key) => {
                out.push('.');
                out.push_str(key);
            }
            PathSegment::Index(index) => {
                out.push('[');
                out.push_str(&index.to_string());
                out.push(']');
            }
        }
    }
    out
}

/// 命令行值解析：优先按 JSON 解析（数字/布尔/数组/对象/带引号字符串），失败当作普通字符串。
pub fn parse_value(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()))
}

/// 规范化 JSON 文本（2 空格缩进 + 末尾换行）。
pub fn normalize_json(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".to_string());
    text.push('\n');
    text
}

/// 原子写回：内容相同的跳过；否则写同目录 `.tmp` 后 rename 覆盖。
pub fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<bool, String> {
    if let Ok(existing) = fs::read(path) {
        if existing == bytes {
            return Ok(false);
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
    }
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    fs::write(&tmp, bytes).map_err(|e| format!("写 {} 失败：{e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("替换 {} 失败：{e}", path.display())
    })?;
    Ok(true)
}

/// 读 JSON 文件，返回原始文本与解析结果。
pub fn read_json_file(path: &Path) -> Result<(String, Value), String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("解析 JSON {} 失败：{e}", path.display()))?;
    Ok((text, value))
}

/// 递归收集工程 `assets/` 下的 `.json` 文件（相对工程根，排序；跳过隐藏目录/符号链接）。
pub fn collect_asset_json_files(project_root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let assets = project_root.join("assets");
    walk_json(&assets, project_root, 0, &mut out);
    out.sort();
    out
}

fn walk_json(dir: &Path, root: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 8 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_json(&path, root, depth + 1, out);
        } else if meta.is_file() && name.ends_with(".json") {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(rel);
        }
    }
}

// ---------------------------------------------------------------------------
// inspect 摘要（纯函数，便于单测）
// ---------------------------------------------------------------------------

/// 根据文件名选择 inspect 摘要。
pub fn summarize_file(file_name: &str, value: &Value) -> Vec<String> {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".scene.json") {
        summarize_scene(value)
    } else if lower.ends_with(".material.json") {
        summarize_material(value)
    } else if lower.ends_with(".ui.json") {
        summarize_ui(value)
    } else {
        vec![format!("JSON：{}", value.to_string())]
    }
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// 场景清单摘要：名称、模型、对象、Prefab、地形、粒子、音频、出生点。
pub fn summarize_scene(value: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let name = value.get("name").and_then(Value::as_str).unwrap_or("?");
    let version = value.get("version").and_then(Value::as_str).unwrap_or("?");
    lines.push(format!("场景：{name}（version {version}）"));

    let models = array(value, "models");
    lines.push(format!("模型（{}）：", models.len()));
    for model in models {
        let id = model.get("id").and_then(Value::as_str).unwrap_or("?");
        let path = model.get("path").and_then(Value::as_str).unwrap_or("?");
        lines.push(format!("  - {id}: {path}"));
    }

    let objects = array(value, "objects");
    lines.push(format!("物件（{}）：", objects.len()));
    for (index, object) in objects.iter().enumerate() {
        let kind = object
            .get("object_type")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let pos = object
            .get("position")
            .map(|p| p.to_string())
            .unwrap_or_else(|| "[]".to_string());
        let mut extra = String::new();
        if !array(object, "script").is_empty() {
            extra.push_str(&format!(" scripts={}", array(object, "script").len()));
        }
        if object.get("physics").is_some() {
            extra.push_str(" physics");
        }
        if object.get("navmesh").is_some() {
            extra.push_str(" navmesh");
        }
        if object.get("events").is_some() {
            extra.push_str(" events");
        }
        lines.push(format!("  - [{index}] {kind} pos={pos}{extra}"));
    }

    let prefabs = array(value, "prefab_instances");
    lines.push(format!("Prefab 实例（{}）", prefabs.len()));
    for prefab in prefabs {
        let id = prefab.get("id").and_then(Value::as_str).unwrap_or("?");
        let uuid = prefab
            .get("prefab_uuid")
            .and_then(Value::as_str)
            .unwrap_or("?");
        lines.push(format!("  - {id}: {uuid}"));
    }
    if let Some(terrain) = value.get("terrain") {
        lines.push(format!("地形：已配置 {terrain}"));
    }
    let vfx = array(value, "vfx");
    if !vfx.is_empty() {
        lines.push(format!("粒子发射器：{} 个", vfx.len()));
    }
    let audio = array(value, "audio");
    if !audio.is_empty() {
        lines.push(format!("音频：{} 条", audio.len()));
    }
    lines.push(format!("出生点：{} 个", array(value, "spawn_points").len()));
    lines
}

/// 材质清单摘要：标量参数 + 贴图槽位。
pub fn summarize_material(value: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let name = value.get("name").and_then(Value::as_str).unwrap_or("?");
    let version = value
        .get("version")
        .map(Value::to_string)
        .unwrap_or_else(|| "?".to_string());
    lines.push(format!("材质：{name}（version {version}）"));
    for key in [
        "base_color",
        "metallic",
        "roughness",
        "emissive",
        "normal_scale",
        "occlusion_strength",
        "double_sided",
    ] {
        if let Some(v) = value.get(key) {
            lines.push(format!("  {key}: {v}"));
        }
    }
    if let Some(alpha) = value.get("alpha") {
        lines.push(format!("  alpha: {alpha}"));
    }
    if let Some(textures) = value.get("textures").and_then(Value::as_object) {
        lines.push(format!("贴图槽位（{}）：", textures.len()));
        for (slot, def) in textures {
            let path = def.get("path").and_then(Value::as_str).unwrap_or("?");
            let color_space = def
                .get("color_space")
                .and_then(Value::as_str)
                .unwrap_or("默认");
            lines.push(format!("  - {slot}: {path}（{color_space}）"));
        }
    }
    lines
}

/// UI 文档摘要：HUD 层 + 控件树（递归）。
pub fn summarize_ui(value: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let name = value.get("name").and_then(Value::as_str).unwrap_or("?");
    let version = value
        .get("version")
        .map(Value::to_string)
        .unwrap_or_else(|| "?".to_string());
    lines.push(format!("UI：{name}（version {version}）"));
    for widget in array(value, "widgets") {
        summarize_widget(widget, 1, &mut lines);
    }
    lines
}

fn summarize_widget(widget: &Value, depth: usize, lines: &mut Vec<String>) {
    let indent = "  ".repeat(depth);
    let kind = widget.get("type").and_then(Value::as_str).unwrap_or("?");
    let id = widget.get("id").and_then(Value::as_str).unwrap_or("?");
    lines.push(format!("{indent}- {kind} {id}"));
    for child in array(widget, "children") {
        summarize_widget(child, depth + 1, lines);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_path_handles_keys_and_indexes() {
        assert_eq!(
            parse_path("objects[0].position").unwrap(),
            vec![
                PathSegment::Key("objects".into()),
                PathSegment::Index(0),
                PathSegment::Key("position".into()),
            ]
        );
        assert_eq!(
            parse_path("textures.base_color.path").unwrap(),
            vec![
                PathSegment::Key("textures".into()),
                PathSegment::Key("base_color".into()),
                PathSegment::Key("path".into()),
            ]
        );
        assert!(parse_path("").is_err());
        assert!(parse_path("objects[").is_err());
        assert!(parse_path("objects[]").is_err());
        assert!(parse_path("objects[0]..x").is_err());
    }

    #[test]
    fn set_json_path_sets_and_creates() {
        let mut value = json!({ "objects": [ { "position": [0,0,0] } ] });
        set_json_path(
            &mut value,
            &parse_path("objects[0].position").unwrap(),
            json!([1.0, 2.0, 3.0]),
        )
        .unwrap();
        assert_eq!(value["objects"][0]["position"], json!([1.0, 2.0, 3.0]));

        set_json_path(
            &mut value,
            &parse_path("new_key.nested").unwrap(),
            json!("x"),
        )
        .unwrap();
        assert_eq!(value["new_key"]["nested"], json!("x"));

        let err = set_json_path(
            &mut value,
            &parse_path("objects[5].position").unwrap(),
            json!(0),
        )
        .unwrap_err();
        assert!(err.contains("越界"), "{err}");
    }

    #[test]
    fn parse_value_prefers_json_then_string() {
        assert_eq!(parse_value("0.5"), json!(0.5));
        assert_eq!(parse_value("true"), json!(true));
        assert_eq!(parse_value("[1,2]"), json!([1, 2]));
        assert_eq!(parse_value("assets/textures/a.png"), json!("assets/textures/a.png"));
    }

    #[test]
    fn normalize_is_pretty_with_trailing_newline() {
        let text = normalize_json(&json!({"b":1,"a":2}));
        assert!(text.ends_with('\n'));
        assert!(text.contains("\"a\": 2"));
        assert_eq!(text.lines().count(), 4);
    }

    #[test]
    fn write_if_changed_skips_identical_and_writes_atomically() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("jsonedit_write");
        let _ = fs::remove_dir_all(&root);
        let path = root.join("nested/a.json");
        assert!(write_if_changed(&path, b"{}").unwrap());
        assert!(!write_if_changed(&path, b"{}").unwrap());
        assert!(write_if_changed(&path, b"{\"a\":1}").unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"{\"a\":1}");
        assert!(!root.join("nested/a.json.tmp").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn collect_asset_json_files_is_sorted_and_skips_hidden() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("jsonedit_collect");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("assets/scenes")).unwrap();
        fs::create_dir_all(root.join("assets/.hidden")).unwrap();
        fs::write(root.join("assets/scenes/b.scene.json"), "{}").unwrap();
        fs::write(root.join("assets/scenes/a.toon.json"), "{}").unwrap();
        fs::write(root.join("assets/.hidden/x.json"), "{}").unwrap();
        fs::write(root.join("assets/scenes/readme.txt"), "x").unwrap();
        let files = collect_asset_json_files(&root);
        assert_eq!(
            files,
            vec!["assets/scenes/a.toon.json", "assets/scenes/b.scene.json"]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn summarize_scene_lists_models_objects_and_systems() {
        let value = json!({
            "name": "demo", "version": "1.0",
            "models": [ { "id": "hero", "path": "assets/models/hero.glb" } ],
            "objects": [ { "object_type": "cube", "position": [1,2,3],
                            "script": [ { "path": "a.py", "class": "A" } ],
                            "events": { "entries": [] } } ],
            "prefab_instances": [ { "id": "p1", "prefab_uuid": "u1" } ],
            "terrain": { "tile_size": 64.0 },
            "vfx": [ { "origin": [0,0,0] } ],
            "audio": [ { "id": "bgm", "path": "a.wav" } ],
            "spawn_points": [ { "name": "sp" } ]
        });
        let lines = summarize_scene(&value).join("\n");
        assert!(lines.contains("场景：demo（version 1.0）"));
        assert!(lines.contains("hero: assets/models/hero.glb"));
        assert!(lines.contains("[0] cube pos=[1,2,3] scripts=1 events"));
        assert!(lines.contains("p1: u1"));
        assert!(lines.contains("地形：已配置"));
        assert!(lines.contains("粒子发射器：1 个"));
        assert!(lines.contains("音频：1 条"));
        assert!(lines.contains("出生点：1 个"));
    }

    #[test]
    fn summarize_material_and_ui() {
        let material = json!({
            "version": 2, "name": "m", "roughness": 0.4,
            "textures": { "base_color": { "path": "a.png", "color_space": "srgb" } }
        });
        let lines = summarize_material(&material).join("\n");
        assert!(lines.contains("材质：m（version 2）"));
        assert!(lines.contains("roughness: 0.4"));
        assert!(lines.contains("- base_color: a.png（srgb）"));

        let ui = json!({
            "version": 1, "name": "hud",
            "widgets": [
                { "type": "panel", "id": "p", "children": [
                    { "type": "label", "id": "l" }
                ] }
            ]
        });
        let lines = summarize_ui(&ui).join("\n");
        assert!(lines.contains("UI：hud（version 1）"));
        assert!(lines.contains("  - panel p"));
        assert!(lines.contains("    - label l"));
    }
}
