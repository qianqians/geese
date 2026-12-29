//! `geese` — Geese 工程的命令行入口。
//!
//! 用法见 [`cli::USAGE`]。这个 crate 只做「找工程 + 拉起别的可执行文件」两件事：
//! 不链接引擎；`geese build` 是显式调用 `cargo build` 构建运行时/编辑器，
//! `run` / `reload` / 编辑器本身不会自动构建。

use std::path::Path;
use std::process::{Command as Process, Stdio};

use geese_cli::cli::{self, Command, Editor};
use geese_cli::project::{self, CreateOutcome};
use geese_cli::{animgraph, assets, binaries, build, config_cmd, daemon, dev, jsonedit, logview, script, validate};

fn main() {
    env_logger::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match cli::parse(&args) {
        Ok(Command::Help) => {
            print!("{}", cli::USAGE);
            0
        }
        Ok(Command::BuildHelp) => {
            print!("{}", cli::BUILD_USAGE);
            0
        }
        Ok(Command::CookHelp) => {
            print!("{}", cli::COOK_USAGE);
            0
        }
        Ok(Command::ScriptHelp) => {
            print!("{}", cli::SCRIPT_USAGE);
            0
        }
        Ok(Command::AnimGraphHelp) => {
            print!("{}", cli::ANIM_GRAPH_USAGE);
            0
        }
        Ok(Command::AssetsHelp) => {
            print!("{}", cli::ASSETS_USAGE);
            0
        }
        Ok(Command::ConfigHelp) => {
            print!("{}", cli::CONFIG_USAGE);
            0
        }
        Err(message) => {
            eprintln!("{message}\n");
            eprint!("{}", cli::USAGE);
            2
        }
        Ok(command) => match execute(command) {
            Ok(code) => code,
            Err(message) => {
                eprintln!("geese: {message}");
                1
            }
        },
    };
    std::process::exit(code);
}

fn execute(command: Command) -> Result<i32, String> {
    let cwd = std::env::current_dir()
        .map_err(|e| format!("取当前目录失败：{e}"))?;

    match command {
        Command::CreateProj => create_proj(&cwd),
        Command::OpenEditor(editor) => open_editor(editor, &cwd),
        Command::Run { watch } => run(&cwd, watch),
        Command::Reload => reload(&cwd),
        Command::Build(options) => build(&cwd, &options),
        Command::BuildHelp => Ok(0),
        Command::Cook(options) => run_cook(&cwd, &options),
        Command::CookHelp => Ok(0),
        Command::Log(options) => run_log(&cwd, &options),
        Command::Assets(options) => assets::run_assets(&cwd, &options),
        Command::Find(options) => assets::run_find(&cwd, &options),
        Command::AssetsHelp => Ok(0),
        Command::ConfigGet(options) => config_cmd::run_get(&cwd, &options),
        Command::ConfigSet(options) => config_cmd::run_set(&cwd, &options),
        Command::ConfigHelp => Ok(0),
        Command::ScriptSchema(options) => run_script_schema(&cwd, &options),
        Command::ScriptHelp => Ok(0),
        Command::AnimGraphValidate { json, paths } => animgraph::run(&cwd, json, &paths),
        Command::AnimGraphHelp => Ok(0),
        Command::ShaderCheck => run_shader_check(&cwd),
        Command::Set(options) => run_set(&cwd, &options),
        Command::Format(options) => run_format(&cwd, &options),
        Command::Inspect(options) => run_inspect(&cwd, &options),
        Command::Ai(args) => run_ai(&args, &cwd),
        Command::Validate { json, path } => run_validate(&cwd, json, path),
        Command::Daemon(action) => daemon::run(&cwd, action),
        Command::DaemonServe(dir) => daemon::serve(&dir),
        Command::Help => Ok(0),
    }
}

/// `geese build`：按计划逐个在对应 crate 目录里运行 `cargo build`。
fn build(cwd: &Path, options: &cli::BuildOptions) -> Result<i32, String> {
    let repo = build::locate_repo(cwd);
    let steps = build::plan(cwd, repo.as_deref(), options)?;
    let profile = if options.release { "release" } else { "debug" };
    for step in &steps {
        println!(
            "构建 {}（{}）：cargo {}（目录 {}）",
            step.label,
            profile,
            step.args.join(" "),
            step.dir.display()
        );
        let status = Process::new("cargo")
            .args(&step.args)
            .current_dir(&step.dir)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .map_err(|e| format!("启动 cargo 失败：{e}"))?;
        if !status.success() {
            eprintln!(
                "构建 {} 失败（退出码 {}）",
                step.label,
                status.code().unwrap_or(1)
            );
            return Ok(status.code().unwrap_or(1));
        }
    }
    println!("构建完成（{profile}）");
    Ok(0)
}

