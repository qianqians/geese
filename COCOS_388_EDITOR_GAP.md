# Geese 编辑器 vs Cocos Creator 3.8.8：功能对照与缺失项

> 基线：Geese 工作区 HEAD `785df2f`（`tools/edit/*`、`tools/cli`、`crates/*` 现状）。
> 对照对象：Cocos Creator 3.8.8 LTS 编辑器（依据官方 3.8 手册：`docs.cocos.com/creator/3.8/manual`）。
> 日期：2026-12-22
> 口径：只比**编辑器/工具链**的创作功能，不逐项比引擎渲染能力；但注明「引擎侧也没有对应运行时概念」的项。
> 形态选择：本文按 Cocos 面板做功能对照；Geese 不采用大一统 IDE，落地形态见 [SMALL_TOOLCHAIN_PLAN.md](SMALL_TOOLCHAIN_PLAN.md)（一组幂等小工具 + 文件真源的替代方案）。

---

## 0. 一句话结论

Cocos Creator 3.8.8 是**一体化编辑器**：层级、资源、属性检查器、场景视口、控制台、偏好设置、项目设置、构建发布、扩展系统全都在一个进程里。

Geese 目前是 **CLI + 三个单用途小窗口 + 一个第三方行为树编辑器 + AI Agent**：

```
tools/edit/scene       拖模型到场景 → 3D 预览 + 右侧 JSON 全文编辑（自动保存）
tools/edit/material    材质球预览 + 标量参数编辑（.material.json 只有标量）
tools/edit/animation   glTF 骨骼动画播放/拖动 + 子网格替换（只读预览）
tools/behavior3editor  行为树（第三方，未接入 geese CLI）
geese CLI              create proj / scene / material / animation / run / reload / build / ai
geese-agent            project_info / validate_scene / reload
```

差距集中在五类：**① 场景编辑交互（层级/检查器/变换手柄/撤销）② 资产工作流（资源面板/导入设置/烘焙）③ 内容管线（Prefab/动画编辑/粒子/UI/地形/光照烘焙）④ 构建发布（多平台打包）⑤ 编辑器平台能力（控制台/预览调试/扩展机制）**。

按功能数量粗估，Geese 编辑器覆盖 Cocos 编辑器常用创作能力的 **一到两成**，而且多集中在「数据侧看/改」，缺少「交互式编辑」这一整层。

---

## 1. 对照表

图例：✅ 已有 · 🟡 部分 · ❌ 缺失 · ⚠️ 引擎运行时也缺对应概念

### 1.1 编辑器框架与通用能力

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| 多面板一体化布局（Hierarchy / Assets / Inspector / Console / Scene），可停靠、拖拽分栏 | ❌ 三个独立可执行窗口；scene 工具是三栏（左模型列表/中视口/右 JSON），无停靠与多面板 | 可停靠面板框架、面板布局保存/恢复、多标签页、多场景同时打开 |
| 菜单栏 + 工具栏（运行/构建/预览/工具按钮） | ❌ 编辑器只有各自窗口内的简单按钮；通用入口靠 `geese` 命令 | 菜单栏、全局工具栏、快捷键体系 |
| 撤销/重做（历史栈） | ❌ `tools/edit` 源码里无 undo/redo；scene 编辑是「解析 JSON → 改值 → 整段 pretty 替换」 | 命令式编辑模型 + undo/redo 栈 + 脏状态/保存提示 |
| Console 控制台（日志分级、过滤、清空） | ❌ 无；只有终端 stdout/stderr | Console 面板、日志分级/过滤、错误定位到资产 |
| 偏好设置（Preferences） | 🟡 `tools/edit/prefs` 只有「上次打开记录」和 CJK 字体；`config/project.toml` 无 GUI | 偏好设置界面（外部编辑器、UI 语言、布局、缓存清理等） |
| 项目设置（Project Settings） | 🟡 只有 `config/project.toml` 文本文件（scene/camera 等），无设置 UI | 项目设置面板：渲染、物理、图层/碰撞矩阵、引擎模块、宏定义、构建配置 |
| 编辑器扩展系统（扩展管理器、安装/卸载、扩展 API、自定义面板/菜单/构建钩子） | ❌ 工具都在 `tools/edit/*` 硬编码，CLI 枚举子命令 | 插件/扩展机制、扩展面板 API、扩展管理器 |
| 主界面主题/语言/布局定制 | ❌ | 主题、本地化、布局自定义 |
| 资源数据库（AssetDB、`.meta` 文件、UUID、子资源、导入缓存 `library/`/`temp/`） | 🟡 `crates/asset` 有 meta/database/dependency scanner；工具直接按目录扫描，未统一走 AssetDB | 编辑器统一资产数据库视图、`.meta` 维护、导入缓存可视化、子资源编辑 |

