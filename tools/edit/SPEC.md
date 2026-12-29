---
id: tools-edit
type: module-design
status: draft
title: tools/edit — 开发者单用途小工具
tags: [tools, editor, animation, material, scene]
references: [render-gpu-cache]
---

## 是什么

`tools/edit/` 放**单用途的开发者窗口工具**：一个目录一个工具，各自是独立的 Cargo bin 包（`cargo build` 直接在该目录里跑，不接入 `build.ps1`，也不进 `.vscode/settings.json` 的 linkedProjects）。它们不参与游戏运行时，只把引擎的某个数据侧能力单独拿出来看/改。

这些包（含 `geese` CLI）统一用**静态 CRT**：`tools/.cargo/config.toml` 给 `windows + msvc` 加上 `-C target-feature=+crt-static`，产物只依赖系统 DLL，不再需要 `vcruntime140.dll` 与 `api-ms-win-crt-*`，拷到没装 VC++ 运行库的机器也能跑（代价是二进制变大，例如 `material-editor.exe` 约 +0.2MB）。两个前提：一是在**各自目录里**构建（Cargo 从当前工作目录向上找 `.cargo/config.toml`，在仓库根用 `--manifest-path` 构建读不到它）；二是不要把它提到仓库根——那样 `server/` / `client/` 的 PyO3 `cdylib` 也会被静态化，而 Python 扩展模块必须用动态 CRT。

大而全的编辑器（原 `crates/editor/`）已整体移除——新增编辑能力时**优先加一个这样的小工具**，而不是重建一个多面板编辑器。`scene` 是这条规则的边界形态：它确实有三个面板，但职责仍然单一（只把 `.scene.json` 变成看得见的场景），不是原来那种一个窗口管全部资产、模式、打包、物理调试的全能编辑器。

这些工具和引擎运行时由 `geese` 命令行拉起（见 `tools-cli`）：`geese scene` / `material` / `animation` / `prefab` 找工程根并用 `--workdir` 传进来。

统一的窗口栈：`winit 0.30` + `wgpu 22.1` + `egui / egui-winit / egui-wgpu 0.29`，3D 画面渲染到窗口背景，egui 叠在上面；相机的轨道交互只在指针不落在 UI 上时生效（`egui_ctx.wants_pointer_input()`）。

这套栈有两条**每个工具都要做**的硬性动作，缺一个就出可见故障：

- **装系统中文字体**：egui 内置字体不含 CJK，不装则所有中文都是空框。唯一实现在 `edit_prefs::font`（`CJK_FONT_CANDIDATES` + `install_cjk_font`，候选：msyh / simhei / simsun / PingFang / STHeiti / Noto CJK / 文泉驿），创建 `egui::Context` 后立即调一次；命中哪一款就把它追加到 `Proportional` 与 `Monospace` 两个族的末尾当**兜底**（拉丁字符仍用 egui 自带字体），一个都没读到就只打警告、退化为空框。`font.rs` 里有一条单测钉住这条约定：装之前 `has_glyphs(中文)` 为假、装之后 `Proportional` 与 `Monospace` 都变真（egui 的字体在第一次 `Context::run` 才建立，所以测试要真跑一帧）。
- **渲染前调 `egui_renderer.update_buffers`**：`Renderer::render` 只读它填好的顶点/索引切片，漏调就在首帧 `unwrap` 空切片 panic（细节见下文 `scene` 的 egui-wgpu 0.29 坑），返回的 command buffer 必须一并提交。

## 组成

