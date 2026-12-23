//! `geese-agent --mode rpc` 子进程桥：负责启动、发 JSONL 命令、收事件。
//!
//! 事件解析（把 `message_update` / `extension_ui_request` 等翻译成任务状态）在 `engine.rs`，
//! 这里只做进程与管道。

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread;

use serde_json::{json, Value};

/// 一个正在运行的 Pi RPC 子进程。
pub struct PiProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    pub pid: u32,
}

impl PiProcess {
    /// 发一条 JSON 命令（一行 JSONL）。
    pub fn send(&mut self, value: &Value) -> Result<(), String> {
        let stdin = self.stdin.as_mut().ok_or_else(|| "Pi 子进程 stdin 已关闭".to_string())?;
        let mut line =
            serde_json::to_string(value).map_err(|e| format!("序列化 Pi 命令失败：{e}"))?;
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|e| format!("写入 Pi 子进程失败：{e}"))
    }

    /// 发送对话消息。
    pub fn send_prompt(&mut self, message: &str) -> Result<(), String> {
        self.send(&json!({"type": "prompt", "message": message}))
    }

    /// 回复扩展 UI 的 confirm 请求；`confirmed=false` 即拒绝。
    pub fn send_confirm_response(&mut self, id: &str, confirmed: bool) -> Result<(), String> {
        self.send(&json!({
            "type": "extension_ui_response",
            "id": id,
            "confirmed": confirmed,
        }))
    }

    /// 询问会话状态（用于拿到 `sessionFile`，续聊时用 `--session` 恢复）。
    pub fn send_get_state(&mut self, id: &str) -> Result<(), String> {
        self.send(&json!({"type": "get_state", "id": id}))
    }

    /// 结束子进程。
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for PiProcess {
    fn drop(&mut self) {
        // 丢弃句柄即结束子进程，避免 daemon 清理任务/退出后留下孤儿 Pi。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 启动 Pi RPC 子进程的参数。
pub struct PiSpawn<'a> {
    pub program: &'a Path,
    pub prefix_args: &'a [String],
    pub cwd: &'a Path,
    pub session_dir: &'a Path,
    pub session_file: Option<&'a Path>,
    pub geese_bin: Option<&'a Path>,
    /// 收到 stdout 的一行（已去掉行尾换行）。
    pub on_line: Box<dyn Fn(String) + Send + 'static>,
    /// 收到 stderr 的一行。
    pub on_stderr: Box<dyn Fn(String) + Send + 'static>,
}

/// 启动 `geese-agent --mode rpc`；`on_line` 在独立读线程里收到每条 stdout 事件。
pub fn spawn(spec: PiSpawn<'_>) -> Result<PiProcess, String> {
    std::fs::create_dir_all(spec.session_dir)
        .map_err(|e| format!("创建会话目录 {} 失败：{e}", spec.session_dir.display()))?;

    let mut command = Command::new(spec.program);
    command
        .args(spec.prefix_args)
        .arg("--mode")
        .arg("rpc")
        .arg("--session-dir")
        .arg(spec.session_dir);
    if let Some(session_file) = spec.session_file {
        command.arg("--session").arg(session_file);
    }
    command
        .current_dir(spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(geese_bin) = spec.geese_bin {
        command.env("GEESE_CLI_BIN", geese_bin);
        if let Some(exe_dir) = geese_bin.parent() {
            let mut paths: Vec<PathBuf> = vec![exe_dir.to_path_buf()];
            if let Some(existing) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(paths) {
                command.env("PATH", joined);
            }
        }
    }
    if std::env::var_os("npm_config_loglevel").is_none() {
        command.env("npm_config_loglevel", "error");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW：后台 daemon 拉起子进程时不要弹黑框。
        command.creation_flags(0x0800_0000);
    }

    let mut child = command
        .spawn()
        .map_err(|e| format!("启动 {} 失败：{e}", spec.program.display()))?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Pi 子进程没有 stdout".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Pi 子进程没有 stderr".to_string())?;

    let on_line = spec.on_line;
    thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(line) => on_line(line),
                Err(_) => break,
            }
        }
    });

    let on_stderr = spec.on_stderr;
    thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines() {
            match line {
                Ok(line) => on_stderr(line),
                Err(_) => break,
            }
        }
    });

    Ok(PiProcess { child, stdin, pid })
}
