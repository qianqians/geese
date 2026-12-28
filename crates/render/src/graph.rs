//! 声明式渲染 Pass DAG。
//!
//! 提供基于有向无环图的渲染管线编排：
//! - [`RenderPassNode`]：单个渲染 pass 的 trait 抽象，声明自己读写的资源
//! - [`RenderGraphBuilder`]：声明式构建器，可声明图输出与临时资源
//! - [`CompiledGraph`]：自动推导资源依赖（RAW/WAW/WAR），按图输出裁剪 pass，
//!   用 Kahn 算法拓扑排序，并为临时资源规划生命周期槽位
//!
//! 图只负责 pass 的顺序：资源状态转换和 GPU 同步由 wgpu 内部自动处理，
//! 这里不生成 barrier。若一个 pass 需要读取自己刚写入的资源，请拆成两个节点。
//!
//! 临时纹理/buffer 通过 [`RenderGraphBuilder::add_transient_texture`] /
//! [`RenderGraphBuilder::add_transient_buffer`] 声明；执行时由
//! [`crate::transient::TransientResourcePool`] 按槽位计划分配。建立上下文时用
//! [`RenderGraphContext::with_transient_resources`] 提供池，节点再用
//! [`RenderGraphContext::transient_texture_view`] / [`RenderGraphContext::transient_buffer`] 取用。

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::transient::{
    BufferPlanGroup, FrameTransients, TexturePlanGroup, TransientBufferDesc, TransientResourcePlan,
    TransientResourcePool, TransientTextureDesc,
};

// ---------------------------------------------------------------------------
// 资源句柄 & 状态
// ---------------------------------------------------------------------------

/// 渲染图中的虚拟资源句柄（纹理 / 缓冲区）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResourceId(pub Arc<str>);

impl ResourceId {
    pub fn new(name: &str) -> Self {
        Self(Arc::from(name))
    }
}

// ---------------------------------------------------------------------------
// RenderPassNode
// ---------------------------------------------------------------------------

/// 渲染图执行上下文。在 `execute` 调用时传入。
///
/// 外部目标、profiler 和临时资源池由调用方通过 builder 方法配置。
/// 字段本身不公开，pass 通过 getter 访问。
pub struct RenderGraphContext<'a> {
    device: &'a wgpu::Device,
    queue: Option<&'a wgpu::Queue>,
    color_target: Option<&'a wgpu::TextureView>,
    depth_target: Option<&'a wgpu::TextureView>,
    profiler: Option<&'a crate::profiler::GpuProfiler>,
    /// 临时资源池（由调用方提供）。
    transient_resources: Option<&'a TransientResourcePool>,
    /// 本帧已解析的临时资源，仅在 `CompiledGraph::execute` 内部填充。
    frame_transients: Option<&'a FrameTransients>,
}

impl<'a> RenderGraphContext<'a> {
    pub fn new(
        device: &'a wgpu::Device,
        color_target: Option<&'a wgpu::TextureView>,
        depth_target: Option<&'a wgpu::TextureView>,
    ) -> Self {
        Self {
            device,
            queue: None,
            color_target,
            depth_target,
            profiler: None,
            transient_resources: None,
            frame_transients: None,
        }
    }

    pub fn with_queue(mut self, queue: &'a wgpu::Queue) -> Self {
        self.queue = Some(queue);
        self
    }

    pub fn with_profiler(mut self, profiler: &'a crate::profiler::GpuProfiler) -> Self {
        self.profiler = Some(profiler);
        self
    }

    /// 提供跨帧的临时资源池。图声明了临时资源时必须设置。
    pub fn with_transient_resources(mut self, pool: &'a TransientResourcePool) -> Self {
        self.transient_resources = Some(pool);
        self
    }

    pub fn device(&self) -> &wgpu::Device {
        self.device
    }

    pub fn queue(&self) -> Option<&wgpu::Queue> {
        self.queue
    }

    /// 外部颜色目标（通常为 surface / HDR texture view）。
    pub fn color_target(&self) -> Option<&wgpu::TextureView> {
        self.color_target
    }

    /// 外部深度目标。
    pub fn depth_target(&self) -> Option<&wgpu::TextureView> {
        self.depth_target
    }

    pub fn profiler(&self) -> Option<&crate::profiler::GpuProfiler> {
        self.profiler
    }

    /// 获取图中声明的临时纹理视图；只有通过图声明并解析后才可见。
    pub fn transient_texture_view(&self, name: &str) -> Option<&wgpu::TextureView> {
        self.frame_transients?.texture_view(name)
    }

    /// 获取图中声明的临时 buffer；只有通过图声明并解析后才可见。
    pub fn transient_buffer(&self, name: &str) -> Option<&wgpu::Buffer> {
        self.frame_transients?.buffer(name)
    }

    /// 生成只差"本帧临时资源映射"的执行上下文。
    fn with_frame_transients<'b>(
        &'b self,
        frame: Option<&'b FrameTransients>,
    ) -> RenderGraphContext<'b> {
        RenderGraphContext {
            device: self.device,
            queue: self.queue,
            color_target: self.color_target,
            depth_target: self.depth_target,
            profiler: self.profiler,
            transient_resources: self.transient_resources,
            frame_transients: frame,
        }
    }
}

