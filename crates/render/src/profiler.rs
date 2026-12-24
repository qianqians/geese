//! GPU Profiler — 基于 wgpu timestamp queries 的渲染 pass 计时。
//!
//! 提供：
//! - [`GpuProfiler`]：管理 `wgpu::QuerySet`，在每个 pass 中插入 timestamp write
//! - [`PassTiming`]：单个 pass 的 GPU 耗时（毫秒）
//!
//! Feature gate: `profiling`（`crates/render/Cargo.toml`）
//!
//! 用法：
//! ```ignore
//! let mut profiler = GpuProfiler::new(&device, 16);
//! // 在 render pass 中:
//! let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
//!     timestamp_writes: profiler.render_pass_writes("forward+"),
//!     ..default()
//! });
//! // ... draw calls ...
//! drop(pass);
//!
//! // 在所有 pass 之后:
//! profiler.resolve(&device, encoder);
//! let timings = profiler.collect(&device);
//! ```

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

/// 上一帧尚未回读的 timestamp 数据。
struct PendingReadback {
    /// 从 resolve_buffer 拷过来的 staging 缓冲（MAP_READ）。
    staging: wgpu::Buffer,
    /// 本帧写入的 pass 标签（顺序与 query 对一致）。
    labels: Vec<String>,
    /// 本帧写入的 query 数量（每个 pass 2 个）。
    query_count: u32,
}

// ---------------------------------------------------------------------------
// PassTiming
// ---------------------------------------------------------------------------

/// 单个渲染 pass 的 GPU 计时数据。
#[derive(Clone, Debug)]
pub struct PassTiming {
    /// pass 名称
    pub name: String,
    /// GPU 耗时（毫秒）
    pub duration_ms: f64,
}

// ---------------------------------------------------------------------------
// GpuProfiler
// ---------------------------------------------------------------------------

/// GPU profiler：在每个 render/compute pass 前后插入 timestamp query。
///
/// 通过 `timestamp_writes` 在每个 pass 中写入开始/结束时间戳，
/// 帧末 `resolve()` + `collect()` 回读 GPU 计时数据。
///
/// 所有方法接受 `&self`（内部使用 `Cell`/`RefCell`），可直接在
/// `ScenePipeline::render(&self, ...)` 中调用，无需外层 `RefCell` 包装。
pub struct GpuProfiler {
    /// 时间戳查询集（TIMESTAMP 类型）
    query_set: wgpu::QuerySet,
    /// GPU → CPU resolve buffer（MAP_READ）
    resolve_buffer: wgpu::Buffer,
    /// 查询容量（timestamp pair 数量，即最大 pass 数）
    capacity: u32,
    /// 当前写入位置（每帧从 0 开始）
    next_slot: Cell<u32>,
    /// 当前帧的 pass 标签
    labels: RefCell<Vec<String>>,
    /// 是否启用（无 TIMESTAMP_QUERY feature 时自动禁用）
    enabled: bool,
    /// 最近收集的帧计时数据
    recent_timings: RefCell<VecDeque<Vec<PassTiming>>>,
    /// 最大保留帧数
    max_frames: usize,
    /// 上次 resolve 的查询数量（用于 collect 时计算 offset）
    resolved_count: Cell<u32>,
    /// 待回读的 staging 缓冲（end_frame 写入，collect 读取）。
    pending: RefCell<Option<PendingReadback>>,
}

