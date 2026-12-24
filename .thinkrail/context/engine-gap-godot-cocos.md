# Geese 引擎 vs Godot 4.x / Cocos Creator 3.8 —— 差距分析与后续开发安排

> 基线：HEAD `ac56af1`（2026-12-23，已含 `geese validate`、`geese daemon`、AI 后台开发面板）。
> 依据：仓库源码与 crate 依赖实测；根目录既有文档 [COCOS_388_EDITOR_GAP.md](../../COCOS_388_EDITOR_GAP.md)、[TOOLCHAIN_ROADMAP.md](../../TOOLCHAIN_ROADMAP.md)、[SMALL_TOOLCHAIN_PLAN.md](../../SMALL_TOOLCHAIN_PLAN.md)、[geese-3d-mmorpg-gap-analysis.md](../../geese-3d-mmorpg-gap-analysis.md)。
> 口径：Geese 不是在复刻一个通用引擎，它的定位是 **Rust + wgpu 的 3D 引擎内核 + 自研 MMO 服务端 + Python 脚本 + 内置 AI Agent 工具链**。下面只对照「做一款完整 3D 游戏/MMO 会不会被卡住」，不是逐项抄功能清单。

---

## 0. 一句话结论

| 层 | 与 Godot 4.x / Cocos Creator 3.8 的差距 |
| --- | --- |
| **渲染内核** | 单个技术点大多已有（Forward+/Deferred+、CLUSTER 光照、4 级 CSM、IBL 烘焙、后处理链、GPU 蒙皮、LOD/Hi-Z 代码）；**但贴图/材质是半成品**（Rgba8Unorm 单 mip、材质 v1 只有标量），且不少能力只是枚举/骨架或默认 feature 关闭，未接运行时。**🟡 部分** |
| **运行时装配** | `vfx` / `terrain` / `audio` / `ui` / `save` / `i18n` 六个 crate **在自身之外零引用**；`ecs` 可选未接、`event_bus` 恒为 `None`；`game_runtime` 没有音频/UI/地形/粒子/导航/网络。**🔴 核心阻塞** |
| **资源管线** | 同步 `gltf` 直读；`cooker` / `bundle` / `hot_reload` 写了没入口；无导入设置、无纹理压缩、无烘焙缓存、无 FBX。**🔴 核心阻塞** |
| **编辑器/工具链** | 「CLI + 3 个单用途小窗口 + AI Agent」；缺整层交互编辑（层级树、Inspector、拾取+Gizmo、快照撤销、统一资源面板、Console、Prefab/动画编辑）。覆盖常用创作能力约 **1–2 成**。**🔴 核心阻塞** |
| **构建发布** | 只验证 Windows 桌面本地 `cargo build`；`geese package` 不存在，无平台导出矩阵；Android 有配置无闭环，iOS/WASM 是 stub。**🔴 核心阻塞** |
| **工程化** | 无 Cargo workspace、无 CI、无离屏渲染回归、无测试资产库、无 API 文档站。**🟠 明显** |
| **差异化长板** | 自研服务端全套（gate/hub/dbproxy/AOI/sync/consul/redis/mongo）、**Python 双端同语言**、**内置 AI Agent + daemon 隔离 worktree 开发面板**、WESL 链接器+变体+热重载、文本真源资产。**🟢 比 Godot/Cocos 更贴合 MMO 团队** |

**一句话**：Geese 的「零件」已经能拼半台机器，但**装配线还没接起来**；Godot/Cocos 胜在整机可用、编辑器和发布链路成熟。后续开发的第一优先级是**接线与打通一条垂直可玩链路**，而不是继续铺新 crate。

---

## 1. 能力对照总表

图例：🟢 可用/接近 · 🟡 部分/骨架 · 🔴 缺失或未接线