/// 单个渲染 pass 的抽象。
///
/// 每个节点声明其输入/输出资源（用于推导 pass 依赖）和执行逻辑。
/// 生命周期 `'a` 允许节点持有外部资源的引用（如 pipeline、bind group）。
pub trait RenderPassNode<'a>: Send + Sync {
    /// Pass 名称（用于调试和依赖引用）。
    fn name(&self) -> &str;

    /// 本 pass 读取的资源列表。
    ///
    /// 同一资源最近的写入者会在本 pass 之前执行。
    fn inputs(&self) -> Vec<ResourceId> {
        Vec::new()
    }

    /// 本 pass 写入的资源列表。
    ///
    /// 同一资源之前的写入者与读取者都会在本 pass 之前执行。
    fn outputs(&self) -> Vec<ResourceId> {
        Vec::new()
    }

    /// 本 pass 是否有资源之外的副作用（例如写入外部可读回资源）。
    ///
    /// pass 裁剪会保留有副作用的节点，即使它的输出没有被其他 pass 或图输出使用。
    fn is_side_effecting(&self) -> bool {
        false
    }

    /// 执行渲染 pass。
    fn execute(&self, ctx: &RenderGraphContext<'_>, encoder: &mut wgpu::CommandEncoder);
}

// ---------------------------------------------------------------------------
// RenderGraphBuilder
// ---------------------------------------------------------------------------

struct NodeEntry<'a> {
    name: String,
    node: Option<Box<dyn RenderPassNode<'a> + 'a>>,
    /// 依赖的 pass 名称（本 pass 必须在这些 pass 之后执行）
    deps: Vec<String>,
}

/// 声明式渲染图构建器。
///
/// pass 之间的数据依赖由 [`RenderPassNode::inputs`] / [`RenderPassNode::outputs`]
/// 自动推导；`add_pass` 的 `deps` 只用于补充与资源无关的显式先后约束。
///
/// 同一资源有多个读写者时按 `add_pass` 的声明顺序解释：读取者依赖它之前最近的
/// 写入者；后声明的写入者等待此前所有读取者与写入者。因此应按逻辑顺序声明 pass。
///
/// 通过 [`Self::set_outputs`] 声明图的外部输出后，编译时会从这些输出（以及
/// `is_side_effecting()` 的 pass）反向裁剪掉不再被需要的 pass。
///
/// 用法：
/// ```ignore
/// let mut builder = RenderGraphBuilder::new();
/// builder.add_pass("shadow", Box::new(ShadowPassNode::new(...)), &[]);
/// builder.add_pass("forward", Box::new(ForwardPassNode::new(...)), &[]);
/// builder.set_outputs(&["color_target"]);
/// let compiled = builder.compile()?;
/// ```
pub struct RenderGraphBuilder<'a> {
    nodes: Vec<NodeEntry<'a>>,
    outputs: Vec<ResourceId>,
    transient_textures: HashMap<ResourceId, TransientTextureDesc>,
    transient_buffers: HashMap<ResourceId, TransientBufferDesc>,
}

