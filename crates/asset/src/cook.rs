//! 资产烘焙（cook）编排：扫描 `assets/`，把纹理与模型烘焙成确定性产物并维护清单。
//!
//! Feature gate: `cooking`（纹理解码需要 `image`）。
//!
//! 约定：
//! - 源文件是真源（`<project>/assets/` 下的 `.png/.jpg/.jpeg/.gltf/.glb`）；
//! - 产物与清单都在 `<project>/.geese/cooked/`，可整目录删除重建；
//! - 每条清单记录「源内容哈希 + 设置哈希 → 产物」；两者都没变且产物存在时跳过；
//! - `--check` 只比较、不写任何文件（也不碰 `.gitignore`）；有需要重做的条目退出码非零。

use crate::cooked::{
    self, CookEntry, CookKind, CookManifest, CookedMesh, CookedPrimitive, CookedTexture, MipLevel,
    GtexFormat, MANIFEST_VERSION,
};
use crate::mesh_cooker::{MeshCookConfig, MeshCooker};
use crate::texture_cooker::{CookTarget, TextureCookConfig, TextureCooker, TextureOutputFormat};
use config::import_settings::{
    self, EffectiveImportSettings, ImportTarget, ModelImportSettings, TextureImportFormat,
    TextureImportSettings,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// 扫描深度上限（相对 `assets/`）。
const MAX_WALK_DEPTH: usize = 8;

/// `cook` 的运行选项。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CookOptions {
    /// 忽略清单与产物，全部重新烘焙。
    pub force: bool,
    /// 只检查、不写盘；有需要重做或失败的条目时视为过期。
    pub check: bool,
    /// 可选路径过滤（相对工程根，或工程内的绝对路径）；空 = 全部。
    pub paths: Vec<String>,
}

/// 单个源文件的烘焙结果状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookStatus {
    /// 本次已烘焙并写出产物。
    Cooked,
    /// 清单与产物都是最新的，跳过。
    UpToDate,
    /// `--check` 模式：需要烘焙（缺失/哈希变化/产物缺失）。
    NeedsCook,
    /// 处理失败（解码失败、写盘失败等）。
    Failed,
}

/// 单个源文件的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookItemResult {
    pub source: String,
    pub kind: CookKind,
    pub status: CookStatus,
    pub outputs: Vec<String>,
    /// 失败时的错误说明。
    pub message: Option<String>,
}

/// 一次 `cook` 的完整报告。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CookReport {
    pub items: Vec<CookItemResult>,
}

impl CookReport {
    pub fn cooked(&self) -> usize {
        self.count(CookStatus::Cooked)
    }

    pub fn up_to_date(&self) -> usize {
        self.count(CookStatus::UpToDate)
    }

    pub fn needs_cook(&self) -> usize {
        self.count(CookStatus::NeedsCook)
    }

    pub fn failed(&self) -> usize {
        self.count(CookStatus::Failed)
    }

    pub fn has_errors(&self) -> bool {
        self.failed() > 0
    }

    /// `--check` 用：有需要重做或失败的条目。
    pub fn is_stale(&self) -> bool {
        self.needs_cook() > 0 || self.has_errors()
    }

    fn count(&self, status: CookStatus) -> usize {
        self.items.iter().filter(|i| i.status == status).count()
    }
}

/// 当前烘焙使用的纹理配置。
pub fn texture_cook_config() -> TextureCookConfig {
    TextureCookConfig::default()
}

/// 当前烘焙使用的网格配置。
pub fn mesh_cook_config() -> MeshCookConfig {
    MeshCookConfig::default()
}

/// 确定性内容哈希（FNV-1a 64-bit + 长度混合），输出 16 位小写十六进制。
pub fn content_hash(bytes: &[u8]) -> String {
    import_settings::content_hash(bytes)
}

