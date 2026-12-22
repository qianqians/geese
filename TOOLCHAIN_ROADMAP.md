# Geese 工具链：现状盘点与后续路线

> 基线：当前工作区（HEAD `864ae4c`）。盘点依据是代码与 `tools/*/SPEC.md`，不是计划文档。
> 日期：2026-12-22

---

## 0. 结论摘要

**已经有的**：一条可用的「创作 → 预览」闭环 + 两个生成器。

```
geese create proj / run / reload / ai
 ├─ 材质编辑器     tools/edit/material  （.material.json 球预览）
 ├─ 场景编辑器     tools/edit/scene     （模型拖入 + JSON + 3D 预览）
 ├─ 动画预览       tools/edit/animation （glTF/GLB 播放 + 子网格替换）
 └─ 行为树编辑器   tools/behavior3editor （第三方 b3）
着色器：WESL 链接器 + 变体注册表 + 热重载（crates/render/src/shader.rs）
生成器：RPC/协议代码生成（rpc/、tools/thrift）、proto 生成脚本
运行时：build.ps1 打包 server/client
```

**还缺的**（按优先级）：

| 优先级 | 缺的工具链 | 一句话 |
| --- | --- | --- |
| P0 | 资产烘焙 CLI（`cook`） | `asset` crate 里 `mesh_cooker` / `texture_cooker` / `bundle` 都写了，但**没有任何入口调用** |
| P0 | 材质 v2（贴图槽位） | `.material.json` 目前只有标量参数，材质编辑器只能改颜色/金属度/粗糙度等，改不了贴图 |
| P0 | 资源校验 CLI（`validate`） | 校验目前只藏在 AI Agent 工具 `geese_validate_scene` 里，CI 无法调用 |
| P0 | 构建/打包统一入口（`build` / `package`） | `build.ps1` 只构建 server/client；`geese build` 已支持 `game` / `editors`（见 T4），剩余 server/client、统一 `dist/` 打包与 `package` |
| P1 | 运行时热重载总线 | shader 有热重载，`asset::hot_reload` 写了没接线；材质/场景改完只能 `geese reload` 杀进程重拉 |
| P1 | 性能剖析工具 | `GpuProfiler` 已有（feature `profiling`），但没有运行时 HUD / 导出 |
| P1 | Shader 离线校验/预编译 | WESL 在运行时链接；缺一个能一次校验全部 root×variant 变体的工具 |
| P1 | 场景编辑器补全 | 每次应用整场景重建（无增量）、Prefab 不实例化、程序化物体缩放不生效 |
| P1 | 动画编辑 | 只有预览与子网格替换，没有关键帧/剪辑/事件/blend tree 编辑 |
| P1 | CI 与测试夹具 | 没有任何 CI 配置；没有 glTF/纹理测试资产库；无离屏渲染回归 |
| P2 | 专用编辑器 | Prefab、UI、地形、VFX、音频、i18n 还只有运行时 crate 或数据，没有工具 |
| P2 | 发布/运维 | launcher 现为空目录；无更新器、崩溃收集、符号化 |

---

## 1. 现有工具链盘点

### 1.1 构建与工程管理

| 工具 | 位置 | 现状 |
| --- | --- | --- |
| Cargo 分 crate 构建 | 每个 `crates/*`、`server/`、`client/` 各自 `Cargo.toml`，**无 workspace** | 每个 crate 独立 `cargo test`（见 `AGENTS.md`） |
| `build.ps1` | 仓库根 | 构建 server / client 两个 Cargo 项目，把产物与 config / src / engine 打包进 `dist/`；**不构建** `game_runtime`、`tools/*`、`geese` CLI |
| 工具静态 CRT | `tools/.cargo/config.toml` | `tools/cli`、`tools/edit/*` 在各自目录构建时启用 `+crt-static`；必须在目录里构建（Cargo 向上找 `.cargo/config.toml`） |
| 工具链钉选 | `crates/render/Cargo.toml` | rustc 1.96.0，`wesl` 一族钉在 `=0.4.2`（0.4.3+ 要求 1.97.1） |