| 能力域 | Godot 4.x（4.3+） | Cocos Creator 3.8 LTS | Geese 现状（源码证据） | 差距 |
| --- | --- | --- | --- | --- |
| 渲染后端 | Vulkan / D3D12 / Metal / OpenGL | WebGL/WebGPU + 原生（Android/iOS/Windows/Mac） | `wgpu 22.1`（Vulkan/DX12/Metal/GLES/WebGPU 理论可用，实际只在 Windows 验证） | 🟡 |
| 渲染管线 | Forward+ / Mobile / Compatibility | Forward / Deferred | Forward+ + Deferred+ 均有；`RenderingPath` 由配置切换 | 🟢 |
| 光照/阴影 | 聚类光照、SDFGI/VoxelGI/LightmapGI、CSM、反射探针 | 聚类光照、CSM、IBL、反射探针、光照烘焙 | 聚类光照、4 级 CSM、IBL 烘焙器已有；**无光照烘焙、无 GI、无探针流水线** | 🟡 |
| 后处理/AA | ACES/Glow/SSAO/SSIL/SSR/DOF/Motion Blur/TAA/FSR 等 | HDR、Bloom、SSAO、TAA、后处理效果栈 | ACES+Bloom+SSAO+SSR+DOF+MotionBlur 已有；**TAA 只有 `PostEffect::Taa` 枚举与 uniform，没有 pass** | 🟡 |
| 材质/贴图 | 完整 PBR 材质、贴图槽、导入设置、压缩（KTX/BC/ETC） | 完整 PBR、Effect/Technique/Define、贴图导入与压缩 | `.material.json` **v1 只有标量**；纹理上传 `Rgba8Unorm`、**单 mip**、无 sRGB 区分；`texture_cooker` 默认关且无调用方 | 🔴 |
| 着色器 | 内嵌着色器语言 + VisualShader + 着色器编辑器 | Effect（YAML+GLSL 300）、Surface Shader、Rendering Debug View | **WESL 链接器 + `instanced`/`skin`/`shadow` 变体 + 热重载（长板）**；无离线校验 CLI、无可视化编辑、无调试视图 | 🟢/🟡 |
| 剔除/LOD | 自动 LOD、遮挡剔除（Occlusion Culling） | 视锥/八叉树、LOD、Instancing | `octree` + `lod.rs` + `hiz.rs` 代码在，但 `lod`/`hi-z-occlusion` **feature 默认关**且未接运行时；`RenderStats` 无消费者 | 🟡 |
| 水面/雾/贴花/反射探针 | 内建 | 内建（water/decal/fog/probe） | `water.rs`/`fog.rs`/`decal.rs`/`reflection_probe.rs` **0 条 render pipeline（只有数据/着色器文件）** | 🔴 |
| 粒子/VFX | GPUParticles + 粒子编辑器 | ParticleSystem + 编辑器 | `crates/vfx` 有真实 `GpuParticleRenderer`，**全仓库 0 引用**；`render` 的 `particles` feature 默认关 | 🔴（未接线） |
| 地形 | 无内建地形（靠插件） | Terrain 组件 + 雕刻/纹理层编辑器 | `crates/terrain` 有 splatting/mesh/gpu 渲染，**0 引用**；无编辑工具 | 🟡（代码在，未接） |
| 2D / UI | 2D 渲染 + Control 节点体系 + 主题/布局 | 2D + Canvas/Widget/Layout/Button/Label 等 + UI 编辑器 | `sprite.rs` 有 Sprite 管线；`crates/ui` 的 `game_ui` 控件有单测但**无调用方、无文本光栅化、无 `DrawList` 消费者** | 🔴 |
| 骨骼动画 | Skeleton3D、AnimationPlayer/Tree、IK、BlendShape、导入设置 | 骨骼动画、Marionette 动画图、融合/IK | glTF 动画导入 + `avatar`（clip/状态机/BlendTree/IK/retarget 数据结构）+ GPU 蒙皮；**`MAX_JOINTS=32` 硬限制**；无动画编辑工具；morph 未接线 | 🟡 |
| 物理 | GodotPhysics + Jolt（官方模块），角色/布娃娃 | PhysX / Bullet / Cannon，3D 物理 | `rapier3d 0.32` + `gameplay_physics`（胶囊/角色/布娃娃）；编辑器无碰撞体可视化/层配置 UI | 🟡 |
| 导航 | NavigationMesh 烘焙 + NavigationAgent | NavigationMesh + 烘焙 | `crates/navmesh` 仅被 `client` 引用；**服务端/运行时未接**；无烘焙工具 | 🟡 |
| 音频 | AudioStreamPlayer + Bus/效果器 + 导入设置 | AudioSource + 音频资源/编辑器 | `crates/audio`（rodio wav/vorbis）**0 引用**；无 AudioSource 组件概念、无试听工具 | 🔴（未接线） |
| 脚本 | GDScript、C#、GDExtension，编辑器内调试/热重载 | TypeScript（`@ccclass`/`@property`），编辑器内属性与断点 | **Python behavior 脚本**（PyO3）：`start/update/end`、`transform`、`props`；**无属性反射/Inspector、无热重载、无编辑器内运行、无断点**；脚本错误直接崩进程 | 🟡 |
| 场景/组件/Prefab | 节点树 + 任意组件 + `.tscn` + PackedScene（嵌套/继承/覆写） | 节点树 + 组件 + Prefab（嵌套/覆写/编辑模式） | `.scene.json` 清单（固定字段 models/objects/physics/navmesh/character_controller/script）；`prefab_loader` 支持嵌套运行时，**编辑器不实例化**、无覆写模型、场景无层级树 | 🟡 |
| 资源管线 | `.import` + 导入缓存 + 依赖图 + 资源库面板 | AssetDB + `.meta` + UUID + library 缓存 + 资源面板 | `asset` crate 有 meta/database/dependency_scanner/async_loader 骨架；`mesh_cooker`/`texture_cooker`/`bundle`/`hot_reload` **全部无调用方**；材质直接按目录读 | 🔴 |
| 编辑器 | 完整一体化编辑器：场景/2D/Inspector/文件系统/脚本/调试/分析/插件 | 完整一体化编辑器 + 扩展系统/扩展市场 | CLI `geese`（create/run/reload/build/ai/validate/daemon）+ `scene`/`material`/`animation` 三个 egui 小窗口 + AI 后台面板；**无层级树/Inspector/Gizmo/拾取/Undo/资源面板/Console**；scene 编辑器仍是「JSON 文本 + 3D 预览」 | 🔴 |
| 渲染调试/Profiler | 调试器、性能分析器、远程检查、渲染调试视图 | Console、Profiler、Rendering Debug View、物理调试绘制 | `GpuProfiler`（feature `profiling`）+ `RenderStats` 均**未接运行时**；无 HUD、无导出、无调试视图 | 🔴（骨架在） |
| 构建发布 | 一键导出模板 Win/Mac/Linux/Android/iOS/Web | 构建发布面板：Web/小游戏/Android/iOS/HarmonyOS/Windows/Mac | `geese build [--release] [game\|editors\|all]` 只跑本地 cargo；`build.ps1` 只打 server/client；**无 `geese package`、无目标平台矩阵** | 🔴 |
| 网络/多人 | 高层多人 API（ENet/WebSocket/WebRTC），无 MMO 后端 | 有 WebSocket/HTTP，无 MMO 后端 | **gate/hub/dbproxy + aoi/sync/wss/tcp/net/consul/redis/mongo（长板）**；但客户端 `pyclient` 有网络+物理无渲染，`geese_game` 有渲染无网络，Aoi/sync 未接客户端主循环 | 🟢（服务端）/🔴（客户端合流） |
| 扩展/插件 | GDExtension、编辑器插件、AssetLib | 扩展管理器/扩展 API、扩展市场 | 不做插件系统，由 **CLI 组合命令 + built-in AI Agent（`geese ai` / daemon / agent-panel）** 替代；`behavior3editor` 未接入 CLI | 🟡（不同形态） |
| 工程化 | 官方 CI、导出模板、文档站、资源库 | 官方模板/文档/服务 | **无 `.github` / CI、无离屏渲染回归、无 glTF/纹理测试资产**；无 Cargo workspace（39 个 crate 各自独立构建）；pinned rustc 1.96 + wesl 0.4.2 | 🔴 |
| AI 辅助开发 | 无内置 | 无内置 | `geese ai`（agent）+ `geese daemon`（隔离 worktree 排队执行/自动校验/预览/合并）+ 三编辑器内 agent 面板 + 系统通知（长板） | 🟢 |

