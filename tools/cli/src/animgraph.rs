//! `geese anim-graph validate`：校验 `.anim-graph.json` 动画图文本真源。
//!
//! 与运行时共用 `avatar::AnimationGraphDoc` schema/校验（`avatar/src/graph_doc.rs`），
//! 避免编辑器/CLI/运行时各写一套规则。默认扫描 `<工程>/assets/anim_graphs`，
//! 也可以显式传入文件/目录（相对工程根或绝对路径）。

use std::fs;
use std::path::{Path, PathBuf};

use avatar::AnimationGraphDoc;
use serde::{Deserialize, Serialize};

use crate::project;
use crate::validate::ValidationIssue;

/// 动画图校验报告（`--json` 输出形状）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnimGraphReport {
    pub ok: bool,
    pub checked_files: Vec<String>,
    pub issues: Vec<ValidationIssue>,
}

/// 入口：返回进程退出码（0 全部通过 / 1 有 error）。
pub fn run(cwd: &Path, json_output: bool, paths: &[String]) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let report = validate_project(&root, paths);
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|e| format!("序列化报告失败：{e}"))?
        );
    } else {
        let errors = report
            .issues
            .iter()
            .filter(|issue| issue.level == "error")
            .count();
        let warnings = report.issues.len() - errors;
        for issue in &report.issues {
            println!(
                "[{}] {}: {}",
                issue.level.to_ascii_uppercase(),
                issue.file,
                issue.message
            );
        }
        if report.issues.is_empty() {
            for file in &report.checked_files {
                println!("✓ {file}");
            }
        }
        println!(
            "动画图校验：{} 个文件，{errors} error，{warnings} warning",
            report.checked_files.len()
        );
    }
    Ok(if report.ok { 0 } else { 1 })
}

/// 校验工程（默认走 assets/anim_graphs；给定路径可指向文件或目录）。
pub fn validate_project(root: &Path, paths: &[String]) -> AnimGraphReport {
    let mut targets: Vec<(PathBuf, String)> = Vec::new();
    if paths.is_empty() {
        let dir = root.join("assets/anim_graphs");
        for path in scan_dir(&dir, 0) {
            let rel = to_posix_relative(root, &path);
            targets.push((path, rel));
        }
    } else {
        for raw in paths {
            let full = if Path::new(raw).is_absolute() {
                PathBuf::from(raw)
            } else {
                root.join(raw)
            };
            if full.is_dir() {
                for path in scan_dir(&full, 0) {
                    let rel = to_posix_relative(root, &path);
                    targets.push((path, rel));
                }
            } else {
                let rel = to_posix_relative(root, &full);
                targets.push((full, rel));
            }
        }
    }

    let mut report = AnimGraphReport {
        ok: true,
        checked_files: Vec::new(),
        issues: Vec::new(),
    };
    for (full, rel) in targets {
        report.checked_files.push(rel.clone());
        if !full.is_file() {
            report.issues.push(ValidationIssue {
                file: rel,
                level: "error".into(),
                message: "文件不存在".into(),
            });
            continue;
        }
        let text = match fs::read_to_string(&full) {
            Ok(text) => text,
            Err(err) => {
                report.issues.push(ValidationIssue {
                    file: rel,
                    level: "error".into(),
                    message: format!("读取失败：{err}"),
                });
                continue;
            }
        };
        let doc: AnimationGraphDoc = match serde_json::from_str(&text) {
            Ok(doc) => doc,
            Err(err) => {
                report.issues.push(ValidationIssue {
                    file: rel,
                    level: "error".into(),
                    message: format!("JSON 解析/schema 失败：{err}"),
                });
                continue;
            }
        };
        for issue in doc.validate() {
            report.issues.push(ValidationIssue {
                file: rel.clone(),
                level: issue.level,
                message: issue.message,
            });
        }
    }
    report.ok = report.issues.iter().all(|issue| issue.level != "error");
    report
}

