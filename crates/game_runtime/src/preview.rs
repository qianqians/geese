//! 原生预览路径（`geese_game [project] [scene]`）的多线程运行时。
//!
//! ```text
//! 主线程（winit 事件泵）── 输入/resize ──▶ 逻辑线程
//!                                                 │                 │
//!                                                 │    最新 PreviewFrame（自包含）
//!                                                 ▼                 ▼
//!                                        渲染线程（wgpu）◀─────────┘
//! 逻辑线程独占：Scene / Camera / GameUI / FontAtlas /
//!   TerrainStreamer + TileLoader / ParticleSystem / BehaviorHost / AudioRuntime /
//!   热重载 watcher / PhysicsClient
//! 渲染线程独占：Device / Queue / Surface / WgpuSceneRenderer /
//!   UiRenderer / GpuTerrainRenderer / GpuParticleRenderer / 后处理
//! ```
//!
//! 和 `python_runtime` 的区别：预览帧还带 UI 网格与字体图集、当前地形 tile 快照
//! 和粒子快照。地形 tile 用 `Arc<TerrainTile>` 缓存，UI 图集用 `Arc` 共享，
//! 所以「只保留最新一帧」的邮箱也不会丢失需要上传的内容——每份快照都是自包含的。
//!
//! `AudioRuntime`（rodio 的 OutputStream 不跨线程）与其它逻辑状态一样，在逻辑
//! 线程里创建、更新、销毁；Python 脚本的音频命令队列仍由它每 tick 消费。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use camera::CameraMode;
use config::{ConfigRenderingPath, EngineConfig};
use terrain::TileLoader;
use winit::event::{DeviceEvent, ElementState, Event, KeyEvent, WindowEvent};
use winit::event_loop::{ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};

use crate::frame::{FrameExtractor, FrameSnapshot};
use crate::{create_hdr_texture, GameCamera, LoadedProjectScene};

/// 预览逻辑 tick 步长（秒）。与渲染帧率解耦。
const PREVIEW_DT: f32 = 1.0 / 60.0;

// ───────────────────────────────────────────────────────────────────────────
// 逻辑线程命令 / 音频请求
// ───────────────────────────────────────────────────────────────────────────

pub(crate) enum PreviewLogicCommand {
    Key { code: KeyCode, pressed: bool },
    MouseMotion { dx: f32, dy: f32 },
    CursorEntered,
    CursorMoved { x: f32, y: f32 },
    MouseLeft { pressed: bool },
    ToggleProfiler,
    Resize { width: u32, height: u32 },
    Exit,
}

// ───────────────────────────────────────────────────────────────────────────
// 渲染反馈（渲染线程 → 逻辑线程，给 Profiler HUD 用）
// ───────────────────────────────────────────────────────────────────────────

#[derive(Clone, Default)]
pub(crate) struct RenderFeedback {
    pub fps: f32,
    pub frame_time_ms: f32,
    pub pass_timings: Vec<render::PassTiming>,
}

pub(crate) struct FeedbackCell {
    inner: Mutex<RenderFeedback>,
}

impl FeedbackCell {
    fn new() -> Self {
        Self {
            inner: Mutex::new(RenderFeedback::default()),
        }
    }

    /// 渲染线程每画完一帧发布实际帧间隔；GPU 计时为空时保留旧值。
    fn publish(&self, fps: f32, frame_time_ms: f32, pass_timings: Vec<render::PassTiming>) {
        let mut feedback = self.inner.lock().unwrap();
        feedback.fps = fps;
        feedback.frame_time_ms = frame_time_ms;
        if !pass_timings.is_empty() {
            feedback.pass_timings = pass_timings;
        }
    }

