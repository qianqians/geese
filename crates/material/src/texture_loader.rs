//! 从 `.material.json` v2 的贴图槽位加载纹理到 [`MaterialLibrary`]。
//!
//! Feature gate: `texture-loading`（会拉入 `asset` 的 `cooking` 与 `image`）。
//!
//! 规则：
//! - 贴图 `path` 相对工程根（与 `.material.json` 里的写法一致）；
//! - 优先读 `.geese/cooked/` 下已烘焙的 `.gtex`：要求清单条目存在、产物存在，
//!   且源文件可读时内容哈希仍与清单一致（否则视为过期，回退源图）；
//! - 否则解码源图（PNG/JPEG）并生成 mip 链（与 `geese cook` 同样的 box filter）；
//! - 槽位缺省色彩空间按槽位（颜色图 sRGB、数据图线性）；采样器在默认值上应用槽位声明；
//! - 单个槽位失败只记日志并计数，不影响其它槽位/材质（原贴图保持不变）。

use crate::asset::{MaterialAsset, TextureSlotDefinition};
use crate::{
    ColorSpace, MaterialLibrary, Sampler, Texture, TextureFormat, TextureHandle, TextureMip,
};
use std::fs;
use std::path::Path;

/// 一次贴图槽位加载的结果计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaterialTextureReport {
    /// 成功加载并绑定的槽位数量。
    pub loaded: usize,
    /// 加载失败（读取/解码/gtex 解析）的槽位数量。
    pub failed: usize,
}

/// 按 `.material.json` 的贴图槽位往材质库里加载纹理并绑定句柄。
///
/// 调用前应已经通过 [`crate::apply_material_assets`] 把补丁应用到材质库
/// （按 `name` 找到目标材质；找不到的补丁会被跳过并告警）。
pub fn apply_material_textures(
    library: &mut MaterialLibrary,
    assets: &[MaterialAsset],
    project_dir: &Path,
) -> MaterialTextureReport {
    let mut report = MaterialTextureReport::default();

    let manifest = load_cook_manifest(project_dir);

    for asset in assets {
        let Some(material_handle) = library.find_by_name(&asset.name) else {
            log::warn!(
                "[texture] 材质 `{}` 还不在材质库里（先 apply_material_assets），跳过贴图加载",
                asset.name
            );
            continue;
        };
        for (slot, def) in asset.iter_textures() {
            let color_space = def.effective_color_space(slot);
            let sampler = def
                .sampler
                .as_ref()
                .map(|decl| decl.apply_to(Sampler::default()))
                .unwrap_or_default();

            match load_texture(project_dir, def, color_space, sampler, manifest.as_ref()) {
                Ok(texture) => {
                    let handle = TextureHandle(library.textures.len());
                    library.textures.push(texture);
                    if let Some(material) = library.material_mut(material_handle) {
                        asset.bind_texture(material, slot, handle);
                    }
                    report.loaded += 1;
                }
                Err(err) => {
                    log::error!(
                        "[texture] 材质 `{}` 槽位 `{}` 加载失败（{}）：{err}",
                        asset.name,
                        slot.name(),
                        def.path
                    );
                    report.failed += 1;
                }
            }
        }
    }

    report
}

fn load_cook_manifest(project_dir: &Path) -> Option<::asset::cooked::CookManifest> {
    let path = ::asset::cooked::manifest_path(project_dir);
    if !path.is_file() {
        return None;
    }
    match ::asset::cooked::CookManifest::load(&path) {
        Ok(manifest) => Some(manifest),
        Err(err) => {
            log::warn!("[texture] 读取 cooked 清单失败，全部回退源图：{err}");
            None
        }
    }
}

