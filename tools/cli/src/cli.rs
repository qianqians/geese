//! 命令行解析：`geese <子命令> [...]` → [`Command`]。
//!
//! 纯逻辑，不碰文件系统与进程，便于单测。

use std::path::PathBuf;

/// `daemon` 子命令的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonAction {
    Start,
    Stop,
    Status,
}

/// 可用的编辑器工具。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Editor {
    Scene,
    Material,
    Animation,
    Prefab,
}

impl Editor {
    /// 生成的二进制文件名（不含平台后缀）。
    pub fn binary(self) -> &'static str {
        match self {
            Editor::Scene => "scene",
            Editor::Material => "material-editor",
            Editor::Animation => "animation-preview",
            Editor::Prefab => "prefab-editor",
        }
    }

    /// 在 `tools/edit/` 下的目录名。
    pub fn dir(self) -> &'static str {
        match self {
            Editor::Scene => "scene",
            Editor::Material => "material",
            Editor::Animation => "animation",
            Editor::Prefab => "prefab",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Editor::Scene => "场景编辑器",
            Editor::Material => "材质编辑器",
            Editor::Animation => "动画预览",
            Editor::Prefab => "Prefab 编辑器",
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
    /// 资产烘焙工具 `geese-cook`（`crates/asset`，`cooking` feature）。
    Cook,
    /// 着色器离线校验工具 `geese-shader-check`（`crates/render`）。
    Shaders,
}

/// `build` 命令的参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildOptions {
    /// `--release`；缺省 debug。
    pub release: bool,
    /// 要构建的目标（至少一个）。
    pub targets: Vec<BuildTarget>,
}

/// `set` 命令的参数：`set <文件> <json路径> <值> [--dry-run]`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetOptions {
    pub file: String,
    pub path: String,
    pub value: String,
    pub dry_run: bool,
}

/// `format` 命令的参数：`format [--check] [路径...]`。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct FormatOptions {
    pub check: bool,
    pub paths: Vec<String>,
}

/// `inspect` 命令的参数：`inspect <文件>`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectOptions {
    pub file: String,
}

/// `assets` 命令的参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetsOptions {
    pub json: bool,
    /// 只列这个类型（model/texture/material/scene/prefab/animation/anim_graph/ui/script/audio/shader/font/other）。
    pub kind: Option<String>,
}

/// `find` 命令的参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindOptions {
    pub pattern: String,
    pub json: bool,
    pub kind: Option<String>,
}

/// `config get [key]` 的参数。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ConfigGetOptions {
    /// 点分 TOML 路径；省略输出整个 `config/project.toml`。
    pub key: Option<String>,
}

/// `config set <key> <value>` 的参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigSetOptions {
    pub key: String,
    pub value: String,
}

/// `script schema` 命令的参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptSchemaOptions {
    /// 目标 `.py` 脚本路径（相对工程根或绝对路径）。
    pub file: String,
    /// 只导出这个 behavior 类；缺省导出文件内全部 behavior 类。
    pub class: Option<String>,
}

/// `log` 命令的参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogOptions {
    /// `--follow` / `-f`：跟随文件新增行。
    pub follow: bool,
    /// `--json`：输出原始 JSON 行。
    pub json: bool,
    /// `--level <trace|debug|info|warn|error>`，缺省 info。
    pub level: String,
}

impl Default for LogOptions {
    fn default() -> Self {
        Self {
            follow: false,
            json: false,
            level: "info".to_string(),
        }
    }
}

/// `cook` 命令的参数。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CookOptions {
    /// 忽略清单与产物，全部重新烘焙。
    pub force: bool,
    /// 只检查、不写盘；有过期条目退出码非零。
    pub check: bool,
    /// 可选路径过滤（相对工程根）；空 = 全部。
    pub paths: Vec<String>,
}

