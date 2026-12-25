---
id: game-runtime-behaviors
type: module-design
status: draft
title: game_runtime — 场景物件的 behavior 脚本契约
tags: [runtime, python, scene]
references: [tools-cli, tools-edit]
---

## 是什么

场景里的每个物件可以绑 Python 脚本，脚本里的类继承引擎提供的 `behavior`。这份 spec 只覆盖这一件事：怎么在场景里绑、脚本拿到什么、什么时候被调用、出错怎么办。`game_runtime` 的其它部分（渲染循环、物理、post-process）还没有 spec。

## 绑定（场景 JSON）

`objects[]` 与 `models[]` 条目可写：

```json
"script": [ { "path": "scripts/cube.py", "class": "cube", "props": { "speed": 90.0 } } ]
```

- 数组：一个物件可挂多个脚本，按 JSON 顺序 `start`/`update`，逆序 `end`。
- `path` 相对**工程根**（绝对路径原样用）；`class` 必填；`props` 可选，以关键字参数传给类构造函数。
- `models[]` 条目的脚本挂到该模型的**根对象**（`node.parent.is_none()` 的第一个）；程序化对象的 `entity_type` 取 `object_type`，模型根对象取 `model`。
- 装载在 `crates/scene`（`SceneObject.scripts` / `entity_type`，纯数据无 pyo3）；Prefab 实例暂不支持。

## 脚本拿到什么

| 成员 | 含义 |
| --- | --- |
| `self.entity_id` | behavior **实例自己**的 uuid（基类构造时生成），不是场景对象的 entity id |
| `self.entity_type` | 所属对象的 `object_type`（模型为 `model`） |
| `self.props` | 场景里写的 `props` dict |
| `self.transform` | 所属对象节点的**局部变换**：`translation` / `rotation`（欧拉角，度）/ `scale`，可读写 |
| `self.dt` | 当前帧间隔，`update` 前刷新 |
| `self.enabled` | 置 false 后不再调用 `update`（`start`/`end` 照常） |
| `start()` / `update(dt)` / `end()` | 生命周期回调；基类给了空实现，子类实现任意子集 |

`behavior` 有两种拿法：内置模块 `geese`（`from geese import behavior`），以及加载脚本时自动注入模块全局（直接写 `class X(behavior)` 即可）。子类自定义 `__init__` 时 `props` 也照传；**引擎在构造后会补齐** `entity_id`/`entity_type`/`props`/`transform`/`dt`/`enabled`，所以不调 `super().__init__()` 也能用。

## 生命周期

1. 场景加载完成 → 每个脚本 `start()` 一次；
2. 每帧：把对象节点的局部变换与 `dt` 写进实例 → `update(dt)` → 若实例的 `transform` 与写进去的不同，写回 `scene.nodes[obj.node].local_transform`；调用方随后 `scene.update_world_transforms()` 生效（不重算的话改动看不见）；
3. 对象销毁 / 场景重载 / 窗口关闭 → `end()`。

**重建靠签名，不靠一次性加载**：宿主每帧比对「场景里脚本集合」的哈希（对象下标 + path + class + props），变了就「全部 `end()` → 重新实例化 → 全部 `start()`」。因为 Python 游戏运行时（`python_runtime`）的场景是运行时由 Python 建的，开局是空的；只有场景预览（`geese_game`）才是一次性加载。

## 错误策略

读文件、编译、找不到类、类没继承 `behavior`、`__init__`/`start`/`update`/`end` 抛异常 —— 一律收集成 `Err` 或按策略记日志。错误消息会附上 Python 标准 traceback（`traceback.format_exception`，含 `File "...", line N`），写进 `log::error!`，因此终端与 `.geese/log/latest.ndjson` / `geese log --level error` 都能看到并定位到脚本行号。

默认策略 `exit`（保持用户既定契约）：调用方 `log::error!` 后**让进程非零退出**；不静默跳过、不每帧重试。`GEESE_SCRIPT_ON_ERROR=continue`（别名 `log`/`keep`/`ignore`；大小写不敏感；其它值警告后按 `exit`）把策略切换为开发/编辑器预览模式：

- `__init__`/`start` 失败：记录错误（含 traceback），跳过该实例（`start` 失败的实例标记为停用），其它脚本继续；
- `update` 失败：记录错误并停用该实例（避免每帧重复打日志），其它脚本继续，进程不退出；
- `end` 失败：记录错误后继续清理其余实例，不退出；
- 场景签名变化（首次加载/场景重载）时准备新实例失败：记录错误、清掉旧实例并记住本次签名（不每帧重试），进程继续；
- 热重载 `.py` 时准备新实例失败：**保留上一版可用实例继续运行**，只记日志；下一次修改 `.py` 会再次触发 `reload`。
- 退出路径（关窗/Esc）在 `continue` 下 `end()` 出错只记日志，不强制退出码 1。

