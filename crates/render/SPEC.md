---
id: render-gpu-cache
type: module-design
status: draft
title: render — GPU 资源缓存与场景重建的边界
tags: [render, cache]
---

## 是什么

`crates/render` 里跨管线共用的一份 GPU 资源缓存（`GpuResourceCache`）**只增不淘汰**，键是 CPU 侧资源的身份（网格 id / 纹理句柄 / 实体 id）。这份契约只覆盖「谁能安全地重建场景」这一个边界。着色器组织（WESL 模块 / 变体 / 热重载）另有
spec：`render-shader-modules`；渲染管线的其余部分还没有 spec，等有了再迁出去。

## 契约

三张表，各自以 CPU 侧身份为键：

| 表 | 键 | 失效条件 |
| --- | --- | --- |
| `mesh_buffers` | `compute_mesh_key` = `MeshId` + 顶点布局 + 顶点数 + 索引数。`MeshId` 由 `ModelMesh::new()` 从全局自增计数器分配，**与内存地址无关** | 结论：**永不自动失效**，只清空 |
| `textures` | 材质纹理句柄（`usize`） | 同上 |
| `entity_resources` | 实体 id（`String`），内部按 `tex_handles` 检测材质变化 | 只有纹理句柄变化时才重建 |

每个网格条目持有一个 [`MeshVertexBinding`]：`Interleaved` 一条 buffer、`Planar` 六条；布局进键是因为
同一份顶点的两种布局在 GPU 上是不相容的两套 buffer。

**网格这一张表已经不怕地址复用**：id 单调递增，旧网格释放后新网格必然是新 id，不可能命中旧条目。因此 `mesh_buffers` 命中时**什么都不做**——不重新转换 `Vertex → GpuVertex`、不重传顶点与索引。这条的前提是 `ModelMesh` 的顶点/索引在场景生命周期内不可变（蒙皮在 GPU、morph 未接线、换几何 = 换 `ModelMesh` = 新 id）；就地改 `vertices` 不会被重新上传。

**纹理与实体两张表仍保留原来的隐患**：句柄与实体 id 都从 0 重新分配，**重建场景时不整表清空就会错渲**（表现为「上一张纹理」/「上一个实体的材质参数」）。

## 重建场景的唯一安全做法

整体重建（丢掉旧 `Scene`、重新加载）之前调用一次：

- `WgpuSceneRenderer::clear_resource_cache()` → `ScenePipeline::clear_resource_cache()` → `GpuResourceCache::clear()`，三张表一起清。

为什么整表清而不是只清 mesh：重建后材质纹理句柄从 0 重新分配、实体 id 也会复用；网格 id 虽然不会撞车，但整表清是 O(1) 且重建场景本来就是重活，没必要为省这一点加分支。

## 取舍与未做的事

- 不做引用计数 / LRU 淘汰：命中判定只比一次 id 元组，淘汰需要额外的生命周期记账，目前没有任何调用方需要。
- 不做「按句柄批量失效」：清空是 O(1) 的 `HashMap::clear`，重建场景本来就是重活，不值得为局部失效加接口。
- 已知未覆盖：`DeferredPlusPipeline` 与 `ForwardPlusPipeline` 各自持有一份 cache，新管线实现 `ScenePipeline` 时必须同时实现 `clear_resource_cache`，否则那个管线会悄悄保留陈旧缓冲。
