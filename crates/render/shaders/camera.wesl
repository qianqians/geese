// 相机 uniform：与 crates/render/src/common.rs 的 `CameraUniform` 严格对齐
// （4×4 view_projection + 4×4 inverse_view_projection + vec4 位置 = 144 字节）。
//
// 所有需要相机的着色器都 `import super::camera::Camera;`，不再各自抄一份结构体。

struct Camera {
    view_projection: mat4x4<f32>,
    inverse_view_projection: mat4x4<f32>,
    camera_position: vec4<f32>,
}
