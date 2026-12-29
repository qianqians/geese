//! `geese assets` / `geese find`：只读资产清单（类型 / 大小 / 引用 / cooked 状态）。
//!
//! 扫描 `<工程>/assets/**` 与 `<工程>/scripts/**/*.py`（跳过隐藏目录/符号链接、`.meta`、
//! `*.import.json`），按后缀分类；依赖解析覆盖 scene / material / prefab / glTF / avatar /
//! `.anim.json` sidecar，同时反推 `referenced_by`；cooked 状态直接对照
//! `.geese/cooked/cook.manifest.json` 与 `config::import_settings` 的生效设置哈希。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use config::import_settings;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli::{AssetsOptions, FindOptions};
use crate::project;

const MAX_WALK_DEPTH: usize = 8;

/// 资产类型（字符串形式写入报告/JSON）。
pub const KINDS: &[&str] = &[
    "model",
    "texture",
    "material",
    "scene",
    "prefab",
    "animation",
    "anim_graph",
    "ui",
    "script",
    "audio",
    "shader",
    "font",
    "other",
];

pub fn is_known_kind(kind: &str) -> bool {
    KINDS.contains(&kind)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetEntry {
    /// 相对工程根、`/` 分隔的路径。
    pub path: String,
    pub kind: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    pub dependencies: Vec<String>,
    pub referenced_by: Vec<String>,
    pub missing_references: Vec<String>,
    /// 仅可烘焙纹理/模型：`up_to_date` / `needs_cook` / `error`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooked: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetReport {
    pub assets: Vec<AssetEntry>,
}

struct SourceFile {
    abs: PathBuf,
    rel: String,
    kind: &'static str,
}

fn classify_name(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".meta") || lower.ends_with(import_settings::IMPORT_SUFFIX) {
        return None;
    }
    Some(if lower.ends_with(".material.json") {
        "material"
    } else if lower.ends_with(".scene.json") {
        "scene"
    } else if lower.ends_with(".prefab.json") {
        "prefab"
    } else if lower.ends_with(".anim-graph.json") {
        "anim_graph"
    } else if lower.ends_with(".ui.json") {
        "ui"
    } else if lower.ends_with(".anim.json") || lower.ends_with(".avatar.json") {
        "animation"
    } else if lower.ends_with(".gltf") || lower.ends_with(".glb") {
        "model"
    } else if lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
    {
        "texture"
    } else if lower.ends_with(".wav") || lower.ends_with(".ogg") || lower.ends_with(".mp3") {
        "audio"
    } else if lower.ends_with(".wesl") || lower.ends_with(".wgsl") {
        "shader"
    } else if lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc") {
        "font"
    } else if lower.ends_with(".py") {
        "script"
    } else {
        "other"
    })
}

/// 扫描工程并计算完整资产报告（只读，不创建 `.meta` 或任何文件）。
pub fn scan_project(project_root: &Path) -> Result<AssetReport, String> {
    let mut files = Vec::new();
    let assets = project_root.join("assets");
    if assets.is_dir() {
        walk_assets(&assets, project_root, 0, &mut files);
    }
    let scripts = project_root.join("scripts");
    if scripts.is_dir() {
        walk_scripts(&scripts, project_root, 0, &mut files);
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));

    let all_paths: BTreeSet<String> = files.iter().map(|file| file.rel.clone()).collect();
    let mut uuid_to_path: HashMap<String, String> = HashMap::new();
    let mut file_uuid: HashMap<String, String> = HashMap::new();
    for file in &files {
        if let Some(uuid) = read_meta_uuid(&file.abs) {
            uuid_to_path.insert(uuid.clone(), file.rel.clone());
            file_uuid.insert(file.rel.clone(), uuid);
        }
    }
    let manifest = load_cook_manifest(project_root);
    let ctx = RefContext {
        root: project_root,
        all_paths: &all_paths,
        uuid_to_path: &uuid_to_path,
    };

    let mut entries: Vec<AssetEntry> = Vec::with_capacity(files.len());
    for file in &files {
        let size = fs::metadata(&file.abs).map(|meta| meta.len()).unwrap_or(0);
        let (deps, missing) = collect_dependencies(file, &ctx);
        let (cooked, import_file, import_error) = cook_status(file, project_root, &manifest);
        entries.push(AssetEntry {
            path: file.rel.clone(),
            kind: file.kind.to_string(),
            size,
            uuid: file_uuid.get(&file.rel).cloned(),
            dependencies: deps.into_iter().collect(),
            referenced_by: Vec::new(),
            missing_references: missing.into_iter().collect(),
            cooked,
            import_file,
            import_error,
        });
    }

    // 反推 referenced_by（依赖只会指向清单内存在的资产）。
    let path_index: BTreeMap<String, usize> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.path.clone(), index))
        .collect();
    let mut referenced_by: HashMap<usize, BTreeSet<String>> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        for dep in &entry.dependencies {
            if let Some(&dep_index) = path_index.get(dep) {
                if dep_index != index {
                    referenced_by
                        .entry(dep_index)
                        .or_default()
                        .insert(entry.path.clone());
                }
            }
        }
    }
    for (index, refs) in referenced_by {
        entries[index].referenced_by = refs.into_iter().collect();
    }

    Ok(AssetReport { assets: entries })
}

