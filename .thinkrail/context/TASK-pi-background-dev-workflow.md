---
id: task-pi-background-dev-workflow
type: task-spec
status: draft
title: Pi 后台对话式开发工作流
parent: tools-cli
tags: [ai, agent, workflow, pi]
---

## Request

规划在 Geese 中接入 Pi 的工作流：开发者通过对话下达开发任务，由 Pi 在后台完成开发（读写代码/资产、构建、验证），再把结果交回给开发者。

现状：`geese ai` 只是前台启动 `tools/cli/agent` 的 `geese-agent`（基于 `@mariozechner/pi-coding-agent` 的 TUI），一次只服务一个终端会话，关闭即停；没有常驻后台服务、没有对话入口的分离、没有任务队列/并发/隔离与结果回传。

## Product

面向 **Geese 游戏工程创作者**（工程内的 `.scene.json` / `.material.json` / `scripts/*.py` 等资产与脚本，不改引擎源码）。

- **入口**：scene / material / animation 三个编辑器内嵌同一个聊天面板组件，带入当前工程上下文。面板侧栏展示该工程的历史任务列表（状态：执行中 / 待确认 / 已合并 / 已丢弃），可点开看 diff 或继续对话调整。
- **后台形态**：本机常驻守护进程，接收对话任务并异步执行；关闭编辑器/对话窗口不中断任务，守护进程重启后历史仍可查。
- **隔离与交付**：每个任务在独立 git 分支/工作区中改动并提交，不碰开发者当前工作区。工程不是 git 仓库时提示一键 `git init` + 首次提交，之后才接受任务。任务完成后在面板展示 diff，提供「合并到当前分支」「丢弃」「继续对话调整」；编辑器不在前台时发系统通知；合并前可点「预览」，按隔离分支内容启动调试窗口看效果。
- **并发**：同一工程同一时间只执行一个任务；执行期间再发消息则排队依次执行。
- **自主与确认**：读写工程内文件、运行 `geese` 校验等自主进行；删除文件、运行构建等耗时或破坏性操作前在面板请求确认，任务暂停等待。
- **完成标准**：跑通 `geese validate` 类校验，并实际启动调试窗口确认能跑起来，才视为完成；校验失败先自行修复；预览窗口起不来时任务停在待确认/失败，不当作完成。

## Design

### 架构与代码归属

```
编辑器（egui：tools/edit/{scene,material,animation}）
  └─ tools/edit/agent-panel（新 lib crate：聊天面板 + daemon 客户端）
        │ 本机 TCP JSONL + token 鉴权（127.0.0.1，随机端口）
        ▼
geese daemon（Rust，`geese daemon`，每个工程一个独立进程）
  ├─ 任务队列（每工程串行）
  ├─ git 隔离：worktree + 分支 + 合并/丢弃
  ├─ pi RPC 桥：`geese-agent --mode rpc`（每任务一个子进程）
  ├─ 危险操作确认：extension_ui_request(confirm) 转面板
  └─ 完成门槛：`geese validate --json` + 隔离工作区里起预览窗口
        │ 写
        ▼
<工程>/.geese/（daemon.json / tasks/<id>.json / workspaces/<id>/ / sessions/）
```

- **守护进程做在 `tools/cli` 里**：新增 `geese daemon [start|stop|status]`（缺省 `start`：已运行则复用，否则后台拉起并等就绪）。**每个工程一个 daemon**，生命周期独立于编辑器窗口——关掉编辑器不终止，只有 `geese daemon stop` 才停。发现与鉴权写 `<工程>/.geese/daemon.json`：`{ pid, port, token, started_at }`（与 `.geese/dev.json` 同一约定，`.geese/` 在工程 `.gitignore` 内）。编辑器打开面板时读它探测，不在线自动拉起。
- **通信**：本地 TCP + LF 分隔 JSON（JSONL），只绑 `127.0.0.1`，请求带 `daemon.json` 里的 token；同连接双向推事件。共享协议类型放新 crate `tools/agent_protocol`（只依赖 serde/serde_json）。`geese` 仍「不链接引擎」，daemon 只用 std 的 `net`/线程/`Process`，不引入 HTTP/async 运行库。
- **面板**：新增共享 crate `tools/edit/agent-panel`（egui 0.29 + protocol 客户端），包含聊天抽屉、任务列表、确认卡片、diff 查看与按钮。一期只接 `tools/edit/scene`，二期 material / animation 接入同一组件。

