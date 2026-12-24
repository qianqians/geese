//! `game_ui` → 渲染网格的桥（CPU 侧，不依赖 wgpu）。
//!
//! 把一帧 [`DrawList`] 转换成带 UV/颜色的三角网格（[`UiMesh`]）：
//! - `FillRect` / `StrokeRect`：使用字体图集里的纯白像素，顶点颜色作为填充色；
//! - `Text`：按 [`FontAtlas`] 逐字符取字形四边形（支持 `\n` 换行，字号取整像素）；
//! - `Texture`：暂用纯白像素 + tint 占位（外部纹理注册表后续再接）。
//!
//! GPU 侧由 `render::UiRenderer` 消费：图集变化时上传 `FontAtlas::pixels()`，
//! 每帧上传 `UiMesh` 的顶点/索引（坐标是逻辑像素，左上角原点，y 向下）。

use bytemuck::{Pod, Zeroable};

use super::font::FontAtlas;
use super::layout::Rect;
use super::widget::{DrawCmd, DrawList};

/// UI 顶点：位置（逻辑像素）+ UV + RGBA 颜色（与 `render::UiVertex` 布局一致）。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct UiVertex {
    pub position: [f32; 2],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

/// 一帧 UI 网格。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UiMesh {
    pub vertices: Vec<UiVertex>,
    pub indices: Vec<u32>,
}

impl UiMesh {
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }
}

/// 把 `DrawList` 转成 UI 网格（文本会按需把字形光栅化进 `atlas`）。
pub fn build_ui_mesh(draw: &DrawList, atlas: &mut FontAtlas) -> UiMesh {
    let mut mesh = UiMesh::default();
    let white = atlas.white_uv();

    for cmd in &draw.cmds {
        match cmd {
            DrawCmd::FillRect { rect, color } => {
                push_rect(&mut mesh, *rect, white, *color);
            }
            DrawCmd::StrokeRect {
                rect,
                color,
                thickness,
            } => {
                push_stroke_rect(&mut mesh, *rect, *color, *thickness, white);
            }
            DrawCmd::Text {
                x,
                y,
                text,
                font_size,
                color,
            } => {
                let px = (font_size.round() as i32).max(1) as u32;
                let ascent = atlas.ascent(px);
                let line_height = atlas.line_height(px);
                let mut pen_x = *x;
                let mut baseline = *y + ascent;
                for ch in text.chars() {
                    match ch {
                        '\n' => {
                            pen_x = *x;
                            baseline += line_height;
                        }
                        '\r' => {}
                        _ => {
                            let Some(glyph) = atlas.glyph(ch, px) else {
                                break;
                            };
                            if glyph.size[0] > 0.0 && glyph.size[1] > 0.0 {
                                let min = [
                                    pen_x + glyph.offset[0],
                                    baseline + glyph.offset[1],
                                ];
                                let max = [
                                    min[0] + glyph.size[0],
                                    min[1] + glyph.size[1],
                                ];
                                push_quad(&mut mesh, min, max, glyph.uv, *color);
                            }
                            pen_x += glyph.advance;
                        }
                    }
                }
            }
            DrawCmd::Texture {
                rect,
                texture: _,
                uv: _,
                tint,
            } => {
                // 外部纹理注册表尚未接线：用图集白像素 + tint 占位（至少可见）。
                push_rect(&mut mesh, *rect, white, *tint);
            }
        }
    }
    mesh
}

fn push_stroke_rect(mesh: &mut UiMesh, rect: Rect, color: [f32; 4], thickness: f32, white: [f32; 4]) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    let t = thickness.max(0.0).min(rect.width * 0.5).min(rect.height * 0.5);
    if t <= 0.0 {
        return;
    }
    // 上/下
    push_rect(mesh, Rect::new(rect.x, rect.y, rect.width, t), white, color);
    push_rect(
        mesh,
        Rect::new(rect.x, rect.y + rect.height - t, rect.width, t),
        white,
        color,
    );
    // 左/右（避开已经画过的上下条）
    let inner_h = (rect.height - 2.0 * t).max(0.0);
    if inner_h > 0.0 {
        push_rect(mesh, Rect::new(rect.x, rect.y + t, t, inner_h), white, color);
        push_rect(
            mesh,
            Rect::new(rect.x + rect.width - t, rect.y + t, t, inner_h),
            white,
            color,
        );
    }
}

fn push_rect(mesh: &mut UiMesh, rect: Rect, uv: [f32; 4], color: [f32; 4]) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    push_quad(
        mesh,
        [rect.x, rect.y],
        [rect.x + rect.width, rect.y + rect.height],
        uv,
        color,
    );
}