/// 一条待执行的命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// `create proj`
    CreateProj,
    /// `scene` / `material` / `animation`
    OpenEditor(Editor),
    /// `run [--watch]`
    Run { watch: bool },
    /// `reload`
    Reload,
    /// `build [--release] [game|editors|cook|all]`
    Build(BuildOptions),
    /// `build --help`
    BuildHelp,
    /// `cook [--force] [--check] [路径...]`
    Cook(CookOptions),
    /// `cook --help`
    CookHelp,
    /// `log [--follow] [--level 级别] [--json]`
    Log(LogOptions),
    /// `assets [--json] [--type 类型]`
    Assets(AssetsOptions),
    /// `find <关键词> [--json] [--type 类型]`
    Find(FindOptions),
    /// `assets --help` / `find --help`
    AssetsHelp,
    /// `config get [key]`
    ConfigGet(ConfigGetOptions),
    /// `config set <key> <value>`
    ConfigSet(ConfigSetOptions),
    /// `config --help`
    ConfigHelp,
    /// `script schema <py> [--class <类>]`
    ScriptSchema(ScriptSchemaOptions),
    /// `script --help` / `script schema --help`
    ScriptHelp,
    /// `anim-graph validate [--json] [路径...]`
    AnimGraphValidate { json: bool, paths: Vec<String> },
    /// `anim-graph --help`
    AnimGraphHelp,
    /// `shader check`：离线校验全部 WESL 着色器（链接 + naga 校验）
    ShaderCheck,
    /// `set <文件> <json路径> <值> [--dry-run]`
    Set(SetOptions),
    /// `format [--check] [路径...]`
    Format(FormatOptions),
    /// `inspect <文件>`
    Inspect(InspectOptions),
    /// `ai [参数...]`
    Ai(Vec<String>),
    /// `validate [--json] [路径]`
    Validate { json: bool, path: Option<String> },
    /// `daemon [start|stop|status]`
    Daemon(DaemonAction),
    /// 内部：`daemon serve --workdir <目录>`（由 `start` 拉起 / 手动调试）
    DaemonServe(PathBuf),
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
  prefab        打开 Prefab 编辑器（编辑 assets/prefabs/*.prefab.json）
  run [--watch] 拉起调试窗口：有 Python 游戏就跑游戏，否则预览工程场景（前台，Ctrl+C 结束；--watch 开启资产热重载）
  reload        重启当前调试窗口（读 `.geese/dev.json` 记下的进程）
  build         构建工程需要的运行时/编辑器/烘焙/校验工具（`geese build [--release] [game|editors|cook|shaders|all]`，见 `geese build --help`）
  cook [--force] [--check] [路径...]  烘焙资产到 .geese/cooked（内容哈希增量；--check 只检查不改盘）
  log [--follow] [--level 级别] [--json]  查看运行时结构化日志 .geese/log/latest.ndjson
  assets [--json] [--type 类型]  列出工程全部资产（类型/大小/引用/cooked 状态）
  find <关键词> [--json] [--type 类型]  按路径/文件名/类型/扩展名搜索资产
  config get [key]  读取 config/project.toml 全部或指定点分键
  config set <key> <value>  写入 config/project.toml（保留注释/键序，校验已知字段）
  script schema <py> [--class <类>]  反射 Python behavior 类的 props/类型，输出 JSON schema
  anim-graph validate [--json] [路径...]  校验动画图 .anim-graph.json（缺省扫 assets/anim_graphs）
  shader check  离线校验全部 WESL 着色器（链接 + naga 校验，CI 可调）
  set <文件> <json路径> <值> [--dry-run]  设置 JSON 字段（规范化写回，只写变化）
  format [--check] [路径...]  规范化工程 assets 下的 JSON（--check 只检查不改盘，有差异退出码 1）
  inspect <文件>  摘要查看场景/材质/UI JSON
  ai [参数...]  在工程根下启动内置 AI Agent（无参进入交互式 TUI，带参数原样透传）
  validate [--json] [路径]  静态校验场景/材质文件（JSON 语法、字段与引用）；省略路径校验全部
  daemon [start|stop|status]  本工程的后台开发守护进程
  help          显示本用法

环境变量：
  GEESE_BIN_DIR             先到这个目录找编辑器/运行时/Agent 二进制
  GEESE_SCRIPT_ON_ERROR     behavior 脚本错误策略：exit（缺省，记日志后非零退出）/ continue（记 traceback 日志后继续）
  GEESE_PYTHON              script schema 使用的 Python 解释器（缺省依次尝试 python、python3）
";

/// `build` 子命令的用法（`geese build --help`）。
pub const BUILD_USAGE: &str = "\
用法：geese build [选项] [目标...]

目标（缺省 game）：
  game      构建引擎运行时 geese_game；Python 游戏工程改为构建工程自己的 Cargo 入口
  editors   构建三个编辑器工具：scene / material-editor / animation-preview
  cook      构建资产烘焙工具 geese-cook（在 crates/asset 加 --features cooking）
  shaders   构建着色器校验工具 geese-shader-check（crates/render）
  all       game + editors + cook + shaders

选项：
  --release  release 构建（默认 debug）
  help       显示本用法

每个目标在各自 crate 目录里运行 `cargo build`，因此 `tools/.cargo/config.toml` 的静态 CRT
等按目录查找的配置照常生效。`geese run` / 编辑器 / `geese cook` 本身不会自动构建，先跑 `geese build`。
";

/// `assets` / `find` 子命令的用法（`geese assets --help` / `geese find --help`）。
pub const ASSETS_USAGE: &str = "\
用法：geese assets [--json] [--type 类型]
      geese find <关键词> [--json] [--type 类型]

只读列出工程全部资产（assets/** 与 scripts/**/*.py，排除 .meta 与 *.import.json）：
- 类型：model / texture / material / scene / prefab / animation / anim_graph /
        ui / script / audio / shader / font / other
- 引用：同时给出 dependencies（本资产引用的其它资产）与 referenced_by（谁引用它）；
        找不到目标的引用记入 missing_references
- cooked：仅纹理/模型，对照 .geese/cooked/cook.manifest.json 与源旁 .import.json 生效设置，
          输出 up_to_date / needs_cook / error

