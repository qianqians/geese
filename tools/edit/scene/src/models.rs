//! 模型条目类型：拖拽到视口的 payload 与模型扩展名判定。
//!
//! 资源列表的扫描统一在 `resources` 模块；这里只保留拖拽 payload 与扩展名判断。

use std::path::{Path, PathBuf};

/// 一个可选模型（左栏资源列表拖到中间视口的 payload）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEntry {
    /// 模型文件绝对路径。
    pub path: PathBuf,
    /// 相对工作目录的展示路径（`/` 分隔）。
    pub label: String,
}

impl ModelEntry {
    /// 显示用的短名（文件名）。
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.label.clone())
    }
}

/// 是否是模型文件（`.gltf` / `.glb`，大小写不敏感）。
pub fn is_model_file(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("gltf") | Some("glb")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_file_extension_is_case_insensitive() {
        assert!(is_model_file(Path::new("a/b.glb")));
        assert!(is_model_file(Path::new("a/b.GLB")));
        assert!(is_model_file(Path::new("a/b.gltf")));
        assert!(!is_model_file(Path::new("a/b.png")));
        assert!(!is_model_file(Path::new("a/bglb")));
    }

    #[test]
    fn model_entry_file_name_falls_back_to_label() {
        let entry = ModelEntry {
            path: PathBuf::new(),
            label: "assets/models/hero.glb".into(),
        };
        assert_eq!(entry.file_name(), "assets/models/hero.glb");
    }
}
