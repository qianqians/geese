//! [`engine_api`] 接口在 `py_engine` 中的具体实现。
//!
//! 全局注册表（网格 / 材质 / 灯光）直接用锁访问；场景、相机、输入等
//! 帧局部对象与 [`EngineBridge`] 一样只持有裸指针，生命周期仅限当前脚本回调。
//! 所有 `Send + Sync` 的裸指针包装都沿用 `EngineBridge` 的单线程契约。

use std::sync::Arc;

use camera::{Camera, CameraMode};
use cgmath::{Point3, Quaternion, Vector3};
use engine_api::*;
use input::{InputState, MouseButton};
use physics::math::{Iso3, Quat, Vec3};
use physics::shapes::ShapeDesc;
use physics::worker::{BodyId, PhysicsClient, PhysicsCommand};
use physics::world::{BodyDesc, BodyKind};
use render::{Light, Material};
use scene::Scene;

/// `game_runtime` 注入给 `EngineBridge` 的运行时接口。
///
/// `None` 表示当前宿主没有为这个接口提供后端（例如 UI）。
#[derive(Default)]
pub(crate) struct InterfaceProviders {
    pub ui: Option<Arc<dyn IUI>>,
    pub audio: Option<Arc<dyn IAudio>>,
    pub render_path: Option<Arc<dyn IRenderPathRuntime>>,
}

impl crate::EngineBridge {
    pub fn with_audio(mut self, audio: Arc<dyn IAudio>) -> Self {
        self.interfaces.audio = Some(audio);
        self
    }

    pub fn with_ui(mut self, ui: Arc<dyn IUI>) -> Self {
        self.interfaces.ui = Some(ui);
        self
    }

    pub fn with_render_path(mut self, runtime: Arc<dyn IRenderPathRuntime>) -> Self {
        self.interfaces.render_path = Some(runtime);
        self
    }
}

// ---------------------------------------------------------------------------
// 未接入后端的默认实现
// ---------------------------------------------------------------------------

pub(crate) struct UnavailableUi;

impl IEngineInterface for UnavailableUi {
    fn interface_name(&self) -> &'static str {
        "IUI"
    }

    fn is_available(&self) -> bool {
        false
    }
}

impl IUI for UnavailableUi {
    fn overlay_names(&self) -> EngineResult<Vec<String>> {
        Err(EngineError::unavailable("IUI"))
    }

    fn widget_ids(&self, _overlay: &str) -> EngineResult<Vec<String>> {
        Err(EngineError::unavailable("IUI"))
    }

    fn set_widget_visible(
        &self,
        _overlay: &str,
        _widget: &str,
        _visible: bool,
    ) -> EngineResult<()> {
        Err(EngineError::unavailable("IUI"))
    }

    fn set_overlay_visible(&self, _overlay: &str, _visible: bool) -> EngineResult<()> {
        Err(EngineError::unavailable("IUI"))
    }
}

pub(crate) struct UnavailableAudio;

impl IEngineInterface for UnavailableAudio {
    fn interface_name(&self) -> &'static str {
        "IAudio"
    }

    fn is_available(&self) -> bool {
        false
    }
}

impl IAudio for UnavailableAudio {
    fn play(&self, _path: &str, _volume: f32, _looping: bool, _channel: &str) -> EngineResult<u64> {
        Err(EngineError::unavailable("IAudio"))
    }

    fn stop(&self, _token: u64) -> EngineResult<()> {
        Err(EngineError::unavailable("IAudio"))
    }
}

/// 由宿主注入底层命令发送函数的音频接口实现。
///
/// `py_engine` 不依赖游戏运行时；`game_runtime` 创建它时只传入
/// “把 play/stop 放进音频命令队列”的闭包，`IAudio` trait 的实现仍在本 crate。
pub struct QueuedAudio {
    play: Box<dyn Fn(&str, f32, bool, &str) -> u64 + Send + Sync>,
    stop: Box<dyn Fn(u64) + Send + Sync>,
}

impl QueuedAudio {
    pub fn new(
        play: impl Fn(&str, f32, bool, &str) -> u64 + Send + Sync + 'static,
        stop: impl Fn(u64) + Send + Sync + 'static,
    ) -> Self {
        Self {
            play: Box::new(play),
            stop: Box::new(stop),
        }
    }
}

