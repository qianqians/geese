//! 游戏运行时核心库——winit + wgpu 游戏循环。
//!
//! 提供平台无关的 [`GameState`] 和 [`run_event_loop`]，供桌面和 Android
//! 两个入口共享。Android 入口通过 `android_main` 符号由 NativeActivity 调用。

pub mod script_host;
pub mod hot_reload;
pub mod logging;
pub mod audio_runtime;
/// 逻辑线程 → 渲染线程的拥有所有权帧快照。
pub mod frame;
/// 原生预览路径的三线程运行时（逻辑 / 渲染 / 物理）。
mod preview;

#[cfg(feature = "python-runtime")]
pub mod python_runtime;

/// 渲染线程（Python 游戏运行时）：独占 wgpu，消费逻辑线程的帧快照。
#[cfg(feature = "python-runtime")]
pub mod render_thread;

#[cfg(feature = "behaviors")]
pub mod behaviors;

#[cfg(target_os = "ios")]
pub mod ios;

#[cfg(target_arch = "wasm32")]
pub mod wasm;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use cgmath::Point3;
use config::{ConfigRenderingPath, EngineConfig};
use material::asset as material_asset;
use render::{
    build_post_uniform, Light, PostChain, PostEffect,
    PostProcessPipeline, RenderQueue, SceneRenderer, WgpuSceneRenderer,
    WgpuSceneRendererDescriptor,
};
use scene::Scene;
use physics::PhysicsService;
use winit::{
    event::{DeviceEvent, ElementState, Event, KeyEvent, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
};

// ---------------------------------------------------------------------------
// 游戏摄像机（camera::Camera 薄封装 + 模式切换）
// ---------------------------------------------------------------------------

use camera::{Camera, CameraMode};

pub struct GameCamera {
    inner: Camera,
    active_mode: CameraMode,
}

impl GameCamera {
    pub fn new(aspect: f32) -> Self {
        let mode = CameraMode::Fps {
            yaw: -90.0_f32.to_radians(),
            pitch: 0.0,
        };
        let mut inner = Camera::new(mode, aspect);
        inner.position = Point3::new(0.0, 2.0, 5.0);
        Self { inner, active_mode: mode }
    }

    pub fn move_forward(&mut self, amount: f32) { self.inner.move_forward(amount); }
    pub fn move_right(&mut self, amount: f32) { self.inner.move_right(amount); }
    pub fn rotate_fps(&mut self, dx: f32, dy: f32) { self.inner.rotate_fps(dx, dy); }

    pub fn orbit(&mut self, dx: f32, dy: f32) { self.inner.orbit(dx, dy); }
    pub fn pan(&mut self, dx: f32, dy: f32) { self.inner.pan(dx, dy); }
    pub fn zoom(&mut self, delta: f32) { self.inner.zoom(delta); }

    pub fn topdown_pan(&mut self, dx: f32, dy: f32) { self.inner.topdown_pan(dx, dy); }
    pub fn topdown_zoom(&mut self, delta: f32) { self.inner.topdown_zoom(delta); }

    pub fn update_aspect(&mut self, w: u32, h: u32) { self.inner.update_aspect(w, h); }
    pub fn view_projection(&self) -> [[f32;4];4] { self.inner.view_projection_raw() }
    pub fn camera_position(&self) -> [f32;3] { self.inner.camera_position_raw() }
    /// 底层 `camera::Camera`（帧提取器用）。
    pub(crate) fn inner(&self) -> &Camera { &self.inner }

    /// 视图投影矩阵的逆（地形/粒子相机 uniform 用）。
    pub fn inverse_view_projection(&self) -> [[f32; 4]; 4] {
        use cgmath::SquareMatrix;
        self.inner
            .view_projection_matrix()
            .invert()
            .unwrap_or_else(cgmath::Matrix4::identity)
            .into()
    }
    pub fn frustum(&self) -> camera::frustum::Frustum { self.inner.frustum() }
    pub fn active_mode(&self) -> CameraMode { self.active_mode }

    pub fn switch_mode(&mut self, mode: CameraMode) {
        self.active_mode = mode;
        self.inner.set_mode(mode);
    }
}

// ---------------------------------------------------------------------------
// 游戏状态
// ---------------------------------------------------------------------------

pub struct GameState {
    pub window: Arc<winit::window::Window>,
    pub surface: wgpu::Surface<'static>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub config: wgpu::SurfaceConfiguration,
    pub renderer: WgpuSceneRenderer,
    pub scene_renderer: SceneRenderer,
    pub scene: Scene,
    /// 独立物理线程的持有者（析构时停机）。逻辑侧通过 `physics.client()` 交互。
    pub physics: PhysicsService,
    pub camera: GameCamera,
    pub depth_texture: wgpu::Texture,
    pub depth_view: wgpu::TextureView,
    pub last_frame: Instant,

    // ── Post-processing ──────────────────────────────────────────────────
    /// When `true`, the scene is first rendered to an HDR intermediate texture,
    /// then `PostProcessPipeline::process()` composites Bloom + Tonemap + TAA
    /// onto the surface. When `false`, rendering goes directly to the surface.
    pub post_processing_enabled: bool,
    pub post_pipeline: PostProcessPipeline,
    pub post_chain: PostChain,
    hdr_texture: wgpu::Texture,
    hdr_view: wgpu::TextureView,
    frame_index: u64,

    /// 场景物件的 Python behavior 脚本宿主（feature `behaviors`）。
    #[cfg(feature = "behaviors")]
    pub behaviors: crate::behaviors::BehaviorHost,

    /// 场景的基准材质库（glTF + 内置兜底，不含 `.material.json` 补丁/贴图）。
    /// 材质热重载时从这里重建，避免旧贴图/旧补丁累加。
    base_materials: material::MaterialLibrary,
    /// 工程根（热重载时按它重新读材质/场景/脚本）。
    project_dir: PathBuf,
    /// 当前场景文件（相对工程根；用于判断场景热重载是否命中当前场景）。
    scene_file: String,
    /// 工程 `assets/` 的文件监听（仅 `GEESE_WATCH=1` 时创建）。
    watcher: Option<crate::hot_reload::ProjectWatcher>,

    /// 游戏内 HUD（由 `<project>/assets/ui/*.ui.json` 构建的 `GameUI`）。
    pub ui: ui::game_ui::GameUI,
    /// UI 的 2D 叠加渲染器（字体图集 + 批量四边形）。
    ui_renderer: render::UiRenderer,
    /// 字体图集（按需光栅化字形；像素变化时上传给 `ui_renderer`）。
    ui_font_atlas: ui::game_ui::font::FontAtlas,

    /// 地形运行时（场景清单 `terrain` 字段存在时创建）。
    terrain: Option<TerrainRuntime>,
    /// 粒子运行时（场景清单 `vfx` 非空时创建）。
    vfx: Option<VfxRuntime>,

    /// Profiler HUD 开关（F3 切换；`GEESE_PROFILER_HUD=1` 可默认开启）。
    profiler_hud_enabled: bool,
    /// 平滑后的 FPS（EMA）。
    fps: f32,
    /// 最近一帧耗时（毫秒）。
    frame_time_ms: f32,
    /// 最近一帧的渲染队列统计。
    last_stats: render::RenderStats,
    /// 最近一帧各 GPU pass 计时（仅 HUD 开启且设备支持 timestamp 时采集）。
    last_pass_timings: Vec<render::PassTiming>,

    /// 运行时音频系统（rodio 或静默后端 + 场景音频/脚本命令）。
    audio_runtime: crate::audio_runtime::AudioRuntime,
}

// ---------------------------------------------------------------------------
// 地形 / 粒子 / 导航 运行时辅助
// ---------------------------------------------------------------------------

/// 程序化高度图 tile 加载器：按全局连续高度函数生成每个 tile。
struct ProceduralTileLoader {
    grid: u32,
    cell_size: f32,
    tile_size: f32,
    height_scale: f32,
}

impl ProceduralTileLoader {
    fn height(&self, x: f32, z: f32) -> f32 {
        ((x * 0.08).sin() * (z * 0.06).cos() + (x * 0.21).sin() * 0.3) * self.height_scale
    }
}

impl terrain::TileLoader for ProceduralTileLoader {
    fn load(&mut self, coord: terrain::TileCoord) -> Option<terrain::TerrainTile> {
        let grid = self.grid.max(2);
        let mut heightmap = terrain::Heightmap::new(grid, grid);
        let origin_x = coord.x as f32 * self.tile_size;
        let origin_z = coord.z as f32 * self.tile_size;
        for j in 0..grid {
            for i in 0..grid {
                let x = origin_x + i as f32 * self.cell_size;
                let z = origin_z + j as f32 * self.cell_size;
                heightmap.set(i, j, self.height(x, z));
            }
        }
        Some(terrain::TerrainTile {
            coord,
            heightmap,
            world_origin: [origin_x, origin_z],
            lod: 0,
        })
    }

    fn unload(&mut self, _coord: terrain::TileCoord) {}
}

struct TerrainRuntime {
    streamer: terrain::TerrainStreamer,
    loader: ProceduralTileLoader,
    renderer: terrain::GpuTerrainRenderer,
}

impl TerrainRuntime {
    fn new(
        device: &wgpu::Device,
        color_format: wgpu::TextureFormat,
        def: &scene::manifest::TerrainDef,
    ) -> Self {
        let tile_size = def.tile_size.max(2.0);
        let grid = def.grid.max(2);
        let cell_size = tile_size / (grid - 1) as f32;
        let loader = ProceduralTileLoader {
            grid,
            cell_size,
            tile_size,
            height_scale: def.height_scale,
        };
        let streamer =
            terrain::TerrainStreamer::new(tile_size, def.view_radius_tiles.max(0), def.max_lod);
        let renderer = terrain::GpuTerrainRenderer::new(
            device,
            color_format,
            wgpu::TextureFormat::Depth32Float,
        );
        Self {
            streamer,
            loader,
            renderer,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        color_target: &wgpu::TextureView,
        depth_target: &wgpu::TextureView,
        camera_position: [f32; 3],
        view_projection: [[f32; 4]; 4],
        inverse_view_projection: [[f32; 4]; 4],
    ) {
        self.streamer
            .update([camera_position[0], camera_position[2]], &mut self.loader);
        let cell_size = self.loader.cell_size;
        self.renderer
            .update(device, queue, &self.streamer, &mut self.loader, cell_size);
        self.renderer.update_camera(
            queue,
            view_projection,
            inverse_view_projection,
            camera_position,
        );
        self.renderer.render(encoder, color_target, depth_target);
    }
}

struct VfxRuntime {
    system: vfx::ParticleSystem,
    renderer: vfx::GpuParticleRenderer,
}

impl VfxRuntime {
    fn new(
        device: &wgpu::Device,
        color_format: wgpu::TextureFormat,
        defs: &[scene::manifest::VfxEmitterDef],
    ) -> Option<Self> {
        if defs.is_empty() {
            return None;
        }
        let system = build_particle_system(defs);
        let renderer = vfx::GpuParticleRenderer::new(
            device,
            color_format,
            wgpu::TextureFormat::Depth32Float,
        );
        Some(Self { system, renderer })
    }

    fn update(&mut self, dt: f32) {
        self.system.tick(dt);
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        color_target: &wgpu::TextureView,
        depth_target: &wgpu::TextureView,
        camera_position: [f32; 3],
        view_projection: [[f32; 4]; 4],
        inverse_view_projection: [[f32; 4]; 4],
    ) {
        self.renderer.update_camera(
            queue,
            view_projection,
            inverse_view_projection,
            camera_position,
        );
        self.renderer.prepare(queue, &self.system);
        self.renderer.render(encoder, color_target, depth_target);
    }
}

/// Profiler HUD 的文本行（纯函数，便于单测）。
fn profiler_hud_lines(
    fps: f32,
    frame_time_ms: f32,
    stats: &render::RenderStats,
    timings: &[render::PassTiming],
) -> Vec<String> {
    let mut lines: Vec<String> = vec![
        format!("FPS {fps:.1}   frame {frame_time_ms:.2} ms"),
        format!(
            "Draw {}  Vert {}  Idx {}  MissingMat {}",
            stats.draw_calls, stats.vertices, stats.indices, stats.missing_materials
        ),
    ];
    if timings.is_empty() {
        lines.push("GPU pass: n/a".to_string());
    } else {
        for timing in timings {
            lines.push(format!("GPU {}: {:.2} ms", timing.name, timing.duration_ms));
        }
    }
    lines
}

/// 场景清单 `vfx` 配置 → CPU 粒子系统。
fn build_particle_system(defs: &[scene::manifest::VfxEmitterDef]) -> vfx::ParticleSystem {
    let mut system = vfx::ParticleSystem::new(0x5eed_1234);
    for def in defs {
        let rate = def.rate_per_second.unwrap_or(30.0);
        let lifetime = def.lifetime.unwrap_or(1.5);
        let mut emitter = vfx::Emitter::new(def.origin, rate, lifetime);
        if let Some(shape) = &def.shape {
            emitter.shape = match shape {
                scene::manifest::VfxShapeDef::Point => vfx::EmitterShape::Point,
                scene::manifest::VfxShapeDef::Sphere { radius } => {
                    vfx::EmitterShape::Sphere { radius: *radius }
                }
                scene::manifest::VfxShapeDef::Cone { half_angle_deg } => {
                    vfx::EmitterShape::Cone {
                        half_angle_deg: *half_angle_deg,
                    }
                }
                scene::manifest::VfxShapeDef::Box { extents } => {
                    vfx::EmitterShape::Box { extents: *extents }
                }
            };
        }
        if let Some(speed) = def.speed {
            emitter.speed = speed[0]..speed[1];
        }
        if let Some(color) = def.start_color {
            emitter.start_color = color;
        }
        if let Some(color) = def.end_color {
            emitter.end_color = color;
        }
        if let Some(size) = def.start_size {
            emitter.start_size = size;
        }
        if let Some(size) = def.end_size {
            emitter.end_size = size;
        }
        if let Some(gravity) = def.gravity {
            emitter.gravity = gravity;
        }
        if let Some(max_particles) = def.max_particles {
            emitter.max_particles = max_particles;
        }
        system.add_emitter(emitter);
    }
    system
}

/// 在场景 NavMesh 上寻路（世界 XZ 坐标）。
fn find_nav_path(scene: &mut Scene, from: [f32; 2], to: [f32; 2]) -> Option<Vec<[f32; 2]>> {
    scene.ensure_navmesh();
    let mesh = scene.navmesh.as_ref()?;
    let start = mesh.locate(navmesh::Vec2::new(from[0], from[1]))?;
    let end = mesh.locate(navmesh::Vec2::new(to[0], to[1]))?;
    let tri_path = navmesh::find_path(mesh, start, end)?;
    let smoothed = navmesh::funnel_smooth(
        mesh,
        &tri_path,
        navmesh::Vec2::new(from[0], from[1]),
        navmesh::Vec2::new(to[0], to[1]),
    );
    Some(smoothed.into_iter().map(|p| [p.x, p.z]).collect())
}

/// 从基准材质库（glTF + 内置兜底）重新应用项目 `.material.json` 补丁与 v2 贴图槽。
///
/// 返回重建后的完整材质库与两份报告；初始加载与材质热重载共用同一条路径。
fn build_project_materials(
    base: &material::MaterialLibrary,
    project_root: &Path,
) -> Result<
    (
        material::MaterialLibrary,
        material_asset::MaterialOverrideReport,
        material::MaterialTextureReport,
    ),
    Box<dyn std::error::Error>,
> {
    let assets = material_asset::load_project_material_assets(project_root)?;
    let mut library = base.clone();
    let report = material_asset::apply_material_assets(&mut library, &assets);
    let textures = material::apply_material_textures(&mut library, &assets, project_root);
    Ok((library, report, textures))
}

/// 场景里声明的脚本可能不在 `scripts/` 下：收集它们所在的目录给文件监听。
fn scene_script_dirs(project_root: &Path, scene: &Scene) -> Vec<PathBuf> {
    script_dirs_for_paths(
        project_root,
        scene
            .objects
            .iter()
            .flat_map(|object| object.scripts.iter().map(|script| script.path.as_str())),
    )
}

fn script_dirs_for_paths<'a>(
    project_root: &Path,
    paths: impl Iterator<Item = &'a str>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for path in paths {
        let declared = PathBuf::from(path);
        let abs = if declared.is_absolute() {
            declared
        } else {
            project_root.join(declared)
        };
        if let Some(parent) = abs.parent() {
            if parent.is_dir() && !dirs.iter().any(|dir| dir == parent) {
                dirs.push(parent.to_path_buf());
            }
        }
    }
    dirs
}

