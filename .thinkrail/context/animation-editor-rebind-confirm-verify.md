# 动画编辑器：通道重绑节点二次确认与变更提示实跑验证

> 日期：2026-12-25
> 环境：Windows 桌面（Vulkan/GPU 可用），`tools/edit/animation` debug 构建（`animation-preview.exe`）。
> 工程：`.thinkrail/context/_work/ui-e2e`（自动打开 `assets/models/animated.gltf`）。
> 测试模型：`animated.gltf` 含 `Tri`（node 0）与 `Tri2`（node 1），clip `bob`（1.0s）。验证前从备份恢复 sidecar：translation 通道（name `Move X`，target `Tri (#0)`，4 关键帧）与 rotation 通道（name `null`，target `Tri2 (#1)`，2 关键帧），marker `hit @ 0.67035`。
> 自动化方式：Windows API 置前（`AttachThreadInput` + `SetForegroundWindow`）、`SetCursorPos`/`mouse_event` 点击；窗口切英文键盘布局避免 IME 干扰；截图裁剪边缘后存放在 `.thinkrail/context/ui-check/`。

## 结论

**通过**：选择新节点会先弹出居中确认框，取消保持原绑定，确认后改绑成功并在编辑面板显示绿色变更提示；目标节点已有同属性通道时直接红字拒绝、不弹确认框；重复改绑提示与 sidecar 均符合设计。

## 1) 二次确认：取消

操作：

1. 启动 `animation-preview.exe --workdir <ui-e2e>`，选中 `Tri2 (#1) · rotation · linear`。
2. 在「节点」ComboBox 选择 `Tri (#0)`。

结果：

- 弹出居中窗口「改绑节点？」（`animation-rebind-confirm.png`）：
  - 正文：`将通道 Tri2 (#1) · rotation · linear 从 Tri2 (#1) 改绑到 Tri (#0)？` 与 `全部关键帧时间与数值保持原样。`
  - 按钮：`取消`、`确认改绑`，右上角关闭 `×`。
- 点击「取消」：弹窗关闭，通道仍为 `Tri2 (#1) · rotation · linear`，节点 ComboBox 仍 `Tri2 (#1)`，不出现变更提示，保持未修改状态（`animation-rebind-cancelled.png`）。

## 2) 二次确认：确认改绑 + 成功变更提示 + 保存

操作：

1. 再次选择 `Tri (#0)` → 在确认框点击「确认改绑」。
2. 点击「保存 .anim.json」。

结果：

- 弹窗关闭；通道列表变为 `Tri (#0) · rotation · linear`，节点 ComboBox 变为 `Tri (#0)`；
- 关键帧保持 2 个不变：`0.000s [0.00, 0.00, 0.00, 1.00]`、`1.000s [0.00, 0.71, 0.00, 0.71]`；
- 面板顶部显示绿色提示 `已改绑 rotation：Tri2 (#1) → Tri (#0)`，标题显示 `● 未保存`（`animation-rebind-confirmed.png`）；
- 保存后界面显示「已保存」（`animation-rebind-confirmed-saved.png`），sidecar 落盘结果：
  - translation：`name="Move X"`，`target_node=0`，`target_node_name="Tri"`，inputs `[0.0, 0.5, 0.89329, 1.0]`；
  - rotation：`target_node=0`，`target_node_name="Tri"`，inputs `[0.0, 1.0]`。

## 3) 目标节点已有同属性通道：直接拒绝（不弹确认框）

准备：为构造冲突，在 sidecar 临时加入一个 `rotation @ Tri (#0)` 通道（共 3 个通道：translation@Tri、rotation@Tri2、rotation@Tri），然后启动编辑器（测试后已恢复原 2 通道 sidecar）。

操作：

- 选中 `Tri2 (#1) · rotation · linear`，在「节点」ComboBox 选择 `Tri (#0)`。

结果：

- 不弹确认框；底栏立即红字提示：`节点 #0 已有 rotation 通道（下标 2），不能重绑`；
- 节点 ComboBox 保持 `Tri2 (#1)`，选中通道与关键帧不变（`animation-rebind-duplicate-rejected.png`）。

## 验证命令

- `cd tools/edit/animation && cargo test` → 19 passed（edit 11 + swap 8）；
- `cd tools/edit/animation && cargo build` → 成功；
- 实跑截图：`animation-rebind-confirm.png`、`animation-rebind-cancelled.png`、`animation-rebind-confirmed.png`、`animation-rebind-confirmed-saved.png`、`animation-rebind-duplicate-rejected.png`。

## 备注

- 自动化环境注意：Windows 中文输入法会拦截快捷键/字母输入，验证时把目标窗口切到 `00000409` 英文布局；目标窗口可能被其它应用遮挡，用 `AttachThreadInput` 置前后再点击。均为测试环境问题。
- 测试工程 sidecar 在验证后已恢复为两通道状态（`Move X` translation@Tri + rotation@Tri2 + marker `hit`）；中央 3D 视口在 GDI 截图中的深色背景为已知 Vulkan swapchain 截屏限制。
