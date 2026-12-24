//! `geese-cook` — 资产烘焙工具（由 `geese cook` 拉起）。
//!
//! 用法：`geese-cook --workdir <工程根> [--force] [--check] [路径...]`
//!
//! 退出码：`0` 成功 / `1` 有失败或（`--check` 下）有过期条目 / `2` 参数错误。

use asset::cook::{cook_project, CookOptions, CookReport, CookStatus};

use std::path::{Path, PathBuf};

const USAGE: &str = "\
用法：geese-cook --workdir <工程根> [--force] [--check] [路径...]

烘焙工程 `assets/` 下的纹理（.png/.jpg/.jpeg）与模型（.gltf/.glb）到 `.geese/cooked/`，
并维护 `cook.manifest.json`（按内容哈希跳过未变资产）。

选项：
  --workdir <目录>  工程根（必填；由 `geese cook` 传入）
  --force           忽略清单与产物，全部重新烘焙
  --check           只检查是否有过期/缺失的产物，不写任何文件；有过期则退出码 1
  --help, -h        显示本用法

路径... 可选：只处理这些路径（相对工程根），例如 `assets/textures`；
       不改动的资产在清单中的记录保持不变。
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&args) {
        Ok(Parsed::Help) => {
            print!("{USAGE}");
        }
        Ok(Parsed::Run { workdir, options }) => {
            let code = match run(&workdir, &options) {
                Ok(code) => code,
                Err(message) => {
                    eprintln!("geese-cook: {message}");
                    1
                }
            };
            std::process::exit(code);
        }
        Err(message) => {
            eprintln!("{message}\n");
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    }
}

enum Parsed {
    Help,
    Run {
        workdir: PathBuf,
        options: CookOptions,
    },
}

fn parse_args(args: &[String]) -> Result<Parsed, String> {
    let mut workdir: Option<PathBuf> = None;
    let mut force = false;
    let mut check = false;
    let mut paths = Vec::new();

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(Parsed::Help),
            "--workdir" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "`--workdir` 缺少目录参数".to_string())?;
                workdir = Some(PathBuf::from(value));
            }
            "--force" | "-f" => force = true,
            "--check" => check = true,
            other if other.starts_with('-') => {
                return Err(format!(
                    "不认识的参数：{other}（可用：--workdir <目录>、--force、--check、[路径...]）"
                ));
            }
            other => paths.push(other.to_string()),
        }
    }

    let workdir = workdir.ok_or_else(|| "缺少必填参数 `--workdir <工程根>`".to_string())?;
    Ok(Parsed::Run {
        workdir,
        options: CookOptions {
            force,
            check,
            paths,
        },
    })
}

fn run(workdir: &Path, options: &CookOptions) -> Result<i32, String> {
    if !workdir.is_dir() {
        return Err(format!(
            "工作目录不存在或不是目录：{}（给 --workdir 传工程根）",
            workdir.display()
        ));
    }

    let report = cook_project(workdir, options)?;
    print_report(&report);

    if report.has_errors() {
        return Ok(1);
    }
    if options.check && report.is_stale() {
        return Ok(1);
    }
    Ok(0)
}

fn print_report(report: &CookReport) {
    for item in &report.items {
        match item.status {
            CookStatus::Cooked => {
                println!("烘焙 {} -> {}", item.source, item.outputs.join(", "));
            }
            CookStatus::UpToDate => println!("未变 {}（跳过）", item.source),
            CookStatus::NeedsCook => println!("需要重做 {}（过期或缺少产物）", item.source),
            CookStatus::Failed => println!(
                "失败 {}：{}",
                item.source,
                item.message.as_deref().unwrap_or("未知错误")
            ),
        }
    }
    println!(
        "汇总：烘焙 {}，最新 {}，需要重做 {}，失败 {}",
        report.cooked(),
        report.up_to_date(),
        report.needs_cook(),
        report.failed()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn requires_workdir_and_parses_flags() {
        assert!(parse_args(&args(&[])).is_err());
        assert!(parse_args(&args(&["--workdir"])).is_err());
        assert!(parse_args(&args(&["--bogus"])).is_err());

        let Parsed::Run { workdir, options } =
            parse_args(&args(&["--workdir", "proj", "--force", "--check", "assets/textures"])).unwrap()
        else {
            panic!("expected run");
        };
        assert_eq!(workdir, PathBuf::from("proj"));
        assert!(options.force);
        assert!(options.check);
        assert_eq!(options.paths, vec!["assets/textures".to_string()]);
    }

    #[test]
    fn help_is_recognized() {
        assert!(matches!(parse_args(&args(&["--help"])).unwrap(), Parsed::Help));
        assert!(matches!(parse_args(&args(&["-h"])).unwrap(), Parsed::Help));
    }

    #[test]
    fn missing_workdir_dir_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope");
        let err = run(&missing, &CookOptions::default()).unwrap_err();
        assert!(err.contains("工作目录不存在"), "{err}");
    }
}