/// 一次完整场景加载的结果（初始加载与热重载共用）。
struct LoadedProjectScene {
    scene: Scene,
    /// glTF + 内置兜底的基准材质库（不含 `.material.json` 补丁/贴图）。
    base_materials: material::MaterialLibrary,
    scene_renderer: SceneRenderer,
    /// 场景清单里的地形配置。
    terrain: Option<scene::manifest::TerrainDef>,
    /// 场景清单里的粒子发射器配置。
    vfx: Vec<scene::manifest::VfxEmitterDef>,
    /// 场景清单里的音频配置。
    audio: Vec<scene::manifest::AudioClipDef>,
}

fn load_project_scene(
    project_root: &Path,
    scene_file: &str,
) -> Result<LoadedProjectScene, Box<dyn std::error::Error>> {
    let scene_path = project_root.join(scene_file);
    // 直接解析清单：除场景本体外还要拿 terrain / vfx 配置。
    let text = std::fs::read_to_string(&scene_path)
        .map_err(|e| format!("读取场景 {} 失败：{e}", scene_path.display()))?;
    let manifest: scene::manifest::SceneManifest = serde_json::from_str(&text)
        .map_err(|e| format!("解析场景 {} 失败：{e}", scene_path.display()))?;
    let base_dir = scene_path
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());
    let mut scene = scene::loader::load_scene_from_manifest(&manifest, &base_dir, 1000, 8, None)?;
    log::info!(
        "Loaded scene: {} objects, {} nodes",
        scene.objects().len(),
        scene.nodes.len()
    );

    // 事件总线 + 导航网格：场景加载后一次建好
    scene.event_bus = Some(Box::new(event::bus::EventBus::new()));
    scene.ensure_navmesh();
    if let Some(mesh) = &scene.navmesh {
        log::info!(
            "[navmesh] 已构建：{} 个三角形，{} 个顶点",
            mesh.tri_count(),
            mesh.vertices.len()
        );
    } else {
        log::warn!("[navmesh] 场景没有可构建导航网格的三角面");
    }

    // ── 材质：glTF 参数优先 → 内置兜底（基准库） → .material.json 增量覆盖 → 贴图槽 ──
    let appended = match material_asset::append_missing_builtins(&mut scene.materials) {
        Ok(count) => count,
        Err(err) => {
            log::warn!("[material] 内置默认材质加载失败: {err}");
            0
        }
    };
    // 基准库：材质热重载从这里重建，避免旧补丁/旧贴图累加。
    let base_materials = scene.materials.clone();

    let (materials, report, textures) = match build_project_materials(&base_materials, project_root) {
        Ok(result) => result,
        Err(err) => {
            log::warn!("[material] 项目材质补丁加载失败: {err}");
            (
                base_materials.clone(),
                material_asset::MaterialOverrideReport::default(),
                material::MaterialTextureReport::default(),
            )
        }
    };
    scene.materials = materials;
    log::info!(
        "[material] 场景材质 {} 个；内置兜底追加 {} 个；.material.json 覆盖 {} 个、新增 {} 个；贴图加载 {} 个，失败 {} 个",
        scene.materials.materials.len(),
        appended,
        report.patched,
        report.added,
        textures.loaded,
        textures.failed
    );

    let scene_renderer = SceneRenderer::new(material_asset::default_material(&scene.materials));
    Ok(LoadedProjectScene {
        scene,
        base_materials,
        scene_renderer,
        terrain: manifest.terrain.clone(),
        vfx: manifest.vfx.clone(),
        audio: manifest.audio.clone(),
    })
}