---

## 2. 六个「硬差距」详解

### 2.1 运行时装配：能编译的 crate 没有接成一条游戏链路 🔴

- `crates/game_runtime/Cargo.toml` 依赖只有：`render`、`material`、`scene`、`camera`、`physics`、`gameplay_physics`、`input`、`asset`、`math`、`config`、`avatar`，以及可选的 `py_engine`。
- **零外部引用**（除自身外无任何 crate 依赖/`use`）：`vfx`、`terrain`、`audio`、`ui`、`save`、`i18n`。
- `ecs` 只作为 `scene` 的 optional feature；`event` 被 `scene` 依赖，但 `Scene::event_bus` 初始化恒为 `None`、`add_event_component`/`drain_triggered_events` 无调用方。
- `navmesh` 只被 `client` 依赖；`input` 只被 `game_runtime`/`py_engine` 部分使用（`winit_backend` 事件生产者不完整）。
- 上次 MMO 分析（2026-10）指出的「客户端劈成两半」**仍然成立**：`client`（`pyclient`，有网络/物理，无 `render`/`scene`）与 `game_runtime`（`geese_game`，有渲染，无 `net`/`proto`/`sync`/`aoi`）。

**后果**：HUD 血条/聊天/背包、音效音乐、粒子特效、地形、导航寻路、i18n 文案、存档——目前都**有 crate 但不在游戏运行时里**；做出来的 3D 场景只能是「静态模型 + 脚本 + 物理」。

### 2.2 资源管线：只有 glTF 同步直读的骨架 🔴

- 只能导入 `.gltf/.glb`；FBX/DCC 管线无。
- `crates/asset/src/{mesh_cooker,texture_cooker}.rs` 已实现但 `cooking` feature **默认关闭且无调用方**；`bundle.rs` 的 `BundleManifest` 无入口（且 `created_at` 非确定性）；`hot_reload.rs` 无调用方。
- 纹理上传路径：`Rgba8Unorm`、1 级 mip、无 sRGB 区分、无压缩（KTX2/Basis/ASTC/BC/ETC）。
- 资产元数据：`meta.rs` / `database.rs` 有骨架，但工具按目录直读，未统一走 AssetDB；没有导入设置（模型法线/切线/动画裁剪、贴图类型/sRGB/mipmap/filter/wrap/压缩、音频/字体）。
- 没有导入缓存：scene 编辑器每次应用 JSON 都**重新导入全部 glTF、整场景重建**（`tools/edit/SPEC.md` 已知限制）。

### 2.3 编辑器交互层：只有「数据查看/整段文本编辑」，缺交互式编辑整层 🔴

