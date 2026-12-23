//! 系统通知：只在编辑器窗口不在前台时由面板调用。
//!
//! 不引入平台 crate：Windows 用 PowerShell + `System.Windows.Forms.NotifyIcon` 气泡通知，
//! macOS 用 `osascript display notification`，其它 Unix 用 `notify-send`。通知失败静默忽略
//! （没有可用的通知机制不应影响编辑器）。在后台线程里启动，不阻塞界面。

fn clip(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

#[cfg(target_os = "windows")]
pub fn send(title: &str, body: &str) {
    use std::os::windows::process::CommandExt;
    let title = clip(title, 80).replace('\'', "''").replace(['\r', '\n'], " ");
    let body = clip(body, 240).replace('\'', "''").replace(['\r', '\n'], " ");
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms; \
Add-Type -AssemblyName System.Drawing; \
$n = New-Object System.Windows.Forms.NotifyIcon; \
$n.Icon = [System.Drawing.SystemIcons]::Information; \
$n.BalloonTipTitle = '{title}'; \
$n.BalloonTipText = '{body}'; \
$n.Visible = $true; \
$n.ShowBalloonTip(5000); \
Start-Sleep -Milliseconds 6000; \
$n.Dispose()"
    );
    std::thread::spawn(move || {
        let mut command = std::process::Command::new("powershell");
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                script.as_str(),
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // CREATE_NO_WINDOW：不要在通知时闪一个控制台窗口。
        command.creation_flags(0x0800_0000);
        if let Ok(mut child) = command.spawn() {
            let _ = child.wait();
        }
    });
}

#[cfg(target_os = "macos")]
pub fn send(title: &str, body: &str) {
    let title = clip(title, 80)
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], " ");
    let body = clip(body, 240)
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], " ");
    let script = format!("display notification \"{body}\" with title \"{title}\"");
    std::thread::spawn(move || {
        let _ = std::process::Command::new("osascript")
            .args(["-e", script.as_str()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn send(title: &str, body: &str) {
    let title = clip(title, 80).replace(['\r', '\n'], " ");
    let body = clip(body, 240).replace(['\r', '\n'], " ");
    std::thread::spawn(move || {
        let _ = std::process::Command::new("notify-send")
            .args(["-a", "geese", title.as_str(), body.as_str()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
}