    fn read(&self) -> RenderFeedback {
        self.inner.lock().unwrap().clone()
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 逻辑 → 渲染快照
// ───────────────────────────────────────────────────────────────────────────

/// 字体图集的整张 RGBA8 上传（只在图集变脏时重建，Arc 共享）。
pub(crate) struct UiAtlasUpload {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// 逻辑线程构建好的 UI 网格快照。
pub(crate) struct UiFrame {
    pub width: f32,
    pub height: f32,
    pub vertices: Vec<render::UiVertex>,
    pub indices: Vec<u32>,
    /// 当前图集；`generation` 变化时渲染线程才上传。
    pub atlas: Option<Arc<UiAtlasUpload>>,
    pub atlas_generation: u64,
}

/// 当前活跃地形 tile 的完整快照（tile 用 Arc 共享，renderer 只对新增 coord 建 GPU 资源）。
pub(crate) struct TerrainFrame {
    pub cell_size: f32,
    pub active: Vec<(terrain::TileCoord, u8)>,
    pub tiles: Vec<Arc<terrain::TerrainTile>>,
}

pub(crate) struct PreviewFrame {
    pub scene: FrameSnapshot,
    pub ui: UiFrame,
    pub terrain: Option<TerrainFrame>,
    /// 当前存活粒子（自包含；渲染线程写 instance buffer）。
    pub particles: Vec<vfx::Particle>,
    /// 材质/场景重建后自增：渲染线程看到变化清空 GpuResourceCache。
    pub asset_generation: u64,
    /// 地形配置代际：渲染线程重建 GpuTerrainRenderer。
    pub terrain_generation: u64,
    pub terrain_enabled: bool,
    pub vfx_enabled: bool,
    pub profiler_hud_enabled: bool,
}

/// 最新一帧 PreviewFrame 的邮箱。
struct PreviewMailbox {
    latest: Mutex<Option<Arc<PreviewFrame>>>,
}

impl PreviewMailbox {
    fn new() -> Self {
        Self {
            latest: Mutex::new(None),
        }
    }

    fn store(&self, frame: Arc<PreviewFrame>) {
        *self.latest.lock().unwrap() = Some(frame);
    }

    fn load(&self) -> Option<Arc<PreviewFrame>> {
        self.latest.lock().unwrap().clone()
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 地形逻辑状态（CPU 侧，逻辑线程独占）
// ───────────────────────────────────────────────────────────────────────────

struct TerrainLogic {
    streamer: terrain::TerrainStreamer,
    loader: crate::ProceduralTileLoader,
    tiles: HashMap<terrain::TileCoord, Arc<terrain::TerrainTile>>,
}

impl TerrainLogic {
    fn new(def: &scene::manifest::TerrainDef) -> Self {
        let tile_size = def.tile_size.max(2.0);
        let grid = def.grid.max(2);
        let cell_size = tile_size / (grid - 1) as f32;
        let loader = crate::ProceduralTileLoader {
            grid,
            cell_size,
            tile_size,
            height_scale: def.height_scale,
        };
        let streamer =
            terrain::TerrainStreamer::new(tile_size, def.view_radius_tiles.max(0), def.max_lod);
        Self {
            streamer,
            loader,
            tiles: HashMap::new(),
        }
    }

    /// 按相机位置流式加载，返回活跃 tile 的完整快照（新增 tile 在此加载数据）。
    fn update(&mut self, camera_position: [f32; 3]) -> TerrainFrame {
        self.streamer
            .update([camera_position[0], camera_position[2]], &mut self.loader);
        let active: Vec<(terrain::TileCoord, u8)> = self
            .streamer
            .active_tiles()
            .map(|(coord, lod)| (*coord, *lod))
            .collect();
        let active_set: HashSet<terrain::TileCoord> =
            active.iter().map(|(coord, _)| *coord).collect();
        // 不再活跃的 tile 数据可以丢；渲染线程按 active 列表自己移除 GPU 资源。
        self.tiles.retain(|coord, _| active_set.contains(coord));
        for &(coord, lod) in &active {
            if !self.tiles.contains_key(&coord) {
                if let Some(mut tile) = self.loader.load(coord) {
                    tile.lod = lod;
                    self.tiles.insert(coord, Arc::new(tile));
                }
            }
        }
        let tiles: Vec<Arc<terrain::TerrainTile>> = active
            .iter()
            .filter_map(|(coord, _)| self.tiles.get(coord).cloned())
            .collect();
        TerrainFrame {
            cell_size: self.loader.cell_size,
            active,
            tiles,
        }
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 逻辑线程状态
// ───────────────────────────────────────────────────────────────────────────

struct PreviewLogic {
    project_dir: PathBuf,
    scene_file: String,
    scene: scene::Scene,
    scene_renderer: render::SceneRenderer,
    camera: GameCamera,
    base_materials: material::MaterialLibrary,
    /// 材质库快照（只在加载/材质重载时 clone 一次，避免每 tick 拷贝贴图）。
    materials_arc: Arc<material::MaterialLibrary>,
    physics: physics::PhysicsService,
    #[cfg(feature = "behaviors")]
    behaviors: crate::behaviors::BehaviorHost,
    ui: ui::game_ui::GameUI,
    ui_font_atlas: ui::game_ui::font::FontAtlas,
    ui_screen: (f32, f32),
    watcher: Option<crate::hot_reload::ProjectWatcher>,
    terrain: Option<TerrainLogic>,
    vfx: Option<vfx::ParticleSystem>,
    asset_generation: u64,
    terrain_generation: u64,
    extractor: FrameExtractor,
    profiler_hud_enabled: bool,
    fps: f32,
    frame_time_ms: f32,
    last_stats: render::RenderStats,
    last_pass_timings: Vec<render::PassTiming>,
    atlas_upload: Option<Arc<UiAtlasUpload>>,
    atlas_generation: u64,
    // 输入（沿用旧主循环的语义，但归逻辑线程）
    keys_pressed: HashSet<KeyCode>,
    mouse_delta: (f32, f32),
    cursor_grabbed: bool,
    cursor_position: (f32, f32),
    ui_pointer_down: bool,
    ui_just_pressed: bool,
    ui_just_released: bool,
    audio_runtime: crate::audio_runtime::AudioRuntime,
    feedback: Arc<FeedbackCell>,
}

impl PreviewLogic {
    fn new(
        project_dir: &str,
        scene_file: &str,
        width: u32,
        height: u32,
        feedback: Arc<FeedbackCell>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let project_root = PathBuf::from(project_dir);
        let LoadedProjectScene {
            scene,
            base_materials,
            scene_renderer,
            terrain: terrain_def,
            vfx: vfx_defs,
            audio: audio_defs,
        } = crate::load_project_scene(&project_root, scene_file)?;

        let physics = physics::PhysicsService::spawn([0.0, -9.81, 0.0]);
        let camera = GameCamera::new(width as f32 / height.max(1) as f32);

        // 文件监听（`GEESE_WATCH=1`）——watcher 归逻辑线程，热重载也在逻辑线程做。
        let watcher = if crate::hot_reload::watch_enabled_from_env() {
            let extra_dirs = crate::scene_script_dirs(&project_root, &scene);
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

        // UI：GameUI + FontAtlas 归逻辑线程；渲染线程只拿网格/图集快照。
        let mut ui = ui::game_ui::GameUI::new(width as f32, height as f32);
        let ui_docs = ui::game_ui::doc::load_project_ui(&project_root);
        for (index, doc) in ui_docs.iter().enumerate() {
            ui.add_overlay(doc.to_overlay(&format!("ui{index}")));
        }
        log::info!(
            "[ui] 加载 {} 个 HUD 层（{} 个控件）",
            ui_docs.len(),
            ui_docs.iter().map(|doc| doc.widgets.len()).sum::<usize>()
        );
        let ui_font_atlas = ui::game_ui::font::FontAtlas::load_project(&project_root);

        let terrain = terrain_def.as_ref().map(TerrainLogic::new);
        let vfx = if vfx_defs.is_empty() {
            None
        } else {
            Some(crate::build_particle_system(&vfx_defs))
        };
        if terrain.is_some() {
            log::info!("[terrain] 运行时地形已启用");
        }
        if vfx.is_some() {
            log::info!("[vfx] 已加载 {} 个粒子发射器", vfx_defs.len());
        }

        // 音频运行时（rodio / OutputStream 不跨线程）：在逻辑线程里创建、更新、销毁。
        let mut audio_runtime = crate::audio_runtime::AudioRuntime::new(&project_root);
        audio_runtime.play_scene_clips(&audio_defs);

        let materials_arc = Arc::new(scene.materials.clone());

        Ok(Self {
            project_dir: project_root,
            scene_file: scene_file.to_string(),
            scene,
            scene_renderer,
            camera,
            base_materials,
            materials_arc,
            physics,
            #[cfg(feature = "behaviors")]
            behaviors: crate::behaviors::BehaviorHost::new(Path::new(project_dir)),
            ui,
            ui_font_atlas,
            ui_screen: (width as f32, height as f32),
            watcher,
            terrain,
            vfx,
            asset_generation: 0,
            terrain_generation: 0,
            extractor: FrameExtractor::new(),
            profiler_hud_enabled: std::env::var("GEESE_PROFILER_HUD")
                .ok()
                .is_some_and(|value| crate::hot_reload::parse_flag(&value)),
            fps: 0.0,
            frame_time_ms: 0.0,
            last_stats: render::RenderStats::default(),
            last_pass_timings: Vec::new(),
            atlas_upload: None,
            atlas_generation: 0,
            keys_pressed: HashSet::new(),
            mouse_delta: (0.0, 0.0),
            cursor_grabbed: false,
            cursor_position: (0.0, 0.0),
            ui_pointer_down: false,
            ui_just_pressed: false,
            ui_just_released: false,
            audio_runtime,
            feedback,
        })
    }

    fn toggle_profiler_hud(&mut self) {
        self.profiler_hud_enabled = !self.profiler_hud_enabled;
        log::info!(
            "[profiler] HUD {}",
            if self.profiler_hud_enabled { "开启" } else { "关闭" }
        );
    }

    /// 往 DrawList 追加 Profiler HUD（FPS/帧时间/RenderStats/GPU pass 计时）。
    fn append_profiler_hud(&self, draw: &mut ui::game_ui::widget::DrawList) {
        use ui::game_ui::layout::Rect;
        let lines = crate::profiler_hud_lines(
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
    fn poll_hot_reload(&mut self) -> bool {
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
        let (width, height) = self.ui_screen;
        let mut ui = ui::game_ui::GameUI::new(width, height);
        let docs = ui::game_ui::doc::load_project_ui(&self.project_dir);
        for (index, doc) in docs.iter().enumerate() {
            ui.add_overlay(doc.to_overlay(&format!("ui{index}")));
        }
        self.ui = ui;
        log::info!("[hot-reload] UI 已重载：{} 个 HUD 层", docs.len());
    }

    /// 材质热重载：从基准材质库重新应用 `.material.json` 补丁与贴图槽。
    fn reload_materials(&mut self) {
        match crate::build_project_materials(&self.base_materials, &self.project_dir) {
            Ok((library, report, textures)) => {
                self.scene.materials = library;
                self.scene_renderer = render::SceneRenderer::new(
                    material::asset::default_material(&self.scene.materials),
                );
                self.materials_arc = Arc::new(self.scene.materials.clone());
                // 渲染线程看到 asset_generation 变化会清空 GpuResourceCache。
                self.asset_generation = self.asset_generation.wrapping_add(1);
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
    fn reload_scene(&mut self) -> bool {
        match crate::load_project_scene(&self.project_dir, &self.scene_file) {
            Ok(loaded) => {
                let LoadedProjectScene {
                    scene,
                    base_materials,
                    scene_renderer,
                    terrain,
                    vfx,
                    audio,
                } = loaded;
                self.scene = scene;
                self.base_materials = base_materials;
                self.scene_renderer = scene_renderer;
                self.materials_arc = Arc::new(self.scene.materials.clone());
                self.terrain = terrain.as_ref().map(TerrainLogic::new);
                self.vfx = if vfx.is_empty() {
                    None
                } else {
                    Some(crate::build_particle_system(&vfx))
                };
                self.audio_runtime.stop_all();
                self.audio_runtime.play_scene_clips(&audio);
                // 物理线程 / 世界跟随新场景重建（相机/窗口状态不动）。
                self.physics = physics::PhysicsService::spawn([0.0, -9.81, 0.0]);
                self.asset_generation = self.asset_generation.wrapping_add(1);
                self.terrain_generation = self.terrain_generation.wrapping_add(1);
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

    /// 构建本 tick 的 UI 快照（逻辑线程里跑布局、字形与顶点生成）。
    fn build_ui_frame(&mut self) -> UiFrame {
        let mut draw_list = ui::game_ui::widget::DrawList::new();
        draw_list.append(self.ui.draw());
        if self.profiler_hud_enabled {
            self.append_profiler_hud(&mut draw_list);
        }
        let mesh = ui::game_ui::render::build_ui_mesh(&draw_list, &mut self.ui_font_atlas);
        if self.ui_font_atlas.take_dirty() {
            self.atlas_generation = self.atlas_generation.wrapping_add(1);
            self.atlas_upload = Some(Arc::new(UiAtlasUpload {
                width: self.ui_font_atlas.width(),
                height: self.ui_font_atlas.height(),
                pixels: self.ui_font_atlas.pixels().to_vec(),
            }));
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
        UiFrame {
            width: self.ui_screen.0,
            height: self.ui_screen.1,
            vertices,
            indices: mesh.indices,
            atlas: self.atlas_upload.clone(),
            atlas_generation: self.atlas_generation,
        }
    }

    fn tick(&mut self, mailbox: &PreviewMailbox) {
        // 渲染反馈（fps / GPU pass 计时）给 Profiler HUD。
        let feedback = self.feedback.read();
        self.fps = feedback.fps;
        self.frame_time_ms = feedback.frame_time_ms;
        if !feedback.pass_timings.is_empty() {
            self.last_pass_timings = feedback.pass_timings;
        }

        // 文件监听（`geese run --watch`）：材质/场景立即重载；脚本改动需要重建 behavior。
        let scripts_dirty = self.poll_hot_reload();

        // 游戏内 UI：输入快照 → update（layout 在本 tick 内完成，UI 网格本 tick 构建）。
        let ui_input = ui::game_ui::widget::GameInput {
            pointer_x: self.cursor_position.0,
            pointer_y: self.cursor_position.1,
            just_pressed: self.ui_just_pressed,
            just_released: self.ui_just_released,
            pressed: self.ui_pointer_down,
        };
        self.ui.update(PREVIEW_DT, &ui_input);
        self.ui_just_pressed = false;
        self.ui_just_released = false;

        // 摄像机输入——路由到当前模式。
        const MOVE_SPEED: f32 = 5.0;
        match self.camera.active_mode() {
            CameraMode::Fps { .. } => {
                if self.keys_pressed.contains(&KeyCode::KeyW) {
                    self.camera.move_forward(MOVE_SPEED * PREVIEW_DT);
                }
                if self.keys_pressed.contains(&KeyCode::KeyS) {
                    self.camera.move_forward(-MOVE_SPEED * PREVIEW_DT);
                }
                if self.keys_pressed.contains(&KeyCode::KeyA) {
                    self.camera.move_right(-MOVE_SPEED * PREVIEW_DT);
                }
                if self.keys_pressed.contains(&KeyCode::KeyD) {
                    self.camera.move_right(MOVE_SPEED * PREVIEW_DT);
                }
                if self.mouse_delta.0 != 0.0 || self.mouse_delta.1 != 0.0 {
                    self.camera.rotate_fps(self.mouse_delta.0, self.mouse_delta.1);
                }
            }
            CameraMode::Orbit { .. } => {
                if self.mouse_delta.0 != 0.0 || self.mouse_delta.1 != 0.0 {
                    self.camera.orbit(self.mouse_delta.0, self.mouse_delta.1);
                }
                if self.keys_pressed.contains(&KeyCode::KeyW) {
                    self.camera.pan(0.0, 5.0 * PREVIEW_DT);
                }
                if self.keys_pressed.contains(&KeyCode::KeyS) {
                    self.camera.pan(0.0, -5.0 * PREVIEW_DT);
                }
                if self.keys_pressed.contains(&KeyCode::KeyA) {
                    self.camera.pan(-5.0 * PREVIEW_DT, 0.0);
                }
                if self.keys_pressed.contains(&KeyCode::KeyD) {
                    self.camera.pan(5.0 * PREVIEW_DT, 0.0);
                }
            }
            CameraMode::TopDown { .. } => {
                if self.keys_pressed.contains(&KeyCode::KeyW) {
                    self.camera.topdown_pan(0.0, 5.0 * PREVIEW_DT);
                }
                if self.keys_pressed.contains(&KeyCode::KeyS) {
                    self.camera.topdown_pan(0.0, -5.0 * PREVIEW_DT);
                }
                if self.keys_pressed.contains(&KeyCode::KeyA) {
                    self.camera.topdown_pan(-5.0 * PREVIEW_DT, 0.0);
                }
                if self.keys_pressed.contains(&KeyCode::KeyD) {
                    self.camera.topdown_pan(5.0 * PREVIEW_DT, 0.0);
                }
            }
        }
        self.mouse_delta = (0.0, 0.0);

        // ── behavior 脚本：场景里的脚本集合变了就重建，然后每 tick update ──
        #[cfg(feature = "behaviors")]
        {
            let update_scene = {
                let PreviewLogic {
                    behaviors, scene, ..
                } = &mut *self;
                let exit_on_error = behaviors.exits_on_error();
                let outcome = pyo3::Python::with_gil(|py| -> pyo3::PyResult<bool> {
                    if scripts_dirty {
                        behaviors.reload(py, scene)?;
                    } else {
                        behaviors.sync(py, scene)?;
                    }
                    if behaviors.is_empty() {
                        return Ok(false);
                    }
                    behaviors.update(py, scene, PREVIEW_DT)?;
                    Ok(true)
                });
                match outcome {
                    Ok(true) => true,
                    Ok(false) => false,
                    Err(error) => {
                        log::error!("[behavior] {error}");
                        if exit_on_error {
                            std::process::exit(1);
                        }
                        false
                    }
                }
            };
            if update_scene {
                self.scene.update_world_transforms();
            }
        }
        #[cfg(not(feature = "behaviors"))]
        let _ = scripts_dirty;

        // 物理（独立线程）：每 tick 提交一次 step 请求。
        let physics = self.physics.client();
        physics.request_step(PREVIEW_DT);
        physics.commit_tick();

        // 事件组件：评估 → 消费触发事件（调试日志）→ flush 事件总线。
        self.scene.evaluate_event_components();
        for (entity_id, response) in self.scene.drain_triggered_events() {
            log::debug!("[event] 实体 {entity_id} 触发响应 `{response}`");
        }
        if let Some(bus) = self.scene.event_bus.as_mut() {
            bus.flush();
        }

        // 粒子模拟（CPU 侧归逻辑线程）。
        if let Some(vfx) = self.vfx.as_mut() {
            vfx.tick(PREVIEW_DT);
        }

        // 音频：听者位置 + 消费脚本排队的播放/停止命令。
        let listener_pos = self.camera.camera_position();
        self.audio_runtime
            .update_listener(listener_pos, [0.0, 0.0, -1.0]);
        self.audio_runtime.process_commands();

        // 场景快照（与旧 render() 相同的固定灯光；材质库用 Arc 共享）。
        let ambient = [0.05, 0.05, 0.08];
        let lights = vec![render::Light::directional(
            [-0.3, -1.0, -0.5],
            [1.0, 0.95, 0.85],
            1.2,
        )];
        let scene = self.extractor.extract_with_materials(
            &self.scene,
            &mut self.scene_renderer,
            self.camera.inner(),
            lights,
            ambient,
            self.materials_arc.clone(),
        );
        self.last_stats = scene.stats;

        // UI 网格 + 字图集（Profiler HUD 用刚算出的 stats）。
        let ui = self.build_ui_frame();

        // 地形 tile 快照（流式加载在逻辑线程）。
        let terrain = self
            .terrain
            .as_mut()
            .map(|terrain| terrain.update(self.camera.camera_position()));

        // 粒子快照（只带活粒子）。
        let particles = self
            .vfx
            .as_ref()
            .map(|system| {
                system
                    .particles
                    .iter()
                    .filter(|particle| particle.is_alive())
                    .copied()
                    .collect()
            })
            .unwrap_or_default();

        let frame = PreviewFrame {
            scene,
            ui,
            terrain,
            particles,
            asset_generation: self.asset_generation,
            terrain_generation: self.terrain_generation,
            terrain_enabled: self.terrain.is_some(),
            vfx_enabled: self.vfx.is_some(),
            profiler_hud_enabled: self.profiler_hud_enabled,
        };
        mailbox.store(Arc::new(frame));
    }

    /// 退出前让 behavior 脚本跑一次 `end()`（错误策略与旧主循环一致）。
    fn shutdown(&mut self) {
        #[cfg(feature = "behaviors")]
        {
            if self.behaviors.is_empty() {
                return;
            }
            let policy = self.behaviors.error_policy();
            if let Err(error) = pyo3::Python::with_gil(|py| self.behaviors.end(py)) {
                log::error!("[behavior] end() 出错：{error}");
                if policy == crate::behaviors::ScriptErrorPolicy::Exit {
                    std::process::exit(1);
                }
            }
        }
    }
}

/// 把一条主线程命令应用到逻辑状态；返回 true 表示退出。
fn apply_logic_command(logic: &mut PreviewLogic, command: PreviewLogicCommand) -> bool {
    match command {
        PreviewLogicCommand::Key { code, pressed } => {
            if pressed {
                logic.keys_pressed.insert(code);
            } else {
                logic.keys_pressed.remove(&code);
            }
        }
        PreviewLogicCommand::MouseMotion { dx, dy } => {
            if logic.cursor_grabbed {
                logic.mouse_delta.0 += dx;
                logic.mouse_delta.1 += dy;
            }
        }
        PreviewLogicCommand::CursorEntered => {
            logic.cursor_grabbed = true;
        }
        PreviewLogicCommand::CursorMoved { x, y } => {
            logic.cursor_position = (x, y);
        }
        PreviewLogicCommand::MouseLeft { pressed } => {
            if pressed && !logic.ui_pointer_down {
                logic.ui_just_pressed = true;
            }
            if !pressed && logic.ui_pointer_down {
                logic.ui_just_released = true;
            }
            logic.ui_pointer_down = pressed;
        }
        PreviewLogicCommand::ToggleProfiler => logic.toggle_profiler_hud(),
        PreviewLogicCommand::Resize { width, height } => {
            if width > 0 && height > 0 {
                logic.camera.update_aspect(width, height);
                logic.ui.set_screen_size(width as f32, height as f32);
                logic.ui_screen = (width as f32, height as f32);
            }
        }
        PreviewLogicCommand::Exit => return true,
    }
    false
}

fn preview_logic_main(
    mut state: PreviewLogic,
    rx: Receiver<PreviewLogicCommand>,
    mailbox: Arc<PreviewMailbox>,
) {
    let tick_duration = Duration::from_secs_f32(PREVIEW_DT);
    let mut next_tick = Instant::now() + tick_duration;
    let mut exit = false;

    while !exit {
        loop {
            let now = Instant::now();
            if now >= next_tick {
                break;
            }
            match rx.recv_timeout(next_tick - now) {
                Ok(command) => {
                    if apply_logic_command(&mut state, command) {
                        exit = true;
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    exit = true;
                    break;
                }
            }
        }
        if exit {
            break;
        }
        while let Ok(command) = rx.try_recv() {
            if apply_logic_command(&mut state, command) {
                exit = true;
                break;
            }
        }
        if exit {
            break;
        }

        state.tick(&mailbox);

        next_tick += tick_duration;
        let now = Instant::now();
        if next_tick + tick_duration < now {
            next_tick = now + tick_duration;
        }
    }

    state.shutdown();
}

// ───────────────────────────────────────────────────────────────────────────
// 线程句柄
// ───────────────────────────────────────────────────────────────────────────

struct PreviewLogicThread {
    tx: Sender<PreviewLogicCommand>,
    mailbox: Arc<PreviewMailbox>,
    join: Option<JoinHandle<()>>,
}

impl PreviewLogicThread {
    fn spawn(
        project_dir: String,
        scene_file: String,
        width: u32,
        height: u32,
        feedback: Arc<FeedbackCell>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let mailbox = Arc::new(PreviewMailbox::new());
        let thread_mailbox = mailbox.clone();
        let join = std::thread::Builder::new()
            .name("geese-preview-logic".to_string())
            .spawn(move || {
                let state = match PreviewLogic::new(
                    &project_dir,
                    &scene_file,
                    width,
                    height,
                    feedback,
                ) {
                    Ok(state) => state,
                    Err(error) => {
                        log::error!("[preview] 逻辑初始化失败：{error}");
                        return;
                    }
                };
                preview_logic_main(state, rx, thread_mailbox);
            })
            .expect("failed to spawn preview logic thread");
        Self {
            tx,
            mailbox,
            join: Some(join),
        }
    }

    fn send(&self, command: PreviewLogicCommand) {
        let _ = self.tx.send(command);
    }

    fn snapshot(&self) -> Option<Arc<PreviewFrame>> {
        self.mailbox.load()
    }

    /// 与渲染线程共享的「最新快照」邮箱。
    fn mailbox(&self) -> Arc<PreviewMailbox> {
        self.mailbox.clone()
    }

    fn is_finished(&self) -> bool {
        self.join.as_ref().is_some_and(|join| join.is_finished())
    }

    fn shutdown(&mut self) {
        let Some(join) = self.join.take() else {
            return;
        };
        let _ = self.tx.send(PreviewLogicCommand::Exit);
        if join.join().is_err() {
            log::error!("[preview-logic] 逻辑线程 panic");
        }
    }
}

impl Drop for PreviewLogicThread {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum PreviewRenderCommand {
    Render,
    Resize { width: u32, height: u32 },
    Exit,
}

struct PreviewRenderThread {
    tx: SyncSender<PreviewRenderCommand>,
    join: Option<JoinHandle<()>>,
}

impl PreviewRenderThread {
    fn spawn(
        instance: wgpu::Instance,
        surface: wgpu::Surface<'static>,
        window: Arc<winit::window::Window>,
        mailbox: Arc<PreviewMailbox>,
        feedback: Arc<FeedbackCell>,
        project_dir: PathBuf,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel(4);
        let join = std::thread::Builder::new()
            .name("geese-preview-render".to_string())
            .spawn(move || {
                preview_render_main(instance, surface, window, mailbox, feedback, project_dir, rx);
            })
            .expect("failed to spawn preview render thread");
        Self {
            tx,
            join: Some(join),
        }
    }

    fn request_render(&self) -> bool {
        match self.tx.try_send(PreviewRenderCommand::Render) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
        }
    }

    fn resize(&self, width: u32, height: u32) {
        let _ = self
            .tx
            .send(PreviewRenderCommand::Resize { width, height });
    }

    fn is_finished(&self) -> bool {
        self.join.as_ref().is_some_and(|join| join.is_finished())
    }

    fn shutdown(&mut self) {
        let Some(join) = self.join.take() else {
            return;
        };
        let _ = self.tx.send(PreviewRenderCommand::Exit);
        if join.join().is_err() {
            log::error!("[preview-render] 渲染线程 panic");
        }
    }
}

impl Drop for PreviewRenderThread {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 渲染线程
// ───────────────────────────────────────────────────────────────────────────

struct PreviewRender {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    window: Arc<winit::window::Window>,
    renderer: render::WgpuSceneRenderer,
    post_processing_enabled: bool,
    post_pipeline: render::PostProcessPipeline,
    post_chain: render::PostChain,
    hdr_texture: wgpu::Texture,
    hdr_view: wgpu::TextureView,
    depth_texture: wgpu::Texture,
    depth_view: wgpu::TextureView,
    frame_index: u64,
    ui_renderer: render::UiRenderer,
    ui_last_atlas_generation: u64,
    terrain_renderer: Option<terrain::GpuTerrainRenderer>,
    terrain_generation: u64,
    vfx_renderer: Option<vfx::GpuParticleRenderer>,
    vfx_scratch: vfx::ParticleSystem,
    asset_generation: u64,
    feedback: Arc<FeedbackCell>,
    fps: f32,
    last_draw_at: Option<Instant>,
}

impl PreviewRender {
    fn new(
        instance: wgpu::Instance,
        surface: wgpu::Surface<'static>,
        window: Arc<winit::window::Window>,
        project_dir: &Path,
        feedback: Arc<FeedbackCell>,
    ) -> Self {
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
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
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("Game Device"),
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
            .find(|format| format.is_srgb())
            .unwrap_or(surface_caps.formats[0]);

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width,
            height,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: surface_caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let depth_texture = create_depth_texture(&device, width, height);
        let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());
        // 着色器源：工程 assets/shaders/ 是真源，缺失时从内嵌源落盘；热重载走 watcher。
        render::shader::init(Some(project_dir));

        let engine_config = EngineConfig::default();
        let renderer_desc = match engine_config.render.rendering_path {
            ConfigRenderingPath::ForwardPlus => {
                render::WgpuSceneRendererDescriptor::forward_plus(surface_format, width, height)
            }
            ConfigRenderingPath::DeferredPlus => {
                render::WgpuSceneRendererDescriptor::deferred_plus(surface_format, width, height)
            }
        };
        let renderer = render::WgpuSceneRenderer::new(&device, &queue, renderer_desc);

        let mut post_chain = render::PostChain::new();
        post_chain
            .push(render::PostEffect::aces(1.0))
            .push(render::PostEffect::bloom(1.0, 0.15));
        let post_pipeline =
            render::PostProcessPipeline::new(&device, &queue, surface_format, width, height);
        let hdr_texture = create_hdr_texture(&device, surface_format, width, height);
        let hdr_view = hdr_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let ui_renderer = render::UiRenderer::new(&device, &queue, surface_format, width, height);

        Self {
            device,
            queue,
            surface,
            config,
            window,
            renderer,
            post_processing_enabled: true,
            post_pipeline,
            post_chain,
            hdr_texture,
            hdr_view,
            depth_texture,
            depth_view,
            frame_index: 0,
            ui_renderer,
            ui_last_atlas_generation: 0,
            terrain_renderer: None,
            terrain_generation: 0,
            vfx_renderer: None,
            vfx_scratch: vfx::ParticleSystem::new(0),
            asset_generation: 0,
            feedback,
            fps: 0.0,
            last_draw_at: None,
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        self.depth_texture = create_depth_texture(&self.device, width, height);
        self.depth_view = self
            .depth_texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.hdr_texture = create_hdr_texture(&self.device, self.config.format, width, height);
        self.hdr_view = self
            .hdr_texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.post_pipeline.resize(&self.device, width, height);
        self.renderer
            .resize(&self.device, &self.queue, width, height, 0.1, 500.0);
    }

    /// 上传并叠画 UI 网格（无深度、alpha 混合、`LoadOp::Load`）。
    fn draw_ui_frame(
        &mut self,
        ui: &UiFrame,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
    ) {
        if let Some(atlas) = &ui.atlas {
            if ui.atlas_generation != self.ui_last_atlas_generation {
                self.ui_renderer.upload_atlas(
                    &self.device,
                    &self.queue,
                    atlas.width,
                    atlas.height,
                    &atlas.pixels,
                );
                self.ui_last_atlas_generation = ui.atlas_generation;
            }
        }
        self.ui_renderer
            .upload_mesh(&self.device, &self.queue, &ui.vertices, &ui.indices);
        self.ui_renderer.update_screen(&self.queue, ui.width, ui.height);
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

    fn render(&mut self, frame: &PreviewFrame) -> Result<(), wgpu::SurfaceError> {
        // 材质/场景重载：旧 GPU 资源缓存整表清掉。
        if frame.asset_generation != self.asset_generation {
            self.renderer.clear_resource_cache();
            self.asset_generation = frame.asset_generation;
        }

        let snapshot = &frame.scene;
        let render_queue = snapshot.render_queue();
        self.renderer
            .update_camera(&self.queue, snapshot.view_projection, snapshot.camera_position);
        self.renderer
            .update_lights(&self.queue, snapshot.ambient, &snapshot.lights);
        self.renderer
            .prepare(&self.device, &self.queue, &snapshot.materials, &render_queue);

        // 地形/粒子 GPU 渲染器按逻辑线程的启用状态与地形代际惰性重建。
        if !frame.terrain_enabled {
            self.terrain_renderer = None;
        } else if self.terrain_renderer.is_none()
            || self.terrain_generation != frame.terrain_generation
        {
            self.terrain_renderer = Some(terrain::GpuTerrainRenderer::new(
                &self.device,
                self.config.format,
                wgpu::TextureFormat::Depth32Float,
            ));
            self.terrain_generation = frame.terrain_generation;
        }
        if frame.vfx_enabled {
            if self.vfx_renderer.is_none() {
                self.vfx_renderer = Some(vfx::GpuParticleRenderer::new(
                    &self.device,
                    self.config.format,
                    wgpu::TextureFormat::Depth32Float,
                ));
            }
        } else {
            self.vfx_renderer = None;
        }

        let output = self.surface.get_current_texture()?;
        let surface_view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("game_encoder"),
            });

        let camera_position = snapshot.camera_position;
        let view_projection = snapshot.view_projection;
        let inverse_view_projection = snapshot.inverse_view_projection;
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
        if let (Some(terrain_renderer), Some(terrain_frame)) =
            (self.terrain_renderer.as_mut(), frame.terrain.as_ref())
        {
            let tiles: Vec<&terrain::TerrainTile> =
                terrain_frame.tiles.iter().map(|tile| tile.as_ref()).collect();
            terrain_renderer.update_snapshot(
                &self.device,
                &self.queue,
                &terrain_frame.active,
                &tiles,
                terrain_frame.cell_size,
            );
            terrain_renderer.update_camera(
                &self.queue,
                view_projection,
                inverse_view_projection,
                camera_position,
            );
            terrain_renderer.render(&mut encoder, target_view, &self.depth_view);
        }
        if let Some(vfx_renderer) = self.vfx_renderer.as_mut() {
            self.vfx_scratch.particles.clear();
            self.vfx_scratch.particles.extend_from_slice(&frame.particles);
            vfx_renderer.update_camera(
                &self.queue,
                view_projection,
                inverse_view_projection,
                camera_position,
            );
            vfx_renderer.prepare(&self.queue, &self.vfx_scratch);
            vfx_renderer.render(&mut encoder, target_view, &self.depth_view);
        }

        if self.post_processing_enabled {
            let post_uniform = render::build_post_uniform(&self.post_chain, self.frame_index);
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
        self.draw_ui_frame(&frame.ui, &mut encoder, &surface_view);

        self.queue.submit(std::iter::once(encoder.finish()));
        output.present();

        // Profiler HUD 开启时回读本帧 GPU pass 计时（提交后 map + poll）。
        let pass_timings = if frame.profiler_hud_enabled {
            self.renderer.collect_profiler(&self.device, &self.queue)
        } else {
            Vec::new()
        };
        // 渲染线程实测的帧间隔 → FPS（EMA）/ 帧时间。
        let now = Instant::now();
        if let Some(last) = self.last_draw_at {
            let dt = now.duration_since(last).as_secs_f32();
            if dt > 0.0 {
                let instant = 1.0 / dt;
                self.fps = if self.fps <= 0.0 {
                    instant
                } else {
                    self.fps * 0.9 + instant * 0.1
                };
            }
            self.feedback
                .publish(self.fps, now.duration_since(last).as_secs_f32() * 1000.0, pass_timings);
        }
        self.last_draw_at = Some(now);

        self.frame_index = self.frame_index.wrapping_add(1);
        Ok(())
    }
}

fn create_depth_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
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
    })
}

fn note_render_command(
    command: PreviewRenderCommand,
    want_render: &mut bool,
    pending_resize: &mut Option<(u32, u32)>,
    exit: &mut bool,
) {
    match command {
        PreviewRenderCommand::Render => *want_render = true,
        PreviewRenderCommand::Resize { width, height } => *pending_resize = Some((width, height)),
        PreviewRenderCommand::Exit => *exit = true,
    }
}

fn preview_render_main(
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    window: Arc<winit::window::Window>,
    mailbox: Arc<PreviewMailbox>,
    feedback: Arc<FeedbackCell>,
    project_dir: PathBuf,
    rx: Receiver<PreviewRenderCommand>,
) {
    let mut render = PreviewRender::new(instance, surface, window, &project_dir, feedback);
    let mut last_drawn_tick: Option<u64> = None;
    let mut minimized = false;

    loop {
        let Ok(first) = rx.recv() else {
            break;
        };
        let mut want_render = false;
        let mut pending_resize: Option<(u32, u32)> = None;
        let mut exit = false;
        note_render_command(first, &mut want_render, &mut pending_resize, &mut exit);
        while let Ok(command) = rx.try_recv() {
            note_render_command(command, &mut want_render, &mut pending_resize, &mut exit);
        }
        if exit {
            break;
        }

        let mut force_render = false;
        if let Some((width, height)) = pending_resize {
            if width == 0 || height == 0 {
                minimized = true;
            } else {
                minimized = false;
                render.resize(width, height);
                force_render = true;
            }
        }

        if !(want_render || force_render) || minimized {
            continue;
        }
        let Some(frame) = mailbox.load() else {
            continue;
        };
        if !force_render && last_drawn_tick == Some(frame.scene.tick) {
            continue;
        }

        match render.render(&frame) {
            Ok(()) => last_drawn_tick = Some(frame.scene.tick),
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                let size = render.window.inner_size();
                render.resize(size.width, size.height);
                last_drawn_tick = None;
            }
            Err(wgpu::SurfaceError::OutOfMemory) => break,
            Err(wgpu::SurfaceError::Timeout) => {}
        }
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 入口：主线程只做 winit 事件泵 + AudioRuntime
// ───────────────────────────────────────────────────────────────────────────

pub fn run_preview(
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

    let window = Arc::new(window);
    let size = window.inner_size();

    // window / surface 必须在主线程创建，再交给渲染线程（桌面平台二者都 Send）。
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..Default::default()
    });
    let surface = match instance.create_surface(window.clone()) {
        Ok(surface) => surface,
        Err(error) => {
            log::error!("[preview] 创建 surface 失败：{error}");
            return;
        }
    };

    let feedback = Arc::new(FeedbackCell::new());
    let logic = PreviewLogicThread::spawn(
        project_dir.clone(),
        scene_file,
        size.width,
        size.height,
        feedback.clone(),
    );

    let render = PreviewRenderThread::spawn(
        instance,
        surface,
        window.clone(),
        {
            // 逻辑线程与渲染线程共享同一个邮箱；用编译期可见的访问器拿 Arc。
            logic.mailbox()
        },
        feedback,
        PathBuf::from(&project_dir),
    );

    let mut last_sent_tick: Option<u64> = None;

    #[allow(deprecated)]
    let _ = event_loop.run(move |event, window_target| {
        window_target.set_control_flow(ControlFlow::Poll);

        match event {
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::CloseRequested => {
                    // 逻辑线程析构时会给 behavior end()。
                    window_target.exit();
                }
                WindowEvent::Resized(sz) => {
                    if sz.width == 0 || sz.height == 0 {
                        return;
                    }
                    logic.send(PreviewLogicCommand::Resize {
                        width: sz.width,
                        height: sz.height,
                    });
                    render.resize(sz.width, sz.height);
                }
                WindowEvent::KeyboardInput {
                    event:
                        KeyEvent {
                            physical_key: PhysicalKey::Code(key_code),
                            state: element_state,
                            ..
                        },
                    ..
                } => {
                    let pressed = element_state == ElementState::Pressed;
                    match key_code {
                        KeyCode::Escape => {
                            window_target.exit();
                        }
                        KeyCode::F3 => {
                            if pressed {
                                logic.send(PreviewLogicCommand::ToggleProfiler);
                            }
                        }
                        _ => {
                            logic.send(PreviewLogicCommand::Key {
                                code: key_code,
                                pressed,
                            });
                        }
                    }
                }
                WindowEvent::CursorEntered { .. } => {
                    logic.send(PreviewLogicCommand::CursorEntered);
                }
                WindowEvent::CursorMoved { position, .. } => {
                    logic.send(PreviewLogicCommand::CursorMoved {
                        x: position.x as f32,
                        y: position.y as f32,
                    });
                }
                WindowEvent::MouseInput {
                    state: element_state,
                    button: winit::event::MouseButton::Left,
                    ..
                } => {
                    logic.send(PreviewLogicCommand::MouseLeft {
                        pressed: element_state == ElementState::Pressed,
                    });
                }
                _ => {}
            },
            Event::DeviceEvent { event, .. } => {
                if let DeviceEvent::MouseMotion { delta } = event {
                    logic.send(PreviewLogicCommand::MouseMotion {
                        dx: delta.0 as f32,
                        dy: delta.1 as f32,
                    });
                }
            }
            Event::AboutToWait => {
                // 任一线程意外结束（panic / 初始化失败）：退出主循环。
                if logic.is_finished() || render.is_finished() {
                    window_target.exit();
                    return;
                }

                if let Some(frame) = logic.snapshot() {
                    let tick = frame.scene.tick;
                    if last_sent_tick != Some(tick) && render.request_render() {
                        last_sent_tick = Some(tick);
                    }
                }
            }
            _ => {}
        }
    });
}