fn create_proj(cwd: &Path) -> Result<i32, String> {
    match project::create(cwd)? {
        CreateOutcome::AlreadyExists(root) => {
            let name = project::load(&root)
                .ok()
                .map(|config| config.project.name)
                .filter(|name| !name.is_empty());
            match name {
                Some(name) => println!("已存在工程：{name}（{}），什么也没做", root.display()),
                None => println!("已存在工程：{}，什么也没做", root.display()),
            }
            Ok(0)
        }
        CreateOutcome::Created { root, files } => {
            println!("已创建工程：{}", root.display());
            for file in files {
                println!("  + {file}");
            }
            println!("\n接下来：geese scene 打开场景编辑器，geese run 拉起调试窗口");
            Ok(0)
        }
    }
}

fn open_editor(editor: Editor, cwd: &Path) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let binary = binaries::Binary::Editor(editor);
    let exe = binaries::resolve(binary).map_err(|missing| missing.to_string())?;

    println!("{}：{}（工作目录 {}）", editor.label(), exe.display(), root.display());
    let status = Process::new(&exe)
        .arg("--workdir")
        .arg(&root)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("启动 {} 失败：{e}", exe.display()))?;
    Ok(status.code().unwrap_or(0))
}

fn run(cwd: &Path, watch: bool) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let config = project::load(&root)?;
    let launch = dev::plan(&root, &config, watch)?;
    println!("拉起调试窗口：{}（{}）", launch.program.display(), launch.kind);
    dev::run_foreground(&root, &launch)
}

fn reload(cwd: &Path) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let previous = dev::read_state(&root);

    let launch = match &previous {
        Some(state) => {
            if dev::is_alive(state.pid) {
                println!("停止调试窗口（pid {}）……", state.pid);
                dev::terminate(state.pid, std::time::Duration::from_secs(5))?;
            } else {
                println!("记录的调试窗口（pid {}）已经退出，直接重新拉起", state.pid);
            }
            match dev::launch_from_state(state) {
                Some(launch) => launch,
                None => {
                    let config = project::load(&root)?;
                    dev::plan(&root, &config, false)?
                }
            }
        }
        None => {
            println!("没有调试窗口记录，按 `geese run` 处理");
            let config = project::load(&root)?;
            dev::plan(&root, &config, false)?
        }
    };

    println!("重新拉起：{}（{}）", launch.program.display(), launch.kind);
    dev::run_foreground(&root, &launch)
}

/// `geese cook`：定位工程并前台拉起 `geese-cook`，退出码跟随它。
fn run_cook(cwd: &Path, options: &cli::CookOptions) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let exe = binaries::resolve(binaries::Binary::Cook)
        .map_err(|missing| missing.to_string())?;

    let mut command = Process::new(&exe);
    command.arg("--workdir").arg(&root);
    if options.force {
        command.arg("--force");
    }
    if options.check {
        command.arg("--check");
    }
    for path in &options.paths {
        command.arg(path);
    }

    let status = command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("启动 {} 失败：{e}", exe.display()))?;
    Ok(status.code().unwrap_or(1))
}

/// 解析工程内文件路径：绝对路径原样，相对路径相对工程根。
fn resolve_project_file(root: &Path, file: &str) -> std::path::PathBuf {
    let path = Path::new(file);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

/// `geese set`：按 JSON 路径设值（规范化写回，只写变化；`--dry-run` 不写盘）。
fn run_set(cwd: &Path, options: &cli::SetOptions) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let path = resolve_project_file(&root, &options.file);
    let (_, mut value) = jsonedit::read_json_file(&path)?;
    let json_path = jsonedit::parse_path(&options.path)?;
    let new_value = jsonedit::parse_value(&options.value);
    jsonedit::set_json_path(&mut value, &json_path, new_value.clone())?;
    let normalized = jsonedit::normalize_json(&value);
    if options.dry_run {
        println!(
            "dry-run：{} {} = {}（未写盘）",
            path.display(),
            options.path,
            new_value
        );
        return Ok(0);
    }
    let changed = jsonedit::write_if_changed(&path, normalized.as_bytes())?;
    if changed {
        println!("已修改 {}：{} = {}", path.display(), options.path, new_value);
    } else {
        println!("未变化 {}", path.display());
    }
    Ok(0)
}

