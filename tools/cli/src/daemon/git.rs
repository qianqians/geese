//! daemon 用到的 git 操作：判定仓库、初始化、worktree 隔离、diff、合并/丢弃。
//!
//! 全部通过 `git` 子进程完成，不引入 git 库依赖；失败时把 stderr 带进错误信息。

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn run_git(dir: &Path, args: &[&str]) -> Result<Output, String> {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("启动 git 失败：{e}"))
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

fn require_ok(output: Output, what: &str) -> Result<String, String> {
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(format!("{what}失败：{}", stderr_text(&output)))
    }
}

/// 目录本身是否是 git 工作区（要的是仓库根就是它，而不是上级恰好有个仓库）。
pub fn is_repo(root: &Path) -> bool {
    let Ok(out) = run_git(root, &["rev-parse", "--show-toplevel"]) else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let toplevel = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if toplevel.is_empty() {
        return false;
    }
    let same_path = |a: &Path, b: &Path| -> bool {
        if a == b {
            return true;
        }
        let path_text = |p: &Path| {
            p.to_string_lossy()
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_lowercase()
        };
        path_text(a) == path_text(b)
    };
    match (fs::canonicalize(root), fs::canonicalize(&toplevel)) {
        (Ok(root_canon), Ok(top_canon)) => same_path(&root_canon, &top_canon),
        _ => same_path(root, Path::new(&toplevel)),
    }
}

/// 确保 `.gitignore` 忽略 `.geese/`（只在缺失时追加，不覆盖已有规则）。
fn ensure_gitignore(root: &Path) -> Result<(), String> {
    let path = root.join(".gitignore");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let has_geese = existing.lines().any(|line| line.trim() == ".geese/");
    if has_geese {
        return Ok(());
    }
    let mut text = existing;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(".geese/\n");
    fs::write(&path, text).map_err(|e| format!("写入 {} 失败：{e}", path.display()))
}

/// `git init` + 首次提交；已缺少身份配置时用 Geese 的临时身份兜底。
pub fn init_repo(root: &Path) -> Result<(), String> {
    require_ok(run_git(root, &["init"])?, "git init ")?;
    ensure_gitignore(root)?;
    require_ok(run_git(root, &["add", "-A"])?, "git add ")?;
    let commit = run_git(root, &["commit", "-m", "Initial commit"])?;
    if commit.status.success() {
        return Ok(());
    }
    let retry = run_git(
        root,
        &[
            "-c",
            "user.name=Geese",
            "-c",
            "user.email=geese@localhost",
            "commit",
            "-m",
            "Initial commit",
        ],
    )?;
    require_ok(retry, "git commit ").map(|_| ())
}

/// 当前 HEAD 提交（无提交时报错）。
pub fn head_commit(root: &Path) -> Result<String, String> {
    require_ok(run_git(root, &["rev-parse", "HEAD"])?, "读取 HEAD ")
}

/// 当前分支名（detached HEAD 返回 `HEAD`，调用方按需判断）。
pub fn current_branch(root: &Path) -> Result<String, String> {
    require_ok(run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?, "读取当前分支")
}

/// 主工作区是否没有未提交改动。
pub fn is_clean(root: &Path) -> Result<bool, String> {
    let text = require_ok(run_git(root, &["status", "--porcelain"])?, "读取工作区状态")?;
    Ok(text.is_empty())
}

/// 基于 `base` 创建隔离分支与 worktree。
pub fn create_worktree(
    root: &Path,
    worktree_path: &Path,
    branch: &str,
    base: &str,
) -> Result<(), String> {
    if let Some(parent) = worktree_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建 {} 失败：{e}", parent.display()))?;
    }
    let path_text = worktree_path.display().to_string();
    require_ok(
        run_git(
            root,
            &["worktree", "add", "-b", branch, path_text.as_str(), base],
        )?,
        "创建隔离 worktree ",
    )
    .map(|_| ())
}

/// 删除 worktree 与分支（尽力而为，缺失不报错）。
pub fn remove_worktree(root: &Path, worktree_path: &Path, branch: &str) {
    let path_text = worktree_path.display().to_string();
    let _ = run_git(root, &["worktree", "remove", "--force", path_text.as_str()]);
    let _ = run_git(root, &["branch", "-D", branch]);
    if worktree_path.exists() {
        let _ = fs::remove_dir_all(worktree_path);
    }
    let _ = run_git(root, &["worktree", "prune"]);
}

/// 合并结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged,
    /// 有冲突：已中止 merge，工作区保持原样；附冲突文件列表与 git 的说明。
    Conflict { files: Vec<String>, detail: String },
}

/// 把 `branch` 合并回主工作区当前分支（`--no-ff`）。
///
/// 调用方负责先确认主工作区干净且仍在发起任务的分支上。
pub fn merge_branch(root: &Path, branch: &str) -> Result<MergeOutcome, String> {
    let output = run_git(root, &["merge", "--no-ff", "--no-edit", branch])?;
    if output.status.success() {
        return Ok(MergeOutcome::Merged);
    }
    let detail = stderr_text(&output);
    let conflicts = require_ok(
        run_git(root, &["diff", "--name-only", "--diff-filter=U"])?,
        "读取冲突文件",
    )
    .unwrap_or_default()
    .lines()
    .map(|line| line.trim().to_string())
    .filter(|line| !line.is_empty())
    .collect::<Vec<_>>();
    let _ = run_git(root, &["merge", "--abort"]);
    Ok(MergeOutcome::Conflict { files: conflicts, detail })
}