impl<'a> RenderGraphBuilder<'a> {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            outputs: Vec::new(),
            transient_textures: HashMap::new(),
            transient_buffers: HashMap::new(),
        }
    }

    /// 添加一个渲染 pass。
    ///
    /// - `name`：pass 名称（唯一标识，用于依赖引用）
    /// - `node`：实现了 [`RenderPassNode`] 的 pass 对象
    /// - `deps`：额外的显式顺序约束（这些 pass 必须先执行）；资源依赖会自动推导
    pub fn add_pass(
        &mut self,
        name: &str,
        node: Box<dyn RenderPassNode<'a> + 'a>,
        deps: &[&str],
    ) -> &mut Self {
        self.nodes.push(NodeEntry {
            name: name.to_string(),
            node: Some(node),
            deps: deps.iter().map(|s| s.to_string()).collect(),
        });
        self
    }

    /// 声明本图的最终输出资源。只有能到达这些输出的 pass（以及有副作用的 pass）
    /// 会被保留；调用后图的编译启用 pass 裁剪。
    pub fn set_outputs(&mut self, outputs: &[&str]) -> &mut Self {
        self.outputs = outputs.iter().map(|name| ResourceId::new(name)).collect();
        self
    }

    /// 声明一个由图分配和复用的临时纹理。
    pub fn add_transient_texture(
        &mut self,
        name: &str,
        desc: TransientTextureDesc,
    ) -> &mut Self {
        self.transient_textures
            .insert(ResourceId::new(name), desc);
        self
    }

    /// 声明一个由图分配和复用的临时 buffer。
    pub fn add_transient_buffer(&mut self, name: &str, desc: TransientBufferDesc) -> &mut Self {
        self.transient_buffers.insert(ResourceId::new(name), desc);
        self
    }

    /// 编译渲染图：聚合资源依赖和显式约束，然后拓扑排序并检测循环。
    pub fn compile(self) -> Result<CompiledGraph<'a>, GraphError> {
        Self::compile_inner(self)
    }

    fn compile_inner(builder: RenderGraphBuilder<'a>) -> Result<CompiledGraph<'a>, GraphError> {
        let RenderGraphBuilder {
            mut nodes,
            outputs,
            transient_textures,
            transient_buffers,
        } = builder;
        let n = nodes.len();
        let mut name_to_idx: HashMap<String, usize> = HashMap::with_capacity(n);
        for (i, entry) in nodes.iter().enumerate() {
            if name_to_idx.insert(entry.name.clone(), i).is_some() {
                return Err(GraphError::DuplicatePass {
                    name: entry.name.clone(),
                });
            }
        }

        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut in_degree: Vec<usize> = vec![0; n];
        let mut add_edge = |from: usize, to: usize| {
            // 同一对节点可能同时有资源依赖和显式依赖，去重避免重复计数。
            if from == to || adj[from].contains(&to) {
                return;
            }
            adj[from].push(to);
            in_degree[to] += 1;
        };

        // 显式顺序约束。
        for (i, entry) in nodes.iter().enumerate() {
            for dep_name in &entry.deps {
                let dep_idx = name_to_idx.get(dep_name).copied().ok_or_else(|| {
                    GraphError::UnknownDependency {
                        pass: entry.name.clone(),
                        dependency: dep_name.clone(),
                    }
                })?;
                add_edge(dep_idx, i);
            }
        }

        // 资源依赖：
        // - 读取依赖该资源最近的写入者（RAW）
        // - 写入依赖该资源最近的写入者（WAW）和自那之后的所有读取者（WAR）
        let mut last_writer: HashMap<ResourceId, usize> = HashMap::new();
        let mut readers: HashMap<ResourceId, Vec<usize>> = HashMap::new();
        for (i, entry) in nodes.iter().enumerate() {
            let node = entry.node.as_ref().expect("node already taken");

            for res in node.inputs() {
                if let Some(&writer) = last_writer.get(&res) {
                    add_edge(writer, i);
                }
                let rs = readers.entry(res).or_default();
                if !rs.contains(&i) {
                    rs.push(i);
                }
            }

            for res in node.outputs() {
                if let Some(&writer) = last_writer.get(&res) {
                    add_edge(writer, i);
                }
                if let Some(rs) = readers.remove(&res) {
                    for reader in rs {
                        add_edge(reader, i);
                    }
                }
                last_writer.insert(res, i);
            }
        }

        let mut queue: VecDeque<usize> = (0..n).filter(|&i| in_degree[i] == 0).collect();
        let mut order = Vec::with_capacity(n);

        while let Some(u) = queue.pop_front() {
            order.push(u);
            for &v in &adj[u] {
                in_degree[v] -= 1;
                if in_degree[v] == 0 {
                    queue.push_back(v);
                }
            }
        }

        if order.len() != n {
            let cycle_nodes: Vec<String> = (0..n)
                .filter(|&i| in_degree[i] > 0)
                .map(|i| nodes[i].name.clone())
                .collect();
            return Err(GraphError::CycleDetected {
                nodes: cycle_nodes,
            });
        }

        // ---- pass 裁剪 ----
        // 没有声明图输出时保持旧行为（所有 pass 都执行）；声明后只保留能到达
        // 输出或具有副作用的 pass，以及它们依赖的上游 pass。
        let mut kept = vec![true; n];
        if !outputs.is_empty() {
            kept.fill(false);
            let mut reverse: Vec<Vec<usize>> = vec![Vec::new(); n];
            for (from, targets) in adj.iter().enumerate() {
                for &to in targets {
                    reverse[to].push(from);
                }
            }
            let mut stack = Vec::new();
            for output in &outputs {
                if let Some(&producer) = last_writer.get(output) {
                    stack.push(producer);
                }
            }
            for (i, entry) in nodes.iter().enumerate() {
                if entry
                    .node
                    .as_ref()
                    .is_some_and(|node| node.is_side_effecting())
                {
                    stack.push(i);
                }
            }
            while let Some(index) = stack.pop() {
                if kept[index] {
                    continue;
                }
                kept[index] = true;
                stack.extend(reverse[index].iter().copied());
            }
        }
        let order: Vec<usize> = order.into_iter().filter(|&i| kept[i]).collect();

        // ---- 临时资源生命周期与槽位分配 ----
        let transient_plan = build_transient_plan(
            &order,
            &nodes,
            &transient_textures,
            &transient_buffers,
        );

        let sorted: Vec<Box<dyn RenderPassNode<'a> + 'a>> = order
            .into_iter()
            .map(|i| nodes[i].node.take().expect("node already taken"))
            .collect();

        Ok(CompiledGraph {
            nodes: sorted,
            transient_plan,
        })
    }
}

impl<'a> Default for RenderGraphBuilder<'a> {
    fn default() -> Self {
        Self::new()
    }
}