impl IEngineInterface for QueuedAudio {
    fn interface_name(&self) -> &'static str {
        "IAudio"
    }
}

impl IAudio for QueuedAudio {
    fn play(&self, path: &str, volume: f32, looping: bool, channel: &str) -> EngineResult<u64> {
        Ok((self.play)(path, volume, looping, channel))
    }

    fn stop(&self, token: u64) -> EngineResult<()> {
        (self.stop)(token);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 渲染路径（挂接到 render thread 的真实 WgpuSceneRenderer）
// ---------------------------------------------------------------------------

fn activate_path(
    runtime: &Option<Arc<dyn IRenderPathRuntime>>,
    path: RenderPathKind,
    interface_name: &str,
) -> EngineResult<()> {
    let runtime = runtime
        .as_ref()
        .ok_or_else(|| EngineError::unavailable(interface_name))?;
    runtime.request_path(path)
}

pub(crate) struct EngineForwardPlus {
    pub runtime: Option<Arc<dyn IRenderPathRuntime>>,
}

impl IEngineInterface for EngineForwardPlus {
    fn interface_name(&self) -> &'static str {
        "IForwardPlus"
    }
}

impl IRenderPath for EngineForwardPlus {
    fn info(&self) -> RenderPathInfo {
        ForwardPlusPath.info()
    }

    fn is_active(&self) -> bool {
        self.runtime
            .as_ref()
            .is_some_and(|runtime| runtime.active_path() == RenderPathKind::ForwardPlus)
    }

    fn activate(&self) -> EngineResult<()> {
        activate_path(&self.runtime, RenderPathKind::ForwardPlus, "IForwardPlus")
    }
}

impl IForwardPlus for EngineForwardPlus {}

pub(crate) struct EngineDeferredPlus {
    pub runtime: Option<Arc<dyn IRenderPathRuntime>>,
}

impl IEngineInterface for EngineDeferredPlus {
    fn interface_name(&self) -> &'static str {
        "IDeferredPlus"
    }
}

impl IRenderPath for EngineDeferredPlus {
    fn info(&self) -> RenderPathInfo {
        DeferredPlusPath.info()
    }

    fn is_active(&self) -> bool {
        self.runtime
            .as_ref()
            .is_some_and(|runtime| runtime.active_path() == RenderPathKind::DeferredPlus)
    }

    fn activate(&self) -> EngineResult<()> {
        activate_path(&self.runtime, RenderPathKind::DeferredPlus, "IDeferredPlus")
    }
}

impl IDeferredPlus for EngineDeferredPlus {}

// ---------------------------------------------------------------------------
// 物理
// ---------------------------------------------------------------------------

pub(crate) struct EnginePhysics {
    pub client: Arc<PhysicsClient>,
}

impl IEngineInterface for EnginePhysics {
    fn interface_name(&self) -> &'static str {
        "IPhysics"
    }
}

impl IPhysics for EnginePhysics {
    fn add_body(
        &self,
        kind: PhysicsBodyKind,
        position: [f32; 3],
        friction: f32,
        shape: PhysicsShape,
    ) -> EngineResult<u64> {
        let kind = match kind {
            PhysicsBodyKind::Dynamic => BodyKind::Dynamic,
            PhysicsBodyKind::Fixed => BodyKind::Fixed,
            PhysicsBodyKind::KinematicPosition => BodyKind::KinematicPosition,
            PhysicsBodyKind::KinematicVelocity => BodyKind::KinematicVelocity,
        };
        let mut desc = BodyDesc::new(kind).friction(friction);
        desc.position = Iso3::from_parts(
            Vec3::new(position[0], position[1], position[2]),
            Quat::IDENTITY,
        );
        let shape = match shape {
            PhysicsShape::Cuboid { hx, hy, hz } => ShapeDesc::cuboid(hx, hy, hz),
            PhysicsShape::Capsule {
                half_height,
                radius,
            } => ShapeDesc::Capsule {
                half_height,
                radius,
            },
            PhysicsShape::Ball { radius } => ShapeDesc::Ball { radius },
        };
        let id = self.client.alloc_body_id();
        self.client
            .push(PhysicsCommand::AddBody { id, desc, shape });
        Ok(id.raw())
    }

