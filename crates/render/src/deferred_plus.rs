use std::sync::atomic::{AtomicBool, Ordering};
use wgpu::util::DeviceExt;

use crate::cluster::{ClusterUniform, TOTAL_CLUSTERS};
use crate::common::{
    CameraUniform, DefaultTextures, GpuResourceCache, WgpuRenderQueue,
};
use crate::forward_plus::{
    build_command, material_layout_entries, storage_read_entry, storage_rw_entry, uniform_entry,
};
use crate::light::LightStorage;
use crate::common::VertexLayoutKind;
use crate::shader::{ShaderRoot, ShaderVariant};
use crate::pipeline::{RenderingPath, ScenePipeline, ScenePipelineDescriptor};
use crate::shadow::{CascadeConfig, CsmUniform};
use crate::transient::{TransientBufferDesc, TransientResourcePool, TransientTextureDesc};
use crate::{Light, MaterialLibrary, RenderQueue};

const CLUSTER_BITMASK_SIZE: u64 = (TOTAL_CLUSTERS as u64) * 4;

const GBUFFER_BASE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const GBUFFER_NORMAL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const GBUFFER_EMISSIVE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Deferred+ 渲染管线。
///
/// - geometry pass：把 mesh 写入 3 张 G-Buffer + depth
/// - cluster culling：复用与 Forward+ 相同的 compute shader 写 bitmask
/// - lighting pass：全屏 quad 从 G-Buffer + depth 还原信息并按 cluster 着色
pub struct DeferredPlusPipeline {
    final_color_format: wgpu::TextureFormat,
    depth_format: wgpu::TextureFormat,
    sample_count: u32,
    width: u32,
    height: u32,
    z_near: f32,
    z_far: f32,

    // ---- 帧级 buffer ----
    camera_buffer: wgpu::Buffer,
    lights_buffer: wgpu::Buffer,
    cluster_buffer: wgpu::Buffer,

    // ---- layouts ----
    #[allow(dead_code)]
    geometry_frame_layout: wgpu::BindGroupLayout,
    lighting_frame_layout: wgpu::BindGroupLayout,
    culling_layout: wgpu::BindGroupLayout,
    material_bind_group_layout: wgpu::BindGroupLayout,
    object_bind_group_layout: wgpu::BindGroupLayout,
    gbuffer_bind_group_layout: wgpu::BindGroupLayout,

    // ---- bind groups ----
    geometry_frame_bind_group: wgpu::BindGroup,

    // ---- pipelines ----
    /// 按 `(着色器变体, 顶点布局)` 分派的 G-Buffer 几何 pipeline（base / skin × 交错/分离）
    geometry_pipelines: std::collections::HashMap<(ShaderVariant, VertexLayoutKind), wgpu::RenderPipeline>,
    lighting_pipeline: wgpu::RenderPipeline,
    culling_pipeline: wgpu::ComputePipeline,

    // G-Buffer 与 cluster bitmask 由 render graph 作为临时资源分配/复用。
    gbuffer_sampler: wgpu::Sampler,

    default_textures: DefaultTextures,
    prepared: WgpuRenderQueue,
    cache: GpuResourceCache,
    transient_resources: TransientResourcePool,

    /// 是否已输出过阴影缺失警告
    shadow_warned: bool,

    /// 构造参数与创建时的 shader 代次（着色器热重载时整体重建 pipeline）
    descriptor: ScenePipelineDescriptor,
    shader_generation: u64,
}

/// 构建 deferred+ G-Buffer 几何 pipeline（`skin` 变体只是换一份着色器模块）。
fn build_geometry_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    vertex_buffers: &[wgpu::VertexBufferLayout<'static>],
    targets: &[Option<wgpu::ColorTargetState>],
    descriptor: &ScenePipelineDescriptor,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("deferred+ geometry pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: "vs_main",
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: vertex_buffers,
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            polygon_mode: wgpu::PolygonMode::Fill,
            unclipped_depth: false,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: descriptor.depth_format,
            depth_write_enabled: true,
            depth_compare: wgpu::CompareFunction::Less,
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: descriptor.sample_count,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: "fs_main",
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets,
        }),
        multiview: None,
        cache: None,
    })
}

