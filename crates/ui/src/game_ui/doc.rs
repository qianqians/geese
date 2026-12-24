//! `.ui.json` UI 文档：序列化格式 ↔ [`HudOverlay`] / Widget。
//!
//! 一个文件 = 一个 HUD 层（`HudOverlay`），放在 `<project>/assets/ui/*.ui.json`。
//! 运行时按文件名排序加载全部文档（只读、缺省值补齐、未知字段/版本报错跳过该文件）。
//!
//! ```json
//! {
//!   "version": 1,
//!   "name": "hud",
//!   "widgets": [
//!     { "type": "label", "id": "title", "text": "Geese",
//!       "font_size": 24.0,
//!       "layout": { "anchor": "top_left", "offset_x": 20.0, "offset_y": 20.0, "width": 300.0, "height": 40.0 } },
//!     { "type": "progress_bar", "id": "hp", "value": 0.7 }
//!   ]
//! }
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::hud::HudOverlay;
use super::layout::{Anchor, Layout};
use super::widget::{Button, Image, Label, Panel, ProgressBar, UvRect, Widget};

/// 当前 UI 文档格式版本。
pub const UI_FORMAT_VERSION: u32 = 1;
/// 工程里的 UI 文档目录（相对工程根）。
pub const UI_DIR: &str = "assets/ui";
/// UI 文档扩展名（复合后缀）。
pub const UI_EXTENSION: &str = ".ui.json";

/// 一份 UI 文档 = 一个 HUD 层。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiDocument {
    pub version: u32,
    /// HUD 层名；省略时由文件名决定（`hud.ui.json` → `hud`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub widgets: Vec<WidgetDoc>,
}

/// 控件文档（按 `"type"` 字段区分）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WidgetDoc {
    Label {
        id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_size: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<LayoutDoc>,
    },
    Button {
        id: String,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_size: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bg_color: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hover_color: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        press_color: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_color: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<LayoutDoc>,
    },
    ProgressBar {
        id: String,
        #[serde(default)]
        value: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill_color: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bg_color: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border_color: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<LayoutDoc>,
    },
    Image {
        id: String,
        /// 外部纹理句柄（当前运行时按白像素 + tint 占位渲染）。
        #[serde(default)]
        texture: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uv: Option<UvDoc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tint: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<LayoutDoc>,
    },
    Panel {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bg_color: Option<[f32; 4]>,
        /// 省略时保留默认边框色（当前不能显式关闭边框）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border_color: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border_thickness: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<LayoutDoc>,
        #[serde(default)]
        children: Vec<WidgetDoc>,
    },
}

/// 布局文档：锚点 + 偏移 + 尺寸（逻辑像素）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LayoutDoc {
    pub anchor: AnchorDoc,
    pub offset_x: f32,
    pub offset_y: f32,
    pub width: f32,
    pub height: f32,
}

impl Default for LayoutDoc {
    fn default() -> Self {
        Self {
            anchor: AnchorDoc::TopLeft,
            offset_x: 0.0,
            offset_y: 0.0,
            width: 100.0,
            height: 40.0,
        }
    }
}

impl LayoutDoc {
    pub fn to_layout(&self) -> Layout {
        Layout::new(
            self.anchor.to_anchor(),
            self.offset_x,
            self.offset_y,
            self.width,
            self.height,
        )
    }
}

/// JSON 里的锚点写法（snake_case）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorDoc {
    #[default]
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl AnchorDoc {
    pub fn to_anchor(self) -> Anchor {
        match self {
            AnchorDoc::TopLeft => Anchor::TopLeft,
            AnchorDoc::TopCenter => Anchor::TopCenter,
            AnchorDoc::TopRight => Anchor::TopRight,
            AnchorDoc::CenterLeft => Anchor::CenterLeft,
            AnchorDoc::Center => Anchor::Center,
            AnchorDoc::CenterRight => Anchor::CenterRight,
            AnchorDoc::BottomLeft => Anchor::BottomLeft,
            AnchorDoc::BottomCenter => Anchor::BottomCenter,
            AnchorDoc::BottomRight => Anchor::BottomRight,
        }
    }
}

