//! 编辑器里内嵌的 AI 后台开发聊天面板（egui）。
//!
//! 三个编辑器共用同一组件：任务列表（历史/状态）、聊天记录、危险操作确认卡片、
//! diff 查看与合并/丢弃/继续对话调整、未初始化 git 时的一键初始化入口。
//! 与 `geese daemon` 的连接/协议在 [`client`] 里，daemon 一侧的实现见 `tools/cli/src/daemon`。

mod client;
mod notify;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use agent_protocol::{ClientRequest, ServerEvent, TaskRecord, TaskState};
use client::{ClientEvent, DaemonClient};
use egui::{Color32, RichText};

const WARN: Color32 = Color32::from_rgb(0xff, 0xb4, 0x54);
const ERR: Color32 = Color32::from_rgb(0xff, 0x6b, 0x6b);
const DIM: Color32 = Color32::from_rgb(0x8b, 0x8b, 0x98);
const ACCENT: Color32 = Color32::from_rgb(0x4f, 0x8c, 0xff);
const OK: Color32 = Color32::from_rgb(0x7b, 0xd1, 0x7b);

fn state_color(state: TaskState) -> Color32 {
    match state {
        TaskState::Running | TaskState::Verifying => ACCENT,
        TaskState::WaitingConfirm => WARN,
        TaskState::PendingReview => OK,
        TaskState::Failed => ERR,
        TaskState::Queued => DIM,
        TaskState::Merged | TaskState::Discarded => DIM,
    }
}

/// 聊天面板状态。
pub struct AgentPanel {
    client: DaemonClient,
    tasks: Vec<TaskRecord>,
    selected: Option<String>,
    input: String,
    /// 每个任务正在流式输出的助手文本（`TaskUpdated` 到来时清掉，由完整消息取代）。
    streaming: HashMap<String, String>,
    /// 当前展示的 diff：`(task_id, diff, files)`。
    diff: Option<(String, String, Vec<String>)>,
    is_repo: Option<bool>,
    /// 顶部提示：`(文本, 是否错误)`。
    status: Option<(String, bool)>,
    /// 上次看到各任务的状态（用于判断完成/失败迁移并触发系统通知）。
    last_states: HashMap<String, TaskState>,
}

impl AgentPanel {
    /// 以工程根目录创建工作面板；首次 `ui` 时才连接/拉起 daemon。
    pub fn new(workdir: PathBuf) -> Self {
        Self {
            client: DaemonClient::new(workdir),
            tasks: Vec::new(),
            selected: None,
            input: String::new(),
            streaming: HashMap::new(),
            diff: None,
            is_repo: None,
            status: None,
            last_states: HashMap::new(),
        }
    }

    /// 画聊天面板（嵌入 SidePanel / 窗口内调用）。
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let focused = ui.ctx().input(|input| input.focused);
        self.poll_events(focused);
        if !self.client.is_connected() && !self.client.has_tried() {
            if let Err(error) = self.client.ensure_started() {
                self.status = Some((error, true));
            }
        }
        // 连接期间保持轮询，异步事件到达后能及时刷新界面。
        ui.ctx().request_repaint_after(Duration::from_millis(100));

        let mut requests: Vec<ClientRequest> = Vec::new();
        let mut selection_click: Option<String> = None;
        let mut reconnect = false;
        let mut deselect = false;
        let mut input = std::mem::take(&mut self.input);
        let connected = self.client.is_connected();

        ui.horizontal(|ui| {
            ui.label(RichText::new("AI 后台开发").strong().color(ACCENT));
            let (color, text) = if connected {
                (OK, "daemon 已连接")
            } else {
                (DIM, "未连接")
            };
            ui.label(RichText::new(format!("● {text}")).small().color(color));
            if ui.small_button("重连").clicked() {
                reconnect = true;
            }
            if ui.small_button("新任务").clicked() {
                deselect = true;
            }
        });

        if let Some((message, is_error)) = &self.status {
            let color = if *is_error { ERR } else { DIM };
            ui.label(RichText::new(message).color(color));
        }