impl DeferredPlusPipeline {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        descriptor: &ScenePipelineDescriptor,
    ) -> Self {
        debug_assert_eq!(descriptor.rendering_path, RenderingPath::DeferredPlus);

        // ---- shaders（WESL 链接，见 crate::shader）----
        let geometry_shader =
            crate::shader::require_module(device, ShaderRoot::DeferredGeometry, ShaderVariant::NONE);
        let skin_geometry_shader =
            crate::shader::require_module(device, ShaderRoot::DeferredGeometry, ShaderVariant::SKIN);
        let lighting_shader =
            crate::shader::require_module(device, ShaderRoot::DeferredLighting, ShaderVariant::NONE);
        let culling_shader =
            crate::shader::require_module(device, ShaderRoot::ClusterCulling, ShaderVariant::NONE);

        // ---- layouts ----
        let geometry_frame_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("deferred+ geometry frame layout"),
                entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT)],
            });
        let lighting_frame_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("deferred+ lighting frame layout"),
                entries: &[
                    uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT),
                    uniform_entry(1, wgpu::ShaderStages::FRAGMENT),
                    uniform_entry(2, wgpu::ShaderStages::FRAGMENT),
                    storage_read_entry(3, wgpu::ShaderStages::FRAGMENT),
                ],
            });
        let culling_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("deferred+ cluster culling layout"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::COMPUTE),
                uniform_entry(1, wgpu::ShaderStages::COMPUTE),
                storage_rw_entry(2, wgpu::ShaderStages::COMPUTE),
            ],
        });
        let material_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("deferred+ material layout"),
                entries: &material_layout_entries(),
            });
        let object_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("deferred+ object layout"),
                entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT)],
            });
        let gbuffer_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("deferred+ G-Buffer layout"),
                entries: &gbuffer_layout_entries(),
            });

        // ---- pipelines ----
        let geometry_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("deferred+ geometry pipeline layout"),
                bind_group_layouts: &[
                    &geometry_frame_layout,
                    &material_bind_group_layout,
                    &object_bind_group_layout,
                ],
                push_constant_ranges: &[],
            });
        let geometry_targets = [
            Some(wgpu::ColorTargetState {
                format: GBUFFER_BASE_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            }),
            Some(wgpu::ColorTargetState {
                format: GBUFFER_NORMAL_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            }),
            Some(wgpu::ColorTargetState {
                format: GBUFFER_EMISSIVE_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            }),
        ];
        let mut geometry_pipelines = std::collections::HashMap::new();
        for vertex_layout in VertexLayoutKind::ALL {
            for (variant, shader) in [
                (ShaderVariant::NONE, &geometry_shader),
                (ShaderVariant::SKIN, &skin_geometry_shader),
            ] {
                geometry_pipelines.insert(
                    (variant, vertex_layout),
                    build_geometry_pipeline(
                        device,
                        &geometry_pipeline_layout,
                        shader,
                        vertex_layout.layouts(),
                        &geometry_targets,
                        descriptor,
                    ),
                );
            }
        }

        let lighting_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("deferred+ lighting pipeline layout"),
                bind_group_layouts: &[&lighting_frame_layout, &gbuffer_bind_group_layout],
                push_constant_ranges: &[],
            });
        let lighting_targets = [Some(wgpu::ColorTargetState {
            format: descriptor.color_format,
            blend: None,
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let lighting_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("deferred+ lighting pipeline"),
            layout: Some(&lighting_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &lighting_shader,
                entry_point: "vs_main",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &lighting_shader,
                entry_point: "fs_main",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &lighting_targets,
            }),
            multiview: None,
            cache: None,
        });

        let culling_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("deferred+ cluster culling pipeline layout"),
                bind_group_layouts: &[&culling_layout],
                push_constant_ranges: &[],
            });
        let culling_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("deferred+ cluster culling pipeline"),
            layout: Some(&culling_pipeline_layout),
            module: &culling_shader,
            entry_point: "cs_main",
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        // ---- buffers ----
        let camera_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("deferred+ camera buffer"),
            contents: bytemuck::bytes_of(&CameraUniform::placeholder()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let lights_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("deferred+ lights buffer"),
            contents: bytemuck::bytes_of(&LightStorage::empty()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let width = descriptor.width.max(1);
        let height = descriptor.height.max(1);
        let cluster_uniform = ClusterUniform::new(width, height, 0.1, 1000.0, crate::common::identity_matrix());
        let cluster_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("deferred+ cluster buffer"),
            contents: bytemuck::bytes_of(&cluster_uniform),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        // ---- 静态 bind groups ----
        let geometry_frame_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("deferred+ geometry frame bind group"),
            layout: &geometry_frame_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_buffer.as_entire_binding(),
            }],
        });
        // ---- G-Buffer sampler ----
        let gbuffer_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("deferred+ G-Buffer sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let default_textures = DefaultTextures::new(device, queue);

        Self {
            final_color_format: descriptor.color_format,
            depth_format: descriptor.depth_format,
            sample_count: descriptor.sample_count,
            width,
            height,
            z_near: 0.1,
            z_far: 1000.0,
            camera_buffer,
            lights_buffer,
            cluster_buffer,
            geometry_frame_layout,
            lighting_frame_layout,
            culling_layout,
            material_bind_group_layout,
            object_bind_group_layout,
            gbuffer_bind_group_layout,
            geometry_frame_bind_group,
            geometry_pipelines,
            lighting_pipeline,
            culling_pipeline,
            gbuffer_sampler,
            default_textures,
            prepared: WgpuRenderQueue::default(),
            cache: GpuResourceCache::new(),
            transient_resources: TransientResourcePool::new(),
            shadow_warned: false,
            descriptor: *descriptor,
            shader_generation: crate::shader::generation(),
        }
    }

    pub fn final_color_format(&self) -> wgpu::TextureFormat {
        self.final_color_format
    }

    pub fn depth_format(&self) -> wgpu::TextureFormat {
        self.depth_format
    }

    pub fn sample_count(&self) -> u32 {
        self.sample_count
    }

    /// 警告：Deferred+ 管线尚未实现 CSM 阴影。
    /// 请使用 Forward+ 路径获得阴影支持。
    pub fn enable_shadows(&mut self, _device: &wgpu::Device, _config: &CascadeConfig) {
        if !self.shadow_warned {
            log::warn!(
                "DeferredPlusPipeline: CSM shadow mapping is not yet implemented. \
                 Shadows will not appear. Use RenderingPath::ForwardPlus for shadows."
            );
            self.shadow_warned = true;
        }
    }

    /// 桩函数：Deferred+ 尚未实现阴影，请使用 Forward+ 获得 CSM 支持。
    pub fn update_shadows(
        &self,
        _queue: &wgpu::Queue,
        _cascade_vps: &[[[f32; 4]; 4]],
        _csm_uniform: &CsmUniform,
    ) {
        // Deferred+ 尚未实现阴影，请使用 Forward+ 获得 CSM 支持。
    }

    /// 构建本帧的渲染图（cluster culling / geometry 的先后由资源依赖推导）。
    fn build_render_graph<'a>(&'a self) -> crate::graph::CompiledGraph<'a> {
        use crate::graph::RenderGraphBuilder;
        use crate::passes::{ClusterCullingNode, DeferredGeometryNode, DeferredLightingNode};

        let color_usage =
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let mut builder = RenderGraphBuilder::new();
        builder
            .add_pass(
                "cluster_culling",
                Box::new(ClusterCullingNode {
                    culling_pipeline: &self.culling_pipeline,
                    culling_layout: &self.culling_layout,
                    cluster_buffer: &self.cluster_buffer,
                    lights_buffer: &self.lights_buffer,
                }),
                &[],
            )
            .add_pass(
                "deferred_geometry",
                Box::new(DeferredGeometryNode {
                    geometry_pipelines: &self.geometry_pipelines,
                    geometry_frame_bind_group: &self.geometry_frame_bind_group,
                    commands: &self.prepared.commands,
                    cache: &self.cache,
                }),
                &[],
            )
            .add_pass(
                "deferred_lighting",
                Box::new(DeferredLightingNode {
                    lighting_pipeline: &self.lighting_pipeline,
                    lighting_frame_bind_group_layout: &self.lighting_frame_layout,
                    camera_buffer: &self.camera_buffer,
                    lights_buffer: &self.lights_buffer,
                    cluster_buffer: &self.cluster_buffer,
                    gbuffer_bind_group_layout: &self.gbuffer_bind_group_layout,
                    gbuffer_sampler: &self.gbuffer_sampler,
                }),
                &[],
            )
            .add_transient_texture(
                "gbuffer_base",
                TransientTextureDesc::new_2d(
                    self.width,
                    self.height,
                    GBUFFER_BASE_FORMAT,
                    color_usage,
                ),
            )
            .add_transient_texture(
                "gbuffer_normal",
                TransientTextureDesc::new_2d(
                    self.width,
                    self.height,
                    GBUFFER_NORMAL_FORMAT,
                    color_usage,
                ),
            )
            .add_transient_texture(
                "gbuffer_emissive",
                TransientTextureDesc::new_2d(
                    self.width,
                    self.height,
                    GBUFFER_EMISSIVE_FORMAT,
                    color_usage,
                ),
            )
            .add_transient_texture(
                "gbuffer_depth",
                TransientTextureDesc::new_2d(
                    self.width,
                    self.height,
                    self.depth_format,
                    color_usage,
                ),
            )
            .add_transient_buffer(
                "cluster_bitmask",
                TransientBufferDesc {
                    size: CLUSTER_BITMASK_SIZE,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                },
            )
            .set_outputs(&["color_target"]);

        builder.compile().expect("deferred+ graph compile")
    }
}

