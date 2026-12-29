//! `geese validate`：静态校验工程下的场景/材质/Prefab JSON、`config/project.toml`
//! 与 `assets/**/*.import.json` 导入设置。
//!
//! 规则原先从 `tools/cli/agent/src/geese-extension.ts` 的 `validateProjectAssets` 下沉到这里，
//! 让 CI、daemon（后台完成任务的自验门槛）和 AI Agent 走同一套实现，避免两套校验分叉。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use config::import_settings;
use serde::{Deserialize, Serialize};

use crate::project;

/// 一条校验问题。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    /// 相对工程根、以 `/` 分隔的路径。
    pub file: String,
    /// `error` 或 `warning`。
    pub level: String,
    pub message: String,
}

/// 校验报告；`ok` 仅在所有问题都不是 error 时为真。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    pub ok: bool,
    pub checked_files: Vec<String>,
    pub issues: Vec<ValidationIssue>,
}

impl ValidationReport {
    fn push(&mut self, file: &str, message: impl Into<String>) {
        self.issues.push(ValidationIssue {
            file: file.to_string(),
            level: "error".to_string(),
            message: message.into(),
        });
    }

    fn finish(mut self) -> Self {
        self.ok = self.issues.iter().all(|issue| issue.level != "error");
        self
    }
}

const VALID_OBJECT_TYPES: [&str; 4] = ["plane", "cube", "sphere", "cylinder"];
const VALID_ALPHA_MODES: [&str; 3] = ["Opaque", "Mask", "Blend"];
const MAX_WALK_DEPTH: usize = 8;

/// 校验工程；`target` 给出时只校验那一个文件（相对工程根或绝对路径），省略则扫全部场景与材质。
pub fn validate_project(root: &Path, target: Option<&str>) -> ValidationReport {
    let mut report = ValidationReport {
        ok: true,
        checked_files: Vec::new(),
        issues: Vec::new(),
    };

    let targets: Vec<PathBuf> = match target.map(str::trim).filter(|s| !s.is_empty()) {
        Some(target) => {
            let full = if Path::new(target).is_absolute() {
                PathBuf::from(target)
            } else {
                root.join(target)
            };
            if !full.exists() {
                report.checked_files.push(target.to_string());
                report.push(target, "文件不存在");
                return report.finish();
            }
            vec![full]
        }
        None => {
            let mut found = walk_files(
                &root.join("assets/scenes"),
                root,
                &|name: &str| name.ends_with(".scene.json"),
                0,
            );
            found.extend(walk_files(
                &root.join("assets/materials"),
                root,
                &|name: &str| name.ends_with(".material.json"),
                0,
            ));
            found.extend(walk_files(
                &root.join("assets/prefabs"),
                root,
                &|name: &str| name.ends_with(".prefab.json"),
                0,
            ));
            found.extend(walk_files(
                &root.join("assets"),
                root,
                &|name: &str| name.ends_with(import_settings::IMPORT_SUFFIX),
                0,
            ));
            let project_file = root.join(project::PROJECT_FILE);
            if project_file.is_file() {
                found.push(project_file);
            }
            found
        }
    };

    let meta_uuids = collect_meta_uuids(root);

    for full in targets {
        let rel = to_posix_relative(root, &full);
        report.checked_files.push(rel.clone());
        if rel == project::PROJECT_FILE {
            validate_project_config(root, &full, &rel, &mut report);
        } else if rel.ends_with(import_settings::IMPORT_SUFFIX) {
            validate_import_file(root, &full, &rel, &mut report);
        } else if rel.ends_with(".material.json") {
            validate_material(root, &full, &rel, &mut report);
        } else if rel.ends_with(".prefab.json") {
            validate_prefab(root, &full, &rel, &meta_uuids, &mut report);
        } else {
            validate_scene(root, &full, &rel, &mut report);
        }
    }

    report.finish()
}

fn walk_files(
    dir: &Path,
    root: &Path,
    predicate: &dyn Fn(&str) -> bool,
    depth: usize,
) -> Vec<PathBuf> {
    let mut results = Vec::new();
    if depth > MAX_WALK_DEPTH || !dir.is_dir() {
        return results;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return results;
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
            results.extend(walk_files(&path, root, predicate, depth + 1));
        } else if predicate(name) {
            results.push(path);
        }
    }
    results
}

