//! daemon 客户端：发现/拉起 `geese daemon`，做 token 握手，收发 JSONL 事件。
//!
//! 读线程在后台把 daemon 事件推进 mpsc 通道，egui 每帧调 `poll` 取走，不阻塞画面。

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use agent_protocol::{decode_line, encode_line, ClientRequest, DaemonInfo, ServerEvent};

/// 读取线程交给 UI 的消息。
pub enum ClientEvent {
    Event(ServerEvent),
    Closed(String),
}

/// 与 daemon 的一条连接。
pub struct DaemonClient {
    workdir: PathBuf,
    writer: Option<Arc<Mutex<TcpStream>>>,
    rx: Option<Receiver<ClientEvent>>,
    tried: bool,
}

impl DaemonClient {
    pub fn new(workdir: PathBuf) -> Self {
        Self {
            workdir,
            writer: None,
            rx: None,
            tried: false,
        }
    }

    /// 是否已经连上 daemon。
    pub fn is_connected(&self) -> bool {
        self.writer.is_some()
    }

    /// 是否已经尝试过首次连接（避免每帧重试拉起 daemon）。
    pub fn has_tried(&self) -> bool {
        self.tried
    }

    /// 首次打开面板时调用：不在线就拉起 daemon 并连接；失败后停止自动重试。
    pub fn ensure_started(&mut self) -> Result<(), String> {
        if self.writer.is_some() {
            return Ok(());
        }
        if self.tried {
            return Err("尚未连接 daemon".to_string());
        }
        self.tried = true;
        self.connect_internal()
    }

    /// 手动重连（比如 daemon 被重启后）。
    pub fn reconnect(&mut self) -> Result<(), String> {
        self.writer = None;
        self.rx = None;
        self.tried = true;
        self.connect_internal()
    }

    /// 发送一条请求。
    pub fn send(&mut self, request: &ClientRequest) -> Result<(), String> {
        let Some(writer) = &self.writer else {
            return Err("尚未连接 daemon".to_string());
        };
        let line = encode_line(request)?;
        let result = match writer.lock() {
            Ok(mut stream) => stream
                .write_all(line.as_bytes())
                .and_then(|()| stream.flush())
                .map_err(|e| format!("发送给 daemon 失败：{e}")),
            Err(_) => Err("daemon 连接锁失败".to_string()),
        };
        if result.is_err() {
            self.writer = None;
            self.rx = None;
        }
        result
    }

    /// 取走目前已到达的事件（非阻塞）。
    pub fn poll(&mut self) -> Vec<ClientEvent> {
        let mut events = Vec::new();
        let mut closed = false;
        if let Some(rx) = &self.rx {
            loop {
                match rx.try_recv() {
                    Ok(event) => {
                        if matches!(event, ClientEvent::Closed(_)) {
                            closed = true;
                        }
                        events.push(event);
                    }
                    Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                }
            }
        }
        if closed {
            self.writer = None;
            self.rx = None;
        }
        events
    }

