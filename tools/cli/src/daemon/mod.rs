//! `geese daemon`：每个工程一个的本机常驻守护进程。
//!
//! - 把游戏工程的对话式开发任务排队、在隔离 git worktree 里交给 Pi（`geese-agent --mode rpc`）执行，
//!   经过校验 + 预览自验后交回面板确认；
//! - 通过 `<工程>/.geese/daemon.json`（pid / port / token）让编辑器面板发现并鉴权，本机 TCP JSONL 通信；
//! - 任务记录落在 `<工程>/.geese/tasks/<id>.json`，daemon 重启后仍可查历史、恢复排队/中断任务。

pub mod engine;
pub mod git;
pub mod pi;
pub mod verify;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use agent_protocol::{
    decode_line, encode_line, unix_now, ClientRequest, DaemonInfo, ServerEvent, TaskRecord,
    PROTOCOL_VERSION,
};

use crate::binaries::{self, Binary};
use crate::cli::DaemonAction;
use crate::{dev, project};

/// 工程内的运行数据目录。
pub const GEESE_DIR: &str = ".geese";
/// 守护进程的发现/鉴权文件（相对工程根）。
pub const DAEMON_FILE: &str = ".geese/daemon.json";
/// 任务记录目录（相对工程根）。
pub const TASKS_DIR: &str = ".geese/tasks";
/// 隔离 worktree 目录（相对工程根）。
pub const WORKSPACES_DIR: &str = ".geese/workspaces";
/// Pi 会话文件目录（相对工程根）。
pub const SESSIONS_DIR: &str = ".geese/sessions";

/// 预览自验的启动方式。
#[derive(Clone)]
pub enum PreviewMode {
    /// 按工程配置走 `geese run` 的启动规则（`geese_game` 或 Python 工程的 `cargo run`）。
    Auto,
    /// 直接启动给定程序（测试/调试用）。
    Command { program: PathBuf, args: Vec<String> },
}

/// daemon 的运行参数（测试可以直接构造，不必依赖环境变量）。
#[derive(Clone)]
pub struct DaemonConfig {
    /// Pi RPC 子进程的程序与其前置参数（默认 `geese-agent`，测试可换成 `node fake-pi.mjs`）。
    pub pi_program: PathBuf,
    pub pi_prefix_args: Vec<String>,
    pub preview: PreviewMode,
    /// 预览自验要存活多久才判「就绪」。
    pub preview_wait: Duration,
    /// 自验失败后自动回喂 Pi 修复的轮数上限。
    pub max_repair_rounds: u32,
    /// 传给 Pi 子进程 `GEESE_CLI_BIN` 的 geese CLI 路径。
    pub geese_bin: Option<PathBuf>,
}