### 任务生命周期

状态：`queued → running → waiting_confirm（按需）→ verifying → pending_review → merged | discarded | failed`

- 任务记录落在 `<工程>/.geese/tasks/<task-id>.json`（id、状态、原始需求、pi 会话文件路径、分支、worktree、验证摘要、错误等）；历史列表与 daemon 重启恢复都读它。
- **创建任务**：面板发 `create_task{message}`。daemon 若发现工程不是 git 仓库，回 `not_a_git_repo`，面板显示「初始化 Git 仓库」按钮（`init_git`：`git init` + 首次提交；工程 `.gitignore` 只在缺失 `.geese/` 等条目时补齐，沿用「只补缺失」约定）。git 就绪后入队；每工程同一时间只跑一个任务，执行期间的新消息排队依次执行。
- **隔离**：任务启动时基于当前 `HEAD` 建分支 `geese/<task-id>` 与 worktree `<工程>/.geese/workspaces/<task-id>/`，Pi 的 cwd = worktree；主工作区完全不被触碰。
- **Pi 会话**：daemon 以 `geese-agent --mode rpc --session-dir <工程>/.geese/sessions [--session <file>]` 起子进程（cwd = worktree，注入 `GEESE_CLI_BIN` 指向当前 `geese`，复用现有 `geese-extension.ts` 的提示词与工程/校验/重载工具）。走 stdin/stdout JSONL：daemon 发 `prompt`，消费 `message_update` / `tool_execution_*` / `agent_end` / `extension_ui_request` 事件并转成面板事件；会话文件路径记入任务。
- **危险操作确认**：`geese-extension.ts` 在 `tool_call` 钩子拦截危险操作（规则见下节「危险操作规则清单」）；命中时调 `ctx.ui.confirm`，RPC 模式输出 `extension_ui_request(confirm)`，daemon 转 `confirm_request` 给面板并暂停任务；用户在面板点「允许 / 拒绝」，daemon 回 `extension_ui_response`。无面板连接时任务停在等待确认，直到有面板连上处理。
- **完成门槛（verifying）**：Pi 一回合结束（`agent_end`）后，daemon 在 worktree 里依次：
  1. 跑 `geese validate --json <worktree>`——新增子命令，承接现有 `geese_validate_scene` 的校验规则（scene/material 结构与引用），agent 内该校验工具改为调它，避免两套实现（也是 TOOLCHAIN_ROADMAP 的 P0）。
  2. 起预览窗口验证可运行：在 worktree 里按 `geese run` 的规则拉起调试进程（worktree 有自己独立的 `.geese/`，不碰主工作区的调试窗口记录），等待就绪（进程存活且 stdout/stderr 无错误达阈值），随后结束该预览进程；超时/失败把日志摘要回传面板。
  两关都过 → `pending_review`；任一失败 → 把错误摘要喂回同一 Pi 会话让其自行修复（最多 3 轮），仍失败 → `failed`，回传日志摘要。预览窗口起不来按失败处理，不算完成。
- **diff 与交付**：验证通过后 daemon 把 worktree 中未提交的改动提交到隔离分支（Pi 已自行提交时为 no-op）；`get_diff` 返回相对基线（任务创建时 `HEAD`）的 diff 与改动文件列表。面板提供：
  - 「合并到当前分支」`merge_task`：要求主工作区仍在发起任务的分支上且工作区干净，`git merge --no-ff geese/<task-id>`；有冲突则 `git merge --abort`、把冲突文件列表回传面板，不改工作区，任务留在 `pending_review`；成功后删 worktree、删已合并分支，置 `merged`。
  - 「丢弃」`discard_task`：删 worktree 与分支，置 `discarded`（保留任务记录）。
  - 「继续对话调整」`continue_task{task_id, message}`：复用同一 worktree/分支与同一 Pi 会话（待确认期间保留子进程；daemon 重启后用 `--session <file>` 重新拉起），追加一轮 prompt，完成后重新走 verifying。
  - 取消正在执行的任务：daemon 结束 Pi 子进程并置 `failed`（已改内容留在 worktree，可丢弃）。
