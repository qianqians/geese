//! `geese daemon` 与编辑器聊天面板之间的本机协议。
//!
//! 传输是 `127.0.0.1` 上的 TCP + LF 分隔 JSON（JSONL），每条记录一个完整 JSON 对象。
//! 这个 crate 只放类型与编解码，不碰网络/文件系统，被 `geese` CLI（daemon）与
//! `tools/edit/agent-panel`（面板客户端）共用，避免两边各自手写协议导致漂移。

use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// 协议版本；握手时 daemon 把它回给客户端。
pub const PROTOCOL_VERSION: u32 = 1;

/// 当前 Unix 秒。
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 一个后台任务的生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// 已创建，等待执行（同一工程串行，一次只跑一个）。
    Queued,
    /// Pi 正在后台执行。
    Running,
    /// Pi 触发了危险操作，等待面板里的开发者确认。
    WaitingConfirm,
    /// Pi 一个回合结束，正在做校验 + 预览自验。
    Verifying,
    /// 自验通过，等待开发者查看 diff 并合并/丢弃/继续调整。
    PendingReview,
    /// 已合并到当前分支（终态）。
    Merged,
    /// 已丢弃（终态）。
    Discarded,
    /// 失败（终态，或可经「继续对话调整」恢复）。
    Failed,
}

impl TaskState {
    /// 面板里显示的中文标签。
    pub fn label(self) -> &'static str {
        match self {
            TaskState::Queued => "排队中",
            TaskState::Running => "执行中",
            TaskState::WaitingConfirm => "等待确认",
            TaskState::Verifying => "验证中",
            TaskState::PendingReview => "待确认",
            TaskState::Merged => "已合并",
            TaskState::Discarded => "已丢弃",
            TaskState::Failed => "失败",
        }
    }

    /// 是否已经是终态（不再变化）。
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TaskState::Merged | TaskState::Discarded | TaskState::Failed
        )
    }

    /// 是否占用「执行槽位」——同一工程同时只能有一个这种状态的任务。
    pub fn holds_slot(self) -> bool {
        matches!(
            self,
            TaskState::Running
                | TaskState::WaitingConfirm
                | TaskState::Verifying
                | TaskState::PendingReview
        )
    }
}

/// 对话记录里的一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatEntry {
    /// `user` / `assistant` / `tool` / `system`。
    pub role: String,
    pub text: String,
    /// 工具调用条目对应的工具名（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// 一次等待开发者确认的危险操作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingConfirm {
    /// Pi `extension_ui_request` 的 id，回复时必须带回。
    pub request_id: String,
    pub title: String,
    pub message: String,
}

/// 完成门槛的自验结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verification {
    pub validate_ok: bool,
    pub preview_ok: bool,
    /// 失败时的错误摘要 / 通过时的简短说明。
    #[serde(default)]
    pub message: String,
}

/// 一个后台任务的完整记录。
///
/// 持久化在 `<工程>/.geese/tasks/<id>.json`；面板历史列表与 daemon 重启恢复都读它。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    /// 任务标题（用户首条消息的首行摘要）。
    pub title: String,
    /// 用户原始需求（首条消息全文）。
    pub prompt: String,
    pub state: TaskState,
    /// 隔离分支名 `geese/<id>`。
    #[serde(default)]
    pub branch: Option<String>,
    /// 发起任务时主工作区所在的分支，合并时要核对。
    #[serde(default)]
    pub base_branch: Option<String>,
    /// 发起任务时的 HEAD 提交，diff 的基线。
    #[serde(default)]
    pub base_head: Option<String>,
    /// 隔离 worktree 相对工程根的路径 `.geese/workspaces/<id>`。
    #[serde(default)]
    pub worktree: Option<String>,
    /// Pi 会话文件路径（续聊时用 `--session` 恢复上下文）。
    #[serde(default)]
    pub session_file: Option<String>,
    /// 当前 Pi 子进程 pid（daemon stop 时一并清理）。
    #[serde(default)]
    pub pi_pid: Option<u32>,
    /// 隔离 worktree 的预览窗口 pid（面板「预览」拉起的调试窗口）。
    #[serde(default)]
    pub preview_pid: Option<u32>,
    /// 相对基线改动过的文件。
    #[serde(default)]
    pub changed_files: Vec<String>,
    /// 相对基线的完整 diff（验证通过时落盘，分支删掉后仍可查看）。
    #[serde(default)]
    pub diff: Option<String>,
    /// 最近一次自验结果。
    #[serde(default)]
    pub verification: Option<Verification>,
    /// 失败 / 错误说明。
    #[serde(default)]
    pub error: Option<String>,
    /// 当前等待确认的危险操作。
    #[serde(default)]
    pub pending_confirm: Option<PendingConfirm>,
    /// 任务对话记录。
    #[serde(default)]
    pub messages: Vec<ChatEntry>,
    /// 自动回喂修复已尝试轮数。
    #[serde(default)]
    pub verify_attempts: u32,
    pub created_at: u64,
    pub updated_at: u64,
}

