---
id: tools-cli
type: module-design
status: draft
title: tools/cli — geese 命令行入口
tags: [tools, cli]
references: [tools-edit]
---

## 是什么

`tools/cli` 产出 `geese`：把「找工程」「拉起别的可执行文件」「显式构建（`geese build`）」收在一处。它**不链接引擎**（依赖只有 `serde` / `serde_json` / `toml` / `toml_edit` / `config` / `avatar` / `log`）；`run` / 编辑器不会自动构建，产物要先 `geese build` 或各自 `cargo build`（见下）。

产物是**静态 CRT**（`tools/.cargo/config.toml` 的 `+crt-static`，只对 windows-msvc 生效）：只依赖系统 DLL，不再需要 `vcruntime140.dll` / `api-ms-win-crt-*`。前提是**在 `tools/cli` 目录里**构建——Cargo 从当前工作目录向上找 `.cargo/config.toml`，在仓库根用 `--manifest-path` 构建读不到这条规则。

## 子命令

| 命令 | 行为 | 失败 |
| --- | --- | --- |
| `geese create proj` | 当前目录建最小工程。当前目录**或任一上级**已有 `config/project.toml` → 打印工程路径、码 0、什么都不改；目录非空 → 报错码 1 | 目录非空 |
| `geese scene` / `material` / `animation` / `prefab` | 把工程根作为 `--workdir` 前台启动对应编辑器，退出码跟随编辑器 | 不在工程内 / 找不到二进制 |
| `geese run [--watch]` | 前台拉起调试窗口并透传 stdio，退出码跟随子进程；`--watch` 给子进程设 `GEESE_WATCH=1`（运行时监听 `assets/` 做材质/场景/脚本热重载，不重启进程） | 见下 |
| `geese reload` | 杀掉 `.geese/dev.json` 记录的调试窗口，再按记录的 argv 前台重拉 | 记录损坏时当作没有记录 |
| `geese build [--release] [game\|editors\|cook\|shaders\|all]` | 在各自 crate 目录里 `cargo build`（见「`build` 子命令」）；某步失败立即停止并返回 cargo 的退出码 | 找不到仓库根 / 目录 / 工程 Cargo 入口 |
| `geese cook [--force] [--check] [路径...]` | 把工程根作为 `--workdir` 前台拉起 `geese-cook`（`crates/asset` 的 `geese-cook` 二进制，`--features cooking`）：烘焙 `assets/` 下纹理与模型到 `.geese/cooked/`，按源内容哈希 + `.import.json` 生效设置哈希增量，退出码跟随它；`--help` 打印 cook 用法 | 不在工程内 / 找不到二进制 |
| `geese log [--follow\|-f] [--level <级别>] [--json]` | 读取 `<工程>/.geese/log/latest.ndjson`（运行时结构化日志）：按级别过滤（缺省 `info`；可用 trace/debug/info/warn/error，大小写不敏感），`--json` 输出原始 JSON 行，`--follow` 持续跟随（文件被新一次运行截断时从头读）；文件不存在时提示先跑 `geese run` 并退出码 1 | 不在工程内 / 文件不存在 |
| `geese shader check` | 拉起 `geese-shader-check`（`crates/render` 二进制）：对全部 WESL 根 × 变体（base/instanced/skin/shadow）做 WESL 链接 + naga 解析 + naga 校验；工程有 `assets/shaders/` 用磁盘源，否则内嵌源；退出码 0/1 | 找不到二进制 / 校验失败 |
| `geese anim-graph validate [--json] [路径...]` | 校验 `.anim-graph.json` 动画图文本真源（schema 与运行时共用 `avatar::AnimationGraphDoc`）：version/name/initial_state、参数类型/default、状态重名/speed/blend_tree（single、blend1d 参数与严格递增阈值）、迁移 from/to 与条件参数类型、不可达状态 warning；缺省扫描 `assets/anim_graphs`，给路径时只校验文件/目录；`--json` 输出 `{ok,checked_files,issues}`；有 error 退出码 1 | 不在工程内 / 参数错误 |
| `geese set <文件> <json路径> <值> [--dry-run]` | 设置 JSON 字段（路径如 `objects[0].position`；值先按 JSON 解析否则按字符串）；规范化写回 + 只写变化 + 原子替换；`--dry-run` 不写盘 | 不在工程内 / 文件或路径/下标错误 |
| `geese format [--check] [路径...]` | 规范化工程 `assets/` 下 `.json`（缺省全部；固定键序 + 2 空格 + 末尾换行，只写变化）；`--check` 只检查，有差异退出码 1 | 不在工程内 / JSON 解析失败 |
| `geese assets [--json] [--type 类型]` | 只读列出工程全部资产（`assets/**` + `scripts/**/*.py`，排除 `.meta` 与 `*.import.json`）：类型、字节大小、`.meta` UUID、`dependencies`（本资产引用的资产）、`referenced_by`（谁引用它）、`missing_references`（未解析引用）、cooked 状态（纹理/模型：`up_to_date`/`needs_cook`/`error`）及 `.import.json` 状态；文本输出为表格行，`--json` 输出 `{assets:[...]}` | 不在工程内 / `--type` 非法 |
| `geese find <关键词> [--json] [--type 类型]` | 对同一份资产清单做大小写不敏感过滤（相对路径/文件名/类型/扩展名）；选项与输出同 `geese assets` | 不在工程内 / 缺少关键词 / `--type` 非法 |
| `geese config get [key]` | 读 `config/project.toml`：省略 key 打印整份原文；给点分路径（如 `project.name`、`camera.fov`、`camera`）输出字符串裸值 / 其它 TOML 文本 / 表与数组表 TOML 片段；路径不存在报错 | 不在工程内 / 路径不存在 / TOML 解析失败 |
| `geese config set <key> <value>` | 写 `config/project.toml`：value 先按 TOML 字面量解析失败退裸字符串；缺失中间表自动创建；保留注释/键序/格式；写前校验已知字段，非法拒绝且不写盘；内容未变不写盘；原子替换；未知路径允许写入 | 不在工程内 / 已知字段非法 / 路径中间段不是表 |
| `geese inspect <文件>` | 摘要打印 `.scene.json`（模型/物件/Prefab/地形/粒子/音频/出生点）、`.material.json`（标量 + 贴图槽）、`.ui.json`（控件树） | 不在工程内 / JSON 解析失败 |
| `geese script schema <py> [--class <类>]` | 在 `python -c` 子进程里反射脚本内所有 `behavior` 子类的 props schema（`__init__` 关键字参数 + 类注解/类默认值），stdout 输出 JSON（`{path, classes:[{name,doc,props:[{name,type,annotation,default,required}]}]}`）；`--class` 只保留一个类 | 不在工程内 / 脚本文件不存在 / Python 反射失败（透传 traceback） |
| `geese ai [参数...]` | 把工程根作为工作目录前台启动内置 `geese-agent`（无参进入交互式 TUI，带参数原样透传），退出码跟随子进程 | 不在工程内 / 找不到二进制 |
| `geese validate [--json] [路径]` | 静态校验工程下 `.scene.json` / `.material.json` / `.prefab.json` / `config/project.toml` / `assets/**/*.import.json`（JSON/TOML 语法、核心字段、引用、已知配置字段与导入设置 schema）；省略路径校验全部；有 error 退出码 1 | 不在工程内 / 参数错误 |
| `geese daemon [start\|stop\|status]` | 管理本工程的后台开发守护进程（见「守护进程」）；缺省 `start` | 不在工程内 / 启动超时 |
| `geese help` / 无参数 | 打印用法，码 0 | — |