### 1.2 层级管理器（Hierarchy）

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| 场景树：展示所有节点及父子层级，与场景编辑器同步选中 | ❌ 场景工具左侧是模型文件列表，不是场景节点树；场景数据是扁平的 `models` / `objects` 数组（`crates/scene/src/manifest.rs`） | 层级树面板、选中同步、展开/折叠 |
| 新建/删除/复制/粘贴节点，拖拽改父级与排序 | ❌ `geese create proj` 的清单只有一层 `models`/`objects` | 节点增删改、拖拽重排/改父级、复制粘贴 |
| 搜索/过滤、节点显示/隐藏/锁定 | ❌ | 树搜索过滤、可见性/锁定开关 |
| 多选编辑 | ❌ | 多选（Shift/Ctrl）、多选批量编辑 |
| Prefab 实例在层级中的特殊显示与进入编辑 | ❌ `prefab_instances` 在场景编辑器里不实例化 | Prefab 实例节点显示、Prefab 编辑模式入口 |
| 节点的名字、Tag/Layer 等元数据编辑 | 🟡 清单里有 `id` / `tag` 字段，只能改 JSON | 层级内重命名、Tag/Layer UI |

### 1.3 场景编辑器（Scene 视口）

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| 点击拾取选中对象、框选、多选 | ❌ 只能从左侧列表拖模型到 y=0 平面；视口不返回选中对象 | 拾取（射线/碰撞体选择）、框选、多选高亮 |
| 变换 Gizmo（移动/旋转/缩放/矩形），局部/全局切换 | ❌ 无 | Transform gizmo（平移/旋转/缩放）、local/world 切换、矩形/尺寸工具 |
| 吸附、对齐、聚焦选中、坐标轴约束 | ❌ | 网格/角度/表面吸附、对齐工具、F 聚焦 |
| 3D/2D 视图切换、透视/正交切换、相机书签 | 🟡 只有轨道相机（轨道旋转/缩放/平移）+ 自动取景 AABB | 正交视图、2D 视图、相机书签/速度设置、视图模式 |
| 场景编辑直接产生可见几何（基础体、灯光、相机） | 🟡 能编辑 JSON 里的 plane/cube/sphere/cylinder、环境光、方向光；程序化物体的 `scale` 加载器不作用到网格（预览显示 1 倍） | 完整的基础体/组件面板、程序化物体的正确 scale、灯光/相机 gizmo 编辑 |
| 场景统计（draw call、三角形、FPS 等叠加显示） | ❌ | 统计 HUD |
| 场景环境/背景/网格/辅助线显示开关 | 🟡 有预览，灯光取自 manifest | 视口显示选项 |
| 编辑时实时可见结果 | 🟡 每次应用 JSON 后整场景重建（导入全部 glTF）；输入停顿 400ms 触发；失败保留上一版 | 增量重建、glTF 导入缓存、局部刷新 |

