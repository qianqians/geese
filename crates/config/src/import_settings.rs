//! 每资产导入设置（`<asset>.import.json`）的共享 schema、默认值、设置哈希与加载。
//!
//! 设计约束：
//! - 放在源文件旁的 `<source>.import.json`（例如 `assets/textures/red.png.import.json`）；
//! - 字段全部可选、未知字段拒绝、`version` 缺省 1 且只支持 1；
//! - 只暴露当前 cook 真正消费的最小设置：纹理 `format/mipmaps/quality/target`，
//!   模型 `weld_tolerance/optimize_vertex_cache/compute_normals`；
//! - `settings_key()` 输出与旧 cook 的 settings key 完全一致的字符串（默认值哈希不变），
//!   由 CLI（`geese assets` 的 cooked 状态）与 `asset::cook` 共用，避免两处漂移。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 导入设置侧车后缀（追加在源文件全名后：`red.png` → `red.png.import.json`）。
pub const IMPORT_SUFFIX: &str = ".import.json";
/// 当前导入设置格式版本。
pub const IMPORT_VERSION: u32 = 1;

/// 可带导入设置的源资产类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportKind {
    Texture,
    Model,
}

impl ImportKind {
    /// 从源文件扩展名判断（仅 png/jpg/jpeg 与 gltf/glb）。
    pub fn from_source_path(path: &Path) -> Option<Self> {
        let ext = path.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" => Some(Self::Texture),
            "gltf" | "glb" => Some(Self::Model),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Texture => "texture",
            Self::Model => "model",
        }
    }
}

/// 纹理 cook 目标像素格式（字符串与现有 cook settings key 对齐）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextureImportFormat {
    #[serde(rename = "rgba8unorm")]
    Rgba8Unorm,
    #[serde(rename = "rgba8unorm-srgb")]
    Rgba8UnormSrgb,
    #[serde(rename = "rgba8unorm-premultiplied")]
    Rgba8UnormPremultiplied,
    #[serde(rename = "rgb8unorm")]
    Rgb8Unorm,
}

impl TextureImportFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rgba8Unorm => "rgba8unorm",
            Self::Rgba8UnormSrgb => "rgba8unorm-srgb",
            Self::Rgba8UnormPremultiplied => "rgba8unorm-premultiplied",
            Self::Rgb8Unorm => "rgb8unorm",
        }
    }
}

/// 纹理 cook 目标平台。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportTarget {
    Desktop,
    Mobile,
    Android,
}

impl ImportTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Mobile => "mobile",
            Self::Android => "android",
        }
    }
}

/// 纹理 `.import.json` 原始声明（全部可选）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TextureImportFile {
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub format: Option<TextureImportFormat>,
    #[serde(default)]
    pub mipmaps: Option<bool>,
    #[serde(default)]
    pub quality: Option<u32>,
    #[serde(default)]
    pub target: Option<ImportTarget>,
}

/// 模型 `.import.json` 原始声明（最小字段，全部可选）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ModelImportFile {
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub weld_tolerance: Option<f32>,
    #[serde(default)]
    pub optimize_vertex_cache: Option<bool>,
    #[serde(default)]
    pub compute_normals: Option<bool>,
}

/// 归并默认值后的生效纹理导入设置。
#[derive(Clone, Debug, PartialEq)]
pub struct TextureImportSettings {
    pub format: TextureImportFormat,
    pub mipmaps: bool,
    pub quality: u32,
    pub target: ImportTarget,
}

impl Default for TextureImportSettings {
    fn default() -> Self {
        Self {
            format: TextureImportFormat::Rgba8Unorm,
            mipmaps: true,
            quality: 80,
            target: ImportTarget::Desktop,
        }
    }
}