对照 Godot/Cocos 的编辑器，Geese 完全没有的公共底座：

| 缺失项 | Godot 对应 | Cocos 对应 |
| --- | --- | --- |
| 场景节点树/层级面板、选中同步 | Scene dock | Hierarchy |
| 属性检查器（按类型生成表单、组件增删、资源选择器、脚本属性） | Inspector | Inspector |
| 视口拾取/框选/多选 + Transform Gizmo（移动/旋转/缩放、local/world、吸附、聚焦） | 3D 编辑器 Gizmo | 场景编辑器 Gizmo |
| 撤销/重做 + 脏状态 | Undo/Redo 历史栈 | Undo/Redo |
| 统一资源面板（目录树/缩略图/搜索/拖放/重命名移动删除） | FileSystem dock | Assets 面板 |
| Console 面板（日志分级/过滤/定位） | Output/Debugger | Console |
| 一体化菜单栏/工具栏/快捷键/可停靠布局 | 有 | 有 |
| 编辑器扩展/插件机制 | EditorPlugin/GDExtension | 扩展管理器/API |
| 动画编辑器（时间轴/曲线/事件/状态机画布） | AnimationPlayer/AnimationTree 编辑器 | 动画编辑器 + Marionette |
| 独立 Prefab 编辑模式/覆写 UI | 场景继承/实例化 | Prefab 编辑模式 |
| 粒子/UI/地形/音频专项编辑器 | 有（地形除外） | 有（含地形） |

现有替代方案是 [SMALL_TOOLCHAIN_PLAN.md](../../SMALL_TOOLCHAIN_PLAN.md) 的「单用途小工具 + 幂等 CLI + 文件真源 + AI Agent」：方向成立（轻、可脚本化、diff 友好、无隐藏状态），但**目前只完成了 3 个小窗口**（scene/material/animation），其中 scene 仍只是 JSON 文本编辑器，material 只标量，animation 只读预览。

### 2.4 渲染质量与收尾：零件多，成品少 🟡

- **已有且真实**：Forward+/Deferred+、cluster 剔除、4 级 CSM 阴影、GPU 蒙皮 + 蒙皮阴影变体、WESL 变体/热重载、IBL 烘焙、ACES/Bloom/SSAO/SSR/DOF/MotionBlur、sprite 管线、GPU 粒子渲染器、地形 GPU 渲染器。
- **只有枚举/数据/骨架**：TAA（无 pass）、`decal`/`water`/`fog`/`reflection_probe`（0 条 pipeline）、`lod`/`hiz`（feature 默认关、未接运行时）、morph targets（数据结构在，未上传）。
- **质量/功能缺口**：纹理单 mip + 无 sRGB/压缩、材质无贴图槽、无光照烘焙（Lightmap/Probe）、无渲染调试视图（法线/UV/光照）、无 GPU Profiler HUD、`MAX_JOINTS=32` 硬限制、无 LOD 自动生成、无 GPU Driven/实例化调优实测数据。
- **性能工具**：`GpuProfiler`（timestamp query）+ `RenderStats`（draw_calls/vertices/indices/missing_materials）已经写好，但 `game_runtime` **完全没引用**。

### 2.5 构建发布与平台：只验证了 Windows 桌面本地构建 🔴

- `geese build [--release] [game|editors|all]` 只做 `cargo build`；不构建 `server`/`client`，无统一 `dist/` 布局、无版本/commit 注入；`geese package` 不存在。
- 平台入口：桌面（winit 主路径，实际只在 Windows 跑通）；Android（`package.metadata.android` + `.cargo/config.toml` 交叉 linker，无导出脚本/真机验证）；`ios.rs`/`wasm.rs` 是 stub（注释写明「当前为 stub，委托给标准 GameState::new」）。
- 脚本运行时打包未解决：`geese_game` 链接 `python3XX.dll`，依赖 `PATH` 里有 Python 安装目录；导出包需内嵌 Python 运行时/标准库。
- 资源打包/分包（Bundle）无 CLI 入口，运行时也没有「从 bundle 加载」路径。

### 2.6 脚本与内容工作流：Python 是好选择，但工具链没跟上 🟡

- 已有：`game_runtime` 的 Python behavior 宿主（`start/update/end`、`transform`、`props`、`enabled`），场景 JSON 用 `script: [{path, class, props}]` 绑定；Python 类无需写 `super().__init__()`。
- 缺：**属性反射**（从 Python 类导出 schema → 生成 Inspector 表单 / `geese script schema`）、脚本热重载、编辑器内预览运行、错误显示在不崩整个进程的 Console、断点调试、脚本间通信/事件总线、跨对象查询。
- 场景数据模型是固定字段清单，不是「节点 + 任意组件」；扩展新组件需要改 `manifest.rs` + loader + 各工具，没有组件 schema 注册机制。

---

## 3. 差异化长板（应当保留并强化）