impl ScenePipeline for DeferredPlusPipeline {
    fn path(&self) -> RenderingPath {
        RenderingPath::DeferredPlus
    }

    fn clear_resource_cache(&mut self) {
        self.cache.clear();
    }

    fn resize(
        &mut self,
        _device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        z_near: f32,
        z_far: f32,
    ) {
        let width = width.max(1);
        let height = height.max(1);
        self.z_near = z_near;
        self.z_far = z_far;
        let cluster = ClusterUniform::new(width, height, z_near, z_far, crate::common::identity_matrix());
        queue.write_buffer(&self.cluster_buffer, 0, bytemuck::bytes_of(&cluster));
        // G-Buffer 的尺寸来自 build_render_graph 中的临时资源描述；下一次
        // acquire 时会为新尺寸建槽，并回收旧尺寸的槽位。
        self.width = width;
        self.height = height;
    }

    fn update_camera(
        &mut self,
        queue: &wgpu::Queue,
        view_projection: [[f32; 4]; 4],
        camera_position: [f32; 3],
    ) {
        let camera = CameraUniform::new(view_projection, camera_position);
        queue.write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&camera));
        // 同步 cluster uniform 的 inverse VP，供 cluster culling compute shader 使用
        let cluster = ClusterUniform::new(
            self.width,
            self.height,
            self.z_near,
            self.z_far,
            camera.inverse_view_projection,
        );
        queue.write_buffer(&self.cluster_buffer, 0, bytemuck::bytes_of(&cluster));
    }

    fn update_lights(&mut self, queue: &wgpu::Queue, ambient: [f32; 3], lights: &[Light]) {
        let storage = LightStorage::from_lights(ambient, lights);
        queue.write_buffer(&self.lights_buffer, 0, bytemuck::bytes_of(&storage));
    }

    fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        materials: &MaterialLibrary,
        render_queue: &RenderQueue<'_>,
    ) {
        // 着色器热重载：整条管线重建（GPU 资源缓存保留，下一帧照常绘制）
        if self.shader_generation != crate::shader::generation() {
            log::info!("[render] deferred+ pipelines rebuilt for new shader generation");
            let cache = std::mem::take(&mut self.cache);
            *self = Self::new(device, queue, &self.descriptor);
            self.cache = cache;
        }

        let commands = render_queue
            .commands
            .iter()
            .map(|command| {
                build_command(
                    device,
                    queue,
                    materials,
                    command,
                    &self.material_bind_group_layout,
                    &self.object_bind_group_layout,
                    &self.default_textures,
                    &mut self.cache,
                )
            })
            .collect();
        self.prepared = WgpuRenderQueue { commands };
    }

    fn render(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        color_target: &wgpu::TextureView,
        _depth_target: Option<&wgpu::TextureView>,
    ) {
        // Deferred+ 管线尚未集成阴影，仅输出一次警告
        static SHADOW_WARN: AtomicBool = AtomicBool::new(false);
        if !SHADOW_WARN.swap(true, Ordering::Relaxed) {
            log::warn!(
                "Deferred+ pipeline does not support shadows yet. \
                 Shadows are only available with Forward+ pipeline."
            );
        }

        use crate::graph::RenderGraphContext;

        let graph = self.build_render_graph();
        let ctx = RenderGraphContext::new(device, Some(color_target), None)
            .with_transient_resources(&self.transient_resources);
        graph.execute(&ctx, encoder);
    }
}

// -------- helpers --------

fn gbuffer_layout_entries() -> [wgpu::BindGroupLayoutEntry; 5] {
    let color = |binding: u32| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    [
        color(0),
        color(1),
        color(2),
        wgpu::BindGroupLayoutEntry {
            binding: 3,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Depth,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 4,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        },
    ]
}