    fn remove_body(&self, handle: u64) {
        self.client
            .push(PhysicsCommand::RemoveBody { id: BodyId(handle) });
    }

    fn apply_impulse(&self, handle: u64, impulse: [f32; 3]) {
        self.client.push(PhysicsCommand::ApplyImpulse {
            id: BodyId(handle),
            impulse,
            wake_up: true,
        });
    }

    fn get_position(&self, handle: u64) -> [f32; 3] {
        self.client
            .body_state(BodyId(handle))
            .map(|state| state.translation)
            .unwrap_or([0.0; 3])
    }

    fn set_translation(&self, handle: u64, position: [f32; 3]) {
        self.client.push(PhysicsCommand::SetTranslation {
            id: BodyId(handle),
            translation: position,
            wake_up: true,
        });
    }

    fn set_linear_velocity(&self, handle: u64, velocity: [f32; 3]) {
        self.client.push(PhysicsCommand::SetLinVel {
            id: BodyId(handle),
            velocity,
            wake_up: true,
        });
    }

    fn get_linear_velocity(&self, handle: u64) -> [f32; 3] {
        self.client
            .body_state(BodyId(handle))
            .map(|state| state.linear_velocity)
            .unwrap_or([0.0; 3])
    }

    fn step(&self, dt: f32) {
        self.client.request_step(dt);
    }

    fn check_ground(&self, handle: u64, half_height: f32, radius: f32) -> bool {
        let id = BodyId(handle);
        self.client.push(PhysicsCommand::ProbeGround {
            id,
            half_height,
            radius,
        });
        self.client.grounded(id)
    }

    fn set_gravity(&self, gravity: [f32; 3]) {
        self.client.push(PhysicsCommand::SetGravity { gravity });
    }
}

// ---------------------------------------------------------------------------
// 窗口 / 输入
// ---------------------------------------------------------------------------

pub(crate) struct FrameWinit {
    pub input: *const InputState,
}

// 与 EngineBridge 相同的帧局部使用约束：只在当前逻辑 tick 的 Python 回调内有效。
unsafe impl Send for FrameWinit {}
unsafe impl Sync for FrameWinit {}

impl FrameWinit {
    unsafe fn input(&self) -> &InputState {
        unsafe { &*self.input }
    }
}

impl IEngineInterface for FrameWinit {
    fn interface_name(&self) -> &'static str {
        "IWinit"
    }
}

fn parse_mouse_button(button: &str) -> EngineResult<MouseButton> {
    match button.to_ascii_lowercase().as_str() {
        "left" | "primary" => Ok(MouseButton::Left),
        "right" | "secondary" => Ok(MouseButton::Right),
        "middle" => Ok(MouseButton::Middle),
        other => Err(EngineError::invalid(format!(
            "unknown mouse button: {other}"
        ))),
    }
}

impl IWinit for FrameWinit {
    fn key_down(&self, key: &str) -> EngineResult<bool> {
        let key =
            crate::parse_key_code(key).map_err(|error| EngineError::invalid(error.to_string()))?;
        Ok(unsafe { self.input().is_key_down(key) })
    }

    fn key_pressed(&self, key: &str) -> EngineResult<bool> {
        let key =
            crate::parse_key_code(key).map_err(|error| EngineError::invalid(error.to_string()))?;
        Ok(unsafe { self.input().key_pressed(key) })
    }

    fn key_released(&self, key: &str) -> EngineResult<bool> {
        let key =
            crate::parse_key_code(key).map_err(|error| EngineError::invalid(error.to_string()))?;
        Ok(unsafe { self.input().key_released(key) })
    }

    fn mouse_down(&self, button: &str) -> EngineResult<bool> {
        let button = parse_mouse_button(button)?;
        Ok(unsafe { self.input().is_mouse_down(button) })
    }

    fn mouse_pressed(&self, button: &str) -> EngineResult<bool> {
        let button = parse_mouse_button(button)?;
        Ok(unsafe { self.input().mouse_pressed(button) })
    }