| 长板 | 说明 | 建议 |
| --- | --- | --- |
| **MMO 服务端套件** | `server/`：gate（连接）、hub（Python 逻辑）、dbproxy；`crates/`：`aoi`、`sync`、`wss`、`tcp`、`net`、`proto`、`consul`、`redis_service`、`mongo`、`queue`、`health`、`close_handle` | 这是 Godot/Cocos 完全没有的。把「服务端权威 + AOI + 同步」当成核心卖点，而不是附属品 |
| **Python 双端同语言** | 服务端 hub 用 Python 写逻辑；客户端场景物件也用 Python behavior | 补齐 schema 反射/热重载/调试；保持「逻辑同语言」的一致性卖点 |
| **内置 AI Agent 工作流** | `geese ai` + `geese daemon`（隔离 worktree 排队执行、自动 validate+预览、diff/合并/续聊）+ 三个编辑器内 agent 面板 + 系统通知 | Godot/Cocos 无等价物。继续把校验/预览/打包都做成 Agent 可调用的幂等命令 |
| **WESL 着色器体系** | 模块 import、`instanced`/`skin`/`shadow` 变体、常量单源、generation 热重载 | 补离线 `geese shader check` 与调试视图即可 |
| **文本真源 + 幂等工具** | `.scene.json`/`.material.json`/`.wesl` 是运行时真源；CLI 可脚本化、CI 可校验 | 继续按 SMALL_TOOLCHAIN_PLAN 的 K1–K7 契约补齐 `geese set/inspect/format/cook/package` |
| **Rust + wgpu 现代栈** | 无历史包袱，渲染数据/管线易改 | 评估升级 wgpu 与平台后端验证（Windows 之外） |

---

## 4. 后续开发安排（路线图）

> 原则（沿用现有仓库约定）：
> 1. **不做大一统停靠 IDE**——继续「单用途小工具 + 幂等 CLI + 文件真源 + AI Agent」；交互编辑只给高频、易错的场景。
> 2. **先接线、再铺新 crate**：每个孤岛 crate 必须配一个「在 `geese run` 里看得见/听得见」的验收。
> 3. **先垂直链路、再横向功能**：以「从新建工程到打包运行一个带场景/材质/贴图/动画/UI/音频/脚本的 demo」为里程碑。
> 4. 每个工作包都有可执行验收（命令/测试/画面），拒绝「代码写完但没人调用」。

### M0 — 接线与止血（建议 2–3 周，最高优先级）

**目标**：把已经写好的零件接成一条能跑的游戏链路；让「改一行 → 看见变化」的循环变快；建立质量护栏。

| 编号 | 工作包 | 内容 | 依赖 | 验收 |
| --- | --- | --- | --- | --- |
| M0-1 | **资产烘焙入口 `geese cook`**（对应 T1） | 接 `mesh_cooker`/`texture_cooker`（打开 `cooking` feature）；输入哈希清单 `cook.manifest.json`；输出目录约定；增量/跳过；非零退出码 | 无 | 重复运行第二次为 no-op；产物被 `geese run` 读取；manifest 有单测 |
| M0-2 | **材质 v2 + 纹理上传修正**（T2） | `.material.json` v2 五个贴图槽（base_color/metallic_roughness/normal/occlusion/emissive）+ sampler/UV；保留 v1 解析；运行时支持独立纹理加载、**sRGB 格式、mipmap、独立 sampler**；material-editor 补槽位与缩略图 | M0-1 的 cooked 纹理格式 | 带 base_color/normal 贴图的材质在 material-editor 与 `geese run` 中一致渲染 |
| M0-3 | **`game_runtime` 接线第一批** | 接 `audio`（AudioSource/场景字段或脚本 API）、`ui`（`game_ui` → 真实 2D 渲染：字体光栅化 + sprite 桥）、`event`（event_bus 真正初始化 + 脚本触发）、`terrain`/`vfx`（加载场景时按需创建渲染器）、`navmesh`（按 MMO 需要） | 每个 crate 先做最小 API 与场景清单字段 | `geese run` 示例场景能听到声音、看到 HUD 文本/图片、粒子/地形可见 |
| M0-4 | **热重载总线**（T5） | 启用 `asset/hot-reload`；watcher 监听 `assets/`；材质/场景/脚本变更 → 重载并刷新 GPU 资源（材质 uniform/绑定组、网格/纹理缓存）；shader 已有 generation 机制接入同一总线 | M0-2 | `geese run` 期间改材质 roughness / 脚本，1 秒内画面变化、PID 不变 |
| M0-5 | **Profiler 与日志**（T7） | `GpuProfiler` + `RenderStats` 接运行时；快捷键 HUD（FPS/帧时间/pass 耗时/draw call/缺失材质计数）；结构化日志 `.geese/log/latest.ndjson` + `geese log --follow --level` | 无 | HUD 数字随视角变化；`geese log` 能过滤错误 |
| M0-6 | **CI 与渲染回归底座**（T10） | 统一 `cargo test` 脚本（枚举 crate，避开 tools 静态 CRT 污染）；CI 跑 `geese validate` + `geese shader check` + 生成一致性检查；**最小测试资产库**（单网格/蒙皮/贴图 glTF、材质、场景）+ headless wgpu 离屏渲染读回像素对比 | 无 | 故意改坏一个 shader/场景引用，CI 红；离屏 golden 至少覆盖 3 个场景 |
| M0-7 | **scene 编辑器已有限制修复**（T8 前半） | 程序化物体 `scale` 作用于网格；按内容哈希缓存 glTF 导入；变更对象增量重建（不再整场景重建） | M0-1（cooked/缓存） | 大场景改一个物体变换不再卡顿 |
| M0-8 | **公共编辑底座**（SMALL_TOOLCHAIN 第 0 批） | `geese set <file> <json-path> <value>`、`geese inspect`（scene 节点树 / material 合并后有效参数）、`geese format --check`、共享 `write_if_changed` + 原子写；去掉 `bundle.rs` `created_at` 非确定性 | 无 | 重复执行无 diff；`--check` 有差异退出非零 |