impl GameState {
    pub async fn new(
        window: winit::window::Window,
        project_dir: &str,
        scene_file: &str,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::new_with_config(window, project_dir, scene_file, &EngineConfig::default()).await
    }

    pub async fn new_with_config(
        window: winit::window::Window,
        project_dir: &str,
        scene_file: &str,
        engine_config: &EngineConfig,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let window = Arc::new(window);
        let size = window.inner_size();

        // ── wgpu 初始化 ──
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });
        let surface = instance.create_surface(window.clone())?;

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
            })
            .await
            .expect("Failed to find suitable GPU adapter");

        // GPU profiler 需要 timestamp query；适配器不支持时自动跳过（profiler 内部自行禁用）。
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
        let (device, queue) = adapter
            .request_device(
                &wgpu::DeviceDescriptor {
                    label: Some("Game Device"),
                    required_features,
                    required_limits: wgpu::Limits::default(),
                    memory_hints: wgpu::MemoryHints::default(),
                },
                None,
            )
            .await?;

        let surface_caps = surface.get_capabilities(&adapter);
        let surface_format = surface_caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(surface_caps.formats[0]);

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.width,
            height: size.height,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: surface_caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        // 深度纹理
        let depth_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("depth"),
            size: wgpu::Extent3d {
                width: size.width,
                height: size.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());

        // ── 着色器源：工程 assets/shaders/ 是真源，缺失时从内嵌源落盘；热重载走 watcher ──
        render::shader::init(Some(Path::new(project_dir)));

        // ── 渲染器（根据配置选择管线） ──
        let renderer_desc = match engine_config.render.rendering_path {
            ConfigRenderingPath::ForwardPlus => {
                WgpuSceneRendererDescriptor::forward_plus(
                    surface_format,
                    size.width,
                    size.height,
                )
            }
            ConfigRenderingPath::DeferredPlus => {
                WgpuSceneRendererDescriptor::deferred_plus(
                    surface_format,
                    size.width,
                    size.height,
                )
            }
        };
        let renderer = WgpuSceneRenderer::new(&device, &queue, renderer_desc);

        // ── 场景加载 + 材质补丁/贴图 + 基准材质库 ──
        let project_root = PathBuf::from(project_dir);
        let LoadedProjectScene {
            scene,
            base_materials,
            scene_renderer,
            terrain: terrain_def,
            vfx: vfx_defs,
            audio: audio_defs,
        } = load_project_scene(&project_root, scene_file)?;

        // ── 物理（独立线程）──
        let physics = PhysicsService::spawn([0.0, -9.81, 0.0]);

        // ── 摄像机 ──
        let camera = GameCamera::new(size.width as f32 / size.height.max(1) as f32);

        // ── Post-processing ──────────────────────────────────────────────
        // Build a sensible default post-chain: ACES Tonemap + Bloom.
        // Users can modify `state.post_chain` at runtime to add/remove effects.
        let mut post_chain = PostChain::new();
        post_chain
            .push(PostEffect::aces(1.0))
            .push(PostEffect::bloom(1.0, 0.15));

        let post_pipeline = PostProcessPipeline::new(
            &device,
            &queue,
            surface_format,
            size.width,
            size.height,
        );

        let hdr_texture = create_hdr_texture(&device, surface_format, size.width, size.height);
        let hdr_view = hdr_texture.create_view(&wgpu::TextureViewDescriptor::default());

        // ── 文件监听（`GEESE_WATCH=1`，由 `geese run --watch` 传入）──
        let watcher = if crate::hot_reload::watch_enabled_from_env() {
            let extra_dirs = scene_script_dirs(&project_root, &scene);
            match crate::hot_reload::ProjectWatcher::start_with_dirs(&project_root, &extra_dirs) {
                Ok(watcher) => {
                    log::info!(
                        "[hot-reload] 已启用文件监听：{}",
                        project_root.join("assets").display()
                    );
                    Some(watcher)
                }
                Err(err) => {
                    log::warn!("[hot-reload] 启用文件监听失败：{err}");
                    None
                }
            }
        } else {
            None
        };

        // ── 游戏内 UI：assets/ui/*.ui.json → GameUI HUD 层 ──
        let mut game_ui = ui::game_ui::GameUI::new(size.width as f32, size.height as f32);
        let ui_docs = ui::game_ui::doc::load_project_ui(&project_root);
        for (index, doc) in ui_docs.iter().enumerate() {
            game_ui.add_overlay(doc.to_overlay(&format!("ui{index}")));
        }
        log::info!(
            "[ui] 加载 {} 个 HUD 层（{} 个控件）",
            ui_docs.len(),
            ui_docs.iter().map(|doc| doc.widgets.len()).sum::<usize>()
        );
        let ui_font_atlas = ui::game_ui::font::FontAtlas::load_project(&project_root);
        let ui_renderer = render::UiRenderer::new(
            &device,
            &queue,
            surface_format,
            size.width.max(1),
            size.height.max(1),
        );

        // ── 地形 / 粒子运行时（按场景清单配置启用）──
        let terrain = terrain_def
            .as_ref()
            .map(|def| TerrainRuntime::new(&device, surface_format, def));
        let vfx = VfxRuntime::new(&device, surface_format, &vfx_defs);
        if terrain.is_some() {
            log::info!("[terrain] 运行时地形已启用");
        }
        if vfx.is_some() {
            log::info!("[vfx] 已加载 {} 个粒子发射器", vfx_defs.len());
        }

        // ── 音频运行时：rodio 初始化 + 场景音频自动播放 ──
        let mut audio_runtime = crate::audio_runtime::AudioRuntime::new(&project_root);
        audio_runtime.play_scene_clips(&audio_defs);

        Ok(Self {
            window,
            surface,
            device,
            queue,
            config,
            renderer,
            scene_renderer,
            scene,
            base_materials,
            physics,
            camera,
            depth_texture,
            depth_view,
            last_frame: Instant::now(),

            post_processing_enabled: true,
            post_pipeline,
            post_chain,
            hdr_texture,
            hdr_view,
            frame_index: 0,
            #[cfg(feature = "behaviors")]
            behaviors: crate::behaviors::BehaviorHost::new(Path::new(project_dir)),
            project_dir: project_root,
            scene_file: scene_file.to_string(),
            watcher,
            ui: game_ui,
            ui_renderer,
            ui_font_atlas,
            terrain,
            vfx,
            profiler_hud_enabled: std::env::var("GEESE_PROFILER_HUD")
                .ok()
                .is_some_and(|value| crate::hot_reload::parse_flag(&value)),
            fps: 0.0,
            frame_time_ms: 0.0,
            last_stats: render::RenderStats::default(),
            last_pass_timings: Vec::new(),
            audio_runtime,
        })
    }

    pub fn handle_resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);

        self.depth_texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        self.depth_view = self
            .depth_texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        // Rebuild HDR intermediate texture for post-processing.
        self.hdr_texture = create_hdr_texture(
            &self.device,
            self.config.format,
            width,
            height,
        );
        self.hdr_view = self
            .hdr_texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.post_pipeline.resize(&self.device, width, height);

        self.renderer
            .resize(&self.device, &self.queue, width, height, 0.1, 500.0);
        self.camera.update_aspect(width, height);
        self.ui.set_screen_size(width as f32, height as f32);
        self.ui_renderer
            .update_screen(&self.queue, width as f32, height as f32);
    }

    pub fn update(&mut self, dt: f32) {
        // 物理在独立线程：每个逻辑 tick 提交一次 step 请求（本路径没有物理命令）。
        let physics = self.physics.client();
        physics.request_step(dt);
        physics.commit_tick();
        // 事件组件：评估 → 消费触发事件（调试日志）→ flush 事件总线
        self.scene.evaluate_event_components();
        for (entity_id, response) in self.scene.drain_triggered_events() {
            log::debug!("[event] 实体 {entity_id} 触发响应 `{response}`");
        }
        if let Some(bus) = self.scene.event_bus.as_mut() {
            bus.flush();
        }
        // 粒子模拟
        if let Some(vfx) = self.vfx.as_mut() {
            vfx.update(dt);
        }
        // 音频：消费脚本排队的播放/停止命令 + 更新听者
        let listener_pos = self.camera.camera_position();
        self.audio_runtime.update_listener(listener_pos, [0.0, 0.0, -1.0]);
        self.audio_runtime.process_commands();
    }

    /// 在场景 NavMesh 上寻路（世界 XZ 坐标）；无 NavMesh / 不在网格内 / 不连通时返回 None。
    pub fn find_nav_path(&mut self, from: [f32; 2], to: [f32; 2]) -> Option<Vec<[f32; 2]>> {
        find_nav_path(&mut self.scene, from, to)
    }

    /// 记录一帧耗时（dt 秒），更新 FPS（EMA 平滑）与帧时间。
    pub fn record_frame_time(&mut self, dt: f32) {
        self.frame_time_ms = dt * 1000.0;
        if dt > 0.0 {
            let instant = 1.0 / dt;
            self.fps = if self.fps <= 0.0 {
                instant
            } else {
                self.fps * 0.9 + instant * 0.1
            };
        }
    }

    /// 切换 Profiler HUD（F3）。
    pub fn toggle_profiler_hud(&mut self) {
        self.profiler_hud_enabled = !self.profiler_hud_enabled;
        log::info!(
            "[profiler] HUD {}",
            if self.profiler_hud_enabled { "开启" } else { "关闭" }
        );
    }

    /// 往 DrawList 追加 Profiler HUD（FPS/帧时间/RenderStats/GPU pass 计时）。
    fn append_profiler_hud(&self, draw: &mut ui::game_ui::widget::DrawList) {
        use ui::game_ui::layout::Rect;
        let lines = profiler_hud_lines(
            self.fps,
            self.frame_time_ms,
            &self.last_stats,
            &self.last_pass_timings,
        );
        let line_height = 18.0;
        let panel = Rect::new(12.0, 12.0, 360.0, 12.0 + lines.len() as f32 * line_height);
        draw.fill_rect(panel, [0.0, 0.0, 0.0, 0.62]);
        draw.stroke_rect(panel, [0.35, 0.35, 0.42, 0.9], 1.0);
        for (index, line) in lines.iter().enumerate() {
            draw.draw_text(
                20.0,
                18.0 + index as f32 * line_height,
                line,
                14.0,
                [0.95, 0.98, 1.0, 1.0],
            );
        }
    }

    /// 轮询文件监听并应用热重载；返回是否需要强制重建 behavior 脚本。
    ///
    /// - 当前场景/模型/prefab 变化 → 重载整场景（保留相机状态，重建物理世界）；
    /// - 材质/贴图变化 → 从基准材质库重建材质库并清空渲染资源缓存；
    /// - `.py` 变化 → 返回 `true`，由事件循环重新实例化脚本。
    pub fn poll_hot_reload(&mut self) -> bool {
        let Some(watcher) = self.watcher.as_mut() else {
            return false;
        };
        let batch = watcher.poll(&self.scene_file);
        if batch.is_empty() {
            return false;
        }
        log::info!(
            "[hot-reload] 检测到变更：{}（材质={}，场景={}，脚本={}，UI={}）",
            batch.changed.join(", "),
            batch.materials,
            batch.scene,
            batch.scripts,
            batch.ui
        );
        let mut reset_scripts = false;
        if batch.scene {
            reset_scripts = self.reload_scene();
        } else if batch.materials {
            self.reload_materials();
        }
        if batch.ui {
            self.reload_ui();
        }
        reset_scripts || batch.scripts
    }

    /// UI 热重载：重新读取 `<project>/assets/ui/*.ui.json` 并重建 HUD 层。
    fn reload_ui(&mut self) {
        let width = self.config.width as f32;
        let height = self.config.height as f32;
        let mut ui = ui::game_ui::GameUI::new(width, height);
        let docs = ui::game_ui::doc::load_project_ui(&self.project_dir);
        for (index, doc) in docs.iter().enumerate() {
            ui.add_overlay(doc.to_overlay(&format!("ui{index}")));
        }
        self.ui = ui;
        log::info!("[hot-reload] UI 已重载：{} 个 HUD 层", docs.len());
    }

    /// 材质热重载：从基准材质库（glTF + 内置）重新应用 `.material.json` 补丁与贴图槽。
    fn reload_materials(&mut self) {
        match build_project_materials(&self.base_materials, &self.project_dir) {
            Ok((library, report, textures)) => {
                self.scene.materials = library;
                self.scene_renderer =
                    SceneRenderer::new(material_asset::default_material(&self.scene.materials));
                // 贴图句柄可能复用旧下标：整表清空，下一帧按新材质重新上传。
                self.renderer.clear_resource_cache();
                log::info!(
                    "[hot-reload] 材质已重载：覆盖 {} 个、新增 {} 个；贴图加载 {} 个，失败 {} 个",
                    report.patched,
                    report.added,
                    textures.loaded,
                    textures.failed
                );
            }
            Err(err) => {
                log::error!("[hot-reload] 材质重载失败（保留旧材质）：{err}");
            }
        }
    }

    /// 场景热重载：重新从磁盘加载当前场景与材质；相机状态保留，失败保留旧场景。
    ///
    /// 返回 `true` 表示场景已替换（调用方需要重建 behavior 脚本）。
    fn reload_scene(&mut self) -> bool {
        match load_project_scene(&self.project_dir, &self.scene_file) {
            Ok(loaded) => {
                self.scene = loaded.scene;
                self.base_materials = loaded.base_materials;
                self.scene_renderer = loaded.scene_renderer;
                self.terrain = loaded
                    .terrain
                    .as_ref()
                    .map(|def| TerrainRuntime::new(&self.device, self.config.format, def));
                self.vfx = VfxRuntime::new(&self.device, self.config.format, &loaded.vfx);
                self.audio_runtime.stop_all();
                self.audio_runtime.play_scene_clips(&loaded.audio);
                // 物理线程 / 世界跟随新场景重建（相机/窗口状态不动）。
                self.physics = PhysicsService::spawn([0.0, -9.81, 0.0]);
                self.renderer.clear_resource_cache();
                log::info!(
                    "[hot-reload] 场景已重载：{} 个对象，{} 个节点（相机状态保留）",
                    self.scene.objects().len(),
                    self.scene.nodes.len()
                );
                true
            }
            Err(err) => {
                log::error!("[hot-reload] 场景重载失败（保留旧场景）：{err}");
                false
            }
        }
    }

    pub fn render(&mut self) -> Result<(), wgpu::SurfaceError> {
        let frustum = self.camera.frustum();
        let queue: RenderQueue<'_> = self
            .scene
            .render_queue(&self.scene_renderer, Some(&frustum));
        self.last_stats = queue.stats;

        self.renderer
            .update_camera(&self.queue, self.camera.view_projection(), self.camera.camera_position());

        let ambient = [0.05, 0.05, 0.08];
        let lights: Vec<Light> = vec![
            Light::directional([-0.3, -1.0, -0.5], [1.0, 0.95, 0.85], 1.2),
        ];
        self.renderer.update_lights(&self.queue, ambient, &lights);

        self.renderer
            .prepare(&self.device, &self.queue, &self.scene.materials, &queue);

        let output = self.surface.get_current_texture()?;
        let surface_view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("game_encoder"),
            });

        let camera_position = self.camera.camera_position();
        let view_projection = self.camera.view_projection();
        let inverse_view_projection = self.camera.inverse_view_projection();
        let target_view = if self.post_processing_enabled {
            &self.hdr_view
        } else {
            &surface_view
        };

        // ── 场景：post 时写 HDR 中间目标，否则直出 surface ──
        self.renderer.render(
            &self.device,
            &mut encoder,
            target_view,
            Some(&self.depth_view),
        );

        // ── 地形 / 粒子：写同一颜色目标与深度，参与后处理 ──
        if let Some(terrain) = self.terrain.as_mut() {
            terrain.frame(
                &self.device,
                &self.queue,
                &mut encoder,
                target_view,
                &self.depth_view,
                camera_position,
                view_projection,
                inverse_view_projection,
            );
        }
        if let Some(vfx) = self.vfx.as_mut() {
            vfx.render(
                &self.queue,
                &mut encoder,
                target_view,
                &self.depth_view,
                camera_position,
                view_projection,
                inverse_view_projection,
            );
        }

        if self.post_processing_enabled {
            // ── Post-process: HDR → surface ───────────────────────────────
            let post_uniform = build_post_uniform(&self.post_chain, self.frame_index);
            self.post_pipeline.process(
                &self.device,
                &self.queue,
                &mut encoder,
                &self.hdr_view,
                &surface_view,
                &post_uniform,
            );
        }

        // ── UI overlay：2D HUD 盖在最终 surface（post/直出结果）上 ──
        self.draw_ui(&mut encoder, &surface_view);

        self.queue.submit(std::iter::once(encoder.finish()));
        output.present();
        // Profiler HUD 开启时回读本帧 GPU pass 计时（提交后 map + poll）。
        if self.profiler_hud_enabled {
            let timings = self.renderer.collect_profiler(&self.device, &self.queue);
            if !timings.is_empty() {
                self.last_pass_timings = timings;
            }
        }
        self.frame_index = self.frame_index.wrapping_add(1);

        Ok(())
    }

    /// 构建本帧 UI 网格并叠画到 `target`（无深度、alpha 混合、`LoadOp::Load`）。
    fn draw_ui(&mut self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView) {
        let mut draw_list = ui::game_ui::widget::DrawList::new();
        draw_list.append(self.ui.draw());
        if self.profiler_hud_enabled {
            self.append_profiler_hud(&mut draw_list);
        }
        let mesh = ui::game_ui::render::build_ui_mesh(&draw_list, &mut self.ui_font_atlas);
        if self.ui_font_atlas.take_dirty() {
            self.ui_renderer.upload_atlas(
                &self.device,
                &self.queue,
                self.ui_font_atlas.width(),
                self.ui_font_atlas.height(),
                self.ui_font_atlas.pixels(),
            );
        }
        let vertices: Vec<render::UiVertex> = mesh
            .vertices
            .iter()
            .map(|vertex| render::UiVertex {
                position: vertex.position,
                uv: vertex.uv,
                color: vertex.color,
            })
            .collect();
        self.ui_renderer
            .upload_mesh(&self.device, &self.queue, &vertices, &mesh.indices);
        self.ui_renderer.update_screen(
            &self.queue,
            self.config.width as f32,
            self.config.height as f32,
        );
        if !self.ui_renderer.has_draw() {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ui overlay pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        self.ui_renderer.draw(&mut pass);
    }
}

