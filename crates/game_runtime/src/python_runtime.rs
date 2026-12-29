//! 通用 Python 游戏运行时。
//!
//! 将游戏启动逻辑抽取为通用运行时，使任意 Python 游戏模块无需独立
//! Rust cdylib 即可运行。
//!
//! 用法：
//! ```python
//! from geese_game import run_game
//! run_game("my_game_module", "Game", "My Game", 1280, 720)
//! ```
//!
//! Python 游戏模块需要提供指定类（`game_class_name`），该类须有
//! `update(bridge, dt)` 方法。灯光和材质通过 EngineBridge 由 Python
//! 脚本自行配置（`bridge.light_add_directional(...)` 等）。
//!
//! ## 线程（桌面）
//!
//! ```text
//! 主线程（winit 事件泵 + 输入转发）──逻辑命令──▶ 逻辑线程（Python/GIL + Scene + Camera + behavior）
//!        │                                              │ 最新 FrameSnapshot
//!        └──── Render / Resize 通知 ──▶ 渲染线程（wgpu + GPU 缓存）◀─┘
//!                                        逻辑线程 ──PhysicsBatch──▶ 物理线程（PhysicsWorld）
//! ```
//!
//! 主线程在进入事件循环前释放 GIL；逻辑线程每个固定 tick（60Hz）自己
//! `with_gil` 跑 `update` 并发布一份拥有所有权的 `FrameSnapshot`。渲染线程
//! 与物理线程都不触碰 Python。逻辑与物理、逻辑与渲染之间都是「最新值槽 +
//! 至多一批在途 / 有界重绘通知」，互不阻塞（物理落后时逻辑等上一批物理）。

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use camera::{Camera, CameraMode};
use cgmath::Point3;
use input::{InputEvent, InputState};
use physics::{PhysicsClient, PhysicsService};
use pyo3::prelude::*;
use render::SceneRenderer;
use scene::Scene;
use winit::{
    event::{ElementState, Event, KeyEvent, WindowEvent},
    event_loop::ControlFlow,
    keyboard::{KeyCode, PhysicalKey},
    window::WindowAttributes,
};

use crate::frame::{FrameExtractor, FrameSnapshot, SnapshotMailbox};
use crate::render_thread::RenderThread;

/// winit KeyCode → input::KeyCode 映射。
fn map_key_code(kc: KeyCode) -> Option<input::KeyCode> {
    Some(match kc {
        KeyCode::KeyA => input::KeyCode::A,
        KeyCode::KeyB => input::KeyCode::B,
        KeyCode::KeyC => input::KeyCode::C,
        KeyCode::KeyD => input::KeyCode::D,
        KeyCode::KeyE => input::KeyCode::E,
        KeyCode::KeyF => input::KeyCode::F,
        KeyCode::KeyG => input::KeyCode::G,
        KeyCode::KeyH => input::KeyCode::H,
        KeyCode::KeyI => input::KeyCode::I,
        KeyCode::KeyJ => input::KeyCode::J,
        KeyCode::KeyK => input::KeyCode::K,
        KeyCode::KeyL => input::KeyCode::L,
        KeyCode::KeyM => input::KeyCode::M,
        KeyCode::KeyN => input::KeyCode::N,
        KeyCode::KeyO => input::KeyCode::O,
        KeyCode::KeyP => input::KeyCode::P,
        KeyCode::KeyQ => input::KeyCode::Q,
        KeyCode::KeyR => input::KeyCode::R,
        KeyCode::KeyS => input::KeyCode::S,
        KeyCode::KeyT => input::KeyCode::T,
        KeyCode::KeyU => input::KeyCode::U,
        KeyCode::KeyV => input::KeyCode::V,
        KeyCode::KeyW => input::KeyCode::W,
        KeyCode::KeyX => input::KeyCode::X,
        KeyCode::KeyY => input::KeyCode::Y,
        KeyCode::KeyZ => input::KeyCode::Z,
        KeyCode::Digit0 => input::KeyCode::Num0,
        KeyCode::Digit1 => input::KeyCode::Num1,
        KeyCode::Digit2 => input::KeyCode::Num2,
        KeyCode::Digit3 => input::KeyCode::Num3,
        KeyCode::Digit4 => input::KeyCode::Num4,
        KeyCode::Digit5 => input::KeyCode::Num5,
        KeyCode::Digit6 => input::KeyCode::Num6,
        KeyCode::Digit7 => input::KeyCode::Num7,
        KeyCode::Digit8 => input::KeyCode::Num8,
        KeyCode::Digit9 => input::KeyCode::Num9,
        KeyCode::F1 => input::KeyCode::F1,
        KeyCode::F2 => input::KeyCode::F2,
        KeyCode::F3 => input::KeyCode::F3,
        KeyCode::F4 => input::KeyCode::F4,
        KeyCode::F5 => input::KeyCode::F5,
        KeyCode::F6 => input::KeyCode::F6,
        KeyCode::F7 => input::KeyCode::F7,
        KeyCode::F8 => input::KeyCode::F8,
        KeyCode::F9 => input::KeyCode::F9,
        KeyCode::F10 => input::KeyCode::F10,
        KeyCode::F11 => input::KeyCode::F11,
        KeyCode::F12 => input::KeyCode::F12,
        KeyCode::Escape => input::KeyCode::Escape,
        KeyCode::Tab => input::KeyCode::Tab,
        KeyCode::Space => input::KeyCode::Space,
        KeyCode::Enter => input::KeyCode::Enter,
        KeyCode::Backspace => input::KeyCode::Backspace,
        KeyCode::ArrowLeft => input::KeyCode::Left,
        KeyCode::ArrowRight => input::KeyCode::Right,
        KeyCode::ArrowUp => input::KeyCode::Up,
        KeyCode::ArrowDown => input::KeyCode::Down,
        KeyCode::ShiftLeft => input::KeyCode::LeftShift,
        KeyCode::ShiftRight => input::KeyCode::RightShift,
        KeyCode::ControlLeft => input::KeyCode::LeftCtrl,
        KeyCode::ControlRight => input::KeyCode::RightCtrl,
        KeyCode::AltLeft => input::KeyCode::LeftAlt,
        KeyCode::AltRight => input::KeyCode::RightAlt,
        _ => return None,
    })
}