impl DaemonConfig {
    /// 按环境与仓库布局推导默认配置。
    ///
    /// - `GEESE_DAEMON_PI_BIN`：覆盖 Pi 后端（`.js/.mjs/.cjs` 用 `node <脚本>` 启动，便于调试/测试）；
    /// - `GEESE_DAEMON_PREVIEW_WAIT_MS`：预览就绪阈值，缺省 3000ms；
    /// - `GEESE_DAEMON_MAX_REPAIR`：自动修复轮数上限，缺省 3。
    pub fn detect() -> Result<Self, String> {
        let (pi_program, pi_prefix_args) = match std::env::var_os("GEESE_DAEMON_PI_BIN") {
            Some(path) => {
                let path = PathBuf::from(path);
                let is_script = matches!(
                    path.extension().and_then(|ext| ext.to_str()),
                    Some("js" | "mjs" | "cjs")
                );
                if is_script {
                    (
                        PathBuf::from("node"),
                        vec![path.display().to_string()],
                    )
                } else {
                    (path, Vec::new())
                }
            }
            None => {
                let agent = binaries::resolve(Binary::Agent).map_err(|missing| missing.to_string())?;
                (agent, Vec::new())
            }
        };
        let preview_wait = std::env::var("GEESE_DAEMON_PREVIEW_WAIT_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_millis(3000));
        let max_repair_rounds = std::env::var("GEESE_DAEMON_MAX_REPAIR")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(3);
        let geese_bin = std::env::current_exe().ok().or_else(|| {
            std::env::var_os("GEESE_CLI_BIN").map(PathBuf::from)
        });
        Ok(DaemonConfig {
            pi_program,
            pi_prefix_args,
            preview: PreviewMode::Auto,
            preview_wait,
            max_repair_rounds,
            geese_bin,
        })
    }
}

/// 发现/鉴权文件路径。
pub fn info_path(root: &Path) -> PathBuf {
    root.join(DAEMON_FILE)
}

/// 读 `daemon.json`；缺失或损坏返回 `None`（损坏时打日志）。
pub fn read_info(root: &Path) -> Option<DaemonInfo> {
    let path = info_path(root);
    let text = fs::read_to_string(&path).ok()?;
    match serde_json::from_str::<DaemonInfo>(&text) {
        Ok(info) => Some(info),
        Err(error) => {
            log::warn!("{} 解析失败（{error}），忽略这条记录", path.display());
            None
        }
    }
}

/// 写 `daemon.json`。
pub fn write_info(root: &Path, info: &DaemonInfo) -> Result<(), String> {
    let dir = root.join(GEESE_DIR);
    fs::create_dir_all(&dir).map_err(|e| format!("创建 {} 失败：{e}", dir.display()))?;
    let mut text = serde_json::to_string_pretty(info)
        .map_err(|e| format!("序列化 daemon 记录失败：{e}"))?;
    text.push('\n');
    let path = info_path(root);
    fs::write(&path, text).map_err(|e| format!("写入 {} 失败：{e}", path.display()))
}

/// 任务记录路径。
pub fn task_path(root: &Path, id: &str) -> PathBuf {
    root.join(TASKS_DIR).join(format!("{id}.json"))
}

/// 落盘一个任务记录。
pub fn save_task(root: &Path, task: &TaskRecord) -> Result<(), String> {
    let dir = root.join(TASKS_DIR);
    fs::create_dir_all(&dir).map_err(|e| format!("创建 {} 失败：{e}", dir.display()))?;
    let mut text =
        serde_json::to_string_pretty(task).map_err(|e| format!("序列化任务记录失败：{e}"))?;
    text.push('\n');
    let path = task_path(root, &task.id);
    fs::write(&path, text).map_err(|e| format!("写入 {} 失败：{e}", path.display()))
}

/// 读取全部任务记录，按创建时间排序；坏文件跳过并打日志。
pub fn load_tasks(root: &Path) -> Vec<TaskRecord> {
    let dir = root.join(TASKS_DIR);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut tasks = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        match fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<TaskRecord>(&text).ok())
        {
            Some(task) => tasks.push(task),
            None => log::warn!("任务记录 {} 无法解析，已跳过", path.display()),
        }
    }
    tasks.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    tasks
}

static RAND_COUNTER: AtomicU64 = AtomicU64::new(1);

fn random_u64() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let counter = RAND_COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut x = nanos ^ (std::process::id() as u64).rotate_left(17) ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

/// 生成 daemon 鉴权 token。
pub fn generate_token() -> String {
    format!("{:016x}{:016x}", random_u64(), random_u64())
}

/// 生成任务 id（时间 + 随机后缀，保证本进程内连续创建也不重复）。
pub fn new_task_id() -> String {
    format!("t{}-{:06x}", unix_now(), random_u64() & 0x00ff_ffff)
}

/// `geese daemon <action>` 入口。
pub fn run(cwd: &Path, action: DaemonAction) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    match action {
        DaemonAction::Start => start(&root),
        DaemonAction::Stop => stop(&root),
        DaemonAction::Status => status(&root),
    }
}