impl TextureImportSettings {
    /// 与 `asset::cook` 旧 `texture_settings_key` 完全一致的设置键。
    pub fn settings_key(&self) -> String {
        format!(
            "texture:v1;target={};quality={};mipmaps={};format={}",
            self.target.as_str(),
            self.quality,
            self.mipmaps,
            self.format.as_str()
        )
    }

    pub fn settings_hash(&self) -> String {
        content_hash(self.settings_key().as_bytes())
    }
}

/// 归并默认值后的生效模型导入设置。
#[derive(Clone, Debug, PartialEq)]
pub struct ModelImportSettings {
    pub weld_tolerance: f32,
    pub optimize_vertex_cache: bool,
    pub compute_normals: bool,
}

impl Default for ModelImportSettings {
    fn default() -> Self {
        Self {
            weld_tolerance: 1e-6,
            optimize_vertex_cache: true,
            compute_normals: true,
        }
    }
}

impl ModelImportSettings {
    /// 与 `asset::cook` 旧 `mesh_settings_key` 完全一致的设置键；
    /// 未暴露的 `overdraw/overdraw_threshold/tangents` 固定为默认值以保持旧哈希兼容。
    pub fn settings_key(&self) -> String {
        format!(
            "mesh:v1;cache={};overdraw=true;overdraw_threshold=1.0500;normals={};tangents=true;weld={:.6}",
            self.optimize_vertex_cache, self.compute_normals, self.weld_tolerance
        )
    }

    pub fn settings_hash(&self) -> String {
        content_hash(self.settings_key().as_bytes())
    }
}

/// 生效导入设置（按源资产类型区分）。
#[derive(Clone, Debug, PartialEq)]
pub enum EffectiveImportSettings {
    Texture(TextureImportSettings),
    Model(ModelImportSettings),
}

impl EffectiveImportSettings {
    pub fn kind(&self) -> ImportKind {
        match self {
            Self::Texture(_) => ImportKind::Texture,
            Self::Model(_) => ImportKind::Model,
        }
    }

    pub fn settings_key(&self) -> String {
        match self {
            Self::Texture(settings) => settings.settings_key(),
            Self::Model(settings) => settings.settings_key(),
        }
    }

    pub fn settings_hash(&self) -> String {
        content_hash(self.settings_key().as_bytes())
    }
}

/// 源文件对应的 `.import.json` 路径（`red.png` → `red.png.import.json`）。
pub fn import_path_for(source_path: &Path) -> PathBuf {
    let mut os = source_path.as_os_str().to_os_string();
    os.push(IMPORT_SUFFIX);
    PathBuf::from(os)
}

/// 是否是 `.import.json` 侧车文件。
pub fn is_import_sidecar(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(IMPORT_SUFFIX))
}

/// 从 `.import.json` 路径还原源资产路径（`red.png.import.json` → `red.png`）。
pub fn source_from_import_path(import_path: &Path) -> Option<PathBuf> {
    let name = import_path.file_name()?.to_str()?;
    let source_name = name.strip_suffix(IMPORT_SUFFIX)?;
    if source_name.is_empty() {
        return None;
    }
    Some(match import_path.parent() {
        Some(parent) => parent.join(source_name),
        None => PathBuf::from(source_name),
    })
}

/// FNV-1a 64-bit + 长度混合，输出 16 位小写十六进制（与 cook 的内容哈希完全一致）。
pub fn content_hash(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= bytes.len() as u64;
    h = h.wrapping_mul(0x0000_0100_0000_01b3);
    format!("{h:016x}")
}

/// 给定源类型的默认生效设置（无 `.import.json` 时使用）。
pub fn default_settings_for(kind: ImportKind) -> EffectiveImportSettings {
    match kind {
        ImportKind::Texture => EffectiveImportSettings::Texture(TextureImportSettings::default()),
        ImportKind::Model => EffectiveImportSettings::Model(ModelImportSettings::default()),
    }
}