### 1.4 属性检查器（Inspector）

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| 选中节点/资源后显示所有组件与属性表单 | ❌ 无 Inspector；所有数据只能在右侧 JSON 文本里改 | Inspector 面板（按对象类型渲染表单） |
| 添加/移除组件（MeshRenderer、Collider、Light、Camera、ParticleSystem、Animation 等） | ❌ 场景清单是固定字段（physics / navmesh / character_controller / script）；不能自由添加组件 | 组件系统 + 组件增删 UI |
| 脚本 `@property`/`@serialize` 暴露的属性在 Inspector 显示并可编辑 | ⚠️ Python 脚本的 `props` 存在于 JSON，但编辑器不运行脚本、没有属性 UI | 脚本属性反射：从 Python 类读 schema → 生成检查器表单 |
| 资源拾取器（拖资产到引用字段）、资源缩略预览 | ❌ | 资源选择器控件（模型/材质/贴图/脚本/动画） |
| 多选多编辑、属性重置、复制粘贴组件值 | ❌ | 多选编辑、重置、复制粘贴值 |
| Prefab 覆写标记、还原/应用覆写 | ❌ | Prefab 覆盖 UI |
| 自定义 Inspector（脚本装饰器） | ❌ | 自定义属性面板扩展机制 |
| 材质/着色器属性检查（technique、define、贴图槽） | 🟡 材质编辑器单独窗口，只标量参数 + 球预览 | 材质属性面板、贴图槽、Effect 参数 |

### 1.5 资源管理器（Assets）

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| 完整资产面板：目录树、所有资产类型、缩略图/预览、搜索过滤、多选批量操作、拖放 | 🟡 scene 编辑器只列 `assets/models` 下 `.gltf/.glb`（深度 8）；material 编辑器只列 `.material.json`；动画预览用文件对话框选模型 | 统一资产面板（模型/贴图/材质/场景/Prefab/着色器/动画/音频/字体…）、搜索、缩略图、批量重命名/移动/删除/复制 |
| 资源导入设置：模型（法线/切线、动画导入、材质提取等）、贴图（类型、sRGB、压缩、filter/wrap、mipmap）、音频、字体等 | ❌ 无导入设置 UI；运行时纹理上传仍是 1 级 mip、统一 `Rgba8Unorm`；材质 v1 无贴图 | 导入器与 Inspector 式导入设置面板 |
| 子资源（模型里的网格/材质/动画剪辑）编辑与引用 | ❌ | 子资源浏览与编辑 |
| 贴图压缩 / KTX2 / Basis / ASTC / 自动图集 | ⚠️ `crates/asset/src/texture_cooker.rs` 存在（纯 CPU RGBA8 + mipmap），feature 默认关、无调用方；无压缩格式 | 烘焙 CLI + 压缩纹理 + 自动图集工具 |
| FBX 导入与 DCC 导出管线（3dsMax/Maya/FBX 智能材质转换） | 🟡 只支持 glTF/GLB | FBX 导入或 DCC→glTF 管线 |
| Spine / DragonBones / TiledMap 资源 | ⚠️ 引擎侧无对应运行时 | 2D 骨骼动画导入、Tiled 地图资源 |
| 资源版本/`.meta` 一致性、资源移动时引用自动修复 | ❌ | 资源重命名/移动时更新引用（UUID 体系）、校验工具 |