find 对同一份清单做大小写不敏感过滤（匹配相对路径/文件名/类型/扩展名）。

选项：
  --json         输出 { assets: [...] } 结构化清单
  --type <类型>  只保留指定类型
  --help         显示本用法
";

/// `anim-graph` 子命令的用法（`geese anim-graph --help`）。
/// `config` 子命令的用法（`geese config --help` / `geese config get --help`）。
pub const CONFIG_USAGE: &str = "\
用法：geese config get [key]
      geese config set <key> <value>

读写工程根 config/project.toml（点分 TOML 路径，如 project.name、camera.fov）：
  get           省略 key 输出整个文件；给 key 输出该值（字符串不带引号；标量/数组为 TOML 文本；表/数组表输出 TOML 片段）
  set           value 先按 TOML 字面量解析（bool/数字/引号字符串/数组/inline table），失败按裸字符串；
                缺失中间表自动创建；未知路径允许写入；已知字段非法时拒绝且不写盘；
                保留注释/键序，内容未变不写盘
  --help        显示本用法

退出码：成功 0，路径不存在/校验失败/参数错误 1 或 2。
";

pub const ANIM_GRAPH_USAGE: &str = "\
用法：geese anim-graph validate [--json] [路径...]

校验动画图文本真源 `.anim-graph.json`（schema 与运行时共用 avatar::AnimationGraphDoc）：
- 检查 version/name/initial_state、参数类型与默认值；
- 状态重名、speed、blend_tree（single / blend1d 参数与严格递增阈值）；
- 迁移的 from/to 状态存在、duration 非负、condition 参数存在且类型匹配；
- 从 initial_state 不可达的状态报 warning。

选项：
  --json      输出 { ok, checked_files, issues:[{file,level,message}] }
  路径...    文件或目录（相对工程根或绝对路径）；省略时扫描 assets/anim_graphs
  --help      显示本用法

退出码：0 全部通过；1 存在 error；2 参数错误。
";

/// `script` 子命令的用法（`geese script --help`）。
pub const SCRIPT_USAGE: &str = "\
用法：geese script schema <py> [--class <类>]

从 Python behavior 脚本反射 props schema（stdout 输出 JSON）：
- 扫描文件里所有继承 behavior 的类；
- props 来自 __init__ 的关键字参数、类类型注解与类默认值；
- type 归一化为 int / float / str / bool / list / dict / any，并保留 annotation 原文；
- default / required 供编辑器 Inspector 生成表单。

选项：
  --class <类>  只输出指定类；缺省输出全部 behavior 类
  --help        显示本用法

（反射在 `python -c` 子进程里执行，注入仅含 behavior/audio_play/audio_stop 的 geese shim；
  可用 GEESE_PYTHON 指定解释器，缺省依次尝试 python、python3。）
";

/// `cook` 子命令的用法（`geese cook --help`）。
pub const COOK_USAGE: &str = "\
用法：geese cook [选项] [路径...]

烘焙工程 assets/ 下的纹理（.png/.jpg/.jpeg）与模型（.gltf/.glb）到 .geese/cooked/，
并维护 cook.manifest.json（按内容哈希跳过未变资产）。

选项：
  --force   忽略清单与产物，全部重新烘焙
  --check   只检查是否有过期/缺失的产物，不写任何文件；有过期时退出码 1
  路径...   可选：只处理这些路径（相对工程根），例如 assets/textures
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
        "prefab" => reject_extra("prefab").map(|()| Command::OpenEditor(Editor::Prefab)),
        "run" => parse_run(rest),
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
        "cook" => {
            if rest
                .iter()
                .any(|arg| matches!(arg.as_str(), "help" | "--help" | "-h"))
            {
                return Ok(Command::CookHelp);
            }
            parse_cook(rest)
        }
        "log" => parse_log(rest),
        "assets" => parse_assets(rest),
        "find" => parse_find(rest),
        "config" => parse_config(rest),
        "script" => parse_script(rest),
        "anim-graph" => parse_anim_graph(rest),
        "set" => parse_set(rest),
        "format" => parse_format(rest),
        "inspect" => parse_inspect(rest),
        "shader" => match rest.first().map(String::as_str) {
            Some("check") => {
                if rest.len() > 1 {
                    Err(format!("`shader check` 不接受参数：{}", rest[1..].join(" ")))
                } else {
                    Ok(Command::ShaderCheck)
                }
            }
            Some(other) => Err(format!("未知的 shader 子命令：{other}（只有 `shader check`）")),
            None => Err("`shader` 需要子命令：`shader check`".to_string()),
        },
        "validate" => parse_validate(rest),
        "daemon" => parse_daemon(rest),
        other => Err(format!("未知子命令：{other}")),
    }
}

