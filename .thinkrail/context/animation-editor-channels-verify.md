# 动画编辑器：新建 / 删除通道实跑验证

> 日期：2026-12-25
> 环境：Windows 桌面（Vulkan/GPU 可用），`tools/edit/animation` debug 构建（`animation-preview.exe`），代码提交 `7c51952`。
> 工程：`.thinkrail/context/_work/ui-e2e`（启动记录 `.data/animation-preview.json` 自动打开 `assets/models/animated.gltf`）。
> 测试模型：临时手写 glTF（`animated.gltf` + `animated.bin`），剪辑 `bob`（1.0s），节点 `Tri`（node 0）带 translation / rotation 两个 linear 通道；验证开始时已有 sidecar `assets/models/animated.gltf.anim.json`（translation 关键帧 `[0, 0.5, 0.89329, 1.0]`、rotation `[0, 1.0]`、marker `hit` @ `0.67035`）。

## 结论

**通过**：通道新建、同节点同属性重复拦截、删除二次确认（取消 / 确认）与 `.anim.json` 保存/重读全部按设计工作。验证期间只发现确认弹窗文本在窄宽度下换行成单字，随后把 `egui::Window` 设为 `default_width(430.0)` 并重跑 `cargo test` / `cargo build` / 弹窗实跑，弹窗现在居中且提示单行显示；逻辑未改动。

## 验证步骤与结果

### 0) 单元测试与构建

```bash
cd tools/edit/animation
cargo test
# test result: ok. 16 passed; 0 failed
cargo build
# Finished `dev` profile
```

- 新增 3 个 `edit::tests`：`pose_value_reads_current_transform_and_falls_back_to_defaults`、`add_channel_creates_initial_key_and_rejects_duplicates`、`delete_channel_removes_whole_channel_and_bounds_check`。
- `spec_validate` → `Spec-graph is valid: no issues found.`

### 1) 新建通道（Scale / 当前姿态）

操作（真实窗口鼠标交互）：

1. 启动 `animation-preview.exe --workdir <ui-e2e>`，右侧「动画编辑」显示 2 个通道（translation / rotation）与 1 个 marker。
2. 在「新建」行把属性从 `translation` 改为 `scale`，节点保持 `Tri (#0)`、插值保持 `linear`。
3. 点击「+ 添加通道」。

结果：

- 通道列表新增并选中 `Tri (#0) · scale · linear`，显示 `关键帧（1）`：`0.000s [1.00, 1.00, 1.00]`（取自节点当前局部 `scale = [1,1,1]`）；
- 关键帧编辑区显示 `时间 0.000`、`值 1.000 1.000 1.000` 与「删除关键帧」；
- 标题旁出现 `● 未保存`，原有 `事件标记（1）` `hit @ 0.670` 保留。
- 点击「保存 .anim.json」后写盘成功，UI 显示「已保存」及 sidecar 路径。

保存后的 sidecar 通道（节选）：

```text
translation linear inputs=[0.0, 0.5, 0.89329, 1.0]
rotation    linear inputs=[0.0, 1.0]
scale       linear inputs=[0.0]          outputs=[[1.0, 1.0, 1.0]]
markers=[{ "time": 0.67035, "name": "hit" }]
```

### 2) 重复通道拦截

- 在同一剪辑上保持属性 `translation`（已有通道），再次点击「+ 添加通道」。

结果：

- 不新增通道（仍为 3 个）；
- 自动选中已有的 `Tri (#0) · translation · linear` 通道，显示 `关键帧（4）`；
- 底栏红字提示：`节点 #0 已有 translation 通道（已选中既有通道）`。

### 3) 删除通道（取消 → 确认）

操作：

1. 选中 `Tri (#0) · scale · linear`，点击「删除通道」。
2. 弹出居中确认窗口「删除通道？」：`确认删除通道 ...？其全部关键帧会一并删除。`，含「取消」「确认删除」按钮与关闭 `×`。
3. 先点击「取消」→ 弹窗关闭，scale 通道保留（仍 3 个通道）。
4. 再次点击「删除通道」→ 点击「确认删除」→ scale 通道及其 1 个关键帧被移除，选中自动落到 `Tri (#0) · rotation · linear`（`关键帧（2）`：`0.000s [0,0,0,1]`、`1.000s [0,0.71,0,0.71]`），`● 未保存`，marker `hit` 仍在。
5. 点击「保存 .anim.json」→ sidecar 更新。

保存后的 sidecar：

```text
channels: translation linear (4 keys) + rotation linear (2 keys)
markers:  [{ "time": 0.67035, "name": "hit" }]
```

## 截图

位于 `.thinkrail/context/ui-check/`（已发布到 Outputs）：

- `animation-channel-added.png`：新建 scale 通道后自动选中并出现 0.000s `[1, 1, 1]` 关键帧（未保存）。
- `animation-channel-duplicate.png`：重复新建 translation 被拦截，底栏红字提示并选中既有通道。
- `animation-channel-delete-confirm.png`：删除通道二次确认窗口（最终宽度 430，提示单行显示）。
- `animation-channel-deleted-saved.png`：确认删除 scale 并保存后的通道列表（translation / rotation + marker `hit`）。

## 备注

- 自动化通过 Windows API 将窗口置顶并用 `SetCursorPos` + `mouse_event` 点击按钮，截图来自 `PIL.ImageGrab`；中央 3D 视口在 GDI 截图中呈深色背景是已知 Vulkan swapchain 截屏限制，不影响 UI 与 sidecar 验证。
- 临时工程与截图均在 `.thinkrail/context/` 下，不进入 git；验证进程已全部退出。
- 同组较早的 prefab-editor / 动画编辑器基础交互实跑记录见 `.thinkrail/context/prefab-animation-ui-verify.md`。
