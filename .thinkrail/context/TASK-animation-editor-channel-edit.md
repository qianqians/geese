---
id: task-animation-editor-channel-edit
type: task-spec
status: done
title: 动画编辑器：通道改名与重绑定节点
parent: tools-edit
---

## Request

动画编辑器的通道目前只能新建/删除/改插值，不能给通道起自定义名称，也不能把已有通道改绑到另一个场景节点。补齐两项能力：通道改名（持久化）与重绑定目标节点。

## Product

- **通道改名**：为通道增加可选自定义名称；选中通道后在编辑面板里可填写/清空名称。列表与删除确认里优先显示自定义名，留空回退现有自动标签（节点 · 属性 · 插值）；名称只影响展示与 sidecar，不改变关键帧数据/采样/节点绑定。
- **重绑定节点**：选中通道后可把目标节点改绑到场景里的其它节点（下拉选择节点名 + `#下标`）；只改 `target_node`，保留全部关键帧时间与值。
- **重绑重复禁止**：目标节点已有相同属性的其它通道时拒绝改绑，保持原绑定并提示（与新建通道的禁止重复策略一致）。
- 非目标：不修改场景节点自身的名字；不改通道属性类型（translation/rotation/scale）；不引入撤销栈。

## Design

- **数据模型（`crates/avatar/src/animation.rs`）**：`AnimationChannel` 新增 `pub name: Option<String>`；全仓库 21 处构造字面量同步（glTF 导入/测试默认 `None`；retarget、trim、拼接保留原名；同通道拼接合并时保留既有名，空则采用被合并通道名）。采样逻辑不读 `name`。
- **sidecar（`crates/scene/src/animation_manifest.rs`）**：`AnimationChannelDef` 新增 `#[serde(default, skip_serializing_if = "Option::is_none")] pub name: Option<String>`；`clip_to_def` 写出 trim 后非空的 name，`to_clip` 读入时 trim/空串归一为 `None`；旧 `.anim.json` 无 `name` 字段保持兼容。
- **纯逻辑（`tools/edit/animation/src/edit.rs`）**：
  - `channel_label`：有自定义名时显示 `"{name} · {node} · {property} · {interp}"`，无则保持原自动标签；
  - `rename_channel(channel, name: &str)`：trim；空串清成 `None` 回退自动标签；
  - `rebind_channel(clip, channel_index, target_node) -> Result<(), String>`：校验下标与同 `target_node + property` 重复（排除自身）后仅修改 `channel.target_node`，关键帧原样保留；
  - `add_channel` 初始 `name: None`；新增单测覆盖改名/清空、重绑成功保关键帧、重绑到重复节点被拒、标签显示。
- **UI（`tools/edit/animation/src/app.rs`）**：
  - PreviewApp 动作新增 `RenameChannel { channel: usize, name: String }`、`RebindChannel { channel: usize, node: usize }`；
  - 选中通道编辑区新增「名称」单行输入框（hint「可选通道名」，清空回退自动标签）和「节点」ComboBox（列全部场景节点）；变化时发对应 Action，由 `model.mark_clips_edited()` 标脏并重采样（重绑立即作用到新节点）；重复/越界错误写入底栏红字；
  - 删除确认弹窗文案沿用 `edit::channel_label`，自然带自定义名。
- **文档**：更新 `tools/edit/SPEC.md` 动画编辑通道能力/已知限制（可改名、可重绑节点、禁止重复）。

## Verification

- `cd crates/avatar && cargo test` → 28 passed；`cd crates/scene && cargo test animation_manifest` → 4 passed；`cd tools/edit/animation && cargo test` → 19 passed（edit 11 + swap 8）；`bash scripts/test-all.sh` → 全部通过（tools/cli 87 passed）；`spec_validate` 通过。
- 实跑 `animation-preview`（`.thinkrail/context/_work/ui-e2e`，测试模型新增第二节点 `Tri2`）：
  - translation 通道改名 `Move X` → 列表显示 `Move X · Tri (#0) · translation · linear`，保存 sidecar 后写入 `"name": "Move X"`；重启后名称仍在；
  - rotation 通道改绑 `Tri2 (#1)` → 列表/ComboBox 更新，2 个关键帧保持不变；保存 sidecar 后 `target_node=1, target_node_name="Tri2"`，translation 名称与 marker `hit` 保留；
  - 在 node 0 临时新建 rotation 通道后，把 rotation@Tri2 改绑到 `Tri (#0)` 被拒绝：底栏红字 `节点 #0 已有 rotation 通道（下标 2），不能重绑`，原绑定与关键帧不变（临时通道随后清理）。
- 详细记录：`.thinkrail/context/animation-editor-channel-edit-verify.md`；截图 `.thinkrail/context/ui-check/animation-channel-renamed*.png`、`animation-channel-rebound*.png`、`animation-channel-rebind-duplicate.png`。

## Unconfirmed assumptions

- 用户已确认：自定义通道名持久化到 sidecar；重绑重复目标节点时禁止并提示。重绑保留全部关键帧数据，仅改 target_node。