/// UV 矩形文档。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UvDoc {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

impl Default for UvDoc {
    fn default() -> Self {
        Self {
            u0: 0.0,
            v0: 0.0,
            u1: 1.0,
            v1: 1.0,
        }
    }
}

impl UvDoc {
    pub fn to_uv_rect(self) -> UvRect {
        UvRect {
            u0: self.u0,
            v0: self.v0,
            u1: self.u1,
            v1: self.v1,
        }
    }
}

impl UiDocument {
    /// 解析并校验版本；未知字段/版本报错。
    pub fn from_json(json: &str) -> Result<Self, String> {
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|e| format!("解析 UI 文档失败: {e}"))?;
        validate_widget_values(&value)?;
        let doc: Self =
            serde_json::from_value(value).map_err(|e| format!("解析 UI 文档失败: {e}"))?;
        if doc.version != UI_FORMAT_VERSION {
            return Err(format!(
                "不支持的 UI 文档版本 {}（当前支持 {}）",
                doc.version, UI_FORMAT_VERSION
            ));
        }
        Ok(doc)
    }

    /// 转成可运行的 HUD 层；`default_name` 在文档没有 `name` 时使用。
    pub fn to_overlay(&self, default_name: &str) -> HudOverlay {
        let mut overlay =
            HudOverlay::new(self.name.clone().unwrap_or_else(|| default_name.to_string()));
        for widget in &self.widgets {
            overlay.add_widget(widget.to_widget());
        }
        overlay
    }
}

impl WidgetDoc {
    /// 转成运行时 Widget。
    pub fn to_widget(&self) -> Box<dyn Widget> {
        match self {
            WidgetDoc::Label {
                id,
                text,
                font_size,
                color,
                layout,
            } => {
                let mut widget = Label::new(id.clone(), text.clone());
                if let Some(size) = font_size {
                    widget.font_size = *size;
                }
                if let Some(color) = color {
                    widget.color = *color;
                }
                if let Some(layout) = layout {
                    widget.layout = layout.to_layout();
                }
                Box::new(widget)
            }
            WidgetDoc::Button {
                id,
                label,
                font_size,
                bg_color,
                hover_color,
                press_color,
                text_color,
                layout,
            } => {
                let mut widget = Button::new(id.clone(), label.clone());
                if let Some(size) = font_size {
                    widget.font_size = *size;
                }
                if let Some(color) = bg_color {
                    widget.bg_color = *color;
                }
                if let Some(color) = hover_color {
                    widget.hover_color = *color;
                }
                if let Some(color) = press_color {
                    widget.press_color = *color;
                }
                if let Some(color) = text_color {
                    widget.text_color = *color;
                }
                if let Some(layout) = layout {
                    widget.layout = layout.to_layout();
                }
                Box::new(widget)
            }
            WidgetDoc::ProgressBar {
                id,
                value,
                fill_color,
                bg_color,
                border_color,
                layout,
            } => {
                let mut widget = ProgressBar::new(id.clone());
                widget.value = value.clamp(0.0, 1.0);
                if let Some(color) = fill_color {
                    widget.fill_color = *color;
                }
                if let Some(color) = bg_color {
                    widget.bg_color = *color;
                }
                if let Some(color) = border_color {
                    widget.border_color = *color;
                }
                if let Some(layout) = layout {
                    widget.layout = layout.to_layout();
                }
                Box::new(widget)
            }
            WidgetDoc::Image {
                id,
                texture,
                uv,
                tint,
                layout,
            } => {
                let mut widget = Image::new(id.clone(), *texture);
                if let Some(uv) = uv {
                    widget.uv = uv.to_uv_rect();
                }
                if let Some(tint) = tint {
                    widget.tint = *tint;
                }
                if let Some(layout) = layout {
                    widget.layout = layout.to_layout();
                }
                Box::new(widget)
            }
            WidgetDoc::Panel {
                id,
                bg_color,
                border_color,
                border_thickness,
                layout,
                children,
            } => {
                let mut widget = Panel::new(id.clone());
                if let Some(color) = bg_color {
                    widget.bg_color = *color;
                }
                if let Some(color) = border_color {
                    widget.border_color = Some(*color);
                }
                if let Some(thickness) = border_thickness {
                    widget.border_thickness = *thickness;
                }
                if let Some(layout) = layout {
                    widget.layout = layout.to_layout();
                }
                for child in children {
                    widget.add_child(child.to_widget());
                }
                Box::new(widget)
            }
        }
    }
}