fn to_posix_relative(root: &Path, full: &Path) -> String {
    let rel = full.strip_prefix(root).unwrap_or(full);
    rel.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn is_vec_n(value: Option<&serde_json::Value>, n: usize) -> bool {
    value
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.len() == n
                && arr
                    .iter()
                    .all(|item| item.as_f64().map(|f| f.is_finite()).unwrap_or(false))
        })
        .unwrap_or(false)
}

fn has_class_definition(source: &str, class_name: &str) -> bool {
    source.lines().any(|raw| {
        let line = raw.trim_start();
        let Some(rest) = line.strip_prefix("class ") else {
            return false;
        };
        let name: String = rest
            .trim_start()
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        name == class_name
    })
}

fn validate_script_bindings(
    root: &Path,
    rel_file: &str,
    owner_label: &str,
    scripts: Option<&serde_json::Value>,
    report: &mut ValidationReport,
) {
    let Some(scripts) = scripts else { return };
    let Some(entries) = scripts.as_array() else {
        report.push(rel_file, format!("{owner_label}.script 必须是数组"));
        return;
    };
    for (idx, entry) in entries.iter().enumerate() {
        let label = format!("{owner_label}.script[{idx}]");
        let Some(obj) = entry.as_object() else {
            report.push(rel_file, format!("{label} 必须是对象"));
            continue;
        };
        let script_path = obj.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if script_path.trim().is_empty() {
            report.push(rel_file, format!("{label}.path 必须是非空字符串"));
            continue;
        }
        let class_name = obj.get("class").and_then(|v| v.as_str()).unwrap_or("");
        if class_name.trim().is_empty() {
            report.push(rel_file, format!("{label}.class 必须是非空字符串"));
            continue;
        }
        let resolved = if Path::new(script_path).is_absolute() {
            PathBuf::from(script_path)
        } else {
            root.join(script_path)
        };
        if !resolved.is_file() {
            report.push(
                rel_file,
                format!("{label} 引用的脚本文件不存在：{script_path}"),
            );
            continue;
        }
        if let Ok(source) = fs::read_to_string(&resolved) {
            if !has_class_definition(&source, class_name.trim()) {
                report.push(
                    rel_file,
                    format!(
                        "{label} 在 {script_path} 中未找到类定义 `class {}`",
                        class_name.trim()
                    ),
                );
            }
        }
    }
}

