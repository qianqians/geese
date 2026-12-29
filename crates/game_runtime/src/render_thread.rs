//! 渲染线程（Python 游戏运行时）：独占 wgpu Device / Queue / Surface 与全部
//! GPU 资源缓存，只消费逻辑线程发布的 [`FrameSnapshot`](crate::frame::FrameSnapshot)。
//!
//! 主线程（winit 事件泵）不再碰 wgpu：只把输入发给逻辑线程、把 resize/重绘
//! 通知发给渲染线程。渲染线程只读最新的 `FrameSnapshot`（最新值槽），不接触
//! Scene / Camera / Physics / Python 对象。
//!
//! 调度：主线程在 `AboutToWait` 发现逻辑快照的 tick 前进了就 `try_send(Render)`；
//! 通道满（渲染落后）就丢这一帧，下次再试。渲染线程一口气 drain 掉已经排队的
//! 命令并合并成「用最新快照画一帧」。

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;

use config::{ConfigRenderingPath, EngineConfig};
use py_engine::{RenderPathKind, RenderPathState, RenderRuntimeState};
use py_engine::engine_api::{PostProcessSettings, RenderPassTiming, RenderStatsSnapshot};
use render::{
    build_post_uniform, PostChain, PostEffect, PostProcessPipeline, WgpuSceneRenderer,
    WgpuSceneRendererDescriptor,
};
use winit::window::Window;

use crate::frame::SnapshotMailbox;

/// 主线程 → 渲染线程。
pub(crate) enum RenderCommand {
    /// 画一帧（逻辑线程有新快照了）。
    Render,
    /// 窗口尺寸变化：重建 surface / depth / HDR / post 目标。
    Resize { width: u32, height: u32 },
    Exit,
}

/// 渲染线程句柄。析构时发送 Exit 并 join。
pub(crate) struct RenderThread {
    tx: SyncSender<RenderCommand>,
    join: Option<JoinHandle<()>>,
}

impl RenderThread {
    pub(crate) fn spawn(
        // surface 必须在创建窗口的主线程上创建（其它线程拿不到窗口 raw handle），
        // 但 wgpu 的 Instance / Surface 在桌面平台都是 Send + Sync，可以交给渲染线程。
        instance: wgpu::Instance,
        surface: wgpu::Surface<'static>,
        window: Arc<Window>,
        mailbox: Arc<SnapshotMailbox>,
        shader_project_root: PathBuf,
        path_state: Arc<RenderPathState>,
        render_runtime: Arc<RenderRuntimeState>,
    ) -> Self {
        // 有界：渲染落后时主线程丢弃多余的 Render 通知（最新快照始终在邮箱里）。
        let (tx, rx) = mpsc::sync_channel(4);
        let join = std::thread::Builder::new()
            .name("geese-render".to_string())
            .spawn(move || {
                render_thread_main(
                    instance,
                    surface,
                    window,
                    mailbox,
                    shader_project_root,
                    path_state,
                    render_runtime,
                    rx,
                );
            })
            .expect("failed to spawn render thread");
        Self {
            tx,
            join: Some(join),
        }
    }

    /// 尝试通知渲染线程画最新快照。返回 false 表示没排上（通道满，或线程已死）。
    pub(crate) fn request_render(&self) -> bool {
        match self.tx.try_send(RenderCommand::Render) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
        }
    }

    /// 通知渲染线程处理 resize。窗口已经缩到 0×0 时调用方不会发这个（走 minimized）。
    pub(crate) fn resize(&self, width: u32, height: u32) {
        let _ = self.tx.send(RenderCommand::Resize { width, height });
    }

    /// 渲染线程是否已结束（退出命令之外的原因，比如初始化 panic）。
    pub(crate) fn is_finished(&self) -> bool {
        self.join
            .as_ref()
            .is_some_and(|join| join.is_finished())
    }

    fn shutdown(&mut self) {
        let Some(join) = self.join.take() else {
            return;
        };
        let _ = self.tx.send(RenderCommand::Exit);
        if join.join().is_err() {
            log::error!("[render] 渲染线程 panic");
        }
    }
}