/// 从已构建的 pass 列表直接编译渲染图。
///
/// 与 [`RenderGraphBuilder`] 不同，此函数从输入 vec 中推导生命周期，
/// 避免 `RenderGraphBuilder::new()` 无法推断 `'a` 的问题。
/// 适合在 `render(&self, ...)` 中构建持有 `&self` 引用的非 `'static` 节点。
///
/// 此入口不声明图输出与临时资源：不启用 pass 裁剪，也不分配临时资源。
pub fn compile_graph<'a>(
    passes: Vec<(&str, Box<dyn RenderPassNode<'a> + 'a>, Vec<String>)>,
) -> Result<CompiledGraph<'a>, GraphError> {
    let entries: Vec<NodeEntry<'a>> = passes
        .into_iter()
        .map(|(name, node, deps)| NodeEntry {
            name: name.to_string(),
            node: Some(node),
            deps,
        })
        .collect();
    RenderGraphBuilder {
        nodes: entries,
        outputs: Vec::new(),
        transient_textures: HashMap::new(),
        transient_buffers: HashMap::new(),
    }
    .compile()
}

/// 计算每个已保留 pass 读写过的临时资源存活区间，并按描述分组分配物理槽位。
fn build_transient_plan(
    order: &[usize],
    nodes: &[NodeEntry<'_>],
    transient_textures: &HashMap<ResourceId, TransientTextureDesc>,
    transient_buffers: &HashMap<ResourceId, TransientBufferDesc>,
) -> TransientResourcePlan {
    // (first_use, last_use)，单位是已裁剪、已排序的 pass 位置。
    let mut lifetimes: HashMap<ResourceId, (usize, usize)> = HashMap::new();
    for (position, &node_index) in order.iter().enumerate() {
        let node = nodes[node_index]
            .node
            .as_ref()
            .expect("node already taken");
        let used = node
            .inputs()
            .into_iter()
            .chain(node.outputs().into_iter());
        for resource in used {
            if !transient_textures.contains_key(&resource)
                && !transient_buffers.contains_key(&resource)
            {
                continue;
            }
            match lifetimes.entry(resource) {
                Entry::Occupied(mut entry) => {
                    let range = entry.get_mut();
                    range.0 = range.0.min(position);
                    range.1 = range.1.max(position);
                }
                Entry::Vacant(entry) => {
                    entry.insert((position, position));
                }
            }
        }
    }

    let mut texture_intervals: HashMap<TransientTextureDesc, Vec<(ResourceId, usize, usize)>> =
        HashMap::new();
    for (resource, desc) in transient_textures {
        if let Some(&(first, last)) = lifetimes.get(resource) {
            texture_intervals
                .entry(desc.clone())
                .or_default()
                .push((resource.clone(), first, last));
        }
    }
    let texture_groups = texture_intervals
        .into_iter()
        .map(|(desc, intervals)| {
            let (slot_count, assignments) = assign_transient_slots(intervals);
            TexturePlanGroup {
                desc,
                slot_count,
                assignments,
            }
        })
        .collect();

    let mut buffer_intervals: HashMap<TransientBufferDesc, Vec<(ResourceId, usize, usize)>> =
        HashMap::new();
    for (resource, desc) in transient_buffers {
        if let Some(&(first, last)) = lifetimes.get(resource) {
            buffer_intervals
                .entry(desc.clone())
                .or_default()
                .push((resource.clone(), first, last));
        }
    }
    let buffer_groups = buffer_intervals
        .into_iter()
        .map(|(desc, intervals)| {
            let (slot_count, assignments) = assign_transient_slots(intervals);
            BufferPlanGroup {
                desc,
                slot_count,
                assignments,
            }
        })
        .collect();

    TransientResourcePlan {
        texture_groups,
        buffer_groups,
    }
}

/// 区间图着色（first-fit）：`last_use < next.first_use` 的两个资源可共用槽位。
fn assign_transient_slots(
    mut intervals: Vec<(ResourceId, usize, usize)>,
) -> (usize, Vec<(ResourceId, usize)>) {
    intervals.sort_by(|a, b| {
        (a.1, a.2, a.0.0.as_ref()).cmp(&(b.1, b.2, b.0.0.as_ref()))
    });
    let mut slot_last_use: Vec<usize> = Vec::new();
    let mut assignments = Vec::with_capacity(intervals.len());
    for (resource, first_use, last_use) in intervals {
        if let Some(slot) = slot_last_use
            .iter()
            .position(|previous_last_use| *previous_last_use < first_use)
        {
            slot_last_use[slot] = last_use;
            assignments.push((resource, slot));
        } else {
            let slot = slot_last_use.len();
            slot_last_use.push(last_use);
            assignments.push((resource, slot));
        }
    }
    (slot_last_use.len(), assignments)
}

// ---------------------------------------------------------------------------
// CompiledGraph
// ---------------------------------------------------------------------------

/// 编译后的渲染图（已裁剪、已拓扑排序，临时资源槽位已规划）。
pub struct CompiledGraph<'a> {
    nodes: Vec<Box<dyn RenderPassNode<'a> + 'a>>,
    transient_plan: TransientResourcePlan,
}