fn scan_dir(dir: &Path, depth: usize) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if depth > 8 || !dir.is_dir() {
        return found;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            found.extend(scan_dir(&entry.path(), depth + 1));
        } else if name.ends_with(".anim-graph.json") {
            found.push(entry.path());
        }
    }
    found
}

fn to_posix_relative(root: &Path, full: &Path) -> String {
    let rel = full.strip_prefix(root).unwrap_or(full);
    rel.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("geese-animgraph-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("config")).unwrap();
        fs::create_dir_all(dir.join("assets/anim_graphs")).unwrap();
        dir
    }

    const VALID: &str = r#"{
        "version": "1.0",
        "name": "player",
        "initial_state": "idle",
        "parameters": [
            { "name": "speed", "type": "float", "default": 0.0 },
            { "name": "grounded", "type": "bool", "default": true },
            { "name": "jump", "type": "trigger" }
        ],
        "states": [
            { "name": "idle", "blend_tree": { "type": "single", "clip": "idle" } },
            { "name": "move", "blend_tree": { "type": "blend1d", "parameter": "speed",
                "entries": [ { "threshold": 0.0, "clip": "idle" }, { "threshold": 2.0, "clip": "run" } ] } }
        ],
        "transitions": [
            { "from": "idle", "to": "move", "condition": { "type": "float_greater", "parameter": "speed", "threshold": 0.1 } },
            { "from": "move", "to": "idle", "condition": { "type": "float_less", "parameter": "speed", "threshold": 0.1 } },
            { "from": "idle", "to": "move", "condition": { "type": "trigger", "name": "jump" } }
        ]
    }"#;

    #[test]
    fn valid_anim_graph_passes_and_reports_files() {
        let root = tmp("ok");
        fs::write(root.join("assets/anim_graphs/player.anim-graph.json"), VALID).unwrap();
        let report = validate_project(&root, &[]);
        assert!(report.ok, "{:?}", report.issues);
        assert_eq!(
            report.checked_files,
            vec!["assets/anim_graphs/player.anim-graph.json".to_string()]
        );
        let json = serde_json::to_string(&report).unwrap();
        assert!(json.contains("\"ok\":true"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn invalid_anim_graphs_are_rejected_with_reasons() {
        let root = tmp("bad");
        let bad = r#"{
            "version": "1.0",
            "name": "bad",
            "initial_state": "missing",
            "parameters": [
                { "name": "speed", "type": "bool", "default": "yes" }
            ],
            "states": [
                { "name": "idle", "blend_tree": { "type": "blend1d", "parameter": "speed", "entries": [] } }
            ],
            "transitions": [
                { "from": "idle", "to": "nope", "condition": { "type": "float_greater", "parameter": "speed", "threshold": 1.0 } }
            ]
        }"#;
        fs::write(root.join("assets/anim_graphs/bad.anim-graph.json"), bad).unwrap();
        fs::write(
            root.join("assets/anim_graphs/broken.anim-graph.json"),
            "{ not json",
        )
        .unwrap();
        let report = validate_project(&root, &[]);
        assert!(!report.ok);
        assert_eq!(report.checked_files.len(), 2);
        let joined = report
            .issues
            .iter()
            .map(|issue| format!("{}: {}", issue.file, issue.message))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("initial_state"), "{joined}");
        assert!(joined.contains("default 必须是布尔值"), "{joined}");
        assert!(joined.contains("需要 float 参数"), "{joined}");
        assert!(joined.contains("nope"), "{joined}");
        assert!(joined.contains("blend1d.entries 不能为空"), "{joined}");
        assert!(joined.contains("JSON 解析"), "{joined}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn explicit_path_and_missing_file() {
        let root = tmp("paths");
        fs::write(root.join("custom.anim-graph.json"), VALID).unwrap();
        let report = validate_project(&root, &["custom.anim-graph.json".to_string()]);
        assert!(report.ok, "{:?}", report.issues);
        let report = validate_project(&root, &["nope.anim-graph.json".to_string()]);
        assert!(!report.ok);
        assert!(report.issues[0].message.contains("文件不存在"));
        fs::remove_dir_all(&root).ok();
    }
}
