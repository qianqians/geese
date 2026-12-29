//! scene 编辑器左栏的统一资源扫描：模型 / 贴图 / 材质 / 场景 / Prefab / 动画 / 脚本等。
//!
//! 纯文件扫描（不写 `.meta`，不改工程）；纹理/模型的 cooked 状态对照
//! `.geese/cooked/cook.manifest.json` 与源旁 `.import.json` 的生效设置哈希
//! （与 `geese assets` / `geese cook` 共用 `config::import_settings`）。

use std::fs;
use std::path::{Path, PathBuf};

use asset::cooked::{manifest_path, CookManifest};
use config::import_settings;

use crate::models::ModelEntry;

const MAX_WALK_DEPTH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Model,
    Texture,
    Material,
    Scene,
    Prefab,
    Animation,
    AnimGraph,
    Ui,
    Script,
    Audio,
    Shader,
    Font,
    Other,
}

impl ResourceKind {
    pub const ALL: [ResourceKind; 13] = [
        ResourceKind::Model,
        ResourceKind::Texture,
        ResourceKind::Material,
        ResourceKind::Scene,
        ResourceKind::Prefab,
        ResourceKind::Animation,
        ResourceKind::AnimGraph,
        ResourceKind::Ui,
        ResourceKind::Script,
        ResourceKind::Audio,
        ResourceKind::Shader,
        ResourceKind::Font,
        ResourceKind::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ResourceKind::Model => "model",
            ResourceKind::Texture => "texture",
            ResourceKind::Material => "material",
            ResourceKind::Scene => "scene",
            ResourceKind::Prefab => "prefab",
            ResourceKind::Animation => "animation",
            ResourceKind::AnimGraph => "anim_graph",
            ResourceKind::Ui => "ui",
            ResourceKind::Script => "script",
            ResourceKind::Audio => "audio",
            ResourceKind::Shader => "shader",
            ResourceKind::Font => "font",
            ResourceKind::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ResourceKind::Model => "模型",
            ResourceKind::Texture => "贴图",
            ResourceKind::Material => "材质",
            ResourceKind::Scene => "场景",
            ResourceKind::Prefab => "Prefab",
            ResourceKind::Animation => "动画",
            ResourceKind::AnimGraph => "动画图",
            ResourceKind::Ui => "UI",
            ResourceKind::Script => "脚本",
            ResourceKind::Audio => "音频",
            ResourceKind::Shader => "着色器",
            ResourceKind::Font => "字体",
            ResourceKind::Other => "其他",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceCookState {
    UpToDate,
    NeedsCook,
    Error,
}

impl ResourceCookState {
    pub fn as_str(self) -> &'static str {
        match self {
            ResourceCookState::UpToDate => "up_to_date",
            ResourceCookState::NeedsCook => "needs_cook",
            ResourceCookState::Error => "error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ResourceEntry {
    pub kind: ResourceKind,
    pub path: PathBuf,
    /// 相对工作目录、`/` 分隔的路径。
    pub rel: String,
    pub size: u64,
    pub cooked: Option<ResourceCookState>,
    pub import_error: Option<String>,
    /// 模型条目携带拖拽 payload（其它类型为 None）。
    pub model: Option<ModelEntry>,
}

impl ResourceEntry {
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| self.rel.clone())
    }
}

fn classify_name(name: &str) -> Option<ResourceKind> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".meta") || lower.ends_with(import_settings::IMPORT_SUFFIX) {
        return None;
    }
    Some(if lower.ends_with(".material.json") {
        ResourceKind::Material
    } else if lower.ends_with(".scene.json") {
        ResourceKind::Scene
    } else if lower.ends_with(".prefab.json") {
        ResourceKind::Prefab
    } else if lower.ends_with(".anim-graph.json") {
        ResourceKind::AnimGraph
    } else if lower.ends_with(".ui.json") {
        ResourceKind::Ui
    } else if lower.ends_with(".anim.json") || lower.ends_with(".avatar.json") {
        ResourceKind::Animation
    } else if crate::models::is_model_file(Path::new(name)) {
        ResourceKind::Model
    } else if lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
    {
        ResourceKind::Texture
    } else if lower.ends_with(".wav") || lower.ends_with(".ogg") || lower.ends_with(".mp3") {
        ResourceKind::Audio
    } else if lower.ends_with(".wesl") || lower.ends_with(".wgsl") {
        ResourceKind::Shader
    } else if lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc") {
        ResourceKind::Font
    } else if lower.ends_with(".py") {
        ResourceKind::Script
    } else {
        ResourceKind::Other
    })
}

struct RawFile {
    abs: PathBuf,
    rel: String,
    kind: ResourceKind,
}