// ---------------------------------------------------------------------------
// 辅助函数：创建后处理 HDR 中间纹理
// ---------------------------------------------------------------------------

/// 创建用于后处理的 HDR 中间渲染目标纹理。
///
/// 场景先渲染到此纹理，再由 `PostProcessPipeline::process()` 进行
/// Bloom + Tonemap 合成后输出到 surface。
fn create_hdr_texture(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("post_hdr_intermediate"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

// ---------------------------------------------------------------------------
// 平台无关的事件循环
// ---------------------------------------------------------------------------

/// 运行游戏事件循环。此函数消耗 [`EventLoop`]，在桌面平台永不返回。
///
/// # 参数
/// - `event_loop`: 已构建的 winit 事件循环（桌面用 `EventLoop::new()`，
///   Android 用 `EventLoopBuilder::new().with_android_app(app).build()`）
/// - `window`: 游戏窗口
/// - `project_dir`: 项目目录路径
/// - `scene_file`: 场景文件路径（相对于 project_dir）
/// 退出前让所有脚本跑一次 `end()`；出错按约定打日志并让进程以非零码退出。
#[cfg(feature = "behaviors")]
fn shutdown_behaviors(state: &mut GameState) {
    if state.behaviors.is_empty() {
        return;
    }
    let policy = state.behaviors.error_policy();
    if let Err(error) = pyo3::Python::with_gil(|py| state.behaviors.end(py)) {
        log::error!("[behavior] end() 出错：{error}");
        if policy == crate::behaviors::ScriptErrorPolicy::Exit {
            std::process::exit(1);
        }
    }
}

#[cfg(not(feature = "behaviors"))]
fn shutdown_behaviors(_state: &mut GameState) {}

pub fn run_event_loop(
    event_loop: EventLoop<()>,
    window: winit::window::Window,
    project_dir: &str,
    scene_file: &str,
) {
    crate::preview::run_preview(event_loop, window, project_dir, scene_file);
}

/// 旧单线程实现（桌面预览已改走 [`run_event_loop`] 的三线程 preview 路径；
/// 保留给 iOS / WASM stub 引用的 `GameState` 编译兼容）。
#[allow(dead_code)]
fn legacy_run_event_loop(
    event_loop: EventLoop<()>,
    window: winit::window::Window,
    project_dir: &str,
    scene_file: &str,
) {
    let project_dir = project_dir.to_string();
    let scene_file = scene_file.to_string();

    // behavior 脚本用 pyo3：显式初始化解释器（`extension-module` 模式不会自动初始化）。
    #[cfg(feature = "behaviors")]
    pyo3::prepare_freethreaded_python();

    let mut state = pollster::block_on(GameState::new(window, &project_dir, &scene_file))
        .expect("Failed to initialize game");

    // 输入状态
    let mut keys_pressed = std::collections::HashSet::new();
    let mut mouse_delta = (0.0f32, 0.0f32);
    let mut cursor_grabbed = false;
    // 游戏内 UI 指针状态（物理像素；与 surface / GameUI 屏幕尺寸一致）
    let mut cursor_position = (0.0f32, 0.0f32);
    let mut ui_pointer_down = false;
    let mut ui_just_pressed = false;
    let mut ui_just_released = false;

    #[allow(deprecated)]
    let _ = event_loop.run(move |event, window_target| {
        window_target.set_control_flow(ControlFlow::Poll);

        match event {
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::CloseRequested => {
                    shutdown_behaviors(&mut state);
                    window_target.exit();
                }
                WindowEvent::Resized(size) => {
                    state.handle_resize(size.width, size.height);
                }
                WindowEvent::KeyboardInput {
                    event: KeyEvent {
                        physical_key: PhysicalKey::Code(key_code),
                        state: element_state,
                        ..
                    },
                    ..
                } => {
                    let pressed = element_state == ElementState::Pressed;
                    match key_code {
                        KeyCode::Escape => {
                            shutdown_behaviors(&mut state);
                            window_target.exit();
                        }
                        KeyCode::F3 => {
                            if pressed {
                                state.toggle_profiler_hud();
                            }
                        }
                        _ => {
                            if pressed {
                                keys_pressed.insert(key_code);
                            } else {
                                keys_pressed.remove(&key_code);
                            }
                        }
                    }
                }
                WindowEvent::CursorEntered { .. } => {
                    cursor_grabbed = true;
                }
                WindowEvent::CursorMoved { position, .. } => {
                    cursor_position = (position.x as f32, position.y as f32);
                }
                WindowEvent::MouseInput {
                    state: element_state,
                    button: winit::event::MouseButton::Left,
                    ..
                } => {
                    let pressed = element_state == ElementState::Pressed;
                    if pressed && !ui_pointer_down {
                        ui_just_pressed = true;
                    }
                    if !pressed && ui_pointer_down {
                        ui_just_released = true;
                    }
                    ui_pointer_down = pressed;
                }
                _ => {}
            },
            Event::DeviceEvent { event, .. } => {
                if let DeviceEvent::MouseMotion { delta } = event {
                    if cursor_grabbed {
                        mouse_delta.0 += delta.0 as f32;
                        mouse_delta.1 += delta.1 as f32;
                    }
                }
            }
            Event::AboutToWait => {
                // ── 每帧更新 ──
                let now = Instant::now();
                let dt = (now - state.last_frame).as_secs_f32().min(0.1);
                state.last_frame = now;
                state.record_frame_time(dt);

                // 文件监听（`geese run --watch`）：材质/场景立即重载；脚本改动需要重建 behavior。
                let scripts_dirty = state.poll_hot_reload();
                #[cfg(not(feature = "behaviors"))]
                let _ = scripts_dirty;

                // 游戏内 UI：输入快照 → update（layout 在本帧内完成，render 时 draw）
                let ui_input = ui::game_ui::widget::GameInput {
                    pointer_x: cursor_position.0,
                    pointer_y: cursor_position.1,
                    just_pressed: ui_just_pressed,
                    just_released: ui_just_released,
                    pressed: ui_pointer_down,
                };
                state.ui.update(dt, &ui_input);
                ui_just_pressed = false;
                ui_just_released = false;

                // 摄像机输入——路由到当前模式
                const MOVE_SPEED: f32 = 5.0;
                match state.camera.active_mode() {
                    CameraMode::Fps { .. } => {
                        if keys_pressed.contains(&KeyCode::KeyW) { state.camera.move_forward(MOVE_SPEED * dt); }
                        if keys_pressed.contains(&KeyCode::KeyS) { state.camera.move_forward(-MOVE_SPEED * dt); }
                        if keys_pressed.contains(&KeyCode::KeyA) { state.camera.move_right(-MOVE_SPEED * dt); }
                        if keys_pressed.contains(&KeyCode::KeyD) { state.camera.move_right(MOVE_SPEED * dt); }
                        if mouse_delta.0 != 0.0 || mouse_delta.1 != 0.0 {
                            state.camera.rotate_fps(mouse_delta.0, mouse_delta.1);
                        }
                    }
                    CameraMode::Orbit { .. } => {
                        if mouse_delta.0 != 0.0 || mouse_delta.1 != 0.0 {
                            state.camera.orbit(mouse_delta.0, mouse_delta.1);
                        }
                        if keys_pressed.contains(&KeyCode::KeyW) { state.camera.pan(0.0, 5.0 * dt); }
                        if keys_pressed.contains(&KeyCode::KeyS) { state.camera.pan(0.0, -5.0 * dt); }
                        if keys_pressed.contains(&KeyCode::KeyA) { state.camera.pan(-5.0 * dt, 0.0); }
                        if keys_pressed.contains(&KeyCode::KeyD) { state.camera.pan(5.0 * dt, 0.0); }
                    }
                    CameraMode::TopDown { .. } => {
                        if keys_pressed.contains(&KeyCode::KeyW) { state.camera.topdown_pan(0.0, 5.0 * dt); }
                        if keys_pressed.contains(&KeyCode::KeyS) { state.camera.topdown_pan(0.0, -5.0 * dt); }
                        if keys_pressed.contains(&KeyCode::KeyA) { state.camera.topdown_pan(-5.0 * dt, 0.0); }
                        if keys_pressed.contains(&KeyCode::KeyD) { state.camera.topdown_pan(5.0 * dt, 0.0); }
                    }
                }
                mouse_delta = (0.0, 0.0);

                // ── behavior 脚本：场景里的脚本集合变了就重建，然后每帧 update ──
                #[cfg(feature = "behaviors")]
                {
                    let exit_on_error = state.behaviors.exits_on_error();
                    let GameState { behaviors, scene, .. } = &mut state;
                    let outcome = pyo3::Python::with_gil(|py| -> pyo3::PyResult<bool> {
                        if scripts_dirty {
                            behaviors.reload(py, scene)?;
                        } else {
                            behaviors.sync(py, scene)?;
                        }
                        if behaviors.is_empty() {
                            return Ok(false);
                        }
                        behaviors.update(py, scene, dt)?;
                        Ok(true)
                    });
                    match outcome {
                        // 脚本改的是节点的局部变换，得重算世界矩阵后才会生效
                        Ok(true) => scene.update_world_transforms(),
                        Ok(false) => {}
                        Err(error) => {
                            log::error!("[behavior] {error}");
                            if exit_on_error {
                                std::process::exit(1);
                            }
                        }
                    }
                }

                // 物理
                state.update(dt);

                // 渲染
                match state.render() {
                    Ok(()) => {}
                    Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                        let size = state.window.inner_size();
                        state.handle_resize(size.width, size.height);
                    }
                    Err(wgpu::SurfaceError::OutOfMemory) => window_target.exit(),
                    Err(wgpu::SurfaceError::Timeout) => {} // 重试下一帧
                }
            }
            _ => {}
        }
    });
}