/// 解析 `daemon` 的参数：`[start|stop|status]`，或内部命令 `serve --workdir <目录>`。
fn parse_daemon(rest: &[String]) -> Result<Command, String> {
    let action = |name: &str, args: &[String], action: DaemonAction| -> Result<Command, String> {
        if args.is_empty() {
            Ok(Command::Daemon(action))
        } else {
            Err(format!("`daemon {name}` 不接受参数：{}", args.join(" ")))
        }
    };
    match rest.first().map(String::as_str) {
        None => Ok(Command::Daemon(DaemonAction::Start)),
        Some("start") => action("start", &rest[1..], DaemonAction::Start),
        Some("stop") => action("stop", &rest[1..], DaemonAction::Stop),
        Some("status") => action("status", &rest[1..], DaemonAction::Status),
        Some("serve") => {
            let tail = &rest[1..];
            if tail.len() == 2 && tail[0] == "--workdir" {
                Ok(Command::DaemonServe(PathBuf::from(&tail[1])))
            } else {
                Err("`daemon serve` 用法：geese daemon serve --workdir <工程根>".to_string())
            }
        }
        Some(other) => Err(format!(
            "未知的 daemon 子命令：{other}（可用：start / stop / status）"
        )),
    }
}

fn parse_type_flag(arg: &str, iter: &mut std::slice::Iter<'_, String>) -> Result<Option<String>, String> {
    if arg == "--type" {
        let Some(value) = iter.next() else {
            return Err("`--type` 缺少类型参数".to_string());
        };
        if value.starts_with('-') {
            return Err("`--type` 缺少类型参数".to_string());
        }
        Ok(Some(value.clone()))
    } else if let Some(value) = arg.strip_prefix("--type=") {
        if value.is_empty() {
            return Err("`--type=` 缺少类型".to_string());
        }
        Ok(Some(value.to_string()))
    } else {
        Ok(None)
    }
}

/// 解析 `assets` 的参数：`[--json] [--type 类型]`。
fn parse_assets(rest: &[String]) -> Result<Command, String> {
    if rest
        .iter()
        .any(|arg| matches!(arg.as_str(), "help" | "--help" | "-h"))
    {
        return Ok(Command::AssetsHelp);
    }
    let mut options = AssetsOptions {
        json: false,
        kind: None,
    };
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        if arg == "--json" {
            options.json = true;
        } else if let Some(kind) = parse_type_flag(arg, &mut iter)? {
            options.kind = Some(kind);
        } else if arg.starts_with('-') {
            return Err(format!(
                "`assets` 不认识参数：{arg}（可用：--json、--type <类型>）"
            ));
        } else {
            return Err(format!("`assets` 不接受位置参数：{arg}（搜索请用 `geese find <关键词>`）"));
        }
    }
    Ok(Command::Assets(options))
}

/// 解析 `find` 的参数：`<关键词> [--json] [--type 类型]`。
fn parse_find(rest: &[String]) -> Result<Command, String> {
    if rest
        .iter()
        .any(|arg| matches!(arg.as_str(), "help" | "--help" | "-h"))
    {
        return Ok(Command::AssetsHelp);
    }
    let mut json = false;
    let mut kind = None;
    let mut pattern: Option<String> = None;
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        if arg == "--json" {
            json = true;
        } else if let Some(value) = parse_type_flag(arg, &mut iter)? {
            kind = Some(value);
        } else if arg.starts_with('-') {
            return Err(format!(
                "`find` 不认识参数：{arg}（可用：--json、--type <类型>）"
            ));
        } else if pattern.is_none() {
            pattern = Some(arg.clone());
        } else {
            return Err(format!("`find` 只接受一个关键词参数（多余：{arg}）"));
        }
    }
    let Some(pattern) = pattern else {
        return Err("`find` 需要关键词：geese find <关键词>".to_string());
    };
    Ok(Command::Find(FindOptions {
        pattern,
        json,
        kind,
    }))
}

/// 解析 `config` 的参数：`get [key]` / `set <key> <value>` / `--help`。
fn parse_config(rest: &[String]) -> Result<Command, String> {
    match rest.first().map(String::as_str) {
        Some("--help") | Some("-h") | Some("help") => Ok(Command::ConfigHelp),
        Some("get") => parse_config_get(&rest[1..]),
        Some("set") => parse_config_set(&rest[1..]),
        Some(other) => Err(format!(
            "未知的 config 子命令：{other}（只有 `config get` / `config set`）"
        )),
        None => Err("`config` 需要子命令：`config get [key]` 或 `config set <key> <value>`".to_string()),
    }
}

fn parse_config_get(rest: &[String]) -> Result<Command, String> {
    if rest
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h" | "help"))
    {
        return Ok(Command::ConfigHelp);
    }
    if rest.iter().any(|arg| arg.starts_with('-')) {
        return Err(format!(
            "`config get` 不认识参数：{}（用法：geese config get [key]）",
            rest.iter()
                .find(|arg| arg.starts_with('-'))
                .cloned()
                .unwrap_or_default()
        ));
    }
    match rest {
        [] => Ok(Command::ConfigGet(ConfigGetOptions { key: None })),
        [key] => Ok(Command::ConfigGet(ConfigGetOptions { key: Some(key.clone()) })),
        _ => Err("`config get` 最多接受一个 key 参数".to_string()),
    }
}