### M1 — 编辑器可用 + 构建闭环（建议 1.5–2.5 个月）

**目标**：场景编辑器从「JSON 预览器」升级成「能干活的小工具」；从工程到 Windows 可分发产物一条命令。

| 编号 | 工作包 | 内容 | 验收 |
| --- | --- | --- | --- |
| M1-1 | **场景编辑器交互层**（COCOS P0-1~4 / T8 后半） | 只读→可改的层级大纲；视口点选/框选/多选（射线/包围盒拾取）；Transform Gizmo（移动/旋转/缩放、local/world、吸附、F 聚焦）；Inspector 表单（按对象类型/schema 生成：transform/材质引用/物理/脚本 props/灯光/相机）；删除/复制/改父级；快照撤销（`.geese/history/` 或 git，不要求全局 undo 栈） | 在编辑器内完成「摆 3 个模型 + 改材质槽 + 加灯光 + 挂脚本」并保存；所有写回走 `geese set` 同款目标态契约 |
| M1-2 | **脚本属性反射与运行反馈** | `geese script schema <py>`（从 Python 类读 props/types）→ Inspector 表单；脚本异常在 Console 显示并可定位，由「崩进程」改为可配置（默认错误退出，编辑器预览可选不崩）；脚本热重载 | 改 props 后 Inspector/场景文件同步；脚本抛错能看到 traceback |
| M1-3 | **Prefab 编辑闭环**（COCOS P0-8） | 场景编辑器实例化 `prefab_instances`（用 `prefab_loader`）；独立 `prefab-editor` 小窗口；覆写字段写成声明式 override 表，支持还原/应用 | 场景里拖入 Prefab 可见；嵌套 Prefab 与覆写能预览并保存 |
| M1-4 | **动画编辑器**（T9 / COCOS P1-3~4） | `animation-editor` 小窗口：剪辑列表、时间轴关键帧编辑、事件标记、剪辑裁剪/拼接；动画图以 JSON/DSL 文本为真源 + `geese anim-graph validate`；状态机/BlendTree 画布留在后期 | 改关键帧后 `geese run` 中动画变化；非法动画图被 validate 拒绝 |
| M1-5 | **资源面板与项目设置**（COCOS P0-5/10） | `geese assets`/`geese find`（列类型/大小/引用/cooked 状态）；scene 工具左栏升级为统一资源列表（模型/贴图/材质/场景/Prefab/动画/脚本）；`geese config get/set` + `geese validate`；导入设置文件 `.import.json`（先支持纹理/模型最小集） | 能列出全部资产并标出未 cook/引用缺失 |
| M1-6 | **打包与统一构建**（T4 剩余 / COCOS P1-10~11） | `geese build` 增加 `server`/`client` 目标与统一 `dist/`；**`geese package --target windows --out dist/`**：game + 资源（cooked/bundle）+ Python 运行时 + 版本/commit；`geese bundle` 接入 `bundle.rs`（去时间戳，内容寻址）；新建工程可选最小模板（空/3D 场景/带 Python 行为） | 干净机器上一条命令得到可双击运行的 Windows 包；`package --check` 判定产物最新 |
| M1-7 | **编辑器内预览运行**（COCOS P1-7 的轻量版） | `geese run --watch`：文件监听触发受控重载（保留窗口与相机/玩家状态）；不做嵌入编辑器的运行视图；Agent 预览复用同一路径 | 改脚本/场景/材质不重启进程；Agent 的预览门槛复用该命令 |

### M2 — 渲染质量、平台与专项目标（建议 2–4 个月，按项目取舍）

**目标**：把渲染从「能看」拉到「能上线」；让目标平台真正可交付。