impl Drop for RenderThread {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn note_command(
    command: RenderCommand,
    want_render: &mut bool,
    pending_resize: &mut Option<(u32, u32)>,
    exit: &mut bool,
) {
    match command {
        RenderCommand::Render => *want_render = true,
        RenderCommand::Resize { width, height } => *pending_resize = Some((width, height)),
        RenderCommand::Exit => *exit = true,
    }
}

fn render_thread_main(
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    window: Arc<Window>,
    mailbox: Arc<SnapshotMailbox>,
    shader_project_root: PathBuf,
    path_state: Arc<RenderPathState>,
    render_runtime: Arc<RenderRuntimeState>,
    rx: Receiver<RenderCommand>,
) {
    let size = window.inner_size();

    // ── wgpu 初始化（Instance / Surface 由主线程创建后移交）──
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: Some(&surface),
        force_fallback_adapter: false,
    }))
    .expect("找不到合适的 GPU 适配器");

    // GPU profiler（render 的 `profiling` feature）会创建 timestamp query set：
    // 设备必须启用 TIMESTAMP_QUERY 特性，适配器支持什么就请求什么并启用。
    let available_features = adapter.features();
    let mut required_features = wgpu::Features::empty();
    for feature in [
        wgpu::Features::TIMESTAMP_QUERY,
        wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
        wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES,
    ] {
        if available_features.contains(feature) {
            required_features |= feature;
        }
    }
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("GeeseGame"),
            required_features,
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::default(),
        },
        None,
    ))
    .unwrap();

    let surface_caps = surface.get_capabilities(&adapter);
    let surface_format = surface_caps
        .formats
        .iter()
        .copied()
        .find(|f| f.is_srgb())
        .unwrap_or(surface_caps.formats[0]);
    let mut config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: surface_format,
        width: size.width.max(1),
        height: size.height.max(1),
        present_mode: wgpu::PresentMode::Fifo,
        alpha_mode: surface_caps.alpha_modes[0],
        view_formats: vec![],
        desired_maximum_frame_latency: 2,
    };
    surface.configure(&device, &config);

    let create_depth =
        |dev: &wgpu::Device, w: u32, h: u32| -> (wgpu::Texture, wgpu::TextureView) {
            let t = dev.create_texture(&wgpu::TextureDescriptor {
                label: Some("depth"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let v = t.create_view(&wgpu::TextureViewDescriptor::default());
            (t, v)
        };
    let (mut depth_texture, mut depth_view) = create_depth(&device, config.width, config.height);

    let create_hdr = |dev: &wgpu::Device,
                      fmt: wgpu::TextureFormat,
                      w: u32,
                      h: u32|
     -> (wgpu::Texture, wgpu::TextureView) {
        let t = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("hdr"),
            size: wgpu::Extent3d {
                width: w.max(1),
                height: h.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let v = t.create_view(&wgpu::TextureViewDescriptor::default());
        (t, v)
    };
    let (mut _hdr_texture, mut hdr_view) =
        create_hdr(&device, surface_format, config.width, config.height);

    // ── 渲染器 ──
    let engine_config = EngineConfig::default();
    // 着色器源与热重载（工程 assets/shaders 为真源；Python 运行时没有 project_dir 参数，
    // 用 behaviors 已解析的工程根，未设置时退回当前目录）。
    render::shader::init(Some(&shader_project_root));

    let mut active_path = match engine_config.render.rendering_path {
        ConfigRenderingPath::ForwardPlus => RenderPathKind::ForwardPlus,
        ConfigRenderingPath::DeferredPlus => RenderPathKind::DeferredPlus,
    };
    path_state.set_active(active_path);
    render_runtime.publish_resolution(config.width, config.height);
    let renderer_desc =
        renderer_descriptor(active_path, surface_format, config.width, config.height);
    let mut renderer = WgpuSceneRenderer::new(&device, &queue, renderer_desc);
    let mut post_pipeline = PostProcessPipeline::new(
        &device,
        &queue,
        surface_format,
        config.width,
        config.height,
    );

    let mut frame_index: u64 = 0;
    let mut last_drawn_tick: Option<u64> = None;
    let mut minimized = size.width == 0 || size.height == 0;

    loop {
        let Ok(first) = rx.recv() else {
            break;
        };
        let mut want_render = false;
        let mut pending_resize: Option<(u32, u32)> = None;
        let mut exit = false;
        note_command(first, &mut want_render, &mut pending_resize, &mut exit);
        // 一口气 drain：渲染落后时多个 Render 通知合并成一次「画最新快照」。
        while let Ok(command) = rx.try_recv() {
            note_command(
                command,
                &mut want_render,
                &mut pending_resize,
                &mut exit,
            );
        }
        if exit {
            break;
        }

        // Python 请求调整窗口/渲染目标分辨率；走 winit 的异步 resize 流程。
        if let Some([width, height]) = render_runtime.take_requested_resolution() {
            let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(width, height));
        }

        let mut force_render = false;
        if let Some(requested) = path_state.take_requested() {
            if requested != active_path {
                let renderer_desc =
                    renderer_descriptor(requested, surface_format, config.width, config.height);
                renderer = WgpuSceneRenderer::new(&device, &queue, renderer_desc);
                active_path = requested;
                path_state.set_active(active_path);
                // 新渲染器没有任何上一帧状态，必须重画当前快照。
                last_drawn_tick = None;
                force_render = true;
            }
        }
        if let Some((width, height)) = pending_resize {
            if width == 0 || height == 0 {
                minimized = true;
            } else {
                minimized = false;
                config.width = width;
                config.height = height;
                surface.configure(&device, &config);
                let (texture, view) = create_depth(&device, width, height);
                depth_texture = texture;
                depth_view = view;
                let (texture, view) = create_hdr(&device, surface_format, width, height);
                _hdr_texture = texture;
                hdr_view = view;
                post_pipeline.resize(&device, width, height);
                renderer.resize(&device, &queue, width, height, 0.1, 500.0);
                render_runtime.publish_resolution(width, height);
                // resize 后即使逻辑 tick 没变也要重画一帧。
                force_render = true;
            }
        }

        if !(want_render || force_render) || minimized {
            continue;
        }
        let Some(snapshot) = mailbox.load() else {
            continue;
        };
        if !force_render && last_drawn_tick == Some(snapshot.tick) {
            continue;
        }

        let render_q = snapshot.render_queue();
        render_runtime.publish_stats(RenderStatsSnapshot {
            draw_calls: snapshot.stats.draw_calls,
            vertices: snapshot.stats.vertices,
            indices: snapshot.stats.indices,
            missing_materials: snapshot.stats.missing_materials,
        });
        let post_settings = render_runtime.post_process_settings();
        let post_chain = build_post_chain(&post_settings);
        let post_active = post_settings.enabled && !post_chain.is_empty();
        renderer.update_camera(
            &queue,
            snapshot.view_projection,
            snapshot.camera_position,
        );
        renderer.update_lights(&queue, snapshot.ambient, &snapshot.lights);
        renderer.prepare(&device, &queue, &snapshot.materials, &render_q);
        match surface.get_current_texture() {
            Ok(output) => {
                let sv = output
                    .texture
                    .create_view(&wgpu::TextureViewDescriptor::default());
                let mut encoder = device.create_command_encoder(
                    &wgpu::CommandEncoderDescriptor { label: Some("game") },
                );
                if post_active {
                    renderer.render(&device, &mut encoder, &hdr_view, Some(&depth_view));
                    let uniform = build_post_uniform(&post_chain, frame_index);
                    post_pipeline.process(
                        &device,
                        &queue,
                        &mut encoder,
                        &hdr_view,
                        &sv,
                        &uniform,
                    );
                } else {
                    // 关闭后处理，或没有可用效果：直接输出到 surface。
                    renderer.render(&device, &mut encoder, &sv, Some(&depth_view));
                }
                queue.submit(std::iter::once(encoder.finish()));
                output.present();
                if render_runtime.pass_timing_enabled() {
                    let timings = renderer.collect_profiler(&device, &queue);
                    render_runtime.publish_timings(
                        timings
                            .into_iter()
                            .map(|timing| RenderPassTiming {
                                name: timing.name,
                                duration_ms: timing.duration_ms,
                            })
                            .collect(),
                    );
                }
                last_drawn_tick = Some(snapshot.tick);
                frame_index = frame_index.wrapping_add(1);
            }
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                let s = window.inner_size();
                if s.width > 0 && s.height > 0 {
                    config.width = s.width;
                    config.height = s.height;
                    surface.configure(&device, &config);
                    render_runtime.publish_resolution(config.width, config.height);
                }
                // 下一份新快照到来时再画。
                last_drawn_tick = None;
            }
            Err(wgpu::SurfaceError::OutOfMemory) => {
                exit = true;
            }
            Err(wgpu::SurfaceError::Timeout) => {}
        }
        if exit {
            break;
        }
    }
}

fn build_post_chain(settings: &PostProcessSettings) -> PostChain {
    let mut chain = PostChain::new();
    if settings.tonemap_enabled {
        chain.push(PostEffect::aces(settings.exposure));
    }
    if settings.bloom_enabled {
        chain.push(PostEffect::bloom(
            settings.bloom_threshold,
            settings.bloom_intensity,
        ));
    }
    chain
}

fn renderer_descriptor(
    path: RenderPathKind,
    surface_format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> WgpuSceneRendererDescriptor {
    match path {
        RenderPathKind::ForwardPlus => {
            WgpuSceneRendererDescriptor::forward_plus(surface_format, width, height)
        }
        RenderPathKind::DeferredPlus => {
            WgpuSceneRendererDescriptor::deferred_plus(surface_format, width, height)
        }
    }
}