### 1.6 材质 / 着色器 / 渲染配置

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| 材质资源 Inspector：Effect 选择、Technique 选择、宏定义、贴图槽位、参数预览 | 🟡 material-editor 读 `.material.json`（v1），只能改标量：base_color/metallic/roughness/emissive/normal_scale/occlusion_strength/alpha/double_sided；球体预览 | 贴图槽位编辑、technique/define 参数、sampler/UV 变换、材质预览环境选择 |
| 多 Pass / 多 Technique Effect 体系（`.effect` + YAML 元数据 + GLSL 300） | 🟡 Geese 用 WESL（WGSL 扩展）：`render/src/shader.rs` 链接、变体 `instanced`/`skin`/`shadow`，变体常量单源；旧 `shader_library` 字符串拼接已移除 | 效果编辑器（代码/参数 UI、实时编译预览、预编译组合）；WESL 无 GLSL 跨后端能力 |
| 内置着色器库（PBR、Toon、Unlit、Surface Shader 框架） | 🟡 PBR 有；无 Toon/Unlit 可选项；`Material.custom_shader` 无渲染调用方 | Toon/Unlit/自定义 Shader 选择与编辑 |
| 材质实例/子材质/模型材质槽映射 | 🟡 glTF 材质映射存在；无实例化材质面板；默认材质来自 `.material.json`（增量覆盖 glTF） | 材质实例、模型材质槽编辑、多材质管理 |
| 渲染管线配置（内置/自定义 RenderPipeline、后处理配置） | ⚠️ 引擎有 Forward+/Deferred+、后处理链（需代码改配置），无编辑器面板 | 渲染管线/后处理配置工具 |
| 渲染调试视图（Rendering Debug View：法线/UV/光照等逐像素查看） | ❌ | 渲染调试视图工具 |
| 光照烘焙（Lightmap）、Light Probe、Reflection Probe 面板 | 🟡 引擎有 IBL/ReflectionProbe 相关 crate；无编辑/烘焙工具 | 光照烘焙面板、探针放置/烘焙工具 |

### 1.7 动画

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| 关键帧动画编辑器（时间轴、曲线、缓动、事件） | ❌ animation-preview 只读：剪辑列表、播放/暂停/重置/拖动时间轴、子网格替换 | 关键帧/曲线编辑、剪辑裁剪拼接、动画事件、缓动编辑 |
| Marionette 动画系统：动画图、状态机、变量/条件、过渡、混合、IK、姿态图 | ⚠️ `avatar` 有 AnimationStateMachine/BlendTree 数据结构，无编辑器、无可视化 | 动画状态机/混合树编辑器、可视化过渡与条件 |
| 2D 骨骼动画（Spine/DragonBones） | ⚠️ 引擎无对应 | 支持或明确不使用 |
| 动画导入设置（clip 裁剪、循环、根运动） | ❌ 使用 glTF 自带 clip | 动画导入设置/剪辑管理 |
| 运行中动画预览（编辑器内） | 🟡 animation-preview 独立进程实时播放，按真实帧间隔推进 | 编辑器集成 / 与场景联动的预览 |

### 1.8 Prefab

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| Prefab 资源 + 编辑模式（双击进入独立 Prefab 场景编辑） | ⚠️ 运行时 `prefab_manifest.rs` / `prefab_loader.rs` 有 Prefab；场景编辑器不实例化 `prefab_instances` | Prefab 编辑模式、实例化预览 |
| 嵌套 Prefab 实例 | ❌ 运行时 loader 支持嵌套（有循环检测/深度限制），编辑器不预览 | 嵌套 Prefab 的编辑/实例化 |
| 覆写（override）属性追踪、还原/应用覆写 | ❌ | Prefab 覆写模型与 UI |
| 拖 Prefab 到场景创建实例 | ❌ | 从资源面板拖拽创建 |

### 1.9 脚本与组件工作流

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| TypeScript 脚本（`@ccclass`/`@property`），创建脚本资产，Inspector 显示脚本属性 | ⚠️ Geese 用 Python behavior 脚本（`crates/game_runtime/src/behaviors.rs`、`script_host.rs`），场景清单 `script` 挂载；编辑器不执行脚本、不显示属性 | 脚本资产创建/浏览、Python 属性 schema 反射、Inspector 脚本面板 |
| `@executeInEditMode` 在编辑器里运行组件 | ❌ | 编辑器内脚本预览模式（可设计限制） |
| 脚本编译/错误提示、编辑器内断点/调试 | ❌ | 脚本错误 Console、编辑器内运行/调试 |
| 脚本热重载（预览中改脚本即生效） | ❌ 需要 `geese reload` 重启 | 脚本热重载 |
| 引擎模块裁剪（按需启用物理/音频/UI 等模块减小包体） | ❌ | 模块配置/裁剪工具 |

