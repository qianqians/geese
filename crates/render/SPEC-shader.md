---
id: render-shader-modules
type: module-design
status: draft
title: render — 着色器组织：WESL 模块、变体与热重载
tags: [render, shader, wesl, variant]
references: [render-gpu-cache]
---

## 是什么

`crates/render` 的着色器源是 `.wesl` 模块，由 WESL 链接器在**运行期**展平成一份纯 WGSL 交给
`wgpu::Device::create_shader_module`。核心 WGSL 一个程序只有一个模块、没有 `import`；WESL 是它的
社区扩展，把「多文件模块 + 命名字符串复用」变成语言能力，因此引擎不再有「把库文件文本前置拼到
管线文件前面」这种字符串手术，也不再有 WGSL 的 Rust 镜像（旧的 `shader_library.rs` 已删除）。

`crate::shader` 是这个契约的唯一实现：源解析、链接缓存、变体、常量注入、热重载。

## 源位置（契约）

解析顺序：`GEESE_SHADER_DIR` > `<工程>/assets/shaders/` > 编译期嵌入的副本。

- 工程目录里的 `.wesl` 是**运行期真源**，改存盘即生效。
- 嵌入副本有两个职责：首次运行时由 `shader::ensure_shader_files` 落盘成工程文件（**目录已存在
  就不写**——与材质资产 `ensure_default_material_files` 同一语义），以及工程目录缺失时的兜底，
  让编辑器工具、`cargo test`、任意目录下的裸 `cargo run` 都能跑。
- `crates/render/shaders/*.wesl` 与 `crates/vfx/shaders/particle_billboard.wesl` 是唯一源文件；
  树里不再有 `.wgsl`。

## 变体（编译期差异的唯一表达方式）

变体 = 一组 WESL 编译期 flag，写在 `ShaderVariant` 里、用 `@if`/`@else` 在 `.wesl` 中表达：

| flag | 作用 |
| --- | --- |
| `instanced` | `group(2)` 换成 `array<InstanceData>` storage 绑定，model 矩阵取自 instance buffer |
| `skin` | `skin_matrix()` 由运行时分支改为编译期展开 |
| `shadow` | 阴影深度通道的蒙皮支持（蒙皮网格投出真实姿势的阴影） |

- **`instanced` 与 `skin` 互斥**：实例化路径不做蒙皮，组合起来会让 `@else` 分支里的 `object`
  绑定不存在。
- 网格到变体**只有一个映射点**：`ShaderVariant::for_mesh(&MeshFlags, instanced)`，另有
  `for_shadow` / `for_gbuffer` 给两条通道去掉无关 flag。下一个变体维度（顶点布局：`has_normals`
  / `has_uv0` / `has_tangents`）就接在 `for_mesh`，渲染器不需要知道新维度的存在。
- 渲染器按 `HashMap<ShaderVariant, wgpu::RenderPipeline>` 缓存 pipeline：base 与 instanced 在
  构造时建，skin / 蒙皮阴影按需惰性建。

## 顶点布局（交错 / 分离）

网格顶点在 CPU 侧按属性分平面存储（`MeshVertices`：position / normal / uv / tangent / joints /
weights 各一条 `Vec`），`joints` 直接用 `u32` 与 GPU 的 `Uint32x4` 同宽——**上传时不做任何逐元素转换**。

GPU 侧支持两种布局，由 [`VertexLayoutKind`] 表达：

| 布局 | buffer 数 | 上传 |
| --- | --- | --- |
| `Interleaved`（默认） | 1（`GpuVertex`，stride 80） | 从平面组装 `GpuVertex` 数组后上传（一次性合并） |
| `Planar` | 6（每属性一条，stride = 属性字节数） | 六平面各自原始字节 `memcpy`（**零重排**） |

三条不变量：

1. **`VertexLayoutKind::layouts()` 是唯一来源**：管线的 `VertexState.buffers` 与网格的
   `MeshVertexBinding` 都从它取，不允许各写一份——两者漂移只会在绘制时变成一条难读的 wgpu 校验错误。
2. **布局对 shader 不可见**：`@location(N)` 与「哪个 buffer 提供它」无关，所以两种布局**共用同一份
   着色器模块**（不重新链接）；但 `VertexState.buffers` 烘进 pipeline，所以 pipeline 缓存键是
   `(ShaderVariant, VertexLayoutKind)`。
3. **两种布局暴露同一组 `(location, format)`**，只是属性放在几条 buffer 里。这条由
   `both_layouts_expose_the_same_attributes` 测试守住。