        if self.is_repo == Some(false) {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("当前工程还不是 git 仓库（后台任务需要隔离分支）").color(WARN),
                );
                if ui.button("初始化 Git 仓库").clicked() {
                    requests.push(ClientRequest::InitGit);
                }
            });
        }
        ui.separator();

        ui.label(RichText::new("历史任务").small().color(DIM));
        if self.tasks.is_empty() {
            ui.label(
                RichText::new("还没有任务，先在下方输入需求")
                    .small()
                    .color(DIM),
            );
        } else {
            egui::ScrollArea::vertical()
                .id_salt("agent_task_list")
                .max_height(130.0)
                .show(ui, |ui| {
                    for task in &self.tasks {
                        let selected = self.selected.as_deref() == Some(task.id.as_str());
                        let text = format!("{} · {}", task.state.label(), task.title);
                        let response = ui.selectable_label(
                            selected,
                            RichText::new(text).color(state_color(task.state)),
                        );
                        if response.clicked() {
                            selection_click = Some(task.id.clone());
                        }
                    }
                });
        }
        ui.separator();

        let selected_task = self
            .selected
            .as_ref()
            .and_then(|id| self.tasks.iter().find(|task| &task.id == id).cloned());
        if let Some(task) = selected_task {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&task.title).strong());
                ui.label(
                    RichText::new(task.state.label())
                        .small()
                        .color(state_color(task.state)),
                );
            });
            if let Some(error) = &task.error {
                ui.label(RichText::new(error).color(ERR));
            }
            if let Some(verification) = &task.verification {
                let color = if verification.validate_ok && verification.preview_ok {
                    DIM
                } else {
                    WARN
                };
                ui.label(
                    RichText::new(format!("自验：{}", verification.message))
                        .small()
                        .color(color),
                );
            }

            let streaming = self.streaming.get(&task.id).cloned().unwrap_or_default();
            egui::ScrollArea::vertical()
                .id_salt("agent_chat")
                .max_height(240.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for entry in &task.messages {
                        let (prefix, color) = match entry.role.as_str() {
                            "user" => ("你", ACCENT),
                            "assistant" => ("助手", Color32::from_gray(220)),
                            "tool" => (entry.tool.as_deref().unwrap_or("工具"), DIM),
                            "system" => ("系统", WARN),
                            _ => ("", DIM),
                        };
                        if entry.role == "tool" {
                            ui.label(
                                RichText::new(format!("🔧 {prefix}：{}", entry.text))
                                    .small()
                                    .color(color),
                            );
                        } else {
                            ui.label(RichText::new(format!("{prefix}：")).small().strong().color(color));
                            ui.label(entry.text.clone());
                        }
                        ui.add_space(4.0);
                    }
                    if !streaming.is_empty() {
                        ui.label(
                            RichText::new(format!("助手：{streaming}"))
                                .color(Color32::from_gray(200)),
                        );
                    }
                });

            if let Some(pending) = &task.pending_confirm {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(RichText::new(&pending.title).strong().color(WARN));
                    ui.label(&pending.message);
                    ui.horizontal(|ui| {
                        if ui.button("允许").clicked() {
                            requests.push(ClientRequest::ConfirmDecision {
                                request_id: pending.request_id.clone(),
                                allow: true,
                            });
                        }
                        if ui.button("拒绝").clicked() {
                            requests.push(ClientRequest::ConfirmDecision {
                                request_id: pending.request_id.clone(),
                                allow: false,
                            });
                        }
                    });
                });
            }

            let diff_for_task = self
                .diff
                .as_ref()
                .filter(|(id, _, _)| id == &task.id)
                .cloned();
            let files = diff_for_task
                .as_ref()
                .map(|(_, _, files)| files.clone())
                .unwrap_or_else(|| task.changed_files.clone());
            if !files.is_empty() {
                ui.label(
                    RichText::new(format!("改动文件：{}", files.join(", ")))
                        .small()
                        .color(DIM),
                );
            }
            if let Some((_, diff, _)) = &diff_for_task {
                if !diff.trim().is_empty() {
                    egui::ScrollArea::both()
                        .id_salt("agent_diff")
                        .max_height(180.0)
                        .show(ui, |ui| {
                            ui.label(RichText::new(diff).monospace().small());
                        });
                }
            }

            ui.horizontal(|ui| match task.state {
                TaskState::PendingReview => {
                    if ui.button("预览").clicked() {
                        requests.push(ClientRequest::PreviewTask {
                            task_id: task.id.clone(),
                        });
                    }
                    if ui.button("合并到当前分支").clicked() {
                        requests.push(ClientRequest::MergeTask {
                            task_id: task.id.clone(),
                        });
                    }
                    if ui.button("丢弃").clicked() {
                        requests.push(ClientRequest::DiscardTask {
                            task_id: task.id.clone(),
                        });
                    }
                }
                TaskState::Running | TaskState::Queued | TaskState::WaitingConfirm | TaskState::Verifying => {
                    if ui.button("取消任务").clicked() {
                        requests.push(ClientRequest::CancelTask {
                            task_id: task.id.clone(),
                        });
                    }
                }
                _ => {}
            });
            if let Some(pid) = task.preview_pid {
                ui.label(
                    RichText::new(format!("预览窗口运行中（pid {pid}）"))
                        .small()
                        .color(DIM),
                );
            }

            ui.add(
                egui::TextEdit::multiline(&mut input)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
            let can_continue = matches!(task.state, TaskState::PendingReview | TaskState::Failed)
                && task.worktree.is_some();
            if can_continue {
                if ui.button("继续对话调整").clicked() {
                    let message = input.trim().to_string();
                    if !message.is_empty() {
                        requests.push(ClientRequest::ContinueTask {
                            task_id: task.id.clone(),
                            message,
                        });
                        input.clear();
                    }
                }
            } else {
                ui.label(
                    RichText::new("当前任务执行中/已结束，可点「新任务」下新需求")
                        .small()
                        .color(DIM),
                );
            }
        } else {
            ui.label(RichText::new("新建开发任务").strong());
            ui.label(
                RichText::new("用自然语言描述要改的工程内容（场景/材质/脚本），Pi 会在隔离分支后台完成并自验。")
                    .small()
                    .color(DIM),
            );
            ui.add(
                egui::TextEdit::multiline(&mut input)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .hint_text("例如：把默认场景的地面改成蓝色，并加一盏暖色方向光"),
            );
            if ui.button("发送新任务").clicked() {
                let message = input.trim().to_string();
                if !message.is_empty() {
                    requests.push(ClientRequest::CreateTask { message });
                    input.clear();
                }
            }
        }

        self.input = input;
        if deselect {
            self.selected = None;
        }
        if let Some(id) = selection_click {
            self.selected = Some(id.clone());
            requests.push(ClientRequest::GetDiff { task_id: id });
        }
        if reconnect {
            match self.client.reconnect() {
                Ok(()) => self.status = Some(("已重新连接 daemon".to_string(), false)),
                Err(error) => self.status = Some((error, true)),
            }
        }
        for request in requests {
            self.send(request);
        }
    }

    fn poll_events(&mut self, focused: bool) {
        for event in self.client.poll() {
            match event {
                ClientEvent::Event(event) => self.handle_event(event, focused),
                ClientEvent::Closed(message) => self.status = Some((message, true)),
            }
        }
    }

    fn handle_event(&mut self, event: ServerEvent, focused: bool) {
        match event {
            ServerEvent::HelloOk { .. } => {}
            ServerEvent::Error { message } => self.status = Some((message, true)),
            ServerEvent::Notice { message } => self.status = Some((message, false)),
            ServerEvent::Tasks { tasks } => {
                self.tasks = tasks;
                self.last_states = self
                    .tasks
                    .iter()
                    .map(|task| (task.id.clone(), task.state))
                    .collect();
                if let Some(id) = &self.selected {
                    if !self.tasks.iter().any(|task| &task.id == id) {
                        self.selected = None;
                    }
                }
            }
            ServerEvent::TaskUpdated { task } => {
                let previous = self.last_states.insert(task.id.clone(), task.state);
                self.streaming.remove(&task.id);
                if let Some(existing) = self.tasks.iter_mut().find(|t| t.id == task.id) {
                    *existing = task.clone();
                } else {
                    self.tasks.push(task.clone());
                }
                if self.selected.is_none() {
                    self.selected = Some(task.id.clone());
                }
                if self.selected.as_deref() == Some(task.id.as_str()) {
                    if let Some(diff) = &task.diff {
                        let same = self
                            .diff
                            .as_ref()
                            .map(|(id, d, _)| id == &task.id && d == diff)
                            .unwrap_or(false);
                        if !same {
                            self.diff =
                                Some((task.id.clone(), diff.clone(), task.changed_files.clone()));
                        }
                    }
                }
                if !focused {
                    if let Some((title, body)) = completion_notification(previous, &task) {
                        notify::send(&title, &body);
                    }
                }
            }
            ServerEvent::ChatDelta { task_id, delta } => {
                self.streaming.entry(task_id).or_default().push_str(&delta);
            }
            ServerEvent::ConfirmRequest { .. } | ServerEvent::ConfirmResolved { .. } => {}
            ServerEvent::Diff {
                task_id,
                diff,
                files,
            } => {
                self.diff = Some((task_id, diff, files));
            }
            ServerEvent::GitStatus { is_repo } => {
                self.is_repo = Some(is_repo);
            }
        }
    }

    fn send(&mut self, request: ClientRequest) {
        if let Err(error) = self.client.send(&request) {
            self.status = Some((error, true));
        }
    }
}