| 目录 | 包 | 作用 |
| --- | --- | --- |
| `prefs/` | `edit-prefs`（lib） | 共用：「上次打开的东西」记录、`--workdir` 解析、窗口中文字体（`font` 模块，带 `egui` 依赖） |
| `material/` | `material-editor` | 编辑工作目录下的 `assets/materials/*.material.json`，球体实时预览 |
| `scene/` | `edit-scene`（bin `scene`） | 编辑工作目录下的 `assets/scenes/*.scene.json`：左栏拖模型、中间预览、右栏改 JSON |
| `animation/` | `animation-preview` | 加载 glTF/GLB，播放/拖动剪辑并编辑关键帧/事件/裁剪拼接/保存 `.anim.json` sidecar，看蒙皮网格 |
| `prefab/` | `prefab-editor`（bin `prefab-editor`） | 编辑工作目录下的 `assets/prefabs/*.prefab.json`：文件列表、节点树/属性表单、嵌套 Prefab 覆写、JSON 全文 |
| `agent-panel/` | `agent-panel`（lib） | 共用 AI 后台开发聊天面板：连接本机 `geese daemon`，展示任务/确认卡片/diff 并触发合并、丢弃、续聊 |

## 工作目录（`--workdir`）

每个工具启动时**必须**指定一个工作目录：`<工具> --workdir <目录>`。

- 缺参数、给出未知参数、`--workdir` 缺值 → 打印用法并以码 2 退出；目录不存在则自动创建。
- 工作目录在本次运行内**不可切换**，换目录就是重启带另一个参数（UI 里没有切换入口）。
- 工具的**运行数据全部落在工作目录内**，不写 `%APPDATA%` 或任何用户级配置目录：记录在 `<工作目录>/.data/<app>.json`。
- 创建 `.data` 时顺手保证 `<工作目录>/.gitignore` 含 `.data/`——工作目录很可能本身就是 git 仓库。文件不存在则创建，已存在则**只在缺失时追加一行，从不覆盖**原有忽略规则。

## AI 后台开发面板（`agent-panel`）

`agent-panel` 是 egui 共享库组件，通过本机 TCP JSONL（协议类型在 `tools/agent_protocol`）连接每个工程一个的 `geese daemon`（见 `tools-cli`）：

- 首次展开面板时读 `<工作目录>/.geese/daemon.json` 探测 daemon；不在线就用 `geese daemon start` 拉起（找不到 `geese` CLI 时报错提示先构建 `tools/cli`），完成 token 握手后订阅事件；非 git 工程显示「初始化 Git 仓库」按钮。
- 面板提供历史任务列表（排队中/执行中/等待确认/验证中/待确认/已合并/已丢弃/失败）、聊天与流式文本、危险操作确认卡片（允许/拒绝）、diff 与改动文件、合并到当前分支/丢弃/继续对话调整/取消任务；待确认任务可点「预览」在隔离 worktree 里单独起调试窗口（不顶掉主工作区窗口），并显示预览 pid。
- 编辑器窗口不在前台时，任务进入待确认或失败会发系统通知（Windows PowerShell `NotifyIcon` 气泡 / macOS `osascript` / 其它 Unix `notify-send`，后台线程启动，失败静默忽略，不引入平台 crate）；手动取消不通知。
- 四个编辑器都挂载了同一面板：`scene` / `prefab` 在工具栏「AI 助手」开关，`material` 在左侧「材质」标题行「AI 助手」开关，`animation` 在左侧「剪辑」标题行「AI 助手」开关；展开后在右侧显示可调宽度面板。

## 共用约定：上次打开的东西（`edit-prefs`）

