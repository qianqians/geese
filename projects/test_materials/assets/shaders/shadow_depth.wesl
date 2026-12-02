// 阴影深度 pass：只写深度，没有 fragment 输出。顶点缓冲与 Forward+ 共用（location 0 起）。
//
// 变体：
// - `shadow`：启用蒙皮，蒙皮网格投出的是真实动画姿势的阴影。
//   不启用时（默认）阴影是绑定姿势——与 GPU 上只做一次 model*position 的历史行为一致。
import constants::MAX_JOINTS;

struct ShadowVpUniform {
    view_proj: mat4x4<f32>,
};

// 与 `crate::common::ObjectUniform` 严格对齐（model/normal/skin/joints）。
struct ShadowObjectUniform {
    model: mat4x4<f32>,
    normal: mat4x4<f32>,
    skin: vec4<u32>,
    joints: array<mat4x4<f32>, MAX_JOINTS>,
};

@group(0) @binding(0) var<uniform> u_vp: ShadowVpUniform;
@group(1) @binding(0) var<uniform> u_object: ShadowObjectUniform;

@if(shadow)
fn skin_matrix(joints: vec4<u32>, weights: vec4<f32>) -> mat4x4<f32> {
    if (u_object.skin.x == 0u) {
        return mat4x4<f32>(
            vec4<f32>(1.0, 0.0, 0.0, 0.0),
            vec4<f32>(0.0, 1.0, 0.0, 0.0),
            vec4<f32>(0.0, 0.0, 1.0, 0.0),
            vec4<f32>(0.0, 0.0, 0.0, 1.0),
        );
    }
    return u_object.joints[joints.x] * weights.x
         + u_object.joints[joints.y] * weights.y
         + u_object.joints[joints.z] * weights.z
         + u_object.joints[joints.w] * weights.w;
}

@if(shadow)
@vertex
fn vs_main(
    @location(0) in_pos: vec3f,
    @location(4) joints: vec4<u32>,
    @location(5) weights: vec4<f32>,
) -> @builtin(position) vec4f {
    return u_vp.view_proj * u_object.model * skin_matrix(joints, weights) * vec4f(in_pos, 1.0);
}
@else
@vertex
fn vs_main(@location(0) in_pos: vec3f) -> @builtin(position) vec4f {
    return u_vp.view_proj * u_object.model * vec4f(in_pos, 1.0);
}