fn texture_config_from_settings(settings: &TextureImportSettings) -> TextureCookConfig {
    TextureCookConfig {
        target: match settings.target {
            ImportTarget::Desktop => CookTarget::Desktop,
            ImportTarget::Mobile => CookTarget::Mobile,
            ImportTarget::Android => CookTarget::Android,
        },
        quality: settings.quality,
        generate_mipmaps: settings.mipmaps,
        target_format: match settings.format {
            TextureImportFormat::Rgba8Unorm => TextureOutputFormat::Rgba8Unorm,
            TextureImportFormat::Rgba8UnormSrgb => TextureOutputFormat::Rgba8UnormSrgb,
            TextureImportFormat::Rgba8UnormPremultiplied => {
                TextureOutputFormat::Rgba8UnormPremultiplied
            }
            TextureImportFormat::Rgb8Unorm => TextureOutputFormat::Rgb8Unorm,
        },
    }
}

fn mesh_config_from_settings(settings: &ModelImportSettings) -> MeshCookConfig {
    MeshCookConfig {
        optimize_vertex_cache: settings.optimize_vertex_cache,
        compute_normals: settings.compute_normals,
        weld_tolerance: settings.weld_tolerance,
        ..MeshCookConfig::default()
    }
}

fn gtex_format(format: TextureOutputFormat) -> GtexFormat {
    match format {
        TextureOutputFormat::Rgba8Unorm => GtexFormat::Rgba8Unorm,
        TextureOutputFormat::Rgba8UnormSrgb => GtexFormat::Rgba8UnormSrgb,
        TextureOutputFormat::Rgba8UnormPremultiplied => GtexFormat::Rgba8UnormPremultiplied,
        TextureOutputFormat::Rgb8Unorm => GtexFormat::Rgb8Unorm,
    }
}

struct SourceFile {
    /// 相对工程根、`/` 分隔的路径。
    rel: String,
    abs: PathBuf,
    kind: CookKind,
}