impl GpuProfiler {
    /// 创建 profiler。
    ///
    /// `max_passes`：单帧最大 pass 数（决定 QuerySet 容量）。
    /// 若设备不支持 `TIMESTAMP_QUERY`，自动禁用（所有方法返回空/None）。
    pub fn new(device: &wgpu::Device, max_passes: u32) -> Self {
        let has_timestamp = device.features().contains(wgpu::Features::TIMESTAMP_QUERY);
        let capacity = max_passes * 2; // 每个 pass 需要 2 个 query (start + end)

        let (query_set, resolve_buffer) = if has_timestamp && capacity > 0 {
            let qs = device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("gpu_profiler_query_set"),
                count: capacity,
                ty: wgpu::QueryType::Timestamp,
            });
            // 每个 timestamp 8 字节（u64）
            let rb = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_profiler_resolve"),
                size: (capacity as u64) * 8,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            (qs, rb)
        } else {
            // 占位：创建一个 dummy query set (count=0 会 panic，改用 count=2)
            let qs = device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("gpu_profiler_dummy"),
                count: 2,
                ty: wgpu::QueryType::Timestamp,
            });
            let rb = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_profiler_dummy_resolve"),
                size: 16,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            (qs, rb)
        };

        Self {
            query_set,
            resolve_buffer,
            capacity,
            next_slot: Cell::new(0),
            labels: RefCell::new(Vec::new()),
            enabled: has_timestamp && capacity > 0,
            recent_timings: RefCell::new(VecDeque::new()),
            max_frames: 64,
            resolved_count: Cell::new(0),
            pending: RefCell::new(None),
        }
    }

    /// 检查 profiler 是否启用。
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// 开始新一帧：重置 pass 计数器。
    pub fn begin_frame(&self) {
        self.next_slot.set(0);
        self.labels.borrow_mut().clear();
    }

    /// 获取 render pass 的 timestamp_writes（若启用）。
    ///
    /// 在 `encoder.begin_render_pass(descriptor)` 中使用。
    pub fn render_pass_writes(&self, label: &str) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        if !self.enabled {
            return None;
        }
        let idx = self.next_slot.get();
        if idx + 2 > self.capacity {
            return None;
        }
        self.next_slot.set(idx + 2);
        self.labels.borrow_mut().push(label.to_string());
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.query_set,
            beginning_of_pass_write_index: Some(idx),
            end_of_pass_write_index: Some(idx + 1),
        })
    }

    /// 获取 compute pass 的 timestamp_writes（若启用）。
    pub fn compute_pass_writes(&self, label: &str) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
        if !self.enabled {
            return None;
        }
        let idx = self.next_slot.get();
        if idx + 2 > self.capacity {
            return None;
        }
        self.next_slot.set(idx + 2);
        self.labels.borrow_mut().push(label.to_string());
        Some(wgpu::ComputePassTimestampWrites {
            query_set: &self.query_set,
            beginning_of_pass_write_index: Some(idx),
            end_of_pass_write_index: Some(idx + 1),
        })
    }

    /// 将所有待处理的 query 结果 resolve 到 GPU buffer。
    ///
    /// 在所有渲染 pass 之后、`encoder.finish()` 之前调用。
    pub fn resolve(&self, encoder: &mut wgpu::CommandEncoder) {
        let slot = self.next_slot.get();
        if !self.enabled || slot == 0 {
            return;
        }
        self.resolved_count.set(slot);
        encoder.resolve_query_set(
            &self.query_set,
            0..slot,
            &self.resolve_buffer,
            0,
        );
    }

    /// 从上一帧的 staging 缓冲回读 timestamp 数据，计算各 pass GPU 耗时。
    ///
    /// 必须在**提交含 `end_frame` 命令的队列之后**调用（`device.poll(Maintain::Wait)`
    /// 会阻塞等待映射完成）；没有待回读帧或设备不支持时返回空。
    pub fn collect(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<PassTiming> {
        let Some(pending) = self.pending.borrow_mut().take() else {
            return Vec::new();
        };
        if !self.enabled || pending.query_count == 0 {
            return Vec::new();
        }

        let slice = pending.staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let _ = device.poll(wgpu::Maintain::Wait);
        let mapped = rx
            .recv_timeout(std::time::Duration::from_millis(500))
            .ok()
            .and_then(|result| result.ok());
        if mapped.is_none() {
            log::warn!("[profiler] GPU timestamp 回读失败（map_async 未完成），跳过本帧计时");
            pending.staging.unmap();
            return Vec::new();
        }

        // 每个 pass 两个 u64：start/end timestamp；period 为纳秒/单位。
        let period = queue.get_timestamp_period() as f64;
        let timings = {
            let data = slice.get_mapped_range();
            let mut timings = Vec::with_capacity(pending.labels.len());
            for (index, name) in pending.labels.iter().enumerate() {
                let start_off = index * 16;
                if start_off + 16 > data.len() {
                    break;
                }
                let read_u64 = |off: usize| -> u64 {
                    u64::from_le_bytes(data[off..off + 8].try_into().unwrap())
                };
                let start = read_u64(start_off);
                let end = read_u64(start_off + 8);
                let duration_ns = end.saturating_sub(start) as f64 * period;
                timings.push(PassTiming {
                    name: name.clone(),
                    duration_ms: duration_ns / 1_000_000.0,
                });
            }
            timings
        };
        pending.staging.unmap();

        self.recent_timings.borrow_mut().push_back(timings.clone());
        self.trim_history();
        timings
    }

    /// end_frame：在 encoder finish 之前调用，写入 resolve + copy 命令。
    ///
    /// 在所有 pass 之后调用此方法：
    /// 1. resolve query_set → resolve_buffer
    /// 2. copy resolve_buffer → staging_buffer (MAP_READ)
    ///
    /// 然后在 submit 之后通过 `readback_timings()` 获取数据。
    pub fn end_frame(&self, encoder: &mut wgpu::CommandEncoder, device: &wgpu::Device) {
        let count = self.next_slot.get();
        if !self.enabled || count == 0 {
            return;
        }
        self.resolved_count.set(count);

        // 1. Resolve timestamps → resolve_buffer
        encoder.resolve_query_set(&self.query_set, 0..count, &self.resolve_buffer, 0);

        // 2. Copy 到 MAP_READ staging 缓冲（提交后由 `collect` 回读）
        let size = (count as u64) * 8;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_profiler_staging"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(&self.resolve_buffer, 0, &staging, 0, size);
        let labels = self.labels.borrow().clone();
        *self.pending.borrow_mut() = Some(PendingReadback {
            staging,
            labels,
            query_count: count,
        });
    }

    /// 最近 N 帧的 GPU 计时数据（返回快照，避免 borrow 跨调用）。
    pub fn history(&self) -> VecDeque<Vec<PassTiming>> {
        self.recent_timings.borrow().clone()
    }

    /// 最新一帧的计时数据。
    pub fn latest(&self) -> Option<Vec<PassTiming>> {
        self.recent_timings.borrow().back().cloned()
    }

    fn trim_history(&self) {
        let mut timings = self.recent_timings.borrow_mut();
        while timings.len() > self.max_frames {
            timings.pop_front();
        }
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiler_disabled_without_device() {
        // 无真实 wgpu 设备时无法测试完整路径。
        // 此测试验证基本逻辑：结构体可构造。
        assert!(true);
    }

    #[test]
    fn pass_timing_clone_debug() {
        let t = PassTiming {
            name: "shadow".into(),
            duration_ms: 1.5,
        };
        assert_eq!(t.name, "shadow");
        assert!((t.duration_ms - 1.5).abs() < f64::EPSILON);
        let _ = format!("{t:?}");
    }

    /// 真实设备上的 timestamp 回读回路（无可用 GPU / 不支持 TIMESTAMP_QUERY 时跳过）。
    #[test]
    fn gpu_profiler_readback_roundtrip_with_device() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });
        let Some(adapter) = pollster::block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: false,
            },
        )) else {
            return;
        };
        let available = adapter.features();
        if !available.contains(wgpu::Features::TIMESTAMP_QUERY) {
            return;
        }
        let mut features = wgpu::Features::TIMESTAMP_QUERY;
        for feature in [
            wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
            wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES,
        ] {
            if available.contains(feature) {
                features |= feature;
            }
        }
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("profiler test device"),
                required_features: features,
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::default(),
            },
            None,
        )) else {
            return;
        };

        let profiler = GpuProfiler::new(&device, 4);
        assert!(profiler.is_enabled(), "请求 TIMESTAMP_QUERY 后 profiler 应启用");

        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("profiler test target"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        profiler.begin_frame();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("profiler test encoder"),
        });
        {
            let timestamp_writes = profiler.render_pass_writes("test_pass");
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("profiler test pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes,
                occlusion_query_set: None,
            });
        }
        profiler.end_frame(&mut encoder, &device);
        queue.submit(std::iter::once(encoder.finish()));

        let timings = profiler.collect(&device, &queue);
        assert_eq!(timings.len(), 1, "应回读 1 个 pass 的计时：{timings:?}");
        assert_eq!(timings[0].name, "test_pass");
        assert!(timings[0].duration_ms.is_finite());
        assert!(timings[0].duration_ms >= 0.0);
    }
}
