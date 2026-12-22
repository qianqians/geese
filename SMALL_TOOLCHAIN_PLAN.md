# Geese 小工具链与幂等契约

> 结论：不做大一统 IDE。把 [COCOS_388_EDITOR_GAP.md](COCOS_388_EDITOR_GAP.md) 里的缺口拆成**一组单用途小工具 + 幂等操作契约**，用「文件是真源、命令是目标态」代替「面板即时编辑 + 内存文档」。
> 基线：Geese HEAD `785df2f`；Cocos 仅作功能参照，不照抄形态。

---

## 1. 为什么小工具能覆盖 Cocos 的主要能力

Cocos 的一体化编辑器里，绝大多数面板本质都是「读一个资产文件 → 改 → 写回」。Geese 已经有正确方向：

- `tools/edit/material` —— 只编辑一份 `.material.json`，球体预览
- `tools/edit/scene` —— 只编辑 `.scene.json`
- `tools/edit/animation` —— 只读预览动画，子网格替换是实验功能
- `geese` CLI —— 找工程、拉工具、构建、运行、AI Agent

缺的不是「一个更大的窗口」，而是**把交互编辑背后的操作全部变成可复用的、幂等的命令**。交互窗口只是这些操作的薄前端；CI、AI Agent、脚本、手工操作走同一套命令，行为一致。

```
             ┌───────────── 源文件（真源）─────────────┐
             │ .scene.json  .prefab.json  .material.json  .wesl … │
             └───────────┬───────────────────────▲──────────┘
                         │ 读                     │ 幂等写回（只在值变化时）
        ┌────────────────┴───────────┐   ┌───────┴────────────────┐
        │ geese validate / inspect   │   │ 单文件小编辑窗口                │
        │ geese set / patch / format │   │ scene / material / prefab / …  │
        │ geese cook / package / build│  └────────────────────────────┘
        └───────────┬───────────────┘
                    ▼
        派生缓存（按内容哈希，可删可重建）：cooked 资产 / shader 缓存 / 打包产物
```

---

## 2. 「幂等」在这套工具里的含义（契约）

幂等 = 以**相同的目标状态**重复调用，结果与调用一次相同、且不产生多余改动。落到工具上定 7 条契约：

| # | 契约 | 说明 / 反例 |
| --- | --- | --- |
| K1 | **源文件唯一真源** | 工具不保留隐藏文档状态（仅 `.data/` 里上次打开记录、字体偏好）；关掉重开、换个工具看，结果一致 |
| K2 | **写「设为」而不是「再做一次」** | `geese set scene.objects[3].color "[1,0,0]"` 而不是 `color += …`；重复执行结果相同 |
| K3 | **ensure 语义的创建/迁移** | `geese new material`、`ensure_default_material_files`、schema 迁移：缺了就补，有了就原样保留，**绝不覆盖**；已有工程再 `create proj` 不改任何文件 |
| K4 | **规范化写回 + 只写变化** | 固定 JSON 排版/键序、LF、原子写（临时文件 + rename）；值未变不写盘、不刷新 mtime，避免无意义的 diff 与热重载循环 |
| K5 | **派生输出可重现** | 缓存与产物按输入内容寻址/带哈希清单，重复 `cook` 第二次是 no-op；产物里不能混入时间戳、随机数、遍历顺序（**反例：`crates/asset/src/bundle.rs` 的 `BundleManifest.created_at` 是 `UNIX 秒`** → 同样输入每次字节不同，要删掉或从内容派生） |
| K6 | **`--check` / `--dry-run` 模式** | 每个修改型命令都能只回答"有没有要改的、哪里改"：`--check` 不改文件、有差异退出码非零（给 CI）；`--dry-run` 打印将变的差异 |
| K7 | **幂等 != 撤销** | 撤销/回滚用 VCS 或变更前快照（如 `.geese/history/<时间>.bak` 或 git diff），不是把正向操作逆着再跑一遍 |

> 与之相关但不强求：「写命令」尽量是**补丁式最小变更**（只写改动的字段）。`.material.json` 的设计已是增量覆盖（继承 glTF 参数，只覆盖声明变量）——材质编辑器保存时也应只写用户动过的字段，否则一次编辑会把继承参数"固化"进文件。

---

## 3. Cocos 面板 → 小工具 / 幂等操作对照

