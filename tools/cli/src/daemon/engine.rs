//! daemon 的核心状态机：任务队列、隔离 worktree、Pi RPC 事件翻译、确认/自验/合并/丢弃。
//!
//! 单线程事件循环（`Engine::run`）：所有外部输入（客户端请求、Pi 事件、自验结果）都通过
//! 一个 mpsc 通道进来，避免共享可变状态。git 与自验在事件循环里同步/后台线程执行。

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use agent_protocol::{
    encode_line, unix_now, ClientRequest, PendingConfirm, ServerEvent, TaskRecord, TaskState,
    Verification,
};
use serde_json::Value;

use super::{git, new_task_id, pi, save_task, verify, DaemonConfig, SESSIONS_DIR, WORKSPACES_DIR};

/// 送进 engine 事件循环的输入。
pub enum CoreInput {
    /// 面板连接已鉴权，加入广播列表。
    Attach {
        conn_id: u64,
        writer: Arc<Mutex<TcpStream>>,
    },
    /// 面板连接断开。
    Detach { conn_id: u64 },
    /// 面板发来的请求。
    Request {
        conn_id: u64,
        request: ClientRequest,
    },
    /// Pi 子进程 stdout 的一行 JSON。
    PiLine { task_id: String, value: Value },
    /// 后台自验线程的结果。
    VerifyDone {
        task_id: String,
        result: Verification,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Running,
    WaitingConfirm,
    Verifying,
    Review,
}

struct ActiveTask {
    task_id: String,
    pi: Option<pi::PiProcess>,
    stage: Stage,
    worktree: PathBuf,
}

/// daemon 的核心引擎。
pub struct Engine {
    root: PathBuf,
    config: DaemonConfig,
    tasks: Vec<TaskRecord>,
    queue: VecDeque<String>,
    active: Option<ActiveTask>,
    clients: HashMap<u64, Arc<Mutex<TcpStream>>>,
    /// 各任务的隔离预览窗口（`preview_task` 拉起），合并/丢弃/续聊/关闭时清理。
    previews: HashMap<String, Child>,
    input_tx: mpsc::Sender<CoreInput>,
}

impl Engine {
    /// 启动时加载任务历史并恢复：`queued` 继续排队；`running`/`verifying`/`waiting_confirm`
    /// 标为 `failed(interrupted)`，可经「继续对话」恢复。
    pub fn new(root: PathBuf, config: DaemonConfig, input_tx: mpsc::Sender<CoreInput>) -> Self {
        let mut tasks = super::load_tasks(&root);
        let mut queue = VecDeque::new();
        for task in &mut tasks {
            let mut changed = false;
            if task.pi_pid.is_some() {
                task.pi_pid = None;
                changed = true;
            }
            if task.preview_pid.is_some() {
                task.preview_pid = None;
                changed = true;
            }
            match task.state {
                TaskState::Running | TaskState::Verifying | TaskState::WaitingConfirm => {
                    task.state = TaskState::Failed;
                    task.error = Some("守护进程重启导致任务中断，可继续对话恢复".to_string());
                    task.pending_confirm = None;
                    changed = true;
                }
                TaskState::Queued => queue.push_back(task.id.clone()),
                _ => {}
            }
            if changed {
                task.touch();
                if let Err(error) = save_task(&root, task) {
                    log::warn!("保存恢复后的任务 {} 失败：{error}", task.id);
                }
            }
        }
        Engine {
            root,
            config,
            tasks,
            queue,
            active: None,
            clients: HashMap::new(),
            previews: HashMap::new(),
            input_tx,
        }
    }

    /// 事件循环入口。
    pub fn run(mut self, rx: mpsc::Receiver<CoreInput>) {
        self.pump();
        while let Ok(input) = rx.recv() {
            match input {
                CoreInput::Attach { conn_id, writer } => {
                    self.clients.insert(conn_id, writer);
                    let tasks = self.tasks.clone();
                    let is_repo = git::is_repo(&self.root);
                    self.send_to(conn_id, &ServerEvent::Tasks { tasks });
                    self.send_to(conn_id, &ServerEvent::GitStatus { is_repo });
                }
                CoreInput::Detach { conn_id } => {
                    self.clients.remove(&conn_id);
                }
                CoreInput::Request { conn_id, request } => self.handle_request(conn_id, request),
                CoreInput::PiLine { task_id, value } => self.handle_pi_line(&task_id, value),
                CoreInput::VerifyDone { task_id, result } => {
                    self.handle_verify_done(&task_id, result)
                }
            }
        }
    }

    // ── 连接读写 ──

    fn send_to(&mut self, conn_id: u64, event: &ServerEvent) {
        let Ok(line) = encode_line(event) else { return };
        let failed = match self.clients.get(&conn_id) {
            Some(writer) => match writer.lock() {
                Ok(mut stream) => stream
                    .write_all(line.as_bytes())
                    .and_then(|()| stream.flush())
                    .is_err(),
                Err(_) => true,
            },
            None => false,
        };
        if failed {
            self.clients.remove(&conn_id);
        }
    }

    fn broadcast(&mut self, event: &ServerEvent) {
        let Ok(line) = encode_line(event) else { return };
        let mut dead = Vec::new();
        for (conn_id, writer) in &self.clients {
            let failed = match writer.lock() {
                Ok(mut stream) => stream
                    .write_all(line.as_bytes())
                    .and_then(|()| stream.flush())
                    .is_err(),
                Err(_) => true,
            };
            if failed {
                dead.push(*conn_id);
            }
        }
        for conn_id in dead {
            self.clients.remove(&conn_id);
        }
    }

    fn emit_error(&mut self, conn_id: u64, message: impl Into<String>) {
        self.send_to(
            conn_id,
            &ServerEvent::Error {
                message: message.into(),
            },
        );
    }

    fn notice(&mut self, message: impl Into<String>) {
        self.broadcast(&ServerEvent::Notice {
            message: message.into(),
        });
    }

    fn emit_task(&mut self, task: TaskRecord) {
        self.broadcast(&ServerEvent::TaskUpdated { task });
    }

    // ── 任务存取 ──

    fn idx(&self, id: &str) -> Option<usize> {
        self.tasks.iter().position(|task| task.id == id)
    }

    fn task_snapshot(&self, id: &str) -> Option<TaskRecord> {
        self.tasks.iter().find(|task| task.id == id).cloned()
    }

    fn update_task(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut TaskRecord),
    ) -> Option<TaskRecord> {
        let index = self.idx(id)?;
        let updated = {
            let task = &mut self.tasks[index];
            change(task);
            task.touch();
            task.clone()
        };
        if let Err(error) = save_task(&self.root, &updated) {
            log::warn!("保存任务 {} 失败：{error}", updated.id);
        }
        Some(updated)
    }

    // ── 队列与执行槽位 ──