// ───────────────────────────────────────────────────────────────────────────
// 逻辑线程：Python(GIL) + Scene + Camera + behavior 都在这里，渲染在主线程。
// ───────────────────────────────────────────────────────────────────────────

/// 逻辑线程固定步长（秒）。渲染帧率与它解耦。
const LOGIC_DT: f32 = 1.0 / 60.0;

/// 主线程发给逻辑线程的命令。
pub(crate) enum LogicCommand {
    Input(InputEvent),
    Resize { width: u32, height: u32 },
    Exit,
}

/// 手动释放 GIL 的 RAII 守卫。
///
/// `Python::detach` 要求闭包 `Send`，但 winit `EventLoop`、wgpu 资源等主线程
/// 对象不是 `Send`（它们本来就只能留在主线程）。这里直接调用 CPython 的
/// `PyEval_SaveThread` / `PyEval_RestoreThread`：只释放 GIL，不移动任何对象。
/// 释放期间主线程闭包不再触碰 Python API（Python 全部在逻辑线程）。
struct GilReleased(*mut pyo3::ffi::PyThreadState);

impl GilReleased {
    fn new() -> Self {
        // SAFETY: 调用时当前线程持有 GIL（run_game 的 `Python<'_>` token）。
        unsafe { Self(pyo3::ffi::PyEval_SaveThread()) }
    }
}

impl Drop for GilReleased {
    fn drop(&mut self) {
        // SAFETY: 指针来自上面的 SaveThread；RAII 保证 panic 展开时也会恢复 GIL。
        unsafe { pyo3::ffi::PyEval_RestoreThread(self.0) }
    }
}

/// 逻辑线程独占的状态。全部由逻辑线程 move 进去，主线程不再访问。
struct LogicState {
    game: Py<PyAny>,
    scene: Scene,
    camera: Camera,
    scene_renderer: SceneRenderer,
    #[cfg(feature = "behaviors")]
    behavior_host: crate::behaviors::BehaviorHost,
    physics: Arc<PhysicsClient>,
    audio_api: Arc<py_engine::QueuedAudio>,
    render_path: Arc<py_engine::RenderPathState>,
    render_runtime: Arc<py_engine::RenderRuntimeState>,
}

/// 逻辑线程句柄。析构时发送 Exit 并 join。
struct LogicThread {
    tx: Sender<LogicCommand>,
    snapshot: Arc<SnapshotMailbox>,
    join: Option<JoinHandle<()>>,
}