参数错误（未知子命令、多余参数）→ 用法 + 码 2。`run` 不接受参数：不再区分 `run scene`。

## `build` 子命令

`geese build [选项] [目标...]` 显式调用 `cargo build` 构建运行时/编辑器/烘焙/校验工具（`run` / `reload` / 编辑器 / `cook` / `shader check` 仍不自动构建）。

| 目标 | 在哪构建 | 产物 |
| --- | --- | --- |
| `game`（缺省） | 场景预览工程：引擎仓库的 `crates/game_runtime`；Python 游戏工程（`[game].type = "python"`）：工程根（要求 `Cargo.toml`） | `geese_game` / 工程自己的可执行文件 |
| `editors` | `tools/edit/scene`、`tools/edit/material`、`tools/edit/animation`、`tools/edit/prefab` 各一次 | scene / material-editor / animation-preview / prefab-editor |
| `cook` | `crates/asset`，`cargo build [--release] --bin geese-cook --features cooking` | geese-cook |
| `shaders` | `crates/render`，`cargo build [--release] --bin geese-shader-check` | geese-shader-check |
| `all` | `game` + `editors` + `cook` + `shaders` | — |

- 选项 `--release` 给每个 `cargo build` 追加 `--release`；缺省 debug。重复目标去重；`geese build --help`（或 `build help`）打印 build 用法。
- 每个步骤的 cargo 工作目录就是对应 crate 目录，因此 `tools/.cargo/config.toml`（静态 CRT）等按目录向上查找的配置照常生效。
- 引擎仓库根：从 `geese` 自己所在目录向上找含 `tools/edit` 的目录，找不到再从当前目录向上找；都没有时报错。不在工程内时也可以构建（`game` / `editors` 用仓库内路径）。
- 某一步 cargo 失败立即停止并返回 cargo 的退出码；全部成功返回 0。
- 不构建 server/client、`geese` 自身与 AI Agent（`bun`）。
- `cook` 目标只构建 `geese-cook` 二进制（不构建 asset 的测试/dev 依赖）；`shaders` 目标只构建 `geese-shader-check`。`geese cook` / `geese shader check` 不自动构建，缺失时按下面的查找顺序提示对应 `cargo build` 命令。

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
  "kind": "scene | python", "started_at": 1763000000, "watch": false }