### 1.10 预览、调试与控制台

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| 编辑器内预览（运行/暂停/刷新/分辨率/设备模拟），浏览器预览 & 真机预览/远程调试 | 🟡 只能 `geese run` 另起调试窗口（前台，先 `geese build`）；`geese reload` 杀进程重拉（不是热重载）；无编辑器内预览、无设备预览 | 编辑器内运行预览、暂停/单步、分辨率/设备模拟、浏览器/真机远程调试 |
| Console 面板、错误定位 | ❌（仅终端输出） | 日志面板与错误跳转 |
| 性能统计面板（FPS/DrawCall/内存等）、Profiler | 🟡 `render/src/profiler.rs` 的 `GpuProfiler`（wgpu timestamp，feature `profiling`）+ `RenderStats`（draw_calls/vertices/indices/missing_materials），未接入运行时、无 HUD/导出 | 运行时 Profiler HUD、帧时间/Pass 耗时、导出 trace、统计面板 |
| 调试视图（渲染调试、物理调试绘制） | ❌ | 渲染/物理调试视图 |
| 项目诊断、断点、堆栈 | ❌ | 调试器界面 |

### 1.11 构建与发布

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| 构建发布面板：平台选择（Web 桌面/移动端、Windows、macOS、Android、iOS、HarmonyOS、各类小游戏）、平台参数、构建任务（构建/生成/运行） | 🟡 `geese build [--release] [game\|editors\|all]` 只构建本地运行时/编辑器 crate（`cargo build`）；`build.ps1` 只打包 server/client；无平台选择 UI | 构建发布面板、平台枚举与目标矩阵 |
| 每平台构建选项（分包、Source Maps、MD5 缓存、压缩、代码裁剪、资源分包） | ❌ | 构建选项系统与打包流程（资源 bundle、压缩、版本/cache 失效） |
| 命令行构建 | 🟡 `geese build`（本地）；没有生产包 `package` 命令 | 命令行完整打包（对应面板同等能力） |
| 资源打包 Bundle / 分包 / 远程包 | ⚠️ `asset/src/bundle.rs` 有 BundleManifest 与 build()/build_with_cooking()，无调用方；`dependency_scanner.rs` 已有 | bundle CLI 入口、运行时从 bundle 加载 |
| 自定义构建模板/构建钩子 | ❌ | 构建扩展点 |
| 导出 Android/iOS/Web/小游戏工程 | ⚠️ 引擎有 Android/winit 入口（平台 crate），无导出工具链 | 导出脚本与各平台模板 |

### 1.12 专项内容编辑（特效 / UI / 地形 / 物理 / 音频）

| Cocos Creator 3.8.8 | Geese 现状 | 缺失项 |
| --- | --- | --- |
| 粒子系统编辑器（ParticleSystem 组件 + Preview 开关、Gizmo、属性面板） | ⚠️ `crates/vfx` 有运行时/渲染代码；无编辑器 | VFX 编辑/预览工具 |
| UI 编辑器（Canvas、Widget、Layout、Button、Label、Sprite 等；2D 视图、矩形 Gizmo、对齐） | ⚠️ `crates/ui` 有控件/运行时；无 UI 编辑器、无布局编辑 | UI 编辑器 + 2D 视图 + 控件属性面板 |
| 地形编辑器（Sculpt/Paint/纹理层/笔刷/高度图导入） | ⚠️ `crates/terrain` 有渲染/网格/权重贴图运行时；无编辑器 | 地形雕刻/涂抹工具 |
| 物理（碰撞体组件、碰撞层矩阵、调试绘制） | 🟡 manifest 有 physics/navmesh/character_controller 字段，物理 crate 有运行时；无物理组件的编辑面板、无碰撞体 Gizmo 可视化 | 物理组件 Inspector、碰撞体可视化、物理层配置面板 |
| 音频（AudioSource 组件、音频资源导入设置） | ⚠️ `crates/audio` 有运行时后端；无音频编辑工具/导入设置 | 音频资源面板/试听、AudioSource Inspector |
| 行为树（Cocos 无直接对应；Geese 有第三方 behavior3editor） | 🟡 `tools/behavior3editor` 独立，未接入 `geese` CLI | 行为树工具与场景/脚本的衔接（非 Cocos 对照项） |
| TiledMap / Spine / DragonBones | ⚠️ 无运行时 | 2D 管线；Geese 定位 3D，可暂不做 |
| 多语言/l10n 表编辑 | ⚠️ `crates/i18n` 有运行时，无编辑工具 | 语言表管理/导出工具 |

