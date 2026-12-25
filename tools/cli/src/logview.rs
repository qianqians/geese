//! `geese log`：读取/过滤/跟随 `<工程>/.geese/log/latest.ndjson`（运行时结构化日志）。
//!
//! 日志文件由 `game_runtime` 的 `logging` 模块写入：每行一个 JSON
//! `{ "ts": 毫秒时间戳, "level": "INFO", "target": "...", "message": "..." }`。
//!
//! 纯逻辑（解析/过滤/格式化）与 IO（跟随文件）分开，便于单测。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 日志文件相对工程根的路径。
pub const LOG_REL_PATH: &str = ".geese/log/latest.ndjson";

/// 日志级别（数值越大越严重）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    /// 解析级别名（大小写不敏感）：trace/debug/info/warn/error。
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "trace" => Some(Level::Trace),
            "debug" => Some(Level::Debug),
            "info" => Some(Level::Info),
            "warn" | "warning" => Some(Level::Warn),
            "error" => Some(Level::Error),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Trace => "TRACE",
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

/// 一行 NDJSON 日志。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRecord {
    #[serde(default)]
    pub ts: u64,
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub message: String,
}

impl LogRecord {
    /// 记录级别；未知级别按 INFO 处理（避免旧/手写日志被全部过滤）。
    pub fn parsed_level(&self) -> Level {
        Level::parse(&self.level).unwrap_or(Level::Info)
    }

    /// 文本形式：`[HH:MM:SS.mmm] LEVEL target: message`。
    pub fn format_text(&self) -> String {
        format!(
            "[{}] {:<5} {}: {}",
            format_time(self.ts),
            self.level.to_ascii_uppercase(),
            self.target,
            self.message
        )
    }
}

/// 把毫秒时间戳格式化成 UTC `HH:MM:SS.mmm`（仅用于展示）。
pub fn format_time(ts_ms: u64) -> String {
    let total_secs = ts_ms / 1000;
    let ms = ts_ms % 1000;
    let hours = (total_secs / 3600) % 24;
    let minutes = (total_secs / 60) % 60;
    let seconds = total_secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{ms:03}")
}

/// 过滤并格式化整段日志文本。
///
/// - 忽略空行与无法解析的 JSON 行；
/// - 只保留级别 >= `min_level` 的记录；
/// - `raw_json` 为 true 时输出原始 JSON 行（规范化 trim），否则输出文本形式。
pub fn filter_lines(text: &str, min_level: Level, raw_json: bool) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<LogRecord>(line) else {
            continue;
        };
        if record.parsed_level() < min_level {
            continue;
        }
        if raw_json {
            out.push(line.to_string());
        } else {
            out.push(record.format_text());
        }
    }
    out
}

/// 工程内的日志文件路径。
pub fn log_path(project_root: &Path) -> PathBuf {
    project_root.join(LOG_REL_PATH)
}

/// 读取整个日志文件并按级别过滤输出；文件不存在返回 `Err` 说明。
pub fn print_log_file(path: &Path, min_level: Level, raw_json: bool) -> Result<usize, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取日志文件 {} 失败：{e}（先跑 `geese run` 生成日志）", path.display()))?;
    let lines = filter_lines(&text, min_level, raw_json);
    let mut stdout = std::io::stdout().lock();
    for line in &lines {
        let _ = writeln!(stdout, "{line}");
    }
    let _ = stdout.flush();
    Ok(lines.len())
}