/// 相对基线的文件列表与完整 diff。
pub fn diff_branch(root: &Path, base: &str, branch: &str) -> Result<(Vec<String>, String), String> {
    let range = format!("{base}..{branch}");
    let files = require_ok(
        run_git(root, &["diff", "--name-only", range.as_str()])?,
        "读取改动文件列表",
    )?;
    let files: Vec<String> = files
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    let diff = require_ok(
        run_git(root, &["diff", range.as_str()])?,
        "读取 diff",
    )?;
    Ok((files, diff))
}

/// 在 worktree 里提交全部改动；工作区干净时返回 `Ok(false)`（不产生空提交）。
pub fn commit_worktree_changes(worktree: &Path, message: &str) -> Result<bool, String> {
    let status = require_ok(run_git(worktree, &["status", "--porcelain"])?, "读取 worktree 状态")?;
    if status.is_empty() {
        return Ok(false);
    }
    commit_all(worktree, message)?;
    Ok(true)
}

/// 在 worktree 里提交全部改动。
pub fn commit_all(worktree: &Path, message: &str) -> Result<(), String> {
    require_ok(run_git(worktree, &["add", "-A"])?, "git add ")?;
    let commit = run_git(worktree, &["commit", "-m", message])?;
    if commit.status.success() {
        return Ok(());
    }
    let retry = run_git(
        worktree,
        &[
            "-c",
            "user.name=Geese",
            "-c",
            "user.email=geese@localhost",
            "commit",
            "-m",
            message,
        ],
    )?;
    require_ok(retry, "git commit ").map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp(tag: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("geese-daemon-git-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn init_with_file(root: &Path) {
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("config/project.toml"), "[project]\nname = \"t\"\n").unwrap();
        fs::write(root.join("asset.txt"), "v1\n").unwrap();
        init_repo(root).unwrap();
    }

    #[test]
    fn init_repo_creates_commit_and_ignores_geese_dir() {
        let root = tmp("init");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("config/project.toml"), "[project]\nname = \"t\"\n").unwrap();
        fs::write(root.join(".gitignore"), "target/\n").unwrap();
        assert!(!is_repo(&root));
        init_repo(&root).unwrap();
        assert!(is_repo(&root));
        assert!(is_clean(&root).unwrap());
        assert!(head_commit(&root).is_ok());
        let ignore = fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(ignore.contains("target/"), "原有规则不能丢：{ignore}");
        assert!(ignore.contains(".geese/"), "要补上 .geese/：{ignore}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn worktree_diff_and_merge_roundtrip() {
        let root = tmp("worktree");
        init_with_file(&root);
        let base_branch = current_branch(&root).unwrap();
        let base = head_commit(&root).unwrap();
        let branch = "geese/t1";
        let wt = root.join(".geese/workspaces/t1");
        create_worktree(&root, &wt, branch, &base).unwrap();
        assert!(wt.is_dir());

        fs::write(wt.join("asset.txt"), "v2\n").unwrap();
        commit_all(&wt, "改 asset").unwrap();
        let normalized = |path: &Path| fs::read_to_string(path).unwrap().replace("\r\n", "\n");

        let (files, diff) = diff_branch(&root, &base, branch).unwrap();
        assert_eq!(files, vec!["asset.txt".to_string()]);
        assert!(diff.contains("v2"));
        assert_eq!(
            normalized(&root.join("asset.txt")),
            "v1\n",
            "主工作区不能被 worktree 的改动影响"
        );

        assert_eq!(merge_branch(&root, branch).unwrap(), MergeOutcome::Merged);
        assert_eq!(normalized(&root.join("asset.txt")), "v2\n");
        assert_eq!(current_branch(&root).unwrap(), base_branch);
        remove_worktree(&root, &wt, branch);
        assert!(!wt.exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn merge_conflict_aborts_and_keeps_working_tree() {
        let root = tmp("conflict");
        init_with_file(&root);
        let base = head_commit(&root).unwrap();
        let branch = "geese/t2";
        let wt = root.join(".geese/workspaces/t2");
        create_worktree(&root, &wt, branch, &base).unwrap();

        fs::write(wt.join("asset.txt"), "branch\n").unwrap();
        commit_all(&wt, "branch 改动").unwrap();

        // 主工作区同时改同一文件并提交 → 合并冲突
        fs::write(root.join("asset.txt"), "main\n").unwrap();
        commit_all(&root, "main 改动").unwrap();

        match merge_branch(&root, branch).unwrap() {
            MergeOutcome::Conflict { files, .. } => {
                assert_eq!(files, vec!["asset.txt".to_string()]);
                assert_eq!(
                    fs::read_to_string(root.join("asset.txt"))
                        .unwrap()
                        .replace("\r\n", "\n"),
                    "main\n",
                    "冲突时要中止 merge，不改主工作区"
                );
                assert!(is_clean(&root).unwrap());
            }
            other => panic!("应冲突，实际 {other:?}"),
        }
        remove_worktree(&root, &wt, branch);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn clean_check_detects_dirty_tree() {
        let root = tmp("dirty");
        init_with_file(&root);
        assert!(is_clean(&root).unwrap());
        fs::write(root.join("asset.txt"), "changed\n").unwrap();
        assert!(!is_clean(&root).unwrap());
        fs::remove_dir_all(&root).ok();
    }
}