---

## 2. 缺失项清单（按优先级）

### P0 — 把场景编辑器从「JSON 预览器」变成真正编辑器

| # | 缺失项 | 依赖 / 备注 |
| --- | --- | --- |
| P0-1 | **Hierarchy 层级管理器**：节点树展示、选中同步、增删、拖拽改父级/排序、搜索、多选、隐藏/锁定 | 场景清单需要表达层级（当前 models/objects 扁平）；需先设计场景节点图模型 |
| P0-2 | **Inspector 属性检查器**：按类型渲染属性表单、组件增删、脚本属性表单、资源选择器、重置/多选编辑 | 需要组件系统 + 脚本属性反射 |
| P0-3 | **视口直接编辑**：点选/框选/多选、Transform Gizmo（移动/旋转/缩放）、local/world、吸附、聚焦 | 需要拾取（射线/包围盒）与变换手柄 |
| P0-4 | **撤销/重做 + 脏状态**：命令栈，所有编辑操作走命令 | 目前 JSON 整段替换，无历史 |
| P0-5 | **统一资源面板**：目录树 + 全资产类型缩略图/预览、搜索、拖放、重命名/移动/删除/复制 | 依赖 AssetDB / meta 统一 |
| P0-6 | **Console 输出面板**：日志/错误/警告分级过滤、定位、清空 | 目前只有终端输出 |
| P0-7 | **场景增量更新**：只重建变化对象，glTF 导入缓存；不再每次应用整场景重建 | 当前是已知限制（`tools/edit/SPEC.md`） |
| P0-8 | **Prefab 预览/编辑**：场景中实例化 prefab、进入 Prefab 编辑模式、嵌套、覆写还原 | 运行时 `prefab_loader` 已有；编辑器完全未接 |
| P0-9 | **材质编辑器补全**：5 个贴图槽位、独立 sampler、UV 变换、Effect/着色器选择与参数（technique/defines） | 依赖「材质 v2 + 纹理管线 + cook」 |
| P0-10 | **项目设置 / 偏好设置面板**：渲染、物理/图层、构建配置可视化编辑，不再只改 toml/JSON | 低技术难度、体验收益大 |

### P1 — 内容生产与调试闭环