- 记录固定写到 `<工作目录>/.data/<app>.json`，内容 `{ "entries": { "<key>": { "name", "path" } } }`。
- **路径编码**：目标在工作目录内 → 存相对路径（分隔符统一为 `/`，整个工作目录可以搬家）；在工作目录外 → 存绝对路径；指向工作目录本身 → 存 `.`。对外暴露的 `LastOpened.path` 始终是已解析的绝对 `PathBuf`，调用方不需要知道存储形式。`.` 解析时会还原成工作目录本身（`workdir.join(".")` 与原路径在 `PathBuf` 上并不相等，这是个已用单测钉住的坑）。
- 启动优先级统一为：**记录（且路径仍存在）→ 原生对话框（`rfd`）→ 空状态**。命令行不再直接指定被打开的资源（工作目录已经占了唯一的启动参数）。用户在对话框里取消，就停在空状态，工具不会自己挑一个文件。
- 只有**成功**打开的资源才写记录；打开失败只报错、不覆盖记录，下一次启动还能重试同一路径。
- 记录读写失败、坏 JSON、`.data` 建不出来都退化为空记录并打日志——工具本身绝不能因为记录而启动失败。
- 内容未变时不落盘（`Prefs::set` 内部短路），切换选中项导致的写盘不会成为高频 IO。
- 旧版本写在 `%APPDATA%\geese\` 的记录**不迁移也不读取**：新工作目录从空记录开始。迁移规则需要长期维护「哪些工作目录已迁移过」，而丢的只是一次「上次打开」的便利。

## 工具契约

### `prefab-editor`

用法 `prefab-editor --workdir <工作目录>`（包 `prefab-editor`），记录键 `prefab`（上次编辑的 `.prefab.json`）。窗口纯 egui（无 3D 预览）：左栏 Prefab 文件列表、中栏节点树与节点表单、右栏 JSON 全文，工具栏含新建/保存/重新载入/格式化/刷新列表/AI 助手，`Ctrl+S` 保存。

- **文件**：递归扫描 `<工作目录>/assets/prefabs/*.prefab.json`（跳过隐藏目录/符号链接，深度上限 4）；新建/保存时规范化 2 空格 pretty + 末尾换行，并在缺失时自动补 `.prefab.json.meta`（由 `asset::meta::create_meta_for` 分配 UUID，场景编辑器可立即按 UUID 引用）。
- **JSON 真源**：右侧全文可编辑；每次改动解析并刷新节点树/校验问题（JSON 解析失败只报错、禁用节点表单）。保存前做语义校验（`version`/`name` 非空、`nodes`/`root_nodes`、children 下标与环、`mesh` 与 `prefab_ref` 互斥、model_uuid/prefab_ref 非空、程序化类型与 color/dimensions、transform 三元数组），有问题拒绝保存并显示全部问题。
- **节点编辑**（`src/prefab_edit.rs`，纯 JSON 操作，带单测）：节点树按 `root_nodes`/`children` 展开（环/孤儿安全显示）；新增 `组 / 方块 / 球 / 模型引用 / 嵌套 Prefab`（挂当前选中节点下，未选中作为根；节点名自动去重）；删除节点时其子节点提升到父级（或根），所有下标引用同步重排；父级 ComboBox 修改父子关系（校验自引用/后代成环，自动从旧父级/root_nodes 摘除）；名称、三轴变换；几何类型切换（组/模型引用/程序化网格/嵌套 Prefab，互斥字段自动清理）；程序化 `object_type`/颜色/尺寸、模型 `model_uuid`/`mesh_name`、嵌套 `prefab_ref` 与 `overrides`（平移/旋转/缩放可选覆写）。
- **限制**：不含 3D 预览（实例化预览在 `scene` 编辑器与运行时）；physics/navmesh/character_controller 字段仍在右侧 JSON 编辑；无独立 `.prefab.json` 菜单撤销栈（JSON 全文改回即可）。

### `animation-preview`

用法 `animation-preview --workdir <工作目录>`，记录键 `model`，记录的是模型文件名 + 路径（工作目录内为相对路径）。模型**只**来自记录或文件对话框，对话框初始目录为工作目录。左侧剪辑列表/子网格替换、底部播放控制与时间轴、右侧「动画编辑」面板，中央实时 3D 预览。

- **加载走引擎真实路径**：`scene::import_scene(path, 8, 6)` 一次拿到网格 / 蒙皮 / `MaterialLibrary` / 节点层级 / `AnimationClip`，因此 `scene` 的默认 features（`physics` + `navmesh`）也被拖进来——`manifest.rs` 用了 `physics::` 而没有任何 `cfg` 门禁，关掉 feature 无法编译。这是接受的编译成本，不是遗漏。`import_scene` 会自动应用模型旁的 `<model>.gltf.anim.json` sidecar（存在则整套替换 glTF 自带动画，见 `crates/scene/src/animation_manifest.rs`；格式错误直接报错）。
- **每帧**：`Scene::update_animation(&mut player, dt)`；播放时 `dt` 为真实帧间隔，暂停/拖动时间轴时传 `0.0` 原地重采样。`avatar::sample_clip` 每次调用都会先把所有节点重置回 `base_transform` 再采样，所以 `dt = 0` 是定位到任意时间的合法手段，不需要第二套采样代码。
- **动画编辑**（右侧面板；逻辑在 `src/edit.rs`，纯逻辑带单测）：
  - 剪辑：新建空白剪辑、复制（`_copy` 去重）、删除（至少保留一个）、改名、时长；裁剪区间 `[start,end]`（Linear/Step 在边界采样补关键帧；CubicSpline 保留区间内原关键帧）；「拼接下一个」把当前剪辑与下一个合并成新剪辑（相同 `(target_node, property, interpolation)` 通道按时间合并、事件标记顺延）。
  - 通道与关键帧：通道区「新建」行选择目标节点（场景节点名 + `#下标`）、属性（translation/rotation/scale）与插值后点「+ 添加通道」新建——自动在 0 秒插入一个取节点当前局部变换的关键帧（rotation 用当前四元数）并选中新通道与关键帧；同一剪辑已存在同 `target_node + property` 通道时拒绝新建、改为选中既有通道并提示；选中通道点「删除通道」弹二次确认窗口，确认后删除整个通道及其关键帧（至少保留空通道列表，不自动删剪辑）。选中通道后可编辑「名称」（可选自定义通道名，持久化到 `.anim.json` 的 `name` 字段；清空回退自动标签；列表显示 `名称 · 节点 · 属性 · 插值`，旧 sidecar 无 `name` 字段保持兼容）与「节点」（ComboBox 改绑目标节点：选择不同节点时先弹居中二次确认框，显示通道标签、旧节点 → 新节点与「全部关键帧时间与数值保持原样」，取消/关闭保持原绑定；确认后只改 `target_node` 并保留全部关键帧，成功后编辑面板显示绿色提示 `已改绑 <property>：<旧节点> → <新节点>`，切换剪辑/重开模型时清除。目标节点已有同属性通道时（排除自身）不弹确认框，直接底栏红字拒绝并保持原绑定，与新建的禁止重复策略一致）。选通道后可改插值（linear/step/cubic_spline，涉及 cubic 时输出展开/收缩并把切线置零）、在当前预览时间插入关键帧（按当前通道采样值）、选关键帧改时间（自动重排）与值（平移/缩放 `[x,y,z]`，旋转四元数 `[x,y,z,w]`；CubicSpline 只改 value token）、删除关键帧。
  - 事件标记：在当前预览时间添加命名事件、逐条改时间/名称、删除；按时间排序。
  - 保存：`保存 .anim.json` 把当前全部剪辑写 `<model>.gltf.anim.json`（2 空格 pretty + 末尾换行）；sidecar 是文本真源，导入时整套替换 glTF 动画；`geese run --watch` 监听 `.anim.json` 触发场景重载即可看到修改后的动画。编辑后界面标「● 未保存」，未保存不影响当前预览内存中的采样。
  - 已知限制：不能改通道属性类型（translation/rotation/scale 只在新建时选择）；不能重命名场景节点本身；CubicSpline 切线不可编辑；四元数分量直接编辑不做归一化；裁剪区间外的标记丢弃；sidecar 重名剪辑保存报错。
- **渲染**：`Scene::render_queue(&scene_renderer, None)` —— `None` 表示不做视锥/octree 剔除，被动画驱动的对象一律参与（`update_animation` 不重建 octree，动画物体也只走 `dynamic_indices`）。
- UI：左栏剪辑列表（点选即切剪辑并从头播）、底部 ComboBox + 播放/暂停/重置 + 可拖动时间轴（拖动期间暂停、松手恢复原播放状态）、底部状态栏显示文件名/路径/关节数/剪辑数/工作目录。

### `material-editor`

用法 `material-editor --workdir <工作目录>`，记录键 `project`，记录的是上次选中的材质文件名（路径恒为工作目录，存为 `.`）。

- **工作目录就是项目目录**：材质从 `<工作目录>/assets/materials/` 读写，构造时直接 `MaterialStore::open`（其内部 `ensure_default_material_files` 补齐内置材质）。
- 项目由启动参数唯一决定、运行期间不可切换，所以没有「选择项目/更换项目」入口；打不开时左栏显示错误文本。
- 启动时用记录里的材质文件名定位选中项，不存在则落到第 0 个；切换选中材质即写回记录。
- **参数面板**：编辑标量参数与 5 个 v2 贴图槽位（基础颜色/金属度-粗糙度/法线/AO/自发光）：每槽显示当前路径与生效色彩空间（缺省按槽位：颜色图 sRGB、其余线性），`选择…` 用原生文件对话框挑 PNG/JPEG（工程内路径存相对工程根、`/` 分隔，工程外保持绝对路径），`清空` 删除该槽声明。
- **预览**：预览球每帧同步标量参数；贴图只在切换材质或贴图槽变化时重载（`material::apply_material_textures`：优先读 `.geese/cooked` 的 `.gtex`，过期/缺失则回退源图并生成 mip；失败只计数并写状态栏/日志）。
- **保存**：写回 v2 `MaterialAsset`（标量全部显式写出；`textures` 只写有路径的槽位，空则不落盘）。

### `scene`

用法 `scene --workdir <工作目录>`（包 `edit-scene`），记录键 `scene`，记录的是上次编辑的场景文件。三栏：左层级大纲与统一资源列表、中场景预览、右 Inspector/JSON。

- **输入**：左栏「资源」统一列表递归扫 `<工作目录>/assets/**` 与 `<工作目录>/scripts/**/*.py`（跳过隐藏目录/符号链接/`.meta`/`*.import.json`，深度上限 8），按类型分组（模型/贴图/材质/场景/Prefab/动画/动画图/UI/脚本/音频/着色器/字体/其他），顶部搜索框按相对路径/类型大小写不敏感过滤 + 类型 ComboBox；模型条目保留拖到中间视口放置（payload 为 `ModelEntry`），其它类型只读展示，悬停 tooltip 显示相对路径/大小/cooked 状态（纹理/模型对照 `.geese/cooked/cook.manifest.json` + `.import.json` 生效设置哈希，非法导入设置标错）；扫描纯只读不写 `.meta`。场景文件从记录/本工作目录下的 `assets/scenes` 选，`新建` 从 `SceneManifest::empty` 开一个无路径的文档。
- **层级大纲**（左栏第一列）：从当前 JSON 文本构建 `models`/`objects`/`prefab_instances` 树——`parent` 字段引用另一条目的 `id`（`ModelRef.parent`、`SceneObjectDef.{id,parent}` 都是清单可选字段；旧文件对象无 id 时显示 `#下标`）。支持搜索过滤（命中项保留祖先）、点击选中（与视口/Inspector 共用选中状态）、`+cube/sphere/cylinder/plane` 新增（选中 model/object 时挂到它下面，缺 id 先自动补）、复制（`<id>_copy` 去重）、删除（清理指向被删条目的 `parent`）、ComboBox 改父级（校验父级存在、不自引用、不成环）。所有改动走 JSON 文本真源并自动应用/保存。预览里用黄色方框标出选中条目的世界位置（含父级层级变换）。
- **视口交互**：单击（未拖拽相机）用相机射线拾取运行时 `SceneObject` 的 AABB，命中映射回清单条目——程序化物体按 `manifest.objects` 顺序，模型按根对象（`entity_type == "model"` 且节点无父级）出现顺序；Shift/Ctrl/Command 点击切换多选，点空白清空。选中项叠画蓝色 AABB 线框。左键拖拽旋转轨道相机、中键平移、滚轮缩放；Gizmo 拖拽期间相机不跟随旋转。
- **Transform Gizmo**：主选中条目上画世界轴手柄，工具栏/快捷键切换模式与坐标系——`W` 移动（轴线段+圆头）、`E` 旋转（三环）、`R` 缩放（轴线段+方块）；`X` 切换世界/本地轴（本地轴取条目世界矩阵列方向归一化）；工具栏「吸附」开关让平移按 0.25、旋转按 15°、缩放按 0.1 步进。平移同时移动多选条目（通过 `local_translation_for_world` 换算本地平移保留父级世界增量），旋转/缩放只作用于主选中。拖拽期间每帧从开始快照重算并只改文本不重建，松手才 `request_apply` 触发场景重建。`F` 聚焦主选中（轨道焦点移到条目世界位置），`Delete`/`Backspace` 删除选中并自动压快照。
- **撤销/重做**：基于场景 JSON 文本快照（上限 100 步），层级新增/复制/删除/改父级、Gizmo 拖拽与 Inspector 修改前压栈；`Ctrl+Z` 撤销、`Ctrl+Shift+Z`/`Ctrl+Y` 重做，工具栏也有「撤销」「重做」。文本输入框聚焦时不拦截快捷键。
- **Inspector 表单**（右侧场景 JSON 上方的可调高度面板）：编辑主选中条目——`id` 与父级 ComboBox（Prefab 不支持父级）；位置/旋转/缩放三轴 DragValue；物件额外有类型（plane/cube/sphere/cylinder）、颜色拾色器、tag；模型可改 path；Prefab 可改 prefab_uuid，并按当前 Prefab 清单列出每个节点（`Root/Tower · cube`）的覆写表：平移/旋转/缩放与程序化网格颜色，改动写入 `prefab_instances[].overrides`（键为节点路径），支持「还原该节点」「还原全部」；覆写表逻辑在 `prefab_overrides.rs`（纯 JSON，可单测），写回走 `apply_prefab_actions` + 撤销快照。只读显示脚本数量。逻辑在 `inspector.rs`：`read_entry` 读出字段，`apply_edit` 只写 `before` → `after` 变化的字段，id 改名会同步改写所有子条目的 `parent` 并校验唯一/非空/被引用不能清空，父级改动复用 `hierarchy::set_parent` 校验成环。Inspector 修改走 400ms 防抖重建（拖动数值不会每帧重建），按 700ms 合并一次撤销快照；多选时只编辑主选中项。
- **脏状态**：`SceneDoc` 记录最近一次成功写入磁盘的文本（`open` 时即等于文件内容，不再把刚打开的文件误判为未保存）；工具栏 `● 未保存` 与自动保存都按 `text != saved_text` 判断，撤销回磁盘文本时会恢复「已保存」。
- **场景层级加载**：`crates/scene` 的 loader 在所有节点建好后按 `id` 解析 `parent`（跳过缺失父级/自引用/成环），把子根节点挂到父节点 `children` 上，再由 `update_world_transforms` 传播世界变换。
- **预览**：重建时打开 `AssetDatabase`（扫描 `<工程>/assets` 并自动补 `.meta`），把 Prefab UUID→路径解析成 `prefab_loader::instantiate_prefab_with_overrides` 实例化到预览场景，`prefab_instances[].overrides` 的声明式覆写表（键 = 节点路径如 `Root/Tower`，字段 `translation`/`rotation`/`scale`/`color`）在实例化时生效；再 `Scene::render_queue(&renderer, None)`，与运行时加载路径一致。环境光/方向光取自 manifest 的 `environment`，空光照时给一盏默认方向光。相机是轨道相机，取景用**各对象 aabb 的并集**（`Scene::bounds` 在空场景/微小场景下是 ± 100 默认盒或含模型导入的畸形边界，会给出离谱距离），距离下限 2.5。
- **拖入模型**：从左侧按住拖到中间，落点 = 光标射线与 `y = 0` 平面的交点（接近水平时截断在 1000 单位）；松手往 `models` 末尾追加 `{id, path, transform.translation}`——`id` 由文件名净化后去重，`path` 相对场景文件目录（无法相对化时写绝对路径），`translation` 保留两位小数。写入方式是「解析 → 改值 → 2 空格 pretty → 整段替换」，因此光标位置会丢；当前文本解析失败时**拒绝拖入**并提示先修 JSON。落点写完后相机焦点挪到该点。
- **改 JSON**：右栏是可编辑全文（等宽 + 行号 + 「格式化」）。停止输入 400ms 后解析并重建；解析或加载失败时画面停在上一版有效场景，错误写进右栏底部与状态栏，不弹窗。同一份文本只尝试一次（失败后不会每帧重试）。
- **保存**：`保存` 按钮 / `Ctrl+S`；此外每次**成功**应用后也会自动写回当前文件（内容未变不写）；还没路径的场景（新建）在第一次成功应用时弹一次「另存为」，用户取消后不再纠缠、继续只在内存里编辑。打开/保存成功才写记录。
- **重建前必须调 `WgpuSceneRenderer::clear_resource_cache()`**（见 `render-gpu-cache`）：旧网格释放后新顶点数组可能复用同一地址，命中旧指针键会画出上一套几何。
- **egui-wgpu 0.29 的坑**：`Renderer::render` 只读 `update_buffers` 填好的顶点/索引切片，漏调就 `unwrap` 空切片 panic。三个工具都需在渲染前调用（共用的两条硬性动作见上文）。
- **中文字体**：启动时调 `edit_prefs::install_cjk_font`（实现与候选列表见上文）。

