use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::{
    ColorSpace, FilterMode, Material, MaterialLibrary, Texture, TextureFormat, Vertex, WrapMode,
};

/// GPU uniform 中关节矩阵的上限。当前设为 32 以减小 ObjectUniform 体积（~2 KB）。
/// 若后续需要支持更多骨骼，可增大此值或改用独立的 storage buffer。
pub const MAX_JOINTS: usize = 32;

/// 顶点字段类型 → [`wgpu::VertexFormat`] 的编译期映射。
///
/// 顶点结构体新增/修改字段时，字段类型必须在这里有实现，否则**编译失败**——这让
/// `layout()` 的 format 列不会和结构体字段类型悄悄脱节（例如把 `normal` 改成 `[f32; 4]`
/// 却仍按 `Float32x3` 读取）。
pub trait VertexFormatOf {
    const FORMAT: wgpu::VertexFormat;
}

impl VertexFormatOf for [f32; 2] {
    const FORMAT: wgpu::VertexFormat = wgpu::VertexFormat::Float32x2;
}
impl VertexFormatOf for [f32; 3] {
    const FORMAT: wgpu::VertexFormat = wgpu::VertexFormat::Float32x3;
}
impl VertexFormatOf for [f32; 4] {
    const FORMAT: wgpu::VertexFormat = wgpu::VertexFormat::Float32x4;
}
impl VertexFormatOf for [u32; 4] {
    const FORMAT: wgpu::VertexFormat = wgpu::VertexFormat::Uint32x4;
}

/// 构造一个顶点属性。`offset` 必须来自 `std::mem::offset_of!`、format 必须来自字段类型，
/// 两者都不许手写——字段换个顺序或换个宽度，layout 自动跟着走。
pub const fn vertex_attribute<T: VertexFormatOf>(
    offset: usize,
    shader_location: u32,
) -> wgpu::VertexAttribute {
    wgpu::VertexAttribute {
        offset: offset as wgpu::BufferAddress,
        shader_location,
        format: T::FORMAT,
    }
}

/// 顶点数据的存储布局。
///
/// 两者对**着色器完全等价**：`@location(N)` 与「哪个 buffer 提供它」无关。差别只在
/// `VertexState.buffers` 与 `set_vertex_buffer` 的槽位安排——所以两种布局必须是两条 pipeline，
/// 但共享同一份着色器模块（布局不是 WESL 编译期 flag）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VertexLayoutKind {
    /// 一个 buffer、stride 80 的 `GpuVertex`（默认）。
    #[default]
    Interleaved,
    /// 每个属性一个 buffer（位置 / 法线 / UV / 切线 / 关节 / 权重）。
    Planar,
}

impl VertexLayoutKind {
    /// 所有布局，供测试与遍历用。
    pub const ALL: [Self; 2] = [Self::Interleaved, Self::Planar];

    /// 管线的 `VertexState.buffers`，同时决定网格绑定要传几个 buffer、各是什么 stride。
    ///
    /// **这是唯一来源**：管线创建与网格上传都必须调它，否则管线里的 buffer 描述会和网格实际
    /// 提供的 buffer 漂移（两者对不上时 wgpu 只会在绘制时报一条难读的校验错误）。
    pub fn layouts(self) -> &'static [wgpu::VertexBufferLayout<'static>] {
        match self {
            Self::Interleaved => &INTERLEAVED_LAYOUTS,
            Self::Planar => &PLANAR_LAYOUTS,
        }
    }
}

/// 交错：一个 buffer，六属性。
static INTERLEAVED_LAYOUTS: [wgpu::VertexBufferLayout<'static>; 1] = [wgpu::VertexBufferLayout {
    array_stride: std::mem::size_of::<GpuVertex>() as wgpu::BufferAddress,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &INTERLEAVED_ATTRIBUTES,
}];

static INTERLEAVED_ATTRIBUTES: [wgpu::VertexAttribute; 6] = [
    vertex_attribute::<[f32; 3]>(std::mem::offset_of!(GpuVertex, position), 0),
    vertex_attribute::<[f32; 3]>(std::mem::offset_of!(GpuVertex, normal), 1),
    vertex_attribute::<[f32; 2]>(std::mem::offset_of!(GpuVertex, uv), 2),
    vertex_attribute::<[f32; 4]>(std::mem::offset_of!(GpuVertex, tangent), 3),
    vertex_attribute::<[u32; 4]>(std::mem::offset_of!(GpuVertex, joints), 4),
    vertex_attribute::<[f32; 4]>(std::mem::offset_of!(GpuVertex, weights), 5),
];