| # | 缺失项 | 依赖 / 备注 |
| --- | --- | --- |
| P1-1 | **资源导入设置**：模型（法线/切线/动画/材质）、贴图（类型/sRGB/压缩/mipmap/filter/wrap）、音频、字体 | 需要纹理/模型 cook 管线（`asset::cooking` 已有雏形但未接线） |
| P1-2 | **纹理压缩 / 图集**：KTX2/Basis/ASTC/ETC2、自动图集、SpriteFrame 自动裁剪 | 对应 Cocos 的 Texture Compression / Auto Atlas / SpriteFrame |
| P1-3 | **动画编辑**：关键帧时间轴、曲线/缓动、动画事件、剪辑裁剪与拼接 | 现在只有只读 animation-preview |
| P1-4 | **动画状态机 / BlendTree 可视化编辑**（Marionette 类）：状态、过渡、条件、混合、IK/姿态图 | `avatar` 有 AnimationStateMachine/BlendTree 数据结构 |
| P1-5 | **脚本工作流**：脚本资产创建/浏览、`@property` 式属性反射到 Inspector、编辑器内脚本执行/错误提示 | Geese 是 Python 脚本；需要 Python 类 schema 反射 |
| P1-6 | **脚本/资产热重载**：改脚本/材质/场景预览不重启 | shader 已有 generation 热重载；`asset::hot_reload` 未接线；`geese reload` 是重启 |
| P1-7 | **编辑器内预览运行**：运行/暂停/单步、分辨率/设备模拟、浏览器/真机远程调试 | 当前 `geese run` 另起窗口 |
| P1-8 | **性能剖析工具**：FPS、帧时间、各 pass GPU 耗时、draw call/三角形、内存、导出 trace | `GpuProfiler`/`RenderStats` 已有；未接运行时 HUD |
| P1-9 | **渲染调试视图**：法线/UV/光照/粗糙度等逐像素查看 | 类似 Cocos Rendering Debug View；Geese 是 WESL |
| P1-10 | **构建发布面板与多平台打包**：平台选择、平台选项、构建任务（构建/生成/运行）、资源分包/Bundle、缓存/压缩/版本 | 现有 `geese build` 只做本地 cargo build |
| P1-11 | **命令行完整打包**：`geese package` 产出可分发包（对应面板能力） | 与 `build.ps1` 统一；当前服务端/客户端打包只在 build.ps1 |
| P1-12 | **光照烘焙工具**：Lightmap、Light Probe、Reflection Probe 面板与烘焙流程 | 引擎有 IBL/ReflectionProbe 代码，无烘焙 UI |
| P1-13 | **组件级编辑**：自由增删组件（Light/Camera/MeshRenderer/Collider/Particle/Animation 等），组件数据与场景格式可扩展 | 当前场景清单是固定 schema |

### P2 — 专项编辑器与平台扩展

| # | 缺失项 | 说明 |
| --- | --- | --- |
| P2-1 | 粒子/VFX 编辑器（属性面板、实时预览、Gizmo） | `crates/vfx` 已有运行时 |
| P2-2 | UI 编辑器（Canvas/Widget/Layout、2D 视图、矩形 Gizmo、对齐） | `crates/ui` 已有控件运行时；当前无 UI 编辑/2D 视图 |
| P2-3 | 地形编辑器（Sculpt/Paint/高度图导入/笔刷） | `crates/terrain` 有渲染/网格/权重贴图 |
| P2-4 | 物理调试与可视化（碰撞体线框、物理层/碰撞矩阵面板、调试绘制） | 运行时 physics crate 已有；编辑器无 |
| P2-5 | 音频工具（资源试听/波形、AudioSource Inspector、事件） | `crates/audio` 有运行时 |
| P2-6 | i18n 语言表管理/导出工具 | `crates/i18n` 有运行时 |
| P2-7 | 编辑器扩展系统（面板 API、菜单/构建钩子、扩展管理器、项目/全局扩展） | Cocos 有成熟扩展机制 |
| P2-8 | 多语言/主题/布局定制 | 编辑器自身 UI |
| P2-9 | 2D 管线（Spine/DragonBones、TiledMap、2D 物理） | Geese 定位 3D，可明确不做 |
| P2-10 | 小游戏/Web/Android/iOS 等平台导出模板与构建选项 | Cocos 覆盖面很广（微信/抖音/支付宝/百度/华为小游戏、Web、Android/iOS/HarmonyOS 等）；Geese 有部分平台入口代码但无导出工具链 |

---

## 3. Geese 已有、可视为差异化或保留项（非缺失）