/// 烘焙工程：扫描 → 比较清单 → 烘焙/跳过 → 写清单（`--check` 不写盘）。
pub fn cook_project(project_root: &Path, options: &CookOptions) -> Result<CookReport, String> {
    let sources = scan_sources(project_root, &options.paths)?;
    let manifest_path = cooked::manifest_path(project_root);
    let old_manifest = if manifest_path.is_file() {
        CookManifest::load(&manifest_path)?
    } else {
        CookManifest::new()
    };

    let filtered = !options.paths.is_empty();

    let mut report = CookReport::default();
    let mut touched: BTreeMap<String, CookEntry> = BTreeMap::new();

    for source in &sources {
        let source_bytes = match fs::read(&source.abs) {
            Ok(bytes) => bytes,
            Err(e) => {
                push_failed(
                    &mut report,
                    source,
                    Vec::new(),
                    format!("读取 {} 失败：{e}", source.abs.display()),
                );
                carry_over_old_entry(&mut touched, &old_manifest, &source.rel);
                continue;
            }
        };
        let source_hash = content_hash(&source_bytes);
        let settings = match import_settings::load_effective_settings(&source.abs) {
            Ok(settings) => settings,
            Err(message) => {
                push_failed(&mut report, source, Vec::new(), message);
                carry_over_old_entry(&mut touched, &old_manifest, &source.rel);
                continue;
            }
        };
        let settings_hash = settings.settings_hash();
        let (out_rel, out_abs) = output_path(project_root, &source.rel, source.kind);

        let existing = old_manifest.find(&source.rel).cloned();
        let up_to_date = existing
            .as_ref()
            .map(|entry| {
                entry.kind == source.kind
                    && entry.source_hash == source_hash
                    && entry.settings_hash == settings_hash
                    && entry.outputs.as_slice() == [out_rel.as_str()]
                    && out_abs.is_file()
            })
            .unwrap_or(false);

        if up_to_date && !options.force {
            report.items.push(CookItemResult {
                source: source.rel.clone(),
                kind: source.kind,
                status: CookStatus::UpToDate,
                outputs: vec![out_rel],
                message: None,
            });
            if let Some(entry) = existing {
                touched.insert(source.rel.clone(), entry);
            }
            continue;
        }

        if options.check {
            report.items.push(CookItemResult {
                source: source.rel.clone(),
                kind: source.kind,
                status: CookStatus::NeedsCook,
                outputs: vec![out_rel],
                message: None,
            });
            continue;
        }

        let result = match (&source.kind, &settings) {
            (CookKind::Texture, EffectiveImportSettings::Texture(settings)) => {
                cook_texture(&source.abs, &texture_config_from_settings(settings))
            }
            (CookKind::Mesh, EffectiveImportSettings::Model(settings)) => {
                cook_mesh(&source.abs, &mesh_config_from_settings(settings))
            }
            _ => Err("导入设置类型与源资产类型不匹配".to_string()),
        };

        match result {
            Ok(bytes) => match cooked::write_if_changed(&out_abs, &bytes) {
                Ok(_) => {
                    report.items.push(CookItemResult {
                        source: source.rel.clone(),
                        kind: source.kind,
                        status: CookStatus::Cooked,
                        outputs: vec![out_rel.clone()],
                        message: None,
                    });
                    touched.insert(
                        source.rel.clone(),
                        CookEntry {
                            source: source.rel.clone(),
                            kind: source.kind,
                            source_hash,
                            settings_hash,
                            outputs: vec![out_rel],
                        },
                    );
                }
                Err(message) => {
                    push_failed(&mut report, source, Vec::new(), message);
                    carry_over_old_entry(&mut touched, &old_manifest, &source.rel);
                }
            },
            Err(message) => {
                push_failed(&mut report, source, Vec::new(), message);
                carry_over_old_entry(&mut touched, &old_manifest, &source.rel);
            }
        }
    }

    if !options.check {
        let mut final_entries: BTreeMap<String, CookEntry> = if filtered {
            old_manifest
                .entries
                .iter()
                .map(|entry| (entry.source.clone(), entry.clone()))
                .collect()
        } else {
            BTreeMap::new()
        };
        for (source, entry) in touched {
            final_entries.insert(source, entry);
        }

        let manifest = CookManifest {
            version: MANIFEST_VERSION,
            entries: final_entries.values().cloned().collect(),
        };

        // 清单里不再引用的旧产物，尽力清掉（失败不影响结果）。
        let keep_outputs: BTreeSet<&str> = manifest
            .entries
            .iter()
            .flat_map(|entry| entry.outputs.iter().map(String::as_str))
            .collect();
        for old in &old_manifest.entries {
            for output in &old.outputs {
                if !keep_outputs.contains(output.as_str()) {
                    let path = project_root.join(output);
                    if let Err(e) = fs::remove_file(&path) {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            log::warn!("[cook] 清理旧产物 {} 失败：{e}", path.display());
                        }
                    }
                }
            }
        }

        manifest
            .save_if_changed(&manifest_path)
            .map_err(|e| format!("写清单失败：{e}"))?;
        ensure_gitignore(project_root);
    }

    Ok(report)
}

fn push_failed(
    report: &mut CookReport,
    source: &SourceFile,
    outputs: Vec<String>,
    message: String,
) {
    report.items.push(CookItemResult {
        source: source.rel.clone(),
        kind: source.kind,
        status: CookStatus::Failed,
        outputs,
        message: Some(message),
    });
}

/// 烘焙失败时保留旧条目（若存在），避免把上一次成功的产物从清单里删掉。
fn carry_over_old_entry(
    touched: &mut BTreeMap<String, CookEntry>,
    old_manifest: &CookManifest,
    source: &str,
) {
    if let Some(entry) = old_manifest.find(source) {
        touched.insert(source.to_string(), entry.clone());
    }
}

fn output_path(project_root: &Path, source_rel: &str, kind: CookKind) -> (String, PathBuf) {
    let mut out_path = PathBuf::from(source_rel);
    let ext = match kind {
        CookKind::Texture => "gtex",
        CookKind::Mesh => "gmesh",
    };
    out_path.set_extension(ext);
    let out_rel = format!("{}/{}", cooked::COOKED_DIR, out_path.to_string_lossy().replace('\\', "/"));
    let out_abs = project_root.join(&out_rel);
    (out_rel, out_abs)
}

// ---------------------------------------------------------------------------
// 扫描
// ---------------------------------------------------------------------------