impl LogicThread {
    fn spawn(state: LogicState) -> Self {
        let (tx, rx) = mpsc::channel();
        let snapshot = Arc::new(SnapshotMailbox::new());
        let thread_snapshot = snapshot.clone();
        let join = std::thread::Builder::new()
            .name("geese-logic".to_string())
            .spawn(move || logic_thread_main(state, rx, thread_snapshot))
            .expect("failed to spawn logic thread");
        Self {
            tx,
            snapshot,
            join: Some(join),
        }
    }

    fn send(&self, command: LogicCommand) {
        let _ = self.tx.send(command);
    }

    fn snapshot(&self) -> Option<Arc<FrameSnapshot>> {
        self.snapshot.load()
    }

    /// 与渲染线程共享的「最新快照」槽。
    fn mailbox(&self) -> Arc<SnapshotMailbox> {
        self.snapshot.clone()
    }

    /// 逻辑线程是否已意外结束（不含正常 shutdown）。
    fn is_finished(&self) -> bool {
        self.join.as_ref().is_some_and(|join| join.is_finished())
    }

    fn shutdown(&mut self) {
        let Some(join) = self.join.take() else {
            return;
        };
        let _ = self.tx.send(LogicCommand::Exit);
        if join.join().is_err() {
            log::error!("[logic] 逻辑线程 panic");
        }
    }
}