补充：`BehaviorHost::new` 从环境变量读取策略；`BehaviorHost::new_with_policy` 供测试/调用方显式指定。`python_runtime::run_game` 与 `GameState` 事件循环都按同一策略处理未被宿主消化的错误。

## 构建与运行前提

- feature `behaviors = ["python-runtime"]`，`game_runtime` 默认开启——所以 `geese_game` 直接带脚本能力，`geese run` 的场景预览也能跑。
- 代价：`geese_game` 链接 `python3XX.dll`，运行需要 python 的安装目录在 `PATH` 上；`geese` CLI 启动调试窗口时会先把 `python -c "import sys;print(sys.base_prefix)"` 前置到子进程 `PATH`（见 `tools-cli`）。
- `extension-module` 模式不会自动初始化解释器，场景预览入口显式调 `pyo3::prepare_freethreaded_python()`。

## 热重载（`geese run --watch`）

- 开启方式：环境变量 `GEESE_WATCH` 为 `1`/`true`/`yes`/`on`（`geese run --watch` 给子进程设置）；未开启时不创建 watcher。
- 监听范围：`<项目>/assets/` 与 `<项目>/scripts/`（存在时）递归，外加场景里声明的脚本所在目录（`ProjectWatcher::start_with_dirs`）；扩展名 json/py/png/jpg/jpeg/gltf/glb；着色器 `.wesl` 仍由 `render::shader` 自己的 watcher 处理（generation 变更 → 重建 pipeline）。
- 变更分类与动作：
  - `.material.json` / 贴图 → 从**基准材质库**（glTF + 内置兜底，不含补丁）重建材质库（重新应用 `.material.json` 与贴图槽），重建 `SceneRenderer`，并清空 `WgpuSceneRenderer` 的资源缓存（贴图句柄可能复用旧下标）；不动场景节点/物理/脚本。
  - 当前场景文件 / `.gltf`/`.glb` / `.prefab.json` → 整场景重载（重新读场景与材质，物理世界重建，**相机/窗口状态保留**）；场景重载后强制重建全部 behavior 脚本。
  - `.anim.json`（`<model>.gltf.anim.json` 动画 sidecar）→ 触发整场景重载（重新导入 glTF 时 `scene::import_scene` 应用 sidecar；动画编辑器保存后 `geese run --watch` 可看到变化）。
  - `.py` → `BehaviorHost::reload`：重新从磁盘读模块（新模块缓存）并准备新实例 → 旧实例逆序 `end()` → 换入新实例正序 `start()`。`GEESE_SCRIPT_ON_ERROR=continue` 下准备阶段失败（语法/导入/构造错误）保留旧实例继续运行并记 traceback 日志，修复后再次改动 `.py` 自动恢复；默认 `exit` 下仍返回 `Err` 让进程退出。
- 失败策略：重载失败保留上一版场景/材质/脚本并写 `log::error!`，不退出窗口；`geese reload` 仍是重启进程的兵底手段。

## 游戏内 UI（`game_ui`）

- 文档：`<project>/assets/ui/*.ui.json`（版本 1，一个文件 = 一个 HUD 层 `HudOverlay`）；格式与严格校验在 `ui::game_ui::doc`（未知类型/字段/版本报错并跳过该文件）。
- 启动时按文件名排序加载全部文档加入 `GameUI`；`GEESE_WATCH=1` 时 `assets/ui/*.ui.json` 变化触发 UI 重建（`[hot-reload] UI 已重载`）。
- 字体：`FontAtlas::load_project` 优先 `assets/fonts/*.ttf|otf|ttc`，否则平台系统字体；无字体时文本不显示，矩形控件仍可绘制。字形按 `(字符, 像素字号)` 缓存到 512×512 RGBA8 图集（左上角 1×1 白像素供纯色矩形）。
- 渲染：`game_ui::render::build_ui_mesh(DrawList)` → `render::UiRenderer`（复用 `sprite.wesl` 的正交投影，无深度、alpha 混合，最终以 `LoadOp::Load` 叠在 surface 上）；逻辑像素与窗口物理像素 1:1（左上角原点，y 向下）。
- 输入：winit 光标位置 + 左键按下/抬起 → `GameInput` 每帧喂 `GameUI::update`；窗口 resize 同步 `set_screen_size`。
- 已知限制：`DrawCmd::Texture`（`Image` 控件）暂用白像素 + tint 占位，外部纹理注册表未接；无字距/富文本。

## 事件 / 地形 / 粒子 / 导航 接入