    fn mouse_released(&self, button: &str) -> EngineResult<bool> {
        let button = parse_mouse_button(button)?;
        Ok(unsafe { self.input().mouse_released(button) })
    }

    fn mouse_position(&self) -> [f32; 2] {
        let (x, y) = unsafe { self.input().mouse_position() };
        [x, y]
    }

    fn mouse_delta(&self) -> [f32; 2] {
        let (x, y) = unsafe { self.input().mouse_delta() };
        [x, y]
    }

    fn scroll_delta(&self) -> [f32; 2] {
        let (x, y) = unsafe { self.input().scroll_delta() };
        [x, y]
    }
}

// ---------------------------------------------------------------------------
// 网格 / 材质 / PBR
// ---------------------------------------------------------------------------

pub(crate) struct EngineMesh;

impl IEngineInterface for EngineMesh {
    fn interface_name(&self) -> &'static str {
        "IMesh"
    }
}

impl IMesh for EngineMesh {
    fn count(&self) -> usize {
        crate::MESH_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    fn build_cube(&self, size: [f32; 3], material: usize) -> EngineResult<usize> {
        let mesh = crate::build_cube_mesh(size[0], size[1], size[2], material);
        Ok(crate::register_mesh(mesh))
    }

    fn build_plane(&self, size: [f32; 2], material: usize) -> EngineResult<usize> {
        let mesh = crate::build_plane_mesh(size[0], size[1], material);
        Ok(crate::register_mesh(mesh))
    }

    fn build_sphere(&self, radius: f32, segments: u32, material: usize) -> EngineResult<usize> {
        if segments == 0 {
            return Err(EngineError::invalid("sphere segments must be > 0"));
        }
        let mesh = crate::build_sphere_mesh(radius, segments, material);
        Ok(crate::register_mesh(mesh))
    }

    fn build_cylinder(
        &self,
        radius: f32,
        height: f32,
        segments: u32,
        material: usize,
    ) -> EngineResult<usize> {
        if segments == 0 {
            return Err(EngineError::invalid("cylinder segments must be > 0"));
        }
        let mesh = crate::build_cylinder_mesh(radius, height, segments, material);
        Ok(crate::register_mesh(mesh))
    }

    fn material_index(&self, mesh: usize) -> EngineResult<usize> {
        let registry = crate::MESH_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mesh_entry = registry
            .get(mesh)
            .ok_or_else(|| EngineError::not_found(format!("mesh index {mesh} out of range")))?;
        mesh_entry
            .material
            .map(|handle| handle.0)
            .ok_or_else(|| EngineError::not_found(format!("mesh {mesh} has no material")))
    }
}

pub(crate) struct FrameMaterials {
    pub scene: *mut Scene,
}

unsafe impl Send for FrameMaterials {}
unsafe impl Sync for FrameMaterials {}

impl IEngineInterface for FrameMaterials {
    fn interface_name(&self) -> &'static str {
        "IMaterial"
    }
}

impl IMaterial for FrameMaterials {
    fn create(
        &self,
        name: &str,
        base_color: [f32; 3],
        metallic: f32,
        roughness: f32,
    ) -> EngineResult<usize> {
        let material = Material {
            name: Some(name.to_string()),
            base_color_factor: [base_color[0], base_color[1], base_color[2], 1.0],
            metallic_factor: metallic,
            roughness_factor: roughness,
            ..Default::default()
        };
        let index = crate::register_material(material.clone());
        unsafe {
            (&mut *self.scene).materials.materials.push(material);
        }
        Ok(index)
    }

    fn count(&self) -> usize {
        crate::MATERIAL_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    fn name(&self, material: usize) -> EngineResult<String> {
        let registry = crate::MATERIAL_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry
            .get(material)
            .ok_or_else(|| {
                EngineError::not_found(format!("material index {material} out of range"))
            })
            .map(|mat| {
                mat.name
                    .clone()
                    .unwrap_or_else(|| format!("material_{material}"))
            })
    }
}

fn pbr_factors(material: &Material) -> PbrMaterial {
    PbrMaterial {
        base_color: [
            material.base_color_factor[0],
            material.base_color_factor[1],
            material.base_color_factor[2],
        ],
        metallic: material.metallic_factor,
        roughness: material.roughness_factor,
        emissive: material.emissive_factor,
    }
}

pub(crate) struct FramePbr {
    pub scene: *mut Scene,
}

unsafe impl Send for FramePbr {}
unsafe impl Sync for FramePbr {}

impl IEngineInterface for FramePbr {
    fn interface_name(&self) -> &'static str {
        "IPbr"
    }
}