fn parse_config_set(rest: &[String]) -> Result<Command, String> {
    if rest.len() == 1 && matches!(rest[0].as_str(), "--help" | "-h" | "help") {
        return Ok(Command::ConfigHelp);
    }
    let mut positional: Vec<&String> = Vec::new();
    let mut literal = false;
    for arg in rest {
        if !literal && arg == "--" {
            literal = true;
        } else {
            positional.push(arg);
        }
    }
    if positional.len() != 2 {
        return Err(format!(
            "`config set` 需要 2 个参数：<key> <value>（收到 {} 个）",
            positional.len()
        ));
    }
    if positional[0].starts_with('-') {
        return Err(format!("`config set` 的 key 不能以 - 开头：{}", positional[0]));
    }
    Ok(Command::ConfigSet(ConfigSetOptions {
        key: positional[0].clone(),
        value: positional[1].clone(),
    }))
}

/// 解析 `anim-graph` 的参数：`validate [--json] [路径...]` 或 `--help`。
fn parse_anim_graph(rest: &[String]) -> Result<Command, String> {
    match rest.first().map(String::as_str) {
        None => Err("`anim-graph` 需要子命令：`anim-graph validate`".to_string()),
        Some("help" | "--help" | "-h") => Ok(Command::AnimGraphHelp),
        Some("validate") => {
            let tail = &rest[1..];
            if tail
                .iter()
                .any(|arg| matches!(arg.as_str(), "help" | "--help" | "-h"))
            {
                return Ok(Command::AnimGraphHelp);
            }
            let mut json = false;
            let mut paths = Vec::new();
            for arg in tail {
                if arg == "--json" {
                    json = true;
                } else if arg.starts_with('-') {
                    return Err(format!(
                        "`anim-graph validate` 不认识参数：{arg}（可用：--json、[路径...]）"
                    ));
                } else {
                    paths.push(arg.clone());
                }
            }
            Ok(Command::AnimGraphValidate { json, paths })
        }
        Some(other) => Err(format!(
            "未知的 anim-graph 子命令：{other}（只有 `anim-graph validate`）"
        )),
    }
}

/// 解析 `script` 的参数：`schema <py> [--class <类>]` 或 `--help`。
fn parse_script(rest: &[String]) -> Result<Command, String> {
    match rest.first().map(String::as_str) {
        None => Err("`script` 需要子命令：`script schema <py>`".to_string()),
        Some("help" | "--help" | "-h") => Ok(Command::ScriptHelp),
        Some("schema") => {
            let tail = &rest[1..];
            if tail
                .iter()
                .any(|arg| matches!(arg.as_str(), "help" | "--help" | "-h"))
            {
                return Ok(Command::ScriptHelp);
            }
            let mut file: Option<String> = None;
            let mut class: Option<String> = None;
            let mut iter = tail.iter();
            while let Some(arg) = iter.next() {
                if arg == "--class" {
                    let Some(value) = iter.next() else {
                        return Err("`--class` 缺少类名参数".to_string());
                    };
                    if value.starts_with('-') {
                        return Err("`--class` 缺少类名参数".to_string());
                    }
                    class = Some(value.clone());
                } else if let Some(value) = arg.strip_prefix("--class=") {
                    if value.is_empty() {
                        return Err("`--class=` 缺少类名".to_string());
                    }
                    class = Some(value.to_string());
                } else if arg.starts_with('-') {
                    return Err(format!(
                        "`script schema` 不认识参数：{arg}（可用：--class <类>、--help）"
                    ));
                } else if file.is_none() {
                    file = Some(arg.clone());
                } else {
                    return Err(format!(
                        "`script schema` 只接受一个脚本文件（多余参数：{arg}）"
                    ));
                }
            }
            let Some(file) = file else {
                return Err("`script schema` 需要脚本路径：geese script schema <py>".to_string());
            };
            Ok(Command::ScriptSchema(ScriptSchemaOptions { file, class }))
        }
        Some(other) => Err(format!(
            "未知的 script 子命令：{other}（只有 `script schema`）"
        )),
    }
}

/// 解析 `set` 的参数：`<文件> <json路径> <值> [--dry-run]`。
fn parse_set(rest: &[String]) -> Result<Command, String> {
    let mut dry_run = false;
    let mut positional = Vec::new();
    for arg in rest {
        if arg == "--dry-run" {
            dry_run = true;
        } else if arg.starts_with("--") && positional.len() < 3 {
            return Err(format!(
                "`set` 不认识参数：{arg}（可用：--dry-run；用法：geese set <文件> <json路径> <值>）"
            ));
        } else {
            positional.push(arg.clone());
        }
    }
    if positional.len() != 3 {
        return Err(format!(
            "`set` 需要 3 个参数：<文件> <json路径> <值>（收到 {} 个）",
            positional.len()
        ));
    }
    Ok(Command::Set(SetOptions {
        file: positional[0].clone(),
        path: positional[1].clone(),
        value: positional[2].clone(),
        dry_run,
    }))
}

