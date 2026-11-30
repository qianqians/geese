// ACES filmic tonemap + exposure adjustment full-screen pass.
// Input: HDR color texture (Rgba16Float or Rgba8Unorm)
// Output: LDR color texture (Rgba8Unorm)
import super::fullscreen::{FullscreenVertexOutput, fullscreen_vertex};

struct PostUniformData {
    // x = exposure, y = bloom_threshold, z = bloom_intensity, w = taa_feedback
    params: vec4f,
    // x = taa_jitter_x, y = taa_jitter_y, z = frame_index, w = enabled_mask (u32 bits)
    frame: vec4f,
};

@group(0) @binding(0) var<uniform> u_post: PostUniformData;
@group(0) @binding(1) var t_input: texture_2d<f32>;
@group(0) @binding(2) var s_input: sampler;
@group(0) @binding(3) var t_bloom: texture_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vi: u32) -> FullscreenVertexOutput {
    return fullscreen_vertex(vi);
}

// ACES filmic tonemap (Krzysztof Narkowicz simplified fit)
fn aces_tonemap(x: f32) -> f32 {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    let num = x * (a * x + b);
    let den = x * (c * x + d) + e;
    return clamp(num / den, 0.0, 1.0);
}

fn enabled_mask() -> u32 {
    return bitcast<u32>(u_post.frame.w);
}

@fragment
fn fs_tonemap(in: FullscreenVertexOutput) -> @location(0) vec4f {
    let color = textureSample(t_input, s_input, in.uv).rgb;
    let exposure = u_post.params.x;

    var result = color * exposure;

    // Bloom synthesis (bit 1 = bloom enabled)
    if ((enabled_mask() & 2u) != 0u) {
        let bloom = textureSample(t_bloom, s_input, in.uv).rgb;
        result = result + bloom * u_post.params.z;  // z = bloom_intensity
    }

    // Check if tonemap is enabled (bit 0)
    if ((enabled_mask() & 1u) != 0u) {
        result = vec3f(
            aces_tonemap(result.r),
            aces_tonemap(result.g),
            aces_tonemap(result.b),
        );
    }

    return vec4f(result, 1.0);
}
