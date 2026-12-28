//! Render graph 临时资源的生命周期池。
//!
//! 图编译阶段根据 pass 的读写顺序，为每个临时资源计算存活区间
//! `[first_use, last_use]`，并把互不重叠、描述相同的资源分配到同一个物理槽位。
//! 池跨帧保留这些槽位对应的 wgpu 资源：
//! - 尺寸/格式不变时不再每帧创建纹理或 buffer；
//! - 同一帧内不重叠的两个逻辑资源可以共享同一份 GPU 资源；
//! - resize 等导致描述变化后，不再被图引用的旧槽位会被回收。
//!
//! wgpu 的公共 API 不提供显存别名，所以这里的复用是"复用整个
//! texture/buffer 对象"，不会把两份同时存活的资源放进同一块显存。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::graph::ResourceId;

/// 临时纹理的创建描述（可作为池的 key）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TransientTextureDesc {
    pub size: wgpu::Extent3d,
    pub mip_level_count: u32,
    pub sample_count: u32,
    pub dimension: wgpu::TextureDimension,
    pub format: wgpu::TextureFormat,
    pub usage: wgpu::TextureUsages,
    pub view_formats: Vec<wgpu::TextureFormat>,
}

impl TransientTextureDesc {
    /// 最常见的 2D、单采样、单 mip 临时纹理描述。
    pub fn new_2d(
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
    ) -> Self {
        Self {
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: Vec::new(),
        }
    }

    fn to_wgpu<'a>(&'a self, label: &'a str) -> wgpu::TextureDescriptor<'a> {
        wgpu::TextureDescriptor {
            label: Some(label),
            size: self.size,
            mip_level_count: self.mip_level_count,
            sample_count: self.sample_count,
            dimension: self.dimension,
            format: self.format,
            usage: self.usage,
            view_formats: &self.view_formats,
        }
    }
}

/// 临时 buffer 的创建描述（可作为池的 key）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TransientBufferDesc {
    pub size: u64,
    pub usage: wgpu::BufferUsages,
}

struct PooledTexture {
    #[allow(dead_code)] // 持有所有权；view 由它创建
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

struct PooledBuffer {
    buffer: wgpu::Buffer,
}

#[derive(Default)]
struct PoolInner {
    textures: HashMap<TransientTextureDesc, Vec<Arc<PooledTexture>>>,
    buffers: HashMap<TransientBufferDesc, Vec<Arc<PooledBuffer>>>,
}

/// 图编译产物：每个描述需要几个物理槽位，以及逻辑资源到槽位的映射。
#[derive(Clone, Debug, Default)]
pub(crate) struct TransientResourcePlan {
    pub texture_groups: Vec<TexturePlanGroup>,
    pub buffer_groups: Vec<BufferPlanGroup>,
}

impl TransientResourcePlan {
    pub fn is_empty(&self) -> bool {
        self.texture_groups.is_empty() && self.buffer_groups.is_empty()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TexturePlanGroup {
    pub desc: TransientTextureDesc,
    pub slot_count: usize,
    pub assignments: Vec<(ResourceId, usize)>,
}

#[derive(Clone, Debug)]
pub(crate) struct BufferPlanGroup {
    pub desc: TransientBufferDesc,
    pub slot_count: usize,
    pub assignments: Vec<(ResourceId, usize)>,
}

/// 跨帧保留临时资源的池。内部用 `Mutex` 允许 `ScenePipeline::render(&self, ...)` 使用。
pub struct TransientResourcePool {
    inner: Mutex<PoolInner>,
}

impl Default for TransientResourcePool {
    fn default() -> Self {
        Self::new()
    }
}

impl TransientResourcePool {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(PoolInner::default()),
        }
    }

