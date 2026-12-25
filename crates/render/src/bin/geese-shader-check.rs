//! `geese-shader-check` — 离线校验全部 WESL 根 × 变体（由 `geese shader check` 拉起）。
//!
//! 用法：`geese-shader-check [--workdir <工程根>]`
//! 退出码：`0` 全部通过 / `1` 存在失败 / `2` 参数错误。

use std::path::PathBuf;
use std::time::Instant;

use render::shader::check_all_shaders;

const USAGE: &str = "\
用法：geese-shader-check [--workdir <工程根>]

对所有 WESL 着色器根 × 使用的变体（base/instanced/skin/shadow）做：
  1) WESL 模块链接 → WGSL
  2) naga WGSL 解析
  3) naga 校验

选项：
  --workdir <目录>  工程根（存在 assets/shaders/ 时用磁盘源，否则用内嵌源）
  --help, -h        显示本用法
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut workdir: Option<PathBuf> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print!("{USAGE}");
                return;
            }
            "--workdir" => {
                let Some(value) = iter.next() else {
                    eprintln!("`--workdir` 缺少目录参数\n\n{USAGE}");
                    std::process::exit(2);
                };
                workdir = Some(PathBuf::from(value));
            }
            other => {
                eprintln!("不认识的参数：{other}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    let started = Instant::now();
    let report = check_all_shaders(workdir.as_deref());
    println!(
        "着色器校验：源={}，根 {} 个，变体 {} 个，检查 {} 项，通过 {}，失败 {}，耗时 {} ms",
        report.source,
        report.roots,
        report.variants,
        report.checks,
        report.passed,
        report.failures.len(),
        report.elapsed_ms
    );
    for failure in &report.failures {
        println!(
            "失败 {}（{}，{}）：{}",
            failure.root, failure.variant, failure.stage, failure.message
        );
    }
    let _ = started;
    if report.failures.is_empty() {
        std::process::exit(0);
    } else {
        std::process::exit(1);
    }
}