`script` 字段（物件的 Python behavior）在这里只被原样保留、**不执行**——运行的脚本见 `game-runtime-behaviors`。

重建复用 `scene::loader::GltfImportCache`（按「路径 + 文件内容哈希」缓存导入结果，未变化的 glTF 不再重新解析；每次应用仍重建合并后的 Scene/GPU 队列）；`prefab_instances` 走 `AssetDatabase` + `prefab_loader` 实例化（缺失 UUID/清单/依赖报错时保留上一版场景），状态栏显示「Prefab 实例 N」。程序化物体统一「单位网格 + 节点 `scale = manifest.scale`」，plane/cube/sphere/cylinder 的 scale 都以同一方式生效（已修复此前 sphere/cylinder 忽略 scale、预览 1 倍尺寸的问题）。

### `animation-preview` 的子网格替换
左栏「子网格」段可以把当前模型的某个对象换成另一个网格（来自同一个文件或另一个 glTF/GLB），动画照旧播放——手工试一次部件换装。实现分三层：`swap.rs`（纯算法）→ `model.rs`（源文件/记录/保留网格）→ `app.rs`（UI）。

**入口**：点列表项选目标（默认第 0 个）→ 「换源文件…」→ 二级窗口「源网格」里点一项即替换。已替换的目标标 `[已替换]` 并显示来源，「恢复选中」/「全部恢复」换回原网格。