缺口：没有「一条命令构建全部」和 CI 脚本；`.vscode/settings.json` 只 linked 了 client/server，工具链没有统一入口。

### 1.2 `geese` 命令行

位置：`tools/cli/`（Rust，仅依赖 serde/serde_json/toml/log，不链接引擎）。

| 命令 | 行为 | 现状 |
| --- | --- | --- |
| `geese create proj` | 当前目录生成最小工程（`config/project.toml` + 默认场景 + `assets/models/.gitkeep`） | 可用；只有 empty 模板；不生成 Cargo 入口 |
| `geese scene` / `material` / `animation` | 把工程根作为 `--workdir` 启动对应编辑器 | 可用 |
| `geese run` | 前台启动调试窗口（Python 工程 `cargo run`，其它跑 `geese_game`） | 可用；**不自动构建** |
| `geese reload` | 杀掉 `.geese/dev.json` 记录的进程并重拉（重启等价，不是热重载） | 可用 |
| `geese build [--release] [game\|editors\|all]` | 在各自 crate 目录里 `cargo build`：`game`（缺省，`geese_game` 或 Python 工程的 Cargo 入口）与 `editors`（scene/material/animation 三个编辑器） | 可用 |
| `geese ai [参数...]` | 启动内置 `geese-agent`（TS，bun 编译单文件） | 可用 |
| — | 没有 `cook` / `validate` / `package` / `stop` / `status` 子命令 | 缺口 |

`geese-agent`（`tools/cli/agent`）内置工具：`geese_project_info`（工程/资产列表/调试窗口状态）、`geese_validate_scene`（校验 `.scene.json` 与 `.material.json` 结构及引用）、`geese_reload`（后台重启并轮询新 PID）。

### 1.3 专用编辑器（`tools/edit/`）

统一约定：一个目录一个单用途 bin 包、必须带 `--workdir`、运行数据写 `<workdir>/.data/<app>.json`、共用 `edit-prefs`（上次打开记录、CJK 字体）、winit + wgpu + egui。

| 工具 | 包 | 能力 | 已知限制 |
| --- | --- | --- | --- |
| `tools/edit/material` | `material-editor` | 读写 `<project>/assets/materials/*.material.json`，球体实时预览 | v1 只覆盖**标量参数**（base_color/metallic/roughness/emissive/normal_scale/occlusion_strength/alpha/double_sided）；没有贴图槽位、没有 sampler、没有 UV 变换；`double_sided` 在渲染侧仍未生效 |
| `tools/edit/scene` | `edit-scene` | 左栏拖模型、中间 3D 预览、右栏 JSON 全文编辑、自动保存、格式化 | 每次应用**整场景重建**（重新导入全部 glTF），大场景会卡顿；`prefab_instances` 不实例化（只保留原样并提示）；程序化物体 `scale` 引擎加载器不作用到网格 |
| `tools/edit/animation` | `animation-preview` | 加载 glTF/GLB，播放/暂停/拖动剪辑，看蒙皮网格；带「子网格替换」实验功能 | 只能预览，**不能编辑动画数据**；单蒙皮超过 `MAX_JOINTS = 32` 时静默截断（工具状态栏标黄提示）。蒙皮阴影已由 WESL `ShaderVariant::shadow` / `for_shadow` 在 `shadow_pass.rs` 接入（`tools/edit/SPEC.md` 已同步更新） |
| `tools/edit/prefs` | `edit-prefs`（lib） | 上次打开记录、`--workdir` 解析、CJK 字体安装 | — |
| `tools/behavior3editor` | 第三方 b3 编辑器（JS/gulp） | 行为树可视化编辑 | 独立于 `geese` CLI，未纳入统一构建 |

### 1.4 材质与资产数据层（运行时侧已有，工具侧未接完）

