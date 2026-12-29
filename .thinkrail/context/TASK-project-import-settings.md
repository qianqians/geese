---
id: task-project-import-settings
type: task-spec
status: done
title: geese config get/set 与资产 .import.json 导入设置
parent: tools-cli
---

## Request

补齐工程配置读写与校验，以及每资产 `.import.json` 导入设置：`geese config get/set` 操作 `config/project.toml`（保留注释格式、校验已知字段，允许任意 TOML 路径）；纹理/模型 `.import.json` 由 `geese cook` 消费并按设置参与缓存哈希，非法设置被 `geese validate`/cook 拒绝。

## Product

- **`geese config get [key]`**：无 key 输出整个 `config/project.toml`；给点分路径（如 `project.name`、`camera.fov`、`game.type`、`player.move_speed`）输出该值（字符串去 TOML 引号，其它标量/数组保持 TOML 文本，table/array-of-tables 输出其 TOML 片段）；路径不存在报错退出码 1。
- **`geese config set <key> <value>`**：值先按 TOML 字面量解析（bool/整数/浮点/带引号字符串/数组/inline table），失败则按裸字符串；点分路径缺失的中间表自动创建；任意未知路径允许写入并原样保留；用 `toml_edit` 保留注释/键序/格式；写前校验已知字段（非法值拒绝且不写盘）；内容未变不写盘；原子替换。
- **`geese validate` 扩展**：默认扫描增加 `config/project.toml` 与 `assets/**/*.import.json`（显式路径同样可分派）；校验已知配置字段类型/范围与 scene 引用存在性；校验 `.import.json` schema/版本/范围/源资产存在性，未知字段报错；未知 project.toml 字段保留不报错。
- **`.import.json` 位置与最小字段**（小写扩展名后缀，源文件旁 `<asset>.import.json`，如 `assets/textures/red.png.import.json`）：
  - 纹理（png/jpg/jpeg）：`version`（缺省 1，仅支持 1）、`format`（`rgba8unorm` / `rgba8unorm-srgb` / `rgba8unorm-premultiplied` / `rgb8unorm`，缺省 `rgba8unorm`）、`mipmaps`（bool，缺省 true）、`quality`（0..=100，缺省 80）、`target`（`desktop`/`mobile`/`android`，缺省 desktop）；所有字段可选、未知字段拒绝。
  - 模型（gltf/glb）：`version`（同上）、`weld_tolerance`（有限非负，缺省 1e-6）、`optimize_vertex_cache`（bool，缺省 true）、`compute_normals`（bool，缺省 true）；所有字段可选、未知字段拒绝。
  - 其它类型资产出现 `.import.json` 在 validate/cook 报不支持；`.import.json` 不作为独立资产进入 `geese assets`/AssetDatabase。
- **cook 消费**：`geese cook` 为每个源文件应用其 `.import.json` 的生效设置（缺失用默认值），设置哈希由生效设置生成（默认设置哈希与现有 cook 兼容）；`--check` 对设置变化判为需重做；`geese cook` 重建产物并更新清单；非法 `.import.json` 使该条目 Failed（保留旧清单条目/产物），不阻塞其它资产。模型 cook 现在尊重 `compute_normals`（缺法线且开启才计算）等配置。
- 非目标：不实现纹理 wrap/filter/压缩设置（现有 cooker/runtime 未支持，先不做空字段）；不暴露 MeshCookConfig 中当前不影响 `.gmesh` 产物的 overdraw/tangents 字段；不做配置大表单 UI（用 `geese config`/`geese set`/手改）。

## Design