// 分离：每个属性一个 buffer、一个属性、offset 0。属性表得各自成静态常量，
// `VertexBufferLayout` 借的是切片，不能指向临时值。
static PLANAR_POSITION: [wgpu::VertexAttribute; 1] = [vertex_attribute::<[f32; 3]>(0, 0)];
static PLANAR_NORMAL: [wgpu::VertexAttribute; 1] = [vertex_attribute::<[f32; 3]>(0, 1)];
static PLANAR_UV: [wgpu::VertexAttribute; 1] = [vertex_attribute::<[f32; 2]>(0, 2)];
static PLANAR_TANGENT: [wgpu::VertexAttribute; 1] = [vertex_attribute::<[f32; 4]>(0, 3)];
static PLANAR_JOINTS: [wgpu::VertexAttribute; 1] = [vertex_attribute::<[u32; 4]>(0, 4)];
static PLANAR_WEIGHTS: [wgpu::VertexAttribute; 1] = [vertex_attribute::<[f32; 4]>(0, 5)];

/// 分离：每个属性一条 buffer（stride = 该属性字节数）。
static PLANAR_LAYOUTS: [wgpu::VertexBufferLayout<'static>; 6] = [
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<[f32; 3]>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &PLANAR_POSITION,
    },
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<[f32; 3]>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &PLANAR_NORMAL,
    },
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<[f32; 2]>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &PLANAR_UV,
    },
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<[f32; 4]>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &PLANAR_TANGENT,
    },
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<[u32; 4]>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &PLANAR_JOINTS,
    },
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<[f32; 4]>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &PLANAR_WEIGHTS,
    },
];

/// 一个网格的 GPU 顶点绑定：`buffers` 与 `layouts` 一一对应（交错 1 条、分离 6 条）。
pub struct MeshVertexBinding {
    pub buffers: Vec<wgpu::Buffer>,
    pub layouts: &'static [wgpu::VertexBufferLayout<'static>],
}

impl MeshVertexBinding {
    /// 逐槽位绑定。绘制前调用。
    pub fn bind<'pass>(&'pass self, pass: &mut wgpu::RenderPass<'pass>) {
        for (slot, buffer) in self.buffers.iter().enumerate() {
            pass.set_vertex_buffer(slot as u32, buffer.slice(..));
        }
    }
}

/// 共享给 forward+、deferred+ 与 shadow pass 的 GPU 顶点格式。
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct GpuVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub tangent: [f32; 4],
    pub joints: [u32; 4],
    pub weights: [f32; 4],
}

impl GpuVertex {
    /// 单缓冲、六属性、`step_mode: Vertex`。
    ///
    /// offset 由 `offset_of!` 给出、format 由字段类型给出，因此这个布局**总是**跟结构体一致；
    /// `gpu_vertex_layout_is_packed` 再保证「结构体里的每个字节都被某个属性覆盖」。
    /// 交错布局的那一条 buffer 描述（属性表与 [`VertexLayoutKind::Interleaved`] 共用同一份）。
    pub fn layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<GpuVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &INTERLEAVED_ATTRIBUTES,
        }
    }
}

impl From<Vertex> for GpuVertex {
    fn from(vertex: Vertex) -> Self {
        Self::from(&vertex)
    }
}

impl From<&Vertex> for GpuVertex {
    fn from(vertex: &Vertex) -> Self {
        Self {
            position: [vertex.position.x, vertex.position.y, vertex.position.z],
            normal: [vertex.normal.x, vertex.normal.y, vertex.normal.z],
            uv: [vertex.uv.x, vertex.uv.y],
            tangent: vertex.tangent,
            joints: vertex.joints,
            weights: vertex.weights,
        }
    }
}