    fn pump(&mut self) {
        if self.active.is_some() {
            return;
        }
        loop {
            if self.active.is_some() {
                return;
            }
            // 同工程一次只占一个槽位：有待确认/执行中的任务时不启动排队任务。
            if self.tasks.iter().any(|task| task.state.holds_slot()) {
                return;
            }
            let Some(id) = self.queue.pop_front() else {
                return;
            };
            let Some(index) = self.idx(&id) else { continue };
            if self.tasks[index].state != TaskState::Queued {
                continue;
            }
            if self.start_task(&id) {
                return;
            }
        }
    }

    fn stop_active(&mut self) {
        if let Some(mut active) = self.active.take() {
            if let Some(mut process) = active.pi.take() {
                process.kill();
            }
        }
    }

    /// 结束某任务的隔离预览窗口并清掉任务记录里的 `preview_pid`。
    fn stop_preview(&mut self, task_id: &str) {
        let had_child = self
            .previews
            .remove(task_id)
            .map(|mut child| {
                let _ = child.kill();
                let _ = child.wait();
            })
            .is_some();
        let had_pid = self
            .task_snapshot(task_id)
            .map(|task| task.preview_pid.is_some())
            .unwrap_or(false);
        if had_child || had_pid {
            if let Some(updated) = self.update_task(task_id, |task| {
                task.preview_pid = None;
            }) {
                self.emit_task(updated);
            }
        }
    }