| 模块 | 位置 | 现状 |
| --- | --- | --- |
| 材质数据 | `crates/material`（`model.rs` / `asset.rs`） | `.material.json` v1：继承 glTF 参数、按名增量覆盖、内置 5 个默认材质、首次运行播种；**无贴图引用**（等纹理管线）、无热重载（重启生效） |
| glTF 导入 | `crates/scene/src/gltf_material.rs`、`loader.rs` | 只做数据映射；纹理仍来自 glTF 内嵌图片 |
| 资产数据库与缓存 | `crates/asset/src/{meta,database,lib,dependency_scanner,async_loader}.rs` | 可用 |
| 网格/纹理 Cooking | `crates/asset/src/{mesh_cooker,texture_cooker}.rs` | **已实现但 feature `cooking` 默认关闭，且全仓库没有任何调用方**（只有 `lib.rs` 的模块声明）；纹理 cooker 目前是纯 CPU RGBA8 + mipmap，不支持压缩格式（KTX2/Basis 等） |
| Bundle 打包 | `crates/asset/src/bundle.rs` | 已有 `BundleManifest` 等与打包逻辑，但没有入口（CLI/工具都没调用） |
| 资源热重载 | `crates/asset/src/hot_reload.rs` | feature `hot-reload` 默认关闭；`FileWatcher` / `HotReloadManager` 没有任何调用方 |
| 资源格式识别 | `crates/asset/src/meta.rs` | `.material.json` 可识别为 Material 类型，但 `.meta` / 依赖扫描未覆盖材质 v1 的加载路径（直接按目录读取） |

### 1.5 着色器工具链

位置：`crates/render/src/shader.rs`（新，替代旧 `shader_library.rs` 字符串拼接）。

- **WESL 模块链接**：`.wesl` 支持 `import`，链接器展平为 WGSL 交给 wgpu；旧的 Rust 侧 WGSL 镜像已删除。
- **源解析顺序**：`GEESE_SHADER_DIR` > `<project>/assets/shaders/` > 内嵌（`include_str!`）；首次运行把内嵌源写入项目 `assets/shaders/`（`ensure_shader_files`），与材质资产同一约定。
- **常量单源**：`MAX_LIGHTS` / `MAX_JOINTS` / cluster 参数从 Rust 常量在链接时注入虚拟包 `constants`。
- **变体**：三组编译期 flag（`instanced` / `skin` / `shadow`），WESL `@if` 表达；`ShaderRoot` 枚举列出全部入口（库模块 + 主链 + 独立渲染器 + 后处理 + 实验模块）。
- **缓存与热重载**：按 `(root, variant)` 缓存链接结果；`notify` 监听源目录，变更时清空缓存并推进 `generation`，渲染器发现 generation 过期就重建 pipeline。

缺口：没有离线校验/预编译 CLI（例如 `geese shader check` 链接全部根×变体做 naga 校验并报告变体数/耗时）。（旧 `shader_framework` 空壳目录已清理，被 WESL 取代。）

### 1.6 代码生成

| 工具 | 位置 | 现状 |
| --- | --- | --- |
| RPC 代码生成 | `rpc/`（`genc2h.py` / `genh2c.py` / `genh2h.py` + `gen/` + `parser/`） | Python 脚本，生成 `client_call_hub` / `hub_call_client` / `hub_call_hub` / `common` 的 Python 与 TS 代码 |
| Thrift | `tools/thrift/windows/thrift.exe` | 协议编译 |
| Protobuf | `crates/proto/gen_proto.{bat,sh}` | 生成 Rust 协议代码 |

缺口：没有「重新生成后是否与提交一致」的 CI 检查。

### 1.7 性能与调试

| 工具 | 位置 | 现状 |
| --- | --- | --- |
| GPU Profiler | `crates/render/src/profiler.rs` | `GpuProfiler`（wgpu timestamp query）已有，feature `profiling` 门控，在 `forward_plus` 内部插入 pass 计时；**未接入运行时、无 HUD/导出/可视化** |
| 渲染统计 | `RenderStats`（`render/src/scene.rs`） | draw_calls / vertices / indices / missing_materials |
| 日志 | `env_logger` / `log` | 有；无统一日志收集工具 |
| AI Agent 校验 | `tools/cli/agent` | 仅 `.scene.json` / `.material.json` 的结构与引用存在性校验 |