impl std::fmt::Debug for CompiledGraph<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledGraph")
            .field("node_count", &self.nodes.len())
            .field(
                "transient_texture_groups",
                &self.transient_plan.texture_groups.len(),
            )
            .field(
                "transient_buffer_groups",
                &self.transient_plan.buffer_groups.len(),
            )
            .finish()
    }
}

impl<'a> CompiledGraph<'a> {
    /// 按拓扑序录制所有保留的 pass，并解析本帧的临时资源。
    ///
    /// 这里只决定录制顺序；资源状态转换与 GPU 同步由 wgpu 自动处理。
    /// 图声明了临时资源时，`ctx` 必须通过
    /// [`RenderGraphContext::with_transient_resources`] 提供池，否则不会编码任何 pass。
    pub fn execute(&self, ctx: &RenderGraphContext<'_>, encoder: &mut wgpu::CommandEncoder) {
        let frame_transients: Option<FrameTransients> = if self.transient_plan.is_empty() {
            None
        } else {
            let Some(pool) = ctx.transient_resources else {
                log::error!(
                    "[render-graph] graph declares transient resources but context has no TransientResourcePool"
                );
                return;
            };
            Some(pool.acquire(ctx.device, &self.transient_plan))
        };
        let ctx = ctx.with_frame_transients(frame_transients.as_ref());
        for node in &self.nodes {
            node.execute(&ctx, encoder);
        }
    }

    /// 返回拓扑排序后的 pass 数量。
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// 是否为空图。
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

// ---------------------------------------------------------------------------
// 错误
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphError {
    /// 依赖的 pass 名称未在图中注册
    UnknownDependency { pass: String, dependency: String },
    /// pass 名称重复
    DuplicatePass { name: String },
    /// 图中存在循环依赖
    CycleDetected { nodes: Vec<String> },
}

impl std::fmt::Display for GraphError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GraphError::UnknownDependency { pass, dependency } => {
                write!(
                    f,
                    "pass '{pass}' depends on unknown pass '{dependency}'"
                )
            }
            GraphError::DuplicatePass { name } => {
                write!(f, "duplicate pass name '{name}'")
            }
            GraphError::CycleDetected { nodes } => {
                write!(f, "cycle detected involving passes: {}", nodes.join(", "))
            }
        }
    }
}