/// 把分平面顶点数据上传成 `MeshVertexBinding`。
///
/// - `Planar`：六个平面各一次原始字节拷贝（**零重排**）。
/// - `Interleaved`：先把平面组装成 `GpuVertex` 数组再上传（一次性合并）。
pub fn upload_mesh_vertices(
    device: &wgpu::Device,
    vertices: &crate::MeshVertices,
    layout: VertexLayoutKind,
) -> MeshVertexBinding {
    debug_assert!(
        vertices.is_consistent(),
        "mesh vertex planes have inconsistent lengths"
    );

    fn buffer(device: &wgpu::Device, label: &str, bytes: &[u8]) -> wgpu::Buffer {
        // 空缓冲在 wgpu 里非法；空网格本来也不该被绘制，这里兜个 4 字节。
        let contents: &[u8] = if bytes.is_empty() { &[0u8; 4] } else { bytes };
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        })
    }

    let buffers = match layout {
        VertexLayoutKind::Planar => vec![
            buffer(device, "mesh positions", bytemuck::cast_slice(&vertices.positions)),
            buffer(device, "mesh normals", bytemuck::cast_slice(&vertices.normals)),
            buffer(device, "mesh uvs", bytemuck::cast_slice(&vertices.uvs)),
            buffer(device, "mesh tangents", bytemuck::cast_slice(&vertices.tangents)),
            buffer(device, "mesh joints", bytemuck::cast_slice(&vertices.joints)),
            buffer(device, "mesh weights", bytemuck::cast_slice(&vertices.weights)),
        ],
        VertexLayoutKind::Interleaved => {
            let assembled: Vec<GpuVertex> = vertices.iter().map(GpuVertex::from).collect();
            vec![buffer(
                device,
                "mesh interleaved vertices",
                bytemuck::cast_slice(&assembled),
            )]
        }
    };

    MeshVertexBinding {
        buffers,
        layouts: layout.layouts(),
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct CameraUniform {
    pub view_projection: [[f32; 4]; 4],
    pub inverse_view_projection: [[f32; 4]; 4],
    pub camera_position: [f32; 4],
}

impl CameraUniform {
    pub fn new(view_projection: [[f32; 4]; 4], camera_position: [f32; 3]) -> Self {
        Self {
            view_projection,
            inverse_view_projection: invert_4x4(view_projection).unwrap_or(identity_matrix()),
            camera_position: [
                camera_position[0],
                camera_position[1],
                camera_position[2],
                1.0,
            ],
        }
    }

    pub fn placeholder() -> Self {
        Self::new(identity_matrix(), [0.0, 0.0, 1.0])
    }
}

/// 与 [pbr_common.wgsl](file:///Users/qianqians/Documents/geese/crates/render/shaders/pbr_common.wgsl)
/// 中 `MaterialUniform` 严格对齐：4 × vec4 = 64 字节。
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct MaterialUniform {
    pub base_color_factor: [f32; 4],
    /// rgb = emissive_factor，a = alpha_cutoff
    pub emissive_alpha_cutoff: [f32; 4],
    /// x = metallic, y = roughness, z = normal_scale, w = occlusion_strength
    pub metallic_roughness_normal_occlusion: [f32; 4],
    /// x = texture_flags（bit0..4 = base_color/mr/normal/occlusion/emissive）
    /// y = alpha_mode（0 Opaque / 1 Mask / 2 Blend）
    pub flags: [u32; 4],
}

pub const TEX_BIT_BASE_COLOR: u32 = 1 << 0;
pub const TEX_BIT_METALLIC_ROUGHNESS: u32 = 1 << 1;
pub const TEX_BIT_NORMAL: u32 = 1 << 2;
pub const TEX_BIT_OCCLUSION: u32 = 1 << 3;
pub const TEX_BIT_EMISSIVE: u32 = 1 << 4;

impl MaterialUniform {
    pub fn from_material(material: &Material, has_tangent_uv: bool) -> Self {
        let mut texture_flags = 0u32;
        if material.base_color_texture.is_some() {
            texture_flags |= TEX_BIT_BASE_COLOR;
        }
        if material.metallic_roughness_texture.is_some() {
            texture_flags |= TEX_BIT_METALLIC_ROUGHNESS;
        }
        if material.normal_texture.is_some() && has_tangent_uv {
            texture_flags |= TEX_BIT_NORMAL;
        }
        if material.occlusion_texture.is_some() {
            texture_flags |= TEX_BIT_OCCLUSION;
        }
        if material.emissive_texture.is_some() {
            texture_flags |= TEX_BIT_EMISSIVE;
        }

        let alpha_mode = match material.alpha_mode {
            crate::AlphaMode::Opaque => 0u32,
            crate::AlphaMode::Mask => 1u32,
            crate::AlphaMode::Blend => 2u32,
        };

        Self {
            base_color_factor: material.base_color_factor,
            emissive_alpha_cutoff: [
                material.emissive_factor[0],
                material.emissive_factor[1],
                material.emissive_factor[2],
                material.alpha_cutoff,
            ],
            metallic_roughness_normal_occlusion: [
                material.metallic_factor,
                material.roughness_factor,
                material.normal_scale,
                material.occlusion_strength,
            ],
            flags: [texture_flags, alpha_mode, 0, 0],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct ObjectUniform {
    pub model: [[f32; 4]; 4],
    pub normal: [[f32; 4]; 4],
    pub skin: [u32; 4],
    pub joints: [[[f32; 4]; 4]; MAX_JOINTS],
}

pub fn joint_uniforms(joints: &[[[f32; 4]; 4]]) -> [[[f32; 4]; 4]; MAX_JOINTS] {
    let mut output = [identity_matrix(); MAX_JOINTS];
    for (index, joint) in joints.iter().take(MAX_JOINTS).enumerate() {
        output[index] = *joint;
    }
    output
}

pub fn identity_matrix() -> [[f32; 4]; 4] {
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// 4×4 矩阵求逆（行主序）。失败时返回 None。
pub fn invert_4x4(m: [[f32; 4]; 4]) -> Option<[[f32; 4]; 4]> {
    let mut a = [0.0f32; 16];
    for r in 0..4 {
        for c in 0..4 {
            a[r * 4 + c] = m[r][c];
        }
    }

    let mut inv = [0.0f32; 16];
    inv[0] = a[5] * a[10] * a[15] - a[5] * a[11] * a[14] - a[9] * a[6] * a[15]
        + a[9] * a[7] * a[14]
        + a[13] * a[6] * a[11]
        - a[13] * a[7] * a[10];
    inv[4] = -a[4] * a[10] * a[15] + a[4] * a[11] * a[14] + a[8] * a[6] * a[15]
        - a[8] * a[7] * a[14]
        - a[12] * a[6] * a[11]
        + a[12] * a[7] * a[10];
    inv[8] = a[4] * a[9] * a[15] - a[4] * a[11] * a[13] - a[8] * a[5] * a[15]
        + a[8] * a[7] * a[13]
        + a[12] * a[5] * a[11]
        - a[12] * a[7] * a[9];
    inv[12] = -a[4] * a[9] * a[14] + a[4] * a[10] * a[13] + a[8] * a[5] * a[14]
        - a[8] * a[6] * a[13]
        - a[12] * a[5] * a[10]
        + a[12] * a[6] * a[9];
    inv[1] = -a[1] * a[10] * a[15] + a[1] * a[11] * a[14] + a[9] * a[2] * a[15]
        - a[9] * a[3] * a[14]
        - a[13] * a[2] * a[11]
        + a[13] * a[3] * a[10];
    inv[5] = a[0] * a[10] * a[15] - a[0] * a[11] * a[14] - a[8] * a[2] * a[15]
        + a[8] * a[3] * a[14]
        + a[12] * a[2] * a[11]
        - a[12] * a[3] * a[10];
    inv[9] = -a[0] * a[9] * a[15] + a[0] * a[11] * a[13] + a[8] * a[1] * a[15]
        - a[8] * a[3] * a[13]
        - a[12] * a[1] * a[11]
        + a[12] * a[3] * a[9];
    inv[13] = a[0] * a[9] * a[14] - a[0] * a[10] * a[13] - a[8] * a[1] * a[14]
        + a[8] * a[2] * a[13]
        + a[12] * a[1] * a[10]
        - a[12] * a[2] * a[9];
    inv[2] = a[1] * a[6] * a[15] - a[1] * a[7] * a[14] - a[5] * a[2] * a[15]
        + a[5] * a[3] * a[14]
        + a[13] * a[2] * a[7]
        - a[13] * a[3] * a[6];
    inv[6] = -a[0] * a[6] * a[15] + a[0] * a[7] * a[14] + a[4] * a[2] * a[15]
        - a[4] * a[3] * a[14]
        - a[12] * a[2] * a[7]
        + a[12] * a[3] * a[6];
    inv[10] = a[0] * a[5] * a[15] - a[0] * a[7] * a[13] - a[4] * a[1] * a[15]
        + a[4] * a[3] * a[13]
        + a[12] * a[1] * a[7]
        - a[12] * a[3] * a[5];
    inv[14] = -a[0] * a[5] * a[14] + a[0] * a[6] * a[13] + a[4] * a[1] * a[14]
        - a[4] * a[2] * a[13]
        - a[12] * a[1] * a[6]
        + a[12] * a[2] * a[5];
    inv[3] = -a[1] * a[6] * a[11] + a[1] * a[7] * a[10] + a[5] * a[2] * a[11]
        - a[5] * a[3] * a[10]
        - a[9] * a[2] * a[7]
        + a[9] * a[3] * a[6];
    inv[7] = a[0] * a[6] * a[11] - a[0] * a[7] * a[10] - a[4] * a[2] * a[11]
        + a[4] * a[3] * a[10]
        + a[8] * a[2] * a[7]
        - a[8] * a[3] * a[6];
    inv[11] = -a[0] * a[5] * a[11] + a[0] * a[7] * a[9] + a[4] * a[1] * a[11]
        - a[4] * a[3] * a[9]
        - a[8] * a[1] * a[7]
        + a[8] * a[3] * a[5];
    inv[15] = a[0] * a[5] * a[10] - a[0] * a[6] * a[9] - a[4] * a[1] * a[10]
        + a[4] * a[2] * a[9]
        + a[8] * a[1] * a[6]
        - a[8] * a[2] * a[5];

    let det = a[0] * inv[0] + a[1] * inv[4] + a[2] * inv[8] + a[3] * inv[12];
    // 使用相对阈值：将行列式与矩阵元素尺度的 4 次方比较
    let max_abs = a.iter().fold(0.0f32, |acc, &v| acc.max(v.abs()));
    // 若矩阵所有元素接近零，必然是奇异矩阵（det 也为零，但阈值会退化为 0）
    if max_abs < f32::EPSILON {
        return None;
    }
    let threshold = 1e-8 * max_abs.powi(4);
    if det.abs() < threshold {
        return None;
    }
    let inv_det = 1.0 / det;
    let mut result = [[0.0f32; 4]; 4];
    for r in 0..4 {
        for c in 0..4 {
            result[r][c] = inv[r * 4 + c] * inv_det;
        }
    }
    Some(result)
}

// -------- GPU 资源缓存 --------

/// 网格缓存键：`(MeshId, 顶点布局, 顶点数, 索引数)`。
///
/// 身份来自 [`crate::MeshId`]（构造时分配的自增 id），不是内存地址，所以
/// 「旧网格释放 → 新网格复用同一地址」不会命中旧条目。两个长度只作冗余的健全性检查。
pub type MeshCacheKey = (u64, u8, u64, u64);

pub fn compute_mesh_key(mesh: &crate::ModelMesh) -> MeshCacheKey {
    (
        mesh.id.0,
        match mesh.vertex_layout {
            VertexLayoutKind::Interleaved => 0,
            VertexLayoutKind::Planar => 1,
        },
        mesh.vertices.len() as u64,
        mesh.indices.len() as u64,
    )
}

pub struct CachedTexture {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub sampler: wgpu::Sampler,
}

pub struct CachedMesh {
    /// 顶点绑定（交错 1 条 buffer / 分离 6 条）。
    pub binding: MeshVertexBinding,
    pub index_buffer: wgpu::Buffer,
}

pub struct CachedEntityResources {
    pub material_buffer: wgpu::Buffer,
    pub object_buffer: wgpu::Buffer,
    pub material_bind_group: wgpu::BindGroup,
    pub object_bind_group: wgpu::BindGroup,
    /// 记录用于构建 material bind group 的纹理 handle，用于检测是否需要重建
    pub(crate) tex_handles: [Option<usize>; 5],
    pub(crate) has_tangent_uv: bool,
}

/// GPU 资源缓存，避免每帧重建 buffer 和重新上传纹理。
pub struct GpuResourceCache {
    pub mesh_buffers: HashMap<MeshCacheKey, CachedMesh>,
    pub textures: HashMap<usize, CachedTexture>,
    pub entity_resources: HashMap<String, CachedEntityResources>,
}

impl GpuResourceCache {
    pub fn new() -> Self {
        Self {
            mesh_buffers: HashMap::new(),
            textures: HashMap::new(),
            entity_resources: HashMap::new(),
        }
    }

    /// 丢弃全部缓存条目。
    ///
    /// 缓存的键是 CPU 侧资源地址/句柄（`MeshCacheKey` 为顶点/索引指针 + 长度，
    /// `textures` 为材质纹理句柄，`entity_resources` 为实体 id），而缓存只插不淘汰。
    /// 调用方若整体重建场景（旧网格释放、句柄从 0 重新分配），新资源可能落进旧键里
    /// 而绑定到过期 GPU 缓冲，因此必须在重建前清空。
    pub fn clear(&mut self) {
        self.mesh_buffers.clear();
        self.textures.clear();
        self.entity_resources.clear();
    }
}

impl Default for GpuResourceCache {
    fn default() -> Self {
        Self::new()
    }
}

// -------- Render command (轻量级，引用缓存中的 GPU 资源) --------

/// GPU 实例化数据 — 每个实例 64 字节（一个 4×4 model 矩阵），与 WGSL `InstanceData` 对齐。
///
/// 存储在 storage buffer 中供 instanced draw 使用。实例化现在是运行期着色器变体
/// （[`crate::shader::ShaderVariant::instanced`]），不再是编译期 feature。
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct InstanceData {
    /// World-space model 矩阵（行主序）
    pub model: [[f32; 4]; 4],
}

impl InstanceData {
    /// 从 ObjectUniform 的 model 矩阵构建。
    pub fn from_object_uniform(uniform: &ObjectUniform) -> Self {
        Self {
            model: uniform.model,
        }
    }
}

/// 单条已 prepare 的绘制命令。GPU 资源（buffer / 纹理）保存在 `GpuResourceCache` 中，
/// 此处仅保存查找键和每帧重建的 bind group。
pub struct WgpuRenderCommand {
    pub entity_id: String,
    pub mesh_key: MeshCacheKey,
    pub index_count: u32,
    pub material_bind_group: wgpu::BindGroup,
    pub object_bind_group: wgpu::BindGroup,
    /// Per-instance model 矩阵（首实例），供 instanced draw 或常规 draw 使用。
    pub model_matrix: [[f32; 4]; 4],
    /// 实例数量：1 = 常规绘制，>1 = 使用 instanced 变体。
    pub instance_count: u32,
    /// 所有实例的 model 矩阵（仅当 instance_count > 1 时填充多个元素）。
    pub instance_models: Vec<[[f32; 4]; 4]>,
    /// 本命令使用的着色器变体（`build_command` 按蒙皮决定，实例化归并时改写）。
    pub variant: crate::shader::ShaderVariant,
    /// 网格的顶点存储布局（决定用哪条 pipeline）。
    pub vertex_layout: VertexLayoutKind,
}

pub struct WgpuRenderQueue {
    pub commands: Vec<WgpuRenderCommand>,
}

impl Default for WgpuRenderQueue {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
        }
    }
}

/// 创建 RGBA8 纹理并立即上传像素数据。
pub fn create_rgba_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> wgpu::Texture {
    device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        pixels,
    )
}

pub fn upload_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &Texture,
) -> wgpu::Texture {
    // 色彩空间决定上传格式：sRGB 纹理必须用 `Rgba8UnormSrgb`，否则采样时不会做线性化。
    let format = match texture.color_space {
        ColorSpace::Srgb => wgpu::TextureFormat::Rgba8UnormSrgb,
        ColorSpace::Linear => wgpu::TextureFormat::Rgba8Unorm,
    };
    let mip_level_count = 1 + texture.mips.len() as u32;

    // LayerMajor 顺序：单层的 mip0, mip1, ... 依次拼接。
    let mut data = to_rgba8(texture.format, &texture.pixels);
    for mip in &texture.mips {
        data.extend_from_slice(&to_rgba8(texture.format, &mip.pixels));
    }

    device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: texture.name.as_deref().or(Some("scene texture")),
            size: wgpu::Extent3d {
                width: texture.width,
                height: texture.height,
                depth_or_array_layers: 1,
            },
            mip_level_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        &data,
    )
}