| Cocos 3.8.8 | 小工具方案（替代） | 幂等形态 |
| --- | --- | --- |
| Hierarchy 层级面板 | 无树形面板；`geese inspect <scene>` 打印节点树/清单；`geese set <file> <json路径> <值>` 做结构化修改；scene 小编辑窗口可选显示只读大纲 | `set` 设绝对目标值；拖拽改父级写成"节点父级 = X"，重复执行无变化 |
| Inspector 属性面板 | 按资产类型拆表单：material-editor（已有）、后续 prefab-editor / anim-editor…；通用属性用 `geese set`；或 schema 驱动的只读/可编辑表单组件库放在共享 `tools/edit/` 公共 crate | 表单 = 目标字段 → 写回只改差异；未改不写盘 |
| Scene 视口 Gizmo / 拾取 | scene 小工具内继续做（它本身就是单用途）：拾取选中、变换手柄、吸附；每次拖动提交"变换设为 X" | 拖完落盘一次目标值；重放拖拽到同一位置结果相同 |
| Undo/Redo | 不做全局历史栈。变更前快照（可选 `.geese/history/`）+ 依赖 git / VCS 回滚 | 恢复快照是"把文件设回某内容"，天然幂等 |
| 资源管理器 | `geese assets`（列资产/类型/大小/引用）或 `geese find <模式>`；打开某资产用 `geese open <path>` 路由到对应小工具；文件操作交给系统资源管理器/脚本 | 只读查询；`geese new`/重命名类操作 ensure 语义 + 引用批量更新 |
| 导入设置（模型/贴图…） | 每资产旁边放声明式设置文件（如 `x.png.import.json`）或写进 `.meta` 的 `import_settings`；用 `geese set`/小表单改；`geese cook` 消费它 | 设置文件是状态；cook 按（源哈希+设置哈希）缓存，重复运行跳过 |
| 纹理压缩/自动图集 | `geese cook`（已写但不接线的 `texture_cooker` / `mesh_cooker` / `bundle`） | 内容寻址输出 + 清单；`cook --check` 检测过期；删缓存可重建 |
| 动画剪辑编辑器 | 独立的 `animation-editor` 小窗口（在 animation-preview 上升级），只编辑一份 `.clip.json` / glTF 动画 | 时间轴每次拖拽落盘"关键帧时间设为 t"；事件增删是集合目标态 |
| Marionette 动画图 | 不做可视化状态机画布优先：动画图以文本（JSON/DSL）为真源，`geese anim-graph validate` 校验；需要时再做独立的小画布工具 | 文本真源 + 校验器；画布只是编辑器的另一种视图 |
| Prefab 编辑 | 独立 `prefab-editor` 小窗口（复用 `prefab_loader`），场景里只引用 prefab；覆写写成场景里的声明式字段 | 覆写是"场景里的 override 表"；应用/还原是集合运算 |
| Console | 运行时不带面板：日志写结构化文件（如 `.geese/log/latest.ndjson`），`geese log [--follow] [--level error]` 查看/过滤 | 只读跟随，不修改任何状态 |
| 脚本属性 Inspector | Python 脚本用反射导出一份 props schema（`geese script schema <file>`），编辑用 JSON 或对应小表单 | 只读 schema；写回走 `geese set` |
| 编辑器内预览运行 | `geese run` 保持不变（外部进程）；需要时加 `geese run --watch` 由文件监听触发**受控重载**（材质/场景热重载，不重开进程） | 重载 = 从文件重新物化，不累积状态 |
| Profiler HUD | `geese profile [--seconds N] [--out trace.csv]` 采集 `GpuProfiler`/`RenderStats`；运行时按快捷键临时叠加 HUD | 导出文件覆盖写（确定内容）；HUD 只读 |
| 渲染调试视图 | `geese run --view normals|uv|lighting…` 或运行中热键切换；显示模式是运行时枚举，不改资产 | 参数是状态，不是累积动作 |
| 光照烘焙 | `geese bake-lights`（Lightmap / Probe）输出到内容寻址缓存 + 清单；小工具只做参数设置 | 输入（场景+设置）哈希 → 产物；重复运行跳过 |
| 构建发布 | `geese build [--release] [game|editors|all]`（已有）、`geese package --target <…> --out <…>`；`geese check` 汇总校验 | 构建产物按输入哈希；同输入同输出字节（去掉时间戳） |
| UI / 粒子 / 地形 / 音频 / i18n 专项 | 每个都是独立的小窗口 + 各自文件格式；共享的只是"schema 表单控件"和"原子写回"库 | 同上：文件真源 + 目标态写回 |
| 多语言/主题/布局 | 不做编辑器外壳定制；小工具各用同一套 egui 默认样式即可 | — |
| 扩展系统 | 不做扩展商店/插件 API；扩展能力由 CLI 可组合命令 + `geese ai`（AI Agent）替代 | — |

---

## 4. 需要新建/升级的工具（按优先级）

### 第 0 批：公共底座（先建，其他工具都依赖）

| 项 | 内容 |
| --- | --- |
| `geese` 通用编辑命令 | `geese set <file> <json-path> <value>`（支持 `--json` 值、`--dry-run`）；只做"设为目标值"，写回规范化 JSON + 内容未变不写 + 原子写 |
| 规范化写回库 | 放到共享 crate（可放 `material`/`config` 旁的 `tools/cli`？建议独立 `crates/project-edit` 或放 `asset`）：`write_if_changed`、`format_json`（固定键序/2 空格/LF）、原子 rename |
| `geese validate` | 校验 `.scene.json` / `.material.json` / `.prefab.json` / `.clip.json`…：schema、引用存在性、版本；`--json` 给 CI；把 agent 里 `geese_validate_scene` 下沉共用 |
| `geese inspect` | 只读物化：`inspect scene`（节点树/对象/引用）、`inspect material <name>`（含 glTF 继承 + 补丁合并后的有效参数） |
| `geese format --check` | 统一 JSON 格式；有差异非零退出，可 `geese format` 修复 |
| 去掉产物里的非确定性 | `bundle.rs` 的 `created_at` 移除或改成输入哈希派生；cook 输出排序固定 |