/// 解析 `.import.json` 文本并按源路径类型校验、归并默认值。
pub fn parse_import_settings(
    source_path: &Path,
    text: &str,
) -> Result<EffectiveImportSettings, String> {
    let kind = ImportKind::from_source_path(source_path).ok_or_else(|| {
        format!(
            "资源 {} 不支持 .import.json（仅 png/jpg/jpeg/gltf/glb 支持）",
            source_path.display()
        )
    })?;
    match kind {
        ImportKind::Texture => {
            let file: TextureImportFile = serde_json::from_str(text)
                .map_err(|e| format!("解析纹理导入设置失败：{e}"))?;
            if let Some(version) = file.version {
                if version != IMPORT_VERSION {
                    return Err(format!(
                        "导入设置 version={version} 不受支持（当前 {IMPORT_VERSION}）"
                    ));
                }
            }
            if let Some(quality) = file.quality {
                if quality > 100 {
                    return Err(format!("quality={quality} 超出范围（0..=100）"));
                }
            }
            let mut settings = TextureImportSettings::default();
            if let Some(format) = file.format {
                settings.format = format;
            }
            if let Some(mipmaps) = file.mipmaps {
                settings.mipmaps = mipmaps;
            }
            if let Some(quality) = file.quality {
                settings.quality = quality;
            }
            if let Some(target) = file.target {
                settings.target = target;
            }
            Ok(EffectiveImportSettings::Texture(settings))
        }
        ImportKind::Model => {
            let file: ModelImportFile = serde_json::from_str(text)
                .map_err(|e| format!("解析模型导入设置失败：{e}"))?;
            if let Some(version) = file.version {
                if version != IMPORT_VERSION {
                    return Err(format!(
                        "导入设置 version={version} 不受支持（当前 {IMPORT_VERSION}）"
                    ));
                }
            }
            if let Some(tolerance) = file.weld_tolerance {
                if !tolerance.is_finite() || tolerance < 0.0 {
                    return Err(format!(
                        "weld_tolerance={tolerance} 非法（需要有限非负数）"
                    ));
                }
            }
            let mut settings = ModelImportSettings::default();
            if let Some(tolerance) = file.weld_tolerance {
                settings.weld_tolerance = tolerance;
            }
            if let Some(optimize) = file.optimize_vertex_cache {
                settings.optimize_vertex_cache = optimize;
            }
            if let Some(compute_normals) = file.compute_normals {
                settings.compute_normals = compute_normals;
            }
            Ok(EffectiveImportSettings::Model(settings))
        }
    }
}

