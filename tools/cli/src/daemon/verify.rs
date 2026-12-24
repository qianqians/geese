//! 完成门槛的自验：`geese validate` 校验 + 在隔离工作区里实际起预览窗口确认能跑起来。
//!
//! 预览窗口用 worktree 自己的目录作为工程根启动，和主工作区正在跑的调试窗口互不干扰。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use agent_protocol::Verification;

use crate::daemon::{DaemonConfig, PreviewMode};
use crate::{dev, project, validate};

/// 解析在 worktree 里起预览窗口要执行的程序与参数：调试开关覆盖优先，否则走 `geese run` 的规则。
pub fn preview_command(
    worktree: &Path,
    config: &DaemonConfig,
) -> Result<(PathBuf, Vec<String>), String> {
    match &config.preview {
        PreviewMode::Command { program, args } => Ok((program.clone(), args.clone())),
        PreviewMode::Auto => {
            let project_config = project::load(worktree)?;
            let launch = dev::plan(worktree, &project_config, false)?;
            Ok((launch.program, launch.args))
        }
    }
}

/// 对 worktree 做完整自验。
pub fn verify_task(worktree: &Path, config: &DaemonConfig) -> Verification {
    let report = validate::validate_project(worktree, None);
    if !report.ok {
        let mut lines = Vec::new();
        for issue in report
            .issues
            .iter()
            .filter(|issue| issue.level == "error")
            .take(12)
        {
            lines.push(format!("- {}: {}", issue.file, issue.message));
        }
        if report.issues.len() > 12 {
            lines.push(format!("- ……还有 {} 条", report.issues.len() - 12));
        }
        return Verification {
            validate_ok: false,
            preview_ok: false,
            message: format!("校验未通过：\n{}", lines.join("\n")),
        };
    }

    let preview = match preview_command(worktree, config) {
        Ok((program, args)) => check_preview(&program, &args, worktree, config.preview_wait),
        Err(error) => Err(error),
    };

    match preview {
        Ok(detail) => Verification {
            validate_ok: true,
            preview_ok: true,
            message: format!("校验通过，预览窗口启动正常（{detail}）"),
        },
        Err(error) => Verification {
            validate_ok: true,
            preview_ok: false,
            message: format!("校验通过，但预览未通过：{error}"),
        },
    }
}

fn append_output(sink: &Arc<Mutex<String>>, chunk: &str) {
    if let Ok(mut guard) = sink.lock() {
        guard.push_str(chunk);
        if guard.len() > 4000 {
            let start = guard.len() - 4000;
            let drained: String = guard[start..].to_string();
            *guard = drained;
        }
    }
}

/// 拉起预览进程并等待就绪：进程存活到等待阈值即成功，提前退出即失败。
///
/// 「就绪」按设计假设用「存活且无错误退出达阈值」判定，不给引擎加额外就绪信号。
pub fn check_preview(
    program: &Path,
    args: &[String],
    cwd: &Path,
    wait: Duration,
) -> Result<String, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("启动预览进程 {} 失败：{e}", program.display()))?;

    let output = Arc::new(Mutex::new(String::new()));
    if let Some(mut stdout) = child.stdout.take() {
        let sink = Arc::clone(&output);
        thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 {
                    break;
                }
                append_output(&sink, &String::from_utf8_lossy(&buf[..n]));
            }
        });
    }
    if let Some(mut stderr) = child.stderr.take() {
        let sink = Arc::clone(&output);
        thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(n) = stderr.read(&mut buf) {
                if n == 0 {
                    break;
                }
                append_output(&sink, &String::from_utf8_lossy(&buf[..n]));
            }
        });
    }

    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // 给读线程一点时间把最后输出收进来。
                thread::sleep(Duration::from_millis(30));
                let text = output.lock().map(|s| s.clone()).unwrap_or_default();
                let tail: String = text.trim().chars().rev().take(600).collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                return Err(format!("预览进程提前退出（{status}）：{tail}"));
            }
            Ok(None) => {}
            Err(error) => return Err(format!("等待预览进程失败：{error}")),
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    // 存活到阈值：判为就绪并结束这个临时预览进程。
    let _ = child.kill();
    let _ = child.wait();
    Ok(format!("存活 {}ms", wait.as_millis()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("geese-daemon-verify-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn long_running() -> (std::path::PathBuf, Vec<String>) {
        if cfg!(windows) {
            (
                std::path::PathBuf::from("cmd"),
                vec!["/c".into(), "ping -n 6 127.0.0.1 > nul".into()],
            )
        } else {
            (
                std::path::PathBuf::from("sh"),
                vec!["-c".into(), "sleep 5".into()],
            )
        }
    }

    fn early_exit() -> (std::path::PathBuf, Vec<String>) {
        if cfg!(windows) {
            (
                std::path::PathBuf::from("cmd"),
                vec!["/c".into(), "echo boom & exit /b 3".into()],
            )
        } else {
            (
                std::path::PathBuf::from("sh"),
                vec!["-c".into(), "echo boom; exit 3".into()],
            )
        }
    }

    #[test]
    fn preview_alive_past_threshold_is_ready() {
        let dir = tmp("ready");
        let (program, args) = long_running();
        let result = check_preview(&program, &args, &dir, Duration::from_millis(200));
        assert!(result.is_ok(), "{result:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preview_early_exit_is_failure_with_log_tail() {
        let dir = tmp("early");
        let (program, args) = early_exit();
        let error = check_preview(&program, &args, &dir, Duration::from_secs(2)).unwrap_err();
        assert!(error.contains("提前退出"), "{error}");
        assert!(error.contains("boom"), "要把日志摘要带回来：{error}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn verify_task_reports_validation_failure_before_preview() {
        let root = tmp("validate-fail");
        std::fs::create_dir_all(root.join("assets/scenes")).unwrap();
        std::fs::write(
            root.join("assets/scenes/default.scene.json"),
            r#"{"version":"1.0","name":"x","objects":[{"object_type":"bogus","position":[0,0,0]}]}"#,
        )
        .unwrap();
        let config = DaemonConfig {
            pi_program: "unused".into(),
            pi_prefix_args: vec![],
            preview: PreviewMode::Auto,
            preview_wait: Duration::from_millis(100),
            max_repair_rounds: 1,
            geese_bin: None,
        };
        let result = verify_task(&root, &config);
        assert!(!result.validate_ok);
        assert!(!result.preview_ok);
        assert!(result.message.contains("校验未通过"), "{}", result.message);
        assert!(result.message.contains("object_type"), "{}", result.message);
        std::fs::remove_dir_all(&root).ok();
    }
}