| 编号 | 工作包 | 内容 | 验收 |
| --- | --- | --- | --- |
| M2-1 | **材质/纹理管线收尾** | 纹理压缩（KTX2/Basis 或 BC/ETC 至少一条目标路径）、自动图集、纹理导入设置面板/命令、正常贴图 sRGB/线性、`double_sided` 生效、材质实例/子材质槽映射 | 带正常贴图的模型与 glTF 内嵌材质观感一致；贴图内存/带宽有对比数据 |
| M2-2 | **光照与后处理** | 实现 TAA pass；SSAO/SSR/DOF 质量与开关；Lightmap / Light Probe / Reflection Probe 烘焙工具（`geese bake-lights`，输入哈希缓存）；`decal`/`water`/`fog`/`reflection_probe` 从骨架补成真实 pipeline（按项目需要排序）；LOD 自动生成 + `lod`/`hi-z-occlusion` 默认接入运行时 | 一个演示场景开启 TAA 后静态画面无闪烁；烘焙产物可复现 |
| M2-3 | **渲染调试与性能** | 渲染调试视图（`geese run --view normals\|uv\|lighting\|roughness` 或热键切换）；`geese profile [--seconds N] [--out trace.csv]`；GPU Profiler 帧时间分解导出 | 导出文件可读；调试视图不影响正式渲染结果 |
| M2-4 | **动画/蒙皮进阶** | `MAX_JOINTS` 可配置/提高（不再 32 静默截断）；morph targets 上传与渲染；IK/retarget 接入运行时；动画导入设置（剪辑裁剪/循环/根运动） | 64+ 关节角色正确渲染；形态键动画可见 |
| M2-5 | **物理/导航/MMO 客户端合流**（独立轨道，若目标是 MMO 则提前到 M1） | 服务端权威物理 + 移动合法性校验（见 `geese-3d-mmorpg-gap-analysis.md` P0-2）；`sync`/`aoi` 接客户端主循环（快照缓冲/插值/外推/和解）；合并 `pyclient` 与 `geese_game`（一个可执行同时有渲染与网络）；navmesh 烘焙 + 运行时寻路 | 两个客户端互见移动并平滑插值；服务端能拒绝穿墙/超速 |
| M2-6 | **平台导出** | **Android**：真实导出/打包脚本 + 真机验证（触摸/虚拟摇杆/性能）；**Web(WASM/WebGPU)** 与 **iOS** 做 go/no-go 评估（stub 要么补完要么在文档里明确不支持）；Linux/macOS 构建脚本（去 PowerShell 依赖） | CI 至少构建 Windows + Android 两个包 |
| M2-7 | **专项小工具**（T12，按项目需要逐个做） | `vfx-editor`（粒子参数/实时预览/Gizmo）、`ui-editor`（布局/2D 视图/控件表单 + UI 序列化）、`terrain-editor`（高度/splat 笔刷）、`audio-preview`、`i18n-editor`；每个都是单用途窗口 + 幂等写回；`behavior3editor` 纳入 `geese` 路由 | 每个工具改完文件，`geese run` 可见效果 |

### M3 — 生态与工程化（持续）

| 编号 | 工作包 | 内容 |
| --- | --- | --- |
| M3-1 | **工程化债** | 评估引入 Cargo workspace（或 meta-workspace + 保留 tools 独立构建约定，妥善处理静态 CRT 与根目录动态 CRT 差异）；统一 toolchain 文件；依赖升级窗口（wgpu 22.1 → 新版、wesl 0.4.x 需新 rustc）；clippy/rustfmt 门禁 |
| M3-2 | **文档与 API** | `cargo doc` 站点发布；`.thinkrail`/根文档与实现同步；示例工程库（最小 3D、材质贴图、动画、UI/音频、MMO 客户端） |
| M3-3 | **发布与运维** | launcher/更新器、崩溃转储收集与符号化、版本/commit 注入、`geese stop/status` |
| M3-4 | **扩展与 AI** | 扩展能力以「CLI 幂等命令 + Agent 工具」替代插件市场；把 cook/validate/inspect/package/预览接入 Agent 与 daemon 完成门槛；`geese set`/`inspect` 供 Agent 精确改资产 |
| M3-5 | **明确不做** | 停靠式多面板 IDE、扩展商店/插件 API、全局编辑历史栈、主题/布局定制、2D 小游戏/微信抖音平台矩阵、Spine/DragonBones/TiledMap/2D 物理、浏览器内预览调试器、完整 C#/TS 脚本运行时、无内建地形（Godot 也没有）——除非产品目标变化，否则不排期 |

---

## 5. 建议执行顺序（一张图）

