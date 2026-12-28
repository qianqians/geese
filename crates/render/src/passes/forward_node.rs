//! Forward render pass 渲染图节点。

use crate::common::{GpuResourceCache, WgpuRenderCommand};
use crate::graph::{RenderGraphContext, RenderPassNode, ResourceId};

/// Forward+ 主渲染节点。
///
/// 执行最终的 color + depth render pass：绑定帧级 uniform、遍历绘制命令、
/// 支持 GPU Instancing 路径。color/depth target 与逐帧复用的 cluster bitmask
/// 都从 `RenderGraphContext` 获取。
pub struct ForwardRenderNode<'a> {
    /// 按 `(着色器变体, 顶点布局)` 分派的渲染 pipeline。
    pub pipelines:
        &'a std::collections::HashMap<(crate::shader::ShaderVariant, crate::VertexLayoutKind), wgpu::RenderPipeline>,
    pub frame_bind_group_layout: &'a wgpu::BindGroupLayout,
    pub camera_buffer: &'a wgpu::Buffer,
    pub lights_buffer: &'a wgpu::Buffer,
    pub cluster_buffer: &'a wgpu::Buffer,
    pub commands: &'a [WgpuRenderCommand],
    pub cache: &'a GpuResourceCache,
    pub instance_bind_group: &'a wgpu::BindGroup,
}

impl<'a> RenderPassNode<'a> for ForwardRenderNode<'a> {
    fn name(&self) -> &str {
        "forward_main"
    }

    fn inputs(&self) -> Vec<ResourceId> {
        vec![
            ResourceId::new("cluster_bitmask"),
            ResourceId::new("shadow_atlas"),
        ]
    }

    fn outputs(&self) -> Vec<ResourceId> {
        vec![
            ResourceId::new("color_target"),
            ResourceId::new("depth_target"),
        ]
    }

    fn execute(&self, ctx: &RenderGraphContext<'_>, encoder: &mut wgpu::CommandEncoder) {
        let color_target = match ctx.color_target() {
            Some(t) => t,
            None => {
                log::error!("[forward_main] Missing color target, skipping forward+ render pass");
                return;
            }
        };
        let depth = match ctx.depth_target() {
            Some(t) => t,
            None => {
                log::error!("[forward_main] Missing depth target, skipping forward+ render pass");
                return;
            }
        };

        let Some(cluster_bitmask) = ctx.transient_buffer("cluster_bitmask") else {
            log::error!("[forward_main] Missing cluster_bitmask transient buffer, skipping pass");
            return;
        };
        let frame_bind_group = ctx.device().create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("forward+ frame bind group"),
            layout: self.frame_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.camera_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.lights_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.cluster_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: cluster_bitmask.as_entire_binding(),
                },
            ],
        });

        #[cfg(feature = "profiling")]
        let timestamp_writes = ctx
            .profiler()
            .and_then(|profiler| profiler.render_pass_writes("forward+"));
        #[cfg(not(feature = "profiling"))]
        let timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>> = None;

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("forward+ render pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color_target,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.02,
                        g: 0.02,
                        b: 0.03,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes,
            occlusion_query_set: None,
        });

        pass.set_bind_group(0, &frame_bind_group, &[]);
        let mut active_variant: Option<crate::shader::ShaderVariant> = None;

        for command in self.commands {
            let mesh = match self.cache.mesh_buffers.get(&command.mesh_key) {
                Some(m) => m,
                None => continue,
            };
            let Some(pipeline) = self
                .pipelines
                .get(&(command.variant, command.vertex_layout))
                .or_else(|| {
                    self.pipelines
                        .get(&(crate::shader::ShaderVariant::NONE, command.vertex_layout))
                })
            else {
                continue;
            };
            if active_variant != Some(command.variant) {
                pass.set_pipeline(pipeline);
                active_variant = Some(command.variant);
            }
            // group(2) 逐命令设置：非实例化时是 per-entity 的 Object uniform
            pass.set_bind_group(
                2,
                if command.variant.instanced {
                    self.instance_bind_group
                } else {
                    &command.object_bind_group
                },
                &[],
            );
            pass.set_bind_group(1, &command.material_bind_group, &[]);
            mesh.binding.bind(&mut pass);
            pass.set_index_buffer(mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(
                0..command.index_count,
                0,
                0..command.instance_count.max(1),
            );
        }
    }
}