impl Drop for LogicThread {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn logic_thread_main(
    mut state: LogicState,
    rx: Receiver<LogicCommand>,
    mailbox: Arc<SnapshotMailbox>,
) {
    let mut input_state = InputState::new();
    let mut extractor = FrameExtractor::new();
    let tick_duration = Duration::from_secs_f32(LOGIC_DT);
    let mut next_tick = Instant::now() + tick_duration;
    let mut exit = false;

    while !exit {
        // 等下一个固定节拍；期间处理输入/resize/退出命令（不轮询、不忙等）。
        loop {
            let now = Instant::now();
            if now >= next_tick {
                break;
            }
            match rx.recv_timeout(next_tick - now) {
                Ok(LogicCommand::Input(event)) => input_state.apply(&event),
                Ok(LogicCommand::Resize { width, height }) => {
                    state.camera.update_aspect(width, height);
                }
                Ok(LogicCommand::Exit) => {
                    exit = true;
                    break;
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
        // 节拍已到：把这一刻之前排队的命令也吃掉。
        while let Ok(command) = rx.try_recv() {
            match command {
                LogicCommand::Input(event) => input_state.apply(&event),
                LogicCommand::Resize { width, height } => {
                    state.camera.update_aspect(width, height);
                }
                LogicCommand::Exit => {
                    exit = true;
                    break;
                }
            }
        }
        if exit {
            break;
        }

        // ── 逻辑 tick ──
        // 1) Python game.update(bridge, dt)
        Python::with_gil(|py| {
            let bridge = py_engine::EngineBridge::new(
                &mut state.scene as *mut Scene,
                state.physics.clone(),
                &input_state as *const InputState,
                &mut state.camera as *mut Camera,
            )
            .with_audio(state.audio_api.clone())
            .with_render_path(state.render_path.clone())
            .with_render_runtime(state.render_runtime.clone());
            let bridge_py = Py::new(py, bridge).unwrap();
            let _ = state
                .game
                .bind(py)
                .call_method1("update", (&bridge_py, LOGIC_DT));
        });
        // 2) behavior 脚本
        #[cfg(feature = "behaviors")]
        {
            let exit_on_error = state.behavior_host.exits_on_error();
            let outcome = Python::with_gil(|py| -> PyResult<bool> {
                state.behavior_host.sync(py, &state.scene)?;
                if state.behavior_host.is_empty() {
                    return Ok(false);
                }
                state
                    .behavior_host
                    .update(py, &mut state.scene, LOGIC_DT)?;
                Ok(true)
            });
            match outcome {
                Ok(_) => {}
                Err(error) => {
                    log::error!("[behavior] {error}");
                    if exit_on_error {
                        std::process::exit(1);
                    }
                }
            }
        }
        state.scene.update_world_transforms();
        // 3) 本 tick 的物理命令 / step 请求提交给物理线程（至多一批在途）。
        state.physics.commit_tick();
        // 4) 提取拥有所有权的一帧并发布给渲染线程（最新值槽，旧帧丢弃）。
        let (lights, ambient) = py_engine::get_lights();
        let snapshot = extractor.extract(
            &state.scene,
            &mut state.scene_renderer,
            &state.camera,
            lights,
            ambient,
        );
        mailbox.store(Arc::new(snapshot));
        // 5) 清空本帧瞬时输入
        input_state.begin_frame();

        // 固定节拍推进；逻辑严重落后时不补帧，直接对齐到当前时间。
        next_tick += tick_duration;
        let now = Instant::now();
        if next_tick + tick_duration < now {
            next_tick = now + tick_duration;
        }
    }

    // 退出前给 behavior 脚本一次 end()。
    #[cfg(feature = "behaviors")]
    {
        let exit_on_error = state.behavior_host.exits_on_error();
        if let Err(error) = Python::with_gil(|py| state.behavior_host.end(py)) {
            log::error!("[behavior] end() 出错：{error}");
            if exit_on_error {
                std::process::exit(1);
            }
        }
    }
}

/// 通用 Python 游戏入口：启动任意 Python 游戏模块。
///
/// # 参数
/// - `game_module`: Python 模块名（如 `"jump_game"`）
/// - `game_class_name`: 游戏类名（如 `"Game"`），不能为空
/// - `window_title`: 窗口标题
/// - `width`: 窗口宽度
/// - `height`: 窗口高度
///
/// Python 游戏类须提供 `update(bridge, dt)` 方法，通过 EngineBridge
/// 配置场景、物理、材质和灯光。
///
/// ## 材质与灯光
/// - `scene.materials` 从 `py_engine::get_material_library()` 获取（Python 侧
///   通过 `EngineBridge.material_create()` 注册材质后，运行时自动读取）
/// - 灯光每帧从 `py_engine::get_lights()` 读取（Python 侧通过
///   `EngineBridge.light_add_directional()` 等静态方法配置全局灯光注册表）
#[pyfunction]
pub fn run_game(
    game_module: &str,
    game_class_name: &str,
    window_title: &str,
    width: u32,
    height: u32,
    py: Python<'_>,
) -> PyResult<()> {
    // ── 参数校验 ──
    if game_class_name.is_empty() {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "game_class_name must not be empty",
        ));
    }

    // 日志已由 launch_python_game 统一初始化（控制台 + NDJSON 文件）。

    // ── 导入 Python 游戏模块并按名称实例化 ──
    let py_game: Py<PyAny> = {
        let gm = py.import(game_module)?;
        let cls = gm.getattr(game_class_name).map_err(|_| {
            pyo3::exceptions::PyImportError::new_err(format!(
                "Class '{game_class_name}' not found in module '{game_module}'"
            ))
        })?;
        cls.call0()?.unbind()
    };

    // ── 窗口 ──
    let event_loop = winit::event_loop::EventLoop::new().unwrap();
    let window = event_loop
        .create_window(
            WindowAttributes::default()
                .with_title(window_title)
                .with_inner_size(winit::dpi::LogicalSize::new(width, height)),
        )
        .unwrap();

    let window = Arc::new(window);
    let size = window.inner_size();

    // 窗口在本线程创建；surface 的 raw handle 必须在创建窗口的线程上获取，
    // 所以 Instance / Surface 在这里创建后移交渲染线程（桌面平台两者都是 Send）。
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..Default::default()
    });
    let surface = instance.create_surface(window.clone()).unwrap();

    // 所有 wgpu 资源（instance / surface / device / queue / renderer / post 链）
    // 都归渲染线程；主线程只保留窗口与 winit 事件泵。
    let scene_renderer = SceneRenderer::new(render::Material::default());

    // ── 场景 / 物理 / 摄像机 ──
    let scene = {
        let bounds =
            math::AABB::new(Point3::new(-50., -50., -50.), Point3::new(50., 50., 50.));
        Scene::new(
            vec![],
            vec![],
            py_engine::get_material_library(),
            vec![],
            vec![],
            bounds,
            100,
            8,
        )
    };
    #[cfg(feature = "behaviors")]
    let behavior_host = crate::behaviors::BehaviorHost::new(&crate::behaviors::project_root());
    // 物理侧独立线程：逻辑侧只持有代理，不再直接接触 PhysicsScene。
    // 物理步进仍由 Python 显式调 `bridge.physics_step(dt)` 请求，但真正执行
    // 发生在每个逻辑 tick 末尾提交的批次里（见下方 commit_tick）。
    let physics_service = PhysicsService::spawn([0.0, -9.81, 0.0]);
    let physics_client = physics_service.client();
    let aspect = size.width as f32 / size.height.max(1) as f32;
    let camera = Camera::new(
        CameraMode::Orbit {
            yaw: 0.0,
            pitch: -0.35,
            focal_point: Point3::new(0.0, 0.8, 0.0),
            distance: 6.0,
            min_distance: 3.0,
            max_distance: 20.0,
        },
        aspect,
    );

