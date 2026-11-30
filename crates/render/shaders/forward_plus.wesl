// Forward+ 渲染管线：vertex + fragment 入口。
//
// 共享结构体与 BRDF 来自 `pbr_common`，相机来自 `camera`，常量来自 `constants`。
//
// 变体（WESL `@if` 条件翻译，见 `crate::shader::ShaderVariant`）：
// - `instanced`：`group(2)` 改为 `array<InstanceData>` storage 绑定，model 矩阵从 instance buffer 取。
//   与 `skin` 互斥（实例化路径不做蒙皮）。
// - `skin`：`skin_matrix()` 从运行时分支变为编译期分支。
import super::camera::Camera;
import super::pbr_common::{ClusterUniform, LightStorage, MaterialUniform, cluster_index_from_screen, material_has_texture, shade_light};
import constants::{MAX_JOINTS, MAX_LIGHTS, TOTAL_CLUSTERS};

struct Object {
    model: mat4x4<f32>,
    normal: mat4x4<f32>,
    skin: vec4<u32>,
    joints: array<mat4x4<f32>, MAX_JOINTS>,
};

@if(instanced)
struct InstanceData {
    model: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<uniform> lights: LightStorage;
@group(0) @binding(2) var<uniform> cluster: ClusterUniform;
@group(0) @binding(3) var<storage, read> cluster_bitmasks: array<u32, TOTAL_CLUSTERS>;

@group(1) @binding(0) var<uniform> material: MaterialUniform;
@group(1) @binding(1) var base_color_tex: texture_2d<f32>;
@group(1) @binding(2) var metallic_roughness_tex: texture_2d<f32>;
@group(1) @binding(3) var normal_tex: texture_2d<f32>;
@group(1) @binding(4) var occlusion_tex: texture_2d<f32>;
@group(1) @binding(5) var emissive_tex: texture_2d<f32>;
@group(1) @binding(6) var pbr_sampler: sampler;

// group(2)：非实例化是 Object uniform，实例化是 instance storage。
@if(instanced)
@group(2) @binding(0) var<storage, read> instances: array<InstanceData>;
@else
@group(2) @binding(0) var<uniform> object: Object;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
    @location(4) joints: vec4<u32>,
    @location(5) weights: vec4<f32>,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
    @location(4) view_z: f32,
};

// 蒙皮矩阵：`skin` 变体下编译期展开，否则直接返回单位矩阵（蒙皮网格之外的绝大多数物件）。
@if(skin)
fn skin_matrix(input: VertexInput) -> mat4x4<f32> {
    return object.joints[input.joints.x] * input.weights.x
         + object.joints[input.joints.y] * input.weights.y
         + object.joints[input.joints.z] * input.weights.z
         + object.joints[input.joints.w] * input.weights.w;
}
@else
fn skin_matrix(_input: VertexInput) -> mat4x4<f32> {
    return mat4x4<f32>(
        vec4<f32>(1.0, 0.0, 0.0, 0.0),
        vec4<f32>(0.0, 1.0, 0.0, 0.0),
        vec4<f32>(0.0, 0.0, 1.0, 0.0),
        vec4<f32>(0.0, 0.0, 0.0, 1.0),
    );
}

// 从 model 矩阵提取旋转部分作为 normal matrix（实例化路径没有 Object.normal）。
@if(instanced)
fn normal_matrix_from_model(model: mat4x4<f32>) -> mat3x3<f32> {
    return mat3x3<f32>(model[0].xyz, model[1].xyz, model[2].xyz);
}

// `instance_index` 在两个变体里都声明：非实例化绘制时 instance count = 1，索引恒为 0。
@vertex
fn vs_main(input: VertexInput, @builtin(instance_index) instance_idx: u32) -> VertexOutput {
    var output: VertexOutput;

    @if(instanced) {
        let model = instances[instance_idx].model;
        let world_position = model * vec4<f32>(input.position, 1.0);
        output.clip_position = camera.view_projection * world_position;
        output.world_position = world_position.xyz;
        output.normal = normalize(normal_matrix_from_model(model) * input.normal);
        output.tangent = vec4<f32>(
            normalize((model * vec4<f32>(input.tangent.xyz, 0.0)).xyz),
            input.tangent.w,
        );
        let to_camera = world_position.xyz - camera.camera_position.xyz;
        output.view_z = length(to_camera);
    }
    @else {
        let skin = skin_matrix(input);
        let model = object.model * skin;
        let world_position = model * vec4<f32>(input.position, 1.0);
        output.clip_position = camera.view_projection * world_position;
        output.world_position = world_position.xyz;
        output.normal = normalize((object.normal * skin * vec4<f32>(input.normal, 0.0)).xyz);
        output.tangent = vec4<f32>(
            normalize((model * vec4<f32>(input.tangent.xyz, 0.0)).xyz),
            input.tangent.w,
        );
        // 用相机到顶点的距离作为 cluster slice 输入
        let to_camera = world_position.xyz - camera.camera_position.xyz;
        output.view_z = length(to_camera);
    }

    output.uv = input.uv;
    return output;
}

