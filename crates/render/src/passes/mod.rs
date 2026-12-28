//! Forward+ / Deferred+ 渲染管线的 RenderPassNode 实现。
//!
//! 将各阶段拆分为独立的图节点，由 render graph 声明式编排执行。

mod cluster_culling_node;
mod deferred_geometry_node;
mod deferred_lighting_node;
mod forward_node;
mod shadow_node;

pub use cluster_culling_node::ClusterCullingNode;
pub use deferred_geometry_node::DeferredGeometryNode;
pub use deferred_lighting_node::DeferredLightingNode;
pub use forward_node::ForwardRenderNode;
pub use shadow_node::ShadowPassNode;