源布局由导入层判定：所有属性共享同一个 `bufferView` 且 `View::stride() > 单个属性字节数` → 交错，
否则分离（`crates/scene/src/lib.rs` 的 `detect_vertex_layout`）。属性缺失仍按旧规则填默认值，平面
永远满长——「属性可选」是另一个变体维度，不在这里表达。

## 变体与 uniform 的分界线（决策）

> 影响 pipeline 状态、bind group layout、entry point 签名的差异 → **编译期变体**；
> 只影响 uniform 与纹理内容的差异 → **运行期 uniform（位掩码），shader 里 `if`**。

材质贴图有无走的是后者（`MaterialUniform.flags.x` 的位掩码 + `material_has_texture`）：5 张贴图
的 32 种组合做成 pipeline 会让变体爆炸且切换昂贵，一次 `if` 便宜得多。反过来，顶点属性集合不能
放进 uniform——`@location(N)` 是 entry point 签名的一部分，必须静态存在。

## 常量单源

`MAX_LIGHTS` / `MAX_JOINTS` / `CLUSTER_TILES_X|Y` / `CLUSTER_DEPTH_SLICES` / `TOTAL_CLUSTERS` 由
Rust 侧常量（`light.rs` / `common.rs` / `cluster.rs`）在链接时注入 WESL 的虚拟包 `constants`，
`.wesl` 里只 `import constants::{…}`。WGSL 里不再有这些数值的字面量副本，CPU 与 GPU 之间只有
一个来源。

## 热重载

`notify` 线程 watch 工程 shader 目录，事件去抖 120ms 后 `reload()`：清链接缓存并把 `generation()`
推进 1。渲染器在 `prepare` / `process` 里比对自己记录的 generation，不一致就重建自己的 pipeline
（`ForwardPlus` / `DeferredPlus` / `ShadowPass` / `PostProcessPipeline`），失败只打 WESL 诊断并
保留上一份可用 pipeline 继续绘制。

## 验证

`cargo test`（`crates/render`）里的 shader 门禁：

- 全部 30 个根逐一独立链接 + naga 22.1 解析 + Validator 通过（不再依赖「Rust 侧前置拼接」）；
- 实际用到的变体组合（base / instanced / skin / 蒙皮阴影）同样过 naga；
- `LightStorage.lights` 的数组长度在 naga IR 里等于 `light::MAX_LIGHTS`（常量单源）；
- `instanced = false` 的产物里不存在 `InstanceData` storage 绑定（变体裁剪）；
- 落盘 → 从磁盘链接 → 改坏磁盘文件后链接失败的往返（磁盘是真源）。

顶点布局与着色器输入的对齐也在测试里守住，这两者以前是手写的两套东西：

- `GpuVertex::layout()` 的 offset 全部来自 `std::mem::offset_of!`、format 来自字段类型
  （`VertexFormatOf`），属性必须首尾相接覆盖整个 stride——**加字段忘了加属性**、**改字段宽度没改
  format** 都会在测试里失败（前者还会先在 `From<&Vertex>` 构造点编译失败）。
- `vertex_inputs_match_shader_locations`：用 naga 反射读出声明的 `@location` 与类型，与**两种布局**
  逐槽比对。判据是**子集**——shader 可以只声明用到的槽位（`shadow_depth` 非蒙皮变体只读
  `@location(0)`），但声明了的必须存在且类型一致；`forward_plus` 额外要求用满六个。
- `both_layouts_expose_the_same_attributes`：交错与分离必须暴露同一组 `(location, format)`，
  分离布局每条 buffer 只有一个属性、`offset == 0`、`stride` 等于该属性字节数。
- `planar_vertices_stay_consistent`：`MeshVertices` 六个平面必须等长、`iter()` 能还原写入值。

## 已知限制

- `LinesRenderer` / `SpriteRenderer` / `WgpuIblBaker` 的 pipeline 只在构造时创建，**不参与热重载
  重建**（不比对 generation）。要热重载它们，各自加一个 generation 检查即可。
- watcher 在 `wasm32` 下被 `cfg` 掉（浏览器没有文件系统事件），wasm 目标的实际构型**未验证**。
- `wesl` 只能钉在 `0.4.2`：`0.4.3+` 要求 rustc 1.97.1，本项目工具链是 1.96.0；且必须把
  `wgsl-parse` / `wgsl-types` / `wesl-macros` 一起钉住，否则传递依赖解析到 0.4.4 直接构建失败。
- wgsl-parse 0.4.2 的 texel 格式表缺 `r8unorm` / `r16float`（`ssao` 草稿因此用 `r32float`）。
