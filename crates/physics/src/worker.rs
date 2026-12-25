//! 物理工作线程：`PhysicsWorld` 归一个专属线程所有，逻辑侧只通过命令批次与快照交互。
//!
//! 线程模型（第一阶段）：
//!
//! ```text
//! 逻辑侧                             物理线程
//!   queue(PhysicsCommand) ──批次──▶  apply commands
//!   request_step(dt)                 scene.step(dt)
//!   commit_tick()                    publish PhysicsView（最新一份）
//!   latest_view() ◀──最新值槽──────── PhysicsView { tick, bodies, grounded }
//! ```
//!
//! 约定：
//! * [`BodyId`] 由逻辑侧分配，是整个边界上唯一的刚体标识；rapier 的
//!   `BodyHandle` 只在物理线程内部存在，不跨线程。
//! * 查询（位置 / 速度 / 是否着地）读的是**最近一次发布的快照**，因此
//!   当帧写入的命令/步进结果通常要到下一逻辑 tick 才能读到（至多一 tick 延迟）。
//! * 物理线程由逻辑 tick 驱动：逻辑侧调用 [`PhysicsClient::commit_tick`] 才
//!   会得到一批命令（外加可选的 `step`）；没有提交就没有步进。
//! * 至多一批在途：提交下一批之前会等上一批处理完（只等物理，不等渲染）。
//!   物理线程发布快照后通过 ack 通道确认。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::handles::BodyHandle;
use crate::math::{quat_from_tuple, vec3_from_tuple, Vec3};
use crate::scene::PhysicsScene;
use crate::shapes::ShapeDesc;
use crate::world::{BodyDesc, PhysicsWorld};
use crate::SceneId;

/// 逻辑侧分配的不透明刚体标识。
///
/// 与 rapier 的 `BodyHandle` 无关：逻辑侧创建/删除/查询都只认这个 id，
/// 物理线程内部维护 `BodyId → BodyHandle` 的映射。id 永不复用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BodyId(pub u64);

impl BodyId {
    #[inline]
    pub fn raw(self) -> u64 {
        self.0
    }
}

/// 逻辑侧发往物理线程的一条命令。按提交顺序执行。
#[derive(Debug, Clone)]
pub enum PhysicsCommand {
    /// 创建刚体。若 `id` 已存在，先移除旧刚体再创建（调试/重置场景用）。
    AddBody {
        id: BodyId,
        desc: BodyDesc,
        shape: ShapeDesc,
    },
    RemoveBody {
        id: BodyId,
    },
    ApplyImpulse {
        id: BodyId,
        impulse: [f32; 3],
        wake_up: bool,
    },
    SetTranslation {
        id: BodyId,
        translation: [f32; 3],
        wake_up: bool,
    },
    /// 四元数顺序 (x, y, z, w)。
    SetRotation {
        id: BodyId,
        rotation: [f32; 4],
        wake_up: bool,
    },
    SetLinVel {
        id: BodyId,
        velocity: [f32; 3],
        wake_up: bool,
    },
    SetGravity {
        gravity: [f32; 3],
    },
    /// 从刚体位置向下短射线检测地面（与旧 `physics_check_ground` 等价），
    /// 结果写入下一份 [`PhysicsView::grounded`]。
    ProbeGround {
        id: BodyId,
        half_height: f32,
        radius: f32,
    },
}

/// 一次逻辑 tick 提交给物理线程的批次。
#[derive(Debug, Clone)]
pub struct PhysicsBatch {
    pub tick: u64,
    pub commands: Vec<PhysicsCommand>,
    /// `Some(dt)` 表示应用完命令后调用一次 `PhysicsScene::step(dt)`。
    /// `None` 只应用命令并发布快照（暂停 / 仅改状态时用）。
    pub step_dt: Option<f32>,
}

/// 物理线程发布的单刚体状态。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BodyState {
    pub translation: [f32; 3],
    /// (x, y, z, w)。
    pub rotation: [f32; 4],
    pub linear_velocity: [f32; 3],
    pub angular_velocity: [f32; 3],
}