impl TaskRecord {
    /// 刷新更新时间。
    pub fn touch(&mut self) {
        self.updated_at = unix_now();
    }

    /// 往对话记录里追加一条。
    pub fn push_message(&mut self, role: &str, text: impl Into<String>, tool: Option<String>) {
        self.messages.push(ChatEntry {
            role: role.to_string(),
            text: text.into(),
            tool,
        });
        self.touch();
    }

    /// 首行摘要，最多 80 个字符（按 `chars` 截断）。
    pub fn summarize_title(message: &str) -> String {
        let line = message
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("未命名任务");
        let mut title: String = line.chars().take(80).collect();
        if line.chars().count() > 80 {
            title.push('…');
        }
        title
    }
}

/// `<工程>/.geese/daemon.json` 的内容：发现与鉴权。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonInfo {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub started_at: u64,
}

/// 面板 → daemon 的请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientRequest {
    /// 连接后的第一条消息，必须带 `daemon.json` 里的 token。
    Hello { token: String },
    ListTasks,
    CreateTask { message: String },
    ContinueTask { task_id: String, message: String },
    CancelTask { task_id: String },
    /// 在隔离 worktree 里单独拉起调试预览窗口（不碰主工作区窗口）。
    PreviewTask { task_id: String },
    GetDiff { task_id: String },
    MergeTask { task_id: String },
    DiscardTask { task_id: String },
    ConfirmDecision { request_id: String, allow: bool },
    InitGit,
    Ping,
}

/// daemon → 面板的事件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    /// 握手成功。
    HelloOk {
        project_root: String,
        version: u32,
    },
    /// 通用错误/提示。
    Error { message: String },
    /// 轻量消息（不计入错误）。
    Notice { message: String },
    /// 全量任务列表。
    Tasks { tasks: Vec<TaskRecord> },
    /// 某个任务新增或更新。
    TaskUpdated { task: TaskRecord },
    /// 助手文本流式增量（实时显示用；完整消息在 `TaskUpdated` 的 `messages` 里）。
    ChatDelta { task_id: String, delta: String },
    /// 请求开发者在面板里确认危险操作。
    ConfirmRequest {
        task_id: String,
        request_id: String,
        title: String,
        message: String,
    },
    /// 确认请求已处理（允许/拒绝）。
    ConfirmResolved {
        task_id: String,
        request_id: String,
        allowed: bool,
    },
    /// 某个任务的 diff。
    Diff {
        task_id: String,
        diff: String,
        files: Vec<String>,
    },
    /// 当前工程是否已经是 git 仓库。
    GitStatus { is_repo: bool },
}

/// 把一条消息编成一行 JSONL（带结尾 `\n`）。
pub fn encode_line<T: Serialize>(value: &T) -> Result<String, String> {
    let mut text = serde_json::to_string(value).map_err(|e| format!("序列化协议消息失败：{e}"))?;
    text.push('\n');
    Ok(text)
}

