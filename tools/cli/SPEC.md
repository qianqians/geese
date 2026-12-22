---
id: tools-cli
type: module-design
status: draft
title: tools/cli — geese 命令行入口
tags: [tools, cli]
references: [tools-edit]
---

## 是什么

`tools/cli` 产出 `geese`：把「找工程」「拉起别的可执行文件」「显式构建（`geese build`）」收在一处。它**不链接引擎**（依赖只有 `serde` / `serde_json` / `toml` / `log`）；`run` / 编辑器不会自动构建，产物要先 `geese build` 或各自 `cargo build`（见下）。

产物是**静态 CRT**（`tools/.cargo/config.toml` 的 `+crt-static`，只对 windows-msvc 生效）：只依赖系统 DLL，不再需要 `vcruntime140.dll` / `api-ms-win-crt-*`。前提是**在 `tools/cli` 目录里**构建——Cargo 从当前工作目录向上找 `.cargo/config.toml`，在仓库根用 `--manifest-path` 构建读不到这条规则。

## 子命令

| 命令 | 行为 | 失败 |
| --- | --- | --- |
| `geese create proj` | 当前目录建最小工程。当前目录**或任一上级**已有 `config/project.toml` → 打印工程路径、码 0、什么都不改；目录非空 → 报错码 1 | 目录非空 |
| `geese scene` / `material` / `animation` | 把工程根作为 `--workdir` 前台启动对应编辑器，退出码跟随编辑器 | 不在工程内 / 找不到二进制 |
| `geese run` | 前台拉起调试窗口并透传 stdio，退出码跟随子进程 | 见下 |
| `geese reload` | 杀掉 `.geese/dev.json` 记录的调试窗口，再按记录的 argv 前台重拉 | 记录损坏时当作没有记录 |
| `geese build [--release] [game\|editors\|all]` | 在各自 crate 目录里 `cargo build`（见「`build` 子命令」）；某步失败立即停止并返回 cargo 的退出码 | 找不到仓库根 / 目录 / 工程 Cargo 入口 |
| `geese ai [参数...]` | 把工程根作为工作目录前台启动内置 `geese-agent`（无参进入交互式 TUI，带参数原样透传），退出码跟随子进程 | 不在工程内 / 找不到二进制 |
| `geese help` / 无参数 | 打印用法，码 0 | — |

参数错误（未知子命令、多余参数）→ 用法 + 码 2。`run` 不接受参数：不再区分 `run scene`。

## `build` 子命令

`geese build [选项] [目标...]` 显式调用 `cargo build` 构建运行时/编辑器（`run` / `reload` / 编辑器仍不自动构建）。

| 目标 | 在哪构建 | 产物 |
| --- | --- | --- |
| `game`（缺省） | 场景预览工程：引擎仓库的 `crates/game_runtime`；Python 游戏工程（`[game].type = "python"`）：工程根（要求 `Cargo.toml`） | `geese_game` / 工程自己的可执行文件 |
| `editors` | `tools/edit/scene`、`tools/edit/material`、`tools/edit/animation` 各一次 | scene / material-editor / animation-preview |
| `all` | `game` + `editors` | — |

- 选项 `--release` 给每个 `cargo build` 追加 `--release`；缺省 debug。重复目标去重；`geese build --help`（或 `build help`）打印 build 用法。
- 每个步骤的 cargo 工作目录就是对应 crate 目录，因此 `tools/.cargo/config.toml`（静态 CRT）等按目录向上查找的配置照常生效。
- 引擎仓库根：从 `geese` 自己所在目录向上找含 `tools/edit` 的目录，找不到再从当前目录向上找；都没有时报错。不在工程内时也可以构建（`game` / `editors` 用仓库内路径）。
- 某一步 cargo 失败立即停止并返回 cargo 的退出码；全部成功返回 0。
- 不构建 server/client、`geese` 自身与 AI Agent（`bun`）。

## 工程判定

- 工程根 = 从当前目录向上第一个含 `config/project.toml` 的目录（当前目录自己也算）。
- `create proj` 生成：`config/project.toml`（`project.name` = 目录名、`template = "empty"`、`scene` 指向默认场景，另带 `[camera]` 段）、`assets/scenes/default.scene.json`（一块地面 + 一盏方向光，打开就能看见东西）、`assets/models/.gitkeep`、`.gitignore`（`.geese/`、`.data/`、`target/`、`__pycache__/`、`*.pyc`）。
- 要求**空目录**：非空就拒绝，绝不覆盖已有文件；写文件一律「只补缺失」。**不带 Cargo 入口、不带 Python 游戏骨架**。