**蒙皮规则**（节点没有名字，跨文件只能按关节下标对应）：

| 目标 | 源 | 行为 |
| --- | --- | --- |
| 有 skin | 有 skin，关节数相同 | 新 `Skin` = 目标的 `joints` + 源的 `inverse_bind_matrices` |
| 有 skin | 有 skin，关节数不同 | 拒绝，状态栏红字报两边关节数 |
| 有 skin | 无 skin | 刚性换上（`skin = None`、`has_skin = false`），跟着目标节点变换 |
| 无 skin | 无 skin | 纯几何替换 |
| 无 skin | 有 skin | 拒绝（没有可对应的骨架） |

拒绝路径不留下任何改动（已用单测钉住：skin 数量与句柄不变）。若两边关节**顺序**不同，画面会绑错骨头——这是无法用下标校验的前提，而不是可以容忍的巧合。

**材质**：源文件加载时 `MaterialLibrary::append_library` 整库搬一次拿到偏移（纹理句柄由它重映射），替换时源网格的材质句柄只加偏移；同一路径重复载入复用已有容器。

**被换下来的网格由调用方持有**：`swap::apply`/`swap::restore` 把换下来的网格**返回给调用方**，由 `LoadedModel::retired_meshes` 持有。历史上这是必须的——那时 `render` 的 mesh 缓冲缓存键是「顶点指针 + 长度」，旧网格释放后新网格若复用同一地址就会命中旧键、渲染出上一套几何；现在键换成了构造时分配的 `MeshId`（见 `render-gpu-cache`），这个隐患已经不存在，保留机制只是**无害的冗余**（不再释放内存）。将来清理时可以直接改成 `drop`，不必再维护「永不释放」这条纪律。

