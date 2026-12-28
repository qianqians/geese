//! Deferred geometry pass 渲染图节点。

use crate::common::{GpuResourceCache, WgpuRenderCommand};
use crate::graph::{RenderGraphContext, RenderPassNode, ResourceId};

/// Deferred geometry pass 节点。
///
/// 将场景 mesh 渲染到 G-Buffer（base color + normal + emissive + depth）。
/// G-Buffer 视图是图分配的临时纹理，从 `RenderGraphContext` 按资源名取得。
pub struct DeferredGeometryNode<'a> {
    /// 按 `(着色器变体, 顶点布局)` 分派的几何 pipeline（base / skin × 交错/分离）
    pub geometry_pipelines:
        &'a std::collections::HashMap<(crate::shader::ShaderVariant, crate::VertexLayoutKind), wgpu::RenderPipeline>,
    pub geometry_frame_bind_group: &'a wgpu::BindGroup,
    pub commands: &'a [WgpuRenderCommand],
    pub cache: &'a GpuResourceCache,
}

impl<'a> RenderPassNode<'a> for DeferredGeometryNode<'a> {
    fn name(&self) -> &str {
        "deferred_geometry"
    }

    fn outputs(&self) -> Vec<ResourceId> {
        vec![
            ResourceId::new("gbuffer_base"),
            ResourceId::new("gbuffer_normal"),
            ResourceId::new("gbuffer_emissive"),
            ResourceId::new("gbuffer_depth"),
        ]
    }

    fn execute(&self, ctx: &RenderGraphContext<'_>, encoder: &mut wgpu::CommandEncoder) {
        let (Some(base), Some(normal), Some(emissive), Some(depth)) = (
            ctx.transient_texture_view("gbuffer_base"),
            ctx.transient_texture_view("gbuffer_normal"),
            ctx.transient_texture_view("gbuffer_emissive"),
            ctx.transient_texture_view("gbuffer_depth"),
        ) else {
            log::error!("[deferred_geometry] Missing G-Buffer transient textures, skipping pass");
            return;
        };

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("deferred+ geometry pass"),
            color_attachments: &[
                Some(wgpu::RenderPassColorAttachment {
                    view: base,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    view: normal,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.5,
                            g: 0.5,
                            b: 1.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    view: emissive,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                }),
            ],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });

        pass.set_bind_group(0, self.geometry_frame_bind_group, &[]);
        let mut active_variant: Option<(crate::shader::ShaderVariant, crate::VertexLayoutKind)> = None;

        for command in self.commands {
            let mesh = match self.cache.mesh_buffers.get(&command.mesh_key) {
                Some(m) => m,
                None => continue,
            };
            let key = (
                crate::shader::ShaderVariant::for_gbuffer(command.variant),
                command.vertex_layout,
            );
            if active_variant != Some(key) {
                if let Some(pipeline) = self.geometry_pipelines.get(&key) {
                    pass.set_pipeline(pipeline);
                    active_variant = Some(key);
                }
            }
            pass.set_bind_group(1, &command.material_bind_group, &[]);
            pass.set_bind_group(2, &command.object_bind_group, &[]);
            mesh.binding.bind(&mut pass);
            pass.set_index_buffer(mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..command.index_count, 0, 0..1);
        }
    }
}
