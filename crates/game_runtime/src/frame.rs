//! 逻辑线程 → 渲染线程的帧快照。
//!
//! `render::RenderQueue<'a>` 借用 `Scene` 里的 `ModelMesh` / `MaterialLibrary`，
//! 不能跨线程。本模块定义拥有所有权的 [`FrameSnapshot`]，逻辑线程每 tick
//! 发布一份到 [`SnapshotMailbox`]（只保留最新），渲染线程读取后通过
//! [`FrameSnapshot::render_queue`] 重建借用视图喂给现有渲染器。
//!
//! 暂定策略（第一阶段）：
//! * 网格按 `MeshId` 缓存 `Arc<ModelMesh>`：同一个网格只 clone 一次，不每帧拷顶点。
//! * 材质库每 tick 克隆一份 `Arc<MaterialLibrary>`。Python 运行时的材质库很小
//!   （没有贴图）；后续 native 路径需要按版本失效时再优化。
//! * 每个 draw 的 `Material` 是小型值拷贝（内含的 `custom_shader` 是 Arc 共享）。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use camera::Camera;
use render::{
    Light, Material, MaterialLibrary, MeshId, ModelMesh, RenderCommand, RenderQueue, RenderStats,
    SceneRenderer,
};
use scene::Scene;

/// 一个拥有所有权的 draw item。
#[derive(Clone)]
pub struct FrameDraw {
    pub entity_id: String,
    pub mesh: Arc<ModelMesh>,
    pub material: Material,
    pub model_matrix: [[f32; 4]; 4],
    pub normal_matrix: [[f32; 4]; 4],
    pub joint_matrices: Vec<[[f32; 4]; 4]>,
    pub lod_index_count: Option<u32>,
}

/// 逻辑线程发布给渲染线程的一整帧。
///
/// 相机、灯光、材质和 draw list 来自同一个 tick，整体替换，不会出现
/// 「相机是新的、变换是旧的」的撕裂。
#[derive(Clone)]
pub struct FrameSnapshot {
    pub tick: u64,
    /// 相机 view-projection（列主序，与 `Camera::view_projection_raw` 相同）。
    pub view_projection: [[f32; 4]; 4],
    /// 相机 view-projection 的逆（地形/粒子相机 uniform 用）。
    pub inverse_view_projection: [[f32; 4]; 4],
    pub camera_position: [f32; 3],
    pub ambient: [f32; 3],
    pub lights: Vec<Light>,
    /// 本次 draw 的材质库（纹理句柄按它解析）。
    pub materials: Arc<MaterialLibrary>,
    pub draws: Vec<FrameDraw>,
    /// `SceneRenderer::build_queue` 算出的统计（缺失材质数等）。
    pub stats: RenderStats,
}

impl FrameSnapshot {
    /// 重建渲染器需要的借用视图。
    ///
    /// 注意：返回的 `RenderQueue` 借用 `self`，不能比 `self` 活得更久。
    pub fn render_queue(&self) -> RenderQueue<'_> {
        RenderQueue {
            commands: self
                .draws
                .iter()
                .map(|draw| RenderCommand {
                    entity_id: &draw.entity_id,
                    mesh: &draw.mesh,
                    material: &draw.material,
                    model_matrix: draw.model_matrix,
                    normal_matrix: draw.normal_matrix,
                    joint_matrices: &draw.joint_matrices,
                    lod_index_count: draw.lod_index_count,
                })
                .collect(),
            stats: self.stats,
        }
    }
}

/// 逻辑线程侧的提取器：负责把借用的 `Scene` 一帧转成拥有的快照。
#[derive(Default)]
pub struct FrameExtractor {
    mesh_cache: HashMap<MeshId, Arc<ModelMesh>>,
    tick: u64,
}