/// 解析 `format` 的参数：`[--check] [路径...]`。
fn parse_format(rest: &[String]) -> Result<Command, String> {
    let mut check = false;
    let mut paths = Vec::new();
    for arg in rest {
        match arg.as_str() {
            "--check" => check = true,
            other if other.starts_with('-') => {
                return Err(format!(
                    "`format` 不认识参数：{other}（可用：--check、[路径...]）"
                ));
            }
            other => paths.push(other.to_string()),
        }
    }
    Ok(Command::Format(FormatOptions { check, paths }))
}

/// 解析 `inspect` 的参数：`<文件>`。
fn parse_inspect(rest: &[String]) -> Result<Command, String> {
    match rest {
        [file] if !file.starts_with('-') => Ok(Command::Inspect(InspectOptions {
            file: file.clone(),
        })),
        [] => Err("`inspect` 需要文件路径：geese inspect <文件>".to_string()),
        _ => Err(format!(
            "`inspect` 用法：geese inspect <文件>（收到：{}）",
            rest.join(" ")
        )),
    }
}

/// 解析 `log` 的参数：`[--follow|-f] [--level <级别>] [--json]`。
fn parse_log(rest: &[String]) -> Result<Command, String> {
    let mut options = LogOptions::default();
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--follow" | "-f" => options.follow = true,
            "--json" => options.json = true,
            "--level" => {
                let Some(value) = iter.next() else {
                    return Err(
                        "`--level` 缺少级别参数（可用：trace/debug/info/warn/error）".to_string(),
                    );
                };
                if crate::logview::Level::parse(value).is_none() {
                    return Err(format!(
                        "未知日志级别：{value}（可用：trace/debug/info/warn/error）"
                    ));
                }
                options.level = value.to_ascii_lowercase();
            }
            other if other.starts_with("--level=") => {
                let value = &other["--level=".len()..];
                if crate::logview::Level::parse(value).is_none() {
                    return Err(format!(
                        "未知日志级别：{value}（可用：trace/debug/info/warn/error）"
                    ));
                }
                options.level = value.to_ascii_lowercase();
            }
            other => {
                return Err(format!(
                    "`log` 不认识参数：{other}（可用：--follow/-f、--json、--level <级别>）"
                ));
            }
        }
    }
    Ok(Command::Log(options))
}

/// 解析 `run` 的参数：`[--watch]`。
fn parse_run(rest: &[String]) -> Result<Command, String> {
    let mut watch = false;
    for arg in rest {
        match arg.as_str() {
            "--watch" => watch = true,
            other => {
                return Err(format!(
                    "`run` 不认识参数：{other}（可用：--watch；`run` 直接按工程配置启动）"
                ));
            }
        }
    }
    Ok(Command::Run { watch })
}