    fn connect_internal(&mut self) -> Result<(), String> {
        // 先尝试连现有 daemon；连不上或没有记录就拉起一个新 daemon。
        if let Some(info) = read_daemon_info(&self.workdir) {
            if let Ok(stream) = TcpStream::connect(("127.0.0.1", info.port)) {
                return self.finish_handshake(info, stream);
            }
        }
        spawn_daemon_start(&self.workdir)?;

        let deadline = Instant::now() + Duration::from_secs(8);
        let mut last_error: String;
        loop {
            if let Some(info) = read_daemon_info(&self.workdir) {
                match TcpStream::connect(("127.0.0.1", info.port)) {
                    Ok(stream) => return self.finish_handshake(info, stream),
                    Err(error) => {
                        last_error = format!("连接 daemon 127.0.0.1:{} 失败：{error}", info.port)
                    }
                }
            } else {
                last_error = format!(
                    "还没有发现 {}",
                    self.workdir.join(".geese/daemon.json").display()
                );
            }
            if Instant::now() >= deadline {
                return Err(last_error);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn finish_handshake(&mut self, info: DaemonInfo, stream: TcpStream) -> Result<(), String> {
        let _ = stream.set_nodelay(true);
        let read_stream = stream
            .try_clone()
            .map_err(|e| format!("复制 daemon 连接失败：{e}"))?;
        let writer = Arc::new(Mutex::new(stream));

        let hello = encode_line(&ClientRequest::Hello {
            token: info.token.clone(),
        })?;
        {
            let mut stream = writer
                .lock()
                .map_err(|_| "daemon 连接锁失败".to_string())?;
            stream
                .write_all(hello.as_bytes())
                .and_then(|()| stream.flush())
                .map_err(|e| format!("发送握手失败：{e}"))?;
        }

        let mut reader = BufReader::new(read_stream);
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|e| format!("读取 daemon 握手响应失败：{e}"))?;
        if read == 0 {
            return Err("daemon 在握手时关闭了连接".to_string());
        }
        match decode_line::<ServerEvent>(&line)? {
            Some(ServerEvent::HelloOk { .. }) => {}
            Some(ServerEvent::Error { message }) => {
                return Err(format!("daemon 拒绝连接：{message}"));
            }
            _ => return Err("daemon 握手响应异常".to_string()),
        }

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        let _ = tx.send(ClientEvent::Closed("daemon 连接已断开".to_string()));
                        break;
                    }
                    Ok(_) => match decode_line::<ServerEvent>(&line) {
                        Ok(Some(event)) => {
                            if tx.send(ClientEvent::Event(event)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            let _ = tx.send(ClientEvent::Closed(format!("协议错误：{error}")));
                            break;
                        }
                    },
                    Err(error) => {
                        let _ =
                            tx.send(ClientEvent::Closed(format!("读取 daemon 事件失败：{error}")));
                        break;
                    }
                }
            }
        });

        self.writer = Some(writer);
        self.rx = Some(rx);
        Ok(())
    }
}

fn read_daemon_info(workdir: &Path) -> Option<DaemonInfo> {
    let path = workdir.join(".geese").join("daemon.json");
    let text = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str::<DaemonInfo>(&text).ok()
}

/// 找到 `geese` CLI：`$GEESE_CLI_BIN` → 自身目录 → 仓库内 `tools/cli/target/{debug,release}`。
fn find_geese_cli(workdir: &Path) -> Option<PathBuf> {
    let file_name = format!("geese{}", std::env::consts::EXE_SUFFIX);
    if let Some(path) = std::env::var_os("GEESE_CLI_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(&file_name));
            let mut current = Some(dir);
            while let Some(path) = current {
                if path.join("tools/edit").is_dir() {
                    candidates.push(path.join("tools/cli/target/debug").join(&file_name));
                    candidates.push(path.join("tools/cli/target/release").join(&file_name));
                    break;
                }
                current = path.parent();
            }
        }
    }
    let mut current = Some(workdir);
    while let Some(path) = current {
        if path.join("tools/edit").is_dir() {
            candidates.push(path.join("tools/cli/target/debug").join(&file_name));
            candidates.push(path.join("tools/cli/target/release").join(&file_name));
            break;
        }
        current = path.parent();
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn spawn_daemon_start(workdir: &Path) -> Result<(), String> {
    let cli = find_geese_cli(workdir).ok_or_else(|| {
        "找不到 geese CLI：先在 tools/cli 目录执行 cargo build（或设置 GEESE_CLI_BIN）".to_string()
    })?;
    let output = Command::new(&cli)
        .arg("daemon")
        .arg("start")
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("启动 {} daemon start 失败：{e}", cli.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let detail = if stderr.is_empty() { stdout } else { stderr };
    Err(format!("启动 daemon 失败：{detail}"))
}
