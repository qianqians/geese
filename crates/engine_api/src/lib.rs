//! geese 引擎的 Rust 接口层。
//!
//! 这里只定义跨子系统的稳定 trait 和数据传输对象，不依赖 PyO3、wgpu 或任何平台层。
//! `py_engine` 把这层接口包装成 Python 对象；`game_runtime` 为需要运行时的接口
//! （例如音频）提供具体实现。Python 只通过接口对象调用 Rust，而不直接接触子系统
//! 的内部状态。
//!
//! 约定：
//! - 所有接口都继承 [`IEngineInterface`]，可用 [`IEngineInterface::is_available`]
//!   判断当前进程是否接入了真实后端。
//! - 实体索引 / 句柄沿用现有引擎约定；无效参数返回 [`EngineError`]。
//! - 接口对象本身不拥有引擎状态：帧局部接口的生命周期与 `EngineBridge` 相同，
//!   只能在当前脚本回调期间使用。

use std::fmt;

/// 接口调用错误。Python 绑定统一转换为 `RuntimeError`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineError {
    /// 该接口在当前运行时没有接入后端。
    Unavailable(String),
    /// 参数或名称非法。
    InvalidArgument(String),
    /// 索引 / 句柄不存在。
    NotFound(String),
    /// 后端执行失败。
    Backend(String),
}

