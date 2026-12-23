//! 命令行解析：`geese <子命令> [...]` → [`Command`]。
//!
//! 纯逻辑，不碰文件系统与进程，便于单测。

/// 可用的编辑器工具。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Editor {
    Scene,
    Material,
    Animation,
}

impl Editor {
    /// 生成的二进制文件名（不含平台后缀）。
    pub fn binary(self) -> &'static str {
        match self {
            Editor::Scene => "scene",
            Editor::Material => "material-editor",
            Editor::Animation => "animation-preview",
        }
    }

    /// 在 `tools/edit/` 下的目录名。
    pub fn dir(self) -> &'static str {
        match self {
            Editor::Scene => "scene",
            Editor::Material => "material",
            Editor::Animation => "animation",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Editor::Scene => "场景编辑器",
            Editor::Material => "材质编辑器",
            Editor::Animation => "动画预览",
        }
    }
}

/// `build` 可以构建的目标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildTarget {
    /// 引擎运行时 `geese_game`（Python 工程则为工程自己的 Cargo 入口）。
    Game,
    /// 三个编辑器工具：scene / material-editor / animation-preview。
    Editors,
}

/// `build` 命令的参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildOptions {
    /// `--release`；缺省 debug。
    pub release: bool,
    /// 要构建的目标（至少一个）。
    pub targets: Vec<BuildTarget>,
}

/// 一条待执行的命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// `create proj`
    CreateProj,
    /// `scene` / `material` / `animation`
    OpenEditor(Editor),
    /// `run`
    Run,
    /// `reload`
    Reload,
    /// `build [--release] [game|editors|all]`
    Build(BuildOptions),
    /// `build --help`
    BuildHelp,
    /// `ai [参数...]`
    Ai(Vec<String>),
    /// `validate [--json] [路径]`
    Validate { json: bool, path: Option<String> },
    /// 无参数 / `help` / `--help` / `-h`
    Help,
}

pub const USAGE: &str = "\
用法：geese <子命令>

子命令：
  create proj   在当前目录创建一个最小工程（已存在工程或目录非空都会拒绝）
  scene         打开场景编辑器（工程根作为工作目录）
  material      打开材质编辑器
  animation     打开动画预览
  run           拉起调试窗口：有 Python 游戏就跑游戏，否则预览工程场景（前台，Ctrl+C 结束）
  reload        重启当前调试窗口（读 `.geese/dev.json` 记下的进程）
  build         构建工程需要的运行时/编辑器（`geese build [--release] [game|editors|all]`，见 `geese build --help`）
  ai [参数...]  在工程根下启动内置 AI Agent（无参进入交互式 TUI，带参数原样透传）
  validate [--json] [路径]  静态校验场景/材质文件（JSON 语法、字段与引用）；省略路径校验全部
  daemon [start|stop|status]  本工程的后台开发守护进程
  help          显示本用法

环境变量：
  GEESE_BIN_DIR  先到这个目录找编辑器/运行时/Agent 二进制
";

/// `build` 子命令的用法（`geese build --help`）。
pub const BUILD_USAGE: &str = "\
用法：geese build [选项] [目标...]

目标（缺省 game）：
  game      构建引擎运行时 geese_game；Python 游戏工程改为构建工程自己的 Cargo 入口
  editors   构建三个编辑器工具：scene / material-editor / animation-preview
  all       game + editors

选项：
  --release  release 构建（默认 debug）
  help       显示本用法

每个目标在各自 crate 目录里运行 `cargo build`，因此 `tools/.cargo/config.toml` 的静态 CRT
等按目录查找的配置照常生效。`geese run` / 编辑器本身不会自动构建，先跑 `geese build`。
";

/// 解析失败：`message` 面向用户，调用方补上用法并以参数错误（码 2）退出。
pub fn parse(args: &[String]) -> Result<Command, String> {
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(Command::Help);
    };

    let rest = &args[1..];
    let reject_extra = |name: &str| -> Result<(), String> {
        if rest.is_empty() {
            Ok(())
        } else {
            Err(format!("`{name}` 不接受参数：{}", rest.join(" ")))
        }
    };

    match first {
        "help" | "--help" | "-h" => Ok(Command::Help),
        "create" => match rest.first().map(String::as_str) {
            Some("proj") => {
                let tail = &rest[1..];
                if tail.is_empty() {
                    Ok(Command::CreateProj)
                } else {
                    Err(format!("`create proj` 不接受参数：{}", tail.join(" ")))
                }
            }
            Some(other) => Err(format!("未知的 create 子命令：{other}（只有 `proj`）")),
            None => Err("`create` 需要子命令：`create proj`".to_string()),
        },
        "scene" => reject_extra("scene").map(|()| Command::OpenEditor(Editor::Scene)),
        "material" => reject_extra("material").map(|()| Command::OpenEditor(Editor::Material)),
        "animation" => reject_extra("animation").map(|()| Command::OpenEditor(Editor::Animation)),
        "run" => {
            if let Some(extra) = rest.first() {
                Err(format!(
                    "`run` 不接受参数：{extra}（`run` 直接按工程配置启动，不再区分 scene）"
                ))
            } else {
                Ok(Command::Run)
            }
        }
        "reload" => reject_extra("reload").map(|()| Command::Reload),
        "build" => {
            if rest
                .iter()
                .any(|arg| matches!(arg.as_str(), "help" | "--help" | "-h"))
            {
                return Ok(Command::BuildHelp);
            }
            parse_build(rest)
        }
        "ai" => Ok(Command::Ai(rest.to_vec())),
        "validate" => parse_validate(rest),
        other => Err(format!("未知子命令：{other}")),
    }
}

