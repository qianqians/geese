//! 逻辑线程 ↔ 渲染线程共享的渲染路径状态。
//!
//! Python 通过 `IForwardPlus` / `IDeferredPlus` 的 `activate()` 写入请求；
//! 渲染线程在下一帧边界重建 `WgpuSceneRenderer` 并更新 `active`。
//! 状态对象由 `py_engine` 提供，`game_runtime` 只负责在 render thread 执行切换。

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use engine_api::{EngineResult, IRenderPathRuntime, RenderPathKind};

fn encode(path: RenderPathKind) -> u8 {
    match path {
        RenderPathKind::ForwardPlus => 0,
        RenderPathKind::DeferredPlus => 1,
    }
}

fn decode(value: u8) -> RenderPathKind {
    match value {
        1 => RenderPathKind::DeferredPlus,
        _ => RenderPathKind::ForwardPlus,
    }
}

/// 渲染线程写 active、逻辑线程读 active / 写 requested。
pub struct RenderPathState {
    active: AtomicU8,
    requested: Mutex<Option<RenderPathKind>>,
}

impl RenderPathState {
    pub fn new(active: RenderPathKind) -> Self {
        Self {
            active: AtomicU8::new(encode(active)),
            requested: Mutex::new(None),
        }
    }

    /// 渲染线程每帧开始时取走待切换请求。
    pub fn take_requested(&self) -> Option<RenderPathKind> {
        self.requested
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// 渲染线程确认新渲染器创建完成后写回。
    pub fn set_active(&self, path: RenderPathKind) {
        self.active.store(encode(path), Ordering::Release);
    }
}

impl IRenderPathRuntime for RenderPathState {
    fn active_path(&self) -> RenderPathKind {
        decode(self.active.load(Ordering::Acquire))
    }

    fn request_path(&self, path: RenderPathKind) -> EngineResult<()> {
        *self
            .requested
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_is_taken_once_and_active_is_updated_explicitly() {
        let state = RenderPathState::new(RenderPathKind::ForwardPlus);
        assert_eq!(state.active_path(), RenderPathKind::ForwardPlus);
        assert_eq!(state.take_requested(), None);

        state.request_path(RenderPathKind::DeferredPlus).unwrap();
        assert_eq!(state.active_path(), RenderPathKind::ForwardPlus);
        assert_eq!(state.take_requested(), Some(RenderPathKind::DeferredPlus));
        assert_eq!(state.take_requested(), None);

        state.set_active(RenderPathKind::DeferredPlus);
        assert_eq!(state.active_path(), RenderPathKind::DeferredPlus);
    }
}
