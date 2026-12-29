---
id: task-asset-inventory
type: task-spec
status: done
title: geese assets/find 与场景编辑器统一资源列表
parent: tools-cli
references: [tools-edit]
---

## Request

补齐资产查询与统一资源浏览：CLI 提供 `geese assets` 与 `geese find` 只读列出工程全部资产（类型/大小/引用/cooked 状态）；`scene` 编辑器左栏从「可选模型」升级为统一资源列表（模型/贴图/材质/场景/Prefab/动画/脚本等）。

## Product

- **CLI 并列命令**：
  - `geese assets [--json] [--type <类型>]`：列出工程全部资产（`assets/**` + `scripts/**/*.py`，排除 `.meta`、`*.import.json` 及隐藏/符号链接文件），每项给出：相对路径、类型、字节大小、`.meta` UUID（若有）、依赖列表、被引用列表、缺失引用列表、cooked 状态（仅可烘焙纹理/模型：`up_to_date`/`needs_cook`/`error`；不可烘焙为 `null`）。
  - `geese find <关键词> [--json] [--type <类型>]`：对同一份资产清单做大小写不敏感过滤（匹配相对路径/文件名/类型/扩展名）。
  - 文本输出每行显示类型、大小、cooked 状态、引用计数与路径；未 cook/缺失引用在行内标记；`--json` 输出结构化清单；无工程/参数错误按现有 CLI 约定退出码 1/2；`--help` 打印用法。
- **双向引用**：同时计算 `dependencies`（本资产引用的其它资产，路径）与 `referenced_by`（引用它的资产路径）；找不到目标的引用进入 `missing_references`。支持场景（models[].path / prefab_instances[].prefab_uuid / script[].path）、材质贴图槽路径、Prefab（model_uuid/prefab_ref UUID）、glTF buffers/images URI、avatar gltf_path、`.anim.json` sidecar → 源模型；引用方/被引用方在 JSON 中排序去重。
- **scene 编辑器左栏统一资源列表**：原「可选模型」面板改为「资源」面板——按类型分组（模型/贴图/材质/场景/Prefab/动画/脚本/其他），顶部搜索框 + 类型筛选 ComboBox；模型条目保留拖拽到视口放置（payload 仍为 `ModelEntry`），其它类型只读展示，悬停显示相对路径/大小/cooked 状态；「刷新」重新扫描。空列表提示。
- 非目标：不做缩略图、不做重命名/移动/删除文件操作、不做缩略图缓存、不在编辑器里改 `.import.json`（走 `geese set`/手改文件）；`geese assets/find` 只读查询。

## Design

- **CLI（`tools/cli/src/assets.rs` + cli/main 接线）**：
  - `AssetEntry { path, kind, size, uuid, dependencies, referenced_by, missing_references, cooked, import_file, import_error }`；`AssetReport { assets }`。
  - 仅用 std + serde_json + `config::import_settings`：扫描 `assets/` 与 `scripts/`（深度 8，跳过隐藏/符号链接），按文件名后缀分类：model（gltf/glb）、texture（png/jpg/jpeg）、material（.material.json）、scene（.scene.json）、prefab（.prefab.json）、animation（.anim.json/.avatar.json）、anim_graph（.anim-graph.json）、ui（.ui.json）、script（.py）、audio（wav/ogg/mp3）、shader（wesl/wgsl）、font（ttf/otf/ttc）、other。排除 `.meta`、`*.import.json`。
  - 读取 `<file>.meta` 取 UUID 并建立 uuid→path 映射；按格式解析依赖路径/UUID（glTF URI 相对 gltf 目录；scene 模型路径先相对场景目录、再工程根；材质贴图槽 path 相对工程根；脚本 path 相对工程根；Prefab model_uuid/prefab_ref 按 UUID 映射）；路径统一 `/` 相对工程根；目标不在清单则写入 `missing_references`；反推 `referenced_by`。
  - cooked 状态：读取 `.geese/cooked/cook.manifest.json`（缺失/损坏按无清单）、用 `config::import_settings` 解析源旁 `.import.json` 得生效设置，按 `config::import_settings::content_hash` 与 `settings_hash` 对比清单条目 + 输出文件存在性；可烘焙类型的侧车非法时 cooked=`error` 并记录 `import_error`。
  - CLI 依赖新增 `config = { path = "../../crates/config" }`（轻量 crate，不链接引擎）；`cli.rs` 新增 `Command::Assets/Find/AssetsHelp/FindHelp` 解析与 usage，`main.rs` 分发；`tools/cli/SPEC.md` 补契约。
- **scene 编辑器（`tools/edit/scene/src/resources.rs` + app.rs）**：
  - `ResourceKind`/`ResourceEntry`/`scan_resources(workdir)` 扫描同范围（editor 只列 `assets/**` + `scripts/**/*.py`），分类同上；为模型生成 `ModelEntry { path, label }` 兼容现有拖拽 payload；cooked 状态用 `asset::cooked::CookManifest` + `config::import_settings` 计算（invalid sidecar → cooked error 文本）；`filter_resources(resources, query, kind)` 纯函数便于单测。
  - `SceneApp` 字段 `groups` 替换为 `resources`；新增 `resource_filter`/`resource_kind`；`refresh_models` 改 `refresh_resources`；`models_ui` 改 `resources_ui`：标题「资源」+ 刷新，搜索框 + 类型 ComboBox，按类型分组折叠列表；模型项 `dnd_drag_source` payload 为 `ModelEntry`，其它只读标签；条目 tooltip 显示 rel/size/cooked/import error。
  - `tools/edit/scene/Cargo.toml` 增加 `config` 依赖；同步 `tools/edit/SPEC.md`。

## Verification

- `cd tools/cli && cargo test assets` → 4 passed（双向引用/缺失引用、cooked up_to_date/needs_cook/import error、过滤、CLI 解析）。
- 手工实跑 `.thinkrail/context/_work/ui-e2e`：`geese assets` 表格输出 type/size/cooked/refs/path；`geese find model --json` 返回 `{assets:[animated.bin, animated.gltf, animated.gltf.anim.json]}`，含双向引用与 `cooked: needs_cook`。
- `cd tools/edit/scene && cargo test` → 46 passed（新增 resources 分类/过滤/cooked/非法 import 测试与 `resources_ui` headless 渲染测试）。
- 规格更新：`tools/cli/SPEC.md`（assets/find 契约与引用解析规则）、`tools/edit/SPEC.md`（scene「资源」面板）。

## Unconfirmed assumptions

- 用户已确认：并列 `assets` + `find`、依赖与被引用双向展示、编辑器左栏按类型分组 + 搜索/类型筛选且模型可拖拽、只读不做文件操作。