### 1.8 测试与 CI

- 各 crate 独立 `cargo test`；`crates/scene/tests/animation_graph_tests.rs`、`crates/physics/tests` 等有少量集成测试。
- **没有 `.github` / 任何 CI 配置**；没有统一测试脚本（无 workspace）。
- 没有离屏渲染像素回归测试，没有 glTF/纹理测试资产库（`tools/edit/SPEC.md` 也承认「没有 glTF 测试资源，蒙皮效果靠本地实跑验证」）。
- 原 `crates/editor/`、`crates/launcher/`、`crates/shader_framework/` 的空壳残留（只剩 `Cargo.lock` 与空目录）**已清理**（2026-12-22）；`tools/edit/SPEC.md` 说大而全的编辑器已整体移除，新增能力优先做单用途小工具。

### 1.9 文档

- `AGENTS.md`（仓库约定、crate 依赖、构建/测试方法）
- `tools/edit/SPEC.md`、`tools/cli/SPEC.md`、`tools/cli/agent` 的提示词扩展
- 设计/评审文档：`MATERIAL_SYSTEM_DESIGN.md`、`EDITOR_PHYSICS_PLAN.md`、`CODE_REVIEW_REPORT.md`、`geese-3d-mmorpg-gap-analysis.md` 等
- 无 API 文档站点、无自动生成的 crate 文档发布。

---

## 2. 缺口矩阵（能力 × 工具链）

| 能力 | 已有 | 缺口 | 优先级 |
| --- | --- | --- | --- |
| 工程创建与启动 | `geese create proj` / `run` / 三个编辑器 | 统一构建、校验、烘焙入口 | P0 |
| 材质创作 | material-editor + `.material.json` v1（标量） | 贴图槽位、sample、color space、实时保存预览刷新 | P0 |
| 纹理管线 | glTF 内嵌图上传（`common.rs`） | sRGB 正确性、mipmap 落盘、压缩纹理、独立 sampler、非 glTF 来源 | P0 |
| 网格/纹理烘焙 | `mesh_cooker` / `texture_cooker` 代码 | CLI 入口、输出文件格式、manifest、增量 | P0 |
| 资产打包 | `bundle.rs` 代码 | CLI 入口、运行时加载 bundle | P1 |
| 场景编辑 | scene 编辑器（JSON + 预览） | 增量重建、Prefab 实例化预览、程序化物体 scale 修正 | P1 |
| 骨骼动画 | animation-preview + `avatar` 运行时 | 动画**编辑**（关键帧/剪辑/事件/blend tree）；关节上限 32 → 可配置/提升 | P1 |
| 着色器 | WESL 链接器 + 变体 + 热重载 | 离线校验/预编译 CLI、变体可视化 | P1 |
| 热重载 | shader 热重载（generation） | 材质/场景/资产的运行时热重载总线；`geese reload` 仍是重启 | P1 |
| 验证 | agent 内嵌 `geese_validate_scene` | 独立 `geese validate`，JSON 输出、CI 可调 | P0 |
| 性能剖析 | `GpuProfiler`（feature） | 运行时 HUD、帧时间统计、导出/trace | P1 |
| 自动化测试 | 各 crate `cargo test` | CI、离屏渲染 golden、测试资产库、代码生成一致性检查 | P1 |
| 专用编辑器 | 材质/场景/动画/行为树 | Prefab、UI、地形、VFX、音频、i18n | P2 |
| 发布 | `build.ps1`（server/client） | `geese` 统一打包、launcher/更新器、崩溃收集 | P2 |
| 协议生成 | RPC Python 生成器 + Thrift + proto | 生成一致性校验（进 CI） | P1 |

---

## 3. 后续需要的工具链（详细清单）

### P0 — 把已有的代码接上入口（工作量小、收益直接）

#### T1. 资产烘焙 CLI：`geese cook`

