//! 字体光栅化与字形图集（CPU 侧，不依赖 GPU）。
//!
//! - 优先读项目 `assets/fonts/*.ttf|otf|ttc`，没有则按平台候选找系统字体；
//! - 按 `(字符, 像素字号)` 缓存字形，按需光栅化到 RGBA8 图集（白色 + alpha 覆盖度）；
//! - `(0,0)` 恒为纯白像素，矩形/边框用它的 UV；
//! - 图集改变时 `take_dirty()` 返回 true，渲染端全量重传（图集固定 512×512，很小）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ab_glyph::{Font, FontArc, FontVec, PxScale, ScaleFont, point};

/// 图集边长（像素）。
pub const ATLAS_SIZE: u32 = 512;
/// 字形之间留的空白（像素），避免线性采样串色。
const PAD: u32 = 1;

/// 一个字形在图集里的信息（坐标均为像素）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphInfo {
    /// 图集 UV 矩形 `[u0, v0, u1, v1]`。
    pub uv: [f32; 4],
    /// 位图左上角相对文本左上角+基线的偏移（x, y）。
    pub offset: [f32; 2],
    /// 位图尺寸（像素）。
    pub size: [f32; 2],
    /// 水平前进距离（像素）。
    pub advance: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GlyphKey {
    ch: char,
    px: u32,
}

/// 字体图集：字体栅格化 + 字形缓存 + 打包。
pub struct FontAtlas {
    font: Option<FontArc>,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
    glyphs: HashMap<GlyphKey, GlyphInfo>,
    dirty: bool,
    /// 字体来源（日志/诊断用）。
    source: Option<String>,
}

impl FontAtlas {
    /// 空图集（无字体）：只能画矩形，文本为空。测试与找不到字体时的退化路径。
    pub fn empty() -> Self {
        let mut pixels = vec![0u8; (ATLAS_SIZE * ATLAS_SIZE * 4) as usize];
        // (0,0) = 纯白像素（矩形/边框的采样点）
        pixels[0] = 255;
        pixels[1] = 255;
        pixels[2] = 255;
        pixels[3] = 255;
        Self {
            font: None,
            width: ATLAS_SIZE,
            height: ATLAS_SIZE,
            pixels,
            cursor_x: PAD,
            cursor_y: 0,
            row_height: 0,
            glyphs: HashMap::new(),
            dirty: true,
            source: None,
        }
    }

    /// 用给定字体字节创建图集；字体无法解析时返回 `None`。
    pub fn from_font_bytes(bytes: Vec<u8>) -> Option<Self> {
        let font = load_font_any(bytes)?;
        let mut atlas = Self::empty();
        atlas.font = Some(font);
        Some(atlas)
    }

    /// 按优先级加载字体：项目 `assets/fonts/` → 平台系统字体候选。
    ///
    /// 都失败时返回空图集（记录一条 warn，文本不显示，矩形/面板仍可显示）。
    pub fn load_project(project_root: &Path) -> Self {
        let mut candidates: Vec<PathBuf> = Vec::new();

        let fonts_dir = project_root.join("assets/fonts");
        if let Ok(entries) = std::fs::read_dir(&fonts_dir) {
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_file() && is_font_file(path))
                .collect();
            files.sort();
            candidates.extend(files);
        }
        candidates.extend(system_font_candidates());

        for path in candidates {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            if let Some(font) = load_font_any(bytes) {
                let mut atlas = Self::empty();
                atlas.font = Some(font);
                atlas.source = Some(path.display().to_string());
                log::info!("[ui] 字体：{}", path.display());
                return atlas;
            }
        }
        log::warn!(
            "[ui] 找不到可用字体（项目 assets/fonts/ 与系统候选都没有可解析的 ttf/otf）；HUD 文本将不显示"
        );
        Self::empty()
    }

    pub fn has_font(&self) -> bool {
        self.font.is_some()
    }

    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// 自上次上传后图集是否变化（带清零语义）。
    pub fn take_dirty(&mut self) -> bool {
        let dirty = self.dirty;
        self.dirty = false;
        dirty
    }

    /// 纯白像素的 UV（四个顶点都用它 → 纯色矩形/边框）。
    pub fn white_uv(&self) -> [f32; 4] {
        let u = 0.5 / self.width as f32;
        let v = 0.5 / self.height as f32;
        [u, v, u, v]
    }

    /// 指定字号（取整像素）的基线到文本顶部的高度。
    pub fn ascent(&self, px: u32) -> f32 {
        match &self.font {
            Some(font) => font.as_scaled(PxScale::from(px as f32)).ascent(),
            None => 0.0,
        }
    }

    /// 指定字号的行高（ascent + descent + line_gap）。
    pub fn line_height(&self, px: u32) -> f32 {
        match &self.font {
            Some(font) => {
                let scaled = font.as_scaled(PxScale::from(px as f32));
                scaled.height() + scaled.line_gap()
            }
            None => 0.0,
        }
    }

    /// 取字形信息；没有字体返回 `None`。首次查询会按需光栅化并登记进图集。
    pub fn glyph(&mut self, ch: char, px: u32) -> Option<GlyphInfo> {
        if self.font.is_none() {
            return None;
        }
        let px = px.max(1);
        let key = GlyphKey { ch, px };
        if let Some(info) = self.glyphs.get(&key) {
            return Some(*info);
        }
        let info = self.rasterize(ch, px)?;
        self.glyphs.insert(key, info);
        Some(info)
    }

    fn rasterize(&mut self, ch: char, px: u32) -> Option<GlyphInfo> {
        let font = self.font.clone()?;
        let scale = PxScale::from(px as f32);
        let scaled = font.as_scaled(scale);
        let glyph_id = font.glyph_id(ch);
        let advance = scaled.h_advance(glyph_id);
        let empty = GlyphInfo {
            uv: [0.0; 4],
            offset: [0.0; 2],
            size: [0.0; 2],
            advance,
        };

        let glyph = glyph_id.with_scale_and_position(scale, point(0.0, 0.0));
        let Some(outlined) = font.outline_glyph(glyph) else {
            // 空白字符（空格/换行等）
            return Some(empty);
        };
        let bounds = outlined.px_bounds();
        let w = bounds.width().ceil() as u32;
        let h = bounds.height().ceil() as u32;
        if w == 0 || h == 0 {
            return Some(empty);
        }

        // 货架打包：当前行放不下就换行
        if self.cursor_x + w + PAD > self.width {
            self.cursor_x = PAD;
            self.cursor_y += self.row_height + PAD;
            self.row_height = 0;
        }
        if self.cursor_y + h + PAD > self.height {
            log::warn!(
                "[ui] 字体图集已满（{}×{}），字形 `{ch}`（{}px）未光栅化",
                self.width,
                self.height,
                px
            );
            return Some(empty);
        }

        let ax = self.cursor_x;
        let ay = self.cursor_y;
        outlined.draw(|gx, gy, coverage| {
            let x = ax + gx;
            let y = ay + gy;
            if x >= self.width || y >= self.height {
                return;
            }
            let idx = ((y * self.width + x) * 4) as usize;
            let alpha = (coverage.clamp(0.0, 1.0) * 255.0).round() as u8;
            let alpha = alpha.max(self.pixels[idx + 3]);
            self.pixels[idx] = 255;
            self.pixels[idx + 1] = 255;
            self.pixels[idx + 2] = 255;
            self.pixels[idx + 3] = alpha;
        });
        self.dirty = true;
        self.cursor_x += w + PAD;
        self.row_height = self.row_height.max(h);

        let inv_w = 1.0 / self.width as f32;
        let inv_h = 1.0 / self.height as f32;
        Some(GlyphInfo {
            uv: [
                ax as f32 * inv_w,
                ay as f32 * inv_h,
                (ax + w) as f32 * inv_w,
                (ay + h) as f32 * inv_h,
            ],
            // bounds 相对基线（y 向上为负）；转成相对「文本左上角」的偏移。
            offset: [bounds.min.x, scaled.ascent() + bounds.min.y],
            size: [w as f32, h as f32],
            advance,
        })
    }
}