impl FrameExtractor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// 视锥剔除 + 提取一帧。
    ///
    /// `scene_renderer` 的相机位置（LOD 选择用）会在这里被更新。
    pub fn extract(
        &mut self,
        scene: &Scene,
        scene_renderer: &mut SceneRenderer,
        camera: &Camera,
        lights: Vec<Light>,
        ambient: [f32; 3],
    ) -> FrameSnapshot {
        let materials = Arc::new(scene.materials.clone());
        self.extract_with_materials(scene, scene_renderer, camera, lights, ambient, materials)
    }

    /// 同 [`extract`](Self::extract)，但材质库用调用方给的 `Arc`。
    ///
    /// 原生预览路径的材质库带贴图像素，不能每 tick clone；逻辑侧只在材质
    /// 变化（加载/热重载）时重建一次 `Arc<MaterialLibrary>`。
    pub fn extract_with_materials(
        &mut self,
        scene: &Scene,
        scene_renderer: &mut SceneRenderer,
        camera: &Camera,
        lights: Vec<Light>,
        ambient: [f32; 3],
        materials: Arc<MaterialLibrary>,
    ) -> FrameSnapshot {
        self.tick = self.tick.wrapping_add(1);
        scene_renderer.set_camera_position(camera.camera_position_raw());

        let frustum = camera.frustum();
        let queue = scene.render_queue(scene_renderer, Some(&frustum));

        let mut draws = Vec::with_capacity(queue.commands.len());
        let mut seen: HashSet<MeshId> = HashSet::with_capacity(queue.commands.len());
        for command in &queue.commands {
            seen.insert(command.mesh.id);
            let mesh = self
                .mesh_cache
                .entry(command.mesh.id)
                .or_insert_with(|| Arc::new(command.mesh.clone()))
                .clone();
            draws.push(FrameDraw {
                entity_id: command.entity_id.to_string(),
                mesh,
                material: command.material.clone(),
                model_matrix: command.model_matrix,
                normal_matrix: command.normal_matrix,
                joint_matrices: command.joint_matrices.to_vec(),
                lod_index_count: command.lod_index_count,
            });
        }
        // 不再被任何 draw 引用的网格缓存项丢弃（对象删除 / 换网格）。
        self.mesh_cache.retain(|id, _| seen.contains(id));
        let inverse_view_projection = {
            use cgmath::SquareMatrix;
            camera
                .view_projection_matrix()
                .invert()
                .unwrap_or_else(cgmath::Matrix4::identity)
                .into()
        };

        FrameSnapshot {
            tick: self.tick,
            view_projection: camera.view_projection_raw(),
            inverse_view_projection,
            camera_position: camera.camera_position_raw(),
            ambient,
            lights,
            materials,
            draws,
            stats: queue.stats,
        }
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 最新快照槽
// ───────────────────────────────────────────────────────────────────────────

/// 只保留最新一份 `FrameSnapshot` 的邮箱（逻辑线程写、渲染线程读）。
pub struct SnapshotMailbox {
    latest: Mutex<Option<Arc<FrameSnapshot>>>,
    changed: Condvar,
}

impl Default for SnapshotMailbox {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotMailbox {
    pub fn new() -> Self {
        Self {
            latest: Mutex::new(None),
            changed: Condvar::new(),
        }
    }

    /// 发布新快照，旧快照被替换（渲染慢时丢帧，不排队）。
    pub fn store(&self, snapshot: Arc<FrameSnapshot>) {
        let mut guard = self.latest.lock().unwrap();
        *guard = Some(snapshot);
        self.changed.notify_all();
    }

    /// 读最新快照；首帧尚未发布时返回 `None`。
    pub fn load(&self) -> Option<Arc<FrameSnapshot>> {
        self.latest.lock().unwrap().clone()
    }

    /// 等待 tick 不小于 `min_tick` 的快照（测试 / 工具用）。
    pub fn wait_for_tick(&self, min_tick: u64, timeout: Duration) -> Option<Arc<FrameSnapshot>> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.latest.lock().unwrap();
        loop {
            if let Some(snapshot) = guard.as_ref() {
                if snapshot.tick >= min_tick {
                    return Some(snapshot.clone());
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (next, wait) = self.changed.wait_timeout(guard, deadline - now).unwrap();
            guard = next;
            if wait.timed_out() {
                return guard
                    .as_ref()
                    .filter(|snapshot| snapshot.tick >= min_tick)
                    .cloned();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(tick: u64) -> FrameSnapshot {
        FrameSnapshot {
            tick,
            view_projection: [[0.0; 4]; 4],
            inverse_view_projection: [[0.0; 4]; 4],
            camera_position: [0.0; 3],
            ambient: [0.0; 3],
            lights: Vec::new(),
            materials: Arc::new(MaterialLibrary::default()),
            draws: Vec::new(),
            stats: RenderStats::default(),
        }
    }

    #[test]
    fn mailbox_keeps_only_latest_and_wakes_waiter() {
        let mailbox = Arc::new(SnapshotMailbox::new());
        assert!(mailbox.load().is_none());

        let producer = mailbox.clone();
        let handle = std::thread::spawn(move || {
            producer.store(Arc::new(snapshot(1)));
            producer.store(Arc::new(snapshot(2)));
        });
        let got = mailbox
            .wait_for_tick(2, Duration::from_secs(2))
            .expect("waiter should be woken until tick 2 is stored");
        assert_eq!(got.tick, 2, "只保留最新一份快照");
        handle.join().unwrap();
        assert_eq!(mailbox.load().unwrap().tick, 2);
        assert!(
            mailbox.wait_for_tick(3, Duration::from_millis(20)).is_none(),
            "没有更新的快照时等待应超时返回 None"
        );
    }
}