impl FramePbr {
    fn update_material(&self, material: usize, update: impl Fn(&mut Material)) -> EngineResult<()> {
        let mut updated = false;
        unsafe {
            let scene = &mut *self.scene;
            if let Some(mat) = scene.materials.materials.get_mut(material) {
                update(mat);
                updated = true;
            }
        }
        if let Ok(mut registry) = crate::MATERIAL_REGISTRY.lock() {
            if let Some(mat) = registry.get_mut(material) {
                update(mat);
                updated = true;
            }
        }
        if updated {
            Ok(())
        } else {
            Err(EngineError::not_found(format!(
                "material index {material} out of range"
            )))
        }
    }
}

impl IPbr for FramePbr {
    fn factors(&self, material: usize) -> EngineResult<PbrMaterial> {
        unsafe {
            let scene = &*self.scene;
            if let Some(mat) = scene.materials.materials.get(material) {
                return Ok(pbr_factors(mat));
            }
        }
        let registry = crate::MATERIAL_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry.get(material).map(pbr_factors).ok_or_else(|| {
            EngineError::not_found(format!("material index {material} out of range"))
        })
    }

    fn set_base_color(&self, material: usize, color: [f32; 3]) -> EngineResult<()> {
        self.update_material(material, |mat| {
            mat.base_color_factor[0] = color[0];
            mat.base_color_factor[1] = color[1];
            mat.base_color_factor[2] = color[2];
        })
    }

    fn set_metallic_roughness(
        &self,
        material: usize,
        metallic: f32,
        roughness: f32,
    ) -> EngineResult<()> {
        self.update_material(material, |mat| {
            mat.metallic_factor = metallic;
            mat.roughness_factor = roughness;
        })
    }

    fn set_emissive(&self, material: usize, color: [f32; 3]) -> EngineResult<()> {
        self.update_material(material, |mat| {
            mat.emissive_factor = color;
        })
    }
}

// ---------------------------------------------------------------------------
// 动画
// ---------------------------------------------------------------------------

pub(crate) struct FrameAnimation {
    pub scene: *mut Scene,
}

unsafe impl Send for FrameAnimation {}
unsafe impl Sync for FrameAnimation {}

impl IEngineInterface for FrameAnimation {
    fn interface_name(&self) -> &'static str {
        "IAnimation"
    }
}

impl IAnimation for FrameAnimation {
    fn clip_count(&self) -> usize {
        unsafe { (&*self.scene).animations.len() }
    }

    fn clip_names(&self) -> Vec<String> {
        let scene = unsafe { &*self.scene };
        scene
            .animations
            .iter()
            .enumerate()
            .map(|(index, clip)| clip.name.clone().unwrap_or_else(|| format!("clip_{index}")))
            .collect()
    }

    fn clip_info(&self, index: usize) -> EngineResult<AnimationClipInfo> {
        let scene = unsafe { &*self.scene };
        let clip = scene.animations.get(index).ok_or_else(|| {
            EngineError::not_found(format!("animation clip {index} out of range"))
        })?;
        Ok(AnimationClipInfo {
            name: clip.name.clone().unwrap_or_else(|| format!("clip_{index}")),
            duration: clip.duration,
            channels: clip.channels.len(),
            markers: clip.markers.len(),
        })
    }
}

// ---------------------------------------------------------------------------
// 相机 / 场景
// ---------------------------------------------------------------------------

pub(crate) struct FrameCamera {
    pub camera: *mut Camera,
}

unsafe impl Send for FrameCamera {}
unsafe impl Sync for FrameCamera {}

impl FrameCamera {
    unsafe fn camera(&self) -> &mut Camera {
        unsafe { &mut *self.camera }
    }
}

impl IEngineInterface for FrameCamera {
    fn interface_name(&self) -> &'static str {
        "ICamera"
    }
}

