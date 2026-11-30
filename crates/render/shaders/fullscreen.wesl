// 全屏三角形（无 vertex buffer，3 个顶点覆盖整个视口）。
//
// 9 个全屏 pass 共用这里的顶点构造，各自只保留一个两行的 `@vertex` 入口：
//
// ```wgsl
// import super::fullscreen::{FullscreenVertexOutput, fullscreen_vertex};
//
// @vertex
// fn vs_fullscreen(@builtin(vertex_index) vi: u32) -> FullscreenVertexOutput {
//     return fullscreen_vertex(vi);
// }
// ```

struct FullscreenVertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

/// 全屏三角形顶点，uv 按纹理采样约定做 Y 翻转（与 wgpu 纹理原点一致）。
fn fullscreen_vertex(vi: u32) -> FullscreenVertexOutput {
    var out: FullscreenVertexOutput;
    let x = f32(vi & 1u) * 4.0 - 1.0;
    let y = f32((vi >> 1u) & 1u) * 4.0 - 1.0;
    out.position = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>((x + 1.0) * 0.5, 1.0 - (y + 1.0) * 0.5);
    return out;
}

/// 全屏三角形顶点，uv 不做翻转：uv 在超出的三角形上取 0..2，插值到可见区域仍是 0..1。
/// 用于直接按屏幕空间坐标采样 G-Buffer 的 pass。
fn fullscreen_vertex_unflipped(vi: u32) -> FullscreenVertexOutput {
    var out: FullscreenVertexOutput;
    let uv = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    out.uv = uv;
    out.position = vec4<f32>(uv * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
    return out;
}