/// 解析 `validate` 的参数：`[--json] [路径]`。
fn parse_validate(rest: &[String]) -> Result<Command, String> {
    let mut json = false;
    let mut path: Option<String> = None;
    for arg in rest {
        if arg == "--json" {
            json = true;
        } else if arg.starts_with('-') {
            return Err(format!("`validate` 不认识参数：{arg}（可用：--json、[路径]）"));
        } else if path.is_none() {
            path = Some(arg.clone());
        } else {
            return Err(format!("`validate` 只接受一个路径参数：{arg}"));
        }
    }
    Ok(Command::Validate { json, path })
}

/// 解析 `build` 的参数：`[--release] [game|editors|all]...`，缺省构建 `game`。
fn parse_build(rest: &[String]) -> Result<Command, String> {
    let mut release = false;
    let mut targets: Vec<BuildTarget> = Vec::new();
    let mut add = |target: BuildTarget| {
        if !targets.contains(&target) {
            targets.push(target);
        }
    };

    for arg in rest {
        match arg.as_str() {
            "--release" => release = true,
            "game" => add(BuildTarget::Game),
            "editors" => add(BuildTarget::Editors),
            "all" => {
                add(BuildTarget::Game);
                add(BuildTarget::Editors);
            }
            other => {
                return Err(format!(
                    "`build` 不认识参数：{other}（可用目标：game / editors / all；选项：--release）"
                ));
            }
        }
    }
    if targets.is_empty() {
        targets.push(BuildTarget::Game);
    }
    Ok(Command::Build(BuildOptions { release, targets }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn empty_and_help_forms_print_usage() {
        assert_eq!(parse(&[]).unwrap(), Command::Help);
        assert_eq!(parse(&args(&["help"])).unwrap(), Command::Help);
        assert_eq!(parse(&args(&["--help"])).unwrap(), Command::Help);
        assert_eq!(parse(&args(&["-h"])).unwrap(), Command::Help);
    }

    #[test]
    fn create_proj_is_two_words() {
        assert_eq!(parse(&args(&["create", "proj"])).unwrap(), Command::CreateProj);
        assert!(parse(&args(&["create"])).is_err(), "缺子命令要报错");
        assert!(parse(&args(&["create", "game"])).is_err());
        assert!(parse(&args(&["create", "proj", "x"])).is_err(), "多余参数要报错");
    }

    #[test]
    fn editors_map_to_their_binaries() {
        assert_eq!(
            parse(&args(&["scene"])).unwrap(),
            Command::OpenEditor(Editor::Scene)
        );
        assert_eq!(Editor::Material.binary(), "material-editor");
        assert_eq!(Editor::Animation.dir(), "animation");
    }

    #[test]
    fn run_takes_no_arguments() {
        assert_eq!(parse(&args(&["run"])).unwrap(), Command::Run);
        let err = parse(&args(&["run", "scene"])).unwrap_err();
        assert!(err.contains("不接受参数"), "提示要说清 run 不再收 scene：{err}");
    }

    #[test]
    fn unknown_subcommand_is_an_error() {
        assert!(parse(&args(&["bogus"])).is_err());
        assert!(parse(&args(&["scene", "x.scene.json"])).is_err(), "编辑器不收文件参数");
    }

    #[test]
    fn validate_accepts_json_and_single_path() {
        assert_eq!(
            parse(&args(&["validate"])).unwrap(),
            Command::Validate {
                json: false,
                path: None,
            }
        );
        assert_eq!(
            parse(&args(&["validate", "--json", "assets/scenes/a.scene.json"])).unwrap(),
            Command::Validate {
                json: true,
                path: Some("assets/scenes/a.scene.json".to_string()),
            }
        );
        assert!(parse(&args(&["validate", "--bogus"])).is_err());
        assert!(parse(&args(&["validate", "a", "b"])).is_err());
    }

    #[test]
    fn build_defaults_to_game_debug() {
        assert_eq!(
            parse(&args(&["build"])).unwrap(),
            Command::Build(BuildOptions {
                release: false,
                targets: vec![BuildTarget::Game],
            })
        );
    }

    #[test]
    fn build_accepts_targets_and_release() {
        assert_eq!(
            parse(&args(&["build", "--release", "editors"])).unwrap(),
            Command::Build(BuildOptions {
                release: true,
                targets: vec![BuildTarget::Editors],
            })
        );
        assert_eq!(
            parse(&args(&["build", "all", "game"])).unwrap(),
            Command::Build(BuildOptions {
                release: false,
                targets: vec![BuildTarget::Game, BuildTarget::Editors],
            }),
            "all 展开为 game + editors，重复目标只出现一次"
        );
        assert_eq!(
            parse(&args(&["build", "game", "editors"])).unwrap(),
            Command::Build(BuildOptions {
                release: false,
                targets: vec![BuildTarget::Game, BuildTarget::Editors],
            })
        );
    }

    #[test]
    fn build_rejects_unknown_arguments_and_has_help() {
        let err = parse(&args(&["build", "--watch"])).unwrap_err();
        assert!(err.contains("--watch"), "{err}");
        assert_eq!(parse(&args(&["build", "--help"])).unwrap(), Command::BuildHelp);
        assert_eq!(parse(&args(&["build", "help"])).unwrap(), Command::BuildHelp);
    }

    #[test]
    fn ai_accepts_empty_or_forwarded_arguments() {
        assert_eq!(parse(&args(&["ai"])).unwrap(), Command::Ai(vec![]));
        assert_eq!(
            parse(&args(&["ai", "-p", "加个旋转方块"])).unwrap(),
            Command::Ai(args(&["-p", "加个旋转方块"]))
        );
    }
}
