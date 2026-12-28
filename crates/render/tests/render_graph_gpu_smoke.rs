//! 真实设备上的 smoke test：两条 ScenePipeline 都必须能通过 render graph 的
//! 临时资源池完成一帧编码，并且不产生 wgpu 校验错误。
//!
//! 没有可用 adapter 的环境（无 GPU 的 CI）会直接跳过。

use render::{
    DeferredPlusPipeline, ForwardPlusPipeline, RenderingPath, ScenePipeline,
    ScenePipelineDescriptor,
};

fn try_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::all(),
        ..Default::default()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))?;
    pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("render graph smoke test device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::default(),
        },
        None,
    ))
    .ok()
}

fn create_target(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("render graph smoke target"),
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

#[test]
fn scene_pipelines_render_through_graph_transients() {
    let Some((device, queue)) = try_device() else {
        return;
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;

    for rendering_path in [RenderingPath::ForwardPlus, RenderingPath::DeferredPlus] {
        let descriptor = ScenePipelineDescriptor::forward_plus(format, 64, 64);
        let descriptor = ScenePipelineDescriptor {
            rendering_path,
            ..descriptor
        };
        let pipeline: Box<dyn ScenePipeline> = match rendering_path {
            RenderingPath::ForwardPlus => {
                Box::new(ForwardPlusPipeline::new(&device, &queue, &descriptor))
            }
            RenderingPath::DeferredPlus => {
                Box::new(DeferredPlusPipeline::new(&device, &queue, &descriptor))
            }
        };

        let (_color_texture, color_view) =
            create_target(&device, format, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let (_depth_texture, depth_view) = create_target(
            &device,
            wgpu::TextureFormat::Depth32Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );

        device.push_error_scope(wgpu::ErrorFilter::Validation);
        // 连续两帧：第二帧会复用第一帧池里的临时纹理与 buffer 槽位。
        for _ in 0..2 {
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("render graph smoke encoder"),
            });
            pipeline.render(&device, &mut encoder, &color_view, Some(&depth_view));
            queue.submit(std::iter::once(encoder.finish()));
            let _ = device.poll(wgpu::Maintain::Wait);
        }
        let error = pollster::block_on(device.pop_error_scope());
        assert!(
            error.is_none(),
            "{rendering_path:?} 渲染图产生 wgpu 校验错误：{error:?}"
        );
    }
}