/// 内部 tagged enum 不会检查未知字段，这里手动把控件对象的键名收紧，
/// 避免拼写错误静默生效（与 `deny_unknown_fields` 的严格度对齐）。
fn validate_widget_values(value: &serde_json::Value) -> Result<(), String> {
    let Some(root) = value.as_object() else {
        return Err("UI 文档根必须是 JSON 对象".to_string());
    };
    if let Some(widgets) = root.get("widgets") {
        let Some(list) = widgets.as_array() else {
            return Err("widgets 必须是数组".to_string());
        };
        for widget in list {
            validate_widget_value(widget)?;
        }
    }
    Ok(())
}

fn validate_widget_value(value: &serde_json::Value) -> Result<(), String> {
    let Some(obj) = value.as_object() else {
        return Err("控件必须是 JSON 对象".to_string());
    };
    let Some(kind) = obj.get("type").and_then(|v| v.as_str()) else {
        return Err("控件缺少字符串字段 `type`".to_string());
    };
    let allowed: &[&str] = match kind {
        "label" => &["type", "id", "text", "font_size", "color", "layout"],
        "button" => &[
            "type", "id", "label", "font_size", "bg_color", "hover_color", "press_color",
            "text_color", "layout",
        ],
        "progress_bar" => &[
            "type", "id", "value", "fill_color", "bg_color", "border_color", "layout",
        ],
        "image" => &["type", "id", "texture", "uv", "tint", "layout"],
        "panel" => &[
            "type", "id", "bg_color", "border_color", "border_thickness", "layout",
            "children",
        ],
        other => return Err(format!("未知的控件类型 `{other}`")),
    };
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("`{kind}` 控件有未知字段 `{key}`"));
        }
    }
    if let Some(layout) = obj.get("layout").filter(|v| !v.is_null()) {
        let Some(layout) = layout.as_object() else {
            return Err(format!("`{kind}.layout` 必须是数组对象"));
        };
        for key in layout.keys() {
            if !matches!(
                key.as_str(),
                "anchor" | "offset_x" | "offset_y" | "width" | "height"
            ) {
                return Err(format!("`{kind}.layout` 有未知字段 `{key}`"));
            }
        }
    }
    if kind == "image" {
        if let Some(uv) = obj.get("uv").filter(|v| !v.is_null()) {
            let Some(uv) = uv.as_object() else {
                return Err("`image.uv` 必须是对象".to_string());
            };
            for key in uv.keys() {
                if !matches!(key.as_str(), "u0" | "v0" | "u1" | "v1") {
                    return Err(format!("`image.uv` 有未知字段 `{key}`"));
                }
            }
        }
    }
    if kind == "panel" {
        if let Some(children) = obj.get("children") {
            let Some(children) = children.as_array() else {
                return Err("`panel.children` 必须是数组".to_string());
            };
            for child in children {
                validate_widget_value(child)?;
            }
        }
    }
    Ok(())
}