fn status(root: &Path) -> Result<i32, String> {
    match read_info(root) {
        Some(info) if dev::is_alive(info.pid) => {
            println!(
                "daemon 运行中：pid {}，端口 {}（{}）",
                info.pid,
                info.port,
                root.display()
            );
        }
        Some(info) => {
            println!(
                "daemon 未运行（{} 里的记录 pid {} 已退出）",
                DAEMON_FILE, info.pid
            );
        }
        None => println!("daemon 未运行（{}）", root.display()),
    }
    Ok(0)
}

fn start(root: &Path) -> Result<i32, String> {
    if let Some(info) = read_info(root) {
        if dev::is_alive(info.pid) {
            println!(
                "daemon 已在运行：pid {}，端口 {}（{}）",
                info.pid,
                info.port,
                root.display()
            );
            return Ok(0);
        }
        let _ = fs::remove_file(info_path(root));
    }

    let exe = std::env::current_exe().map_err(|e| format!("取 geese 可执行文件路径失败：{e}"))?;
    let mut command = Command::new(&exe);
    command
        .arg("daemon")
        .arg("serve")
        .arg("--workdir")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | DETACHED_PROCESS：脱离当前终端/编辑器独立存活。
        command.creation_flags(0x0800_0000 | 0x0000_0008);
    }
    let child = command
        .spawn()
        .map_err(|e| format!("启动 daemon 失败：{e}"))?;
    log::debug!("已派发 daemon serve 子进程 pid {}", child.id());

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(info) = read_info(root) {
            if dev::is_alive(info.pid) {
                println!(
                    "daemon 已启动：pid {}，端口 {}（{}）",
                    info.pid,
                    info.port,
                    root.display()
                );
                return Ok(0);
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(format!(
        "daemon 启动超时：10 秒内没有等到 {}（可手动运行 `geese daemon serve --workdir {}` 查看错误）",
        DAEMON_FILE,
        root.display()
    ))
}

fn stop(root: &Path) -> Result<i32, String> {
    let Some(info) = read_info(root) else {
        println!("daemon 未运行（{}）", root.display());
        return Ok(0);
    };

    // 先把各任务记下的 Pi 子进程与隔离预览窗口结束掉，避免 daemon 被杀后留下孤儿。
    for task in load_tasks(root) {
        for pid in [task.pi_pid, task.preview_pid].into_iter().flatten() {
            if dev::is_alive(pid) {
                let _ = dev::terminate(pid, Duration::from_secs(3));
            }
        }
    }

    if dev::is_alive(info.pid) {
        dev::terminate(info.pid, Duration::from_secs(5))?;
        println!("已停止 daemon：pid {}（{}）", info.pid, root.display());
    } else {
        println!("daemon 已不在运行（清理过期记录 pid {}）", info.pid);
    }
    let _ = fs::remove_file(info_path(root));
    Ok(0)
}

/// `geese daemon serve --workdir <root>`：前台运行守护进程（供 `start` 拉起，也可手动调试）。
pub fn serve(root: &Path) -> Result<i32, String> {
    let root = project::require_root(root)?;
    let config = DaemonConfig::detect()?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("daemon 绑定本机端口失败：{e}"))?;
    let token = generate_token();
    serve_listener(root, config, listener, token)?;
    Ok(0)
}

/// 绑定好监听端口后运行 daemon 主循环（测试可直接调用它并自选端口/令牌）。
pub(crate) fn serve_listener(
    root: PathBuf,
    config: DaemonConfig,
    listener: TcpListener,
    token: String,
) -> Result<(), String> {
    let port = listener
        .local_addr()
        .map_err(|e| format!("读取监听端口失败：{e}"))?
        .port();
    let info = DaemonInfo {
        pid: std::process::id(),
        port,
        token: token.clone(),
        started_at: unix_now(),
    };
    write_info(&root, &info)?;
    log::info!("daemon 监听 127.0.0.1:{port}（{}）", root.display());

    let (tx, rx) = mpsc::channel::<engine::CoreInput>();
    let engine = engine::Engine::new(root.clone(), config, tx.clone());
    thread::spawn(move || engine.run(rx));

    let next_conn = AtomicU64::new(1);
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let conn_id = next_conn.fetch_add(1, Ordering::SeqCst);
                let root = root.clone();
                let token = token.clone();
                let tx = tx.clone();
                thread::spawn(move || {
                    handle_connection(stream, root, token, tx, conn_id);
                });
            }
            Err(error) => log::warn!("daemon accept 失败：{error}"),
        }
    }
    Ok(())
}

