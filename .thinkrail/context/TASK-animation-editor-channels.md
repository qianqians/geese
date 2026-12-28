---
id: task-animation-editor-channels
type: task-spec
status: done
title: 动画编辑器：新建与删除通道
parent: tools-edit
---

## Request

`animation-preview` 的「动画编辑」面板目前只能编辑导入/已有通道，不能在空剪辑/新剪辑上新建通道，也不能删除通道。补齐新建与删除通道能力。

## Product

- **新建通道**：在「通道」区提供「+ 通道」控件——选择目标节点、属性（平移/旋转/缩放）和插值（linear/step/cubic_spline）；创建后自动在 0 秒插入一个关键帧，值取该节点当前局部变换（旋转用当前四元数），并自动选中新通道与 0 秒关键帧。
- **禁止重复**：同一剪辑内已有相同 `target_node + property` 的通道时不再新建，改为选中已有通道并显示提示（采样时同节点同属性多个通道会按顺序覆盖）。
- **删除通道**：选中通道后可点「删除通道」，先弹出二次确认（取消/确认删除）；确认后删除整个通道及其关键帧，选中重置。动画编辑器当前无撤销栈，二次确认用于防误删。
- 删除最后一个通道后剪辑保留为空通道列表，UI 提示用「+ 通道」新建。
- 非目标：不新增撤销栈/重做；不支持修改通道的 target_node（仅新建时选择）；不新增除平移/旋转/缩放外的属性。

## Design

- **纯逻辑（`tools/edit/animation/src/edit.rs`）**：
  - `find_channel(clip, target_node, property) -> Option<usize>`；
  - `pose_value(property, Option<&avatar::Transform>) -> Vec<f32>`（translation/scale 取当前分量，rotation 取当前四元数 `[x,y,z,w]`；无变换回退属性默认值）；
  - `add_channel(clip, target_node, property, interpolation, initial_value) -> Result<usize, String>`：校验属性/值分量长度与重复通道，追加带 0 秒关键帧的通道（CubicSpline 生成 in/value/out 三份，切线置零/单位四元数），返回新下标；
  - `delete_channel(clip, index) -> bool`：删除整个通道；
  - `property_label(property)` 公共展示名，供提示复用；单测覆盖默认姿态取值、重复拒绝、cubic 初始输出、删除/越界、新建后采样正常。
- **UI（`tools/edit/animation/src/app.rs`）**：
  - PreviewApp 新增新建通道选择状态（目标节点/属性/插值）与待确认删除下标；
  - 通道区展示「+ 通道」行：节点 ComboBox（节点名 + `#下标`，无节点时禁用）、属性 ComboBox、插值 ComboBox、「添加通道」按钮；
  - 选中通道的插值行追加「删除通道」按钮，点击仅打开确认窗口；确认窗口「取消 / 确认删除」；
  - Action：`AddChannel { node, property, interpolation }`（先查重复并选中既有通道提示，再调用 `pose_value` + `add_channel`，`mark_clips_edited` 刷新并选中新通道/首关键帧）与 `DeleteChannel(usize)`（删除后调整选中下标）；
  - 更新空通道提示文案。
- **文档**：更新 `tools/edit/SPEC.md` 的动画编辑限制/能力描述（允许新建/删除通道、禁止同节点同属性重复、删除二次确认）。

## Verification

- `cd tools/edit/animation && cargo test` → 16 passed（含新增 `pose_value`/`add_channel`/`delete_channel` 3 个单测）；`cargo check` 无自身警告。
- 实跑 `animation-preview`（`.thinkrail/context/_work/ui-e2e`）：新建 `scale` 通道自动出现 `0.000s [1.00, 1.00, 1.00]` 关键帧并选中，保存 sidecar 得 3 通道（translation/rotation/scale）；对已有 `translation` 再次添加被拒，底栏红字提示并选中既有通道；「删除通道」弹出二次确认，取消后保留 3 通道，确认后删除 scale 并保存 sidecar 剩 2 通道，marker `hit` 保留。
- 截图：`.thinkrail/context/ui-check/animation-channel-added.png`、`animation-channel-duplicate.png`、`animation-channel-delete-confirm.png`、`animation-channel-deleted-saved.png`。
- 详细实跑记录：`.thinkrail/context/animation-editor-channels-verify.md`。

## Unconfirmed assumptions

- 用户已确认产品选项（节点+属性+插值取当前姿态、删除二次确认、禁止重复并提示）。