fn walk_assets(dir: &Path, root: &Path, depth: usize, out: &mut Vec<SourceFile>) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(dir_entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = dir_entries.filter_map(Result::ok).collect();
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
            walk_assets(&path, root, depth + 1, out);
        } else if meta.is_file() {
            if let Some(kind) = classify_name(name) {
                let rel = path
                    .strip_prefix(root)
                    .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                    .ok();
                if let Some(rel) = rel {
                    out.push(SourceFile {
                        abs: path,
                        rel,
                        kind,
                    });
                }
            }
        }
    }
}

fn walk_scripts(dir: &Path, root: &Path, depth: usize, out: &mut Vec<SourceFile>) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(dir_entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = dir_entries.filter_map(Result::ok).collect();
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
            walk_scripts(&path, root, depth + 1, out);
        } else if meta.is_file() && name.to_ascii_lowercase().ends_with(".py") {
            let rel = path
                .strip_prefix(root)
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .ok();
            if let Some(rel) = rel {
                out.push(SourceFile {
                    abs: path,
                    rel,
                    kind: "script",
                });
            }
        }
    }
}

fn read_meta_uuid(abs: &Path) -> Option<String> {
    let mut meta_path = abs.as_os_str().to_os_string();
    meta_path.push(".meta");
    let text = fs::read_to_string(PathBuf::from(meta_path)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("uuid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|uuid| !uuid.is_empty())
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// 引用解析
// ---------------------------------------------------------------------------

struct RefContext<'a> {
    root: &'a Path,
    all_paths: &'a BTreeSet<String>,
    uuid_to_path: &'a HashMap<String, String>,
}

fn normalize_rel(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in replaced.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn join_rel(base: &str, raw: &str) -> String {
    if base.is_empty() {
        normalize_rel(raw)
    } else {
        normalize_rel(&format!("{base}/{raw}"))
    }
}

fn parent_rel(rel: &str) -> String {
    Path::new(rel)
        .parent()
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

impl RefContext<'_> {
    fn push_path(
        &self,
        deps: &mut BTreeSet<String>,
        missing: &mut BTreeSet<String>,
        base_rel: Option<&str>,
        raw: &str,
    ) {
        let raw = raw.trim();
        if raw.is_empty() {
            return;
        }
        let mut candidates: Vec<String> = Vec::new();
        if Path::new(raw).is_absolute() {
            if let Ok(rel) = Path::new(raw).strip_prefix(self.root) {
                candidates.push(normalize_rel(&rel.to_string_lossy()));
            } else {
                candidates.push(normalize_rel(raw));
            }
        } else {
            if let Some(base) = base_rel {
                candidates.push(join_rel(base, raw));
            }
            candidates.push(normalize_rel(raw));
        }
        for candidate in &candidates {
            if self.all_paths.contains(candidate) {
                deps.insert(candidate.clone());
                return;
            }
        }
        missing.insert(candidates.into_iter().next().unwrap_or_else(|| normalize_rel(raw)));
    }

    fn push_uuid(&self, deps: &mut BTreeSet<String>, missing: &mut BTreeSet<String>, uuid: &str) {
        let uuid = uuid.trim();
        if uuid.is_empty() {
            return;
        }
        match self.uuid_to_path.get(uuid) {
            Some(path) => {
                deps.insert(path.clone());
            }
            None => {
                missing.insert(uuid.to_string());
            }
        }
    }
}

fn read_json(abs: &Path) -> Option<Value> {
    let text = fs::read_to_string(abs).ok()?;
    serde_json::from_str(&text).ok()
}

fn collect_scripts(
    ctx: &RefContext<'_>,
    value: &Value,
    deps: &mut BTreeSet<String>,
    missing: &mut BTreeSet<String>,
) {
    if let Some(scripts) = value.get("script").and_then(Value::as_array) {
        for script in scripts {
            if let Some(path) = script.get("path").and_then(Value::as_str) {
                ctx.push_path(deps, missing, None, path);
            }
        }
    }
}

fn collect_dependencies(
    file: &SourceFile,
    ctx: &RefContext<'_>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut deps = BTreeSet::new();
    let mut missing = BTreeSet::new();
    match file.kind {
        "scene" => {
            let Some(value) = read_json(&file.abs) else {
                return (deps, missing);
            };
            let base = parent_rel(&file.rel);
            if let Some(models) = value.get("models").and_then(Value::as_array) {
                for model in models {
                    if let Some(path) = model.get("path").and_then(Value::as_str) {
                        ctx.push_path(&mut deps, &mut missing, Some(&base), path);
                    }
                    collect_scripts(ctx, model, &mut deps, &mut missing);
                }
            }
            if let Some(instances) = value.get("prefab_instances").and_then(Value::as_array) {
                for instance in instances {
                    if let Some(uuid) = instance.get("prefab_uuid").and_then(Value::as_str) {
                        ctx.push_uuid(&mut deps, &mut missing, uuid);
                    }
                }
            }
            if let Some(objects) = value.get("objects").and_then(Value::as_array) {
                for object in objects {
                    collect_scripts(ctx, object, &mut deps, &mut missing);
                }
            }
        }
        "material" => {
            let Some(value) = read_json(&file.abs) else {
                return (deps, missing);
            };
            if let Some(textures) = value.get("textures").and_then(Value::as_object) {
                for slot in textures.values() {
                    if let Some(path) = slot.get("path").and_then(Value::as_str) {
                        ctx.push_path(&mut deps, &mut missing, None, path);
                    } else if let Some(path) = slot.as_str() {
                        ctx.push_path(&mut deps, &mut missing, None, path);
                    }
                }
            }
        }
        "prefab" => {
            let Some(value) = read_json(&file.abs) else {
                return (deps, missing);
            };
            if let Some(nodes) = value.get("nodes").and_then(Value::as_array) {
                for node in nodes {
                    if let Some(mesh) = node.get("mesh") {
                        if mesh.get("type").and_then(Value::as_str) == Some("model_ref") {
                            if let Some(uuid) = mesh.get("model_uuid").and_then(Value::as_str) {
                                ctx.push_uuid(&mut deps, &mut missing, uuid);
                            }
                        }
                    }
                    if let Some(uuid) = node.get("prefab_ref").and_then(Value::as_str) {
                        ctx.push_uuid(&mut deps, &mut missing, uuid);
                    }
                }
            }
        }
        "model" => {
            if file.rel.to_ascii_lowercase().ends_with(".gltf") {
                if let Some(value) = read_json(&file.abs) {
                    let base = parent_rel(&file.rel);
                    for key in ["buffers", "images"] {
                        if let Some(items) = value.get(key).and_then(Value::as_array) {
                            for item in items {
                                if let Some(uri) = item.get("uri").and_then(Value::as_str) {
                                    if !uri.starts_with("data:") {
                                        ctx.push_path(&mut deps, &mut missing, Some(&base), uri);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        "animation" => {
            let lower = file.rel.to_ascii_lowercase();
            if lower.ends_with(".avatar.json") {
                if let Some(value) = read_json(&file.abs) {
                    if let Some(path) = value.get("gltf_path").and_then(Value::as_str) {
                        let base = parent_rel(&file.rel);
                        ctx.push_path(&mut deps, &mut missing, Some(&base), path);
                    }
                }
            } else if lower.ends_with(".anim.json") {
                if let Some(source) = file.rel.strip_suffix(".anim.json") {
                    if ctx.all_paths.contains(source) {
                        deps.insert(source.to_string());
                    } else {
                        missing.insert(source.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    deps.remove(&file.rel);
    missing.remove(&file.rel);
    (deps, missing)
}

// ---------------------------------------------------------------------------
// cooked 状态
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ManifestEntry {
    kind: String,
    source_hash: String,
    settings_hash: String,
    outputs: Vec<String>,
}

type ManifestIndex = BTreeMap<String, ManifestEntry>;

fn load_cook_manifest(project_root: &Path) -> ManifestIndex {
    let mut index = ManifestIndex::new();
    let path = asset_manifest_path(project_root);
    let Some(value) = read_json(&path) else {
        return index;
    };
    if value.get("version").and_then(Value::as_u64) != Some(1) {
        return index;
    }
    let Some(entries) = value.get("entries").and_then(Value::as_array) else {
        return index;
    };
    for entry in entries {
        let Some(source) = entry.get("source").and_then(Value::as_str) else {
            continue;
        };
        let Some(kind) = entry.get("kind").and_then(Value::as_str) else {
            continue;
        };
        let Some(source_hash) = entry.get("source_hash").and_then(Value::as_str) else {
            continue;
        };
        let Some(settings_hash) = entry.get("settings_hash").and_then(Value::as_str) else {
            continue;
        };
        let outputs = entry
            .get("outputs")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        index.insert(
            source.to_string(),
            ManifestEntry {
                kind: kind.to_string(),
                source_hash: source_hash.to_string(),
                settings_hash: settings_hash.to_string(),
                outputs,
            },
        );
    }
    index
}

fn asset_manifest_path(project_root: &Path) -> PathBuf {
    project_root
        .join(".geese")
        .join("cooked")
        .join("cook.manifest.json")
}

fn expected_output_rel(source_rel: &str, kind: &str) -> String {
    let mut path = PathBuf::from(source_rel);
    path.set_extension(if kind == "texture" { "gtex" } else { "gmesh" });
    format!(
        ".geese/cooked/{}",
        path.to_string_lossy().replace('\\', "/")
    )
}

fn cook_status(
    file: &SourceFile,
    project_root: &Path,
    manifest: &ManifestIndex,
) -> (Option<String>, Option<String>, Option<String>) {
    if file.kind != "texture" && file.kind != "model" {
        return (None, None, None);
    }
    let sidecar = import_settings::import_path_for(&file.abs);
    let import_file = sidecar
        .is_file()
        .then(|| format!("{}{}", file.rel, import_settings::IMPORT_SUFFIX));
    let settings = match import_settings::load_effective_settings(&file.abs) {
        Ok(settings) => settings,
        Err(error) => {
            return (Some("error".to_string()), import_file, Some(error));
        }
    };
    let bytes = match fs::read(&file.abs) {
        Ok(bytes) => bytes,
        Err(_) => return (Some("error".to_string()), import_file, None),
    };
    let source_hash = import_settings::content_hash(&bytes);
    let settings_hash = settings.settings_hash();
    let expected_kind = if file.kind == "texture" {
        "texture"
    } else {
        "mesh"
    };
    let output = expected_output_rel(&file.rel, file.kind);
    let up_to_date = manifest
        .get(&file.rel)
        .map(|entry| {
            entry.kind == expected_kind
                && entry.source_hash == source_hash
                && entry.settings_hash == settings_hash
                && entry.outputs.iter().any(|item| item == &output)
                && project_root.join(&output).is_file()
        })
        .unwrap_or(false);
    (
        Some(if up_to_date { "up_to_date" } else { "needs_cook" }.to_string()),
        import_file,
        None,
    )
}

// ---------------------------------------------------------------------------
// 过滤 / 输出
// ---------------------------------------------------------------------------

pub fn filter_assets(assets: &[AssetEntry], query: Option<&str>, kind: Option<&str>) -> Vec<AssetEntry> {
    let query = query.map(|q| q.trim().to_ascii_lowercase()).filter(|q| !q.is_empty());
    let kind = kind.map(|k| k.trim().to_ascii_lowercase()).filter(|k| !k.is_empty());
    assets
        .iter()
        .filter(|asset| {
            if let Some(kind) = &kind {
                if asset.kind != *kind {
                    return false;
                }
            }
            if let Some(query) = &query {
                let hay = asset.path.to_ascii_lowercase();
                if !hay.contains(query) && !asset.kind.contains(query) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect()
}

fn validate_kind_option(kind: &Option<String>) -> Result<(), String> {
    if let Some(kind) = kind {
        if !is_known_kind(kind) {
            return Err(format!(
                "未知资产类型：{kind}（可用：{}）",
                KINDS.join(" / ")
            ));
        }
    }
    Ok(())
}

pub fn run_assets(cwd: &Path, options: &AssetsOptions) -> Result<i32, String> {
    validate_kind_option(&options.kind)?;
    let root = project::require_root(cwd)?;
    let report = scan_project(&root)?;
    let assets = filter_assets(&report.assets, None, options.kind.as_deref());
    print_report(&assets, options.json)?;
    Ok(0)
}

pub fn run_find(cwd: &Path, options: &FindOptions) -> Result<i32, String> {
    validate_kind_option(&options.kind)?;
    let root = project::require_root(cwd)?;
    let report = scan_project(&root)?;
    let assets = filter_assets(&report.assets, Some(&options.pattern), options.kind.as_deref());
    print_report(&assets, options.json)?;
    Ok(0)
}

fn print_report(assets: &[AssetEntry], json: bool) -> Result<(), String> {
    if json {
        let report = AssetReport {
            assets: assets.to_vec(),
        };
        let text = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("序列化资产报告失败：{e}"))?;
        println!("{text}");
        return Ok(());
    }
    if assets.is_empty() {
        println!("没有匹配的资产");
        return Ok(());
    }
    println!(
        "{:<10} {:>10}  {:<12} {:<14} {}",
        "TYPE", "SIZE", "COOKED", "REFS", "PATH"
    );
    for asset in assets {
        let cooked = asset.cooked.as_deref().unwrap_or("-");
        let refs = format!(
            "d{}/r{}",
            asset.dependencies.len(),
            asset.referenced_by.len()
        );
        let mut extra = String::new();
        if !asset.missing_references.is_empty() {
            extra.push_str(&format!(
                "  !missing=[{}]",
                asset.missing_references.join(", ")
            ));
        }
        if let Some(error) = &asset.import_error {
            extra.push_str(&format!("  !import={error}"));
        }
        println!(
            "{:<10} {:>10}  {:<12} {:<14} {}{}",
            asset.kind,
            format_size(asset.size),
            cooked,
            refs,
            asset.path,
            extra
        );
    }
    Ok(())
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "geese-cli-assets-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("assets/models")).unwrap();
        fs::create_dir_all(dir.join("assets/textures")).unwrap();
        fs::create_dir_all(dir.join("assets/materials")).unwrap();
        fs::create_dir_all(dir.join("assets/scenes")).unwrap();
        fs::create_dir_all(dir.join("assets/prefabs")).unwrap();
        fs::create_dir_all(dir.join("assets/animations")).unwrap();
        fs::create_dir_all(dir.join("scripts")).unwrap();
        fs::write(dir.join("config_dummy"), "x").ok();
        dir
    }

    fn write_meta(path: &Path, uuid: &str) {
        let mut meta = path.as_os_str().to_os_string();
        meta.push(".meta");
        fs::write(PathBuf::from(meta), format!(r#"{{"version":1,"uuid":"{uuid}","asset_type":"other"}}"#))
            .unwrap();
    }

    #[test]
    fn scan_builds_bidirectional_references_and_missing_refs() {
        let root = tmp("refs");
        fs::write(root.join("assets/models/hero.gltf"), r#"{"buffers":[{"uri":"hero.bin"}],"images":[{"uri":"../textures/red.png"}]}"#).unwrap();
        fs::write(root.join("assets/models/hero.bin"), b"bin").unwrap();
        fs::write(root.join("assets/models/hero.gltf.meta"), "dummy").ok();
        write_meta(&root.join("assets/models/hero.gltf"), "uuid-hero");
        fs::write(root.join("assets/textures/red.png"), b"png").unwrap();
        write_meta(&root.join("assets/textures/red.png"), "uuid-red");
        fs::write(
            root.join("assets/materials/m.material.json"),
            r#"{"version":2,"name":"m","textures":{"base_color":{"path":"assets/textures/red.png"},"normal":{"path":"assets/textures/missing.png"}}}"#,
        )
        .unwrap();
        write_meta(&root.join("assets/materials/m.material.json"), "uuid-mat");
        fs::write(
            root.join("assets/scenes/default.scene.json"),
            r#"{"version":"1.0","name":"s","models":[{"id":"hero","path":"../models/hero.gltf","script":[{"path":"scripts/spin.py","class":"Spin"}]}],"prefab_instances":[{"id":"p","prefab_uuid":"uuid-prefab"}]}"#,
        )
        .unwrap();
        write_meta(&root.join("assets/scenes/default.scene.json"), "uuid-scene");
        fs::write(
            root.join("assets/prefabs/box.prefab.json"),
            r#"{"version":"1.0","name":"box","nodes":[{"name":"Root","mesh":{"type":"model_ref","model_uuid":"uuid-hero"}}],"root_nodes":[0]}"#,
        )
        .unwrap();
        write_meta(&root.join("assets/prefabs/box.prefab.json"), "uuid-prefab");
        fs::write(root.join("scripts/spin.py"), "class Spin(behavior):\n    pass\n").unwrap();
        fs::write(
            root.join("assets/models/hero.gltf.anim.json"),
            r#"{"version":"1.0","clips":[]}"#,
        ).unwrap();
        fs::write(root.join("assets/models/hero.bin.meta"), "ignored").ok();
        fs::write(root.join("assets/textures/red.png.import.json"), "{}").unwrap();
        fs::write(root.join("assets/.hidden/x.png"), "x").ok();

        let report = scan_project(&root).unwrap();
        let by_path: BTreeMap<&str, &AssetEntry> = report
            .assets
            .iter()
            .map(|asset| (asset.path.as_str(), asset))
            .collect();
        assert!(!by_path.contains_key("assets/textures/red.png.import.json"), "import sidecar 不作为资产");
        assert!(!by_path.keys().any(|p| p.contains(".hidden")));
        assert_eq!(by_path.len(), 8, "{:?}", by_path.keys().collect::<Vec<_>>());
        assert_eq!(by_path["assets/models/hero.gltf"].kind, "model");
        assert_eq!(by_path["assets/models/hero.gltf"].uuid.as_deref(), Some("uuid-hero"));
        assert_eq!(by_path["assets/models/hero.gltf"].dependencies, vec!["assets/models/hero.bin", "assets/textures/red.png"]);
        assert_eq!(by_path["assets/textures/red.png"].referenced_by, vec!["assets/materials/m.material.json", "assets/models/hero.gltf"]);
        assert_eq!(by_path["assets/models/hero.gltf"].referenced_by, vec!["assets/models/hero.gltf.anim.json", "assets/prefabs/box.prefab.json", "assets/scenes/default.scene.json"]);
        assert_eq!(by_path["assets/materials/m.material.json"].missing_references, vec!["assets/textures/missing.png"]);
        assert_eq!(by_path["assets/scenes/default.scene.json"].dependencies, vec!["assets/models/hero.gltf", "assets/prefabs/box.prefab.json", "scripts/spin.py"]);
        assert_eq!(by_path["assets/models/hero.gltf.anim.json"].dependencies, vec!["assets/models/hero.gltf"]);
        assert_eq!(by_path["scripts/spin.py"].referenced_by, vec!["assets/scenes/default.scene.json"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cook_status_reports_up_to_date_needs_cook_and_import_error() {
        let root = tmp("cooked");
        let texture = root.join("assets/textures/red.png");
        fs::write(&texture, b"png-bytes").unwrap();
        let model = root.join("assets/models/m.gltf");
        fs::write(&model, b"gltf-bytes").unwrap();
        fs::create_dir_all(root.join(".geese/cooked/assets/textures")).unwrap();
        fs::write(root.join(".geese/cooked/assets/textures/red.gtex"), b"out").unwrap();
        let settings = import_settings::TextureImportSettings::default();
        let source_hash = import_settings::content_hash(b"png-bytes");
        fs::write(
            asset_manifest_path(&root),
            serde_json::json!({
                "version": 1,
                "entries": [{
                    "source": "assets/textures/red.png",
                    "kind": "texture",
                    "source_hash": source_hash,
                    "settings_hash": settings.settings_hash(),
                    "outputs": [".geese/cooked/assets/textures/red.gtex"]
                }]
            })
            .to_string(),
        )
        .unwrap();
        // 改设置（mipmaps=false）→ 哈希变化 → needs_cook
        fs::write(root.join("assets/textures/red.png.import.json"), r#"{"mipmaps": false}"#).unwrap();
        // 模型导入设置非法 → cooked=error + import_error
        fs::write(root.join("assets/models/m.gltf.import.json"), r#"{"weld_tolerance": -2}"#).unwrap();

        let report = scan_project(&root).unwrap();
        let texture_entry = report.assets.iter().find(|a| a.path.ends_with("red.png")).unwrap();
        assert_eq!(texture_entry.cooked.as_deref(), Some("needs_cook"));
        assert_eq!(texture_entry.import_file.as_deref(), Some("assets/textures/red.png.import.json"));
        let model_entry = report.assets.iter().find(|a| a.path.ends_with("m.gltf")).unwrap();
        assert_eq!(model_entry.cooked.as_deref(), Some("error"));
        assert!(model_entry.import_error.as_deref().unwrap().contains("weld_tolerance"));

        // 去掉非法侧车并移除设置变更 → up_to_date
        fs::remove_file(root.join("assets/models/m.gltf.import.json")).unwrap();
        fs::remove_file(root.join("assets/textures/red.png.import.json")).unwrap();
        let report = scan_project(&root).unwrap();
        let texture_entry = report.assets.iter().find(|a| a.path.ends_with("red.png")).unwrap();
        assert_eq!(texture_entry.cooked.as_deref(), Some("up_to_date"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn filter_matches_kind_and_substring() {
        let assets = vec![
            AssetEntry {
                path: "assets/models/Hero.glb".into(),
                kind: "model".into(),
                size: 1,
                uuid: None,
                dependencies: vec![],
                referenced_by: vec![],
                missing_references: vec![],
                cooked: Some("needs_cook".into()),
                import_file: None,
                import_error: None,
            },
            AssetEntry {
                path: "assets/textures/red.png".into(),
                kind: "texture".into(),
                size: 2,
                uuid: None,
                dependencies: vec![],
                referenced_by: vec![],
                missing_references: vec![],
                cooked: None,
                import_file: None,
                import_error: None,
            },
        ];
        assert_eq!(filter_assets(&assets, Some("hero"), None).len(), 1);
        assert_eq!(filter_assets(&assets, Some(".png"), None).len(), 1);
        assert_eq!(filter_assets(&assets, Some("MODEL"), None).len(), 1);
        assert_eq!(filter_assets(&assets, None, Some("texture")).len(), 1);
        assert!(filter_assets(&assets, Some("hero"), Some("texture")).is_empty());
    }
}