fn validate_scene(root: &Path, full: &Path, rel_file: &str, report: &mut ValidationReport) {
    let text = match fs::read_to_string(full) {
        Ok(text) => text,
        Err(err) => {
            report.push(rel_file, format!("读取失败：{err}"));
            return;
        }
    };
    let data: serde_json::Value = match serde_json::from_str(&text) {
        Ok(data) => data,
        Err(err) => {
            report.push(rel_file, format!("JSON 解析失败：{err}"));
            return;
        }
    };
    let Some(obj) = data.as_object() else {
        report.push(rel_file, "场景根节点必须是 JSON 对象");
        return;
    };

    let version_ok = obj
        .get("version")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !version_ok {
        report.push(rel_file, "缺少必填字符串字段 `version`");
    }
    let name_ok = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !name_ok {
        report.push(rel_file, "缺少必填字符串字段 `name`");
    }

    if let Some(objects) = obj.get("objects") {
        match objects.as_array() {
            None => report.push(rel_file, "`objects` 必须是数组"),
            Some(objects) => {
                for (idx, item) in objects.iter().enumerate() {
                    let label = format!("objects[{idx}]");
                    let Some(object) = item.as_object() else {
                        report.push(rel_file, format!("{label} 必须是对象"));
                        continue;
                    };
                    let object_type = object.get("object_type").and_then(|v| v.as_str());
                    if !object_type
                        .map(|t| VALID_OBJECT_TYPES.contains(&t))
                        .unwrap_or(false)
                    {
                        let actual = object
                            .get("object_type")
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "undefined".to_string());
                        report.push(
                            rel_file,
                            format!(
                                "{label}.object_type 无效（期望 plane/cube/sphere/cylinder，实际为 {actual}）"
                            ),
                        );
                    }
                    if !is_vec_n(object.get("position"), 3) {
                        report.push(
                            rel_file,
                            format!("{label}.position 必须是长度为 3 的数值数组 [x, y, z]"),
                        );
                    }
                    if object.get("scale").is_some() && !is_vec_n(object.get("scale"), 3) {
                        report.push(
                            rel_file,
                            format!("{label}.scale 必须是长度为 3 的数值数组 [x, y, z]"),
                        );
                    }
                    if object.get("color").is_some() && !is_vec_n(object.get("color"), 3) {
                        report.push(
                            rel_file,
                            format!("{label}.color 必须是长度为 3 的数值数组 [r, g, b]"),
                        );
                    }
                    validate_script_bindings(
                        root,
                        rel_file,
                        &label,
                        object.get("script"),
                        report,
                    );
                }
            }
        }
    }

    if let Some(models) = obj.get("models") {
        match models.as_array() {
            None => report.push(rel_file, "`models` 必须是数组"),
            Some(models) => {
                let scene_dir = full.parent().unwrap_or(root);
                for (idx, item) in models.iter().enumerate() {
                    let label = format!("models[{idx}]");
                    let Some(model) = item.as_object() else {
                        report.push(rel_file, format!("{label} 必须是对象"));
                        continue;
                    };
                    let id_ok = model
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false);
                    if !id_ok {
                        report.push(rel_file, format!("{label}.id 必须是非空字符串"));
                    }
                    let model_path = model.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    if model_path.trim().is_empty() {
                        report.push(rel_file, format!("{label}.path 必须是非空字符串"));
                    } else if !Path::new(model_path).is_absolute() {
                        let from_root = root.join(model_path);
                        let from_scene = scene_dir.join(model_path);
                        if !from_root.exists() && !from_scene.exists() {
                            report.push(
                                rel_file,
                                format!("{label}.path 引用的模型文件不存在：{model_path}"),
                            );
                        }
                    } else if !Path::new(model_path).exists() {
                        report.push(
                            rel_file,
                            format!("{label}.path 引用的模型文件不存在：{model_path}"),
                        );
                    }
                    validate_script_bindings(root, rel_file, &label, model.get("script"), report);
                }
            }
        }
    }
}

/// 收集工程 assets/ 下所有 `.meta` 的 uuid（用于校验 prefab 的 model_uuid/prefab_ref）。
fn collect_meta_uuids(root: &Path) -> HashSet<String> {
    let mut uuids = HashSet::new();
    let metas = walk_files(&root.join("assets"), root, &|name: &str| name.ends_with(".meta"), 0);
    for path in metas {
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(uuid) = value.get("uuid").and_then(|v| v.as_str()) {
                    if !uuid.trim().is_empty() {
                        uuids.insert(uuid.to_string());
                    }
                }
            }
        }
    }
    uuids
}