/// 任务状态迁移到「待确认 / 失败」时生成系统通知内容；历史首次出现或状态未变不通知。
fn completion_notification(
    previous: Option<TaskState>,
    task: &TaskRecord,
) -> Option<(String, String)> {
    if previous.is_none() || previous == Some(task.state) {
        return None;
    }
    match task.state {
        TaskState::PendingReview => Some((
            "Geese 后台任务完成".to_string(),
            format!("待确认：{}", task.title),
        )),
        TaskState::Failed => {
            if task.error.as_deref() == Some("已取消") {
                return None;
            }
            Some((
                "Geese 后台任务失败".to_string(),
                format!(
                    "{}：{}",
                    task.title,
                    task.error.clone().unwrap_or_else(|| "未知错误".to_string())
                ),
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, state: TaskState) -> TaskRecord {
        TaskRecord {
            id: id.to_string(),
            title: "测试任务".to_string(),
            prompt: "改场景".to_string(),
            state,
            branch: None,
            base_branch: None,
            base_head: None,
            worktree: None,
            session_file: None,
            pi_pid: None,
            preview_pid: None,
            changed_files: vec![],
            diff: None,
            verification: None,
            error: None,
            pending_confirm: None,
            messages: vec![],
            verify_attempts: 0,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn task_updates_upsert_select_and_track_diff() {
        let mut panel = AgentPanel::new(PathBuf::from("."));
        panel.handle_event(ServerEvent::Tasks { tasks: vec![] }, true);
        let mut first = task("t1", TaskState::Queued);
        panel.handle_event(
            ServerEvent::TaskUpdated {
                task: first.clone(),
            },
            true,
        );
        assert_eq!(panel.tasks.len(), 1);
        assert_eq!(panel.selected.as_deref(), Some("t1"));

        first.state = TaskState::PendingReview;
        first.diff = Some("diff --git a b".to_string());
        first.changed_files = vec!["assets/scenes/default.scene.json".to_string()];
        panel.handle_event(
            ServerEvent::TaskUpdated {
                task: first.clone(),
            },
            true,
        );
        assert_eq!(panel.tasks.len(), 1, "同一任务更新不新增");
        assert_eq!(panel.tasks[0].state, TaskState::PendingReview);
        let (id, diff, files) = panel.diff.clone().unwrap();
        assert_eq!(id, "t1");
        assert!(diff.contains("diff --git"));
        assert_eq!(files, vec!["assets/scenes/default.scene.json".to_string()]);
    }

    #[test]
    fn chat_delta_streams_until_task_update_and_git_status_tracked() {
        let mut panel = AgentPanel::new(PathBuf::from("."));
        panel.handle_event(ServerEvent::GitStatus { is_repo: false }, true);
        assert_eq!(panel.is_repo, Some(false));
        panel.handle_event(
            ServerEvent::ChatDelta {
                task_id: "t1".to_string(),
                delta: "你".to_string(),
            },
            true,
        );
        panel.handle_event(
            ServerEvent::ChatDelta {
                task_id: "t1".to_string(),
                delta: "好".to_string(),
            },
            true,
        );
        assert_eq!(panel.streaming.get("t1").map(String::as_str), Some("你好"));
        panel.handle_event(
            ServerEvent::TaskUpdated {
                task: task("t1", TaskState::Running),
            },
            true,
        );
        assert!(panel.streaming.get("t1").is_none());
        panel.handle_event(
            ServerEvent::Error {
                message: "出错了".to_string(),
            },
            true,
        );
        assert_eq!(panel.status, Some(("出错了".to_string(), true)));
    }
    #[test]
    fn completion_notification_only_on_review_or_failed_transitions() {
        let mut t = task("t1", TaskState::PendingReview);
        assert!(completion_notification(Some(TaskState::Verifying), &t).is_some());
        assert!(completion_notification(None, &t).is_none(), "首次加载/新任务不通知");
        assert!(
            completion_notification(Some(TaskState::PendingReview), &t).is_none(),
            "状态未变不重复通知"
        );

        t.state = TaskState::Failed;
        t.error = Some("校验未通过".to_string());
        assert!(completion_notification(Some(TaskState::Verifying), &t).is_some());
        t.error = Some("已取消".to_string());
        assert!(completion_notification(Some(TaskState::Running), &t).is_none(), "手动取消不通知");
        t.state = TaskState::Running;
        t.error = None;
        assert!(completion_notification(Some(TaskState::Running), &t).is_none());
    }

}