/// 扫描 `<project>/assets/ui/*.ui.json`（按文件名排序），解析为 UI 文档列表。
///
/// 单个文件读取/解析失败只记日志并跳过；没有该目录时返回空列表。
pub fn load_project_ui(project_root: &Path) -> Vec<UiDocument> {
    let dir = project_root.join(UI_DIR);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(UI_EXTENSION))
        })
        .collect();
    files.sort();

    let mut docs = Vec::new();
    for path in files {
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                log::error!("[ui] 读取 {} 失败：{err}", path.display());
                continue;
            }
        };
        match UiDocument::from_json(&text) {
            Ok(mut doc) => {
                if doc.name.is_none() {
                    let stem = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("ui")
                        .trim_end_matches(UI_EXTENSION)
                        .to_string();
                    doc.name = Some(stem);
                }
                docs.push(doc);
            }
            Err(err) => log::error!("[ui] 跳过 {}：{err}", path.display()),
        }
    }
    docs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_document_and_builds_overlay() {
        let json = r#"{
            "version": 1,
            "name": "hud",
            "widgets": [
                { "type": "label", "id": "title", "text": "HP", "font_size": 20.0,
                  "layout": { "anchor": "top_left", "offset_x": 12.0, "offset_y": 8.0, "width": 120.0, "height": 24.0 } },
                { "type": "progress_bar", "id": "hp", "value": 1.5 },
                { "type": "button", "id": "ok", "label": "OK" },
                { "type": "panel", "id": "panel", "children": [
                    { "type": "label", "id": "inner", "text": "inside" }
                ] }
            ]
        }"#;
        let doc = UiDocument::from_json(json).unwrap();
        assert_eq!(doc.name.as_deref(), Some("hud"));
        assert_eq!(doc.widgets.len(), 4);
        let overlay = doc.to_overlay("fallback");
        assert_eq!(overlay.name, "hud");
        assert_eq!(overlay.len(), 4);
        assert!(overlay.find_widget("title").is_some());
        assert!(overlay.find_widget("panel").is_some());
    }

    #[test]
    fn rejects_unknown_version_field_and_type() {
        assert!(UiDocument::from_json(r#"{ "version": 99, "widgets": [] }"#).is_err());
        assert!(UiDocument::from_json(r#"{ "version": 1, "widgets": [], "bogus": 1 }"#).is_err());
        assert!(UiDocument::from_json(
            r#"{ "version": 1, "widgets": [ { "type": "chart", "id": "x" } ] }"#
        )
        .is_err());
        assert!(UiDocument::from_json(
            r#"{ "version": 1, "widgets": [ { "type": "label", "id": "x", "text": "a", "nope": 1 } ] }"#
        )
        .is_err());
    }

    #[test]
    fn document_roundtrips() {
        let json = r#"{
            "version": 1,
            "name": "hud",
            "widgets": [
                { "type": "label", "id": "t", "text": "hello", "font_size": 18.0 },
                { "type": "image", "id": "i", "texture": 3, "uv": { "u0": 0.0, "v0": 0.0, "u1": 0.5, "v1": 0.5 } }
            ]
        }"#;
        let doc = UiDocument::from_json(json).unwrap();
        let reserialized = serde_json::to_string(&doc).unwrap();
        assert_eq!(UiDocument::from_json(&reserialized).unwrap(), doc);
    }

    #[test]
    fn load_project_ui_reads_sorted_files_and_skips_bad() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("ui_docs_load");
        let _ = fs::remove_dir_all(&root);
        let dir = root.join(UI_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("b.ui.json"),
            r#"{ "version": 1, "widgets": [ { "type": "label", "id": "b", "text": "B" } ] }"#,
        )
        .unwrap();
        fs::write(
            dir.join("a.ui.json"),
            r#"{ "version": 1, "widgets": [ { "type": "label", "id": "a", "text": "A" } ] }"#,
        )
        .unwrap();
        fs::write(dir.join("broken.ui.json"), "{ not json").unwrap();
        fs::write(dir.join("notes.txt"), "ignored").unwrap();

        let docs = load_project_ui(&root);
        assert_eq!(docs.len(), 2, "坏文件跳过、非 .ui.json 忽略");
        assert_eq!(docs[0].name.as_deref(), Some("a"));
        assert_eq!(docs[1].name.as_deref(), Some("b"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_ui_dir_is_empty() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("ui_docs_missing");
        let _ = fs::remove_dir_all(&root);
        assert!(load_project_ui(&root).is_empty());
    }
}