fn validate_prefab(
    _root: &Path,
    full: &Path,
    rel_file: &str,
    meta_uuids: &HashSet<String>,
    report: &mut ValidationReport,
) {
    let text = match fs::read_to_string(full) {
        Ok(text) => text,
        Err(err) => {
            report.push(rel_file, format!("读取失败：{err}"));
            return;
        }
    };
    let data: serde_json::Value = match serde_json::from_str(&text) {
        Ok(data) => data,
        Err(err) => {
            report.push(rel_file, format!("JSON 解析失败：{err}"));
            return;
        }
    };
    let Some(obj) = data.as_object() else {
        report.push(rel_file, "Prefab 根节点必须是 JSON 对象");
        return;
    };
    if !obj.get("version").and_then(|v| v.as_str()).map(|s| !s.trim().is_empty()).unwrap_or(false) {
        report.push(rel_file, "缺少必填字符串字段 `version`");
    }
    if !obj.get("name").and_then(|v| v.as_str()).map(|s| !s.trim().is_empty()).unwrap_or(false) {
        report.push(rel_file, "缺少必填字符串字段 `name`");
    }
    let Some(nodes) = obj.get("nodes").and_then(|v| v.as_array()) else {
        report.push(rel_file, "`nodes` 必须是数组");
        return;
    };
    if let Some(root_nodes) = obj.get("root_nodes") {
        let Some(roots) = root_nodes.as_array() else {
            report.push(rel_file, "`root_nodes` 必须是数组");
            return;
        };
        for (idx, root_idx) in roots.iter().enumerate() {
            match root_idx.as_u64() {
                Some(value) if (value as usize) < nodes.len() => {}
                Some(value) => report.push(
                    rel_file,
                    format!("root_nodes[{idx}] 下标越界：{value}（nodes 长度 {}）", nodes.len()),
                ),
                None => report.push(rel_file, format!("root_nodes[{idx}] 必须是非负整数")),
            }
        }
    }
    for (idx, item) in nodes.iter().enumerate() {
        let label = format!("nodes[{idx}]");
        let Some(node) = item.as_object() else {
            report.push(rel_file, format!("{label} 必须是对象"));
            continue;
        };
        if !node.get("name").and_then(|v| v.as_str()).map(|s| !s.trim().is_empty()).unwrap_or(false) {
            report.push(rel_file, format!("{label}.name 必须是非空字符串"));
        }
        if let Some(children) = node.get("children") {
            let Some(children) = children.as_array() else {
                report.push(rel_file, format!("{label}.children 必须是数组"));
                continue;
            };
            for (c_idx, child) in children.iter().enumerate() {
                match child.as_u64() {
                    Some(value) if (value as usize) < nodes.len() => {}
                    Some(value) => report.push(
                        rel_file,
                        format!("{label}.children[{c_idx}] 下标越界：{value}"),
                    ),
                    None => report.push(
                        rel_file,
                        format!("{label}.children[{c_idx}] 必须是非负整数"),
                    ),
                }
            }
        }
        let has_mesh = node.get("mesh").is_some();
        let has_prefab_ref = node.get("prefab_ref").is_some();
        if has_mesh && has_prefab_ref {
            report.push(rel_file, format!("{label} 的 `mesh` 与 `prefab_ref` 互斥"));
        }
        if let Some(mesh) = node.get("mesh") {
            let Some(mesh) = mesh.as_object() else {
                report.push(rel_file, format!("{label}.mesh 必须是对象"));
                continue;
            };
            match mesh.get("type").and_then(|v| v.as_str()) {
                Some("model_ref") => {
                    let uuid = mesh.get("model_uuid").and_then(|v| v.as_str()).unwrap_or("");
                    if uuid.trim().is_empty() {
                        report.push(rel_file, format!("{label}.mesh.model_uuid 必须是非空字符串"));
                    } else if !meta_uuids.contains(uuid.trim()) {
                        report.push(
                            rel_file,
                            format!(
                                "{label}.mesh.model_uuid 引用的资源 UUID `{}` 不存在（assets/**/*.meta）",
                                uuid.trim()
                            ),
                        );
                    }
                }
                Some("procedural") => {
                    let object_type = mesh.get("object_type").and_then(|v| v.as_str()).unwrap_or("");
                    if !VALID_OBJECT_TYPES.contains(&object_type) {
                        report.push(
                            rel_file,
                            format!(
                                "{label}.mesh.object_type 无效（期望 plane/cube/sphere/cylinder，实际为 {object_type}）"
                            ),
                        );
                    }
                    for key in ["color", "dimensions"] {
                        if mesh.get(key).is_some() && !is_vec_n(mesh.get(key), 3) {
                            report.push(
                                rel_file,
                                format!("{label}.mesh.{key} 必须是长度为 3 的数值数组"),
                            );
                        }
                    }
                }
                Some(other) => report.push(
                    rel_file,
                    format!("{label}.mesh.type 未知：{other}（可用 model_ref/procedural）"),
                ),
                None => report.push(rel_file, format!("{label}.mesh 缺少字段 `type`")),
            }
        }
        if let Some(prefab_ref) = node.get("prefab_ref") {
            let uuid = prefab_ref.as_str().unwrap_or("");
            if uuid.trim().is_empty() {
                report.push(rel_file, format!("{label}.prefab_ref 必须是非空字符串"));
            } else if !meta_uuids.contains(uuid.trim()) {
                report.push(
                    rel_file,
                    format!(
                        "{label}.prefab_ref 引用的 Prefab UUID `{}` 不存在（assets/**/*.meta）",
                        uuid.trim()
                    ),
                );
            }
        }
        for section in ["transform", "overrides"] {
            if let Some(value) = node.get(section) {
                if !value.is_object() {
                    report.push(rel_file, format!("{label}.{section} 必须是对象"));
                    continue;
                }
                for key in ["translation", "rotation", "scale"] {
                    if value.get(key).is_some() && !is_vec_n(value.get(key), 3) {
                        report.push(
                            rel_file,
                            format!("{label}.{section}.{key} 必须是长度为 3 的数值数组"),
                        );
                    }
                }
            }
        }
    }
    // children 环检测
    let mut state = vec![0u8; nodes.len()];
    fn walk_cycle(
        nodes: &[serde_json::Value],
        index: usize,
        state: &mut [u8],
        rel_file: &str,
        report: &mut ValidationReport,
    ) {
        if index >= nodes.len() {
            return;
        }
        if state[index] == 1 {
            report.push(rel_file, format!("nodes[{index}] 的 children 存在环"));
            return;
        }
        if state[index] == 2 {
            return;
        }
        state[index] = 1;
        if let Some(children) = nodes[index].get("children").and_then(|v| v.as_array()) {
            for child in children {
                if let Some(child_idx) = child.as_u64().map(|n| n as usize) {
                    walk_cycle(nodes, child_idx, state, rel_file, report);
                }
            }
        }
        state[index] = 2;
    }
    for idx in 0..nodes.len() {
        if state[idx] == 0 {
            walk_cycle(nodes, idx, &mut state, rel_file, report);
        }
    }
}