    fn handle_preview_task(&mut self, conn_id: u64, task_id: &str) {
        let Some(task) = self.task_snapshot(task_id) else {
            self.emit_error(conn_id, format!("任务不存在：{task_id}"));
            return;
        };
        let Some(worktree_rel) = task.worktree.clone() else {
            self.emit_error(conn_id, "该任务还没有隔离工作区，无法预览");
            return;
        };
        let worktree = self.root.join(&worktree_rel);
        if !worktree.is_dir() {
            self.emit_error(conn_id, "隔离工作区不存在（可能已被清理），无法预览");
            return;
        }

        // 已有存活预览窗口时直接提示（重复点击不叠加窗口）；已退出的先清掉。
        let mut stale_exited = false;
        if let Some(child) = self.previews.get_mut(task_id) {
            match child.try_wait() {
                Ok(None) => {
                    let pid = child.id();
                    self.notice(format!("预览窗口已在运行（pid {pid}，任务 {task_id}）"));
                    return;
                }
                _ => stale_exited = true,
            }
        }
        if stale_exited {
            self.previews.remove(task_id);
            if let Some(updated) = self.update_task(task_id, |task| {
                task.preview_pid = None;
            }) {
                self.emit_task(updated);
            }
        }

        let (program, args) = match verify::preview_command(&worktree, &self.config) {
            Ok(command) => command,
            Err(error) => {
                self.emit_error(conn_id, format!("准备预览失败：{error}"));
                return;
            }
        };
        let mut command = std::process::Command::new(&program);
        command
            .args(&args)
            .current_dir(&worktree)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // 不要给后台拉起的预览进程弹一个多余的控制台黑框；窗口本身照常显示。
            command.creation_flags(0x0800_0000);
        }
        match command.spawn() {
            Ok(child) => {
                let pid = child.id();
                self.previews.insert(task_id.to_string(), child);
                if let Some(updated) = self.update_task(task_id, |task| {
                    task.preview_pid = Some(pid);
                }) {
                    self.emit_task(updated);
                }
                self.notice(format!("预览窗口已启动（pid {pid}，任务 {task_id}）"));
            }
            Err(error) => self.emit_error(
                conn_id,
                format!("启动预览窗口失败：{error}（程序 {}）", program.display()),
            ),
        }
    }

    fn fail_task(&mut self, id: &str, message: String) {
        let updated = self.update_task(id, |task| {
            task.state = TaskState::Failed;
            task.error = Some(message);
            task.pending_confirm = None;
            task.pi_pid = None;
        });
        if let Some(task) = updated {
            self.emit_task(task);
        }
    }

    fn fail_active(&mut self, id: &str, message: String) {
        self.fail_task(id, message);
        self.stop_active();
        self.pump();
    }

    fn spawn_pi(
        &self,
        task_id: &str,
        worktree: &Path,
        session_dir: &Path,
        session_file: Option<&Path>,
    ) -> Result<pi::PiProcess, String> {
        let tx = self.input_tx.clone();
        let line_task = task_id.to_string();
        let on_line = Box::new(move |line: String| {
            match serde_json::from_str::<Value>(&line) {
                Ok(value) => {
                    let _ = tx.send(CoreInput::PiLine {
                        task_id: line_task.clone(),
                        value,
                    });
                }
                Err(error) => log::debug!("忽略 Pi 的非 JSON 输出（{error}）：{line}"),
            }
        });
        let stderr_task = task_id.to_string();
        let on_stderr = Box::new(move |line: String| {
            log::warn!("[pi:{stderr_task}] {line}");
        });
        pi::spawn(pi::PiSpawn {
            program: &self.config.pi_program,
            prefix_args: &self.config.pi_prefix_args,
            cwd: worktree,
            session_dir,
            session_file,
            geese_bin: self.config.geese_bin.as_deref(),
            on_line,
            on_stderr,
        })
    }

    fn send_pi(
        &mut self,
        send: impl FnOnce(&mut pi::PiProcess) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(active) = self.active.as_mut() else {
            return Err("没有运行中的 Pi 子进程".to_string());
        };
        let Some(process) = active.pi.as_mut() else {
            return Err("Pi 子进程已退出".to_string());
        };
        send(process)
    }

    /// 启动一个排队任务；成功占用槽位返回 true，失败已标记 failed 返回 false。
    fn start_task(&mut self, id: &str) -> bool {
        let Some(task) = self.task_snapshot(id) else {
            return false;
        };
        if task.state != TaskState::Queued {
            return false;
        }
        if !git::is_repo(&self.root) {
            self.fail_task(id, "当前工程不是 git 仓库".to_string());
            return false;
        }
        let base_head = match git::head_commit(&self.root) {
            Ok(value) => value,
            Err(error) => {
                self.fail_task(id, error);
                return false;
            }
        };
        let base_branch = match git::current_branch(&self.root) {
            Ok(value) => value,
            Err(error) => {
                self.fail_task(id, error);
                return false;
            }
        };
        let branch = format!("geese/{id}");
        let worktree_rel = format!("{WORKSPACES_DIR}/{id}");
        let worktree = self.root.join(&worktree_rel);
        let session_dir = self.root.join(SESSIONS_DIR);
        if let Err(error) = git::create_worktree(&self.root, &worktree, &branch, &base_head) {
            self.fail_task(id, error);
            return false;
        }
        let process = match self.spawn_pi(id, &worktree, &session_dir, None) {
            Ok(process) => process,
            Err(error) => {
                git::remove_worktree(&self.root, &worktree, &branch);
                self.fail_task(id, error);
                return false;
            }
        };
        let pid = process.pid;
        let updated = self.update_task(id, |task| {
            task.branch = Some(branch.clone());
            task.base_branch = Some(base_branch.clone());
            task.base_head = Some(base_head.clone());
            task.worktree = Some(worktree_rel.clone());
            task.state = TaskState::Running;
            task.error = None;
            task.pending_confirm = None;
            task.pi_pid = Some(pid);
            task.verify_attempts = 0;
        });
        self.active = Some(ActiveTask {
            task_id: id.to_string(),
            pi: Some(process),
            stage: Stage::Running,
            worktree,
        });
        if let Some(task) = updated {
            self.emit_task(task);
        }
        let prompt = self
            .task_snapshot(id)
            .map(|task| task.prompt)
            .unwrap_or_default();
        let sent = self.send_pi(|process| {
            process.send_get_state("geese-state")?;
            process.send_prompt(&prompt)
        });
        if let Err(error) = sent {
            self.fail_active(id, format!("发送任务给 Pi 失败：{error}"));
            return false;
        }
        true
    }

    // ── 客户端请求分发 ──

    fn handle_request(&mut self, conn_id: u64, request: ClientRequest) {
        match request {
            ClientRequest::Hello { .. } => {}
            ClientRequest::Ping => {
                self.send_to(
                    conn_id,
                    &ServerEvent::Notice {
                        message: "pong".to_string(),
                    },
                );
            }
            ClientRequest::ListTasks => {
                let tasks = self.tasks.clone();
                let is_repo = git::is_repo(&self.root);
                self.send_to(conn_id, &ServerEvent::Tasks { tasks });
                self.send_to(conn_id, &ServerEvent::GitStatus { is_repo });
            }
            ClientRequest::InitGit => self.handle_init_git(conn_id),
            ClientRequest::CreateTask { message } => self.handle_create_task(conn_id, &message),
            ClientRequest::ContinueTask { task_id, message } => {
                self.handle_continue_task(conn_id, &task_id, &message)
            }
            ClientRequest::CancelTask { task_id } => self.handle_cancel_task(conn_id, &task_id),
            ClientRequest::PreviewTask { task_id } => self.handle_preview_task(conn_id, &task_id),
            ClientRequest::ConfirmDecision { request_id, allow } => {
                self.handle_confirm_decision(conn_id, &request_id, allow)
            }
            ClientRequest::GetDiff { task_id } => self.handle_get_diff(conn_id, &task_id),
            ClientRequest::MergeTask { task_id } => self.handle_merge_task(conn_id, &task_id),
            ClientRequest::DiscardTask { task_id } => self.handle_discard_task(conn_id, &task_id),
        }
    }

    fn handle_init_git(&mut self, conn_id: u64) {
        if git::is_repo(&self.root) {
            self.broadcast(&ServerEvent::GitStatus { is_repo: true });
            self.send_to(
                conn_id,
                &ServerEvent::Notice {
                    message: "当前工程已经是 git 仓库".to_string(),
                },
            );
            return;
        }
        match git::init_repo(&self.root) {
            Ok(()) => {
                self.broadcast(&ServerEvent::GitStatus { is_repo: true });
                self.notice("已初始化 git 仓库并完成首次提交");
                self.pump();
            }
            Err(error) => self.emit_error(conn_id, format!("初始化 git 仓库失败：{error}")),
        }
    }

    fn handle_create_task(&mut self, conn_id: u64, message: &str) {
        let message = message.trim().to_string();
        if message.is_empty() {
            self.emit_error(conn_id, "任务内容不能为空");
            return;
        }
        if !git::is_repo(&self.root) {
            self.send_to(conn_id, &ServerEvent::GitStatus { is_repo: false });
            self.emit_error(
                conn_id,
                "当前工程不是 git 仓库：请先在面板点「初始化 Git 仓库」",
            );
            return;
        }
        let mut id = new_task_id();
        while self.idx(&id).is_some() {
            id = new_task_id();
        }
        let now = unix_now();
        let mut task = TaskRecord {
            id: id.clone(),
            title: TaskRecord::summarize_title(&message),
            prompt: message.clone(),
            state: TaskState::Queued,
            branch: None,
            base_branch: None,
            base_head: None,
            worktree: None,
            session_file: None,
            pi_pid: None,
            preview_pid: None,
            changed_files: Vec::new(),
            diff: None,
            verification: None,
            error: None,
            pending_confirm: None,
            messages: Vec::new(),
            verify_attempts: 0,
            created_at: now,
            updated_at: now,
        };
        task.push_message("user", &message, None);
        self.tasks.push(task.clone());
        if let Err(error) = save_task(&self.root, &task) {
            log::warn!("保存新任务失败：{error}");
        }
        self.emit_task(task);
        self.queue.push_back(id);
        self.pump();
    }

    fn handle_continue_task(&mut self, conn_id: u64, task_id: &str, message: &str) {
        let message = message.trim().to_string();
        if message.is_empty() {
            self.emit_error(conn_id, "继续对话的消息不能为空");
            return;
        }
        let Some(task) = self.task_snapshot(task_id) else {
            self.emit_error(conn_id, format!("任务不存在：{task_id}"));
            return;
        };
        if !matches!(task.state, TaskState::PendingReview | TaskState::Failed) {
            self.emit_error(conn_id, "只有待确认或失败的任务可以继续对话调整");
            return;
        }
        if let Some(active) = &self.active {
            if active.task_id != task_id {
                self.emit_error(conn_id, "当前有别的任务占用执行槽位，先合并或丢弃它");
                return;
            }
        }
        if !git::is_repo(&self.root) {
            self.emit_error(conn_id, "当前工程不是 git 仓库");
            return;
        }
        let Some(branch) = task.branch.clone() else {
            self.emit_error(conn_id, "该任务还没有隔离分支（可能启动前就失败了），无法继续");
            return;
        };
        let _ = branch;
        let Some(worktree_rel) = task.worktree.clone() else {
            self.emit_error(conn_id, "该任务没有隔离工作区，无法继续");
            return;
        };
        let worktree = self.root.join(&worktree_rel);
        if !worktree.is_dir() {
            self.emit_error(conn_id, "隔离工作区不存在（可能已被清理），无法继续");
            return;
        }
        // 继续调整会改动 worktree，先关掉旧的隔离预览窗口。
        self.stop_preview(task_id);
        let session_dir = self.root.join(SESSIONS_DIR);

        let reuse = self
            .active
            .as_ref()
            .map(|active| active.task_id == task_id && active.pi.is_some())
            .unwrap_or(false);
        if reuse {
            if let Some(active) = self.active.as_mut() {
                active.stage = Stage::Running;
            }
        } else {
            if let Some(mut active) = self.active.take() {
                if let Some(mut process) = active.pi.take() {
                    process.kill();
                }
            }
            let session_file = task
                .session_file
                .as_ref()
                .map(PathBuf::from)
                .filter(|path| path.is_file());
            let process =
                match self.spawn_pi(task_id, &worktree, &session_dir, session_file.as_deref()) {
                    Ok(process) => process,
                    Err(error) => {
                        self.emit_error(conn_id, format!("启动 Pi 失败：{error}"));
                        return;
                    }
                };
            let pid = process.pid;
            self.active = Some(ActiveTask {
                task_id: task_id.to_string(),
                pi: Some(process),
                stage: Stage::Running,
                worktree,
            });
            let _ = self.update_task(task_id, |task| {
                task.pi_pid = Some(pid);
            });
        }

        let updated = self.update_task(task_id, |task| {
            task.state = TaskState::Running;
            task.error = None;
            task.pending_confirm = None;
            task.verify_attempts = 0;
            task.push_message("user", &message, None);
        });
        if let Some(task) = updated {
            self.emit_task(task);
        }
        if let Err(error) = self.send_pi(|process| process.send_prompt(&message)) {
            self.fail_active(task_id, format!("发送消息给 Pi 失败：{error}"));
        }
    }

    fn handle_cancel_task(&mut self, conn_id: u64, task_id: &str) {
        let Some(task) = self.task_snapshot(task_id) else {
            self.emit_error(conn_id, format!("任务不存在：{task_id}"));
            return;
        };
        let is_active = self
            .active
            .as_ref()
            .map(|active| active.task_id == task_id)
            .unwrap_or(false);
        if is_active {
            self.queue.retain(|queued| queued != task_id);
            self.fail_active(task_id, "已取消".to_string());
            self.notice(format!("任务 {task_id} 已取消"));
        } else if task.state == TaskState::Queued {
            self.queue.retain(|queued| queued != task_id);
            let updated = self.update_task(task_id, |task| {
                task.state = TaskState::Failed;
                task.error = Some("已取消".to_string());
            });
            if let Some(task) = updated {
                self.emit_task(task);
            }
            self.notice(format!("排队任务 {task_id} 已取消"));
            self.pump();
        } else {
            self.emit_error(
                conn_id,
                "只有执行中或排队中的任务可以取消；待确认任务请用「丢弃」",
            );
        }
    }

    fn handle_confirm_decision(&mut self, conn_id: u64, request_id: &str, allow: bool) {
        let Some(active) = self.active.as_ref() else {
            self.emit_error(conn_id, "没有正在等待确认的任务");
            return;
        };
        let task_id = active.task_id.clone();
        let Some(task) = self.task_snapshot(&task_id) else {
            return;
        };
        let Some(pending) = task.pending_confirm else {
            self.emit_error(conn_id, "没有这个确认请求（可能已被处理）");
            return;
        };
        if pending.request_id != request_id {
            self.emit_error(conn_id, "确认请求已过期或不存在");
            return;
        }
        let updated = self.update_task(&task_id, |task| {
            task.pending_confirm = None;
            task.state = TaskState::Running;
        });
        if let Some(active) = self.active.as_mut() {
            active.stage = Stage::Running;
        }
        if let Some(task) = updated {
            self.emit_task(task);
        }
        self.broadcast(&ServerEvent::ConfirmResolved {
            task_id: task_id.clone(),
            request_id: request_id.to_string(),
            allowed: allow,
        });
        if let Err(error) = self.send_pi(|process| process.send_confirm_response(request_id, allow))
        {
            self.fail_active(&task_id, format!("回复 Pi 确认失败：{error}"));
        }
    }

    fn handle_get_diff(&mut self, conn_id: u64, task_id: &str) {
        let Some(task) = self.task_snapshot(task_id) else {
            self.emit_error(conn_id, format!("任务不存在：{task_id}"));
            return;
        };
        let mut files = task.changed_files.clone();
        let mut diff = task.diff.clone().unwrap_or_default();
        if diff.is_empty() {
            if let (Some(base), Some(branch)) = (task.base_head.clone(), task.branch.clone()) {
                if let Ok((fresh_files, fresh_diff)) =
                    git::diff_branch(&self.root, &base, &branch)
                {
                    files = fresh_files;
                    diff = fresh_diff;
                }
            }
        }
        self.send_to(
            conn_id,
            &ServerEvent::Diff {
                task_id: task_id.to_string(),
                diff,
                files,
            },
        );
    }

    fn handle_merge_task(&mut self, conn_id: u64, task_id: &str) {
        let Some(task) = self.task_snapshot(task_id) else {
            self.emit_error(conn_id, format!("任务不存在：{task_id}"));
            return;
        };
        if task.state != TaskState::PendingReview {
            self.emit_error(conn_id, "只有待确认的任务可以合并");
            return;
        }
        if let Some(active) = &self.active {
            if active.task_id != task_id {
                self.emit_error(conn_id, "当前有别的任务占用执行槽位，先处理它");
                return;
            }
        }
        if !git::is_repo(&self.root) {
            self.emit_error(conn_id, "当前工程不是 git 仓库");
            return;
        }
        let Some(branch) = task.branch.clone() else {
            self.emit_error(conn_id, "任务没有隔离分支，无法合并");
            return;
        };
        let Some(base_branch) = task.base_branch.clone() else {
            self.emit_error(conn_id, "任务没有记录发起时的分支，无法合并");
            return;
        };
        match git::current_branch(&self.root) {
            Ok(current) if current == base_branch => {}
            Ok(current) => {
                self.emit_error(
                    conn_id,
                    format!(
                        "当前分支是 {current}，不是发起任务时的分支 {base_branch}，请切回后再合并"
                    ),
                );
                return;
            }
            Err(error) => {
                self.emit_error(conn_id, error);
                return;
            }
        }
        match git::is_clean(&self.root) {
            Ok(true) => {}
            Ok(false) => {
                self.emit_error(conn_id, "主工作区有未提交改动，请先提交或暂存后再合并");
                return;
            }
            Err(error) => {
                self.emit_error(conn_id, error);
                return;
            }
        }
        match git::merge_branch(&self.root, &branch) {
            Ok(git::MergeOutcome::Merged) => {
                // 先结束 Pi 子进程（它的 cwd 就在 worktree 里），再删 worktree。
                let is_active = self
                    .active
                    .as_ref()
                    .map(|active| active.task_id == task_id)
                    .unwrap_or(false);
                if is_active {
                    self.stop_active();
                }
                self.stop_preview(task_id);
                let worktree = task
                    .worktree
                    .as_ref()
                    .map(|rel| self.root.join(rel))
                    .unwrap_or_else(|| self.root.join(format!("{WORKSPACES_DIR}/{task_id}")));
                git::remove_worktree(&self.root, &worktree, &branch);
                let updated = self.update_task(task_id, |task| {
                    task.state = TaskState::Merged;
                    task.error = None;
                    task.pending_confirm = None;
                    task.pi_pid = None;
                });
                if let Some(task) = updated {
                    self.emit_task(task);
                }
                self.notice(format!("任务 {task_id} 已合并到 {base_branch}"));
                self.pump();
            }
            Ok(git::MergeOutcome::Conflict { files, detail }) => {
                let list = if files.is_empty() {
                    detail
                } else {
                    format!("冲突文件：{}（{detail}）", files.join(", "))
                };
                self.emit_error(
                    conn_id,
                    format!("合并冲突，已中止合并、主工作区保持原样：{list}"),
                );
            }
            Err(error) => self.emit_error(conn_id, error),
        }
    }

    fn handle_discard_task(&mut self, conn_id: u64, task_id: &str) {
        let Some(task) = self.task_snapshot(task_id) else {
            self.emit_error(conn_id, format!("任务不存在：{task_id}"));
            return;
        };
        if matches!(task.state, TaskState::Merged | TaskState::Discarded) {
            self.emit_error(conn_id, "任务已是终态，不能再丢弃");
            return;
        }
        if let Some(active) = &self.active {
            if active.task_id != task_id {
                self.emit_error(conn_id, "当前有别的任务占用执行槽位，先处理它");
                return;
            }
        }
        self.queue.retain(|queued| queued != task_id);
        let is_active = self
            .active
            .as_ref()
            .map(|active| active.task_id == task_id)
            .unwrap_or(false);
        if is_active {
            self.stop_active();
        }
        self.stop_preview(task_id);
        if let Some(branch) = task.branch.clone() {
            let worktree = task
                .worktree
                .as_ref()
                .map(|rel| self.root.join(rel))
                .unwrap_or_else(|| self.root.join(format!("{WORKSPACES_DIR}/{task_id}")));
            git::remove_worktree(&self.root, &worktree, &branch);
        }
        let updated = self.update_task(task_id, |task| {
            task.state = TaskState::Discarded;
            task.error = None;
            task.pending_confirm = None;
            task.pi_pid = None;
        });
        if let Some(task) = updated {
            self.emit_task(task);
        }
        self.notice(format!("任务 {task_id} 已丢弃"));
        self.pump();
    }

    // ── Pi 事件 ──

    fn handle_pi_line(&mut self, task_id: &str, value: Value) {
        let is_active = self
            .active
            .as_ref()
            .map(|active| active.task_id == task_id)
            .unwrap_or(false);
        if !is_active {
            return;
        }
        let Some(kind) = value.get("type").and_then(|v| v.as_str()) else {
            return;
        };
        match kind {
            "response" => {
                let id = value.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let success = value
                    .get("success")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if id == "geese-state" && success {
                    if let Some(file) =
                        value.pointer("/data/sessionFile").and_then(|v| v.as_str())
                    {
                        let updated = self.update_task(task_id, |task| {
                            task.session_file = Some(file.to_string());
                        });
                        if let Some(task) = updated {
                            self.emit_task(task);
                        }
                    }
                }
            }
            "message_update" => {
                let event_type = value
                    .pointer("/assistantMessageEvent/type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let delta = value
                    .pointer("/assistantMessageEvent/delta")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if event_type == "text_delta" && !delta.is_empty() {
                    self.broadcast(&ServerEvent::ChatDelta {
                        task_id: task_id.to_string(),
                        delta: delta.to_string(),
                    });
                }
            }
            "message_end" => {
                let Some(message) = value.get("message") else {
                    return;
                };
                let role = message
                    .get("role")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if role == "assistant" {
                    let text = collect_content_text(message.get("content"));
                    let error = message
                        .get("errorMessage")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let updated = self.update_task(task_id, |task| {
                        if !text.trim().is_empty() {
                            task.push_message("assistant", text.trim(), None);
                        } else if !error.is_empty() {
                            task.push_message("system", format!("Pi 错误：{error}"), None);
                        }
                    });
                    if let Some(task) = updated {
                        self.emit_task(task);
                    }
                }
            }
            "tool_execution_start" => {
                let tool = value
                    .get("toolName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let summary = summarize_tool_args(value.get("args"));
                let updated = self.update_task(task_id, |task| {
                    task.push_message("tool", summary, Some(tool));
                });
                if let Some(task) = updated {
                    self.emit_task(task);
                }
            }
            "tool_execution_end" => {
                let is_error = value
                    .get("isError")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if is_error {
                    let tool = value
                        .get("toolName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let text = value
                        .pointer("/result/content")
                        .map(|content| collect_content_text(Some(content)))
                        .unwrap_or_default();
                    let snippet = truncate_chars(text.trim(), 300);
                    let updated = self.update_task(task_id, |task| {
                        task.push_message(
                            "system",
                            format!("工具 {tool} 执行失败：{snippet}"),
                            None,
                        );
                    });
                    if let Some(task) = updated {
                        self.emit_task(task);
                    }
                }
            }
            "extension_ui_request" => {
                let method = value.get("method").and_then(|v| v.as_str()).unwrap_or("");
                if method != "confirm" {
                    return;
                }
                let request_id = value
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if request_id.is_empty() {
                    return;
                }
                let title = value
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("需要确认")
                    .to_string();
                let message = value
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let pending = PendingConfirm {
                    request_id: request_id.clone(),
                    title: title.clone(),
                    message: message.clone(),
                };
                if let Some(active) = self.active.as_mut() {
                    active.stage = Stage::WaitingConfirm;
                }
                let updated = self.update_task(task_id, |task| {
                    task.state = TaskState::WaitingConfirm;
                    task.pending_confirm = Some(pending);
                });
                if let Some(task) = updated {
                    self.emit_task(task);
                }
                self.broadcast(&ServerEvent::ConfirmRequest {
                    task_id: task_id.to_string(),
                    request_id,
                    title,
                    message,
                });
            }
            "agent_end" => self.handle_agent_end(task_id),
            "extension_error" => {
                let event = value.get("event").and_then(|v| v.as_str()).unwrap_or("");
                let error = value.get("error").and_then(|v| v.as_str()).unwrap_or("");
                let updated = self.update_task(task_id, |task| {
                    task.push_message("system", format!("扩展错误（{event}）：{error}"), None);
                });
                if let Some(task) = updated {
                    self.emit_task(task);
                }
            }
            _ => {}
        }
    }

    fn handle_agent_end(&mut self, task_id: &str) {
        let should_verify = self
            .active
            .as_ref()
            .map(|active| active.task_id == task_id && active.stage != Stage::Verifying)
            .unwrap_or(false);
        if !should_verify {
            return;
        }
        if let Some(active) = self.active.as_mut() {
            active.stage = Stage::Verifying;
        }
        let updated = self.update_task(task_id, |task| {
            task.state = TaskState::Verifying;
            task.pending_confirm = None;
        });
        if let Some(task) = updated {
            self.emit_task(task);
        }
        let Some(worktree) = self.active.as_ref().map(|active| active.worktree.clone()) else {
            return;
        };
        let config = self.config.clone();
        let tx = self.input_tx.clone();
        let id = task_id.to_string();
        thread::spawn(move || {
            let result = verify::verify_task(&worktree, &config);
            let _ = tx.send(CoreInput::VerifyDone {
                task_id: id,
                result,
            });
        });
    }

    fn handle_verify_done(&mut self, task_id: &str, result: Verification) {
        let active_ok = self
            .active
            .as_ref()
            .map(|active| active.task_id == task_id && active.stage == Stage::Verifying)
            .unwrap_or(false);
        if !active_ok {
            return;
        }
        if result.validate_ok && result.preview_ok {
            let task = self.task_snapshot(task_id);
            // Pi 可能只改文件没提交；验证通过后由 daemon 把 worktree 里的改动提交到隔离分支，
            // 保证 diff / 合并拿到的是完整结果（Pi 已自行提交时这里是 no-op）。
            if let Some(worktree) = self.active.as_ref().map(|active| active.worktree.clone()) {
                let title = task
                    .as_ref()
                    .map(|task| task.title.clone())
                    .unwrap_or_else(|| task_id.to_string());
                if let Err(error) = git::commit_worktree_changes(
                    &worktree,
                    &format!("geese task {task_id}: {title}"),
                ) {
                    log::warn!("提交 worktree 改动失败：{error}");
                }
            }
            let (files, diff) = match task
                .as_ref()
                .and_then(|task| Some((task.base_head.clone()?, task.branch.clone()?)))
            {
                Some((base, branch)) => git::diff_branch(&self.root, &base, &branch)
                    .unwrap_or_else(|error| {
                        log::warn!("计算 diff 失败：{error}");
                        (Vec::new(), String::new())
                    }),
                None => (Vec::new(), String::new()),
            };
            if let Some(active) = self.active.as_mut() {
                active.stage = Stage::Review;
            }
            let updated = self.update_task(task_id, |task| {
                task.state = TaskState::PendingReview;
                task.verification = Some(result);
                task.error = None;
                task.pending_confirm = None;
                task.changed_files = files;
                task.diff = Some(diff);
            });
            if let Some(task) = updated {
                self.emit_task(task);
            }
            return;
        }

        let attempts = self
            .task_snapshot(task_id)
            .map(|task| task.verify_attempts)
            .unwrap_or(0);
        if attempts < self.config.max_repair_rounds {
            let next = attempts + 1;
            let message = result.message.clone();
            let updated = self.update_task(task_id, |task| {
                task.verify_attempts = next;
                task.state = TaskState::Running;
                task.pending_confirm = None;
                task.verification = Some(result);
                task.push_message(
                    "system",
                    format!("自动验证未通过（第 {next} 次），已让 Pi 自行修复：\n{message}"),
                    None,
                );
            });
            if let Some(active) = self.active.as_mut() {
                active.stage = Stage::Running;
            }
            if let Some(task) = updated {
                self.emit_task(task);
            }
            let repair_prompt = format!("自动验证未通过（{message}）。请修复后重新完成。");
            if let Err(error) = self.send_pi(|process| process.send_prompt(&repair_prompt)) {
                self.fail_active(task_id, format!("发送修复提示给 Pi 失败：{error}"));
            }
        } else {
            let message = format!("自动验证未通过（已尝试修复 {attempts} 轮）：{}", result.message);
            let updated = self.update_task(task_id, |task| {
                task.state = TaskState::Failed;
                task.error = Some(message);
                task.verification = Some(result);
                task.pending_confirm = None;
                task.pi_pid = None;
            });
            self.stop_active();
            if let Some(task) = updated {
                self.emit_task(task);
            }
            self.notice(format!("任务 {task_id} 验证未通过，已失败"));
            self.pump();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        for (_, mut child) in self.previews.drain() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn collect_content_text(content: Option<&Value>) -> String {
    let Some(items) = content.and_then(|value| value.as_array()) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for item in items {
        if item.get("type").and_then(|v| v.as_str()) == Some("text") {
            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(text.to_string());
            }
        }
    }
    parts.join("\n")
}

fn summarize_tool_args(args: Option<&Value>) -> String {
    let Some(args) = args else {
        return String::new();
    };
    if let Some(command) = args.get("command").and_then(|v| v.as_str()) {
        return truncate_chars(command, 300);
    }
    if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
        return path.to_string();
    }
    truncate_chars(&args.to_string(), 200)
}

fn truncate_chars(text: &str, limit: usize) -> String {
    let mut out: String = text.chars().take(limit).collect();
    if text.chars().count() > limit {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{load_tasks, save_task};
    use std::fs;
    use std::time::{Duration, Instant};

    const FAKE_PI: &str = r#"
import readline from "node:readline";
import fs from "node:fs";
import path from "node:path";

const argv = process.argv.slice(2);
let sessionDir = ".";
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === "--session-dir" && argv[i + 1]) sessionDir = argv[i + 1];
}
const sessionFile = path.join(sessionDir, "session.jsonl");
fs.mkdirSync(sessionDir, { recursive: true });
if (!fs.existsSync(sessionFile)) fs.writeFileSync(sessionFile, "");

let confirmSeq = 0;
const pending = new Map();
const rl = readline.createInterface({ input: process.stdin });
const send = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");

rl.on("line", (line) => {
  let msg;
  try { msg = JSON.parse(line); } catch { return; }
  if (msg.type === "get_state") {
    send({ type: "response", id: msg.id, command: "get_state", success: true, data: { sessionFile } });
    return;
  }
  if (msg.type === "extension_ui_response") {
    const resolve = pending.get(msg.id);
    if (resolve) { pending.delete(msg.id); resolve(!!msg.confirmed); }
    return;
  }
  if (msg.type === "prompt") handlePrompt(String(msg.message ?? ""));
});

async function handlePrompt(message) {
  send({ type: "agent_start" });
  send({ type: "message_update", assistantMessageEvent: { type: "text_delta", delta: "处理中 " } });
  const scenePath = path.join(process.cwd(), "assets", "scenes", "default.scene.json");
  const breakMarker = path.join(process.cwd(), ".fake-break");

  if (message.includes("[break-forever]")) fs.writeFileSync(breakMarker, "1");
  if (message.includes("[fix]")) fs.rmSync(breakMarker, { force: true });

  if (message.includes("[confirm]")) {
    const id = "c" + (++confirmSeq);
    const allowed = await new Promise((resolve) => {
      pending.set(id, resolve);
      send({ type: "extension_ui_request", id, method: "confirm",
        title: "需要确认（R3）：删除文件", message: "rm assets/old.txt" });
    });
    if (!allowed) {
      send({ type: "message_end", message: { role: "assistant", content: [{ type: "text", text: "已按要求取消" }] } });
      send({ type: "agent_end", messages: [] });
      return;
    }
  }

  send({ type: "tool_execution_start", toolCallId: "t1", toolName: "edit",
    args: { path: "assets/scenes/default.scene.json" } });
  const isRepair = message.includes("自动验证未通过");
  const breakIt = (message.includes("[break]") && !isRepair) || fs.existsSync(breakMarker);
  if (breakIt) {
    fs.writeFileSync(scenePath, JSON.stringify({
      version: "1.0", name: "demo",
      objects: [{ object_type: "bogus", position: [0, 1] }],
    }));
  } else {
    fs.writeFileSync(scenePath, JSON.stringify({
      version: "1.0", name: "changed-by-pi",
      objects: [{ object_type: "plane", position: [0, -1, 0] }],
    }, null, 2));
  }
  send({ type: "tool_execution_end", toolCallId: "t1", toolName: "edit", isError: false,
    result: { content: [{ type: "text", text: "ok" }] } });
  send({ type: "message_end", message: { role: "assistant", content: [{ type: "text", text: "已完成" }] } });
  send({ type: "agent_end", messages: [] });
}
"#;

    fn tmp(tag: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("geese-engine-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_fake_pi(tag: &str) -> PathBuf {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("fake-pi-{tag}.mjs"));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, FAKE_PI).unwrap();
        path
    }

    fn setup_project(tag: &str) -> PathBuf {
        let root = tmp(tag);
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(root.join("assets/scenes")).unwrap();
        fs::create_dir_all(root.join("assets/materials")).unwrap();
        fs::write(
            root.join("config/project.toml"),
            "[project]\nname = \"demo\"\nscene = \"assets/scenes/default.scene.json\"\n",
        )
        .unwrap();
        fs::write(
            root.join("assets/scenes/default.scene.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "version": "1.0",
                "name": "demo",
                "objects": [{ "object_type": "plane", "position": [0.0, -1.0, 0.0] }]
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            root.join("assets/materials/default.material.json"),
            r#"{"name":"default","base_color":[1,1,1,1],"alpha":{"mode":"Opaque"}}"#,
        )
        .unwrap();
        fs::write(root.join(".gitignore"), ".geese/\n").unwrap();
        git::init_repo(&root).unwrap();
        root
    }

    fn test_config(tag: &str) -> DaemonConfig {
        DaemonConfig {
            pi_program: PathBuf::from("node"),
            pi_prefix_args: vec![write_fake_pi(tag).display().to_string()],
            preview: super::super::PreviewMode::Command {
                program: PathBuf::from("node"),
                args: vec!["-e".to_string(), "setTimeout(()=>{}, 5000)".to_string()],
            },
            preview_wait: Duration::from_millis(200),
            max_repair_rounds: 1,
            geese_bin: None,
        }
    }

    fn node_available() -> bool {
        std::process::Command::new("node")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    fn wait_task(
        root: &Path,
        pred: impl Fn(&TaskRecord) -> bool,
        timeout: Duration,
    ) -> TaskRecord {
        let deadline = Instant::now() + timeout;
        loop {
            let tasks = load_tasks(root);
            if let Some(task) = tasks.iter().find(|task| pred(task)) {
                return task.clone();
            }
            if Instant::now() >= deadline {
                panic!(
                    "等待任务状态超时，当前任务：{:?}",
                    tasks
                        .iter()
                        .map(|task| (task.id.clone(), task.state, task.error.clone()))
                        .collect::<Vec<_>>()
                );
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn spawn_engine(root: &Path, config: DaemonConfig) -> (mpsc::Sender<CoreInput>, thread::JoinHandle<()>) {
        let (tx, rx) = mpsc::channel();
        let engine = Engine::new(root.to_path_buf(), config, tx.clone());
        let handle = thread::spawn(move || engine.run(rx));
        (tx, handle)
    }

    #[test]
    fn daemon_git_pi_flow_happy_path_and_merge() {
        if !node_available() {
            eprintln!("跳过：没有 node");
            return;
        }
        let tag = "happy";
        let root = setup_project(tag);
        let config = test_config(tag);
        let base_branch = git::current_branch(&root).unwrap();
        let (tx, handle) = spawn_engine(&root, config);

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::CreateTask {
                message: "改场景".to_string(),
            },
        })
        .unwrap();
        let queued_or_running = wait_task(
            &root,
            |t| matches!(t.state, TaskState::Queued | TaskState::Running | TaskState::PendingReview),
            Duration::from_secs(10),
        );
        let id = queued_or_running.id.clone();
        let task = wait_task(
            &root,
            |t| t.id == id && t.state == TaskState::PendingReview,
            Duration::from_secs(20),
        );

        assert_eq!(task.branch, Some(format!("geese/{id}")));
        assert_eq!(task.base_branch, Some(base_branch));
        assert!(task.worktree.is_some());
        let worktree = root.join(task.worktree.as_ref().unwrap());
        assert!(worktree.is_dir());
        assert!(task.session_file.is_some(), "要拿到 pi 会话文件");
        assert!(task
            .changed_files
            .contains(&"assets/scenes/default.scene.json".to_string()));
        assert!(task.diff.as_deref().unwrap_or("").contains("changed-by-pi"));
        assert!(task.messages.iter().any(|m| m.role == "assistant" && m.text == "已完成"));
        assert!(task.messages.iter().any(|m| m.tool.as_deref() == Some("edit")));
        let verification = task.verification.clone().expect("应有自验结果");
        assert!(verification.validate_ok && verification.preview_ok, "{}", verification.message);
        let main_scene = fs::read_to_string(root.join("assets/scenes/default.scene.json")).unwrap();
        assert!(main_scene.contains("\"demo\""), "主工作区不能被后台任务改动");

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::MergeTask { task_id: id.clone() },
        })
        .unwrap();
        let merged = wait_task(
            &root,
            |t| t.id == id && t.state == TaskState::Merged,
            Duration::from_secs(10),
        );
        assert_eq!(merged.state, TaskState::Merged);
        let main_scene = fs::read_to_string(root.join("assets/scenes/default.scene.json")).unwrap();
        assert!(main_scene.contains("changed-by-pi"), "合并后主工作区应拿到改动");
        assert!(!worktree.exists(), "合并后 worktree 应删除");

        drop(tx);
        drop(handle);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn confirm_then_repair_loop_reaches_pending_review() {
        if !node_available() {
            eprintln!("跳过：没有 node");
            return;
        }
        let tag = "confirm";
        let root = setup_project(tag);
        let config = test_config(tag);
        let (tx, handle) = spawn_engine(&root, config);

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::CreateTask {
                message: "改场景 [confirm] [break]".to_string(),
            },
        })
        .unwrap();
        let waiting = wait_task(
            &root,
            |t| t.state == TaskState::WaitingConfirm,
            Duration::from_secs(15),
        );
        let id = waiting.id.clone();
        let pending = waiting.pending_confirm.clone().expect("应有待确认操作");
        assert!(pending.title.contains("需要确认"), "{}", pending.title);
        assert!(pending.message.contains("rm "), "{}", pending.message);

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::ConfirmDecision {
                request_id: pending.request_id.clone(),
                allow: true,
            },
        })
        .unwrap();
        let task = wait_task(
            &root,
            |t| t.id == id && t.state == TaskState::PendingReview,
            Duration::from_secs(20),
        );
        assert_eq!(task.verify_attempts, 1, "首次校验失败后应自动修复一次");
        assert!(task
            .messages
            .iter()
            .any(|m| m.role == "system" && m.text.contains("自动验证未通过（第 1 次）")));
        let verification = task.verification.clone().unwrap();
        assert!(verification.validate_ok && verification.preview_ok, "{}", verification.message);

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::DiscardTask { task_id: id.clone() },
        })
        .unwrap();
        wait_task(
            &root,
            |t| t.id == id && t.state == TaskState::Discarded,
            Duration::from_secs(10),
        );
        drop(tx);
        drop(handle);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn verify_failure_then_continue_with_fix_resumes_task() {
        if !node_available() {
            eprintln!("跳过：没有 node");
            return;
        }
        let tag = "continue";
        let root = setup_project(tag);
        let config = test_config(tag);
        let (tx, handle) = spawn_engine(&root, config);

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::CreateTask {
                message: "改场景 [break-forever]".to_string(),
            },
        })
        .unwrap();
        let failed = wait_task(
            &root,
            |t| t.state == TaskState::Failed,
            Duration::from_secs(20),
        );
        let id = failed.id.clone();
        assert!(failed.error.as_deref().unwrap_or("").contains("自动验证未通过"), "{:?}", failed.error);
        assert_eq!(failed.verify_attempts, 1);
        assert!(failed.worktree.is_some(), "失败任务应保留 worktree 以便继续");

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::ContinueTask {
                task_id: id.clone(),
                message: "请修好 [fix]".to_string(),
            },
        })
        .unwrap();
        let task = wait_task(
            &root,
            |t| t.id == id && t.state == TaskState::PendingReview,
            Duration::from_secs(20),
        );
        assert!(task
            .messages
            .iter()
            .any(|m| m.role == "user" && m.text.contains("请修好")));
        assert!(task.verification.clone().unwrap().validate_ok);

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::DiscardTask { task_id: id.clone() },
        })
        .unwrap();
        wait_task(
            &root,
            |t| t.id == id && t.state == TaskState::Discarded,
            Duration::from_secs(10),
        );
        drop(tx);
        drop(handle);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn restart_recovery_marks_running_interrupted_and_keeps_queue() {
        let tag = "recover";
        let root = setup_project(tag);
        let config = test_config(tag);
        let (tx, _rx) = mpsc::channel();
        let make = |id: &str, state: TaskState, at: u64| TaskRecord {
            id: id.to_string(),
            title: id.to_string(),
            prompt: id.to_string(),
            state,
            branch: None,
            base_branch: None,
            base_head: None,
            worktree: None,
            session_file: None,
            pi_pid: Some(999_999),
            preview_pid: None,
            changed_files: vec![],
            diff: None,
            verification: None,
            error: None,
            pending_confirm: None,
            messages: vec![],
            verify_attempts: 0,
            created_at: at,
            updated_at: at,
        };
        save_task(&root, &make("t-run", TaskState::Running, 1)).unwrap();
        save_task(&root, &make("t-queued", TaskState::Queued, 2)).unwrap();
        save_task(&root, &make("t-review", TaskState::PendingReview, 3)).unwrap();

        let engine = Engine::new(root.clone(), config, tx);
        let state_of = |id: &str| {
            engine
                .tasks
                .iter()
                .find(|task| task.id == id)
                .map(|task| (task.state, task.error.clone(), task.pi_pid))
                .unwrap()
        };
        let (running_state, running_error, running_pid) = state_of("t-run");
        assert_eq!(running_state, TaskState::Failed);
        assert!(running_error.unwrap_or_default().contains("中断"));
        assert_eq!(running_pid, None);
        assert_eq!(state_of("t-queued").0, TaskState::Queued);
        assert_eq!(engine.queue.len(), 1);
        assert_eq!(state_of("t-review").0, TaskState::PendingReview);
        fs::remove_dir_all(&root).ok();
    }
    #[test]
    fn denied_confirm_blocks_edit_and_reaches_pending_review() {
        if !node_available() {
            eprintln!("跳过：没有 node");
            return;
        }
        let tag = "deny";
        let root = setup_project(tag);
        let config = test_config(tag);
        let (tx, handle) = spawn_engine(&root, config);

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::CreateTask {
                message: "改场景 [confirm]".to_string(),
            },
        })
        .unwrap();
        let waiting = wait_task(
            &root,
            |t| t.state == TaskState::WaitingConfirm,
            Duration::from_secs(15),
        );
        let id = waiting.id.clone();
        let request_id = waiting.pending_confirm.clone().unwrap().request_id;
        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::ConfirmDecision {
                request_id,
                allow: false,
            },
        })
        .unwrap();
        let task = wait_task(
            &root,
            |t| t.id == id && t.state == TaskState::PendingReview,
            Duration::from_secs(15),
        );
        assert!(task
            .messages
            .iter()
            .any(|m| m.role == "assistant" && m.text.contains("取消")));
        assert!(task
            .changed_files
            .is_empty(), "被拒绝的编辑不应产生改动：{:?}", task.changed_files);
        let main_scene =
            fs::read_to_string(root.join("assets/scenes/default.scene.json")).unwrap();
        assert!(main_scene.contains("\"demo\""));

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::DiscardTask { task_id: id.clone() },
        })
        .unwrap();
        wait_task(
            &root,
            |t| t.id == id && t.state == TaskState::Discarded,
            Duration::from_secs(10),
        );
        drop(tx);
        drop(handle);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn preview_task_opens_isolated_window_and_cleans_up() {
        if !node_available() {
            eprintln!("跳过：没有 node");
            return;
        }
        let tag = "preview";
        let root = setup_project(tag);
        let config = test_config(tag);
        let (tx, handle) = spawn_engine(&root, config);
        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::CreateTask {
                message: "改场景".to_string(),
            },
        })
        .unwrap();
        let review = wait_task(
            &root,
            |t| t.state == TaskState::PendingReview,
            Duration::from_secs(20),
        );
        let id = review.id.clone();
        assert_eq!(review.preview_pid, None);

        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::PreviewTask { task_id: id.clone() },
        })
        .unwrap();
        let task = wait_task(
            &root,
            |t| t.id == id && t.preview_pid.is_some(),
            Duration::from_secs(10),
        );
        let pid = task.preview_pid.unwrap();
        assert!(crate::dev::is_alive(pid), "预览进程应存活（pid {pid}）");

        // 重复请求复用存活窗口，不叠第二个进程。
        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::PreviewTask { task_id: id.clone() },
        })
        .unwrap();
        thread::sleep(Duration::from_millis(250));
        let again = wait_task(&root, |t| t.id == id, Duration::from_secs(5));
        assert_eq!(again.preview_pid, Some(pid));

        // 丢弃任务：预览窗口应被结束、preview_pid 清空。
        tx.send(CoreInput::Request {
            conn_id: 0,
            request: ClientRequest::DiscardTask { task_id: id.clone() },
        })
        .unwrap();
        let discarded = wait_task(
            &root,
            |t| t.id == id && t.state == TaskState::Discarded,
            Duration::from_secs(10),
        );
        assert_eq!(discarded.preview_pid, None);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && crate::dev::is_alive(pid) {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(!crate::dev::is_alive(pid), "丢弃任务后预览进程应退出");

        drop(tx);
        drop(handle);
        fs::remove_dir_all(&root).ok();
    }

}