fn to_rgba8(format: TextureFormat, pixels: &[u8]) -> Vec<u8> {
    match format {
        TextureFormat::R8 => pixels.iter().flat_map(|r| [*r, *r, *r, 255]).collect(),
        TextureFormat::R8G8 => pixels
            .chunks_exact(2)
            .flat_map(|px| [px[0], px[1], 0, 255])
            .collect(),
        TextureFormat::R8G8B8 => pixels
            .chunks_exact(3)
            .flat_map(|px| [px[0], px[1], px[2], 255])
            .collect(),
        TextureFormat::R8G8B8A8 => pixels.to_vec(),
        _ => {
            log::error!("Unsupported texture format: {format:?}");
            Vec::new()
        }
    }
}

pub fn create_sampler(device: &wgpu::Device, texture: &Texture) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: texture.name.as_deref(),
        address_mode_u: convert_wrap_mode(texture.sampler.wrap_s),
        address_mode_v: convert_wrap_mode(texture.sampler.wrap_t),
        address_mode_w: wgpu::AddressMode::Repeat,
        mag_filter: convert_filter_mode(texture.sampler.mag_filter),
        min_filter: convert_filter_mode(texture.sampler.min_filter),
        mipmap_filter: convert_filter_mode(texture.sampler.min_filter),
        ..Default::default()
    })
}