fn scan_sources(project_root: &Path, paths: &[String]) -> Result<Vec<SourceFile>, String> {
    let assets = project_root.join("assets");
    if !assets.is_dir() {
        return Err(format!(
            "找不到 assets 目录：{}（先把它当作 Geese 工程根）",
            assets.display()
        ));
    }

    let mut files = Vec::new();
    walk(&assets, project_root, 0, &mut files);
    files.sort_by(|a, b| a.rel.cmp(&b.rel));

    if !paths.is_empty() {
        let filters: Vec<String> = paths
            .iter()
            .map(|raw| normalize_filter(project_root, raw))
            .collect();
        files.retain(|file| matches_filters(&file.rel, &filters));
        if files.is_empty() {
            return Err(format!(
                "没有匹配的源资产：{}（可烘焙 .png/.jpg/.jpeg/.gltf/.glb）",
                paths.join(", ")
            ));
        }
    }

    Ok(files)
}

fn walk(dir: &Path, project_root: &Path, depth: usize, out: &mut Vec<SourceFile>) {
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
            walk(&path, project_root, depth + 1, out);
        } else if let Some(kind) = kind_for(&path) {
            let rel = path
                .strip_prefix(project_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(SourceFile {
                rel,
                abs: path,
                kind,
            });
        }
    }
}

fn kind_for(path: &Path) -> Option<CookKind> {
    let ext = path.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" => Some(CookKind::Texture),
        "gltf" | "glb" => Some(CookKind::Mesh),
        _ => None,
    }
}

fn normalize_filter(project_root: &Path, raw: &str) -> String {
    let trimmed = raw.trim();
    let path = Path::new(trimmed);
    let relative = if path.is_absolute() {
        path.strip_prefix(project_root).unwrap_or(path)
    } else {
        path
    };
    relative
        .to_string_lossy()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_string()
}

fn matches_filters(rel: &str, filters: &[String]) -> bool {
    filters.iter().any(|filter| {
        filter.is_empty()
            || filter == "."
            || rel == filter
            || rel.starts_with(&format!("{filter}/"))
    })
}

/// 保证 `<project>/.gitignore` 忽略 `.geese/`（只追加缺失的一行，不覆盖已有内容）。
fn ensure_gitignore(project_root: &Path) {
    let path = project_root.join(".gitignore");
    let text = fs::read_to_string(&path).unwrap_or_default();
    if text
        .lines()
        .any(|line| matches!(line.trim(), ".geese/" | ".geese"))
    {
        return;
    }
    let mut next = text;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(".geese/\n");
    if let Err(e) = fs::write(&path, next) {
        log::warn!("[cook] 更新 {} 失败：{e}", path.display());
    }
}

// ---------------------------------------------------------------------------
// 纹理 / 网格烘焙
// ---------------------------------------------------------------------------

fn cook_texture(source_abs: &Path, config: &TextureCookConfig) -> Result<Vec<u8>, String> {
    let bytes = fs::read(source_abs).map_err(|e| format!("读取失败：{e}"))?;
    let (pixels, width, height) = TextureCooker::decode_image(&bytes)?;
    if width == 0 || height == 0 {
        return Err(format!("纹理尺寸为 0（{width}x{height}）"));
    }
    let out = TextureCooker::cook_full(&pixels, width, height, config);

    let mut mips = Vec::with_capacity(out.mip_sizes.len());
    for (index, &(w, h)) in out.mip_sizes.iter().enumerate() {
        let offset = *out
            .mip_offsets
            .get(index)
            .ok_or_else(|| format!("mip {index} 缺少偏移"))?;
        let next = out
            .mip_offsets
            .get(index + 1)
            .copied()
            .unwrap_or(out.data.len());
        if next < offset || next > out.data.len() {
            return Err(format!("mip {index} 偏移越界（{offset}..{next}）"));
        }
        mips.push(MipLevel {
            width: w,
            height: h,
            data: out.data[offset..next].to_vec(),
        });
    }

    Ok(cooked::encode_gtex(&CookedTexture {
        width,
        height,
        format: gtex_format(out.format),
        mips,
    }))
}