impl ICamera for FrameCamera {
    fn smooth_follow(&self, target: [f32; 3], speed: f32, dt: f32) {
        unsafe {
            self.camera().smooth_follow_target(
                Point3::new(target[0], target[1], target[2]),
                speed,
                dt,
            );
        }
    }

    fn set_orbit(&self, yaw: f32, pitch: f32, focal_point: [f32; 3], distance: f32) {
        unsafe {
            self.camera().set_mode(CameraMode::Orbit {
                yaw,
                pitch,
                focal_point: Point3::new(focal_point[0], focal_point[1], focal_point[2]),
                distance,
                min_distance: 1.0,
                max_distance: 200.0,
            });
        }
    }

    fn set_fov(&self, fov_degrees: f32) {
        unsafe {
            self.camera().fov = fov_degrees;
        }
    }

    fn fov(&self) -> f32 {
        unsafe { self.camera().fov }
    }

    fn position(&self) -> [f32; 3] {
        unsafe { self.camera().camera_position_raw() }
    }

    fn view_projection(&self) -> [[f32; 4]; 4] {
        unsafe { self.camera().view_projection_raw() }
    }
}

pub(crate) struct FrameScene {
    pub scene: *mut Scene,
}

unsafe impl Send for FrameScene {}
unsafe impl Sync for FrameScene {}

impl FrameScene {
    unsafe fn scene(&self) -> &mut Scene {
        unsafe { &mut *self.scene }
    }

    fn mesh_with_material(
        &self,
        mesh: usize,
        material: Option<usize>,
    ) -> EngineResult<render::ModelMesh> {
        let mut mesh = crate::get_mesh(mesh).map_err(EngineError::invalid)?;
        if let Some(material) = material {
            mesh.material = Some(render::MaterialHandle(material));
        }
        Ok(mesh)
    }
}

impl IEngineInterface for FrameScene {
    fn interface_name(&self) -> &'static str {
        "IScene"
    }
}

impl IScene for FrameScene {
    fn add_static(
        &self,
        mesh: usize,
        material: Option<usize>,
        translation: [f32; 3],
        scale: [f32; 3],
    ) -> EngineResult<String> {
        let mesh = self.mesh_with_material(mesh, material)?;
        Ok(unsafe {
            self.scene().add_static_object(
                mesh,
                Vector3::new(translation[0], translation[1], translation[2]),
                Quaternion::new(1.0, 0.0, 0.0, 0.0),
                Vector3::new(scale[0], scale[1], scale[2]),
            )
        })
    }

    fn add_dynamic(
        &self,
        mesh: usize,
        material: Option<usize>,
        translation: [f32; 3],
        scale: [f32; 3],
    ) -> EngineResult<(String, usize)> {
        let mesh = self.mesh_with_material(mesh, material)?;
        let node_index = unsafe { self.scene().nodes.len() };
        let entity_id = unsafe {
            self.scene().add_dynamic_object(
                mesh,
                Vector3::new(translation[0], translation[1], translation[2]),
                Quaternion::new(1.0, 0.0, 0.0, 0.0),
                Vector3::new(scale[0], scale[1], scale[2]),
            )
        };
        Ok((entity_id, node_index))
    }

    fn remove_object(&self, entity_id: &str) -> EngineResult<()> {
        unsafe { self.scene().remove_object(entity_id) }.map_err(EngineError::invalid)
    }

    fn update_transforms(&self) {
        unsafe { self.scene().update_world_transforms() };
    }

    fn node_count(&self) -> usize {
        unsafe { self.scene().nodes.len() }
    }

    fn object_count(&self) -> usize {
        unsafe { self.scene().objects.len() }
    }

    fn set_node_translation(&self, node: usize, translation: [f32; 3]) -> EngineResult<()> {
        let scene = unsafe { self.scene() };
        let node = scene
            .nodes
            .get_mut(node)
            .ok_or_else(|| EngineError::not_found(format!("node index {node} out of range")))?;
        node.local_transform.translation =
            Vector3::new(translation[0], translation[1], translation[2]);
        Ok(())
    }