fn validate_project_config(
    root: &Path,
    full: &Path,
    rel_file: &str,
    report: &mut ValidationReport,
) {
    let text = match fs::read_to_string(full) {
        Ok(text) => text,
        Err(error) => {
            report.push(rel_file, format!("读取失败：{error}"));
            return;
        }
    };
    for issue in project::validate_project_toml_text(root, &text) {
        report.push(rel_file, issue);
    }
}

fn validate_import_file(
    root: &Path,
    full: &Path,
    rel_file: &str,
    report: &mut ValidationReport,
) {
    let text = match fs::read_to_string(full) {
        Ok(text) => text,
        Err(error) => {
            report.push(rel_file, format!("读取失败：{error}"));
            return;
        }
    };
    let Some(source_rel) = import_settings::source_from_import_path(Path::new(rel_file)) else {
        report.push(rel_file, "无法从 .import.json 路径还原源资产");
        return;
    };
    let source_rel = source_rel.to_string_lossy().replace('\\', "/");
    let source_full = root.join(&source_rel);
    if let Err(error) = import_settings::parse_import_settings(&source_full, &text) {
        report.push(rel_file, error);
    }
    if !source_full.is_file() {
        report.push(rel_file, format!("源资产不存在：{source_rel}"));
    }
}

fn validate_material(root: &Path, full: &Path, rel_file: &str, report: &mut ValidationReport) {
    let text = match fs::read_to_string(full) {
        Ok(text) => text,
        Err(err) => {
            report.push(rel_file, format!("读取失败：{err}"));
            return;
        }
    };
    let data: serde_json::Value = match serde_json::from_str(&text) {
        Ok(data) => data,
        Err(err) => {
            report.push(rel_file, format!("JSON 解析失败：{err}"));
            return;
        }
    };
    let Some(obj) = data.as_object() else {
        report.push(rel_file, "材质根节点必须是 JSON 对象");
        return;
    };
    let name_ok = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !name_ok {
        report.push(rel_file, "缺少必填字符串字段 `name`");
    }
    if obj.get("base_color").is_some() && !is_vec_n(obj.get("base_color"), 4) {
        report.push(
            rel_file,
            "`base_color` 必须是长度为 4 的数值数组 [r, g, b, a]",
        );
    }
    if obj.get("emissive").is_some() && !is_vec_n(obj.get("emissive"), 3) {
        report.push(rel_file, "`emissive` 必须是长度为 3 的数值数组 [r, g, b]");
    }
    if let Some(alpha) = obj.get("alpha") {
        let mode = alpha.get("mode").and_then(|v| v.as_str());
        if !mode.map(|m| VALID_ALPHA_MODES.contains(&m)).unwrap_or(false) {
            report.push(rel_file, "`alpha.mode` 必须是 Opaque、Mask 或 Blend");
        }
    }
    let _ = root;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("geese-validate-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("config")).unwrap();
        fs::create_dir_all(dir.join("assets/scenes")).unwrap();
        fs::create_dir_all(dir.join("assets/materials")).unwrap();
        fs::create_dir_all(dir.join("assets/models")).unwrap();
        fs::create_dir_all(dir.join("scripts")).unwrap();
        dir
    }

    fn base_scene() -> serde_json::Value {
        serde_json::json!({
            "version": "1.0",
            "name": "demo",
            "models": [{
                "id": "box_1",
                "path": "assets/models/box.glb",
                "script": [{"path": "scripts/spin.py", "class": "Spin"}]
            }],
            "objects": [{
                "object_type": "plane",
                "position": [0.0, -1.0, 0.0],
                "scale": [10.0, 1.0, 10.0],
                "color": [0.35, 0.35, 0.38]
            }]
        })
    }

    fn write_base_project(root: &Path) {
        fs::write(
            root.join("assets/models/box.glb"),
            "dummy",
        )
        .unwrap();
        fs::write(
            root.join("scripts/spin.py"),
            "class Spin(behavior):\n    pass\n",
        )
        .unwrap();
        fs::write(
            root.join("assets/scenes/default.scene.json"),
            serde_json::to_string_pretty(&base_scene()).unwrap(),
        )
        .unwrap();
        fs::write(
            root.join("assets/materials/default.material.json"),
            r#"{"name":"default","base_color":[1,1,1,1],"alpha":{"mode":"Opaque"}}"#,
        )
        .unwrap();
    }

    #[test]
    fn valid_project_passes() {
        let root = tmp("ok");
        write_base_project(&root);
        let report = validate_project(&root, None);
        assert!(report.ok, "{:?}", report.issues);
        assert_eq!(report.checked_files.len(), 2);
        assert!(report
            .checked_files
            .contains(&"assets/scenes/default.scene.json".to_string()));
        assert!(report
            .checked_files
            .contains(&"assets/materials/default.material.json".to_string()));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn scene_errors_are_reported_with_reference_rules() {
        let root = tmp("scene-err");
        write_base_project(&root);
        let mut scene = base_scene();
        scene["version"] = serde_json::json!("");
        scene["objects"][0]["object_type"] = serde_json::json!("pyramid");
        scene["objects"][0]["position"] = serde_json::json!([0, 1]);
        scene["models"][0]["path"] = serde_json::json!("assets/models/missing.glb");
        scene["models"][0]["script"][0]["class"] = serde_json::json!("Missing");
        fs::write(
            root.join("assets/scenes/default.scene.json"),
            serde_json::to_string_pretty(&scene).unwrap(),
        )
        .unwrap();
        let report = validate_project(&root, None);
        assert!(!report.ok);
        let joined: Vec<String> = report.issues.iter().map(|i| i.message.clone()).collect();
        assert!(joined.iter().any(|m| m.contains("version")), "{joined:?}");
        assert!(joined.iter().any(|m| m.contains("object_type")), "{joined:?}");
        assert!(joined.iter().any(|m| m.contains("position")), "{joined:?}");
        assert!(joined.iter().any(|m| m.contains("模型文件不存在")), "{joined:?}");
        assert!(joined.iter().any(|m| m.contains("Missing")), "{joined:?}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn material_errors_and_invalid_json() {
        let root = tmp("mat-err");
        write_base_project(&root);
        fs::write(
            root.join("assets/materials/default.material.json"),
            r#"{"name":"","base_color":[1,1,1],"emissive":"x","alpha":{"mode":"Solid"}}"#,
        )
        .unwrap();
        fs::write(
            root.join("assets/materials/broken.material.json"),
            "{ not json",
        )
        .unwrap();
        let report = validate_project(&root, None);
        assert!(!report.ok);
        let joined: Vec<String> = report.issues.iter().map(|i| i.message.clone()).collect();
        assert!(joined.iter().any(|m| m.contains("`name`")), "{joined:?}");
        assert!(joined.iter().any(|m| m.contains("base_color")), "{joined:?}");
        assert!(joined.iter().any(|m| m.contains("alpha.mode")), "{joined:?}");
        assert!(joined.iter().any(|m| m.contains("JSON 解析失败")), "{joined:?}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn prefab_validation_reports_structure_and_uuid_refs() {
        let root = tmp("prefab");
        fs::create_dir_all(root.join("assets/prefabs")).unwrap();
        fs::write(root.join("assets/models/box.glb"), "dummy").unwrap();
        fs::write(
            root.join("assets/models/box.glb.meta"),
            r#"{"version":1,"uuid":"model-uuid","asset_type":"model"}"#,
        )
        .unwrap();
        fs::write(
            root.join("assets/prefabs/box.prefab.json"),
            r#"{
                "version": "1.0",
                "name": "Box",
                "nodes": [
                    { "name": "Root", "children": [1], "mesh": { "type": "model_ref", "model_uuid": "model-uuid" } },
                    { "name": "Glow", "mesh": { "type": "procedural", "object_type": "cube", "color": [1,0,0], "dimensions": [1,1,1] } }
                ],
                "root_nodes": [0]
            }"#,
        )
        .unwrap();
        fs::write(
            root.join("assets/prefabs/box.prefab.json.meta"),
            r#"{"version":1,"uuid":"prefab-uuid","asset_type":"prefab"}"#,
        )
        .unwrap();
        let report = validate_project(&root, Some("assets/prefabs/box.prefab.json"));
        assert!(report.ok, "{:?}", report.issues);
        assert!(report.checked_files.iter().any(|f| f.ends_with("box.prefab.json")));

        fs::write(
            root.join("assets/prefabs/bad.prefab.json"),
            r#"{
                "version": "1.0",
                "name": "Bad",
                "nodes": [
                    { "name": "A", "children": [1], "mesh": { "type": "procedural", "object_type": "cone" } },
                    { "name": "B", "children": [0], "prefab_ref": "missing-uuid", "mesh": { "type": "model_ref", "model_uuid": "missing-model" } }
                ],
                "root_nodes": [0, 9]
            }"#,
        )
        .unwrap();
        let report = validate_project(&root, Some("assets/prefabs/bad.prefab.json"));
        assert!(!report.ok);
        let joined = report
            .issues
            .iter()
            .map(|issue| issue.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("互斥"), "{joined}");
        assert!(joined.contains("object_type"), "{joined}");
        assert!(joined.contains("missing-model"), "{joined}");
        assert!(joined.contains("missing-uuid"), "{joined}");
        assert!(joined.contains("越界"), "{joined}");
        assert!(joined.contains("环"), "{joined}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn single_target_and_missing_target() {
        let root = tmp("target");
        write_base_project(&root);
        let report = validate_project(&root, Some("assets/scenes/default.scene.json"));
        assert!(report.ok);
        assert_eq!(
            report.checked_files,
            vec!["assets/scenes/default.scene.json".to_string()]
        );

        let missing = validate_project(&root, Some("assets/scenes/nope.scene.json"));
        assert!(!missing.ok);
        assert!(missing.issues[0].message.contains("文件不存在"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn project_config_validation_reports_known_fields_and_ignores_unknown() {
        let root = tmp("project-config");
        write_base_project(&root);
        fs::write(
            root.join("config/project.toml"),
            r#"
[project]
name = ""
scene = "assets/scenes/missing.scene.json"

[game]
type = "cobol"

[camera]
fov = 999
z_near = 5
z_far = 1
follow_offset = [0, 5]

[player]
move_speed = 0

[custom]
anything = 42
"#,
        )
        .unwrap();
        let report = validate_project(&root, None);
        assert!(!report.ok);
        assert!(report
            .checked_files
            .contains(&"config/project.toml".to_string()));
        let joined = report
            .issues
            .iter()
            .map(|issue| issue.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("project.name"), "{joined}");
        assert!(joined.contains("project.scene"), "{joined}");
        assert!(joined.contains("game.type"), "{joined}");
        assert!(joined.contains("camera.fov"), "{joined}");
        assert!(joined.contains("camera.z_far"), "{joined}");
        assert!(joined.contains("camera.follow_offset"), "{joined}");
        assert!(joined.contains("player.move_speed"), "{joined}");
        assert!(!joined.contains("custom"), "未知段保留不报错：{joined}");

        fs::write(
            root.join("config/project.toml"),
            r#"
[project]
name = "demo"
template = "empty"
scene = "assets/scenes/default.scene.json"

[custom]
anything = 42
"#,
        )
        .unwrap();
        let ok = validate_project(&root, None);
        assert!(ok.ok, "{:?}", ok.issues);
        assert!(ok.checked_files.iter().any(|f| f == "config/project.toml"));

        // 显式路径分派同样支持
        let target = validate_project(&root, Some("config/project.toml"));
        assert!(target.ok, "{:?}", target.issues);
        assert_eq!(
            target.checked_files,
            vec!["config/project.toml".to_string()]
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn import_settings_validation_reports_schema_and_missing_source() {
        let root = tmp("import-settings");
        fs::create_dir_all(root.join("assets/textures")).unwrap();
        fs::write(root.join("assets/textures/red.png"), "dummy").unwrap();
        fs::write(
            root.join("assets/textures/red.png.import.json"),
            r#"{ "format": "rgba8unorm-srgb", "mipmaps": false }"#,
        )
        .unwrap();
        let ok = validate_project(&root, Some("assets/textures/red.png.import.json"));
        assert!(ok.ok, "{:?}", ok.issues);
        assert_eq!(
            ok.checked_files,
            vec!["assets/textures/red.png.import.json".to_string()]
        );

        // 默认扫描也包含 .import.json 侧车
        let scan = validate_project(&root, None);
        assert!(scan
            .checked_files
            .iter()
            .any(|f| f == "assets/textures/red.png.import.json"));

        // 非法字段/范围/版本
        for (text, needle) in [
            (r#"{ "quality": 101 }"#, "quality"),
            (r#"{ "version": 2 }"#, "version"),
            (r#"{ "bogus": true }"#, "bogus"),
        ] {
            fs::write(root.join("assets/textures/red.png.import.json"), text).unwrap();
            let bad = validate_project(&root, Some("assets/textures/red.png.import.json"));
            assert!(!bad.ok, "{text} 应报错");
            let joined = bad
                .issues
                .iter()
                .map(|i| i.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(joined.contains(needle), "{text} -> {joined}");
        }

        // 源资产缺失
        fs::write(
            root.join("assets/textures/missing.png.import.json"),
            "{}",
        )
        .unwrap();
        let missing = validate_project(&root, Some("assets/textures/missing.png.import.json"));
        assert!(!missing.ok);
        let joined = missing
            .issues
            .iter()
            .map(|i| i.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("源资产不存在"), "{joined}");

        // 不支持的源类型
        fs::write(root.join("assets/models/notes.txt"), "x").unwrap();
        fs::write(root.join("assets/models/notes.txt.import.json"), "{}").unwrap();
        let unsupported = validate_project(&root, Some("assets/models/notes.txt.import.json"));
        assert!(!unsupported.ok);
        let joined = unsupported
            .issues
            .iter()
            .map(|i| i.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("不支持"), "{joined}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn class_definition_detection_handles_arguments_and_indent() {
        assert!(has_class_definition("class Spin(behavior):\n    pass", "Spin"));
        assert!(has_class_definition("  class  Spin :\n", "Spin"));
        assert!(!has_class_definition("class Spinner:\n", "Spin"));
        assert!(!has_class_definition("# class Spin\n", "Spin"));
    }
}