pub fn convert_filter_mode(mode: FilterMode) -> wgpu::FilterMode {
    match mode {
        FilterMode::Nearest
        | FilterMode::NearestMipmapNearest
        | FilterMode::NearestMipmapLinear => wgpu::FilterMode::Nearest,
        FilterMode::Linear | FilterMode::LinearMipmapNearest | FilterMode::LinearMipmapLinear => {
            wgpu::FilterMode::Linear
        }
    }
}

pub fn convert_wrap_mode(mode: WrapMode) -> wgpu::AddressMode {
    match mode {
        WrapMode::ClampToEdge => wgpu::AddressMode::ClampToEdge,
        WrapMode::Repeat => wgpu::AddressMode::Repeat,
        WrapMode::MirroredRepeat => wgpu::AddressMode::MirrorRepeat,
    }
}

/// 默认 PBR 占位贴图集合，避免每个材质重复创建。
pub struct DefaultTextures {
    pub white: wgpu::Texture,
    pub white_view: wgpu::TextureView,
    pub metallic_roughness: wgpu::Texture,
    pub metallic_roughness_view: wgpu::TextureView,
    pub normal: wgpu::Texture,
    pub normal_view: wgpu::TextureView,
    pub occlusion: wgpu::Texture,
    pub occlusion_view: wgpu::TextureView,
    pub black: wgpu::Texture,
    pub black_view: wgpu::TextureView,
    pub sampler: wgpu::Sampler,
}