    /// 按图的槽位计划取用本帧资源。
    ///
    /// 池会把结果包在 `Arc` 里返回，守卫只持有极短时间；资源本身在帧执行期间
    /// 不会被回收。线程安全由内部 `Mutex` 保证。
    pub(crate) fn acquire(
        &self,
        device: &wgpu::Device,
        plan: &TransientResourcePlan,
    ) -> FrameTransients {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // 描述已不再被图需要的整个分组直接丢弃（例如 resize 后旧尺寸的 G-Buffer）。
        inner
            .textures
            .retain(|desc, _| plan.texture_groups.iter().any(|group| &group.desc == desc));
        inner
            .buffers
            .retain(|desc, _| plan.buffer_groups.iter().any(|group| &group.desc == desc));

        let mut textures = HashMap::new();
        for group in &plan.texture_groups {
            let slots = inner.textures.entry(group.desc.clone()).or_default();
            while slots.len() < group.slot_count {
                let texture =
                    device.create_texture(&group.desc.to_wgpu("render graph transient texture"));
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                slots.push(Arc::new(PooledTexture { texture, view }));
            }
            slots.truncate(group.slot_count);
            for (resource, slot) in &group.assignments {
                let pooled = slots
                    .get(*slot)
                    .unwrap_or_else(|| panic!("transient texture slot {slot} out of range"));
                textures.insert(resource.0.as_ref().to_owned(), Arc::clone(pooled));
            }
        }

        let mut buffers = HashMap::new();
        for group in &plan.buffer_groups {
            let slots = inner.buffers.entry(group.desc.clone()).or_default();
            while slots.len() < group.slot_count {
                let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("render graph transient buffer"),
                    size: group.desc.size,
                    usage: group.desc.usage,
                    mapped_at_creation: false,
                });
                slots.push(Arc::new(PooledBuffer { buffer }));
            }
            slots.truncate(group.slot_count);
            for (resource, slot) in &group.assignments {
                let pooled = slots
                    .get(*slot)
                    .unwrap_or_else(|| panic!("transient buffer slot {slot} out of range"));
                buffers.insert(resource.0.as_ref().to_owned(), Arc::clone(pooled));
            }
        }

        FrameTransients { textures, buffers }
    }
}

/// 某一帧已解析的临时资源映射，由 [`CompiledGraph::execute`] 临时创建。
///
/// [`CompiledGraph::execute`]: crate::graph::CompiledGraph::execute
pub(crate) struct FrameTransients {
    textures: HashMap<String, Arc<PooledTexture>>,
    buffers: HashMap<String, Arc<PooledBuffer>>,
}

impl FrameTransients {
    pub fn texture_view(&self, name: &str) -> Option<&wgpu::TextureView> {
        self.textures.get(name).map(|pooled| &pooled.view)
    }

    pub fn buffer(&self, name: &str) -> Option<&wgpu::Buffer> {
        self.buffers.get(name).map(|pooled| &pooled.buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn try_device() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))?;
        pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("transient pool test device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::default(),
            },
            None,
        ))
        .ok()
    }

    #[test]
    fn pool_reuses_slots_within_a_frame_and_across_frames() {
        let Some((device, _queue)) = try_device() else {
            return;
        };
        let pool = TransientResourcePool::new();
        let texture_desc = TransientTextureDesc::new_2d(
            4,
            4,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let buffer_desc = TransientBufferDesc {
            size: 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        };
        let plan = TransientResourcePlan {
            texture_groups: vec![TexturePlanGroup {
                desc: texture_desc,
                slot_count: 1,
                assignments: vec![
                    (ResourceId::new("first"), 0),
                    (ResourceId::new("second"), 0),
                ],
            }],
            buffer_groups: vec![BufferPlanGroup {
                desc: buffer_desc,
                slot_count: 1,
                assignments: vec![
                    (ResourceId::new("first"), 0),
                    (ResourceId::new("second"), 0),
                ],
            }],
        };

        let first_frame = pool.acquire(&device, &plan);
        let view = first_frame.texture_view("first").unwrap() as *const _ as usize;
        let same_frame_view = first_frame.texture_view("second").unwrap() as *const _ as usize;
        let buffer = first_frame.buffer("first").unwrap() as *const _ as usize;
        let same_frame_buffer = first_frame.buffer("second").unwrap() as *const _ as usize;
        assert_eq!(view, same_frame_view, "非重叠槽位应共享同一纹理");
        assert_eq!(buffer, same_frame_buffer, "非重叠槽位应共享同一 buffer");
        drop(first_frame);

        let second_frame = pool.acquire(&device, &plan);
        assert_eq!(
            view,
            second_frame.texture_view("first").unwrap() as *const _ as usize,
            "下一帧应复用池中的物理纹理"
        );
        assert_eq!(
            buffer,
            second_frame.buffer("first").unwrap() as *const _ as usize,
            "下一帧应复用池中的物理 buffer"
        );
    }
}