/// 解析 `cook` 的参数：`[--force] [--check] [路径...]`。
fn parse_cook(rest: &[String]) -> Result<Command, String> {
    let mut force = false;
    let mut check = false;
    let mut paths = Vec::new();
    for arg in rest {
        match arg.as_str() {
            "--force" => force = true,
            "--check" => check = true,
            other if other.starts_with('-') => {
                return Err(format!(
                    "`cook` 不认识参数：{other}（可用：--force、--check、[路径...]）"
                ));
            }
            other => paths.push(other.to_string()),
        }
    }
    Ok(Command::Cook(CookOptions {
        force,
        check,
        paths,
    }))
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
            "cook" => add(BuildTarget::Cook),
            "shaders" => add(BuildTarget::Shaders),
            "all" => {
                add(BuildTarget::Game);
                add(BuildTarget::Editors);
                add(BuildTarget::Cook);
                add(BuildTarget::Shaders);
            }
            other => {
                return Err(format!(
                    "`build` 不认识参数：{other}（可用目标：game / editors / cook / shaders / all；选项：--release）"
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
        assert_eq!(
            parse(&args(&["prefab"])).unwrap(),
            Command::OpenEditor(Editor::Prefab)
        );
        assert_eq!(Editor::Prefab.binary(), "prefab-editor");
        assert_eq!(Editor::Prefab.dir(), "prefab");
    }

    #[test]
    fn run_takes_only_optional_watch() {
        assert_eq!(
            parse(&args(&["run"])).unwrap(),
            Command::Run { watch: false }
        );
        assert_eq!(
            parse(&args(&["run", "--watch"])).unwrap(),
            Command::Run { watch: true }
        );
        let err = parse(&args(&["run", "scene"])).unwrap_err();
        assert!(err.contains("不认识参数"), "提示要说清 run 只收 --watch：{err}");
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
    fn daemon_subcommands_parse_and_reject_extra() {
        assert_eq!(
            parse(&args(&["daemon"])).unwrap(),
            Command::Daemon(DaemonAction::Start)
        );
        assert_eq!(
            parse(&args(&["daemon", "start"])).unwrap(),
            Command::Daemon(DaemonAction::Start)
        );
        assert_eq!(
            parse(&args(&["daemon", "stop"])).unwrap(),
            Command::Daemon(DaemonAction::Stop)
        );
        assert_eq!(
            parse(&args(&["daemon", "status"])).unwrap(),
            Command::Daemon(DaemonAction::Status)
        );
        assert_eq!(
            parse(&args(&["daemon", "serve", "--workdir", "C:/proj"])).unwrap(),
            Command::DaemonServe(PathBuf::from("C:/proj"))
        );
        assert!(parse(&args(&["daemon", "bogus"])).is_err());
        assert!(parse(&args(&["daemon", "stop", "now"])).is_err());
        assert!(parse(&args(&["daemon", "serve"])).is_err());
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
                targets: vec![
                    BuildTarget::Game,
                    BuildTarget::Editors,
                    BuildTarget::Cook,
                    BuildTarget::Shaders,
                ],
            }),
            "all 展开为 game + editors + cook + shaders，重复目标只出现一次"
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
    fn set_format_inspect_parse() {
        assert_eq!(
            parse(&args(&["set", "s.scene.json", "objects[0].position", "[1,2,3]"])).unwrap(),
            Command::Set(SetOptions {
                file: "s.scene.json".into(),
                path: "objects[0].position".into(),
                value: "[1,2,3]".into(),
                dry_run: false,
            })
        );
        assert_eq!(
            parse(&args(&["set", "a.json", "x", "1", "--dry-run"])).unwrap(),
            Command::Set(SetOptions {
                file: "a.json".into(),
                path: "x".into(),
                value: "1".into(),
                dry_run: true,
            })
        );
        assert!(parse(&args(&["set", "only-two", "x"])).is_err());
        assert!(parse(&args(&["set", "a", "b", "c", "--bogus"])).is_err());

        assert_eq!(
            parse(&args(&["format"])).unwrap(),
            Command::Format(FormatOptions::default())
        );
        assert_eq!(
            parse(&args(&["format", "--check", "assets/scenes"])).unwrap(),
            Command::Format(FormatOptions {
                check: true,
                paths: vec!["assets/scenes".into()],
            })
        );
        assert!(parse(&args(&["format", "--bogus"])).is_err());

        assert_eq!(
            parse(&args(&["inspect", "s.scene.json"])).unwrap(),
            Command::Inspect(InspectOptions {
                file: "s.scene.json".into()
            })
        );
        assert!(parse(&args(&["inspect"])).is_err());
        assert!(parse(&args(&["inspect", "a", "b"])).is_err());
    }

    #[test]
    fn shader_check_parses_and_rejects_extra() {
        assert_eq!(parse(&args(&["shader", "check"])).unwrap(), Command::ShaderCheck);
        assert!(parse(&args(&["shader"])).is_err());
        assert!(parse(&args(&["shader", "bogus"])).is_err());
        assert!(parse(&args(&["shader", "check", "extra"])).is_err());
        assert!(parse(&args(&["build", "shaders"])).is_ok());
    }

    #[test]
    fn assets_and_find_parse_flags_and_help() {
        assert_eq!(
            parse(&args(&["assets"])).unwrap(),
            Command::Assets(AssetsOptions { json: false, kind: None })
        );
        assert_eq!(
            parse(&args(&["assets", "--json", "--type", "model"])).unwrap(),
            Command::Assets(AssetsOptions {
                json: true,
                kind: Some("model".into()),
            })
        );
        assert_eq!(
            parse(&args(&["assets", "--type=texture", "--json"])).unwrap(),
            Command::Assets(AssetsOptions {
                json: true,
                kind: Some("texture".into()),
            })
        );
        assert_eq!(
            parse(&args(&["find", "hero", "--json", "--type", "model"])).unwrap(),
            Command::Find(FindOptions {
                pattern: "hero".into(),
                json: true,
                kind: Some("model".into()),
            })
        );
        assert_eq!(parse(&args(&["assets", "--help"])).unwrap(), Command::AssetsHelp);
        assert_eq!(parse(&args(&["find", "--help"])).unwrap(), Command::AssetsHelp);
        assert!(parse(&args(&["assets", "extra"])).is_err());
        assert!(parse(&args(&["assets", "--bogus"])).is_err());
        assert!(parse(&args(&["assets", "--type"])).is_err());
        assert!(parse(&args(&["find"])).is_err());
        assert!(parse(&args(&["find", "a", "b"])).is_err());
    }

    #[test]
    fn anim_graph_validate_parses_flags_paths_and_help() {
        assert_eq!(
            parse(&args(&["anim-graph", "validate"])).unwrap(),
            Command::AnimGraphValidate {
                json: false,
                paths: vec![],
            }
        );
        assert_eq!(
            parse(&args(&["anim-graph", "validate", "--json", "a.anim-graph.json", "assets/anim_graphs"])).unwrap(),
            Command::AnimGraphValidate {
                json: true,
                paths: vec!["a.anim-graph.json".into(), "assets/anim_graphs".into()],
            }
        );
        assert_eq!(parse(&args(&["anim-graph", "--help"])).unwrap(), Command::AnimGraphHelp);
        assert_eq!(
            parse(&args(&["anim-graph", "validate", "--help"])).unwrap(),
            Command::AnimGraphHelp
        );
        assert!(parse(&args(&["anim-graph"])).is_err());
        assert!(parse(&args(&["anim-graph", "bogus"])).is_err());
        assert!(parse(&args(&["anim-graph", "validate", "--bogus"])).is_err());
    }

    #[test]
    fn script_schema_parses_file_class_and_help() {
        assert_eq!(
            parse(&args(&["script", "schema", "scripts/spin.py"])).unwrap(),
            Command::ScriptSchema(ScriptSchemaOptions {
                file: "scripts/spin.py".into(),
                class: None,
            })
        );
        assert_eq!(
            parse(&args(&["script", "schema", "scripts/spin.py", "--class", "spinner"])).unwrap(),
            Command::ScriptSchema(ScriptSchemaOptions {
                file: "scripts/spin.py".into(),
                class: Some("spinner".into()),
            })
        );
        assert_eq!(
            parse(&args(&["script", "schema", "--class=spinner", "s.py"])).unwrap(),
            Command::ScriptSchema(ScriptSchemaOptions {
                file: "s.py".into(),
                class: Some("spinner".into()),
            })
        );
        assert_eq!(parse(&args(&["script", "help"])).unwrap(), Command::ScriptHelp);
        assert_eq!(
            parse(&args(&["script", "schema", "--help"])).unwrap(),
            Command::ScriptHelp
        );
        assert!(parse(&args(&["script"])).is_err());
        assert!(parse(&args(&["script", "bogus"])).is_err());
        assert!(parse(&args(&["script", "schema"])).is_err());
        assert!(parse(&args(&["script", "schema", "a.py", "b.py"])).is_err());
        assert!(parse(&args(&["script", "schema", "a.py", "--class"])).is_err());
    }

    #[test]
    fn log_parses_follow_level_and_json() {
        assert_eq!(
            parse(&args(&["log"])).unwrap(),
            Command::Log(LogOptions::default())
        );
        assert_eq!(
            parse(&args(&["log", "--follow", "--level", "warn", "--json"])).unwrap(),
            Command::Log(LogOptions {
                follow: true,
                json: true,
                level: "warn".to_string(),
            })
        );
        assert_eq!(
            parse(&args(&["log", "-f", "--level=debug"])).unwrap(),
            Command::Log(LogOptions {
                follow: true,
                json: false,
                level: "debug".to_string(),
            })
        );
        assert!(parse(&args(&["log", "--level"])).is_err());
        assert!(parse(&args(&["log", "--level", "bogus"])).is_err());
        assert!(parse(&args(&["log", "--bogus"])).is_err());
    }

    #[test]
    fn cook_parses_flags_paths_and_help() {
        assert_eq!(
            parse(&args(&["cook"])).unwrap(),
            Command::Cook(CookOptions::default())
        );
        assert_eq!(
            parse(&args(&["cook", "--force", "--check", "assets/textures"])).unwrap(),
            Command::Cook(CookOptions {
                force: true,
                check: true,
                paths: vec!["assets/textures".to_string()],
            })
        );
        assert_eq!(parse(&args(&["cook", "--help"])).unwrap(), Command::CookHelp);
        assert_eq!(parse(&args(&["cook", "help"])).unwrap(), Command::CookHelp);
        assert!(parse(&args(&["cook", "--bogus"])).is_err());
        assert!(parse(&args(&["build", "cook"])).is_ok());
    }

    #[test]
    fn config_parses_get_set_and_help() {
        assert_eq!(parse(&args(&["config", "--help"])).unwrap(), Command::ConfigHelp);
        assert_eq!(parse(&args(&["config", "get", "--help"])).unwrap(), Command::ConfigHelp);
        assert_eq!(
            parse(&args(&["config", "get"])).unwrap(),
            Command::ConfigGet(ConfigGetOptions { key: None })
        );
        assert_eq!(
            parse(&args(&["config", "get", "camera.fov"])).unwrap(),
            Command::ConfigGet(ConfigGetOptions {
                key: Some("camera.fov".into()),
            })
        );
        assert_eq!(
            parse(&args(&["config", "set", "camera.fov", "-5"])).unwrap(),
            Command::ConfigSet(ConfigSetOptions {
                key: "camera.fov".into(),
                value: "-5".into(),
            })
        );
        assert_eq!(
            parse(&args(&["config", "set", "--", "player.name", "a b"])).unwrap(),
            Command::ConfigSet(ConfigSetOptions {
                key: "player.name".into(),
                value: "a b".into(),
            })
        );
        assert!(parse(&args(&["config"])).is_err());
        assert!(parse(&args(&["config", "get", "a", "b"])).is_err());
        assert!(parse(&args(&["config", "set", "only-key"])).is_err());
        assert!(parse(&args(&["config", "bogus"])).is_err());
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