impl DefaultTextures {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let white = create_rgba_texture(device, queue, "default white", 1, 1, &[255, 255, 255, 255]);
        let metallic_roughness =
            // GLTF: B = metallic, G = roughness。默认 metallic=0、roughness=1
            create_rgba_texture(device, queue, "default mr", 1, 1, &[0, 255, 0, 255]);
        let normal = create_rgba_texture(device, queue, "default normal", 1, 1, &[128, 128, 255, 255]);
        let occlusion = create_rgba_texture(device, queue, "default occlusion", 1, 1, &[255, 255, 255, 255]);
        let black = create_rgba_texture(device, queue, "default black", 1, 1, &[0, 0, 0, 255]);

        let view_desc = wgpu::TextureViewDescriptor::default();
        let white_view = white.create_view(&view_desc);
        let metallic_roughness_view = metallic_roughness.create_view(&view_desc);
        let normal_view = normal.create_view(&view_desc);
        let occlusion_view = occlusion.create_view(&view_desc);
        let black_view = black.create_view(&view_desc);

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("default pbr sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Self {
            white,
            white_view,
            metallic_roughness,
            metallic_roughness_view,
            normal,
            normal_view,
            occlusion,
            occlusion_view,
            black,
            black_view,
            sampler,
        }
    }
}