/// 跟随日志文件：先输出已有内容，然后每 150ms 读取新追加的完整行，直到进程被 Ctrl+C 结束。
pub fn follow_log_file(path: &Path, min_level: Level, raw_json: bool) -> Result<(), String> {
    let mut file = File::open(path)
        .map_err(|e| format!("读取日志文件 {} 失败：{e}（先跑 `geese run` 生成日志）", path.display()))?;
    let mut stdout = std::io::stdout().lock();
    let mut pending = String::new();
    let mut buffer = [0u8; 8192];

    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("读取日志文件 {} 失败：{e}", path.display()))?;
        if n > 0 {
            pending.push_str(&String::from_utf8_lossy(&buffer[..n]));
            let mut complete: Vec<String> = Vec::new();
            let mut start = 0usize;
            while let Some(rel) = pending[start..].find('\n') {
                let end = start + rel;
                complete.push(pending[start..end].to_string());
                start = end + 1;
            }
            if start > 0 {
                let rest = pending[start..].to_string();
                pending = rest;
            }
            for line in &complete {
                for out in filter_lines(line, min_level, raw_json) {
                    let _ = writeln!(stdout, "{out}");
                }
            }
            let _ = stdout.flush();
        } else {
            std::thread::sleep(Duration::from_millis(150));
            // 文件被截断（新一次运行覆盖写 latest.ndjson）时从头读取
            let pos = file.stream_position().unwrap_or(0);
            let len = file.metadata().map(|m| m.len()).unwrap_or(pos);
            if len < pos {
                let _ = file.seek(SeekFrom::Start(0));
                pending.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = concat!(
        "{\"ts\":1000,\"level\":\"INFO\",\"target\":\"geese_game\",\"message\":\"hello\"}\n",
        "{\"ts\":2000,\"level\":\"WARN\",\"target\":\"geese_game::x\",\"message\":\"careful\"}\n",
        "{\"ts\":3000,\"level\":\"ERROR\",\"target\":\"geese_game::y\",\"message\":\"boom\"}\n",
        "not json line\n",
        "{\"ts\":1500,\"level\":\"DEBUG\",\"target\":\"t\",\"message\":\"detail\"}\n",
    );

    #[test]
    fn level_ordering_and_parse() {
        assert!(Level::Error > Level::Warn);
        assert!(Level::Warn > Level::Info);
        assert!(Level::Info > Level::Debug);
        assert_eq!(Level::parse(" WARN "), Some(Level::Warn));
        assert_eq!(Level::parse("warning"), Some(Level::Warn));
        assert_eq!(Level::parse("nope"), None);
    }

    #[test]
    fn filter_by_level_and_format_text() {
        let lines = filter_lines(SAMPLE, Level::Info, false);
        assert_eq!(lines.len(), 3, "INFO/WARN/ERROR，排除 DEBUG 与坏行：{lines:?}");
        assert_eq!(
            lines[0],
            "[00:00:01.000] INFO  geese_game: hello"
        );
        assert!(lines[1].contains("WARN  geese_game::x: careful"));
        assert!(lines[2].contains("ERROR geese_game::y: boom"));
    }

    #[test]
    fn filter_warn_only_keeps_warn_and_error() {
        let lines = filter_lines(SAMPLE, Level::Warn, false);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("careful"));
        assert!(lines[1].contains("boom"));
    }

    #[test]
    fn raw_json_mode_keeps_original_line() {
        let lines = filter_lines(SAMPLE, Level::Error, true);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("{\"ts\":3000"));
    }

    #[test]
    fn unknown_level_defaults_to_info() {
        let record = LogRecord {
            ts: 0,
            level: "NOTICE".into(),
            target: "t".into(),
            message: "m".into(),
        };
        assert_eq!(record.parsed_level(), Level::Info);
    }

    #[test]
    fn multiline_traceback_message_is_preserved_in_text_output() {
        let line = serde_json::json!({
            "ts": 4000,
            "level": "ERROR",
            "target": "geese_game::behaviors",
            "message": "脚本 scripts/x.py 的类 `X` 在 update() 里出错：boom\nTraceback (most recent call last):\n  File \"scripts/x.py\", line 3, in update\nRuntimeError: boom"
        })
        .to_string();
        let lines = filter_lines(&line, Level::Error, false);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("scripts/x.py\", line 3"), "{}", lines[0]);
        assert!(lines[0].contains('\n'), "traceback 多行必须在文本输出保留");
        assert!(lines[0].contains("RuntimeError: boom"));
    }

    #[test]
    fn log_path_is_under_geese_dir() {
        let path = log_path(Path::new("proj"));
        assert!(path.ends_with(".geese/log/latest.ndjson"));
    }
}