/// 物理线程发布的整体快照（只发布最新一份）。
#[derive(Debug, Clone, Default)]
pub struct PhysicsView {
    pub tick: u64,
    /// 物理世界代际：重建世界后自增，旧代际的快照应被丢弃。
    pub generation: u64,
    pub bodies: HashMap<BodyId, BodyState>,
    /// 最近一次 [`PhysicsCommand::ProbeGround`] 的结果。
    pub grounded: HashMap<BodyId, bool>,
}

impl PhysicsView {
    #[inline]
    pub fn body(&self, id: BodyId) -> Option<&BodyState> {
        self.bodies.get(&id)
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 最新值槽
// ───────────────────────────────────────────────────────────────────────────

struct ViewMailbox {
    view: Mutex<Arc<PhysicsView>>,
    changed: Condvar,
}

impl ViewMailbox {
    fn new() -> Self {
        Self {
            view: Mutex::new(Arc::new(PhysicsView::default())),
            changed: Condvar::new(),
        }
    }

    fn store(&self, view: PhysicsView) {
        let mut guard = self.view.lock().unwrap();
        *guard = Arc::new(view);
        self.changed.notify_all();
    }

    fn load(&self) -> Arc<PhysicsView> {
        self.view.lock().unwrap().clone()
    }

    fn wait_for_tick(&self, tick: u64, timeout: Duration) -> Option<Arc<PhysicsView>> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.view.lock().unwrap();
        loop {
            if guard.tick >= tick {
                return Some(guard.clone());
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (next, wait) = self
                .changed
                .wait_timeout(guard, deadline - now)
                .unwrap();
            guard = next;
            if wait.timed_out() && guard.tick < tick {
                return None;
            }
        }
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 逻辑侧客户端
// ───────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct Pending {
    commands: Vec<PhysicsCommand>,
    step_accum: f32,
    want_step: bool,
}

enum WorkerMessage {
    Batch(PhysicsBatch),
    Shutdown,
}

/// 逻辑侧持有的物理代理。
///
/// 所有方法都可以从逻辑线程安全调用（内部用锁保护待提交缓冲）。它不发
/// 阻塞式查询：`body_state` / `grounded` 读最近一份 [`PhysicsView`]。
pub struct PhysicsClient {
    tx: SyncSender<WorkerMessage>,
    ack_rx: Mutex<Receiver<u64>>,
    mailbox: Arc<ViewMailbox>,
    pending: Mutex<Pending>,
    next_body_id: AtomicU64,
    next_tick: AtomicU64,
    /// 最近一次已提交但尚未收到 ack 的 tick（至多一个）。
    in_flight: Mutex<Option<u64>>,
    generation: u64,
}

impl PhysicsClient {
    /// 分配一个新的刚体 id（永不复用，逻辑侧单线程内调用）。
    pub fn alloc_body_id(&self) -> BodyId {
        BodyId(self.next_body_id.fetch_add(1, Ordering::Relaxed))
    }

    /// 排队一条命令，随下一次 [`commit_tick`](Self::commit_tick) 发出。
    pub fn push(&self, command: PhysicsCommand) {
        self.pending.lock().unwrap().commands.push(command);
    }

    /// 请求下一次 `commit_tick` 时执行一次 `step(dt)`。
    ///
    /// 同一 tick 内多次调用会累加 dt；`PhysicsScene::step` 仍只调用一次。
    pub fn request_step(&self, dt: f32) {
        let mut pending = self.pending.lock().unwrap();
        pending.step_accum += dt;
        pending.want_step = true;
    }

    /// 把本 tick 排队的内容作为一批提交给物理线程，返回批次 tick。
    ///
    /// 若上一批尚未处理完，会等待它的 ack（至多一批在途）。没有命令也没有
    /// 步进请求时返回 `None`，不产生空批次。
    pub fn commit_tick(&self) -> Option<u64> {
        let (commands, step_dt) = {
            let mut pending = self.pending.lock().unwrap();
            if pending.commands.is_empty() && !pending.want_step {
                return None;
            }
            let commands = std::mem::take(&mut pending.commands);
            let step_dt = if pending.want_step {
                pending.want_step = false;
                Some(std::mem::take(&mut pending.step_accum))
            } else {
                None
            };
            (commands, step_dt)
        };

        self.wait_in_flight();

        let tick = self.next_tick.fetch_add(1, Ordering::SeqCst) + 1;
        let batch = PhysicsBatch {
            tick,
            commands,
            step_dt,
        };
        if self.tx.send(WorkerMessage::Batch(batch)).is_err() {
            // 物理线程已退出（panic / shutdown）。
            return None;
        }
        *self.in_flight.lock().unwrap() = Some(tick);
        Some(tick)
    }

    fn wait_in_flight(&self) {
        let Some(tick) = *self.in_flight.lock().unwrap() else {
            return;
        };
        let ack = self.ack_rx.lock().unwrap();
        loop {
            match ack.recv() {
                Ok(acked) if acked < tick => continue,
                // ack 到达，或物理线程已退出：两种情况下都不再有在途批次。
                Ok(_) | Err(_) => break,
            }
        }
        drop(ack);
        *self.in_flight.lock().unwrap() = None;
    }

    /// 最近一份物理快照（Arc 共享，不复制 bodies）。
    pub fn latest_view(&self) -> Arc<PhysicsView> {
        self.mailbox.load()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 读最近快照里的刚体状态；尚未创建或从未步进时为 `None`。
    pub fn body_state(&self, id: BodyId) -> Option<BodyState> {
        self.mailbox.load().bodies.get(&id).copied()
    }

    /// 读最近一次地面探测结果（没有则为 `false`）。
    pub fn grounded(&self, id: BodyId) -> bool {
        self.mailbox
            .load()
            .grounded
            .get(&id)
            .copied()
            .unwrap_or(false)
    }

    /// 等待物理线程发布 tick 不小于 `min_tick` 的快照（测试 / 工具用）。
    pub fn wait_for_view(&self, min_tick: u64, timeout: Duration) -> Option<Arc<PhysicsView>> {
        self.mailbox.wait_for_tick(min_tick, timeout)
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 物理线程持有者
// ───────────────────────────────────────────────────────────────────────────

/// 物理线程的持有者：析构时发 Shutdown 并 join 物理线程。
pub struct PhysicsService {
    client: Arc<PhysicsClient>,
    join: Option<JoinHandle<()>>,
}

impl PhysicsService {
    /// 创建 `PhysicsWorld` 与一个场景并启动专属物理线程。
    pub fn spawn(gravity: [f32; 3]) -> Self {
        let mut world = PhysicsWorld::new();
        let scene_id = world.create_scene(vec3_from_tuple((gravity[0], gravity[1], gravity[2])));

        // 批次有界：逻辑侧「至多一批在途」再加上这个上限做兜底。
        let (tx, rx) = mpsc::sync_channel::<WorkerMessage>(2);
        let (ack_tx, ack_rx) = mpsc::channel::<u64>();
        let mailbox = Arc::new(ViewMailbox::new());

        let worker_mailbox = mailbox.clone();
        let join = thread::Builder::new()
            .name("geese-physics".to_string())
            .spawn(move || worker_loop(world, scene_id, rx, ack_tx, worker_mailbox))
            .expect("failed to spawn physics thread");

        let client = Arc::new(PhysicsClient {
            tx,
            ack_rx: Mutex::new(ack_rx),
            mailbox,
            pending: Mutex::new(Pending::default()),
            next_body_id: AtomicU64::new(1),
            next_tick: AtomicU64::new(0),
            in_flight: Mutex::new(None),
            generation: 1,
        });

        Self {
            client,
            join: Some(join),
        }
    }

    /// 逻辑侧客户端（Arc 克隆）。
    pub fn client(&self) -> Arc<PhysicsClient> {
        self.client.clone()
    }

    /// 让物理线程处理完已排队的批次后退出，并等待它结束。可重复调用。
    pub fn shutdown(&mut self) {
        let Some(join) = self.join.take() else {
            return;
        };
        // 线程可能已经 panic，此时 send 失败也无妨。
        let _ = self.client.tx.send(WorkerMessage::Shutdown);
        if join.join().is_err() {
            eprintln!("[physics] worker thread panicked");
        }
    }
}

impl Drop for PhysicsService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 物理线程主循环
// ───────────────────────────────────────────────────────────────────────────

fn worker_loop(
    mut world: PhysicsWorld,
    scene_id: SceneId,
    rx: Receiver<WorkerMessage>,
    ack_tx: Sender<u64>,
    mailbox: Arc<ViewMailbox>,
) {
    let generation = 1u64;
    let mut bodies: HashMap<BodyId, BodyHandle> = HashMap::new();
    let mut grounded: HashMap<BodyId, bool> = HashMap::new();

    while let Ok(message) = rx.recv() {
        let batch = match message {
            WorkerMessage::Shutdown => break,
            WorkerMessage::Batch(batch) => batch,
        };

        {
            let Some(scene) = world.scene_mut(scene_id) else {
                eprintln!("[physics] scene missing, worker exits");
                break;
            };
            for command in batch.commands {
                apply_command(scene, &mut bodies, &mut grounded, command);
            }
            if let Some(dt) = batch.step_dt {
                scene.step(dt);
            }
            let view = build_view(scene, generation, batch.tick, &bodies, &grounded);
            mailbox.store(view);
        }
        // 发布之后再 ack：收到 ack 即保证对应快照已可读。
        if ack_tx.send(batch.tick).is_err() {
            break;
        }
    }
}

fn apply_command(
    scene: &mut PhysicsScene,
    bodies: &mut HashMap<BodyId, BodyHandle>,
    grounded: &mut HashMap<BodyId, bool>,
    command: PhysicsCommand,
) {
    match command {
        PhysicsCommand::AddBody { id, desc, shape } => {
            if let Some(old) = bodies.remove(&id) {
                scene.remove_body(old);
            }
            grounded.remove(&id);
            match scene.add_body(desc, shape) {
                Ok((handle, _collider)) => {
                    bodies.insert(id, handle);
                }
                Err(error) => eprintln!("[physics] add_body({id:?}) failed: {error}"),
            }
        }
        PhysicsCommand::RemoveBody { id } => {
            grounded.remove(&id);
            if let Some(handle) = bodies.remove(&id) {
                scene.remove_body(handle);
            }
        }
        PhysicsCommand::ApplyImpulse {
            id,
            impulse,
            wake_up,
        } => {
            if let Some(handle) = bodies.get(&id).copied() {
                scene.apply_impulse(
                    handle,
                    vec3_from_tuple((impulse[0], impulse[1], impulse[2])),
                    wake_up,
                );
            }
        }
        PhysicsCommand::SetTranslation {
            id,
            translation,
            wake_up,
        } => {
            if let Some(handle) = bodies.get(&id).copied() {
                scene.set_translation(
                    handle,
                    vec3_from_tuple((translation[0], translation[1], translation[2])),
                    wake_up,
                );
            }
        }
        PhysicsCommand::SetRotation {
            id,
            rotation,
            wake_up,
        } => {
            if let Some(handle) = bodies.get(&id).copied() {
                scene.set_rotation(
                    handle,
                    quat_from_tuple((rotation[0], rotation[1], rotation[2], rotation[3])),
                    wake_up,
                );
            }
        }
        PhysicsCommand::SetLinVel {
            id,
            velocity,
            wake_up,
        } => {
            if let Some(handle) = bodies.get(&id).copied() {
                scene.set_linvel(
                    handle,
                    vec3_from_tuple((velocity[0], velocity[1], velocity[2])),
                    wake_up,
                );
            }
        }
        PhysicsCommand::SetGravity { gravity } => {
            scene.set_gravity(vec3_from_tuple((gravity[0], gravity[1], gravity[2])));
        }
        PhysicsCommand::ProbeGround {
            id,
            half_height,
            radius,
        } => {
            let Some(handle) = bodies.get(&id).copied() else {
                grounded.remove(&id);
                return;
            };
            let Some(iso) = scene.body_isometry(handle) else {
                grounded.remove(&id);
                return;
            };
            // 起点比刚体底端高 0.02：如果从底端往下 0.02（旧实现）会落进地面内部，
            // rapier 对「起点在实心形状内部」的射线返回 toi=0、法线为零，永远判不成着地。
            let origin = Vec3::new(
                iso.translation.x,
                iso.translation.y - half_height - radius + 0.02,
                iso.translation.z,
            );
            let dir = Vec3::new(0.0, -1.0, 0.0);
            let hit = scene
                .cast_ray_excluding(origin, dir, 0.3, true, handle)
                .map(|hit| hit.normal.1 > 0.5)
                .unwrap_or(false);
            grounded.insert(id, hit);
        }
    }
}

fn build_view(
    scene: &PhysicsScene,
    generation: u64,
    tick: u64,
    bodies: &HashMap<BodyId, BodyHandle>,
    grounded: &HashMap<BodyId, bool>,
) -> PhysicsView {
    let mut states = HashMap::with_capacity(bodies.len());
    for (&id, &handle) in bodies {
        let Some(iso) = scene.body_isometry(handle) else {
            continue;
        };
        let linvel = scene.body_linvel(handle).unwrap_or(Vec3::ZERO);
        let angvel = scene.body_angvel(handle).unwrap_or(Vec3::ZERO);
        states.insert(
            id,
            BodyState {
                translation: [iso.translation.x, iso.translation.y, iso.translation.z],
                rotation: [iso.rotation.x, iso.rotation.y, iso.rotation.z, iso.rotation.w],
                linear_velocity: [linvel.x, linvel.y, linvel.z],
                angular_velocity: [angvel.x, angvel.y, angvel.z],
            },
        );
    }
    PhysicsView {
        tick,
        generation,
        bodies: states,
        grounded: grounded.clone(),
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 测试
// ───────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    fn fall_world() -> (PhysicsService, Arc<PhysicsClient>, BodyId) {
        let service = PhysicsService::spawn([0.0, -9.81, 0.0]);
        let client = service.client();
        let id = client.alloc_body_id();
        let desc = BodyDesc::new(crate::BodyKind::Dynamic)
            .position(crate::math::iso_from_parts((0.0, 10.0, 0.0), (0.0, 0.0, 0.0, 1.0)));
        client.push(PhysicsCommand::AddBody {
            id,
            desc,
            shape: ShapeDesc::ball(0.5),
        });
        (service, client, id)
    }

    #[test]
    fn body_falls_on_physics_thread_and_views_advance() {
        let (mut service, client, id) = fall_world();

        client.request_step(1.0 / 60.0);
        let tick1 = client.commit_tick().expect("first batch");
        let view1 = client
            .wait_for_view(tick1, WAIT)
            .expect("physics thread publishes first view");
        assert_eq!(view1.tick, tick1);
        let y1 = view1.body(id).expect("body state").translation[1];
        assert!(y1 < 10.0, "刚体应在重力下下落，y1={y1}");
        assert!(view1.body(id).unwrap().linear_velocity[1] < 0.0);

        client.request_step(1.0 / 60.0);
        let tick2 = client.commit_tick().expect("second batch");
        let view2 = client.wait_for_view(tick2, WAIT).expect("second view");
        assert_eq!(view2.tick, tick2);
        let y2 = view2.body(id).expect("body state").translation[1];
        assert!(y2 < y1, "第二次步进后应更低：y2={y2} y1={y1}");
        assert_eq!(view2.bodies.len(), 1);

        // 逻辑侧读最新快照应与发布的 view 一致。
        let latest = client.latest_view();
        assert_eq!(latest.tick, tick2);

        service.shutdown();
    }

    #[test]
    fn commands_apply_in_order_and_removed_body_disappears() {
        let (mut service, client, id) = fall_world();

        // 先创建（第一批只加刚体不步进）→ 等快照里有这个刚体。
        let tick1 = client.commit_tick().expect("add batch");
        let view1 = client.wait_for_view(tick1, WAIT).expect("add view");
        assert!(view1.body(id).is_some());

        // 下一批：设速度 + 步进。
        client.push(PhysicsCommand::SetLinVel {
            id,
            velocity: [0.0, 0.0, 0.0],
            wake_up: true,
        });
        client.request_step(1.0 / 60.0);
        let tick2 = client.commit_tick().expect("step batch");
        let view2 = client.wait_for_view(tick2, WAIT).expect("step view");
        let y = view2.body(id).unwrap().translation[1];
        assert!(y < 10.0, "步进后应下落，y={y}");

        // 下一批：删除。删除后快照中不再有该刚体。
        client.push(PhysicsCommand::RemoveBody { id });
        let tick3 = client.commit_tick().expect("remove batch");
        let view3 = client.wait_for_view(tick3, WAIT).expect("remove view");
        assert!(view3.body(id).is_none());
        assert!(view3.bodies.is_empty());

        service.shutdown();
    }

    #[test]
    fn step_is_driven_by_logic_tick() {
        let (mut service, client, id) = fall_world();

        // 只有 AddBody、没有 step：发布快照，但位置不变。
        let tick1 = client.commit_tick().expect("add batch");
        let view1 = client.wait_for_view(tick1, WAIT).expect("add view");
        assert_eq!(view1.body(id).unwrap().translation[1], 10.0);
        assert_eq!(view1.body(id).unwrap().linear_velocity, [0.0; 3]);

        // 什么都不提交：tick 不前进。
        assert_eq!(client.commit_tick(), None);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(client.latest_view().tick, tick1);

        // 再提交一个只有 step 的批次。
        client.request_step(1.0 / 60.0);
        let tick2 = client.commit_tick().expect("step batch");
        let view2 = client.wait_for_view(tick2, WAIT).expect("step view");
        assert!(view2.body(id).unwrap().translation[1] < 10.0);

        service.shutdown();
    }

    #[test]
    fn set_gravity_and_set_translation_round_trip() {
        let (mut service, client, id) = fall_world();

        client.push(PhysicsCommand::SetGravity {
            gravity: [0.0, 0.0, 0.0],
        });
        client.push(PhysicsCommand::SetTranslation {
            id,
            translation: [3.0, 4.0, 5.0],
            wake_up: true,
        });
        client.request_step(1.0 / 60.0);
        let tick = client.commit_tick().expect("batch");
        let view = client.wait_for_view(tick, WAIT).expect("view");
        let state = view.body(id).expect("body state");
        assert!((state.translation[0] - 3.0).abs() < 1e-4);
        assert!((state.translation[1] - 4.0).abs() < 1e-4);
        assert!((state.translation[2] - 5.0).abs() < 1e-4);
        // 无重力 → 速度保持 0。
        assert!(state.linear_velocity[1].abs() < 1e-4);

        service.shutdown();
    }

    #[test]
    fn ground_probe_reports_grounded_after_settling() {
        let mut service = PhysicsService::spawn([0.0, -9.81, 0.0]);
        let client = service.client();

        // 地面：顶面在 y=0。
        let ground = client.alloc_body_id();
        client.push(PhysicsCommand::AddBody {
            id: ground,
            desc: BodyDesc::new(crate::BodyKind::Fixed)
                .position(crate::math::iso_from_parts((0.0, -0.5, 0.0), (0.0, 0.0, 0.0, 1.0))),
            shape: ShapeDesc::cuboid(10.0, 0.5, 10.0),
        });

        // 动态球：半径 0.5，从 y=1.0（底面恰在 y=0.5）落下。
        let ball = client.alloc_body_id();
        client.push(PhysicsCommand::AddBody {
            id: ball,
            desc: BodyDesc::new(crate::BodyKind::Dynamic)
                .position(crate::math::iso_from_parts((0.0, 1.5, 0.0), (0.0, 0.0, 0.0, 1.0))),
            shape: ShapeDesc::ball(0.5),
        });

        let mut last_tick = 0;
        for _ in 0..240 {
            client.push(PhysicsCommand::ProbeGround {
                id: ball,
                half_height: 0.0,
                radius: 0.5,
            });
            client.request_step(1.0 / 60.0);
            last_tick = client.commit_tick().expect("step batch");
        }
        let view = client.wait_for_view(last_tick, WAIT).expect("final view");
        assert_eq!(view.tick, last_tick);
        let y = view.body(ball).unwrap().translation[1];
        assert_eq!(view.grounded.get(&ball).copied(), Some(true), "球应停在地面上");
        assert!((y - 0.5).abs() < 0.05, "球心应在 y≈0.5，实际 {y}");

        service.shutdown();
    }
}
