---
id: task-animation-editor-rebind-confirm
type: task-spec
status: done
title: 动画编辑器：通道重绑节点的确认/变更提示
parent: tools-edit
---

## Request

通道重绑节点目前选择 ComboBox 后立刻生效，没有二次确认或变更提示。由于动画编辑器没有撤销栈，改绑错了只能手工改回；需要加上防误操作保护和/或成功提示。

## Product

- 选中通道的「节点」ComboBox 选择不同节点时：**先弹二次确认框**，显示通道标签（自定义名或自动标签）、旧节点 → 新节点以及「全部关键帧保持原样」；「取消 / 关闭」保持原绑定不变，「确认改绑」后才执行。
- 改绑成功后（除 `mark_clips_edited()` 标脏外）在动画编辑面板显示成功变更提示：`已改绑 <property>：<旧节点> → <新节点>`（通道带自定义名时用 `edit::channel_label` 的无插值部分或直接显示通道名+属性，保持简洁）；切换剪辑或重新打开模型时清除提示。
- 目标节点已有同属性通道（排除自身）时：无论确认与否直接拒绝并保持原绑定，底栏红字提示沿用 `节点 #N 已有 <property> 通道（下标 i），不能重绑`，不弹出确认框。
- 非目标：不改 `edit::rebind_channel` 的纯逻辑语义；不新增撤销栈；不改变删除通道确认流程。

## Design

- `tools/edit/animation/src/app.rs`：
  - PreviewApp 新增 `pending_rebind_channel: Option<(usize, usize)>`（通道下标, 目标节点）与 `action_notice: Option<String>`；
  - 「节点」ComboBox 的选项点击不再直接 `actions.push(Action::RebindChannel)`：先查当前剪辑是否存在同 `property` 且目标节点相同/不同通道（用 `edit::find_channel` 或遍历排除当前通道）——有则直接写 `self.error`；否则写入 `pending_rebind_channel`；
  - 在 `ui()` 中同删除确认窗口一样、面板闭包之后调用 `rebind_confirm_window(ctx, &mut actions)`：居中 `egui::Window`（默认宽度足够单行/少行换行）标题「改绑通道？」，正文显示旧/新节点与“全部关键帧保持原样”，按钮「取消」「确认改绑」；确认推送 `Action::RebindChannel { channel, node }`，取消/关闭只清 pending；
  - 在 `Action::RebindChannel` 成功分支保存旧节点标签，执行后写 `action_notice = Some(format!("已改绑 {}：{} → {}", label_without_interp 或属性名, old_label, new_label))`；失败清空/不改绑定；切换剪辑（SelectClip、NewClip、Duplicate、Delete、Join）与打开模型时清空 pending 与 notice；
  - 在编辑面板顶部（标题/保存行下方或提示行）显示 `action_notice`（弱化样式，存在时展示），同时该提示保留到下一次剪辑切换或模型重开；
  - 删除/改绑确认窗口共用 `channel_label` 获取带自定义名的通道显示；节点标签复用现有 `name (#idx)` 格式。
- 纯逻辑 `edit.rs` 不需要新增接口（`rebind_channel` 已有重复校验/保留关键帧）；主要通过实跑 UI 验证确认框与提示。
- 文档：更新 `tools/edit/SPEC.md` 通道重绑说明（选择节点先弹确认框、确认后成功提示、重复目标直接拒绝），并记录实跑验证。

## Verification

- `cd tools/edit/animation && cargo test` → 19 passed；`cargo build` 成功。
- 实跑 `animation-preview`（`.thinkrail/context/_work/ui-e2e`，模型含 Tri/Tri2，起始 sidecar：translation Move X@Tri + rotation@Tri2）：
  - 选择 rotation@Tri2 的节点下拉 Tri (#0) → 弹出「改绑节点？」确认框，显示 `将通道 Tri2 (#1) · rotation · linear 从 Tri2 (#1) 改绑到 Tri (#0)？` 与「全部关键帧时间与数值保持原样」；点取消保持 Tri2 (#1)、无提示；
  - 再次选择并点「确认改绑」→ 列表/ComboBox 变 `Tri (#0)`，关键帧 2 项不变，面板显示绿色提示 `已改绑 rotation：Tri2 (#1) → Tri (#0)`，● 未保存；保存 sidecar 得 rotation `target_node=0,target_node_name="Tri"`，translation 名称/marker 保留；
  - 临时注入 `rotation@Tri (#0)` 后，选 rotation@Tri2 改绑 Tri (#0) 被直接拒绝（无确认框），底栏红字 `节点 #0 已有 rotation 通道（下标 2），不能重绑`，原绑定不变；测试后 sidecar 恢复两通道原状态。
- 详细验证记录：`.thinkrail/context/animation-editor-rebind-confirm-verify.md`；截图 `.thinkrail/context/ui-check/animation-rebind-*.png`。

## Unconfirmed assumptions

- 用户已确认选「二次确认 + 成功变更提示」。