```
M0 接线止血（2–3 周）
  geese cook ─┬─▶ 材质 v2 / 纹理（sRGB/mip/sampler）─▶ 热重载总线 ─▶ geese run --watch
              └─▶ bundle（M1 用）
  game_runtime 接 audio/ui/event/terrain/vfx/navmesh ─▶ 能听能看能交互的 demo
  Profiler HUD + geese log ─▶ 调优有数
  CI 脚本 + shader check + validate + 离屏 golden + 测试资产 ─▶ 护栏
  geese set/inspect/format（公共底座）+ scene 增量/scale 修复

M1 编辑器可用（1.5–2.5 月）
  层级大纲 + 拾取/Gizmo + Inspector + 快照撤销 ─┐
  脚本 schema + 错误 Console + 热重载 ──────────┼─▶ 「编辑器摆场景 + 挂脚本」闭环
  Prefab 预览/编辑 + 动画编辑 ─────────────────┘
  资源面板 + 项目/导入设置
  geese package（Windows 先）+ build server/client + 统一 dist

M2 质量、平台、MMO（2–4 月，按取舍）
  纹理压缩/材质收尾 ─▶ 光照烘焙/探针/TAA/后处理质量 ─▶ 调试视图 + 性能导出
  动画进阶（关节上限/morph/IK）
  [MMO 轨道] 客户端网络+渲染合流 + sync/aoi + 服务端权威物理 + navmesh
  Android 真机；Web/iOS go-no-go
  专项小工具（VFX/UI/地形/音频/i18n，按项目需要）

M3 生态与债（持续）
  workspace/依赖升级/CI 完善/文档站/launcher/崩溃收集/Agent 深度接入
```

### M0+M1 完成后的「验收 Demo」

> 用一条命令链路验证差距确实缩小：
> `geese create proj` → 放入 glTF + 贴图 → `geese cook` → 打开 `geese scene`：树里选中节点、Gizmo 摆位、Inspector 改材质槽/挂 Python 脚本、拖入一个 Prefab、保存 → `geese run`：看到动画角色、粒子、地形、HUD 文本、听到音效；改材质/脚本无需重启 → `geese package --target windows` 产出可分发目录。
> 若这条链路走通，Geese 就从「能编译的引擎 crate 集合」变成「可以持续产内容的小型引擎工具链」；Godot/Cocos 的差距从「缺整机」缩小为「编辑器体验与平台覆盖的深度差」。

---

## 6. 风险与依赖备忘

| 项 | 影响 | 应对 |
| --- | --- | --- |
| 39 个 crate 无 workspace | 依赖版本漂移、CI 慢、跨 crate 改动成本高 | M3 评估 workspace；短期用统一脚本枚举测试 |
| 工具静态 CRT vs 根目录动态 CRT | 构建位置/命令易错 | 保持 `tools/.cargo/config.toml` 约定并写进 CI/文档 |
| rustc 1.96 + wesl 0.4.2 钉死 | 升级 wgpu/wesl 需要先升 toolchain | M3 单独立项升级窗口 |
| Python 运行时打包 | 导出包缺 Python DLL/标准库即不可运行 | `geese package` 内嵌 Python 运行时并在验收中校验干净机器 |
| 无 CI 机器/GPU | 离屏渲染回归需要固定适配器 | 先用软件/固定 GPU runner，golden 只比少量像素与统计 |
| scene 编辑器 rebuild 性能 | 大场景编辑卡顿 | M0-7 增量重建 + 导入缓存 |
| MMO 客户端合流工作量大 | 涉及 `client` 与 `game_runtime` 架构合并 | 作为独立轨道提前评估；不要被编辑器工作拖到 M2 之后 |
| 可视化/编辑器范围膨胀 | 滑向「复制一个大而全 IDE」 | 坚守 SMALL_TOOLCHAIN_PLAN 原则，单用途小工具，不做停靠 IDE/插件市场 |

---

## 7. 附：相关文档与证据索引

- 编辑器 vs Cocos 3.8.8 逐面板对照：[COCOS_388_EDITOR_GAP.md](../../COCOS_388_EDITOR_GAP.md)
- 工具链现状与 T1–T14 工作包：[TOOLCHAIN_ROADMAP.md](../../TOOLCHAIN_ROADMAP.md)
- 小工具与幂等契约（K1–K7）：[SMALL_TOOLCHAIN_PLAN.md](../../SMALL_TOOLCHAIN_PLAN.md)
- MMO 差距（服务端权威/客户端合流/输入/UI）：[geese-3d-mmorpg-gap-analysis.md](../../geese-3d-mmorpg-gap-analysis.md)
- 运行时与工具契约：[crates/game_runtime/SPEC.md](../../crates/game_runtime/SPEC.md)、[tools/cli/SPEC.md](../../tools/cli/SPEC.md)、[tools/edit/SPEC.md](../../tools/edit/SPEC.md)
- 关键源码：`crates/game_runtime/Cargo.toml`（依赖面）、`crates/render/src/{forward_plus,deferred_plus,post_pipeline,shader,profiler}.rs`、`crates/asset/src/{mesh_cooker,texture_cooker,bundle,hot_reload}.rs`、`crates/scene/src/{manifest,prefab_loader,scene}.rs`、`crates/vfx/src/gpu_renderer.rs`、`crates/terrain/src/gpu_renderer.rs`、`tools/cli/src/cli.rs`
- 对照参照（写作时基于公开手册/常识，版本口径为 Godot 4.3+ 与 Cocos Creator 3.8 LTS）：Godot 官方文档 Features/Editor/Export；Cocos Creator 3.8 手册 Editor/Asset/Build/Animation/Shader 章节。