/// 读取源文件旁 `.import.json` 的生效设置；没有侧车时返回默认值。
pub fn load_effective_settings(source_path: &Path) -> Result<EffectiveImportSettings, String> {
    let kind = ImportKind::from_source_path(source_path).ok_or_else(|| {
        format!(
            "资源 {} 不支持 .import.json（仅 png/jpg/jpeg/gltf/glb 支持）",
            source_path.display()
        )
    })?;
    let sidecar = import_path_for(source_path);
    if !sidecar.is_file() {
        return Ok(default_settings_for(kind));
    }
    let text = std::fs::read_to_string(&sidecar)
        .map_err(|e| format!("读取 {} 失败：{e}", sidecar.display()))?;
    parse_import_settings(source_path, &text)
        .map_err(|e| format!("{}：{e}", sidecar.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_keys_match_legacy_cook_hashes() {
        assert_eq!(
            TextureImportSettings::default().settings_key(),
            "texture:v1;target=desktop;quality=80;mipmaps=true;format=rgba8unorm"
        );
        assert_eq!(
            ModelImportSettings::default().settings_key(),
            "mesh:v1;cache=true;overdraw=true;overdraw_threshold=1.0500;normals=true;tangents=true;weld=0.000001"
        );
        assert_eq!(TextureImportSettings::default().settings_hash().len(), 16);
        assert_eq!(ModelImportSettings::default().settings_hash().len(), 16);
    }

    #[test]
    fn partial_texture_import_file_merges_defaults_and_hashes() {
        let source = Path::new("assets/textures/red.png");
        let settings = parse_import_settings(
            source,
            r#"{ "format": "rgba8unorm-srgb", "mipmaps": false, "quality": 50 }"#,
        )
        .unwrap();
        let EffectiveImportSettings::Texture(texture) = settings else {
            panic!("expected texture");
        };
        assert_eq!(texture.format, TextureImportFormat::Rgba8UnormSrgb);
        assert!(!texture.mipmaps);
        assert_eq!(texture.quality, 50);
        assert_eq!(texture.target, ImportTarget::Desktop);
        assert_ne!(
            texture.settings_hash(),
            TextureImportSettings::default().settings_hash()
        );
        assert!(texture.settings_key().contains("format=rgba8unorm-srgb"));
    }

    #[test]
    fn model_import_file_parses_and_validates_ranges() {
        let source = Path::new("assets/models/tri.gltf");
        let settings = parse_import_settings(
            source,
            r#"{ "version": 1, "optimize_vertex_cache": false, "compute_normals": false, "weld_tolerance": 0.001 }"#,
        )
        .unwrap();
        let EffectiveImportSettings::Model(model) = settings else {
            panic!("expected model");
        };
        assert!(!model.optimize_vertex_cache);
        assert!(!model.compute_normals);
        assert!((model.weld_tolerance - 0.001).abs() < 1e-9);
        assert!(model.settings_key().contains("cache=false"));
        assert!(model.settings_key().contains("normals=false"));

        assert!(parse_import_settings(source, r#"{ "weld_tolerance": -1.0 }"#).is_err());
        assert!(parse_import_settings(source, r#"{ "version": 2 }"#).is_err());
        assert!(parse_import_settings(source, r#"{ "unknown": true }"#).is_err());
    }

    #[test]
    fn texture_validation_rejects_unknown_version_and_quality() {
        let source = Path::new("assets/textures/a.png");
        assert!(parse_import_settings(source, r#"{ "quality": 101 }"#).is_err());
        assert!(parse_import_settings(source, r#"{ "version": 9 }"#).is_err());
        assert!(parse_import_settings(source, r#"{ "compute_normals": true }"#).is_err());
        assert!(parse_import_settings(Path::new("assets/data/foo.txt"), "{}").is_err());
    }

    #[test]
    fn sidecar_path_helpers_roundtrip() {
        let source = Path::new("assets/textures/red.png");
        let sidecar = import_path_for(source);
        assert_eq!(sidecar, PathBuf::from("assets/textures/red.png.import.json"));
        assert!(is_import_sidecar(&sidecar));
        assert!(!is_import_sidecar(source));
        assert_eq!(
            source_from_import_path(&sidecar),
            Some(PathBuf::from("assets/textures/red.png"))
        );
    }

    #[test]
    fn load_effective_settings_uses_defaults_then_sidecar() {
        let dir = std::env::temp_dir().join(format!(
            "geese-import-settings-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets/textures")).unwrap();
        let source = dir.join("assets/textures/tex.png");
        std::fs::write(&source, "dummy").unwrap();
        let defaults = load_effective_settings(&source).unwrap();
        assert_eq!(
            defaults.settings_hash(),
            TextureImportSettings::default().settings_hash()
        );
        std::fs::write(
            import_path_for(&source),
            r#"{ "format": "rgb8unorm", "target": "android" }"#,
        )
        .unwrap();
        let loaded = load_effective_settings(&source).unwrap();
        let EffectiveImportSettings::Texture(texture) = loaded else {
            panic!("expected texture");
        };
        assert_eq!(texture.format, TextureImportFormat::Rgb8Unorm);
        assert_eq!(texture.target, ImportTarget::Android);
        assert_ne!(
            texture.settings_hash(),
            TextureImportSettings::default().settings_hash()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