fn load_texture(
    project_dir: &Path,
    def: &TextureSlotDefinition,
    color_space: ColorSpace,
    sampler: Sampler,
    manifest: Option<&::asset::cooked::CookManifest>,
) -> Result<Texture, String> {
    if let Some(manifest) = manifest {
        if let Some(entry) = manifest.find(&def.path) {
            if let Some(output) = entry.outputs.first() {
                let cooked_path = project_dir.join(output);
                if cooked_path.is_file()
                    && cooked_entry_fresh(project_dir, &def.path, entry)
                {
                    let bytes = fs::read(&cooked_path)
                        .map_err(|e| format!("读取 {} 失败：{e}", cooked_path.display()))?;
                    let cooked = ::asset::cooked::decode_gtex(&bytes)?;
                    return texture_from_cooked(&def.path, cooked, color_space, sampler);
                }
            }
        }
    }
    load_source_texture(project_dir, def, color_space, sampler)
}

/// 源文件可读时必须与清单内容哈希一致；源文件不可读（只随包带 cooked）时信任清单。
fn cooked_entry_fresh(
    project_dir: &Path,
    source_rel: &str,
    entry: &::asset::cooked::CookEntry,
) -> bool {
    match fs::read(project_dir.join(source_rel)) {
        Ok(bytes) => {
            let fresh = ::asset::cook::content_hash(&bytes) == entry.source_hash;
            if !fresh {
                log::warn!(
                    "[texture] {} 的 cooked 产物已过期（源文件已变），回退源图",
                    source_rel
                );
            }
            fresh
        }
        Err(_) => true,
    }
}

fn texture_from_cooked(
    path: &str,
    cooked: ::asset::cooked::CookedTexture,
    color_space: ColorSpace,
    sampler: Sampler,
) -> Result<Texture, String> {
    let ::asset::cooked::CookedTexture {
        width,
        height,
        format,
        mips,
    } = cooked;
    let mut levels = mips.into_iter();
    let base = levels.next().ok_or_else(|| "gtex 不含 mip level".to_string())?;
    let base_pixels = expand_to_rgba8(base.data, format)?;
    let mut extra = Vec::new();
    for mip in levels {
        extra.push(TextureMip {
            width: mip.width,
            height: mip.height,
            pixels: expand_to_rgba8(mip.data, format)?,
        });
    }
    Ok(Texture {
        name: Some(path.to_string()),
        width,
        height,
        format: TextureFormat::R8G8B8A8,
        pixels: base_pixels,
        mips: extra,
        color_space,
        sampler,
    })
}

fn expand_to_rgba8(
    data: Vec<u8>,
    format: ::asset::cooked::GtexFormat,
) -> Result<Vec<u8>, String> {
    use ::asset::cooked::GtexFormat;
    match format {
        GtexFormat::Rgb8Unorm => {
            if data.len() % 3 != 0 {
                return Err(format!("RGB8 数据长度 {} 不是 3 的倍数", data.len()));
            }
            let mut out = Vec::with_capacity(data.len() / 3 * 4);
            for px in data.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            Ok(out)
        }
        GtexFormat::Rgba8Unorm
        | GtexFormat::Rgba8UnormSrgb
        | GtexFormat::Rgba8UnormPremultiplied => Ok(data),
    }
}