impl EngineError {
    pub fn unavailable(interface: &str) -> Self {
        Self::Unavailable(format!("{interface} is unavailable in this runtime"))
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::InvalidArgument(message.into())
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    pub fn backend(message: impl Into<String>) -> Self {
        Self::Backend(message.into())
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(message)
            | Self::InvalidArgument(message)
            | Self::NotFound(message)
            | Self::Backend(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for EngineError {}

pub type EngineResult<T> = Result<T, EngineError>;

/// 所有引擎接口的公共基类。
pub trait IEngineInterface: Send + Sync {
    /// 稳定的接口名，例如 `IPhysics`。
    fn interface_name(&self) -> &'static str;

    /// 当前进程是否接入了真实后端。
    fn is_available(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// 物理
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhysicsBodyKind {
    Dynamic,
    Fixed,
    KinematicPosition,
    KinematicVelocity,
}

impl PhysicsBodyKind {
    pub fn parse(name: &str) -> EngineResult<Self> {
        match name {
            "dynamic" => Ok(Self::Dynamic),
            "fixed" => Ok(Self::Fixed),
            "kinematic_position" => Ok(Self::KinematicPosition),
            "kinematic_velocity" => Ok(Self::KinematicVelocity),
            other => Err(EngineError::invalid(format!("unknown body kind: {other}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PhysicsShape {
    Cuboid { hx: f32, hy: f32, hz: f32 },
    Capsule { half_height: f32, radius: f32 },
    Ball { radius: f32 },
}

/// 物理世界接口。方法只把命令交给物理线程；位置/速度读取的是最近一份快照。
pub trait IPhysics: IEngineInterface {
    fn add_body(
        &self,
        kind: PhysicsBodyKind,
        position: [f32; 3],
        friction: f32,
        shape: PhysicsShape,
    ) -> EngineResult<u64>;
    fn remove_body(&self, handle: u64);
    fn apply_impulse(&self, handle: u64, impulse: [f32; 3]);
    fn get_position(&self, handle: u64) -> [f32; 3];
    fn set_translation(&self, handle: u64, position: [f32; 3]);
    fn set_linear_velocity(&self, handle: u64, velocity: [f32; 3]);
    fn get_linear_velocity(&self, handle: u64) -> [f32; 3];
    fn step(&self, dt: f32);
    fn check_ground(&self, handle: u64, half_height: f32, radius: f32) -> bool;
    fn set_gravity(&self, gravity: [f32; 3]);
}

// ---------------------------------------------------------------------------
// 窗口 / 输入（winit）
// ---------------------------------------------------------------------------

/// winit 事件循环送来的输入快照。按键名与现有 Python API 一致（如 `"Space"`、
/// `"W"`、`"LeftShift"`）。
pub trait IWinit: IEngineInterface {
    fn key_down(&self, key: &str) -> EngineResult<bool>;
    fn key_pressed(&self, key: &str) -> EngineResult<bool>;
    fn key_released(&self, key: &str) -> EngineResult<bool>;
    fn mouse_down(&self, button: &str) -> EngineResult<bool>;
    fn mouse_pressed(&self, button: &str) -> EngineResult<bool>;
    fn mouse_released(&self, button: &str) -> EngineResult<bool>;
    fn mouse_position(&self) -> [f32; 2];
    fn mouse_delta(&self) -> [f32; 2];
    fn scroll_delta(&self) -> [f32; 2];
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

/// 游戏 HUD 接口（与编辑器 egui 无关）。覆盖层 / 控件按名称定位。
pub trait IUI: IEngineInterface {
    fn overlay_names(&self) -> EngineResult<Vec<String>>;
    fn widget_ids(&self, overlay: &str) -> EngineResult<Vec<String>>;
    fn set_widget_visible(&self, overlay: &str, widget: &str, visible: bool) -> EngineResult<()>;
    fn set_overlay_visible(&self, overlay: &str, visible: bool) -> EngineResult<()>;
}

// ---------------------------------------------------------------------------
// 音频
// ---------------------------------------------------------------------------

/// 音频播放接口。命令入队后由音频运行时在拥有音频设备的线程消费。
pub trait IAudio: IEngineInterface {
    fn play(&self, path: &str, volume: f32, looping: bool, channel: &str) -> EngineResult<u64>;
    fn stop(&self, token: u64) -> EngineResult<()>;
}

// ---------------------------------------------------------------------------
// 网格 / 材质 / PBR
// ---------------------------------------------------------------------------

/// 全局网格注册表接口。构建函数返回网格索引。
pub trait IMesh: IEngineInterface {
    fn count(&self) -> usize;
    fn build_cube(&self, size: [f32; 3], material: usize) -> EngineResult<usize>;
    fn build_plane(&self, size: [f32; 2], material: usize) -> EngineResult<usize>;
    fn build_sphere(&self, radius: f32, segments: u32, material: usize) -> EngineResult<usize>;
    fn build_cylinder(
        &self,
        radius: f32,
        height: f32,
        segments: u32,
        material: usize,
    ) -> EngineResult<usize>;
    fn material_index(&self, mesh: usize) -> EngineResult<usize>;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PbrMaterial {
    pub base_color: [f32; 3],
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: [f32; 3],
}

/// 材质资源接口：创建、计数和名称查询。
pub trait IMaterial: IEngineInterface {
    fn create(
        &self,
        name: &str,
        base_color: [f32; 3],
        metallic: f32,
        roughness: f32,
    ) -> EngineResult<usize>;
    fn count(&self) -> usize;
    fn name(&self, material: usize) -> EngineResult<String>;
}

/// PBR 材质属性接口：读写 metallic / roughness / emissive 等因子。
pub trait IPbr: IEngineInterface {
    fn factors(&self, material: usize) -> EngineResult<PbrMaterial>;
    fn set_base_color(&self, material: usize, color: [f32; 3]) -> EngineResult<()>;
    fn set_metallic_roughness(
        &self,
        material: usize,
        metallic: f32,
        roughness: f32,
    ) -> EngineResult<()>;
    fn set_emissive(&self, material: usize, color: [f32; 3]) -> EngineResult<()>;
}

// ---------------------------------------------------------------------------
// 动画
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct AnimationClipInfo {
    pub name: String,
    pub duration: f32,
    pub channels: usize,
    pub markers: usize,
}

/// 动画资源接口。当前提供场景动画片段查询；播放由场景动画状态机驱动。
pub trait IAnimation: IEngineInterface {
    fn clip_count(&self) -> usize;
    fn clip_names(&self) -> Vec<String>;
    fn clip_info(&self, index: usize) -> EngineResult<AnimationClipInfo>;
}

// ---------------------------------------------------------------------------
// 相机 / 场景
// ---------------------------------------------------------------------------

pub trait ICamera: IEngineInterface {
    fn smooth_follow(&self, target: [f32; 3], speed: f32, dt: f32);
    fn set_orbit(&self, yaw: f32, pitch: f32, focal_point: [f32; 3], distance: f32);
    fn set_fov(&self, fov_degrees: f32);
    fn fov(&self) -> f32;
    fn position(&self) -> [f32; 3];
    fn view_projection(&self) -> [[f32; 4]; 4];
}

/// 场景对象与节点接口。对象创建时从全局网格表复制网格数据。
pub trait IScene: IEngineInterface {
    fn add_static(
        &self,
        mesh: usize,
        material: Option<usize>,
        translation: [f32; 3],
        scale: [f32; 3],
    ) -> EngineResult<String>;
    fn add_dynamic(
        &self,
        mesh: usize,
        material: Option<usize>,
        translation: [f32; 3],
        scale: [f32; 3],
    ) -> EngineResult<(String, usize)>;
    fn remove_object(&self, entity_id: &str) -> EngineResult<()>;
    fn update_transforms(&self);
    fn node_count(&self) -> usize;
    fn object_count(&self) -> usize;
    fn set_node_translation(&self, node: usize, translation: [f32; 3]) -> EngineResult<()>;
    fn set_node_scale(&self, node: usize, scale: [f32; 3]) -> EngineResult<()>;
    fn node_scale_y(&self, node: usize) -> EngineResult<f32>;
    fn set_node_scale_y(&self, node: usize, scale_y: f32) -> EngineResult<()>;
}

// ---------------------------------------------------------------------------
// 渲染 / PBR 路径
// ---------------------------------------------------------------------------

/// 可读写的灯光描述，和 `render::Light` 的三种类型对应。
#[derive(Clone, Debug, PartialEq)]
pub enum LightDesc {
    Directional {
        direction: [f32; 3],
        color: [f32; 3],
        intensity: f32,
    },
    Point {
        position: [f32; 3],
        color: [f32; 3],
        intensity: f32,
        range: f32,
    },
    Spot {
        position: [f32; 3],
        direction: [f32; 3],
        color: [f32; 3],
        intensity: f32,
        range: f32,
        inner_cone_deg: f32,
        outer_cone_deg: f32,
    },
}

/// 后处理开关与可调参数（当前渲染器实现了 ACES tonemap + Bloom）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PostProcessSettings {
    pub enabled: bool,
    pub tonemap_enabled: bool,
    pub exposure: f32,
    pub bloom_enabled: bool,
    pub bloom_threshold: f32,
    pub bloom_intensity: f32,
}

impl Default for PostProcessSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            tonemap_enabled: true,
            exposure: 1.0,
            bloom_enabled: true,
            bloom_threshold: 1.0,
            bloom_intensity: 0.15,
        }
    }
}

/// 阴影/CSM 配置。是否真正产生阴影取决于当前渲染路径与着色器能力。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowSettings {
    pub enabled: bool,
    pub cascades: u32,
    pub atlas_resolution: u32,
    pub distance: f32,
    pub lambda: f32,
    pub pcf_radius: f32,
    pub depth_bias: f32,
}

impl Default for ShadowSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            cascades: 3,
            atlas_resolution: 1024,
            distance: 200.0,
            lambda: 0.5,
            pcf_radius: 1.0,
            depth_bias: 0.0005,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderStatsSnapshot {
    pub draw_calls: usize,
    pub vertices: usize,
    pub indices: usize,
    pub missing_materials: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderPassTiming {
    pub name: String,
    pub duration_ms: f64,
}

/// 渲染参数、Pass/后处理配置、统计与分辨率控制接口。
pub trait IRender: IEngineInterface {
    fn clear_lights(&self);
    /// 添加平行光，返回灯光索引（可用于 `set_light` / `remove_light`）。
    fn add_directional_light(&self, direction: [f32; 3], color: [f32; 3], intensity: f32) -> usize;
    fn add_point_light(
        &self,
        position: [f32; 3],
        color: [f32; 3],
        intensity: f32,
        range: f32,
    ) -> usize;
    #[allow(clippy::too_many_arguments)]
    fn add_spot_light(
        &self,
        position: [f32; 3],
        direction: [f32; 3],
        color: [f32; 3],
        intensity: f32,
        range: f32,
        inner_cone_deg: f32,
        outer_cone_deg: f32,
    ) -> usize;
    fn remove_light(&self, index: usize) -> EngineResult<()>;
    fn light(&self, index: usize) -> EngineResult<LightDesc>;
    fn lights(&self) -> Vec<LightDesc>;
    fn set_light(&self, index: usize, light: LightDesc) -> EngineResult<()>;
    fn set_ambient(&self, color: [f32; 3]);
    fn ambient(&self) -> [f32; 3];
    fn light_count(&self) -> usize;

    fn post_process_settings(&self) -> EngineResult<PostProcessSettings>;
    fn set_post_process_settings(&self, settings: PostProcessSettings) -> EngineResult<()>;
    fn shadow_settings(&self) -> EngineResult<ShadowSettings>;
    fn set_shadow_settings(&self, settings: ShadowSettings) -> EngineResult<()>;

    /// 当前路径的 pass 列表（包含可选的 `post_process`）。
    fn render_passes(&self) -> EngineResult<Vec<String>>;
    fn set_pass_enabled(&self, pass: &str, enabled: bool) -> EngineResult<()>;
    fn is_pass_enabled(&self, pass: &str) -> EngineResult<bool>;

    fn render_stats(&self) -> Option<RenderStatsSnapshot>;
    fn pass_timings(&self) -> Vec<RenderPassTiming>;
    fn set_pass_timing_enabled(&self, enabled: bool) -> EngineResult<()>;
    fn pass_timing_enabled(&self) -> bool;

    /// 当前渲染目标分辨率（物理像素）。
    fn resolution(&self) -> EngineResult<[u32; 2]>;
    /// 请求把窗口/渲染目标调整到指定物理像素尺寸；由渲染线程异步应用。
    fn set_resolution(&self, width: u32, height: u32) -> EngineResult<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderPathKind {
    ForwardPlus,
    DeferredPlus,
}

impl RenderPathKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ForwardPlus => "forward_plus",
            Self::DeferredPlus => "deferred_plus",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderPathInfo {
    pub path: RenderPathKind,
    pub display_name: String,
    pub uses_render_graph: bool,
    pub supports_shadows: bool,
    pub passes: Vec<String>,
    pub description: String,
}

/// 宿主运行时提供的渲染路径切换能力。
///
/// `py_engine` 的 `IForwardPlus` / `IDeferredPlus` 包装通过它驱动真实的
/// `game_runtime` render thread；`engine_api` 自身不依赖渲染线程实现。
pub trait IRenderPathRuntime: Send + Sync {
    /// 当前实际激活的路径。切换是异步的，由渲染线程更新。
    fn active_path(&self) -> RenderPathKind;
    /// 请求渲染线程切换到 `path`；下一帧生效。
    fn request_path(&self, path: RenderPathKind) -> EngineResult<()>;
}

/// 具体渲染路径的公共描述接口。
pub trait IRenderPath: IEngineInterface {
    fn info(&self) -> RenderPathInfo;
    fn kind(&self) -> RenderPathKind {
        self.info().path
    }
    /// 当前是否由运行时实际使用。
    fn is_active(&self) -> bool {
        false
    }
    /// 请求把实际渲染管线切换到本接口对应的路径（下一帧生效）。
    fn activate(&self) -> EngineResult<()> {
        Err(EngineError::unavailable(self.interface_name()))
    }
}

/// Forward+ 路径：CSM 阴影 + cluster culling + forward 着色。
pub trait IForwardPlus: IRenderPath {}

/// Deferred+ 路径：G-Buffer + cluster culling + 全屏光照（暂不支持阴影）。
pub trait IDeferredPlus: IRenderPath {}

#[derive(Clone, Copy, Debug, Default)]
pub struct ForwardPlusPath;

impl IEngineInterface for ForwardPlusPath {
    fn interface_name(&self) -> &'static str {
        "IForwardPlus"
    }
}

impl IRenderPath for ForwardPlusPath {
    fn info(&self) -> RenderPathInfo {
        RenderPathInfo {
            path: RenderPathKind::ForwardPlus,
            display_name: "Forward+".to_string(),
            uses_render_graph: true,
            supports_shadows: true,
            passes: vec![
                "shadow".to_string(),
                "cluster_culling".to_string(),
                "forward_main".to_string(),
            ],
            description: "cluster culling + forward shading + CSM shadows".to_string(),
        }
    }
}

impl IForwardPlus for ForwardPlusPath {}

#[derive(Clone, Copy, Debug, Default)]
pub struct DeferredPlusPath;

impl IEngineInterface for DeferredPlusPath {
    fn interface_name(&self) -> &'static str {
        "IDeferredPlus"
    }
}

impl IRenderPath for DeferredPlusPath {
    fn info(&self) -> RenderPathInfo {
        RenderPathInfo {
            path: RenderPathKind::DeferredPlus,
            display_name: "Deferred+".to_string(),
            uses_render_graph: true,
            supports_shadows: false,
            passes: vec![
                "cluster_culling".to_string(),
                "deferred_geometry".to_string(),
                "deferred_lighting".to_string(),
            ],
            description: "cluster culling + G-Buffer geometry + full-screen lighting".to_string(),
        }
    }
}

impl IDeferredPlus for DeferredPlusPath {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physics_body_kind_parsing_matches_python_names() {
        assert_eq!(
            PhysicsBodyKind::parse("dynamic").unwrap(),
            PhysicsBodyKind::Dynamic
        );
        assert_eq!(
            PhysicsBodyKind::parse("kinematic_velocity").unwrap(),
            PhysicsBodyKind::KinematicVelocity
        );
        assert!(PhysicsBodyKind::parse("unknown").is_err());
    }

    #[test]
    fn render_path_interfaces_report_graph_capabilities() {
        let forward = ForwardPlusPath;
        let info = forward.info();
        assert_eq!(info.path, RenderPathKind::ForwardPlus);
        assert!(info.uses_render_graph);
        assert!(info.supports_shadows);
        let passes: Vec<&str> = info.passes.iter().map(String::as_str).collect();
        assert_eq!(passes, ["shadow", "cluster_culling", "forward_main"]);
        assert_eq!(forward.interface_name(), "IForwardPlus");
        assert!(!forward.is_active());
        assert!(matches!(
            forward.activate(),
            Err(EngineError::Unavailable(_))
        ));

        let deferred = DeferredPlusPath;
        let info = deferred.info();
        assert_eq!(info.path, RenderPathKind::DeferredPlus);
        assert!(info.uses_render_graph);
        assert!(!info.supports_shadows);
        let passes: Vec<&str> = info.passes.iter().map(String::as_str).collect();
        assert_eq!(
            passes,
            ["cluster_culling", "deferred_geometry", "deferred_lighting"]
        );
        assert_eq!(deferred.interface_name(), "IDeferredPlus");
    }
}