// ---------------------------------------------------------------------------
// Android 入口
// ---------------------------------------------------------------------------

#[cfg(target_os = "android")]
use winit::platform::android::EventLoopBuilderExtAndroid;

/// Android NativeActivity 入口，由 android.app.NativeActivity 在专用线程上调用。
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("geese_game"),
    );

    let project_dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| ".".to_string());
    let scene_file = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "assets/scenes/default.scene.json".to_string());

    use winit::event_loop::EventLoop;
    use winit::window::WindowAttributes;

    let mut event_loop_builder = EventLoop::builder();
    event_loop_builder.with_android_app(app);
    let event_loop = event_loop_builder.build().unwrap();

    let window = event_loop
        .create_window(WindowAttributes::default().with_title("Geese Game"))
        .unwrap();

    run_event_loop(event_loop, window, &project_dir, &scene_file);
}

// ---------------------------------------------------------------------------
// C FFI 入口（供 ctypes / --direct 模式调用）
// ---------------------------------------------------------------------------

/// 启动 Python 游戏的高级 Rust API。
///
/// 初始化 CPython 解释器，将 `<project_path>/game` 加入 `sys.path`，
/// 然后委托给 [`python_runtime::run_game`] 执行完整的游戏循环
/// （wgpu 渲染 + Render Graph + 物理 + Python 脚本更新）。
///
/// 此函数永不返回（内部消耗 winit EventLoop）。
#[cfg(feature = "python-runtime")]
pub fn launch_python_game(
    project_path: &str,
    module_name: &str,
    class_name: &str,
    title: &str,
    width: u32,
    height: u32,
) {
    use pyo3::types::{PyAnyMethods, PyListMethods};

    // 运行时日志（控制台 + <project>/.geese/log/latest.ndjson）；重复调用安全
    crate::logging::init(std::path::Path::new(project_path));

    // 初始化 Python 解释器（多次调用安全）
    pyo3::prepare_freethreaded_python();

    #[cfg(feature = "behaviors")]
    crate::behaviors::set_project_root(std::path::Path::new(project_path));

    // 将 <project_path>/game 加入 sys.path
    pyo3::Python::with_gil(|py| {
        let sys = py.import("sys").expect("failed to import sys");
        let path = sys
            .getattr("path")
            .expect("sys.path missing");
        let path = path.downcast::<pyo3::types::PyList>()
            .expect("sys.path is not a list");
        let game_dir = format!(
            "{}{}game",
            project_path,
            std::path::MAIN_SEPARATOR
        );
        path.insert(0, game_dir.as_str()).expect("failed to prepend to sys.path");
    });

    // 启动游戏循环
    pyo3::Python::with_gil(|py| {
        python_runtime::run_game(
            module_name,
            class_name,
            title,
            width,
            height,
            py,
        )
        .expect("run_game failed");
    });
}

