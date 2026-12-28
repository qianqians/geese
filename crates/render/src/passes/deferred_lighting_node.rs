//! Deferred lighting pass 渲染图节点。

use crate::graph::{RenderGraphContext, RenderPassNode, ResourceId};

/// Deferred lighting pass 节点。
///
/// 全屏三角形从 G-Buffer + cluster bitmask 还原光照，输出到 final color target。
/// G-Buffer 与 cluster bitmask 都是图分配的临时资源；相应 bind group 在录制本帧
/// 时按实际解析到的槽位创建。
pub struct DeferredLightingNode<'a> {
    pub lighting_pipeline: &'a wgpu::RenderPipeline,
    pub lighting_frame_bind_group_layout: &'a wgpu::BindGroupLayout,
    pub camera_buffer: &'a wgpu::Buffer,
    pub lights_buffer: &'a wgpu::Buffer,
    pub cluster_buffer: &'a wgpu::Buffer,
    pub gbuffer_bind_group_layout: &'a wgpu::BindGroupLayout,
    pub gbuffer_sampler: &'a wgpu::Sampler,
}

impl<'a> RenderPassNode<'a> for DeferredLightingNode<'a> {
    fn name(&self) -> &str {
        "deferred_lighting"
    }

    fn inputs(&self) -> Vec<ResourceId> {
        vec![
            ResourceId::new("gbuffer_base"),
            ResourceId::new("gbuffer_normal"),
            ResourceId::new("gbuffer_emissive"),
            ResourceId::new("gbuffer_depth"),
            ResourceId::new("cluster_bitmask"),
        ]
    }

    fn outputs(&self) -> Vec<ResourceId> {
        vec![ResourceId::new("color_target")]
    }

    fn execute(&self, ctx: &RenderGraphContext<'_>, encoder: &mut wgpu::CommandEncoder) {
        let color_target = match ctx.color_target() {
            Some(t) => t,
            None => {
                log::error!("[deferred_lighting] Missing color target, skipping lighting pass");
                return;
            }
        };
        let (Some(base), Some(normal), Some(emissive), Some(depth)) = (
            ctx.transient_texture_view("gbuffer_base"),
            ctx.transient_texture_view("gbuffer_normal"),
            ctx.transient_texture_view("gbuffer_emissive"),
            ctx.transient_texture_view("gbuffer_depth"),
        ) else {
            log::error!("[deferred_lighting] Missing G-Buffer transient textures, skipping pass");
            return;
        };
        let Some(cluster_bitmask) = ctx.transient_buffer("cluster_bitmask") else {
            log::error!(
                "[deferred_lighting] Missing cluster_bitmask transient buffer, skipping pass"
            );
            return;
        };

        let gbuffer_bind_group = ctx.device().create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("deferred+ G-Buffer bind group"),
            layout: self.gbuffer_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(base),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(normal),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(emissive),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(self.gbuffer_sampler),
                },
            ],
        });
        let lighting_frame_bind_group = ctx.device().create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("deferred+ lighting frame bind group"),
            layout: self.lighting_frame_bind_group_layout,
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

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("deferred+ lighting pass"),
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
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });

        pass.set_pipeline(self.lighting_pipeline);
        pass.set_bind_group(0, &lighting_frame_bind_group, &[]);
        pass.set_bind_group(1, &gbuffer_bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}