### 第 1 批：资产与材质（对应 TOOLCHAIN_ROADMAP 的 P0）

| 工具 | 幂等要点 |
| --- | --- |
| `geese cook [--force] [--check]` | 输入（源文件 + 导入设置）哈希 → 输出目录 + 清单；已是最新则跳过；`--force` 重建 |
| `geese assets` / `geese find` | 只读：列资产类型、大小、引用、是否过期（cooked 状态） |
| `geese new material|prefab|clip|effect` | 从模板补缺失文件；已存在不动 |
| 材质 v2 + material-editor | schema v2 贴图槽位；编辑器保存时只写用户改过的字段（保持对 glTF 的增量覆盖语义）；预览实时刷新 |
| 纹理导入设置 | 每资产 `.import.json`（type/sRGB/mipmap/wrap/filter/压缩）；`geese set` 可改 |

### 第 2 批：场景与内容

| 工具 | 幂等要点 |
| --- | --- |
| scene 小工具升级 | 增量重建（glTF 导入缓存按内容哈希）；可加只读大纲/选中表单，但仍是"只管一份场景"的小工具 |
| `prefab-editor` 小窗口 | 单文件编辑 `.prefab.json`；场景中的实例覆写（override）写成声明式对象；应用/还原是集合覆盖 |
| `animation-editor` 小窗口 | 单剪辑编辑（关键帧/事件），保存为确定性 JSON；动画图文本 + 校验 |
| 脚本 props schema | `geese script schema <py>` 输出类属性列表；编辑器表单用 |
| 工程设置 | `geese config get/set` 或直接手改 `project.toml`，用 `geese validate` 校验；不做大设置面板 |

### 第 3 批：运行时工具

| 工具 | 幂等要点 |
| --- | --- |
| `geese log [--follow]` | 读 `.geese/log/latest.ndjson`；只读 |
| `geese profile [--seconds N] [--out <file>]` | 采集后覆盖导出；HUD 开关是运行参数 |
| `geese run --watch` / 热重载 | 文件变化 → 重新物化对应资产 → 刷新 GPU 资源；重复保存同一内容不触发变更（内容比较） |
| `geese package --target … --out …` | 输入哈希 → 产物；无时间戳/随机数；`--check` 验证产物是否最新 |
| `geese bake-lights` | 烘焙输出内容寻址；输入不变跳过 |

### 第 4 批：专项小工具（按需，各自独立）

`vfx-editor`（粒子）、`ui-editor`（UI 布局）、`terrain-editor`、`audio-preview`、`i18n-editor`——每个仍是"单用途窗口 + 单类文件 + 幂等写回"；共享的只是 schema 表单控件与原子写回库。

### 明确不做（与 Cocos 的取舍）

- 不做停靠式多面板 IDE、全局编辑历史、扩展市场/插件 API、主题布局定制
- 不做 2D 小游戏/Web/多平台导出矩阵（Geese 是 3D 引擎）
- 不做浏览器内预览调试器（运行时是原生窗口）
- 不为了"像 IDE"而把每个属性都做可视化——JSON + `geese set` + validate 就够用；可视化只给高频、易错的编辑（材质、场景变换、动画时间轴、Prefab 覆写）

---

## 5. 回答「这样够不够用」

- **Cocos 功能的覆盖率**：不靠一个进程里的面板数量衡量，而靠"能否用命令/小工具完成同一件事"。按上表，Cocos 3.8.8 里绝大多数创作能力都有明确的小工具替代物（或明确决定不做）。
- **获得的东西**：无隐藏状态、可脚本化、CI 可校验、AI Agent 可操作、diff 友好、轻量、崩溃半径小（一个小工具挂了不影响其他）。
- **付出的代价**：
  - 没有跨面板联动（在 asset 面板选中→Inspector 立刻显示）：需要靠"小工具对应单一文件"来规避，跨资产操作交给 CLI；
  - 没有统一 undo：依赖 git/快照，用户需要习惯 VCS；
  - 没有统一扩展机制：靠 CLI 组合和 AI Agent；
  - 交互编辑体验上限低于成熟 IDE：复杂图形编辑（动画曲线、状态机画布）最终仍需要独立小工具内的专业画布，不可能只靠 JSON。
- **下一步最值得先做的三件事**（都能直接检测"重复执行无变化"）：
  1. `geese set` + `write_if_changed` + `geese format --check`（公共底座）
  2. `geese validate` / `geese inspect`（承接 agent 校验，复用 `material`/`scene` 解析）
  3. `geese cook`（幂等内容寻址，打通 `texture_cooker` / `mesh_cooker` / `bundle`）
