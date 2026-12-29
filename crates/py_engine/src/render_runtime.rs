//! 渲染线程与逻辑线程共享的渲染配置/统计状态。
//!
//! Python 侧通过 `IRender` 修改后处理/阴影/Pass/分辨率请求；渲染线程读取这些
//! 设置并回写当前分辨率、RenderStats 和 GPU pass 计时。

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use engine_api::{
    EngineError, EngineResult, PostProcessSettings, RenderPassTiming, RenderStatsSnapshot,
    ShadowSettings,
};

struct RuntimeSettings {
    post: PostProcessSettings,
    shadow: ShadowSettings,
}

fn sanitize_post(mut settings: PostProcessSettings) -> PostProcessSettings {
    settings.exposure = settings.exposure.max(0.0);
    settings.bloom_threshold = settings.bloom_threshold.max(0.0);
    settings.bloom_intensity = settings.bloom_intensity.max(0.0);
    settings
}

fn sanitize_shadow(mut settings: ShadowSettings) -> ShadowSettings {
    settings.cascades = settings.cascades.clamp(1, 4);
    settings.atlas_resolution = settings.atlas_resolution.max(1);
    settings.distance = settings.distance.max(1e-3);
    settings.lambda = settings.lambda.clamp(0.0, 1.0);
    settings.pcf_radius = settings.pcf_radius.max(0.0);
    settings.depth_bias = settings.depth_bias.max(0.0);
    settings
}

pub struct RenderRuntimeState {
    settings: Mutex<RuntimeSettings>,
    resolution: Mutex<[u32; 2]>,
    requested_resolution: Mutex<Option<[u32; 2]>>,
    stats: Mutex<Option<RenderStatsSnapshot>>,
    timings: Mutex<Vec<RenderPassTiming>>,
    timings_enabled: AtomicBool,
}

impl RenderRuntimeState {
    pub fn new(resolution: [u32; 2]) -> Self {
        let resolution = [resolution[0].max(1), resolution[1].max(1)];
        Self {
            settings: Mutex::new(RuntimeSettings {
                post: PostProcessSettings::default(),
                shadow: ShadowSettings::default(),
            }),
            resolution: Mutex::new(resolution),
            requested_resolution: Mutex::new(None),
            stats: Mutex::new(None),
            timings: Mutex::new(Vec::new()),
            timings_enabled: AtomicBool::new(false),
        }
    }

    pub fn post_process_settings(&self) -> PostProcessSettings {
        self.settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .post
    }

    pub fn set_post_process_settings(&self, settings: PostProcessSettings) {
        self.settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .post = sanitize_post(settings);
    }

    pub fn shadow_settings(&self) -> ShadowSettings {
        self.settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .shadow
    }

    pub fn set_shadow_settings(&self, settings: ShadowSettings) {
        self.settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .shadow = sanitize_shadow(settings);
    }

    pub fn resolution(&self) -> [u32; 2] {
        *self
            .resolution
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn request_resolution(&self, width: u32, height: u32) -> EngineResult<()> {
        if width == 0 || height == 0 {
            return Err(EngineError::invalid(
                "render resolution must be greater than zero",
            ));
        }
        *self
            .requested_resolution
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some([width, height]);
        Ok(())
    }

    pub fn take_requested_resolution(&self) -> Option<[u32; 2]> {
        self.requested_resolution
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    pub fn publish_resolution(&self, width: u32, height: u32) {
        *self
            .resolution
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = [width, height];
    }

    pub fn publish_stats(&self, stats: RenderStatsSnapshot) {
        *self
            .stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(stats);
    }

    pub fn stats(&self) -> Option<RenderStatsSnapshot> {
        *self
            .stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn publish_timings(&self, timings: Vec<RenderPassTiming>) {
        *self
            .timings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = timings;
    }

    pub fn timings(&self) -> Vec<RenderPassTiming> {
        self.timings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_pass_timing_enabled(&self, enabled: bool) {
        self.timings_enabled.store(enabled, Ordering::Release);
    }

    pub fn pass_timing_enabled(&self) -> bool {
        self.timings_enabled.load(Ordering::Acquire)
    }
}
