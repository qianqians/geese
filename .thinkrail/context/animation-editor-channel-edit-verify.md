# 动画编辑器：通道改名与重绑定节点实跑验证

> 日期：2026-12-25
> 环境：Windows 桌面（Vulkan/GPU 可用），`tools/edit/animation` debug 构建（`animation-preview.exe`）。
> 工程：`.thinkrail/context/_work/ui-e2e`（记录自动打开 `assets/models/animated.gltf`）。
> 测试模型：`animated.gltf` 含两个场景节点——`Tri`（node 0）与 `Tri2`（node 1，同为 triangle mesh），clip `bob`（1.0s）。验证前 sidecar `assets/models/animated.gltf.anim.json` 有 translation（4 关键帧，node 0）与 rotation（2 关键帧，node 0）两个通道，marker `hit @ 0.67035`。
> 自动化方式：Windows API（`AttachThreadInput` + `SetForegroundWindow` 置前、`SetCursorPos`/`mouse_event` 点击、剪贴板 Ctrl+V 输入；窗口切换为英文键盘布局避免中文 IME 拦截快捷键）；截图经裁剪去掉非客户区边缘后存入 `.thinkrail/context/ui-check/`。

## 结论

**通过**：通道自定义名可编辑、持久化到 `.anim.json` 的 `name` 字段并在重启后显示；目标节点可改绑并保留全部关键帧；改绑到已有同属性通道的节点会被拒绝且原绑定不变。

## 1) 通道改名（持久化到 sidecar）

操作：

1. 启动 `animation-preview.exe --workdir <ui-e2e>`，默认选中 `Tri (#0) · translation · linear`。
2. 在选中通道的「名称」输入框粘贴 `Move X`。

结果：

- 通道列表立即显示 `Move X · Tri (#0) · translation · linear`，名称输入框显示 `Move X`，标题旁出现 `● 未保存`（截图 `animation-channel-renamed.png`）。
- 点击「保存 .anim.json」→ UI 显示 `已保存` 与 sidecar 路径（截图 `animation-channel-renamed-saved.png`）。
- sidecar 中 translation 通道写入 `"name": "Move X"`，`target_node`/`inputs`/`outputs` 与 marker `hit` 均不变。

### 清空名称回退自动标签（单测覆盖）

`edit::tests::channel_rename_is_used_in_label_and_empty_name_clears_it` 验证：`rename_channel("mover")` 后标签带前缀；`rename_channel("   ")` 将 `name` 清成 `None`，标签回退 `Tri (#1) · translation · linear`。

## 2) 重绑定节点（保留关键帧）

操作：

1. 重新启动 `animation-preview`（从磁盘加载已带 `"name": "Move X"` 的 sidecar，显示 `Move X · Tri (#0) · translation · linear`）。
2. 选中 `Tri (#0) · rotation · linear`，把「节点」ComboBox 从 `Tri (#0)` 改为 `Tri2 (#1)`。
3. 点击「保存 .anim.json」。

结果：

- 通道列表变为 `Tri2 (#1) · rotation · linear`，「节点」ComboBox 显示 `Tri2 (#1)`；关键帧列表保持 2 个：`0.000s [0.00, 0.00, 0.00, 1.00]`、`1.000s [0.00, 0.71, 0.00, 0.71]`（截图 `animation-channel-rebound.png` 为改绑后未保存状态，`animation-channel-rebound-saved.png` 为保存后「已保存」）。
- sidecar 写盘结果：
  - translation：`name = "Move X"`，`target_node = 0`，`target_node_name = "Tri"`，inputs `[0.0, 0.5, 0.89329, 1.0]`；
  - rotation：`name = null`，`target_node = 1`，`target_node_name = "Tri2"`，inputs `[0.0, 1.0]`；
  - marker `hit @ 0.67035` 保留。

## 3) 重绑到已有同属性通道的节点（拒绝）

准备：为构造冲突，先在 node 0 上通过「+ 添加通道」新建一个临时 rotation 通道（sidecar 出现 3 个通道：translation/rotation@Tri2/rotation@Tri，再保存）。

操作：

1. 选中 `Tri2 (#1) · rotation · linear` 通道。
2. 在「节点」ComboBox 选择 `Tri (#0)`（该节点已存在 rotation 通道，下标 2）。

结果：

- 改绑被拒绝：底栏红字提示 `节点 #0 已有 rotation 通道（下标 2），不能重绑`；
- 节点 ComboBox 仍显示 `Tri2 (#1)`，列表仍为 `Tri2 (#1) · rotation · linear`，关键帧未变；
- 未保存该次操作，sidecar 通道保持不变（截图 `animation-channel-rebind-duplicate.png`）。
- 验证后清掉测试用的临时 node 0 rotation 通道，测试工程 sidecar 保留两通道最终状态（Move X translation@Tri + rotation@Tri2 + marker hit）。

## 自动化检查结果

- `cd crates/avatar && cargo test` → 28 passed（`AnimationChannel` 新字段及 retarget/拼接保名编译通过）。
- `cd crates/scene && cargo test animation_manifest` → 4 passed（新增通道名 roundtrip 与旧 sidecar 无 `name` 兼容测试）。
- `cd tools/edit/animation && cargo test` → 19 passed（`edit.rs` 11 个，含改名/清空、重绑成功保关键帧、重复拒绝、trim/拼接保留名称；`swap.rs` 8 个）。
- `bash scripts/test-all.sh` → 全部 crate 测试通过（`tools/cli` 87 passed）。
- `cd tools/edit/scene && cargo test` → 44 passed；`cd tools/edit/prefab && cargo test` → 6 passed。
- `spec_validate` → `Spec-graph is valid: no issues found.`

## 截图

- `animation-channel-renamed.png`：名称输入 `Move X` 后通道列表显示 `Move X · Tri (#0) · translation · linear`（未保存）。
- `animation-channel-renamed-saved.png`：保存后「已保存」，名称保留。
- `animation-channel-rebound.png`：rotation 通道改绑 `Tri2 (#1)` 后的选中/列表/关键帧。
- `animation-channel-rebound-saved.png`：改绑保存后的界面。
- `animation-channel-rebind-duplicate.png`：重绑到已有 rotation 通道的 `Tri (#0)` 被拒绝，底栏红字提示。

## 备注

- 自动化环境注意：Windows 中文输入法会拦截 `Ctrl+V`/字母键，验证脚本在动画窗口上切换为 `00000409`（英文）键盘布局并使用剪贴板粘贴；目标窗口被其他应用/宿主遮挡时需用 `AttachThreadInput` 恢复前台。均为测试自动化环境问题，不是编辑器缺陷。
- 中央 3D 视口在 GDI 截图中为深色背景（已知 Vulkan swapchain 截屏限制），UI 与 sidecar 写入链路均已验证。