- **为什么**：`asset` crate 已经有 `MeshCooker`（`mesh_cooker.rs`）与纹理烹饪（`texture_cooker.rs`），feature `cooking`，但全仓库没有调用方；运行时渲染只吃 glTF 内嵌纹理，无法吃独立贴图/压缩纹理。
- **做什么**：
  - `geese cook [--force] [--target pc|mobile] [paths...]`：扫描 `assets/`，对网格做顶点去重/法线切线/缓存优化，对纹理做解码 → mipmap → 目标格式编码；
  - 约定输出目录（如 `target/assets/` 或 `.data/cooked/`）与 `cook.manifest.json`（源文件哈希 → 产物，用于增量与过期检测）；
  - 运行时新增「从 cooked 产物加载」的路径（`render` 当前只有 glTF 内嵌 `Texture { pixels }`，需要能读烘焙后的纹理/网格文件）；
  - 输出结构化日志（处理了 N 个资产、跳过/失败列表），返回非零码供 CI 用。
- **验收**：同一工程重复运行 `geese cook` 不重复烘焙未变资产；产物能被 `geese run` 读取；`cargo test` 覆盖 manifest 增量逻辑。

#### T2. 材质 v2：贴图槽位 + 纹理引用

- **为什么**：当前 `.material.json` v1 只有标量参数（`MaterialAsset` 字段：base_color/metallic/roughness/emissive/normal_scale/occlusion_strength/alpha/double_sided）。材质编辑器只能调这些，真正的 PBR 材质离不开贴图。
- **做什么**：
  - schema v2：`textures: { base_color, metallic_roughness, normal, occlusion, emissive }`，每项 `{ path, color_space?, sampler? }`，`alpha`/`double_sided` 保留；保留 v1 解析（按 `version` 分派）；
  - 与 T1 对接：`path` 指向 cooked 纹理或源纹理（运行时按 cook manifest 查）；
  - 材质编辑器补 5 个贴图槽位（文件选择、清空、UV/采样设置）；
  - 运行时加载：`Texture` 不再只来自 glTF，支持独立加载（解码依赖 `image`/cooked 格式），补齐 sRGB 上传（当前 `to_rgba8`/`create_rgba_texture` 一律 `Rgba8Unorm`）、mipmap、独立 sampler。
- **验收**：一个带 base_color / normal 贴图的 `.material.json` 能在 material-editor 里看到球面贴图，并在 `geese run` 里渲染出与 glTF 内嵌材质一致的结果。

#### T3. 资源校验 CLI：`geese validate`

- **为什么**：校验逻辑现在只在 `tools/cli/agent` 的 `geese_validate_scene` 工具里（TS 侧），CI 与普通开发者无法调用；资产一旦引用缺失直到运行时才炸。
- **做什么**：
  - 把校验下沉到共享层（Rust 侧或独立校验库），`geese validate [场景路径]`：校验 `.scene.json` / `.material.json` / `.prefab.json` 的结构、schema 版本、引用的 glTF/脚本/纹理/材质是否存在、材质名与文件名是否一致、未知字段；
  - `--json` 输出结果列表（error/warning，文件+行号），退出码非零表示有 error；
  - agent 的 `geese_validate_scene` 改为调用同一套实现（避免两套校验分叉）；可选加 `geese validate --fix`。
- **验收**：故意写错一个材质引用路径，`geese validate` 返回码 1 并指出文件与字段；CI 可直接跑。

#### T4. 统一构建/打包入口：`geese build` / `geese package`