/// 尝试解析字体字节：先按单字体解析，失败再按字体集合（ttc）取第 0 个。
fn load_font_any(bytes: Vec<u8>) -> Option<FontArc> {
    if let Ok(font) = FontArc::try_from_vec(bytes.clone()) {
        return Some(font);
    }
    FontVec::try_from_vec_and_index(bytes, 0)
        .ok()
        .map(FontArc::new)
}

fn is_font_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "ttf" | "otf" | "ttc"
            )
        })
        .unwrap_or(false)
}

fn system_font_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(target_os = "windows")]
    {
        for name in [
            "simhei.ttf",
            "msyh.ttc",
            "msyh.ttf",
            "simsun.ttc",
            "arial.ttf",
        ] {
            out.push(PathBuf::from("C:/Windows/Fonts").join(name));
        }
    }
    #[cfg(target_os = "macos")]
    {
        for path in [
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
        ] {
            out.push(PathBuf::from(path));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for path in [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        ] {
            out.push(PathBuf::from(path));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_atlas_has_white_pixel_and_no_font() {
        let mut atlas = FontAtlas::empty();
        assert!(!atlas.has_font());
        assert_eq!(atlas.width(), ATLAS_SIZE);
        assert_eq!(atlas.height(), ATLAS_SIZE);
        assert_eq!(atlas.pixels().len(), (ATLAS_SIZE * ATLAS_SIZE * 4) as usize);
        // (0,0) 白色
        assert_eq!(&atlas.pixels()[0..4], &[255, 255, 255, 255]);
        assert!(atlas.take_dirty());
        assert!(!atlas.take_dirty());
        assert!(atlas.glyph('A', 16).is_none());
        assert_eq!(atlas.ascent(16), 0.0);
    }

    #[test]
    fn white_uv_points_at_first_texel() {
        let atlas = FontAtlas::empty();
        let uv = atlas.white_uv();
        assert!((uv[0] - 0.5 / ATLAS_SIZE as f32).abs() < 1e-6);
        assert_eq!(uv[0], uv[2]);
        assert_eq!(uv[1], uv[3]);
    }

    #[test]
    fn rasterizes_system_font_when_available() {
        let project = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("ui_font_test");
        let mut atlas = FontAtlas::load_project(&project);
        if !atlas.has_font() {
            // 环境里没有任何系统字体：跳过光栅化断言（空图集仍可用）
            return;
        }
        // 触发一次光栅化，图集应变脏并写入非零像素
        let info = atlas.glyph('A', 24).expect("有字体时应返回字形");
        assert!(info.size[0] > 0.0 && info.size[1] > 0.0, "{info:?}");
        assert!(info.advance > 0.0);
        assert!(atlas.take_dirty(), "光栅化后图集应为脏");
        assert!(atlas.pixels().iter().any(|&b| b > 0));
        // 第二次命中缓存，不应再变脏
        let again = atlas.glyph('A', 24).unwrap();
        assert_eq!(again, info);
        assert!(!atlas.take_dirty());
        // 中文/空格不应 panic
        let _ = atlas.glyph('你', 16);
        let space = atlas.glyph(' ', 16).unwrap();
        assert_eq!(space.size, [0.0, 0.0]);
        assert!(space.advance > 0.0);
    }

    #[test]
    fn load_font_any_handles_garbage_gracefully() {
        assert!(load_font_any(b"not a font".to_vec()).is_none());
    }
}