fn walk_files(dir: &Path, workdir: &Path, scripts_only: bool, depth: usize, out: &mut Vec<RawFile>) {
    if depth > MAX_WALK_DEPTH {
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
            walk_files(&path, workdir, scripts_only, depth + 1, out);
        } else if meta.is_file() {
            if scripts_only && !name.to_ascii_lowercase().ends_with(".py") {
                continue;
            }
            let kind = if scripts_only {
                Some(ResourceKind::Script)
            } else {
                classify_name(name)
            };
            let Some(kind) = kind else { continue };
            let rel = path
                .strip_prefix(workdir)
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .ok();
            if let Some(rel) = rel {
                out.push(RawFile { abs: path, rel, kind });
            }
        }
    }
}

fn expected_output_rel(source_rel: &str, kind: ResourceKind) -> String {
    let mut path = PathBuf::from(source_rel);
    path.set_extension(if kind == ResourceKind::Texture {
        "gtex"
    } else {
        "gmesh"
    });
    format!(
        ".geese/cooked/{}",
        path.to_string_lossy().replace('\\', "/")
    )
}

fn cook_state(
    workdir: &Path,
    abs: &Path,
    rel: &str,
    kind: ResourceKind,
    manifest: Option<&CookManifest>,
) -> (ResourceCookState, Option<String>, Option<String>) {
    if kind != ResourceKind::Texture && kind != ResourceKind::Model {
        return (ResourceCookState::UpToDate, None, None);
    }
    let settings = match import_settings::load_effective_settings(abs) {
        Ok(settings) => settings,
        Err(error) => {
            return (ResourceCookState::Error, Some(error), None);
        }
    };
    let bytes = match fs::read(abs) {
        Ok(bytes) => bytes,
        Err(_) => return (ResourceCookState::Error, None, None),
    };
    let source_hash = import_settings::content_hash(&bytes);
    let settings_hash = settings.settings_hash();
    let expected_kind = if kind == ResourceKind::Texture {
        "texture"
    } else {
        "mesh"
    };
    let output = expected_output_rel(rel, kind);
    let up_to_date = manifest
        .and_then(|manifest| manifest.find(rel))
        .map(|entry| {
            entry.kind == asset::cooked::CookKind::Texture && expected_kind == "texture"
                || entry.kind == asset::cooked::CookKind::Mesh && expected_kind == "mesh"
        })
        .unwrap_or(false)
        && manifest.is_some_and(|manifest| {
            manifest.find(rel).is_some_and(|entry| {
                entry.source_hash == source_hash
                    && entry.settings_hash == settings_hash
                    && entry.outputs.iter().any(|item| item == &output)
                    && workdir.join(&output).is_file()
            })
        });
    (
        if up_to_date {
            ResourceCookState::UpToDate
        } else {
            ResourceCookState::NeedsCook
        },
        None,
        None,
    )
}

/// 扫描工作目录：`assets/**` 全部资源 + `scripts/**/*.py`。
pub fn scan_resources(workdir: &Path) -> Vec<ResourceEntry> {
    let mut files = Vec::new();
    let assets = workdir.join("assets");
    if assets.is_dir() {
        walk_files(&assets, workdir, false, 0, &mut files);
    }
    let scripts = workdir.join("scripts");
    if scripts.is_dir() {
        walk_files(&scripts, workdir, true, 0, &mut files);
    }
    files.sort_by(|a, b| {
        ResourceKind::ALL
            .iter()
            .position(|kind| *kind == a.kind)
            .cmp(&ResourceKind::ALL.iter().position(|kind| *kind == b.kind))
            .then_with(|| a.rel.cmp(&b.rel))
    });

    let manifest = CookManifest::load(&manifest_path(workdir)).ok();
    let entries: Vec<ResourceEntry> = files
        .into_iter()
        .map(|file| {
            let size = fs::metadata(&file.abs).map(|meta| meta.len()).unwrap_or(0);
            let (cooked, import_error, _) =
                cook_state(workdir, &file.abs, &file.rel, file.kind, manifest.as_ref());
            let cooked = matches!(file.kind, ResourceKind::Texture | ResourceKind::Model)
                .then_some(cooked);
            let model = (file.kind == ResourceKind::Model).then(|| ModelEntry {
                path: file.abs.clone(),
                label: file.rel.clone(),
            });
            ResourceEntry {
                kind: file.kind,
                path: file.abs,
                rel: file.rel,
                size,
                cooked,
                import_error,
                model,
            }
        })
        .collect();
    entries
}

/// 过滤资源：大小写不敏感匹配相对路径/类型，`kind` 为 None 表示全部类型。
pub fn filter_resources<'a>(
    resources: &'a [ResourceEntry],
    query: &str,
    kind: Option<ResourceKind>,
) -> Vec<&'a ResourceEntry> {
    let query = query.trim().to_ascii_lowercase();
    resources
        .iter()
        .filter(|entry| {
            if let Some(kind) = kind {
                if entry.kind != kind {
                    return false;
                }
            }
            if !query.is_empty() {
                let hay = entry.rel.to_ascii_lowercase();
                if !hay.contains(&query) && !entry.kind.as_str().contains(&query) {
                    return false;
                }
            }
            true
        })
        .collect()
}