- **现状**：`build.ps1` 只构建 server/client 并打包到 `dist/`；`geese_game` 在 `crates/game_runtime` 单独 `cargo build`；工具在各自目录 build（静态 CRT）；CLI 自己也是独立构建。`tools/cli/SPEC.md` 明确说 `geese` 不自动构建。
- **进展（2026-12-22，已部分实现）**：新增 `geese build [--release] [game|editors|all]`——`game`（缺省）在 `crates/game_runtime`（或 Python 工程根）里 `cargo build`，`editors` 在 `tools/edit/{scene,material,animation}` 各自 `cargo build`；每步以对应 crate 目录为 cargo 工作目录（静态 CRT 生效），失败即停并返回 cargo 退出码。**剩余**：`server`/`client` 目标、统一 `dist/` 输出布局、版本/commit 注入、Linux/macOS 兼容（不自带 PowerShell）、`geese package`。
- **做什么**（需先决定：保留 build.ps1 还是把构建收进 CLI）：
  - 一条命令构建：`game_runtime`、`tools/cli`、`tools/edit/*`、`server`/`client`；按平台/目标 profile 输出到统一 `dist/`；
  - 处理工具静态 CRT 与根目录动态 CRT 的差异（不要从根目录构建工具）；
  - 复用/替代 `build.ps1` 的打包逻辑，增加 Windows/Linux 兼容（当前脚本是 PowerShell）；
  - 版本号/commit hash 注入二进制。
- **验收**：干净机器上一条命令得到可运行的 `geese` + 三个编辑器 + `geese_game`。

#### T5. 运行时热重载总线（软重载替代重启）

- **为什么**：现在改 `.material.json` / `.scene.json` 后只能 `geese reload`（杀进程重拉），调试循环慢；shader 已经有「generation 过期重建 pipeline」的热重载；`asset::hot_reload`（`FileWatcher` / `HotReloadManager` / `AssetCache::reload_changed`）已实现但 feature 默认关闭且无人调用。
- **做什么**：
  - 运行时启用 `asset` 的 `hot-reload` feature，`notify` 监听 `assets/`，变更 → 重新加载资产 → 通过事件通知渲染层刷新 GPU 资源（材质 uniform/绑定组、网格缓冲、纹理）；
  - 材质/场景编辑器的保存与运行时热重载共用同一套 watcher 机制；
  - 场景热重载：保留相机/玩家状态，重建场景节点与材质库（或先做「仅重载材质与着色器」，场景仍走 `reload`）。
- **验收**：`geese run` 运行时修改项目 `assets/materials/default.material.json` 的 roughness，画面在一秒内变化，进程 PID 不变。

### P1 — 补全闭环与质量

#### T6. Shader 离线校验 / 预编译 CLI：`geese shader check`

- 现状：WESL 链接、变体（`instanced`/`skin`/`shadow`）、缓存、热重载都在 `crates/render/src/shader.rs`；只有运行时/单测触发链接。
- 做什么：枚举 `ShaderRoot` × 适用 `ShaderVariant` 全量链接，对结果做 naga 验证，报告每个根/变体的错误与耗时；可选输出预编译 WGSL 到 `target/shader-cache/` 供排查；`--watch` 不必做（运行时已有）。
- 验收：故意写错一个 `.wesl`，`geese shader check` 指出文件与错误；无错误时输出变体统计。

#### T7. 性能剖析工具链

- 现状：`GpuProfiler`（`crates/render/src/profiler.rs`）基于 wgpu timestamp，feature `profiling`，已在 `forward_plus` 内插 pass 计时；`RenderStats` 有 draw_calls/vertices/indices/missing_materials。
- 做什么：运行时接入 profiler，HUD 显示 FPS / 帧时间 / 各 pass GPU 耗时 / draw call；支持 `P` 键暂停采集；导出 CSV 或 Chrome trace；把 `RenderStats.missing_materials` 等异常计数显示出来。

#### T8. 场景编辑器补全

- 现状限制（`tools/edit/SPEC.md`）：
  1. 每次应用 JSON **整场景重建**（重新导入所有 glTF）→ 需要增量重建（只重建变化对象，或按内容缓存 glTF 导入结果）；
  2. `prefab_instances` 不实例化，只提示「N 个 prefab 实例未预览」→ 接入 `AssetDatabase` + `prefab_loader::instantiate_prefab` 预览；
  3. 程序化物体 `scale` 引擎加载器不作用到网格（预览看到 1 倍）→ 先修 loader；
  4. 全是整段 JSON 替换，改一下光标就丢 → 结构化编辑面板可选。

#### T9. 动画编辑工具（从「预览」到「编辑」）