- **daemon 重启恢复**：启动时读 `.geese/tasks/`；`queued` 继续排队；`running` / `verifying` 标为 `failed(interrupted)`，可经「继续对话」恢复（worktree 与会话文件都在）。

### 危险操作规则清单

规则实现在 `tools/cli/agent/src/geese-extension.ts` 的 `tool_call` 钩子（规则表集中定义，带单测）。三种结果：**放行**（不弹面板）、**需确认**（daemon → 面板弹确认，任务停在 `waiting_confirm`）、**直接拒绝**（不问面板，直接 `{ block: true, reason }` 回给 Pi）。

| # | 类别 | 触发条件（工具 / 命令形态） | 结果 |
| --- | --- | --- | --- |
| R1 | 路径越界 | `read`/`write`/`edit` 目标解析后不在本任务 worktree 内（绝对路径、`..` 逃出、符号链接逃出），或落在 worktree 的 `.git/`、`.geese/` 内 | 直接拒绝 |
| R2 | 越权 / 外联 | bash 含 `sudo`、`runas`、`git push`、`git remote add/set-url`、`curl`/`wget`/`Invoke-WebRequest` 等网络命令，或命令参数指向 worktree 之外的路径 | 直接拒绝 |
| R3 | 删除 / 破坏 | bash 含 `rm`、`rmdir`、`del`、`erase`、`Remove-Item`、`rd /s`、`mv`、`git clean`、`git reset --hard`、`git checkout -- .`、`git restore .`、`find … -delete` | 需确认 |
| R4 | 构建 / 依赖 / 耗时 | `cargo build / test / run / clean / install / update`、`geese build`、`bun build / install`、`npm / pnpm / yarn install / build`、`pip install` | 需确认 |
| R5 | 进程控制 | `taskkill`、`kill`、`killall`、`pkill`、`Stop-Process` | 需确认 |
| R6 | 任意脚本 / 其余命令 | 白名单之外的 bash 命令（包括运行 `python`/`node`/`bun` 脚本、重定向、管道、子 shell、无法安全拆解的组合命令） | 需确认 |
| R7 | 只读白名单 | 整条命令完整匹配：`pwd`、`ls`/`dir`、`cat`/`type`、`head`/`tail`、`rg`/`grep`、`find`（仅列目录，不带 `-delete`/`-exec`）、`git status / diff / log / show / rev-parse`、`geese validate …`（且无重定向/写入参数） | 放行 |
| R8 | 专属工具 | `geese_project_info`、`geese_validate_scene`（内部改调 `geese validate --json`）、`geese_reload` | 放行 |
| R9 | 其他内置工具 / 扩展工具 | `read`/`write`/`edit`/`find`/`grep`/`ls` 在 worktree 内（受 R1 约束）；新增扩展工具默认走「需确认」，在规则表显式登记后才放行 | 放行（R1 优先） |

补充规则：

- **判定顺序**：直接拒绝（R1/R2）→ 需确认（R3–R6）→ 放行（R7–R9）；命中多条时取最严结果。
- **保守兜底**：不引入 shell 语法解析依赖；命令含管道、重定向、子 shell、`&&`/`;` 拼接或无法判定时，不做子命令拆解，直接按 R6 走「需确认」。
- **确认卡片内容**：任务 id、工具名、完整命令或目标路径、命中的规则编号（如 R3）与一句话原因；显示「允许 / 拒绝」。
- **决定只对本次调用生效**：不记忆放行；后续再命中仍要重新确认。被拒绝时把用户原因作为 block reason 返回给 Pi，Pi 可据此改方案。
- **无超时**：任务停在 `waiting_confirm` 直到有面板连接处理；面板可随时取消任务（结束 Pi 子进程）。
- **单测覆盖**：`tools/cli/agent/test/geese-extension.test.ts` 用表驱动用例钉住每条规则的正反样本（含 Windows cmd/PowerShell 与 POSIX 写法）。