/// 解析单个 PBR 槽位：若 Material 携带 handle 则上传贴图并返回新 view;否则返回 None。
pub struct UploadedTexture {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
}

pub fn maybe_upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    materials: &MaterialLibrary,
    handle: Option<crate::TextureHandle>,
) -> Option<UploadedTexture> {
    let texture = materials.texture(handle?)?;
    let uploaded = upload_texture(device, queue, texture);
    let view = uploaded.create_view(&wgpu::TextureViewDescriptor::default());
    Some(UploadedTexture {
        texture: uploaded,
        view,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AlphaMode, Material, TextureHandle};

    /// 顶点布局必须与结构体严丝合缝：属性按偏移排序后首尾相接，总长等于 stride。
    ///
    /// 这挡住的是「给 `GpuVertex` 加了一个字段，却忘了在 `layout()` 里加对应属性」——
    /// 那种情况下 stride 变大、最后一个属性覆盖不到尾部，测试立刻失败，而不是让 GPU
    /// 读到错位数据或悄悄丢字段。
    #[test]
    fn gpu_vertex_layout_is_packed() {
        let layout = GpuVertex::layout();
        assert_eq!(
            layout.array_stride,
            std::mem::size_of::<GpuVertex>() as u64,
            "stride 必须等于结构体大小"
        );

        let mut attributes: Vec<wgpu::VertexAttribute> = layout.attributes.to_vec();
        attributes.sort_by_key(|attribute| attribute.offset);

        let mut cursor = 0u64;
        for attribute in &attributes {
            assert_eq!(
                attribute.offset, cursor,
                "@location({}) 与前一个属性之间有空隙或重叠：结构体字段变了，layout 没跟着变",
                attribute.shader_location
            );
            cursor += attribute.format.size();
        }
        assert_eq!(
            cursor, layout.array_stride,
            "布局没有覆盖整个 stride：新增了顶点字段却没加对应属性？"
        );
    }

    /// 两种布局必须暴露**同一组** `(location, format)`。
    ///
    /// 这是「同一份着色器服务两种布局」的前提：布局只改变属性放在几条 buffer、stride 多少，
    /// 不改变属性集合与类型。否则同一条 pipeline 的着色器在两种布局下会读到不同类型。
    #[test]
    fn both_layouts_expose_the_same_attributes() {
        use std::collections::BTreeMap;

        fn attributes(
            kind: VertexLayoutKind,
        ) -> (
            BTreeMap<u32, wgpu::VertexFormat>,
            Vec<(u64, u64)>, // (stride, 属性数)
        ) {
            let mut map = BTreeMap::new();
            let mut shape = Vec::new();
            for layout in kind.layouts() {
                shape.push((layout.array_stride, layout.attributes.len() as u64));
                for attribute in layout.attributes {
                    if kind == VertexLayoutKind::Planar {
                        assert_eq!(
                            attribute.offset, 0,
                            "分离布局里每条 buffer 只有一个属性、offset 必须是 0"
                        );
                    }
                    map.insert(attribute.shader_location, attribute.format);
                }
            }
            (map, shape)
        }

        let (interleaved, interleaved_shape) = attributes(VertexLayoutKind::Interleaved);
        let (planar, planar_shape) = attributes(VertexLayoutKind::Planar);

        assert_eq!(
            interleaved, planar,
            "两种布局的属性集合/类型必须完全一致"
        );
        assert_eq!(interleaved_shape.len(), 1, "交错布局只有一条 buffer");
        assert_eq!(planar_shape.len(), 6, "分离布局每个属性一条 buffer");

        // 分离布局的 stride 必须等于该属性的字节数（否则就是有 padding 的交错，名不副实）
        let expected = [
            std::mem::size_of::<[f32; 3]>(),
            std::mem::size_of::<[f32; 3]>(),
            std::mem::size_of::<[f32; 2]>(),
            std::mem::size_of::<[f32; 4]>(),
            std::mem::size_of::<[u32; 4]>(),
            std::mem::size_of::<[f32; 4]>(),
        ];
        for (i, (stride, count)) in planar_shape.iter().enumerate() {
            assert_eq!(*count, 1);
            assert_eq!(*stride, expected[i] as u64, "planar buffer #{i} stride");
        }
    }

    #[test]
    fn material_uniform_is_64_bytes() {
        assert_eq!(std::mem::size_of::<MaterialUniform>(), 64);
    }

    #[test]
    fn camera_uniform_is_144_bytes() {
        assert_eq!(std::mem::size_of::<CameraUniform>(), 64 * 2 + 16);
    }

    #[test]
    fn material_flags_bits_set_when_textures_present() {
        let mut m = Material::default();
        m.base_color_texture = Some(TextureHandle(0));
        m.metallic_roughness_texture = Some(TextureHandle(1));
        m.normal_texture = Some(TextureHandle(2));
        m.occlusion_texture = Some(TextureHandle(3));
        m.emissive_texture = Some(TextureHandle(4));
        m.alpha_mode = AlphaMode::Mask;
        m.alpha_cutoff = 0.6;

        let u = MaterialUniform::from_material(&m, true);
        assert_eq!(u.flags[0] & TEX_BIT_BASE_COLOR, TEX_BIT_BASE_COLOR);
        assert_eq!(
            u.flags[0] & TEX_BIT_METALLIC_ROUGHNESS,
            TEX_BIT_METALLIC_ROUGHNESS
        );
        assert_eq!(u.flags[0] & TEX_BIT_NORMAL, TEX_BIT_NORMAL);
        assert_eq!(u.flags[0] & TEX_BIT_OCCLUSION, TEX_BIT_OCCLUSION);
        assert_eq!(u.flags[0] & TEX_BIT_EMISSIVE, TEX_BIT_EMISSIVE);
        assert_eq!(u.flags[1], 1); // Mask
        assert!((u.emissive_alpha_cutoff[3] - 0.6).abs() < 1e-5);
    }

    #[test]
    fn material_normal_bit_requires_tangent_uv() {
        let mut m = Material::default();
        m.normal_texture = Some(TextureHandle(0));
        let u_with = MaterialUniform::from_material(&m, true);
        let u_without = MaterialUniform::from_material(&m, false);
        assert_eq!(u_with.flags[0] & TEX_BIT_NORMAL, TEX_BIT_NORMAL);
        assert_eq!(u_without.flags[0] & TEX_BIT_NORMAL, 0);
    }

    #[test]
    fn alpha_mode_mapping() {
        let mut m = Material::default();
        m.alpha_mode = AlphaMode::Opaque;
        assert_eq!(MaterialUniform::from_material(&m, true).flags[1], 0);
        m.alpha_mode = AlphaMode::Mask;
        assert_eq!(MaterialUniform::from_material(&m, true).flags[1], 1);
        m.alpha_mode = AlphaMode::Blend;
        assert_eq!(MaterialUniform::from_material(&m, true).flags[1], 2);
    }

    #[test]
    fn invert_identity_is_identity() {
        let i = identity_matrix();
        let inv = invert_4x4(i).unwrap();
        for r in 0..4 {
            for c in 0..4 {
                assert!((inv[r][c] - i[r][c]).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn invert_singular_returns_none() {
        let zero = [[0.0; 4]; 4];
        assert!(invert_4x4(zero).is_none());
    }
}
