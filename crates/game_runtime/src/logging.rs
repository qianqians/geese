//! 运行时日志：控制台（env_logger）+ 工程内 NDJSON 文件 `.geese/log/latest.ndjson`。
//!
//! - 文件是结构化日志（每行一个 JSON：`ts` / `level` / `target` / `message`），
//!   供 `geese log [--follow] [--level ...] [--json]` 读取；
//! - 每次启动重建 `latest.ndjson`（覆盖写），避免无限增长；
//! - `RUST_LOG` 未设置时的默认过滤：`warn,geese_game=info`（我们的日志可见，wgpu 等第三方只留 warn+）。
//!
//! `init` 只能在进程启动时调用一次（`OnceLock`）；重复调用是安全的 no-op。

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{LevelFilter, Log, Metadata, Record};

/// 日志目录（相对工程根）。
pub const LOG_DIR_REL: &str = ".geese/log";
/// 当前运行的结构化日志文件名。
pub const LOG_FILE_NAME: &str = "latest.ndjson";

static INIT: OnceLock<()> = OnceLock::new();

/// 日志文件完整路径：`<project_root>/.geese/log/latest.ndjson`。
pub fn log_file_path(project_root: &Path) -> PathBuf {
    project_root.join(LOG_DIR_REL).join(LOG_FILE_NAME)
}

/// 把一条日志记录格式化成一行 JSON（不含结尾换行）。
pub fn format_record(ts_ms: u128, record: &Record<'_>) -> String {
    let value = serde_json::json!({
        "ts": ts_ms,
        "level": record.level().as_str(),
        "target": record.target(),
        "message": record.args().to_string(),
    });
    value.to_string()
}

struct NdjsonFile {
    writer: BufWriter<File>,
}

impl NdjsonFile {
    fn open(path: &Path) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)?;
        Ok(Self {
            writer: BufWriter::new(file),
        })
    }

    fn write_line(&mut self, line: &str) {
        let _ = self.writer.write_all(line.as_bytes());
        let _ = self.writer.write_all(b"\n");
        let _ = self.writer.flush();
    }
}

/// 同时写控制台（env_logger）和 NDJSON 文件的日志器。
struct TeeLogger {
    console: env_logger::Logger,
    file: Option<Mutex<NdjsonFile>>,
}

impl Log for TeeLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.console.enabled(metadata)
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        self.console.log(record);
        let Some(file) = &self.file else {
            return;
        };
        let Some(ts_ms) = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_millis())
        else {
            return;
        };
        let line = format_record(ts_ms, record);
        if let Ok(mut guard) = file.lock() {
            guard.write_line(&line);
        }
    }

    fn flush(&self) {
        self.console.flush();
    }
}

/// 初始化运行时日志：控制台 + `<project_root>/.geese/log/latest.ndjson`。
///
/// 重复调用安全（只生效第一次）。日志文件打不开时只输出控制台并打印一条提示。
/// 返回是否本次调用真正完成初始化（之前已初始化则返回 false）。
pub fn init(project_root: &Path) -> bool {
    let mut did_init = false;
    INIT.get_or_init(|| {
        let mut builder = env_logger::Builder::from_env(
            env_logger::Env::default().default_filter_or("warn,geese_game=info"),
        );
        let console = builder.build();
        let path = log_file_path(project_root);
        let file = match NdjsonFile::open(&path) {
            Ok(file) => Some(Mutex::new(file)),
            Err(err) => {
                eprintln!(
                    "[logging] 无法打开日志文件 {}：{err}（仅输出控制台）",
                    path.display()
                );
                None
            }
        };
        let logger = Box::new(TeeLogger { console, file });
        if log::set_boxed_logger(logger).is_ok() {
            log::set_max_level(LevelFilter::Trace);
            did_init = true;
        }
    });
    did_init
}

/// 手动写一条结构化测试用/api 记录到文件（不依赖全局 logger）。
pub fn append_record(path: &Path, ts_ms: u128, level: &str, target: &str, message: &str) -> std::io::Result<()> {
    let mut file = NdjsonFile::open(path)?;
    let value = serde_json::json!({
        "ts": ts_ms,
        "level": level,
        "target": target,
        "message": message,
    });
    file.write_line(&value.to_string());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_file_path_is_under_project_geese_log() {
        let path = log_file_path(Path::new("proj"));
        assert!(path.ends_with(".geese/log/latest.ndjson"));
        assert!(path.starts_with("proj"));
    }

    #[test]
    fn format_record_produces_valid_json_with_escaped_message() {
        struct Dummy;
        impl log::Log for Dummy {
            fn enabled(&self, _: &Metadata<'_>) -> bool { true }
            fn log(&self, _: &Record<'_>) {}
            fn flush(&self) {}
        }
        let record = log::Record::builder()
            .args(format_args!("line1\n\"quoted\" {value}", value = 42))
            .level(log::Level::Warn)
            .target("geese_game::test")
            .build();
        let line = format_record(1234, &record);
        assert!(!line.contains('\n'), "NDJSON 记录不能含裸换行：{line}");
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["ts"], 1234);
        assert_eq!(value["level"], "WARN");
        assert_eq!(value["target"], "geese_game::test");
        assert_eq!(value["message"], "line1\n\"quoted\" 42");
        let _ = Dummy;
    }

    #[test]
    fn append_record_truncates_and_writes_lines() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("logging_append");
        let path = dir.join("latest.ndjson");
        append_record(&path, 1, "INFO", "t", "first").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("first"));
        assert_eq!(text.lines().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