impl std::error::Error for GraphError {}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 用于测试的简单 pass：记录执行顺序
    struct TestPass {
        name: String,
        order: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl TestPass {
        fn new(name: &str, order: Arc<std::sync::Mutex<Vec<String>>>) -> Self {
            Self {
                name: name.to_string(),
                order,
            }
        }
    }

    impl RenderPassNode<'_> for TestPass {
        fn name(&self) -> &str {
            &self.name
        }

        fn execute(&self, _ctx: &RenderGraphContext<'_>, _encoder: &mut wgpu::CommandEncoder) {
            self.order.lock().unwrap().push(self.name.clone());
        }
    }

    #[test]
    fn empty_graph_compiles() {
        let builder = RenderGraphBuilder::new();
        let compiled = builder.compile().unwrap();
        assert!(compiled.is_empty());
        assert_eq!(compiled.len(), 0);
    }

    #[test]
    fn single_node_compiles() {
        let mut builder = RenderGraphBuilder::new();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        builder.add_pass("shadow", Box::new(TestPass::new("shadow", order.clone())), &[]);
        let compiled = builder.compile().unwrap();
        assert_eq!(compiled.len(), 1);
    }

    #[test]
    fn linear_chain_topological_sort() {
        let mut builder = RenderGraphBuilder::new();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));

        builder
            .add_pass("B", Box::new(TestPass::new("B", order.clone())), &["A"])
            .add_pass("A", Box::new(TestPass::new("A", order.clone())), &[])
            .add_pass("C", Box::new(TestPass::new("C", order.clone())), &["B"]);

        let compiled = builder.compile().unwrap();
        assert_eq!(compiled.len(), 3);

        // 验证拓扑排序：A 必须在 B 之前，B 必须在 C 之前
        let names: Vec<&str> = compiled.nodes.iter().map(|n| n.name()).collect();
        let pos_a = names.iter().position(|&n| n == "A").unwrap();
        let pos_b = names.iter().position(|&n| n == "B").unwrap();
        let pos_c = names.iter().position(|&n| n == "C").unwrap();
        assert!(pos_a < pos_b, "A should come before B");
        assert!(pos_b < pos_c, "B should come before C");
    }

    #[test]
    fn diamond_dependency() {
        let mut builder = RenderGraphBuilder::new();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));

        // A → B → D
        // A → C → D
        builder
            .add_pass("A", Box::new(TestPass::new("A", order.clone())), &[])
            .add_pass("B", Box::new(TestPass::new("B", order.clone())), &["A"])
            .add_pass("C", Box::new(TestPass::new("C", order.clone())), &["A"])
            .add_pass("D", Box::new(TestPass::new("D", order.clone())), &["B", "C"]);

        let compiled = builder.compile().unwrap();
        assert_eq!(compiled.len(), 4);

        // A 必须在最前面，D 必须在最后面
        let names: Vec<&str> = compiled.nodes.iter().map(|n| n.name()).collect();
        let pos_a = names.iter().position(|&n| n == "A").unwrap();
        let pos_d = names.iter().position(|&n| n == "D").unwrap();
        assert_eq!(pos_a, 0, "A should be first");
        assert_eq!(pos_d, 3, "D should be last");
    }

    #[test]
    fn cycle_detection() {
        let mut builder = RenderGraphBuilder::new();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));

        builder
            .add_pass("X", Box::new(TestPass::new("X", order.clone())), &["Y"])
            .add_pass("Y", Box::new(TestPass::new("Y", order.clone())), &["X"]);

        let result = builder.compile();
        assert!(result.is_err());
        match result.unwrap_err() {
            GraphError::CycleDetected { nodes } => {
                assert!(nodes.contains(&"X".to_string()));
                assert!(nodes.contains(&"Y".to_string()));
            }
            _ => panic!("expected CycleDetected"),
        }
    }

    #[test]
    fn unknown_dependency_error() {
        let mut builder = RenderGraphBuilder::new();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));

        builder.add_pass(
            "main",
            Box::new(TestPass::new("main", order.clone())),
            &["nonexistent"],
        );

        let result = builder.compile();
        assert!(result.is_err());
        match result.unwrap_err() {
            GraphError::UnknownDependency { pass, dependency } => {
                assert_eq!(pass, "main");
                assert_eq!(dependency, "nonexistent");
            }
            _ => panic!("expected UnknownDependency"),
        }
    }

    #[test]
    fn explicit_dependency_constraints_order_passes() {
        struct TexPass {
            name: String,
            inputs: Vec<ResourceId>,
            outputs: Vec<ResourceId>,
        }

        impl RenderPassNode<'_> for TexPass {
            fn name(&self) -> &str {
                &self.name
            }
            fn inputs(&self) -> Vec<ResourceId> {
                self.inputs.clone()
            }
            fn outputs(&self) -> Vec<ResourceId> {
                self.outputs.clone()
            }
            fn execute(&self, _ctx: &RenderGraphContext<'_>, _encoder: &mut wgpu::CommandEncoder) {}
        }

        let mut builder = RenderGraphBuilder::new();
        let gbuffer = ResourceId::new("gbuffer");
        let shadow_map = ResourceId::new("shadow_map");

        builder
            .add_pass(
                "shadow",
                Box::new(TexPass {
                    name: "shadow".into(),
                    inputs: vec![],
                    outputs: vec![shadow_map.clone()],
                }),
                &[],
            )
            .add_pass(
                "gbuffer",
                Box::new(TexPass {
                    name: "gbuffer".into(),
                    inputs: vec![],
                    outputs: vec![gbuffer.clone()],
                }),
                &[],
            )
            .add_pass(
                "lighting",
                Box::new(TexPass {
                    name: "lighting".into(),
                    inputs: vec![gbuffer.clone(), shadow_map.clone()],
                    outputs: vec![ResourceId::new("final_color")],
                }),
                &["shadow", "gbuffer"],
            );

        let compiled = builder.compile().unwrap();
        assert_eq!(compiled.len(), 3);

        // lighting 必须在 shadow 和 gbuffer 之后
        let names: Vec<&str> = compiled.nodes.iter().map(|n| n.name()).collect();
        let pos_shadow = names.iter().position(|&n| n == "shadow").unwrap();
        let pos_gbuffer = names.iter().position(|&n| n == "gbuffer").unwrap();
        let pos_lighting = names.iter().position(|&n| n == "lighting").unwrap();
        assert!(pos_lighting > pos_shadow);
        assert!(pos_lighting > pos_gbuffer);
    }

    struct ResourcePass {
        name: String,
        inputs: Vec<ResourceId>,
        outputs: Vec<ResourceId>,
        side_effecting: bool,
    }

    impl ResourcePass {
        fn new(name: &str, inputs: &[&str], outputs: &[&str]) -> Self {
            Self {
                name: name.to_string(),
                inputs: inputs.iter().map(|r| ResourceId::new(r)).collect(),
                outputs: outputs.iter().map(|r| ResourceId::new(r)).collect(),
                side_effecting: false,
            }
        }

        fn side_effecting(mut self) -> Self {
            self.side_effecting = true;
            self
        }
    }

    impl RenderPassNode<'_> for ResourcePass {
        fn name(&self) -> &str {
            &self.name
        }

        fn inputs(&self) -> Vec<ResourceId> {
            self.inputs.clone()
        }

        fn outputs(&self) -> Vec<ResourceId> {
            self.outputs.clone()
        }

        fn is_side_effecting(&self) -> bool {
            self.side_effecting
        }

        fn execute(&self, _ctx: &RenderGraphContext<'_>, _encoder: &mut wgpu::CommandEncoder) {}
    }

    fn pass_names(graph: &CompiledGraph<'_>) -> Vec<String> {
        graph.nodes.iter().map(|n| n.name().to_string()).collect()
    }

    #[test]
    fn resource_dependencies_are_inferred_without_explicit_deps() {
        let mut builder = RenderGraphBuilder::new();
        // producer 被显式约束 gate 阻塞；consumer 又在 producer 之后读取其输出。
        // 如果没有从 outputs/inputs 推导出 producer → consumer，
        // consumer 会抢先于被阻塞的 producer 执行。
        builder
            .add_pass(
                "producer",
                Box::new(ResourcePass::new("producer", &[], &["R"])),
                &["gate"],
            )
            .add_pass(
                "consumer",
                Box::new(ResourcePass::new("consumer", &["R"], &[])),
                &[],
            )
            .add_pass(
                "gate",
                Box::new(ResourcePass::new("gate", &[], &[])),
                &[],
            );

        let compiled = builder.compile().unwrap();
        assert_eq!(
            pass_names(&compiled),
            vec!["gate", "producer", "consumer"]
        );
    }

    #[test]
    fn write_after_read_waits_for_earlier_reader() {
        let mut builder = RenderGraphBuilder::new();
        // P 产出 R；S 依赖 P 并产出 T；A 读取 R 和 T；B 覆盖写 R。
        // B 必须等 A 读完，否则 A 会读到 B 的新值。
        builder
            .add_pass("P", Box::new(ResourcePass::new("P", &[], &["R"])), &[])
            .add_pass(
                "S",
                Box::new(ResourcePass::new("S", &[], &["T"])),
                &["P"],
            )
            .add_pass(
                "A",
                Box::new(ResourcePass::new("A", &["R", "T"], &[])),
                &[],
            )
            .add_pass("B", Box::new(ResourcePass::new("B", &[], &["R"])), &[]);

        let compiled = builder.compile().unwrap();
        assert_eq!(pass_names(&compiled), vec!["P", "S", "A", "B"]);
    }

    #[test]
    fn resource_write_after_write_is_ordered() {
        let mut builder = RenderGraphBuilder::new();
        // first_writer 因等待 gate 而不能立刻执行；second_writer 必须等它写完 R，
        // 否则会先于 first_writer 覆盖资源。
        builder
            .add_pass(
                "first_writer",
                Box::new(ResourcePass::new("first_writer", &[], &["R"])),
                &["gate"],
            )
            .add_pass(
                "second_writer",
                Box::new(ResourcePass::new("second_writer", &[], &["R"])),
                &[],
            )
            .add_pass(
                "gate",
                Box::new(ResourcePass::new("gate", &[], &[])),
                &[],
            );

        let compiled = builder.compile().unwrap();
        assert_eq!(
            pass_names(&compiled),
            vec!["gate", "first_writer", "second_writer"]
        );
    }

    #[test]
    fn read_modify_write_does_not_create_a_self_dependency() {
        let mut builder = RenderGraphBuilder::new();
        builder
            .add_pass(
                "update",
                Box::new(ResourcePass::new("update", &["R"], &["R"])),
                &["gate"],
            )
            .add_pass(
                "gate",
                Box::new(ResourcePass::new("gate", &[], &[])),
                &[],
            );

        let compiled = builder.compile().unwrap();
        assert_eq!(pass_names(&compiled), vec!["gate", "update"]);
    }

    #[test]
    fn duplicate_pass_name_is_rejected() {
        let mut builder = RenderGraphBuilder::new();
        builder
            .add_pass("same", Box::new(ResourcePass::new("same", &[], &[])), &[])
            .add_pass("same", Box::new(ResourcePass::new("same", &[], &[])), &[]);

        assert_eq!(
            builder.compile().unwrap_err(),
            GraphError::DuplicatePass {
                name: "same".to_string()
            }
        );
    }

    #[test]
    fn pass_culling_keeps_only_ancestors_of_graph_outputs() {
        let unused_desc = TransientTextureDesc::new_2d(
            4,
            4,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let mut builder = RenderGraphBuilder::new();
        builder
            .add_pass(
                "producer",
                Box::new(ResourcePass::new("producer", &[], &["needed"])),
                &[],
            )
            .add_pass(
                "consumer",
                Box::new(ResourcePass::new("consumer", &["needed"], &["final"])),
                &[],
            )
            .add_pass(
                "dead",
                Box::new(ResourcePass::new("dead", &[], &["discard"])),
                &[],
            )
            .add_transient_texture("discard", unused_desc)
            .set_outputs(&["final"]);

        let compiled = builder.compile().unwrap();
        assert_eq!(pass_names(&compiled), vec!["producer", "consumer"]);
        assert!(
            compiled.transient_plan.is_empty(),
            "被裁掉的 pass 用到的临时资源不应分配槽位"
        );
    }

    #[test]
    fn pass_culling_keeps_side_effecting_passes_and_their_inputs() {
        let mut builder = RenderGraphBuilder::new();
        builder
            .add_pass(
                "scene",
                Box::new(ResourcePass::new("scene", &[], &["scene"])),
                &[],
            )
            .add_pass(
                "main",
                Box::new(ResourcePass::new("main", &["scene"], &["color_target"])),
                &[],
            )
            .add_pass(
                "debug_scene",
                Box::new(ResourcePass::new("debug_scene", &[], &["debug_scene"])),
                &[],
            )
            .add_pass(
                "debug_draw",
                Box::new(
                    ResourcePass::new("debug_draw", &["debug_scene"], &[])
                        .side_effecting(),
                ),
                &[],
            )
            .add_pass(
                "dead",
                Box::new(ResourcePass::new("dead", &[], &["unused"])),
                &[],
            )
            .set_outputs(&["color_target"]);

        let compiled = builder.compile().unwrap();
        assert_eq!(
            pass_names(&compiled),
            vec!["scene", "debug_scene", "main", "debug_draw"]
        );
    }

    fn transient_texture_desc() -> TransientTextureDesc {
        TransientTextureDesc::new_2d(
            8,
            8,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        )
    }

    fn two_transient_chains(
        transient_names: (&str, &str),
        extra_deps: &[&str],
    ) -> RenderGraphBuilder<'static> {
        let (first, second) = transient_names;
        let mut builder = RenderGraphBuilder::new();
        builder
            .add_pass(
                "first_write",
                Box::new(ResourcePass::new("first_write", &[], &[first])),
                &[],
            )
            .add_pass(
                "first_read",
                Box::new(ResourcePass::new("first_read", &[first], &["first_result"])),
                &[],
            )
            .add_pass(
                "second_write",
                Box::new(ResourcePass::new("second_write", &[], &[second])),
                extra_deps,
            )
            .add_pass(
                "second_read",
                Box::new(ResourcePass::new("second_read", &[second], &["second_result"])),
                &[],
            )
            .add_pass(
                "final",
                Box::new(ResourcePass::new(
                    "final",
                    &["first_result", "second_result"],
                    &["final"],
                )),
                &[],
            )
            .set_outputs(&["final"]);
        builder
    }

    fn slot_of<'a>(
        group: &'a TexturePlanGroup,
        resource: &str,
    ) -> usize {
        group
            .assignments
            .iter()
            .find(|(id, _)| id.0.as_ref() == resource)
            .map(|(_, slot)| *slot)
            .unwrap_or_else(|| panic!("resource {resource} has no slot"))
    }

    #[test]
    fn non_overlapping_transients_share_one_slot() {
        let desc = transient_texture_desc();
        // second_write 显式等 first_read：两条链不重叠，可以复用同一槽位。
        let mut builder = two_transient_chains(("a", "b"), &["first_read"]);
        builder
            .add_transient_texture("a", desc.clone())
            .add_transient_texture("b", desc.clone())
            .add_transient_texture("orphan", desc.clone());

        let compiled = builder.compile().unwrap();
        assert_eq!(compiled.transient_plan.texture_groups.len(), 1);
        let group = &compiled.transient_plan.texture_groups[0];
        assert_eq!(group.desc, desc);
        assert_eq!(group.slot_count, 1);
        assert_eq!(slot_of(group, "a"), 0);
        assert_eq!(slot_of(group, "b"), 0);
        assert!(
            group.assignments.iter().all(|(id, _)| id.0.as_ref() != "orphan"),
            "没有被任何保留 pass 使用的临时资源不应进入计划"
        );
    }

    #[test]
    fn overlapping_transients_get_distinct_slots() {
        let desc = transient_texture_desc();
        // 没有显式串行约束：调度顺序会让 a、b 的存活区间重叠。
        let mut builder = two_transient_chains(("a", "b"), &[]);
        builder
            .add_transient_texture("a", desc.clone())
            .add_transient_texture("b", desc);

        let compiled = builder.compile().unwrap();
        let group = &compiled.transient_plan.texture_groups[0];
        assert_eq!(group.slot_count, 2);
        assert_ne!(slot_of(group, "a"), slot_of(group, "b"));
    }

    #[test]
    fn non_overlapping_transient_buffers_share_one_slot() {
        let desc = TransientBufferDesc {
            size: 64,
            usage: wgpu::BufferUsages::STORAGE,
        };
        let mut builder = two_transient_chains(("a", "b"), &["first_read"]);
        builder
            .add_transient_buffer("a", desc.clone())
            .add_transient_buffer("b", desc.clone());

        let compiled = builder.compile().unwrap();
        assert_eq!(compiled.transient_plan.buffer_groups.len(), 1);
        let group = &compiled.transient_plan.buffer_groups[0];
        assert_eq!(group.desc, desc);
        assert_eq!(group.slot_count, 1);
        let slot_of = |resource: &str| {
            group
                .assignments
                .iter()
                .find(|(id, _)| id.0.as_ref() == resource)
                .map(|(_, slot)| *slot)
                .unwrap()
        };
        assert_eq!(slot_of("a"), slot_of("b"));
    }

}