    // ── 逻辑线程：Python + Scene + Camera + behavior 全部搬过去 ──
    // 主线程只保留 winit 事件泵（输入 / resize 转发）。
    // 渲染路径初始值必须与 render_thread 读取到的 EngineConfig 默认值一致。
    let audio_api = Arc::new(py_engine::QueuedAudio::new(
        |path, volume, looping, channel| {
            crate::audio_runtime::enqueue_play(path, volume, looping, channel)
        },
        crate::audio_runtime::enqueue_stop,
    ));
    let render_path = Arc::new(py_engine::RenderPathState::new(
        py_engine::RenderPathKind::ForwardPlus,
    ));
    let render_runtime = Arc::new(py_engine::RenderRuntimeState::new([
        size.width,
        size.height,
    ]));
    let logic = LogicThread::spawn(LogicState {
        game: py_game,
        scene,
        camera,
        scene_renderer,
        #[cfg(feature = "behaviors")]
        behavior_host,
        physics: physics_client,
        audio_api,
        render_path: render_path.clone(),
        render_runtime: render_runtime.clone(),
    });

    // ── 渲染线程：wgpu 资源全部搬过去 ──
    let render = RenderThread::spawn(
        instance,
        surface,
        window.clone(),
        logic.mailbox(),
        crate::behaviors::project_root(),
        render_path,
        render_runtime,
    );

    let mut last_sent_tick: Option<u64> = None;
    let mut minimized = false;

    // 主线程进入 winit 事件循环前释放 GIL：Python 对象全部在逻辑线程，
    // 由逻辑线程按 tick 自己 with_gil。
    let _gil = GilReleased::new();
    #[allow(deprecated)]
    let _ = event_loop.run(move |event, window_target| {
        window_target.set_control_flow(ControlFlow::Poll);
        match event {
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::CloseRequested => {
                    // 逻辑线程在 EventLoop 结束时由 LogicThread::drop 发 Exit 并 end 脚本。
                    window_target.exit();
                }
                WindowEvent::Resized(sz) => {
                    if sz.width == 0 || sz.height == 0 {
                        minimized = true;
                        return;
                    }
                    minimized = false;
                    logic.send(LogicCommand::Resize {
                        width: sz.width,
                        height: sz.height,
                    });
                    render.resize(sz.width, sz.height);
                }
                WindowEvent::KeyboardInput {
                    event:
                        KeyEvent {
                            physical_key: PhysicalKey::Code(kc),
                            state: es,
                            ..
                        },
                    ..
                } => {
                    let pressed = es == ElementState::Pressed;
                    if kc == KeyCode::Escape {
                        window_target.exit();
                        return;
                    }
                    // 按键通过命令通道发给逻辑线程，由它自己的 InputState 消费。
                    if let Some(mapped) = map_key_code(kc) {
                        let event = if pressed {
                            InputEvent::KeyPressed(mapped)
                        } else {
                            InputEvent::KeyReleased(mapped)
                        };
                        logic.send(LogicCommand::Input(event));
                    }
                }
                _ => {}
            },
            Event::DeviceEvent { .. } => {}
            Event::AboutToWait => {
                // 任一线程意外结束（panic）：退出主循环，交给析构做清理。
                if logic.is_finished() || render.is_finished() {
                    window_target.exit();
                    return;
                }
                if !minimized {
                    // 逻辑快照 tick 前进了才通知渲染线程；渲染线程自己读最新快照。
                    // 通道满（渲染落后）时这次通知丢掉，下一次 AboutToWait 再试。
                    if let Some(snapshot) = logic.snapshot() {
                        if last_sent_tick != Some(snapshot.tick) && render.request_render() {
                            last_sent_tick = Some(snapshot.tick);
                        }
                    }
                }
            }
            _ => {}
        }
    });
    drop(_gil);
    Ok(())
}

// ── Python 模块注册 ──

#[pymodule]
fn geese_game(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(run_game, m)?)?;
    Ok(())
}