fn sample_base_color(uv: vec2<f32>) -> vec4<f32> {
    let factor = material.base_color_factor;
    if (material_has_texture(material, 0u)) {
        return textureSample(base_color_tex, pbr_sampler, uv) * factor;
    }
    return factor;
}

fn sample_metallic_roughness(uv: vec2<f32>) -> vec2<f32> {
    let metallic_factor = material.metallic_roughness_normal_occlusion.x;
    let roughness_factor = material.metallic_roughness_normal_occlusion.y;
    if (material_has_texture(material, 1u)) {
        let tex = textureSample(metallic_roughness_tex, pbr_sampler, uv);
        // GLTF: B = metallic, G = roughness
        return vec2<f32>(tex.b * metallic_factor, tex.g * roughness_factor);
    }
    return vec2<f32>(metallic_factor, roughness_factor);
}

fn sample_occlusion(uv: vec2<f32>) -> f32 {
    let strength = material.metallic_roughness_normal_occlusion.w;
    if (material_has_texture(material, 3u)) {
        let occ = textureSample(occlusion_tex, pbr_sampler, uv).r;
        return mix(1.0, occ, strength);
    }
    return 1.0;
}

fn sample_emissive(uv: vec2<f32>) -> vec3<f32> {
    let factor = material.emissive_alpha_cutoff.rgb;
    if (material_has_texture(material, 4u)) {
        return textureSample(emissive_tex, pbr_sampler, uv).rgb * factor;
    }
    return factor;
}

fn compute_normal(input: VertexOutput) -> vec3<f32> {
    let n = normalize(input.normal);
    if (!material_has_texture(material, 2u)) {
        return n;
    }
    let raw_t = input.tangent.xyz;
    let orthogonal_t = raw_t - n * dot(n, raw_t);
    var t = vec3<f32>(1.0, 0.0, 0.0);
    if (dot(orthogonal_t, orthogonal_t) > 1e-6) {
        t = normalize(orthogonal_t);
    } else if (abs(n.y) < 0.999) {
        t = normalize(cross(vec3<f32>(0.0, 1.0, 0.0), n));
    } else {
        t = normalize(cross(vec3<f32>(1.0, 0.0, 0.0), n));
    }
    let b = normalize(cross(n, t) * input.tangent.w);
    let sampled = textureSample(normal_tex, pbr_sampler, input.uv).xyz * 2.0 - vec3<f32>(1.0);
    let scale = material.metallic_roughness_normal_occlusion.z;
    let scaled = vec3<f32>(sampled.xy * scale, sampled.z);
    let tbn = mat3x3<f32>(t, b, n);
    return normalize(tbn * scaled);
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    let base = sample_base_color(input.uv);
    let alpha_mode = material.flags.y;
    let alpha_cutoff = material.emissive_alpha_cutoff.w;
    if (alpha_mode == 1u && base.a < alpha_cutoff) {
        discard;
    }

    let mr = sample_metallic_roughness(input.uv);
    let metallic = mr.x;
    let roughness = clamp(mr.y, 0.04, 1.0);
    let occlusion = sample_occlusion(input.uv);
    let emissive = sample_emissive(input.uv);

    let n = compute_normal(input);
    let v = normalize(camera.camera_position.xyz - input.world_position);
    let f0 = mix(vec3<f32>(0.04), base.rgb, metallic);

    let cluster_index = cluster_index_from_screen(input.clip_position.xy, input.view_z, cluster);
    let bitmask = cluster_bitmasks[min(cluster_index, TOTAL_CLUSTERS - 1u)];
    let count = min(lights.count.x, MAX_LIGHTS);

    var color = vec3<f32>(0.0);
    for (var i: u32 = 0u; i < count; i = i + 1u) {
        if ((bitmask & (1u << i)) == 0u) {
            continue;
        }
        color = color + shade_light(
            lights.lights[i],
            input.world_position,
            n,
            v,
            base.rgb,
            metallic,
            roughness,
            f0,
        );
    }

    color = color + lights.ambient.rgb * base.rgb * occlusion;
    color = color + emissive;

    let out_alpha = select(1.0, base.a, alpha_mode == 2u);
    return vec4<f32>(color, out_alpha);
}