**网格名字**：`crates/scene` 导入时把 glTF 的 node/mesh 名字记进 `SceneNode.name` / `SceneObject.mesh_name`（新增字段）。它们**只用于显示**，缺失时退化为 `节点 #id` / `网格 #index`，不参与任何查找。

## 已知限制

- 场景编辑器视口拾取只做 AABB 求交（不做三角形级精确拾取、不穿透被遮挡的最近命中之外的筛选），且 Prefab 实例化出来的子对象还没有映射回 `Selection::Prefab`（只能在层级大纲选中实例，不能在视口点选 Prefab 内部节点）；多选旋转/缩放与 Inspector 只作用于主选中；Gizmo 尺寸按相机距离线性缩放，未做屏幕空间恒定像素补偿；层级拖拽（DnD 改父级）未实现，目前用下拉框。Inspector 只覆盖条目基础字段、变换与 Prefab 覆写表；script / physics / navmesh / events 等组件仍在右侧 JSON 里编辑，Inspector 对 id 的非法中间输入（如清空必填 id/改重名）会报错并回退到 JSON 原值。
- `render::MAX_JOINTS = 32`：单个蒙皮超过 32 个关节时，多出的关节被静默丢弃、网格扭曲。`animation-preview` 因此在状态栏常驻 `关节 N / 32` 并对超限标黄——让人能区分「模型/引擎上限」与「工具坏了」。修上限属于渲染器层的另一个任务。
- **蒙皮阴影已支持**：WESL 变体系统把阴影作为单独变体（`ShaderVariant::for_shadow`：蒙皮网格置 `skin` + `shadow`，其余走 base），`shadow_pass.rs` 按 `(variant, vertex_layout)` 选择 pipeline，蒙皮网格投出的阴影跟随真实动画姿势。旧实现「`shadow_depth.wgsl` 不处理 skin、阴影停在绑定姿势」的限制已解除。
- 预览工具按目录独立构建，没有共享的构建脚本或 CI 目标；没有 glTF 测试资源，蒙皮效果靠本地实跑验证。

## 非目标

- 不做骨骼线框/关节可视化、地面网格与坐标轴。
- 不做速度倍率、循环开关、动画 marker 运行时触发提示（原 `crates/editor/src/animation_panel.rs` 有过）。
- 不支持把文件拖进窗口加载（模型一律走「记录 → 对话框」）。
- 不做运行中切换工作目录，也不迁移旧 `%APPDATA%\geese\` 记录。
- 不做工作目录内的文件浏览器（选模型仍用系统原生对话框，只是以工作目录为初始目录）。
- 子网格替换不持久化（关闭即丢）、不写回资产文件、不支持按骨骼名重绑。