fn load_source_texture(
    project_dir: &Path,
    def: &TextureSlotDefinition,
    color_space: ColorSpace,
    sampler: Sampler,
) -> Result<Texture, String> {
    let source_path = project_dir.join(&def.path);
    let bytes = fs::read(&source_path)
        .map_err(|e| format!("读取源图 {} 失败：{e}", source_path.display()))?;
    let (pixels, width, height) = ::asset::texture_cooker::TextureCooker::decode_image(&bytes)?;

    let mut config = ::asset::texture_cooker::TextureCookConfig::default();
    config.generate_mipmaps = true;
    config.target_format = match color_space {
        ColorSpace::Srgb => ::asset::texture_cooker::TextureOutputFormat::Rgba8UnormSrgb,
        ColorSpace::Linear => ::asset::texture_cooker::TextureOutputFormat::Rgba8Unorm,
    };
    let out = ::asset::texture_cooker::TextureCooker::cook_full(
        &pixels, width, height, &config,
    );

    let mut levels = Vec::with_capacity(out.mip_sizes.len());
    for (index, &(w, h)) in out.mip_sizes.iter().enumerate() {
        let start = *out
            .mip_offsets
            .get(index)
            .ok_or_else(|| format!("mip {index} 缺少偏移"))?;
        let end = out
            .mip_offsets
            .get(index + 1)
            .copied()
            .unwrap_or(out.data.len());
        if end < start || end > out.data.len() {
            return Err(format!("mip {index} 偏移越界（{start}..{end}）"));
        }
        levels.push((w, h, out.data[start..end].to_vec()));
    }
    let mut levels = levels.into_iter();
    let (base_w, base_h, base_pixels) = levels
        .next()
        .ok_or_else(|| "纹理没有 mip level".to_string())?;
    let mut mips = Vec::new();
    for (w, h, pixels) in levels {
        mips.push(TextureMip {
            width: w,
            height: h,
            pixels,
        });
    }

    Ok(Texture {
        name: Some(def.path.clone()),
        width: base_w,
        height: base_h,
        format: TextureFormat::R8G8B8A8,
        pixels: base_pixels,
        mips,
        color_space,
        sampler,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{apply_material_assets, MaterialAsset, MaterialLibrary};
    use ::asset::cooked::{
        encode_gtex, CookEntry, CookKind, CookedTexture, GtexFormat, MipLevel, COOKED_DIR,
        MANIFEST_VERSION,
    };
    use std::path::PathBuf;

    fn temp_project(tag: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("texture_loader_{tag}"));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("proj");
        fs::create_dir_all(root.join("assets/textures")).unwrap();
        fs::create_dir_all(root.join("assets/materials")).unwrap();
        root
    }

    fn write_png(path: &Path, w: u32, h: u32, rgba: [u8; 4]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        image::RgbaImage::from_pixel(w, h, image::Rgba(rgba))
            .save(path)
            .unwrap();
    }

    fn project_with_material(json: &str) -> (PathBuf, Vec<MaterialAsset>) {
        let root = temp_project(&format!("{:x}", content_hash_of(json.as_bytes())));
        fs::write(root.join("assets/materials/m.material.json"), json).unwrap();
        let asset = MaterialAsset::from_json(json).unwrap();
        (root, vec![asset])
    }

    fn content_hash_of(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    #[test]
    fn loads_source_texture_with_mips_color_space_and_sampler() {
        let json = r#"{
            "version": 2, "name": "m",
            "textures": {
                "base_color": {
                    "path": "assets/textures/red.png",
                    "color_space": "srgb",
                    "sampler": { "wrap_s": "clamp_to_edge", "min_filter": "linear_mipmap_linear" }
                },
                "normal": { "path": "assets/textures/red.png" }
            }
        }"#;
        let (root, assets) = project_with_material(json);
        write_png(&root.join("assets/textures/red.png"), 4, 4, [200, 100, 50, 255]);

        let mut library = MaterialLibrary::default();
        library.insert(MaterialAsset::from_json(json).unwrap().to_material());
        apply_material_assets(&mut library, &assets);
        let report = apply_material_textures(&mut library, &assets, &root);
        assert_eq!(report, MaterialTextureReport { loaded: 2, failed: 0 });

        let material = library
            .material(library.find_by_name("m").unwrap())
            .unwrap()
            .clone();
        let base_handle = material.base_color_texture.unwrap();
        let base = library.texture(base_handle).unwrap();
        assert_eq!((base.width, base.height), (4, 4));
        assert_eq!(base.format, TextureFormat::R8G8B8A8);
        assert_eq!(base.pixels.len(), 4 * 4 * 4);
        assert_eq!(base.mips.len(), 2, "4x4 应有 2x2 与 1x1 两级额外 mip");
        assert_eq!((base.mips[0].width, base.mips[0].height), (2, 2));
        assert_eq!((base.mips[1].width, base.mips[1].height), (1, 1));
        assert_eq!(base.color_space, ColorSpace::Srgb);
        assert_eq!(base.sampler.wrap_s, crate::WrapMode::ClampToEdge);
        assert_eq!(base.sampler.min_filter, crate::FilterMode::LinearMipmapLinear);

        // normal 槽位缺省用线性，采样器用默认
        let normal = library
            .texture(material.normal_texture.unwrap())
            .unwrap();
        assert_eq!(normal.color_space, ColorSpace::Linear);
        assert_eq!(normal.sampler, Sampler::default());
    }

    #[test]
    fn prefers_fresh_cooked_gtex_over_source() {
        let json = r#"{ "version": 2, "name": "m", "textures": { "base_color": { "path": "assets/textures/a.png" } } }"#;
        let (root, assets) = project_with_material(json);
        let source_path = root.join("assets/textures/a.png");
        write_png(&source_path, 4, 4, [10, 20, 30, 255]);
        let source_hash = ::asset::cook::content_hash(&fs::read(&source_path).unwrap());

        // 造一份 2x2 的 cooked 产物（与源图尺寸不同，方便断言确实走了 cooked）
        let cooked = CookedTexture {
            width: 2,
            height: 2,
            format: GtexFormat::Rgba8UnormSrgb,
            mips: vec![MipLevel {
                width: 2,
                height: 2,
                data: vec![1u8; 16],
            }],
        };
        let out_rel = format!("{COOKED_DIR}/assets/textures/a.gtex");
        let out_abs = root.join(&out_rel);
        fs::create_dir_all(out_abs.parent().unwrap()).unwrap();
        fs::write(&out_abs, encode_gtex(&cooked)).unwrap();
        let manifest = ::asset::cooked::CookManifest {
            version: MANIFEST_VERSION,
            entries: vec![CookEntry {
                source: "assets/textures/a.png".to_string(),
                kind: CookKind::Texture,
                source_hash,
                settings_hash: "s".to_string(),
                outputs: vec![out_rel],
            }],
        };
        manifest
            .save_if_changed(&::asset::cooked::manifest_path(&root))
            .unwrap();

        let mut library = MaterialLibrary::default();
        library.insert(MaterialAsset::from_json(json).unwrap().to_material());
        apply_material_assets(&mut library, &assets);
        let report = apply_material_textures(&mut library, &assets, &root);
        assert_eq!(report.loaded, 1);

        let handle = library.find_by_name("m").unwrap();
        let tex_handle = library.material(handle).unwrap().base_color_texture.unwrap();
        let tex = library.texture(tex_handle).unwrap();
        assert_eq!((tex.width, tex.height), (2, 2), "应使用 cooked 产物");
        assert_eq!(tex.pixels, vec![1u8; 16]);
        assert_eq!(tex.mips.len(), 0);
    }

    #[test]
    fn stale_cooked_gtex_falls_back_to_source() {
        let json = r#"{ "version": 2, "name": "m", "textures": { "base_color": { "path": "assets/textures/a.png" } } }"#;
        let (root, assets) = project_with_material(json);
        write_png(&root.join("assets/textures/a.png"), 4, 4, [10, 20, 30, 255]);

        let cooked = CookedTexture {
            width: 2,
            height: 2,
            format: GtexFormat::Rgba8Unorm,
            mips: vec![MipLevel {
                width: 2,
                height: 2,
                data: vec![1u8; 16],
            }],
        };
        let out_rel = format!("{COOKED_DIR}/assets/textures/a.gtex");
        let out_abs = root.join(&out_rel);
        fs::create_dir_all(out_abs.parent().unwrap()).unwrap();
        fs::write(&out_abs, encode_gtex(&cooked)).unwrap();
        let manifest = ::asset::cooked::CookManifest {
            version: MANIFEST_VERSION,
            entries: vec![CookEntry {
                source: "assets/textures/a.png".to_string(),
                kind: CookKind::Texture,
                source_hash: "deadbeefdeadbeef".to_string(),
                settings_hash: "s".to_string(),
                outputs: vec![out_rel],
            }],
        };
        manifest
            .save_if_changed(&::asset::cooked::manifest_path(&root))
            .unwrap();

        let mut library = MaterialLibrary::default();
        library.insert(MaterialAsset::from_json(json).unwrap().to_material());
        apply_material_assets(&mut library, &assets);
        let report = apply_material_textures(&mut library, &assets, &root);
        assert_eq!(report.loaded, 1);
        let handle = library.find_by_name("m").unwrap();
        let tex_handle = library.material(handle).unwrap().base_color_texture.unwrap();
        let tex = library.texture(tex_handle).unwrap();
        assert_eq!((tex.width, tex.height), (4, 4), "哈希不符应回退源图");
    }

    #[test]
    fn missing_texture_is_counted_and_keeps_previous_binding() {
        let json = r#"{ "version": 2, "name": "m", "textures": { "base_color": { "path": "assets/textures/missing.png" } } }"#;
        let (root, assets) = project_with_material(json);

        let mut library = MaterialLibrary::default();
        let mut material = MaterialAsset::from_json(json).unwrap().to_material();
        material.base_color_texture = Some(TextureHandle(42));
        library.insert(material);
        apply_material_assets(&mut library, &assets);

        let report = apply_material_textures(&mut library, &assets, &root);
        assert_eq!(report, MaterialTextureReport { loaded: 0, failed: 1 });
        let material = library.material(library.find_by_name("m").unwrap()).unwrap();
        assert_eq!(material.base_color_texture, Some(TextureHandle(42)));
    }

    #[test]
    fn rgb8_cooked_is_expanded_to_rgba8() {
        let json = r#"{ "version": 2, "name": "m", "textures": { "normal": { "path": "assets/textures/n.png" } } }"#;
        let (root, assets) = project_with_material(json);
        write_png(&root.join("assets/textures/n.png"), 2, 2, [1, 2, 3, 255]);
        let source_hash =
            ::asset::cook::content_hash(&fs::read(root.join("assets/textures/n.png")).unwrap());

        let cooked = CookedTexture {
            width: 1,
            height: 1,
            format: GtexFormat::Rgb8Unorm,
            mips: vec![MipLevel {
                width: 1,
                height: 1,
                data: vec![9, 8, 7],
            }],
        };
        let out_rel = format!("{COOKED_DIR}/assets/textures/n.gtex");
        let out_abs = root.join(&out_rel);
        fs::create_dir_all(out_abs.parent().unwrap()).unwrap();
        fs::write(&out_abs, encode_gtex(&cooked)).unwrap();
        let manifest = ::asset::cooked::CookManifest {
            version: MANIFEST_VERSION,
            entries: vec![CookEntry {
                source: "assets/textures/n.png".to_string(),
                kind: CookKind::Texture,
                source_hash,
                settings_hash: "s".to_string(),
                outputs: vec![out_rel],
            }],
        };
        manifest
            .save_if_changed(&::asset::cooked::manifest_path(&root))
            .unwrap();

        let mut library = MaterialLibrary::default();
        library.insert(MaterialAsset::from_json(json).unwrap().to_material());
        apply_material_assets(&mut library, &assets);
        apply_material_textures(&mut library, &assets, &root);
        let handle = library.find_by_name("m").unwrap();
        let tex_handle = library.material(handle).unwrap().normal_texture.unwrap();
        let tex = library.texture(tex_handle).unwrap();
        assert_eq!(tex.pixels, vec![9, 8, 7, 255]);
    }
}