/// C-compatible entry point for launching a Python game via ctypes.
///
/// This function initialises the CPython interpreter (via pyo3), adds
/// `<project_path>/game` to `sys.path`, and then delegates to
/// [`python_runtime::run_game`].
///
/// # Safety
/// All pointer parameters must be valid, NUL-terminated UTF-8 strings.
#[cfg(feature = "python-runtime")]
#[unsafe(no_mangle)]
pub extern "C" fn run_game_rust(
    project_path: *const std::ffi::c_char,
    module_name: *const std::ffi::c_char,
    class_name: *const std::ffi::c_char,
    title: *const std::ffi::c_char,
    width: i32,
    height: i32,
) {
    use std::ffi::CStr;

    let project_path = unsafe { CStr::from_ptr(project_path) }
        .to_str().expect("project_path is not valid UTF-8");
    let module_name = unsafe { CStr::from_ptr(module_name) }
        .to_str().expect("module_name is not valid UTF-8");
    let class_name = unsafe { CStr::from_ptr(class_name) }
        .to_str().expect("class_name is not valid UTF-8");
    let title = unsafe { CStr::from_ptr(title) }
        .to_str().expect("title is not valid UTF-8");

    launch_python_game(project_path, module_name, class_name, title, width as u32, height as u32);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use terrain::TileLoader;

    fn temp_project(tag: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("game_runtime_hot_reload_{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("assets/materials")).unwrap();
        fs::create_dir_all(dir.join("assets/textures")).unwrap();
        dir
    }

    fn write_cooked_texture(project: &Path, source_rel: &str, out_rel: &str, pixels: Vec<u8>) {
        use asset::cooked::{
            CookEntry, CookKind, CookManifest, CookedTexture, GtexFormat, MipLevel, encode_gtex,
            MANIFEST_VERSION,
        };
        // 源文件内容只用于哈希；cooked 清单命中且哈希一致时不会解码源图。
        let source_bytes = b"fake-source-image";
        fs::write(project.join(source_rel), source_bytes).unwrap();
        let gtex = CookedTexture {
            width: 1,
            height: 1,
            format: GtexFormat::Rgba8UnormSrgb,
            mips: vec![MipLevel {
                width: 1,
                height: 1,
                data: pixels,
            }],
        };
        let out_path = project.join(out_rel);
        fs::create_dir_all(out_path.parent().unwrap()).unwrap();
        fs::write(&out_path, encode_gtex(&gtex)).unwrap();
        let manifest = CookManifest {
            version: MANIFEST_VERSION,
            entries: vec![CookEntry {
                source: source_rel.to_string(),
                kind: CookKind::Texture,
                source_hash: asset::cook::content_hash(source_bytes),
                settings_hash: "s".to_string(),
                outputs: vec![out_rel.to_string()],
            }],
        };
        manifest
            .save_if_changed(&asset::cooked::manifest_path(project))
            .unwrap();
    }

    #[test]
    fn script_dirs_collects_existing_declared_parents() {
        let project = temp_project("script_dirs");
        fs::create_dir_all(project.join("logic/ui")).unwrap();
        let dirs = script_dirs_for_paths(
            &project,
            ["logic/ui/hud.py", "missing/dir/none.py"].into_iter(),
        );
        assert_eq!(dirs.len(), 1, "只收集存在的目录：{dirs:?}");
        assert_eq!(dirs[0], project.join("logic/ui"));
        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn material_rebuild_applies_patch_and_restores_base_when_slot_removed() {
        let project = temp_project("materials");
        let base = material_asset::builtin_materials().unwrap();

        let texture_json = r#"{
            "version": 2, "name": "default",
            "roughness": 0.77,
            "textures": { "base_color": { "path": "assets/textures/a.png", "color_space": "srgb" } }
        }"#;
        fs::write(
            project.join("assets/materials/default.material.json"),
            texture_json,
        )
        .unwrap();
        write_cooked_texture(
            &project,
            "assets/textures/a.png",
            ".geese/cooked/assets/textures/a.gtex",
            vec![9, 8, 7, 255],
        );

        let (library, report, textures) = build_project_materials(&base, &project).unwrap();
        assert_eq!(report.patched, 1);
        assert_eq!(
            textures,
            material::MaterialTextureReport {
                loaded: 1,
                failed: 0
            }
        );
        let default = material_asset::default_material(&library);
        assert_eq!(default.roughness_factor, 0.77);
        let handle = default.base_color_texture.expect("贴图槽应绑定句柄");
        assert_eq!(
            library.texture(handle).unwrap().pixels,
            vec![9, 8, 7, 255]
        );

        // 删掉贴图槽再重建：从基准库起步 → 句柄回到 None，不留旧贴图
        let plain_json = r#"{ "version": 2, "name": "default", "roughness": 0.2 }"#;
        fs::write(
            project.join("assets/materials/default.material.json"),
            plain_json,
        )
        .unwrap();
        let (library2, _, textures2) = build_project_materials(&base, &project).unwrap();
        let default2 = material_asset::default_material(&library2);
        assert_eq!(default2.roughness_factor, 0.2);
        assert_eq!(default2.base_color_texture, None);
        assert!(library2.textures.is_empty(), "重建后不应残留旧纹理");
        assert_eq!(textures2.loaded, 0);

        fs::remove_dir_all(&project).ok();
    }

    /// 离屏渲染一帧 UI（矩形 + 文本），读回像素验证真的画出来了。
    /// 无可用 GPU 适配器时直接跳过（不把 CI 环境卡死）。
    #[test]
    fn ui_offscreen_render_draws_rect_and_text() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });
        let Some(adapter) = pollster::block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: false,
            },
        )) else {
            return;
        };
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("ui test device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::default(),
            },
            None,
        )) else {
            return;
        };

        let width = 256u32;
        let height = 128u32;
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ui test target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut ui_renderer = render::UiRenderer::new(&device, &queue, format, width, height);

        let project = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("ui_offscreen");
        let mut atlas = ui::game_ui::font::FontAtlas::load_project(&project);
        let mesh = {
            let mut draw = ui::game_ui::widget::DrawList::new();
            draw.fill_rect(
                ui::game_ui::layout::Rect::new(8.0, 8.0, 60.0, 30.0),
                [1.0, 0.0, 0.0, 1.0],
            );
            draw.draw_text(8.0, 48.0, "UI 文本 OK", 20.0, [1.0, 1.0, 1.0, 1.0]);
            ui::game_ui::render::build_ui_mesh(&draw, &mut atlas)
        };
        ui_renderer.upload_atlas(&device, &queue, atlas.width(), atlas.height(), atlas.pixels());
        let vertices: Vec<render::UiVertex> = mesh
            .vertices
            .iter()
            .map(|v| render::UiVertex {
                position: v.position,
                uv: v.uv,
                color: v.color,
            })
            .collect();
        ui_renderer.upload_mesh(&device, &queue, &vertices, &mesh.indices);
        assert!(ui_renderer.has_draw());

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ui test encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ui test pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            ui_renderer.draw(&mut pass);
        }
        let bytes_per_row = width * 4;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ui test readback"),
            size: (bytes_per_row * height) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::ImageCopyTexture {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::ImageCopyBuffer {
                buffer: &readback,
                layout: wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(std::iter::once(encoder.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let _ = device.poll(wgpu::Maintain::Wait);
        rx.recv().unwrap().unwrap();
        let data = slice.get_mapped_range();
        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * width + x) * 4) as usize;
            [data[i], data[i + 1], data[i + 2], data[i + 3]]
        };

        // 红矩形中心
        let red = pixel(20, 20);
        assert!(red[0] > 200 && red[1] < 40 && red[2] < 40, "红矩形像素：{red:?}");
        // 远处背景（清屏黑）
        let bg = pixel(250, 5);
        assert!(bg[0] < 10 && bg[1] < 10 && bg[2] < 10, "背景像素：{bg:?}");
        // 文本区域：有字体时应出现非黑像素（白字抗锯齿）
        if atlas.has_font() {
            let mut bright = 0;
            for y in 44..80 {
                for x in 8..160 {
                    let p = pixel(x, y);
                    if p[0] > 60 || p[1] > 60 || p[2] > 60 {
                        bright += 1;
                    }
                }
            }
            assert!(bright > 20, "文本应有可见像素，实际只有 {bright}");
        }
        drop(data);
        readback.unmap();
    }

    #[test]
    fn terrain_loader_tiles_are_continuous() {
        let tile_size = 64.0f32;
        let grid = 17u32;
        let mut loader = ProceduralTileLoader {
            grid,
            cell_size: tile_size / (grid - 1) as f32,
            tile_size,
            height_scale: 1.5,
        };
        let left = loader.load(terrain::TileCoord::new(0, 0)).unwrap();
        let right = loader.load(terrain::TileCoord::new(1, 0)).unwrap();
        assert_eq!(left.heightmap.width, grid);
        assert_eq!(right.world_origin, [tile_size, 0.0]);
        // 相邻 tile 的共享边高度必须一致（全局高度函数）
        for j in 0..grid {
            let a = left.heightmap.get(grid - 1, j);
            let b = right.heightmap.get(0, j);
            assert!((a - b).abs() < 1e-4, "j={j}: {a} vs {b}");
        }
        assert!(left.heightmap.data.iter().any(|h| h.abs() > 1e-3), "地形应有起伏");
    }

    #[test]
    fn vfx_defs_build_particle_system_and_emit() {
        let defs = vec![scene::manifest::VfxEmitterDef {
            origin: [0.0, 1.0, 0.0],
            rate_per_second: Some(100.0),
            lifetime: Some(1.0),
            shape: Some(scene::manifest::VfxShapeDef::Sphere { radius: 0.5 }),
            speed: Some([0.5, 1.5]),
            start_color: Some([1.0, 0.5, 0.0, 1.0]),
            end_color: None,
            start_size: Some(0.2),
            end_size: None,
            gravity: Some([0.0, -1.0, 0.0]),
            max_particles: Some(64),
        }];
        let mut system = build_particle_system(&defs);
        assert_eq!(system.emitters.len(), 1);
        assert_eq!(system.emitters[0].max_particles, 64);
        assert!((system.emitters[0].start_size - 0.2).abs() < 1e-6);
        for _ in 0..10 {
            system.tick(0.05);
        }
        assert!(system.alive_count() > 0, "发射器应产生粒子");
    }

    #[test]
    fn profiler_hud_lines_include_fps_stats_and_passes() {
        let stats = render::RenderStats {
            draw_calls: 3,
            vertices: 120,
            indices: 180,
            missing_materials: 1,
        };
        let timings = vec![
            render::PassTiming { name: "shadow".into(), duration_ms: 0.5 },
            render::PassTiming { name: "forward+".into(), duration_ms: 2.25 },
        ];
        let lines = profiler_hud_lines(59.5, 16.8, &stats, &timings);
        assert_eq!(lines.len(), 4);
        assert!(lines[0].contains("FPS 59.5") && lines[0].contains("16.80 ms"));
        assert!(lines[1].contains("Draw 3") && lines[1].contains("MissingMat 1"));
        assert!(lines[2].contains("GPU shadow: 0.50 ms"));
        assert!(lines[3].contains("GPU forward+: 2.25 ms"));

        let no_gpu = profiler_hud_lines(0.0, 0.0, &stats, &[]);
        assert_eq!(no_gpu.len(), 3);
        assert!(no_gpu[2].contains("n/a"));
    }

    #[test]
    fn navmesh_path_finds_route_on_plane() {
        let mut manifest = scene::manifest::SceneManifest::empty("nav");
        manifest.objects.push(scene::manifest::SceneObjectDef {
            id: None,
            parent: None,
            object_type: "plane".into(),
            position: [0.0, 0.0, 0.0],
            scale: [10.0, 1.0, 10.0],
            color: [0.5, 0.5, 0.5],
            rotation_euler: None,
            tag: None,
            physics: None,
            navmesh: None,
            character_controller: None,
            script: Vec::new(),
            events: None,
            _body_kind: None,
        });
        let mut scene = scene::loader::load_scene_from_manifest(&manifest, ".", 100, 4, None)
            .expect("加载平面场景失败");
        scene.ensure_navmesh();
        assert!(scene.navmesh.is_some(), "平面应能构建导航网格");
        let path = find_nav_path(&mut scene, [-3.0, -1.0], [3.0, 1.0])
            .expect("平面两点间应可寻路");
        assert!(path.len() >= 2, "路径应包含起点与终点：{path:?}");
        assert_eq!(path.first().copied(), Some([-3.0, -1.0]));
        assert_eq!(path.last().copied(), Some([3.0, 1.0]));
    }
    /// 无头离屏渲染回归：加载 `tests/assets` 里的基础场景，渲染一帧与基线像素比较。
    /// 无 GPU 适配器时跳过；`GEESE_UPDATE_GOLDEN=1` 时重写基线。
    #[test]
    fn headless_scene_render_matches_golden() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let scene_dir = repo_root.join("tests/assets/scenes");
        let manifest_path = scene_dir.join("basic.scene.json");
        let manifest_text = fs::read_to_string(&manifest_path)
            .unwrap_or_else(|err| panic!("读取 {} 失败：{err}", manifest_path.display()));
        let manifest: scene::manifest::SceneManifest =
            serde_json::from_str(&manifest_text).expect("解析测试场景失败");
        let base = scene_dir.to_string_lossy().to_string();
        let scene = scene::loader::load_scene_from_manifest(&manifest, &base, 100, 8, None)
            .expect("加载测试场景失败");
        assert!(scene.objects().len() >= 2, "测试场景应包含模型和立方体对象");

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });
        let Some(adapter) = pollster::block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: false,
            },
        )) else {
            return;
        };
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("golden test device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::default(),
            },
            None,
        )) else {
            return;
        };

        let width = 128u32;
        let height = 96u32;
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let depth_format = wgpu::TextureFormat::Depth32Float;

        let camera = camera::Camera::new(
            camera::CameraMode::Orbit {
                yaw: -0.7,
                pitch: 0.35,
                focal_point: cgmath::Point3::new(0.4, 0.4, 0.0),
                distance: 3.2,
                min_distance: 0.5,
                max_distance: 50.0,
            },
            width as f32 / height as f32,
        );
        let mut lights: Vec<Light> = manifest
            .environment
            .directional_lights
            .iter()
            .map(|light| {
                Light::directional(light.direction, light.color, light.intensity)
            })
            .collect();
        if lights.is_empty() {
            lights.push(Light::directional([-0.5, -1.0, -0.5], [1.0, 1.0, 1.0], 1.5));
        }

        let scene_renderer =
            render::SceneRenderer::new(material_asset::default_material(&scene.materials));
        let render_queue = scene.render_queue(&scene_renderer, None);
        let mut renderer = render::WgpuSceneRenderer::new(
            &device,
            &queue,
            render::WgpuSceneRendererDescriptor::forward_plus(format, width, height),
        );
        renderer.update_camera(
            &queue,
            camera.view_projection_raw(),
            camera.camera_position_raw(),
        );
        renderer.update_lights(&queue, manifest.environment.ambient, &lights);
        renderer.prepare(&device, &queue, &scene.materials, &render_queue);

        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("golden target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("golden depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: depth_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("golden encoder"),
        });
        renderer.render(&device, &mut encoder, &view, Some(&depth_view));

        let bytes_per_row = width * 4;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("golden readback"),
            size: (bytes_per_row * height) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::ImageCopyTexture {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::ImageCopyBuffer {
                buffer: &readback,
                layout: wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(std::iter::once(encoder.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let _ = device.poll(wgpu::Maintain::Wait);
        rx.recv().unwrap().unwrap();
        let pixels = {
            let data = slice.get_mapped_range();
            data.to_vec()
        };
        drop(slice);
        readback.unmap();

        let golden_path = repo_root.join("tests/golden/basic_128x96.rgba");
        let update = std::env::var("GEESE_UPDATE_GOLDEN")
            .ok()
            .is_some_and(|value| crate::hot_reload::parse_flag(&value));
        if update || !golden_path.is_file() {
            if update {
                fs::write(&golden_path, &pixels).expect("写 golden 基线失败");
                return;
            }
            panic!(
                "缺少 golden 基线 {}；用 GEESE_UPDATE_GOLDEN=1 生成",
                golden_path.display()
            );
        }
        let baseline = fs::read(&golden_path).expect("读 golden 基线失败");
        assert_eq!(baseline.len(), pixels.len(), "基线尺寸不匹配");

        let mut total_diff: u64 = 0;
        let mut big_diff_pixels = 0usize;
        for (now, base) in pixels.chunks_exact(4).zip(baseline.chunks_exact(4)) {
            let mut max_diff = 0i32;
            for channel in 0..4 {
                let diff = (now[channel] as i32 - base[channel] as i32).abs();
                total_diff += diff as u64;
                max_diff = max_diff.max(diff);
            }
            if max_diff > 24 {
                big_diff_pixels += 1;
            }
        }
        let mean_diff = total_diff as f64 / pixels.len() as f64;
        assert!(
            mean_diff < 3.0,
            "离屏渲染与基线平均像素差过大：{mean_diff:.3}（>3.0）"
        );
        assert!(
            big_diff_pixels as f64 / (width * height) as f64 <= 0.02,
            "离屏渲染差异像素过多：{big_diff_pixels}/{}",
            width * height
        );

        // 画面不能只有清屏背景：统计与角落背景差 > 20 的像素占比
        let corner = [pixels[0], pixels[1], pixels[2]];
        let varied = pixels
            .chunks_exact(4)
            .filter(|p| {
                (p[0] as i32 - corner[0] as i32).abs() > 20
                    || (p[1] as i32 - corner[1] as i32).abs() > 20
                    || (p[2] as i32 - corner[2] as i32).abs() > 20
            })
            .count();
        assert!(
            varied as f64 / (width * height) as f64 > 0.03,
            "测试场景几乎没画出东西（非背景像素 {varied}/{}）",
            width * height
        );
    }

}