## `run` 的分发

`run` 读工程配置决定跑什么：

| 条件 | 启动 |
| --- | --- |
| `[game].type = "python"` | 在工程根 `cargo run`（要求工程自带 `Cargo.toml`，否则报错码 1） |
| 其它 / 没有 `[game]` | `<geese_game> <工程根> <project.scene（缺省 assets/scenes/default.scene.json）>` |

分发放在 CLI 而不是运行时：`geese_game` 保持「给目录和场景就渲染」的单一职责，CLI 也不用拖引擎依赖。代价就是上面那行——Python 工程必须有 Cargo 入口。**未确认**：Python 工程用 debug 的 `cargo run` 而不是 `--release`。

## 调试窗口记录（`.geese/dev.json`）

`run` 在子进程启动后写 `<工程>/.geese/dev.json`：

```json
{ "pid": 1234, "cwd": "<启动时的工作目录>", "argv": ["<程序>", "…参数"],
  "kind": "scene | python", "started_at": 1763000000 }
```

- `reload` 只认这份记录，因此能和 `run` 在不同终端里配合；记录缺失/损坏 → 打印一句「没有记录」并按 `run` 重新规划，而不是失败。
- **退出时只删除 pid 与自己子进程相同的记录**，且删除方式是「先改名挪开、核对内容」——`reload` 杀掉旧进程后会立刻写新记录，直接 `读-比较-删除` 有窗口把新记录删掉（已用单测钉住）。
- 写记录时顺手把 `.geese/` 补进工程 `.gitignore`（只在缺失时追加一行）。

## 二进制查找

顺序：`$GEESE_BIN_DIR` → `geese` 自己所在目录 → 仓库根下各 `target/{debug,release}` 或工具特定目录。仓库根 = 向上第一个含 `tools/edit` 的目录；`geese_game` 在 `target/` 与 `crates/game_runtime/target/` 两处都查；`geese-agent` 在 `tools/cli/agent/dist` 查找。全都没有 → 报错码 1，列出找过的完整路径 + 该跑的构建命令（如 `cd tools/cli/agent && bun install && bun run build`）。

启动调试窗口时会把 Python 的 `sys.base_prefix` 前置到子进程 `PATH`：`geese_game` 链接了 `python3XX.dll`，而 PATH 上通常只有 python 的启动 shim（见 `game-runtime-behaviors`）。

启动 `geese ai` 时会把 `GEESE_CLI_BIN` 环境变量指向当前 `geese` 可执行文件，并将所在目录前置到 `PATH`，供 Agent 内部专属工具直接调用 `geese reload`。

## 内置 AI Agent（`tools/cli/agent`）

`tools/cli/agent` 是基于 `@mariozechner/pi-coding-agent` 的 TypeScript 工程，使用 `bun build --compile` 打包为单文件二进制 `geese-agent`：
- **系统提示词扩展**：自动注入 Geese 工程结构规范、`.scene.json` 场景格式与坐标系（右手系 Y 朝上）、`.material.json` 材质字段、Python `behavior` 脚本生命周期与错误非零退出策略。
- **内置专属工具**：
  - `geese_project_info`：汇总工程配置、各类资产列表以及 `.geese/dev.json` 调试窗口运行状态。
  - `geese_validate_scene`：静态校验 `.scene.json` 与 `.material.json` 结构及引用的模型/脚本是否存在。
  - `geese_reload`：后台触发 `geese reload` 并轮询 `.geese/dev.json` 确认新 PID 后立即返回，不阻塞 Agent 对话。

进程存活与终止走系统命令（Windows `tasklist` / `taskkill /T /F`，类 Unix `kill -0` / `-TERM` / `-KILL`），不为这点功能引入平台 crate。

## 推迟

- 编辑器子命令不接受资源文件参数（那要改四个工具的 CLI）。
- 没有 `stop` / `status` 子命令；`run`/`reload` 都是前台，`reload` 重启后的窗口是孤儿进程，原来那个终端里的 `run` 会退出。
- `run` / `reload` / 编辑器不自动构建（需先 `geese build`）；`build` 不构建 server/client、`geese` 自身与 AI Agent；不支持工程模板选择（只有 `empty`）、不管理多实例/多窗口。