fn cook_mesh(source_abs: &Path, config: &MeshCookConfig) -> Result<Vec<u8>, String> {
    let (document, buffers, _images) =
        gltf::import(source_abs).map_err(|e| format!("glTF 解析失败：{e}"))?;

    let mut primitives = Vec::new();
    for (mesh_index, mesh) in document.meshes().enumerate() {
        let mesh_name = mesh
            .name()
            .map(str::to_string)
            .unwrap_or_else(|| format!("mesh{mesh_index}"));
        for (prim_index, primitive) in mesh.primitives().enumerate() {
            let name = format!("{mesh_name}#{prim_index}");
            let reader = primitive.reader(|buffer| {
                buffers.get(buffer.index()).map(|data| data.0.as_slice())
            });

            let positions: Vec<[f32; 3]> = reader
                .read_positions()
                .ok_or_else(|| format!("{name} 缺少 POSITION 属性"))?
                .collect();
            if positions.is_empty() {
                continue;
            }
            let vertex_total = positions.len();
            let normals: Option<Vec<[f32; 3]>> = reader
                .read_normals()
                .map(|iter| iter.collect::<Vec<_>>())
                .filter(|list| list.len() == vertex_total);
            let uvs: Option<Vec<[f32; 2]>> = reader
                .read_tex_coords(0)
                .map(|iter| iter.into_f32().collect::<Vec<_>>())
                .filter(|list| list.len() == vertex_total);
            let indices: Vec<u32> = match reader.read_indices() {
                Some(iter) => iter.into_u32().collect(),
                None => (0..vertex_total as u32).collect(),
            };

            // 布局由 mesh_cooker 约定：pos@0(12B) / normal@12(12B) / uv@24(8B)。
            let stride: usize = if uvs.is_some() {
                32
            } else if normals.is_some() {
                24
            } else {
                12
            };
            let mut vertices = vec![0u8; vertex_total * stride];
            for (i, position) in positions.iter().enumerate() {
                let base = i * stride;
                write_f32x3(&mut vertices, base, *position);
                if let Some(normals) = &normals {
                    write_f32x3(&mut vertices, base + 12, normals[i]);
                }
                if let Some(uvs) = &uvs {
                    let uv = uvs[i];
                    let uv_base = base + 24;
                    vertices[uv_base..uv_base + 4].copy_from_slice(&uv[0].to_le_bytes());
                    vertices[uv_base + 4..uv_base + 8].copy_from_slice(&uv[1].to_le_bytes());
                }
            }

            let config = MeshCookConfig {
                // 输入已有法线就保留原法线（不重算）；是否在缺失时计算由导入设置决定。
                compute_normals: config.compute_normals && normals.is_none(),
                ..config.clone()
            };
            let out = MeshCooker::cook_full(&vertices, &indices, stride, &config);
            primitives.push(CookedPrimitive {
                name,
                vertex_stride: out.vertex_stride as u32,
                vertex_count: out.vertex_count,
                triangle_count: out.triangle_count,
                bounding_box_min: out.bounding_box.min,
                bounding_box_max: out.bounding_box.max,
                bounding_sphere_center: out.bounding_sphere.center,
                bounding_sphere_radius: out.bounding_sphere.radius,
                vertices: out.vertices,
                indices: out.indices,
            });
        }
    }

    Ok(cooked::encode_gmesh(&CookedMesh { primitives }))
}