/// `geese format`：规范化 JSON（缺省扫 assets 下全部 .json；`--check` 只检查）。
fn run_format(cwd: &Path, options: &cli::FormatOptions) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let targets: Vec<String> = if options.paths.is_empty() {
        jsonedit::collect_asset_json_files(&root)
    } else {
        options.paths.clone()
    };
    let mut changed = 0usize;
    let mut errors = 0usize;
    for target in &targets {
        let full = resolve_project_file(&root, target);
        match jsonedit::read_json_file(&full) {
            Ok((original, value)) => {
                let normalized = jsonedit::normalize_json(&value);
                if normalized.as_bytes() == original.as_bytes() {
                    continue;
                }
                if options.check {
                    println!("需要格式化：{target}");
                    changed += 1;
                } else if jsonedit::write_if_changed(&full, normalized.as_bytes())? {
                    println!("已格式化：{target}");
                    changed += 1;
                }
            }
            Err(err) => {
                eprintln!("{err}");
                errors += 1;
            }
        }
    }
    println!(
        "格式化结果：{} {} 个，错误 {} 个",
        if options.check { "需要处理" } else { "已修改" },
        changed,
        errors
    );
    if errors > 0 || (options.check && changed > 0) {
        Ok(1)
    } else {
        Ok(0)
    }
}

/// `geese inspect`：摘要查看场景/材质/UI JSON。
fn run_inspect(cwd: &Path, options: &cli::InspectOptions) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let path = resolve_project_file(&root, &options.file);
    let (_, value) = jsonedit::read_json_file(&path)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("unknown.json");
    for line in jsonedit::summarize_file(file_name, &value) {
        println!("{line}");
    }
    Ok(0)
}

/// `geese log`：读取/过滤/跟随 `<工程>/.geese/log/latest.ndjson`。
fn run_log(cwd: &Path, options: &cli::LogOptions) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let path = logview::log_path(&root);
    let Some(level) = logview::Level::parse(&options.level) else {
        return Err(format!(
            "未知日志级别：{}（可用：trace/debug/info/warn/error）",
            options.level
        ));
    };
    if !path.is_file() {
        eprintln!(
            "没有日志文件：{}（先运行 `geese run` 或 `geese run --watch`）",
            path.display()
        );
        return Ok(1);
    }
    if options.follow {
        logview::follow_log_file(&path, level, options.json)?;
        Ok(0)
    } else {
        let _ = logview::print_log_file(&path, level, options.json)?;
        Ok(0)
    }
}

/// `geese script schema`：在 Python 子进程里反射 behavior 类的 props schema。
fn run_script_schema(cwd: &Path, options: &cli::ScriptSchemaOptions) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let path = resolve_project_file(&root, &options.file);
    if !path.is_file() {
        return Err(format!("找不到脚本文件：{}", path.display()));
    }
    let display = if Path::new(&options.file).is_absolute() {
        path.to_string_lossy().replace('\\', "/")
    } else {
        options.file.replace('\\', "/")
    };
    let schema = script::reflect_file(&path, &display)?;
    let schema = script::filter_class(schema, options.class.as_deref())?;
    let text = serde_json::to_string_pretty(&schema)
        .map_err(|e| format!("序列化 schema 失败：{e}"))?;
    println!("{text}");
    Ok(0)
}

/// `geese shader check`：拉起 `geese-shader-check` 离线校验着色器，退出码跟随它。
fn run_shader_check(cwd: &Path) -> Result<i32, String> {
    let exe = binaries::resolve(binaries::Binary::ShaderCheck)
        .map_err(|missing| missing.to_string())?;

    let mut command = Process::new(&exe);
    if let Some(root) = project::find_root(cwd) {
        command.arg("--workdir").arg(root);
    }
    let status = command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("启动 {} 失败：{e}", exe.display()))?;
    Ok(status.code().unwrap_or(1))
}

fn run_validate(cwd: &Path, json: bool, path: Option<String>) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let report = validate::validate_project(&root, path.as_deref());
    if json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("序列化校验报告失败：{e}"))?;
        println!("{text}");
    } else {
        println!(
            "校验结果：{}（共检查 {} 个文件）",
            if report.ok { "通过" } else { "存在错误" },
            report.checked_files.len()
        );
        for issue in &report.issues {
            println!(
                "- [{}] {}: {}",
                issue.level.to_uppercase(),
                issue.file,
                issue.message
            );
        }
    }
    Ok(if report.ok { 0 } else { 1 })
}

fn run_ai(args: &[String], cwd: &Path) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let exe = binaries::resolve(binaries::Binary::Agent)
        .map_err(|missing| missing.to_string())?;

    let mut command = Process::new(&exe);
    command
        .args(args)
        .current_dir(&root)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    if let Ok(self_exe) = std::env::current_exe() {
        command.env("GEESE_CLI_BIN", &self_exe);
        if let Some(exe_dir) = self_exe.parent() {
            let mut paths = vec![exe_dir.to_path_buf()];
            if let Some(existing) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(paths) {
                command.env("PATH", joined);
            }
        }
    }
    // 抑制 npm 在较低 Node 版本下检查全局包时的引擎警告
    if std::env::var_os("npm_config_loglevel").is_none() {
        command.env("npm_config_loglevel", "error");
    }

    let status = command
        .status()
        .map_err(|e| format!("启动 {} 失败：{e}", exe.display()))?;
    Ok(status.code().unwrap_or(0))
}