- 现状：`animation-preview` 只读；`avatar` 已有 `AnimationClip` / `AnimationStateMachine` / `BlendTree` 数据结构，无数据编辑工具。
- 做什么：关键帧编辑（时间轴/曲线）、剪辑裁剪与拼接、动画事件标记、状态机/混合树可视化编辑；子网格替换功能转正或保留为实验。
- 同时处理已知限制：`MAX_JOINTS = 32`（`render`）导致超过 32 关节的蒙皮扭曲（工具已标黄提示）；蒙皮阴影已由 WESL `ShaderVariant::shadow` / `for_shadow` 接入（`shadow_pass.rs`），`tools/edit/SPEC.md` 已同步更新。

#### T10. CI 流水线与测试夹具

- 做什么：
  - 逐 crate `cargo test` 的统一脚本（无 workspace，需要枚举 crate 目录；排除工具静态 CRT 配置污染）；
  - 任务：`geese shader check`、`geese validate`、RPC/Proto 生成后 diff 检查、工具构建检查（rustfmt/clippy 可选）；
  - **离屏渲染回归**：headless wgpu（至少一个软件适配器/固定 GPU）渲染少量场景 → 读回像素与基线比较；覆盖材质 sRGB、透明排序、双面等；
  - **测试资产库**：最小 glTF/GLB（单网格、带蒙皮、带贴图）、纹理、材质、场景样例（`SPEC.md` 提到「没有 glTF 测试资源」）。

#### T11. 资产 Bundle 打包入口

- 现状：`crates/asset/src/bundle.rs` 有 `BundleManifest` 与打包逻辑，无调用方；`dependency_scanner.rs` 可扫描依赖。
- 做什么：`geese bundle`（或并入 `geese cook`/`package`）生成 `bundle.json` + 资产包，运行时从 bundle 加载（加载优先级：bundle > 源文件 > 内嵌）；带版本与校验和。
- 依赖：T1 的 cook 产物格式先定下来。

### P2 — 后续扩展

#### T12. 专用编辑器（按需，每个都是独立单用途小工具）

| 工具 | 现状基础 |
| --- | --- |
| Prefab 编辑器 | 有 `prefab_manifest.rs` / `prefab_loader.rs`，场景编辑器未支持 |
| UI 编辑器 | `crates/ui` 有控件与绘制代码，无编辑工具、无布局序列化工具 |
| 地形编辑器 | `crates/terrain` 存在，无编辑工具 |
| 粒子/VFX 编辑器 | `crates/vfx` 存在，无编辑工具 |
| 音频事件 / Audio 工具 | `crates/audio`、`AudioConfig` 有；无工具 |
| i18n 文本工具 | `crates/i18n` 存在；无表编辑/导出工具 |
| 行为树编辑器统一 | `tools/behavior3editor` 是第三方独立工程，未纳入 `geese` CLI 与统一构建 |

#### T13. 发布与运维工具链

- `crates/launcher` 目前不存在实现（旧空壳目录已清理）；需要真正的 launcher（启动、版本检查、更新）。
- 安装包/更新器、崩溃转储收集与符号化（minidump → 栈）、版本/commit 注入。
- 可选：`geese` 增加 `stop` / `status` 子命令（`tools/cli/SPEC.md` 明确列为推迟项）。

#### T14. 文档与 API 生成

- `cargo doc` 站点发布；`tools/edit/*` 的 SPEC 与实现保持同步；内嵌材质/场景/着色器 JSON 示例可自动从类型生成（schema 单一来源）。

---

## 4. 推荐落地顺序

```
第 1 步（立即）
  T3 validate ──┬── T1 cook ── T2 材质 v2 ── T11 bundle
                └── T4 build 入口
  （并行：T6 shader check、T10 CI 脚本骨架）

第 2 步
  T5 热重载总线（依赖 T2 的材质加载 + T1 的 cooked 资产加载）
  T7 性能剖析 HUD
  T8 场景编辑器增量/Prefab
  T9 动画编辑

第 3 步
  T12 专用编辑器（按项目需要选择顺序）
  T13 发布/运维
  T14 文档
```

### 依赖关系