fn write_f32x3(buf: &mut [u8], base: usize, value: [f32; 3]) {
    buf[base..base + 4].copy_from_slice(&value[0].to_le_bytes());
    buf[base + 4..base + 8].copy_from_slice(&value[1].to_le_bytes());
    buf[base + 8..base + 12].copy_from_slice(&value[2].to_le_bytes());
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cooked::{decode_gmesh, decode_gtex};

    struct TempProject {
        dir: tempfile::TempDir,
    }

    impl TempProject {
        fn new(tag: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            fs::create_dir_all(root.join("assets/textures")).unwrap();
            fs::create_dir_all(root.join("assets/models")).unwrap();
            fs::create_dir_all(root.join("config")).unwrap();
            fs::write(
                root.join("config/project.toml"),
                format!("[project]\nname = \"{tag}\"\n"),
            )
            .unwrap();
            Self { dir }
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }
    }

    fn write_png(root: &Path, rel: &str, rgba: [u8; 4]) {
        let image = image::RgbaImage::from_pixel(4, 4, image::Rgba(rgba));
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        image.save(&path).unwrap();
    }

    fn write_triangle_gltf(root: &Path) {
        let mut bin = Vec::new();
        for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        fs::write(root.join("assets/models/tri.bin"), &bin).unwrap();
        let gltf = r#"{
  "asset": { "version": "2.0" },
  "scene": 0,
  "scenes": [ { "nodes": [0] } ],
  "nodes": [ { "mesh": 0 } ],
  "meshes": [ {
    "name": "tri",
    "primitives": [ { "attributes": { "POSITION": 0 }, "indices": 1 } ]
  } ],
  "buffers": [ { "uri": "tri.bin", "byteLength": 42 } ],
  "bufferViews": [
    { "buffer": 0, "byteOffset": 0, "byteLength": 36, "target": 34962 },
    { "buffer": 0, "byteOffset": 36, "byteLength": 6, "target": 34963 }
  ],
  "accessors": [
    { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0,0,0], "max": [1,1,0] },
    { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" }
  ]
}"#;
        fs::write(root.join("assets/models/tri.gltf"), gltf).unwrap();
    }

    #[test]
    fn content_hash_is_deterministic_and_sensitive() {
        assert_eq!(content_hash(b"abc"), content_hash(b"abc"));
        assert_ne!(content_hash(b"abc"), content_hash(b"abd"));
        assert_eq!(content_hash(b"abc").len(), 16);
    }

    #[test]
    fn cooks_texture_and_mesh_then_skips_on_second_run() {
        let project = TempProject::new("basic");
        let root = project.root();
        write_png(root, "assets/textures/red.png", [255, 0, 0, 255]);
        write_triangle_gltf(root);

        let first = cook_project(root, &CookOptions::default()).unwrap();
        assert_eq!(first.cooked(), 2, "{first:?}");
        assert_eq!(first.up_to_date(), 0);
        assert_eq!(first.failed(), 0);

        let manifest = CookManifest::load(&cooked::manifest_path(root)).unwrap();
        assert_eq!(manifest.entries.len(), 2);
        let tex_entry = manifest.find("assets/textures/red.png").unwrap();
        assert_eq!(
            tex_entry.outputs,
            vec![".geese/cooked/assets/textures/red.gtex".to_string()]
        );
        let gtex = fs::read(root.join(&tex_entry.outputs[0])).unwrap();
        let decoded = decode_gtex(&gtex).unwrap();
        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 4);
        assert_eq!(decoded.mips.len(), 3, "4x4 纹理应有 4x4/2x2/1x1 三级 mip");

        let mesh_entry = manifest.find("assets/models/tri.gltf").unwrap();
        let gmesh = fs::read(root.join(&mesh_entry.outputs[0])).unwrap();
        let decoded_mesh = decode_gmesh(&gmesh).unwrap();
        assert_eq!(decoded_mesh.primitives.len(), 1);
        assert_eq!(decoded_mesh.primitives[0].triangle_count, 1);
        assert_eq!(decoded_mesh.primitives[0].vertex_count, 3);

        // 第二次：全部跳过；--check 通过；清单字节不变
        let manifest_bytes = fs::read(cooked::manifest_path(root)).unwrap();
        let second = cook_project(root, &CookOptions::default()).unwrap();
        assert_eq!(second.cooked(), 0);
        assert_eq!(second.up_to_date(), 2);
        assert!(!second.is_stale());
        assert_eq!(fs::read(cooked::manifest_path(root)).unwrap(), manifest_bytes);

        let check = cook_project(
            root,
            &CookOptions {
                check: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!check.is_stale());
        assert_eq!(check.up_to_date(), 2);
    }

    #[test]
    fn detects_stale_on_source_change_and_force_recooks() {
        let project = TempProject::new("stale");
        let root = project.root();
        write_png(root, "assets/textures/red.png", [255, 0, 0, 255]);
        cook_project(root, &CookOptions::default()).unwrap();

        // 改源文件 → --check 报告需要重做，且不写盘
        write_png(root, "assets/textures/red.png", [0, 255, 0, 255]);
        let manifest_before = fs::read(cooked::manifest_path(root)).unwrap();
        let check = cook_project(
            root,
            &CookOptions {
                check: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(check.is_stale());
        assert_eq!(check.needs_cook(), 1);
        assert_eq!(fs::read(cooked::manifest_path(root)).unwrap(), manifest_before);

        // 真跑一次只重做变化的那一个
        let cook = cook_project(root, &CookOptions::default()).unwrap();
        assert_eq!(cook.cooked(), 1);
        assert!(!cook.is_stale());

        // --force 无视缓存全部重做
        let forced = cook_project(
            root,
            &CookOptions {
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(forced.cooked(), 1);
    }

    #[test]
    fn check_reports_missing_output_as_stale() {
        let project = TempProject::new("missing-output");
        let root = project.root();
        write_png(root, "assets/textures/red.png", [255, 0, 0, 255]);
        cook_project(root, &CookOptions::default()).unwrap();
        fs::remove_file(root.join(".geese/cooked/assets/textures/red.gtex")).unwrap();

        let check = cook_project(
            root,
            &CookOptions {
                check: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(check.is_stale());
        assert_eq!(check.needs_cook(), 1);
    }

    #[test]
    fn import_settings_change_recooks_and_invalid_sidecar_fails() {
        let project = TempProject::new("import-settings");
        let root = project.root();
        write_png(root, "assets/textures/red.png", [255, 0, 0, 255]);
        write_triangle_gltf(root);

        let first = cook_project(root, &CookOptions::default()).unwrap();
        assert_eq!(first.cooked(), 2, "{first:?}");
        let manifest = CookManifest::load(&cooked::manifest_path(root)).unwrap();
        assert_eq!(
            manifest.find("assets/textures/red.png").unwrap().settings_hash,
            import_settings::TextureImportSettings::default().settings_hash(),
            "默认设置哈希应与旧 cook 一致"
        );
        assert_eq!(
            manifest.find("assets/models/tri.gltf").unwrap().settings_hash,
            import_settings::ModelImportSettings::default().settings_hash()
        );

        // 纹理设置：改 sRGB + 关闭 mipmap + quality → --check stale，重 bake 后产物变化
        fs::write(
            root.join("assets/textures/red.png.import.json"),
            r#"{ "format": "rgba8unorm-srgb", "mipmaps": false, "quality": 30 }"#,
        )
        .unwrap();
        let check = cook_project(
            root,
            &CookOptions {
                check: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(check.needs_cook(), 1, "{check:?}");
        let cooked = cook_project(root, &CookOptions::default()).unwrap();
        assert_eq!(cooked.cooked(), 1);
        let manifest = CookManifest::load(&cooked::manifest_path(root)).unwrap();
        let texture_hash = manifest
            .find("assets/textures/red.png")
            .unwrap()
            .settings_hash
            .clone();
        assert_eq!(
            texture_hash,
            import_settings::EffectiveImportSettings::Texture(
                import_settings::TextureImportSettings {
                    format: config::import_settings::TextureImportFormat::Rgba8UnormSrgb,
                    mipmaps: false,
                    quality: 30,
                    target: config::import_settings::ImportTarget::Desktop,
                }
            )
            .settings_hash()
        );
        let gtex = fs::read(root.join(".geese/cooked/assets/textures/red.gtex")).unwrap();
        let decoded = decode_gtex(&gtex).unwrap();
        assert_eq!(decoded.format, crate::cooked::GtexFormat::Rgba8UnormSrgb);
        assert_eq!(decoded.mips.len(), 1, "mipmaps=false 时只有基础 mip");

        // 模型设置：改 weld / 关闭法线计算 → 触发重 bake
        fs::write(
            root.join("assets/models/tri.gltf.import.json"),
            r#"{ "weld_tolerance": 0.001, "compute_normals": false }"#,
        )
        .unwrap();
        let check = cook_project(
            root,
            &CookOptions {
                check: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(check.needs_cook(), 1, "模型设置变化应标 stale");
        let cooked = cook_project(root, &CookOptions::default()).unwrap();
        assert_eq!(cooked.cooked(), 1);

        // 非法 .import.json → 该条目 Failed，保留旧清单条目
        fs::write(root.join("assets/textures/red.png.import.json"), r#"{ "quality": 101 }"#).unwrap();
        let report = cook_project(root, &CookOptions::default()).unwrap();
        assert_eq!(report.failed(), 1, "{report:?}");
        assert!(report.items.iter().any(|item| item.message.as_deref().is_some_and(|m| m.contains("quality"))));
        let manifest = CookManifest::load(&cooked::manifest_path(root)).unwrap();
        assert!(manifest.find("assets/textures/red.png").is_some(), "失败保留旧清单条目");
        assert!(manifest.find("assets/models/tri.gltf").is_some());

        // 未知字段也拒绝
        fs::write(root.join("assets/textures/red.png.import.json"), r#"{ "bogus": true }"#).unwrap();
        let report = cook_project(
            root,
            &CookOptions {
                check: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report.failed(), 1);
        assert!(report.is_stale());
    }

    #[test]
    fn invalid_source_fails_and_keeps_exit_state() {
        let project = TempProject::new("bad");
        let root = project.root();
        fs::write(root.join("assets/textures/broken.png"), b"not an image").unwrap();

        let report = cook_project(root, &CookOptions::default()).unwrap();
        assert_eq!(report.failed(), 1);
        assert!(report.has_errors());
        assert!(report.items[0].message.as_deref().unwrap().contains("Image decode"));
    }

    #[test]
    fn path_filter_only_cooks_matching_sources_and_keeps_other_entries() {
        let project = TempProject::new("filter");
        let root = project.root();
        write_png(root, "assets/textures/a.png", [255, 0, 0, 255]);
        write_png(root, "assets/textures/b.png", [0, 0, 255, 255]);
        cook_project(root, &CookOptions::default()).unwrap();

        // 删除 b 的产物后只用路径过滤重做 a：b 的清单条目保留
        fs::remove_file(root.join(".geese/cooked/assets/textures/b.gtex")).unwrap();
        let report = cook_project(
            root,
            &CookOptions {
                paths: vec!["assets/textures/a.png".to_string()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.up_to_date(), 1);

        let manifest = CookManifest::load(&cooked::manifest_path(root)).unwrap();
        assert!(manifest.find("assets/textures/b.png").is_some());
        assert!(manifest.find("assets/textures/a.png").is_some());
    }

    #[test]
    fn removed_source_is_pruned_from_manifest_and_outputs() {
        let project = TempProject::new("prune");
        let root = project.root();
        write_png(root, "assets/textures/a.png", [255, 0, 0, 255]);
        write_png(root, "assets/textures/b.png", [0, 0, 255, 255]);
        cook_project(root, &CookOptions::default()).unwrap();

        fs::remove_file(root.join("assets/textures/a.png")).unwrap();
        let report = cook_project(root, &CookOptions::default()).unwrap();
        assert_eq!(report.items.len(), 1);
        let manifest = CookManifest::load(&cooked::manifest_path(root)).unwrap();
        assert!(manifest.find("assets/textures/a.png").is_none());
        assert!(!root.join(".geese/cooked/assets/textures/a.gtex").exists());
    }

    #[test]
    fn ensures_gitignore_has_geese_entry() {
        let project = TempProject::new("gitignore");
        let root = project.root();
        fs::write(root.join(".gitignore"), "/target/\n").unwrap();
        write_png(root, "assets/textures/a.png", [1, 2, 3, 4]);
        cook_project(root, &CookOptions::default()).unwrap();
        let text = fs::read_to_string(root.join(".gitignore")).unwrap();
        assert_eq!(text, "/target/\n.geese/\n");
        // 再跑一次不重复追加
        cook_project(root, &CookOptions::default()).unwrap();
        let text = fs::read_to_string(root.join(".gitignore")).unwrap();
        assert_eq!(text.matches(".geese/").count(), 1);
    }

    #[test]
    fn unknown_filter_is_an_error() {
        let project = TempProject::new("bad-filter");
        write_png(project.root(), "assets/textures/a.png", [1, 2, 3, 4]);
        let err = cook_project(
            project.root(),
            &CookOptions {
                paths: vec!["assets/nope".to_string()],
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("没有匹配的源资产"), "{err}");
    }
}