| 项 | 说明 |
| --- | --- |
| 单用途小工具 + CLI 拉起 | `tools/edit/*` 各自独立可执行、静态 CRT、`--workdir` 约定；比 Cocos 一体化编辑器轻，但缺通用面板框架 |
| `geese` CLI + 内置 AI Agent | `geese ai` 提供 project info / validate scene / reload 等工具，Cocos 无等价内置 |
| 数据即文本 | `.material.json` / `.scene.json` / `.wesl` 是运行时真源；工具和运行时共用 `material` / `scene` / `render` 的解析代码 |
| WESL 着色器链接器 + 变体 + 热重载 | 模块 import、`instanced`/`skin`/`shadow` 变体、常量单源、generation 热重载；对应 Cocos 的 Effect 体系，但语言与生态不同 |
| 材质增量覆盖 | glTF 参数继承 + `.material.json` 增量覆盖 + 5 个内置默认材质；Cocos 是完整材质资产 |
| 脚本语言是 Python | 与 Cocos 的 TypeScript 不可直接对比，但「脚本属性 Inspector」这一能力仍缺 |

---

## 4. 建议补齐顺序（对应 `TOOLCHAIN_ROADMAP.md`）

1. **先补交互编辑核心**（P0-1~4、P0-6~7）：层级、检查器、视口 Gizmo/拾取、undo/redo、Console、增量重建——这是场景编辑器可用的前提，也是后续所有专项编辑器的公共底座。
2. **再补资产与材质**（P0-5、P0-9、P1-1~2）：统一资源面板、导入设置、材质 v2 贴图槽、纹理 cook/压缩——对应 `TOOLCHAIN_ROADMAP` 的 T1/T2。
3. **然后补 Prefab / 动画编辑**（P0-8、P1-3~4）：运行时已有 prefab_loader、avatar 状态机数据结构，缺编辑器接入与可视化。
4. **再补发布与调试**（P1-7~11）：构建发布面板/多平台打包、编辑器内预览、Profiler HUD、热重载总线。
5. **按项目需要做专项编辑器**（P2）：VFX、UI、地形、物理调试、音频、i18n、扩展系统；2D/小游戏平台（P2-9/P2-10）如非产品定位可明确不做。

---

## 5. 对照来源

- Cocos Creator 3.8 LTS 编辑器界面与面板：<https://docs.cocos.com/creator/3.8/manual/en/editor/index.html>
- 层级管理器：<https://docs.cocos.com/creator/3.8/manual/en/editor/hierarchy/index.html>
- 属性检查器：<https://docs.cocos.com/creator/3.8/manual/en/editor/inspector/index.html>
- 资源管理器 / 资源工作流：<https://docs.cocos.com/creator/3.8/manual/en/editor/assets/index.html>
- Prefab（含嵌套/编辑模式/覆写）：<https://docs.cocos.com/creator/3.8/manual/zh/asset/prefab.html>
- 动画系统（含 Marionette 动画图）：<https://docs.cocos.com/creator/3.8/manual/zh/animation/>
- Animation Graph Panel：<https://docs.cocos.com/creator/3.8/manual/en/animation/marionette/animation-graph-panel.html>
- 着色器 / Effect：<https://docs.cocos.com/creator/3.8/manual/en/shader/effect-inspector.html>
- Rendering Debug View：<https://docs.cocos.com/creator/3.8/manual/en/shader/surface-shader/rendering-debug-view.html>
- 构建选项：<https://docs.cocos.com/creator/3.8/manual/en/editor/publish/build-options.html>
- 地形（Terrain API 3.8）：<https://docs.cocos.com/creator/3.8/api/zh/class/Terrain>
- TiledMap：<https://docs.cocos.com/creator/3.8/manual/en/asset/tiledmap.html>
- 扩展管理器：<https://docs.cocos.com/creator/3.8/manual/en/editor/extension/extension-manager.html>

Geese 侧依据：`tools/edit/SPEC.md`、`tools/cli/SPEC.md`、`tools/edit/*/src`、`crates/scene/src/manifest.rs`、`crates/asset/src/*`、`crates/render/src/{shader,profiler}.rs`、`crates/material/`、`TOOLCHAIN_ROADMAP.md`。