```
T3 validate ────────────────┐（所有工具/CI 共用）
T1 cook ──▶ cooked 资产格式 ─┼──▶ T2 材质 v2（贴图引用）──▶ T5 热重载（材质）
   │                         │
   └──▶ T11 bundle           └──▶ T10 离屏 golden 测试
T4 build ── 独立
T6 shader check ── 独立
T7 profiler ── 依赖运行时接线
T8 / T9 ── 依赖渲染/场景数据，可独立
```

---

## 5. 原则与「不建议做」

沿用仓库已有约定（`tools/edit/SPEC.md`、`tools/cli/SPEC.md`、`AGENTS.md`）：

1. **优先做单用途小工具，不重建大而全编辑器**——原 `crates/editor` 已被移除；新增能力按 `tools/edit/<name>` 加一个独立 bin 包。
2. **工具只拉进程，不链接引擎**：`geese` CLI 不依赖引擎 crate；解析/校验逻辑放共享 crate（`material`、`scene`、`asset`）里，工具和运行时共用，避免两份解析。
3. **工具必须 `--workdir`**，运行数据写 `<workdir>/.data/`，不写用户级配置；首次运行播种默认文件（材质/着色器已这样做）。
4. **工具静态 CRT，不要在仓库根构建工具**；根目录的 `.cargo/config.toml` 服务于 server/client 的 PyO3 cdylib（必须动态 CRT）。
5. **单一事实来源**：`.material.json` / `.scene.json` / `.prefab.json` / `.wesl` 是数据真源；内置默认值与运行时兜底是"种子"，不要出现工具编辑一套、运行时解析另一套。
6. **不要另起 shader 字符串拼接/ Rust 侧 WGSL 镜像**：WESL 链接器已取代 `shader_library`，crate 目录已空只待清理。
7. **工具与运行时共用同一解析代码**：material-editor 直接调 `material` crate 的 `MaterialAsset`；scene 编辑器调 `scene::loader`；动画预览调 `scene::import_scene` + `avatar` 采样——保持这个做法。

---

## 6. 附录：关键文件索引

| 区域 | 位置 |
| --- | --- |
| CLI | [`tools/cli/`](tools/cli/SPEC.md)（`src/cli.rs`、`dev.rs`、`project.rs`、`binaries.rs`） |
| AI Agent | [`tools/cli/agent/`](tools/cli/agent/package.json)（`geese-extension.ts`、`geese-prompt.ts`） |
| 材质编辑器 | [`tools/edit/material/`](tools/edit/material/src/material_store.rs) |
| 场景编辑器 | [`tools/edit/scene/`](tools/edit/scene/src/app.rs) |
| 动画预览 | [`tools/edit/animation/`](tools/edit/animation/src/app.rs) |
| 公共 prefs | [`tools/edit/prefs/`](tools/edit/prefs/src/lib.rs) |
| 工具总 SPEC | [`tools/edit/SPEC.md`](tools/edit/SPEC.md) |
| WESL 链接器 | [`crates/render/src/shader.rs`](crates/render/src/shader.rs) |
| WESL 源文件 | [`crates/render/shaders/`](crates/render/shaders/pbr_common.wesl) |
| 材质数据 | [`crates/material/`](crates/material/src/asset.rs) |
| 资产库 | [`crates/asset/src/`](crates/asset/src/lib.rs)（含 `bundle.rs`、`hot_reload.rs`、`mesh_cooker.rs`、`texture_cooker.rs`） |
| GPU Profiler | [`crates/render/src/profiler.rs`](crates/render/src/profiler.rs) |
| 构建脚本 | [`build.ps1`](build.ps1)、[`tools/.cargo/config.toml`](tools/.cargo/config.toml) |
| RPC 生成 | [`rpc/`](rpc/genc2h.py) |
| Proto 生成 | [`crates/proto/gen_proto.bat`](crates/proto/gen_proto.bat) |
| 行为树 | [`tools/behavior3editor/`](tools/behavior3editor/README.md) |
| 游戏运行时 | [`crates/game_runtime/`](crates/game_runtime/src/lib.rs) |