- **共享导入设置**（新增 `crates/config/src/import_settings.rs`，不依赖 image/cooking，CLI/asset/编辑器共用）：
  - `IMPORT_SUFFIX = ".import.json"`；`ImportKind::{Texture, Model}` 按源扩展名判定；`Format/Target` 枚举与 Serde 字符串与现有 cook settings key 名称一致；
  - `TextureImportFile`/`ModelImportFile` 以 Option 字段 + `#[serde(deny_unknown_fields)]` 解析，`validate()` 检查 version、quality 范围、weld_tolerance 有限非负；
  - `EffectiveImportSettings`（含默认值）；`import_path_for(source)`（追加 `.import.json`）、`load_effective_settings(source) -> Result<EffectiveImportSettings,String>`（无侧车返回默认，非法/不支持类型报错，错误带路径）；
  - `content_hash`（与 cook 相同的 FNV-1a 16 位 hex）、`settings_key()`（输出与现有 `texture:v1;...`/`mesh:v1;...` 相同格式，默认配置哈希不变）、`settings_hash()`；
  - `crates/asset` 增加 `config` 依赖；`cook.rs` 移除本地 key/哈希重复实现（委托 config）；`cook_project` 每源加载生效设置，构造 `TextureCookConfig`/`MeshCookConfig`，失败走 `push_failed`+`carry_over_old_entry`；`cook_mesh` 尊重传入 config（`compute_normals = config.compute_normals && normals.is_none()`，其余字段透传，非引入字段用默认）；
  - `crates/asset/src/database.rs` 扫描时跳过 `*.import.json` 侧车文件，不生成 `.meta`。
- **CLI config**（`tools/cli/Cargo.toml` 加 `toml_edit = "0.22"` 与 `config` 依赖；新增 `tools/cli/src/config_cmd.rs`）：
  - `config get/set` 解析 `DocumentMut` 点分路径；set 先解析 TOML 字面量失败退裸字符串，缺失中间表自动建；改后序列化对比原文，变化才用 `jsonedit::write_if_changed` 原子写；已知字段校验函数放 `project.rs`/`config_cmd.rs`（供 `geese validate` 共用），非法返回错误不落盘。
  - `cli.rs` 增加 `config get/set/--help` 与 `Command` 变体、`CONFIG_USAGE`，`main.rs` 分发；`tools/cli/SPEC.md` 补契约。
- **validate 扩展**（`tools/cli/src/validate.rs`）：
  - 默认 targets 增加 `config/project.toml`（如存在）与 `assets/**/*.import.json`；分派 `validate_project_config` 与 `validate_import_file`；
  - project 校验：TOML 语法、project.name 非空、project.scene 解析路径存在、game.type（缺省/`scene`/`python`，python 时宽高>0）、camera 数值范围/follow_offset 3 元、player 正值等已知字段；未知段忽略；`config set` 复用同一检查。
  - import 校验：用 `config::import_settings` 解析 + 源资产存在性 + 源类型支持；错误写入 `ValidationIssue{file, level:"error", message}`。
  - 更新既有 validate 测试对 checked_files 数量的断言，并新增配置/导入设置错误测试。

## Verification

- `cd crates/config && cargo test` → 10 passed（import_settings 解析/范围/哈希/默认 key/路径助手/加载）。
- `cd crates/asset && cargo test --features cooking` → 59 passed（新增 `.import.json` 改设置触发 rebake、默认哈希兼容、非法侧车 Failed 保留旧条目、model compute_normals/设置哈希、AssetDatabase 跳过侧车）。
- `cd tools/cli && cargo test` → 96 passed（新增 config_cmd get/set（注释保留/中间表创建/未知字段/非法拒绝/不重写）、validate project config+import settings、CLI 解析测试；`test-all` 首轮曾遇 Windows 临时目录权限偶发，独立重跑与全量复跑均通过）。
- 临时工程实跑：`geese create proj` → `geese config get/set`（name/fov/player.move_speed、非法 project.name 拒绝退出 1）→ `geese validate`（有效 3 文件、非法 quality=101 退出 1）→ `geese cook --check`（改 `.import.json` 后 stale 退出 1）→ `geese cook` → `geese assets --type texture` 显示 `up_to_date`。
- `cd tools/edit/scene && cargo test` → 46 passed。
- `bash scripts/test-all.sh` → 全量通过（各 crate 0 failed，`tools/cli` 96 passed；首轮偶发 Windows 临时目录权限错误未重现）。

## Unconfirmed assumptions

- 用户已确认：`config set` 允许任意 TOML 路径并保留原格式；`geese validate` 对已知字段报错、未知字段保留。
- 待确认：模型 `.import.json` 最小字段采用 `weld_tolerance/optimize_vertex_cache/compute_normals`（不暴露当前不参与 `.gmesh` 输出的 overdraw/tangents 字段）。