### 面板交互（agent-panel）

- 聊天抽屉：消息流（用户/助手文本与工具调用概要）、输入框、当前任务状态；待确认卡片展示 diff 概要 + 「合并到当前分支 / 丢弃 / 继续对话调整」；危险操作确认卡片（命令文本 + 允许/拒绝）；错误提示。
- 侧栏任务列表：该工程历史任务及状态，点开查看 diff/摘要或继续对话。
- 二期加：面板内「预览」按钮（在 worktree 里单独起调试窗口，同样不碰主工作区记录）、编辑器不在前台时的系统通知。

### 落地分期

- **一期**：`tools/agent_protocol`；`geese daemon` 与 `geese validate`；daemon（队列、git worktree、Pi RPC 桥、危险操作确认、verifying 自验、任务持久化）；`tools/edit/agent-panel` 面板组件；scene 编辑器挂载 + 历史任务 + diff/合并/丢弃/续聊 + 一键初始化 git；错误态（非 git、校验失败、预览起不来、取消、daemon 重启恢复）。
- **二期**：material / animation 接入同一面板；面板「预览」按钮；系统通知。

### 验证

- 单测：协议 JSON 编解码、任务状态机与队列、git 隔离/合并/冲突/丢弃（临时 git 仓库）、Pi 事件映射、危险操作规则 R1–R9 的表驱动正反样本、确认暂停/恢复、重启恢复。
- 用脚本化的假 Pi RPC 子进程（按 JSONL 剧本输出事件与 `extension_ui_request`）跑通 daemon 全流程，无需 LLM 凭据。
- `geese validate` 单测覆盖现有校验规则。
- 手工端到端：scene 编辑器里建任务 → 危险操作确认 → 自验 → 看 diff → 合并/丢弃/续聊，主工作区窗口不受影响。
- 实现后同步规范：`tools/cli/SPEC.md` 增补 `daemon` / `validate` 与常驻守护进程契约；`tools/edit/SPEC.md` 增补 `agent-panel` 与编辑器聊天入口约定。

### 依赖与边界

- `tools/cli` 仍不链接引擎；新增依赖只有本地 `tools/agent_protocol`（serde），daemon 用 std 的 TCP/线程/`Process`，不引入 HTTP/async 运行时。
- `agent-panel` 依赖 egui 0.29、serde/serde_json、protocol，不链接引擎。
- 模型与凭据沿用现有 `geese-agent`（`tools/cli/agent` 的 bootstrap 与 `.pi` 配置）。

## Unconfirmed assumptions

- 自验预览的「就绪」判定用「进程存活且无错误输出达阈值（如 3s）」+ 日志无 error，不给引擎加就绪信号；阈值实现时可调。
- 自验失败自动回喂 Pi 修复上限 3 轮；仍失败则 `failed` 并回传日志摘要。
- 合并要求主工作区干净且仍在发起任务的分支上；不满足时拒绝合并并提示（不自动 stash / 切换分支）。
- 面板关闭期间危险操作确认一直挂起，直到有面板连接处理；也可在面板里取消任务。
- `geese ai` 前台 TUI 保持不变，与新 daemon 并行存在。
- `.geese/sessions/` 中的任务会话文件不设自动清理策略。

## Deferrals

- 引擎源码开发场景（本计划只面向游戏工程资产/脚本）。
- IM 机器人、远程服务器节点、终端 REPL 对话入口。
- 多任务并行、自动合并、自动开 PR。
- 面板内预览按钮、系统通知（二期）。
- 多工程共享单 daemon、远程多用户鉴权。
- 历史任务自动清理/迁移。