- **事件**：场景物件可写 `events: { entries: [{ trigger, response }] }`（`event::EventComponentDef`），加载时注册进 `Scene::add_event_component`；场景加载后初始化 `Scene.event_bus`（`event::bus::EventBus`）；`GameState::update` 每帧 `evaluate_event_components()` → `drain_triggered_events()`（`log::debug!`）→ `event_bus.flush()`。已知限制：trigger 条件尚未求值（所有条目每帧触发，待 Python trigger 接入）。
- **地形**：场景清单 `terrain: TerrainDef`（`tile_size` / `view_radius_tiles` / `max_lod` / `grid` / `height_scale`）。启用时 `TerrainRuntime`：全局连续高度函数生成 tile（`ProceduralTileLoader`），`TerrainStreamer` 按相机 XZ 流式加载，`GpuTerrainRenderer` 写同一颜色目标/深度（参与后处理）；无配置时不创建。
- **粒子**：场景清单 `vfx: [VfxEmitterDef]`（origin / rate_per_second / lifetime / shape / speed / start_color / end_color / start_size / end_size / gravity / max_particles）；非空时创建 `VfxRuntime`（CPU `ParticleSystem` + `GpuParticleRenderer`），`update` 里 `tick(dt)`，渲染时 `prepare` / `render` 写同一颜色目标/深度。
- **导航**：加载场景后 `scene.ensure_navmesh()` 从对象网格构建 NavMesh（日志三角面/顶点数）；`GameState::find_nav_path(from_xz, to_xz) -> Option<Vec<[f32; 2]>>` 走 locate + A* + 简化漏斗平滑；场景热重载时地形/粒子/导航随之重建。

## 日志与 Profiler HUD

- **结构化日志**：`game_runtime::logging::init(project_root)` 同时写控制台（env_logger）与 `<project>/.geese/log/latest.ndjson`（每行 `{ts,level,target,message}`）；`RUST_LOG` 缺省过滤 `warn,geese_game=info`；每次启动覆盖写 `latest.ndjson`。控制台与文件通过 `TeeLogger` 共用同一过滤。
- **Profiler HUD**：`render` 打开 `profiling` feature；适配器支持时请求 `TIMESTAMP_QUERY`（及 inside encoders/passes）。`GpuProfiler::end_frame` resolve+copy 到 staging，提交后 `WgpuSceneRenderer::collect_profiler(device,queue)` 回读 timestamp 并换算成各 pass 毫秒；`GameState` 采集 `RenderQueue.stats`（draw_calls/vertices/indices/missing_materials）与帧时间/FPS（`record_frame_time`，EMA 平滑）。
- **显示与开关**：`F3` 切换 HUD（`GEESE_PROFILER_HUD=1` 默认开启）；HUD 叠在 `game_ui` 之上，用 `game_ui::render::build_ui_mesh` + `UiRenderer` 绘制（FPS/帧时间、RenderStats、各 GPU pass 耗时；无 timestamp 时显示 `GPU pass: n/a`）。HUD 开启时才做 GPU 回读（`device.poll(Wait)` 会阻塞 CPU，关闭时只有 timestamp 写入开销）。

## 音频（`game_runtime::audio_runtime`）

- 后端：`AudioRuntime::new` 调 `audio::AudioSystem::try_with_rodio()`；无音频设备/初始化失败退回 `AudioSystem::with_null()`（静默）并记 warn；`with_null` 供测试/强制无声。
- 场景音频：清单 `audio: [{ id, path, volume?, looping?, autoplay?, channel? }]`（路径相对工程根；`autoplay` 缺省 true，`channel` 缺省 `sfx`，支持 `music`/`sfx`/`voice`/`ui`）；启动时 `play_scene_clips` 自动播放，场景热重载时 `stop_all()` 后重播新清单。
- Python 脚本 API：内置模块 `geese` 暴露 `audio_play(path, volume=1.0, looping=false, channel="sfx") -> token` 与 `audio_stop(token)`，并注入脚本全局（可直接调用）；脚本侧只把命令写入全局队列，主线程 `GameState::update` 每帧 `AudioRuntime::process_commands()` 消费（`AudioSystem`/rodio stream 不跨线程）；读取/解码/播放失败只记 `log::error!` 不崩。
- 听者：每帧用相机位置调用 `update_listener`（当前以 2D 播放为主，3D 衰减/空间化参数接口保留）。

## 推迟

- Prefab 实例 / 嵌套 prefab 节点绑脚本。
- 脚本之间通信、事件总线、跨对象查询（第一版只给自己的变换）。
- 编辑器预览（`tools/edit/scene`）跑脚本；它只把 `script` 字段原样保留。
- 场景热重载保留运行时实体状态（当前重建场景/物理，只保留相机）。