fn push_quad(mesh: &mut UiMesh, min: [f32; 2], max: [f32; 2], uv: [f32; 4], color: [f32; 4]) {
    let base = mesh.vertices.len() as u32;
    let [u0, v0, u1, v1] = uv;
    let vertices = [
        UiVertex {
            position: [min[0], min[1]],
            uv: [u0, v0],
            color,
        },
        UiVertex {
            position: [max[0], min[1]],
            uv: [u1, v0],
            color,
        },
        UiVertex {
            position: [max[0], max[1]],
            uv: [u1, v1],
            color,
        },
        UiVertex {
            position: [min[0], max[1]],
            uv: [u0, v1],
            color,
        },
    ];
    mesh.vertices.extend_from_slice(&vertices);
    mesh.indices
        .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game_ui::widget::{Button, Label, UvRect, Widget};

    fn count_cmds_mesh(draw: &DrawList) -> UiMesh {
        let mut atlas = FontAtlas::empty();
        build_ui_mesh(draw, &mut atlas)
    }

    #[test]
    fn fill_rect_becomes_one_quad() {
        let mut draw = DrawList::new();
        draw.fill_rect(Rect::new(10.0, 20.0, 100.0, 40.0), [1.0, 0.0, 0.0, 1.0]);
        let mesh = count_cmds_mesh(&draw);
        assert_eq!(mesh.vertices.len(), 4);
        assert_eq!(mesh.indices, vec![0, 1, 2, 0, 2, 3]);
        assert_eq!(mesh.vertices[0].position, [10.0, 20.0]);
        assert_eq!(mesh.vertices[2].position, [110.0, 60.0]);
        assert_eq!(mesh.vertices[0].color, [1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn stroke_and_empty_rects() {
        let mut draw = DrawList::new();
        draw.stroke_rect(Rect::new(0.0, 0.0, 100.0, 50.0), [1.0; 4], 2.0);
        draw.fill_rect(Rect::new(0.0, 0.0, 0.0, 10.0), [1.0; 4]); // 空矩形跳过
        let mesh = count_cmds_mesh(&draw);
        // 边框 = 4 条矩形 = 16 顶点 / 24 索引
        assert_eq!(mesh.vertices.len(), 16);
        assert_eq!(mesh.indices.len(), 24);
    }

    #[test]
    fn text_without_font_produces_no_quads() {
        let mut draw = DrawList::new();
        draw.draw_text(10.0, 10.0, "Hello", 16.0, [1.0; 4]);
        let mesh = count_cmds_mesh(&draw);
        assert!(mesh.is_empty(), "无字体时文本应跳过，不 panic");
    }

    #[test]
    fn text_with_font_produces_glyph_quads() {
        let project = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("ui_text_mesh");
        let mut atlas = FontAtlas::load_project(&project);
        if !atlas.has_font() {
            return; // 环境里没字体：跳过
        }
        let mut draw = DrawList::new();
        draw.draw_text(10.0, 20.0, "Hi", 20.0, [1.0; 4]);
        let mesh = build_ui_mesh(&draw, &mut atlas);
        // "Hi" 两个非空字形 → 8 顶点 / 12 索引
        assert_eq!(mesh.vertices.len(), 8, "期望 2 个字形四边形");
        assert_eq!(mesh.indices.len(), 12);
        assert!(mesh.vertices.iter().all(|v| v.uv[0] <= 1.0 && v.uv[1] <= 1.0));
        let _ = UvRect::default();
    }

    #[test]
    fn texture_cmd_is_placeholder_quad_with_tint() {
        let mut draw = DrawList::new();
        draw.draw_texture(
            Rect::new(0.0, 0.0, 10.0, 10.0),
            7,
            UvRect::default(),
            [0.2, 0.4, 0.6, 1.0],
        );
        let mesh = count_cmds_mesh(&draw);
        assert_eq!(mesh.vertices.len(), 4);
        assert_eq!(mesh.vertices[0].color, [0.2, 0.4, 0.6, 1.0]);
    }

    #[test]
    fn widget_draw_list_converts() {
        let mut draw = DrawList::new();
        let mut btn = Button::new("b", "OK");
        btn.layout(&Rect::new(0.0, 0.0, 200.0, 100.0));
        btn.draw(&mut draw);
        let mesh = count_cmds_mesh(&draw);
        // 填充矩形 4 + 边框 16 + 文本（无字体时为 0）
        assert!(mesh.vertices.len() >= 20);

        let mut draw = DrawList::new();
        let label = Label::new("l", "x");
        label.draw(&mut draw);
        assert_eq!(draw.cmds.len(), 1);
    }
}