    fn set_node_scale(&self, node: usize, scale: [f32; 3]) -> EngineResult<()> {
        let scene = unsafe { self.scene() };
        let node = scene
            .nodes
            .get_mut(node)
            .ok_or_else(|| EngineError::not_found(format!("node index {node} out of range")))?;
        node.local_transform.scale = Vector3::new(scale[0], scale[1], scale[2]);
        Ok(())
    }

    fn node_scale_y(&self, node: usize) -> EngineResult<f32> {
        let scene = unsafe { self.scene() };
        scene
            .nodes
            .get(node)
            .map(|node| node.local_transform.scale.y)
            .ok_or_else(|| EngineError::not_found(format!("node index {node} out of range")))
    }

    fn set_node_scale_y(&self, node: usize, scale_y: f32) -> EngineResult<()> {
        let scene = unsafe { self.scene() };
        let node = scene
            .nodes
            .get_mut(node)
            .ok_or_else(|| EngineError::not_found(format!("node index {node} out of range")))?;
        node.local_transform.scale.y = scale_y;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 渲染参数
// ---------------------------------------------------------------------------

pub(crate) struct EngineRender;

impl IEngineInterface for EngineRender {
    fn interface_name(&self) -> &'static str {
        "IRender"
    }
}

impl IRender for EngineRender {
    fn clear_lights(&self) {
        let mut lights = crate::LIGHTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        lights.0.clear();
    }

    fn add_directional_light(&self, direction: [f32; 3], color: [f32; 3], intensity: f32) {
        let mut lights = crate::LIGHTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        lights
            .0
            .push(Light::directional(direction, color, intensity));
    }

    fn set_ambient(&self, color: [f32; 3]) {
        let mut lights = crate::LIGHTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        lights.1 = color;
    }

    fn ambient(&self) -> [f32; 3] {
        crate::LIGHTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .1
    }

    fn light_count(&self) -> usize {
        crate::LIGHTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakePathRuntime {
        active: Mutex<RenderPathKind>,
        requested: Mutex<Vec<RenderPathKind>>,
    }

    impl IRenderPathRuntime for FakePathRuntime {
        fn active_path(&self) -> RenderPathKind {
            *self.active.lock().unwrap()
        }

        fn request_path(&self, path: RenderPathKind) -> EngineResult<()> {
            self.requested.lock().unwrap().push(path);
            Ok(())
        }
    }

    #[test]
    fn pbr_factors_reads_material_fields() {
        let material = Material {
            base_color_factor: [0.1, 0.2, 0.3, 1.0],
            metallic_factor: 0.4,
            roughness_factor: 0.5,
            emissive_factor: [0.6, 0.7, 0.8],
            ..Default::default()
        };
        let factors = pbr_factors(&material);
        assert_eq!(factors.base_color, [0.1, 0.2, 0.3]);
        assert_eq!(factors.metallic, 0.4);
        assert_eq!(factors.roughness, 0.5);
        assert_eq!(factors.emissive, [0.6, 0.7, 0.8]);
    }

    #[test]
    fn mouse_button_names_are_case_insensitive() {
        assert!(matches!(parse_mouse_button("Left"), Ok(MouseButton::Left)));
        assert!(matches!(
            parse_mouse_button("RIGHT"),
            Ok(MouseButton::Right)
        ));
        assert!(parse_mouse_button("side").is_err());
    }

    #[test]
    fn render_path_interfaces_delegate_activation_to_runtime() {
        let runtime = Arc::new(FakePathRuntime {
            active: Mutex::new(RenderPathKind::ForwardPlus),
            requested: Mutex::new(Vec::new()),
        });
        let forward = EngineForwardPlus {
            runtime: Some(runtime.clone()),
        };
        let deferred = EngineDeferredPlus {
            runtime: Some(runtime.clone()),
        };

        assert!(forward.is_active());
        assert!(!deferred.is_active());
        assert!(forward.activate().is_ok());
        assert!(deferred.activate().is_ok());
        assert_eq!(
            *runtime.requested.lock().unwrap(),
            vec![RenderPathKind::ForwardPlus, RenderPathKind::DeferredPlus]
        );

        let no_runtime = EngineForwardPlus { runtime: None };
        assert!(no_runtime.activate().is_err());
        assert!(!no_runtime.is_active());
    }
}
