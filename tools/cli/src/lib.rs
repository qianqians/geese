//! `geese` CLI 的库入口：把子命令实现暴露成模块，`main.rs` 只做参数分发，
//! 同时让测试可以直接调用这些模块（而不用起二进制）。

pub mod binaries;
pub mod build;
pub mod config_cmd;
pub mod cli;
pub mod daemon;
pub mod dev;
pub mod animgraph;
pub mod assets;
pub mod logview;
pub mod script;
pub mod jsonedit;
pub mod project;
pub mod validate;