```

- `watch` 是启动时是否传了 `--watch`；`reload` 按记录重放（旧记录缺该字段时按 false）。

- `reload` 只认这份记录，因此能和 `run` 在不同终端里配合；记录缺失/损坏 → 打印一句「没有记录」并按 `run` 重新规划，而不是失败。
- **退出时只删除 pid 与自己子进程相同的记录**，且删除方式是「先改名挪开、核对内容」——`reload` 杀掉旧进程后会立刻写新记录，直接 `读-比较-删除` 有窗口把新记录删掉（已用单测钉住）。
- 写记录时顺手把 `.geese/` 补进工程 `.gitignore`（只在缺失时追加一行）。

## 二进制查找

顺序：`$GEESE_BIN_DIR` → `geese` 自己所在目录 → 仓库根下各 `target/{debug,release}` 或工具特定目录。仓库根 = 向上第一个含 `tools/edit` 的目录；`geese_game` 在 `target/` 与 `crates/game_runtime/target/` 两处都查；`geese-agent` 在 `tools/cli/agent/dist` 查找；`geese-cook` 在 `crates/asset/target/{debug,release}` 查找；`geese-shader-check` 在 `crates/render/target/{debug,release}` 查找；`prefab-editor` 在 `tools/edit/prefab/target/{debug,release}` 查找。全都没有 → 报错码 1，列出找过的完整路径 + 该跑的构建命令（如 `cd tools/cli/agent && bun install && bun run build`）。

启动调试窗口时会把 Python 的 `sys.base_prefix` 前置到子进程 `PATH`：`geese_game` 链接了 `python3XX.dll`，而 PATH 上通常只有 python 的启动 shim（见 `game-runtime-behaviors`）。

运行时脚本错误策略由环境变量 `GEESE_SCRIPT_ON_ERROR` 控制并原样透传给调试窗口：缺省 `exit`（脚本错误写 traceback 日志后非零退出）；设为 `continue` 时错误写入 `.geese/log/latest.ndjson` 后继续运行，配合 `geese run --watch` 可在修好脚本后热重载恢复（见 `game-runtime-behaviors`）。

启动 `geese ai` 时会把 `GEESE_CLI_BIN` 环境变量指向当前 `geese` 可执行文件，并将所在目录前置到 `PATH`，供 Agent 内部专属工具直接调用 `geese reload`。

## `assets` / `find` 子命令

`geese assets [--json] [--type 类型]` 与 `geese find <关键词> [--json] [--type 类型]` 只读列出工程资产（`tools/cli/src/assets.rs`）：

- **扫描范围**：`<工程>/assets/**`（深度 8，跳过隐藏文件/目录与符号链接）以及 `<工程>/scripts/**/*.py`；排除 `.meta`、`*.import.json` 侧车（不作为资产条目）。
- **类型**（`--type` 取值）：`model`（gltf/glb）、`texture`（png/jpg/jpeg）、`material`（.material.json）、`scene`（.scene.json）、`prefab`（.prefab.json）、`animation`（.anim.json/.avatar.json）、`anim_graph`（.anim-graph.json）、`ui`（.ui.json）、`script`（.py）、`audio`（wav/ogg/mp3）、`shader`（wesl/wgsl）、`font`（ttf/otf/ttc）、`other`。
- **引用（双向）**：读 `<文件>.meta` 的 UUID 建 uuid→路径映射；解析 scene（`models[].path` 相对场景目录、`prefab_instances[].prefab_uuid`、`script[].path` 相对工程根）、material（`textures.*.path`）、prefab（`model_uuid`/`prefab_ref`）、glTF（`buffers/images[].uri` 相对 gltf 目录，跳过 data URI）、avatar（`gltf_path` 相对清单目录）、`.anim.json`→同名源模型；解析到的路径写入 `dependencies`，反向建立 `referenced_by`，找不到目标的写入 `missing_references`（UUID 找不到保留 UUID 文本，路径找不到保留相对候选路径）。路径统一 `/` 相对工程根、排序去重。
- **cooked 状态**：仅纹理/模型；读 `.geese/cooked/cook.manifest.json`（缺失/损坏视作空清单）与源旁 `.import.json` 的生效设置（`config::import_settings`），比较源内容哈希（FNV-1a）、设置哈希、清单 `outputs` 与 `.geese/cooked/...gtex|.gmesh` 文件存在性：一致为 `up_to_date`，否则 `needs_cook`；导入设置非法时 `cooked=error` 并带 `import_file`/`import_error`。不可烘焙类型 cooked 字段缺省。
- **输出**：`--json` 输出 `{ "assets": [{path,kind,size,uuid?,dependencies,referenced_by,missing_references,cooked?,import_file?,import_error?}] }`；文本表格列 `TYPE/SIZE/COOKED/REFS/PATH`（`REFS` 为 `dN/rM`），缺失引用追加 `!missing=[...]`、导入错误追加 `!import=...`。只读，不创建 `.meta` 或写任何文件；退出码 0（列表为空也 0），不在工程内/参数错误非零。

## `config` 子命令

`geese config get [key]` / `geese config set <key> <value>` 读写工程根 `config/project.toml`（`tools/cli/src/config_cmd.rs`）：

- **get**：无 key 原样输出整份文件；有 key 按 `.` 分段在 toml_edit 文档里寻址（表、inline table、数组表可用数字下标如 `input_mappings.0.key`）。字符串输出内文（去引号），其它标量/数组输出 TOML 文本，表/数组表输出以其最后一段为表头的 TOML 片段；路径不存在或空段报错。
- **set**：`<key>` 任意点分 TOML 路径；`<value>` 先按 TOML 字面量（bool/整数/浮点/引号字符串/数组/inline table）解析，解析失败整串当裸字符串；缺失的中间表自动创建（`Table::new`），中间段是标量/非表数组时报错；`--` 可结束选项（值以 `-` 开头时可不用）。用 `toml_edit` 保留注释、键序与格式；改后序列化与原文不同才通过 `jsonedit::write_if_changed` 原子写盘，内容未变打印「无变化」。
- **写前校验已知字段**（与 `geese validate` 共用 `project::validate_project_toml_text`）：任一已知字段非法时拒绝写入并返回错误；未知段/未知字段原样保留不报错。校验规则：
  - `[project]` 必须存在，`name` 非空字符串，`template` 非空字符串（如存在），`scene` 非空字符串或缺省 `assets/scenes/default.scene.json` 且解析路径必须存在文件；
  - `[game]` 可选，`type` 缺省/`scene`/`python`（其它值拒绝）；`python` 时 `width`/`height` 若存在须为正整数，`module`/`class_name` 非空字符串，`title` 字符串；
  - `[camera]` 可选：`type` 非空字符串，`fov` 0<fov<180，`z_near`/`z_far` >0 且 `z_far > z_near`，`eye_height`/`follow_smooth` >=0，`follow_offset` 为 3 个有限数字；
  - `[player]` 可选：`move_speed`/`jump_impulse`/`capsule_radius`/`capsule_height`/`mouse_sensitivity` 若存在须为 >0 有限数；
  - 引擎段（`[render]`/`[physics]`/`[audio]`/`[editor]`/`[vfs]`/`[log]`）类型先由 `config::EngineConfig::load_toml_from_str` 检查，另查 `render.msaa_samples` ∈ {1,2,4,8,16}、`shadow_map_size`/`default_width`/`default_height` >0、`physics.gravity` 3 元有限数、`physics.fixed_timestep` >=0、`audio.master_volume` >=0、`audio.max_sources` >0、`editor.undo_depth` >0、`editor.autosave_interval_secs` >0、`log.level` ∈ trace/debug/info/warn/error。

## `.import.json` 导入设置

- **位置与形态**：源文件旁追加后缀 `<asset>.import.json`（如 `assets/textures/red.png.import.json`、`assets/models/tri.gltf.import.json`）；不作为独立资产（`geese assets`/AssetDatabase 跳过），AssetDatabase 也不会为侧车生成 `.meta`。Schema/默认值/哈希定义在 `crates/config/src/import_settings.rs`，由 CLI、`asset::cook`、场景资源列表共用。
- **纹理字段**（png/jpg/jpeg）：`version`（缺省 1，仅支持 1）、`format`（`rgba8unorm` / `rgba8unorm-srgb` / `rgba8unorm-premultiplied` / `rgb8unorm`，缺省 `rgba8unorm`）、`mipmaps`（bool，缺省 true）、`quality`（0..=100，缺省 80）、`target`（`desktop`/`mobile`/`android`，缺省 desktop）；全部可选、未知字段拒绝。
- **模型字段**（gltf/glb）：`version`（同上）、`weld_tolerance`（有限非负，缺省 1e-6）、`optimize_vertex_cache`（bool，缺省 true）、`compute_normals`（bool，缺省 true）；全部可选、未知字段拒绝。
- **cook 消费**：`cook_project` 为每个源加载生效设置（无侧车用默认），设置键/哈希与旧格式完全一致（默认哈希兼容）；设置变化使 `--check` 报 stale 并重 bake；模型 cook 尊重 `compute_normals`（缺法线且开启才计算）。`.import.json` 语法/范围/类型不支持时该条目 Failed 并保留旧清单条目，不阻塞其它资产。
- **validate**：默认扫描 `assets/**/*.import.json`，检查源资产存在性、源类型支持、schema/版本/范围与未知字段；错误写入 `ValidationIssue`。

## `anim-graph validate` 子命令

`geese anim-graph validate [--json] [路径...]` 校验动画图文本真源 `.anim-graph.json`（格式定义在 `crates/avatar/src/graph_doc.rs`，与运行时 `AnimationGraphDoc::to_state_machine` 共用一套校验，避免 CLI/编辑器/运行时漂移）：

- 顶层：`version`/`name` 非空、`initial_state` 必须在 `states` 中、`states` 非空。
- 参数：`name` 唯一且非空，`type` 只能是 `float` / `bool` / `trigger`；`float` default 须是数字、`bool` default 须是布尔、`trigger` 不接受 default。
- 状态：名唯一且非空、`speed` 为正有限数；`blend_tree` 为 `single`（clip 非空）或 `blend1d`（parameter 必须已声明为 float、entries 非空且阈值严格递增、clip 非空）。
- 迁移：`from`/`to` 状态存在、`duration` 非负有限；`condition` 为 `always` / `trigger{name}` / `float_greater|float_less{parameter,threshold}` / `float_in_range{parameter,min,max}` / `bool{parameter,value}`，参数必须存在且类型匹配（trigger 参数须为 trigger，float 条件须 float，bool 条件须 bool，`min <= max`）。
- 从 `initial_state` 不可达的状态记为 warning（不影响退出码）。
- 默认扫描 `<工程>/assets/anim_graphs/**/*.anim-graph.json`（跳过隐藏目录/符号链接，深度上限 8）；显式路径可为文件或目录（相对工程根或绝对路径）。`--json` 输出 `{ ok, checked_files, issues:[{file,level,message}] }`；存在 error 退出码 1，全部通过 0。
- 运行时侧通过 `AnimationGraphDoc::referenced_clips()` 可拿到图中引用的剪辑名，`to_state_machine(clip_names)` 在剪辑缺失或校验失败时返回全部错误。

## `script schema` 子命令

`geese script schema <py> [--class <类>]` 从 Python behavior 脚本反射 props schema，输出 JSON 到 stdout（目录 `tools/cli/src/script.rs`）：

- **反射方式**：CLI 不链接 Python/引擎；启动 `python -c <反射脚本>` 子进程（解释器顺序：`$GEESE_PYTHON` → `python` → `python3`，子进程设 `PYTHONIOENCODING=utf-8`），先往 `sys.modules` 注入只含 `behavior` / `audio_play` / `audio_stop` 的 `geese` shim，并把 `behavior`/`audio_*` 放进目标模块全局，再执行目标 `.py`，然后用 `inspect` 扫描所有 `behavior` 子类。脚本顶层 `print` 被重定向到 stderr，不污染 JSON stdout。脚本没有 behavior 子类时返回 `classes: []`；语法/导入/执行错误透传 Python stderr traceback 并以退出码 1 失败。
- **props 推导**：沿 MRO 从基类到子类合并——① `__init__` 的关键字参数（跳过 `self`、`_` 开头、`*args`/`**kwargs`；有无默认值决定 `required`）；② 类级类型注解（`turns: int = 2` 或仅 `turns: int`）；③ 类级公开非可调用属性（如 `speed = 90.0`）。同名冲突时子类 `__init__` 签名优先，类型注解保留 `annotation` 原文。
- **类型归一化**：`type` 取 `int` / `float` / `str` / `bool` / `list` / `dict` / `any`；无注解时按默认值推断（bool 先于 int）；`annotation` 保留原始注解文本或 null；`default` 非 JSON 值退化为 `repr()`；`required` 表示没有默认值。
- **输出**：`path` 为命令行传入的相对路径（绝对路径原样）；`classes` 保持文件内定义顺序；`--class` 缺失时报错并列出可用类名。只读，不写任何文件。

## `set` / `format` / `inspect` 与 `shader check`

- `geese set`：文件相对工程根（或绝对路径）；JSON 路径支持 `objects[0].position` / `textures.base_color.path`（缺失键会创建，数组下标必须存在）；值先按 JSON 解析（数字/布尔/数组/对象），失败当普通字符串；写回规范化 JSON（`serde_json` 固定键序 + 2 空格 + 末尾换行），内容相同不写盘，写盘走同目录 `.tmp` + rename；`--dry-run` 只打印不写。
- `geese format`：缺省扫 `assets/` 下所有 `.json`（跳过隐藏目录/符号链接，深度上限 8）；`--check` 只报告不写盘，有差异退出码 1。
- `geese inspect`：摘要打印场景/材质/UI JSON（具体字段见 `tools/cli/src/jsonedit.rs`）。
- `geese shader check`：对 `render::shader::ShaderRoot::ALL` × 4 个变体（base / instanced / skin / shadow）做 WESL 链接 + naga 解析 + naga 校验；在工程内执行且存在 `assets/shaders/` 时用磁盘源，否则用内嵌源；输出统计（根/变体/检查项/通过/失败/耗时）与失败明细；退出码 0 全部通过 / 1 有失败 / 2 参数错误。

## `validate` 子命令

`geese validate [--json] [路径]` 校验工程下的场景/材质/Prefab JSON、`config/project.toml` 与 `.import.json`：JSON/TOML 语法、核心字段（scene 的 `version`/`name`/`objects`/`models`，material 的 `name`/`base_color`/`emissive`/`alpha.mode`，prefab 的 `version`/`name`/`nodes`/`root_nodes`、children 下标与环、`mesh`/`prefab_ref` 互斥、模型/Prefab UUID 引用存在性）、模型文件与 Python behavior 脚本存在性及 `class <Class>` 定义；`config/project.toml` 校验已知字段规则（见「`config` 子命令」，未知段忽略）；`.import.json` 校验源存在性/类型支持/schema（见「`.import.json` 导入设置」）。省略路径时扫 `assets/scenes`、`assets/materials`、`assets/prefabs`、`assets/**/*.import.json` 与 `config/project.toml`（存在时；跳过隐藏目录与符号链接，深度上限 8）；给路径时只校验该文件并按其类型分派。`--json` 输出 `{ ok, checked_files, issues: [{ file, level, message }] }`；存在 error 时退出码 1。agent 的 `geese_validate_scene` 优先调本子命令，CLI 不可用时回退内置实现。

## 守护进程（`daemon`）

每个工程一个本机常驻守护进程，把对话式开发任务排队交给 Pi 在隔离 git worktree 里执行，并把结果交回编辑器面板：

- **生命周期**：`geese daemon start`（缺省）在工程不在线时以独立进程后台拉起 `geese daemon serve --workdir <工程根>`（Windows `DETACHED_PROCESS | CREATE_NO_WINDOW`），等 `daemon.json` 出现即返回；已在运行则复用。`stop` 先结束任务记录里的 `pi_pid` 与 `preview_pid`，再终止 daemon 并删除记录；`status` 只报告是否在运行。关闭编辑器不影响运行，只有 `stop` 才停。
- **发现与鉴权**：`<工程>/.geese/daemon.json` 记录 `{ pid, port, token, started_at }`；daemon 只监听 `127.0.0.1` 随机端口，连接第一条消息必须是带正确 token 的 `hello`，否则回 `error` 并断开。
- **协议**：本机 TCP + LF 分隔 JSON（JSONL），类型与编解码在共享 crate `tools/agent_protocol`。请求：`hello/list_tasks/create_task/continue_task/cancel_task/preview_task/get_diff/merge_task/discard_task/confirm_decision/init_git/ping`；事件：`hello_ok/tasks/task_updated/chat_delta/confirm_request/confirm_resolved/diff/git_status/error/notice`。
- **任务与隔离**：任务记录落在 `<工程>/.geese/tasks/<id>.json`；同一工程一次只占一个执行槽位（有待确认任务时新任务排队）。启动任务基于当前 `HEAD` 建分支 `geese/<id>` 与 worktree `<工程>/.geese/workspaces/<id>`，主工作区不被触碰。非 git 工程先回 `git_status: false` 与错误，面板一键 `init_git`（`git init` + 首次提交，只补 `.gitignore` 缺失的 `.geese/`）。
- **Pi 桥**：每个任务 spawn `geese-agent --mode rpc --session-dir <工程>/.geese/sessions [--session <file>]`，cwd 为 worktree、`GEESE_CLI_BIN` 指向当前 `geese`；daemon 解析 `message_update`/`message_end`/`tool_execution_*`/`extension_ui_request`/`agent_end`/`response` 事件写入任务对话与状态。`extension_ui_request(confirm)` 转 `confirm_request` 给面板并暂停任务，`confirm_decision` 回来后回 `extension_ui_response`。
- **完成门槛**：`agent_end` 后在 worktree 里跑 `validate` 校验，并按 `geese run` 的规则在 worktree 里启动预览进程，存活到阈值（缺省 3s，`GEESE_DAEMON_PREVIEW_WAIT_MS` 可调）即算通过，随后结束预览进程；不碰主工作区调试窗口记录。失败把错误摘要回喂同一 Pi 会话修复（上限 `GEESE_DAEMON_MAX_REPAIR`，缺省 3 轮），仍失败置 `failed`。通过后 daemon 提交 worktree 剩余改动、记录 diff 与改动文件，置 `pending_review`。
- **交付**：`merge_task` 要求主工作区仍在任务发起时的分支且工作区干净，`git merge --no-ff`；冲突时中止合并且不改主工作区，任务留在 `pending_review`；成功后删 worktree 与分支并置 `merged`。`discard_task` 删 worktree/分支并置 `discarded`。`continue_task` 复用同 worktree/分支与同一 Pi 会话（待确认期间保留子进程；daemon 重启后用 `--session` 重新拉起），追加 prompt 后重新走自验。
- **隔离预览**：`preview_task` 在任务的隔离 worktree 里按 `geese run` 规则（与自验同一套解析，调试开关环境变量同样生效）单独拉起调试窗口，不碰主工作区 `.geese/dev.json` 或窗口；同一任务已有存活窗口时只提示不叠窗，已退出的重新拉起；合并/丢弃/续聊前结束该窗口并清空任务记录里的 `preview_pid`，`daemon stop` 与引擎析构也清理。
- **重启恢复**：启动读任务记录；`queued` 继续排队；`running`/`verifying`/`waiting_confirm` 置 `failed(interrupted)` 可续聊恢复；`pending_review` 保持；旧 `pi_pid`/`preview_pid` 清空。
- **调试开关**：`GEESE_DAEMON_PI_BIN` 可替换 Pi 后端（`.js/.mjs/.cjs` 用 `node <脚本>` 启动，便于无 bun 的测试环境用剧本化假 Pi 跑全流程）。

## 内置 AI Agent（`tools/cli/agent`）

`tools/cli/agent` 是基于 `@mariozechner/pi-coding-agent` 的 TypeScript 工程，使用 `bun build --compile` 打包为单文件二进制 `geese-agent`：
- **系统提示词扩展**：自动注入 Geese 工程结构规范、`.scene.json` 场景格式与坐标系（右手系 Y 朝上）、`.material.json` 材质字段、Python `behavior` 脚本生命周期与错误非零退出策略。
- **内置专属工具**：
  - `geese_project_info`：汇总工程配置、各类资产列表以及 `.geese/dev.json` 调试窗口运行状态。
  - `geese_validate_scene`：静态校验 `.scene.json` 与 `.material.json` 结构及引用的模型/脚本是否存在；优先调用 `geese validate --json`，不可用时回退内置实现。
  - `geese_reload`：后台触发 `geese reload` 并轮询 `.geese/dev.json` 确认新 PID 后立即返回，不阻塞 Agent 对话。
- **危险操作闸门**：`tool_call` 钩子按规则 R1–R9 判定——越界路径/写入 `.git` 或 `.geese`、提权与 `git push`/改 remote/网络命令直接拒绝；删除/破坏、构建/依赖、进程控制、白名单之外的 bash 命令通过 `ctx.ui.confirm` 请求确认（RPC 模式下走 `extension_ui_request`，由 daemon 转面板）；只读白名单命令、Geese 专属工具、worktree 内文件工具放行。每个决定只对当次调用生效。

进程存活与终止走系统命令（Windows `tasklist` / `taskkill /T /F`，类 Unix `kill -0` / `-TERM` / `-KILL`），不为这点功能引入平台 crate。

## 推迟

- 编辑器子命令不接受资源文件参数（那要改四个工具的 CLI）。
- 没有 `stop` / `status` 子命令；`run`/`reload` 都是前台，`reload` 重启后的窗口是孤儿进程，原来那个终端里的 `run` 会退出。
- `run` / `reload` / 编辑器不自动构建（需先 `geese build`）；`build` 不构建 server/client、`geese` 自身与 AI Agent；不支持工程模板选择（只有 `empty`）、不管理多实例/多窗口。