pub fn entry_tooltip(entry: &ResourceEntry) -> String {
    let mut lines = vec![entry.rel.clone()];
    lines.push(format!(
        "类型：{} · 大小：{}",
        entry.kind.label(),
        format_size(entry.size)
    ));
    if let Some(cooked) = entry.cooked {
        lines.push(format!("cooked：{}", cooked.as_str()));
    }
    if let Some(error) = &entry.import_error {
        lines.push(format!("导入设置错误：{error}"));
    }
    lines.join("\n")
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
            "scene-editor-resources-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        for sub in [
            "assets/models",
            "assets/textures",
            "assets/materials",
            "assets/scenes",
            "assets/prefabs",
            "assets/ui",
            "assets/anim_graphs",
            "scripts",
        ] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        dir
    }

    #[test]
    fn scan_classifies_all_supported_resources_and_filters() {
        let root = tmp("scan");
        fs::write(root.join("assets/models/hero.glb"), b"glb").unwrap();
        fs::write(root.join("assets/textures/red.png"), b"png").unwrap();
        fs::write(root.join("assets/materials/m.material.json"), "{}").unwrap();
        fs::write(root.join("assets/scenes/default.scene.json"), "{}").unwrap();
        fs::write(root.join("assets/prefabs/box.prefab.json"), "{}").unwrap();
        fs::write(root.join("assets/models/hero.glb.anim.json"), "{}").unwrap();
        fs::write(root.join("assets/ui/hud.ui.json"), "{}").unwrap();
        fs::write(root.join("assets/anim_graphs/player.anim-graph.json"), "{}").unwrap();
        fs::write(root.join("scripts/spin.py"), "pass\n").unwrap();
        fs::write(root.join("assets/models/hero.glb.meta"), "{}").unwrap();
        fs::write(root.join("assets/textures/red.png.import.json"), "{}").unwrap();
        fs::create_dir_all(root.join("assets/.hidden")).unwrap();
        fs::write(root.join("assets/.hidden/x.png"), "x").unwrap();

        let resources = scan_resources(&root);
        let names: Vec<(&str, &str)> = resources
            .iter()
            .map(|entry| (entry.kind.as_str(), entry.rel.as_str()))
            .collect();
        assert!(!names.iter().any(|(_, rel)| rel.contains(".meta") || rel.contains(".import.json")));
        assert!(!names.iter().any(|(_, rel)| rel.contains(".hidden")));
        assert_eq!(resources.len(), 9, "{names:?}");
        assert!(resources.iter().any(|entry| entry.kind == ResourceKind::Model
            && entry.model.as_ref().is_some_and(|model| model.file_name() == "hero.glb")));
        assert_eq!(
            scan_resources(&root)
                .iter()
                .filter(|e| e.kind == ResourceKind::Texture)
                .count(),
            1
        );

        let filtered = filter_resources(&resources, "HERO", None);
        assert_eq!(filtered.len(), 2, "hero.glb + hero.glb.anim.json");
        let models = filter_resources(&resources, "", Some(ResourceKind::Model));
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].file_name(), "hero.glb");
        let scripts = filter_resources(&resources, "script", None);
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].rel, "scripts/spin.py");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cooked_state_matches_manifest_and_reports_import_errors() {
        let root = tmp("cooked");
        let texture = root.join("assets/textures/red.png");
        fs::write(&texture, b"png-bytes").unwrap();
        fs::create_dir_all(root.join(".geese/cooked/assets/textures")).unwrap();
        fs::write(root.join(".geese/cooked/assets/textures/red.gtex"), b"out").unwrap();
        let settings = import_settings::TextureImportSettings::default();
        let source_hash = import_settings::content_hash(b"png-bytes");
        fs::write(
            manifest_path(&root),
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
        let resources = scan_resources(&root);
        let entry = resources.iter().find(|e| e.rel.ends_with("red.png")).unwrap();
        assert_eq!(entry.cooked, Some(ResourceCookState::UpToDate));

        // 改设置 → needs_cook
        fs::write(root.join("assets/textures/red.png.import.json"), r#"{"mipmaps":false}"#).unwrap();
        let resources = scan_resources(&root);
        let entry = resources.iter().find(|e| e.rel.ends_with("red.png")).unwrap();
        assert_eq!(entry.cooked, Some(ResourceCookState::NeedsCook));

        // 模型非法设置 → Error + import_error
        let model = root.join("assets/models/m.gltf");
        fs::write(&model, b"gltf").unwrap();
        fs::write(root.join("assets/models/m.gltf.import.json"), r#"{"weld_tolerance":-1}"#).unwrap();
        let resources = scan_resources(&root);
        let entry = resources.iter().find(|e| e.rel.ends_with("m.gltf")).unwrap();
        assert_eq!(entry.cooked, Some(ResourceCookState::Error));
        assert!(entry.import_error.as_deref().unwrap().contains("weld_tolerance"));
        let _ = fs::remove_dir_all(&root);
    }
}
