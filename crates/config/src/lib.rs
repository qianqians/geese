//! 引擎配置系统。
//!
//! 提供两种加载路径：
//! - 旧版 JSON 路径：`load_data_from_file()` / `load_cfg_from_data()`（保留兼容）
//! - 新版 TOML 路径：`EngineConfig::load_toml()` / `EngineConfig::load_toml_from_str()`

pub mod engine_config;
pub mod import_settings;

pub use engine_config::{
    AudioConfig, ConfigError, ConfigRenderingPath, EditorConfig, EngineConfig, LogConfig,
    MountDef, PhysicsConfig, RenderConfig, VfsConfig,
};

use serde::Deserialize;
use std::fs;
use std::io;

pub fn load_data_from_file(cfg_file: String) -> Result<String, io::Error> {
    let data = fs::read_to_string(cfg_file)?;
    Ok(data)
}

pub fn load_cfg_from_data<'a, C: Deserialize<'a>>(data: &'a str) -> Result<C, io::Error> {
    let cfg: C = serde_json::from_str::<C>(data)?;
    Ok(cfg)
}