fn write_direct(stream: &mut TcpStream, event: &ServerEvent) -> std::io::Result<()> {
    let line = encode_line(event)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

fn write_locked(writer: &Arc<Mutex<TcpStream>>, event: &ServerEvent) {
    let Ok(line) = encode_line(event) else { return };
    if let Ok(mut stream) = writer.lock() {
        let _ = stream
            .write_all(line.as_bytes())
            .and_then(|()| stream.flush());
    }
}

/// 一条客户端连接：先鉴权握手，再把请求转发给 engine，事件由 engine 广播/定向写回。
fn handle_connection(
    mut stream: TcpStream,
    root: PathBuf,
    token: String,
    tx: mpsc::Sender<engine::CoreInput>,
    conn_id: u64,
) {
    let _ = stream.set_nodelay(true);
    let Ok(read_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_stream);
    let mut line = String::new();

    // 握手：第一条有效消息必须是 Hello，且 token 正确。
    let first = loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => match decode_line::<ClientRequest>(&line) {
                Ok(Some(request)) => break request,
                Ok(None) => continue,
                Err(error) => {
                    let _ = write_direct(
                        &mut stream,
                        &ServerEvent::Error { message: error },
                    );
                    return;
                }
            },
        }
    };
    match &first {
        ClientRequest::Hello { token: given } if *given == token => {}
        _ => {
            let _ = write_direct(
                &mut stream,
                &ServerEvent::Error {
                    message: "鉴权失败：第一条消息必须是带正确 token 的 hello".to_string(),
                },
            );
            return;
        }
    }
    let hello_ok = ServerEvent::HelloOk {
        project_root: root.display().to_string(),
        version: PROTOCOL_VERSION,
    };
    if write_direct(&mut stream, &hello_ok).is_err() {
        return;
    }

    let writer = Arc::new(Mutex::new(stream));
    if tx
        .send(engine::CoreInput::Attach {
            conn_id,
            writer: Arc::clone(&writer),
        })
        .is_err()
    {
        return;
    }

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => match decode_line::<ClientRequest>(&line) {
                Ok(Some(request)) => {
                    if tx
                        .send(engine::CoreInput::Request {
                            conn_id,
                            request,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(None) => {}
                Err(error) => write_locked(&writer, &ServerEvent::Error { message: error }),
            },
        }
    }
    let _ = tx.send(engine::CoreInput::Detach { conn_id });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("geese-daemon-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn daemon_info_roundtrip_and_bad_json() {
        let root = tmp("info");
        assert!(read_info(&root).is_none());
        let info = DaemonInfo {
            pid: 1234,
            port: 4567,
            token: "abc".to_string(),
            started_at: 1,
        };
        write_info(&root, &info).unwrap();
        assert_eq!(read_info(&root), Some(info));
        fs::write(info_path(&root), "{bad").unwrap();
        assert!(read_info(&root).is_none());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn task_records_roundtrip_and_sort() {
        let root = tmp("tasks");
        let mut a = TaskRecord {
            id: "t2".into(),
            title: "b".into(),
            prompt: "b".into(),
            state: agent_protocol::TaskState::Queued,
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
            created_at: 20,
            updated_at: 20,
        };
        let mut b = a.clone();
        b.id = "t1".into();
        b.created_at = 10;
        save_task(&root, &a).unwrap();
        save_task(&root, &b).unwrap();
        let loaded = load_tasks(&root);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].id, "t1", "按创建时间排序");
        assert_eq!(loaded[1].id, "t2");
        fs::write(task_path(&root, "bad"), "{not json").unwrap();
        assert_eq!(load_tasks(&root).len(), 2, "坏文件跳过");
        let _ = &mut a;
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn ids_and_tokens_are_unique_enough() {
        let a = new_task_id();
        let b = new_task_id();
        assert_ne!(a, b);
        assert!(a.starts_with('t'));
        let t1 = generate_token();
        let t2 = generate_token();
        assert_ne!(t1, t2);
        assert_eq!(t1.len(), 32);
    }
    fn read_event(reader: &mut BufReader<TcpStream>) -> ServerEvent {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("读取 daemon 事件失败");
        assert!(n > 0, "daemon 提前断开");
        decode_line::<ServerEvent>(&line)
            .expect("解码失败")
            .expect("空行")
    }

    #[test]
    fn tcp_server_checks_token_and_serves_requests() {
        let root = tmp("tcp");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(
            root.join("config/project.toml"),
            "[project]\nname = \"t\"\n",
        )
        .unwrap();
        fs::write(root.join("asset.txt"), "x\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "test-token".to_string();
        let config = DaemonConfig {
            pi_program: PathBuf::from("unused"),
            pi_prefix_args: vec![],
            preview: PreviewMode::Auto,
            preview_wait: Duration::from_millis(50),
            max_repair_rounds: 0,
            geese_bin: None,
        };
        let root_server = root.clone();
        let token_server = token.clone();
        thread::spawn(move || {
            let _ = serve_listener(root_server, config, listener, token_server);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(info) = read_info(&root) {
                if info.port == port {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }

        // 错误 token：拒绝并返回 Error
        let bad = TcpStream::connect(("127.0.0.1", port)).unwrap();
        bad.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let mut bad_writer = bad.try_clone().unwrap();
        let mut bad_reader = BufReader::new(bad);
        let hello = encode_line(&ClientRequest::Hello {
            token: "wrong".to_string(),
        })
        .unwrap();
        bad_writer.write_all(hello.as_bytes()).unwrap();
        let event = read_event(&mut bad_reader);
        assert!(matches!(event, ServerEvent::Error { .. }), "{event:?}");

        // 正确 token：HelloOk → Attach 推送 Tasks/GitStatus → Ping → InitGit
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let hello = encode_line(&ClientRequest::Hello { token }).unwrap();
        writer.write_all(hello.as_bytes()).unwrap();
        assert!(matches!(read_event(&mut reader), ServerEvent::HelloOk { .. }));

        let mut saw_tasks = false;
        let mut saw_git = false;
        while !(saw_tasks && saw_git) {
            match read_event(&mut reader) {
                ServerEvent::Tasks { .. } => saw_tasks = true,
                ServerEvent::GitStatus { is_repo } => {
                    assert!(!is_repo);
                    saw_git = true;
                }
                _ => {}
            }
        }

        writer
            .write_all(encode_line(&ClientRequest::Ping).unwrap().as_bytes())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match read_event(&mut reader) {
                ServerEvent::Notice { message } if message == "pong" => break,
                _ if Instant::now() >= deadline => panic!("没有收到 pong"),
                _ => {}
            }
        }

        writer
            .write_all(encode_line(&ClientRequest::InitGit).unwrap().as_bytes())
            .unwrap();
        let mut saw_true = false;
        let mut saw_notice = false;
        let mut error: Option<String> = None;
        while !(saw_true && saw_notice) {
            match read_event(&mut reader) {
                ServerEvent::GitStatus { is_repo: true } => saw_true = true,
                ServerEvent::Notice { message } if message.contains("初始化") => {
                    saw_notice = true
                }
                ServerEvent::Error { message } => {
                    error = Some(message);
                    break;
                }
                _ => {}
            }
        }
        assert!(error.is_none(), "InitGit 报错：{error:?}");
        assert!(git::is_repo(&root));
        fs::remove_dir_all(&root).ok();
    }

}