/// 解析一行 JSONL（容忍行尾 `\r\n` 与空白行返回 `None`）。
pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<Option<T>, String> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str::<T>(trimmed)
        .map(Some)
        .map_err(|e| format!("解析协议消息失败：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_task() -> TaskRecord {
        let now = 1_700_000_000;
        TaskRecord {
            id: "t1".to_string(),
            title: "把地面改成蓝色".to_string(),
            prompt: "把地面改成蓝色\n顺便调一下光照".to_string(),
            state: TaskState::PendingReview,
            branch: Some("geese/t1".to_string()),
            base_branch: Some("main".to_string()),
            base_head: Some("abc123".to_string()),
            worktree: Some(".geese/workspaces/t1".to_string()),
            session_file: Some(".geese/sessions/s.jsonl".to_string()),
            pi_pid: Some(42),
            preview_pid: None,
            changed_files: vec!["assets/scenes/default.scene.json".to_string()],
            diff: Some("diff --git ...".to_string()),
            verification: Some(Verification {
                validate_ok: true,
                preview_ok: true,
                message: "ok".to_string(),
            }),
            error: None,
            pending_confirm: Some(PendingConfirm {
                request_id: "req-1".to_string(),
                title: "需要确认（R3）".to_string(),
                message: "rm -rf foo".to_string(),
            }),
            messages: vec![ChatEntry {
                role: "user".to_string(),
                text: "把地面改成蓝色".to_string(),
                tool: None,
            }],
            verify_attempts: 1,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn client_request_roundtrip() {
        let requests = vec![
            ClientRequest::Hello {
                token: "secret".to_string(),
            },
            ClientRequest::ListTasks,
            ClientRequest::CreateTask {
                message: "改场景".to_string(),
            },
            ClientRequest::ContinueTask {
                task_id: "t1".to_string(),
                message: "再亮点".to_string(),
            },
            ClientRequest::PreviewTask {
                task_id: "t1".to_string(),
            },
            ClientRequest::ConfirmDecision {
                request_id: "req-1".to_string(),
                allow: true,
            },
            ClientRequest::MergeTask {
                task_id: "t1".to_string(),
            },
            ClientRequest::InitGit,
        ];
        for request in requests {
            let line = encode_line(&request).unwrap();
            assert!(line.ends_with('\n'));
            let decoded: ClientRequest = decode_line(&line).unwrap().unwrap();
            assert_eq!(decoded, request);
        }
    }

    #[test]
    fn server_event_roundtrip_and_tag_names() {
        let event = ServerEvent::TaskUpdated {
            task: sample_task(),
        };
        let line = encode_line(&event).unwrap();
        assert!(line.contains("\"type\":\"task_updated\""));
        let decoded: ServerEvent = decode_line(&line).unwrap().unwrap();
        assert_eq!(decoded, event);

        let confirm = ServerEvent::ConfirmRequest {
            task_id: "t1".to_string(),
            request_id: "req-1".to_string(),
            title: "需要确认（R3）".to_string(),
            message: "rm foo".to_string(),
        };
        let line = encode_line(&confirm).unwrap();
        let decoded: ServerEvent = decode_line(&line).unwrap().unwrap();
        assert_eq!(decoded, confirm);
    }

    #[test]
    fn decode_line_strips_crlf_and_skips_blank() {
        let line = "{\"type\":\"ping\"}\r\n";
        let decoded: ClientRequest = decode_line(line).unwrap().unwrap();
        assert_eq!(decoded, ClientRequest::Ping);
        assert!(decode_line::<ClientRequest>("  \n").unwrap().is_none());
        assert!(decode_line::<ClientRequest>("not-json").is_err());
    }

    #[test]
    fn task_state_json_names_and_helpers() {
        let json = serde_json::to_string(&TaskState::WaitingConfirm).unwrap();
        assert_eq!(json, "\"waiting_confirm\"");
        let parsed: TaskState = serde_json::from_str("\"pending_review\"").unwrap();
        assert_eq!(parsed, TaskState::PendingReview);
        assert_eq!(TaskState::PendingReview.label(), "待确认");
        assert!(TaskState::Merged.is_terminal());
        assert!(!TaskState::Queued.is_terminal());
        assert!(TaskState::Verifying.holds_slot());
        assert!(!TaskState::Failed.holds_slot());
    }

    #[test]
    fn task_record_survives_json_with_missing_defaults() {
        // 旧版/缺字段的任务记录也要能读出来，不因为缺字段炸掉历史恢复。
        let json = r#"{"id":"t1","title":"t","prompt":"p","state":"queued","created_at":1,"updated_at":1}"#;
        let task: TaskRecord = serde_json::from_str(json).unwrap();
        assert_eq!(task.state, TaskState::Queued);
        assert!(task.changed_files.is_empty());
        assert_eq!(task.verify_attempts, 0);
    }

    #[test]
    fn title_is_first_non_empty_line_truncated() {
        assert_eq!(TaskRecord::summarize_title("\n  第一行  \n第二行"), "第一行");
        let long = "字".repeat(100);
        let title = TaskRecord::summarize_title(&long);
        assert_eq!(title.chars().count(), 81);
        assert!(title.ends_with('…'));
        assert_eq!(TaskRecord::summarize_title("   "), "未命名任务");
    }
}
