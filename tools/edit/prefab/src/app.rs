//! Prefab 编辑器：左侧 Prefab 文件列表、中间节点树与节点表单、右侧 JSON 全文。
//!
//! `.prefab.json` 是唯一真源：表单改动通过 `prefab_edit` 写回 JSON 文本，保存前做
//! 结构/语义校验；新建/保存时顺带补齐 `.prefab.json.meta`，场景编辑器可立即按 UUID 引用。

use std::path::{Path, PathBuf};

use agent_panel::AgentPanel;
use edit_prefs::Prefs;
use egui::{Align, Color32, Layout, RichText};
use scene::prefab_manifest::PrefabOverrides;
use serde_json::Value;

use crate::prefab_edit::{self, NewNodeKind, NodeEdit, NodeRow};

const PREFS_APP: &str = "prefab-editor";
const PREFS_KEY: &str = "prefab";

const DIM: Color32 = Color32::from_rgb(0x8b, 0x8b, 0x98);
const ERR: Color32 = Color32::from_rgb(0xff, 0x6b, 0x6b);
const ACCENT: Color32 = Color32::from_rgb(0x4f, 0x8c, 0xff);
const WARN: Color32 = Color32::from_rgb(0xff, 0xb4, 0x54);

enum Action {
    Open(PathBuf),
    NewFile,
    Save,
    Reload,
    Format,
    RefreshList,
    Select(usize),
    Add(NewNodeKind),
    Delete(usize),
    Edit { index: usize, edit: NodeEdit },
}

pub struct PrefabApp {
    workdir: PathBuf,
    prefs: Prefs,
    files: Vec<PathBuf>,
    path: Option<PathBuf>,
    text: String,
    saved_text: String,
    error: Option<String>,
    status: Option<String>,
    selected: Option<usize>,
    agent: AgentPanel,
    show_agent: bool,
}

impl PrefabApp {
    pub fn new(workdir: PathBuf) -> Self {
        let prefs = Prefs::load_in(&workdir, PREFS_APP);
        let agent = AgentPanel::new(workdir.clone());
        let files = prefab_edit::scan_prefabs(&workdir);
        Self {
            workdir,
            prefs,
            files,
            path: None,
            text: String::new(),
            saved_text: String::new(),
            error: None,
            status: None,
            selected: None,
            agent,
            show_agent: false,
        }
    }

    pub fn startup(&mut self) {
        if let Some(entry) = self.prefs.last_existing(PREFS_KEY) {
            let path = entry.path.clone();
            if path.is_file() {
                self.open_file(path);
                return;
            }
        }
        self.reload_files();
    }

    fn reload_files(&mut self) {
        self.files = prefab_edit::scan_prefabs(&self.workdir);
        self.status = Some(format!("Prefab 文件 {} 个", self.files.len()));
    }

    fn display_name(&self, path: &Path) -> String {
        path.strip_prefix(&self.workdir)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn open_file(&mut self, path: PathBuf) {
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                self.saved_text = text.clone();
                self.text = text;
                self.path = Some(path.clone());
                self.error = None;
                self.status = Some(format!("已打开 {}", self.display_name(&path)));
                self.selected = prefab_edit::tree_rows(&self.text)
                    .ok()
                    .and_then(|rows| rows.first().map(|row| row.index));
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.prefs.set(PREFS_KEY, name, &path);
            }
            Err(err) => {
                self.error = Some(format!("读取 {} 失败：{err}", path.display()));
            }
        }
    }

    fn ensure_meta(path: &Path) {
        let meta_path = asset::meta::meta_path_for(path);
        if meta_path.is_file() {
            return;
        }
        if let Err(err) = asset::meta::create_meta_for(path) {
            log::warn!("[prefab-editor] 创建 {} 的 .meta 失败：{err}", path.display());
        }
    }

    fn write_to(&mut self, path: PathBuf) {
        let normalized = match prefab_edit::normalize(&self.text) {
            Ok(text) => text,
            Err(err) => {
                self.error = Some(format!("保存失败：{err}"));
                return;
            }
        };
        match prefab_edit::validate_prefab(&normalized) {
            Ok(issues) if !issues.is_empty() => {
                self.error = Some(format!("保存被拒绝（清单校验未通过）：{}", issues.join("；")));
                return;
            }
            Err(err) => {
                self.error = Some(format!("保存失败：{err}"));
                return;
            }
            Ok(_) => {}
        }
        if let Err(err) = std::fs::write(&path, &normalized) {
            self.error = Some(format!("写入 {} 失败：{err}", path.display()));
            return;
        }
        Self::ensure_meta(&path);
        self.text = normalized.clone();
        self.saved_text = normalized;
        self.path = Some(path.clone());
        self.error = None;
        self.status = Some(format!("已保存 {}", self.display_name(&path)));
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        self.prefs.set(PREFS_KEY, name, &path);
        self.reload_files();
    }

    fn save_now(&mut self) {
        if let Some(path) = self.path.clone() {
            self.write_to(path);
        } else {
            self.save_as();
        }
    }

    fn save_as(&mut self) {
        let dir = self.workdir.join("assets/prefabs");
        let _ = std::fs::create_dir_all(&dir);
        let picked = rfd::FileDialog::new()
            .set_directory(&dir)
            .add_filter("Prefab JSON", &["json"])
            .set_file_name("new.prefab.json")
            .save_file();
        if let Some(mut path) = picked {
            if !path.to_string_lossy().ends_with(".prefab.json") {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "new".to_string());
                let stem = name.trim_end_matches(".json").trim_end_matches(".prefab");
                path.set_file_name(format!("{stem}.prefab.json"));
            }
            self.write_to(path);
        }
    }

    fn new_file(&mut self) {
        let dir = self.workdir.join("assets/prefabs");
        let _ = std::fs::create_dir_all(&dir);
        let picked = rfd::FileDialog::new()
            .set_directory(&dir)
            .add_filter("Prefab JSON", &["json"])
            .set_file_name("new.prefab.json")
            .save_file();
        let Some(mut path) = picked else {
            return;
        };
        if !path.to_string_lossy().ends_with(".prefab.json") {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "new".to_string());
            let stem = name.trim_end_matches(".json").trim_end_matches(".prefab");
            path.set_file_name(format!("{stem}.prefab.json"));
        }
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "new.prefab.json".to_string());
        let prefab_name = file_name
            .trim_end_matches(".prefab.json")
            .trim_end_matches(".json")
            .to_string();
        self.text = prefab_edit::new_prefab_text(&prefab_name);
        self.saved_text = String::new();
        self.path = None;
        self.selected = Some(0);
        self.write_to(path);
    }

    fn is_dirty(&self) -> bool {
        self.path.is_none() && !self.text.is_empty() || self.text != self.saved_text
    }

    pub fn ui(&mut self, ctx: &egui::Context) {
        let save_shortcut = ctx.input_mut(|input| {
            input.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::S,
            ))
        });
        let mut actions: Vec<Action> = Vec::new();

        self.toolbar(ctx, &mut actions);
        self.files_panel(ctx, &mut actions);
        self.nodes_panel(ctx, &mut actions);
        if self.show_agent {
            egui::SidePanel::right("prefab_agent")
                .resizable(true)
                .default_width(340.0)
                .width_range(260.0..=720.0)
                .show(ctx, |ui| self.agent.ui(ui));
        }
        self.json_panel(ctx, &mut actions);

        if save_shortcut {
            actions.push(Action::Save);
        }
        self.apply_actions(actions);
    }

    fn toolbar(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        egui::TopBottomPanel::top("prefab_toolbar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("prefab-editor").strong().color(ACCENT));
                ui.separator();
                ui.label(RichText::new(self.path.as_deref().map(|p| self.display_name(p)).unwrap_or_else(|| "未命名.prefab.json".to_string())).strong());
                if self.is_dirty() {
                    ui.label(RichText::new("● 未保存").color(WARN));
                } else if self.path.is_some() {
                    ui.label(RichText::new("已保存").color(DIM));
                }
                ui.separator();
                if ui.button("新建").clicked() {
                    actions.push(Action::NewFile);
                }
                if ui.button("保存").clicked() {
                    actions.push(Action::Save);
                }
                if ui.button("重新载入").clicked() {
                    actions.push(Action::Reload);
                }
                if ui.button("格式化").clicked() {
                    actions.push(Action::Format);
                }
                if ui.button("刷新列表").clicked() {
                    actions.push(Action::RefreshList);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("AI 助手").clicked() {
                        self.show_agent = !self.show_agent;
                    }
                    ui.label(
                        RichText::new(format!("工作目录 {}", self.workdir.display()))
                            .color(DIM),
                    );
                });
            });
        });
        egui::TopBottomPanel::bottom("prefab_status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if let Some(error) = &self.error {
                    ui.label(RichText::new(error).color(ERR));
                } else if let Some(status) = &self.status {
                    ui.label(RichText::new(status).color(DIM));
                } else {
                    ui.label(RichText::new("编辑 assets/prefabs/*.prefab.json").color(DIM));
                }
            });
        });
    }

    fn files_panel(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        egui::SidePanel::left("prefab_files")
            .resizable(true)
            .default_width(220.0)
            .width_range(160.0..=420.0)
            .show(ctx, |ui| {
                ui.label(RichText::new("Prefab 文件").strong());
                ui.separator();
                if self.files.is_empty() {
                    ui.label(RichText::new("assets/prefabs 下还没有 .prefab.json").small().color(DIM));
                }
                let selected_path = self.path.clone();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for file in &self.files {
                            let label = self.display_name(file);
                            let selected = selected_path.as_deref() == Some(file.as_path());
                            if ui.selectable_label(selected, label).clicked() {
                                actions.push(Action::Open(file.clone()));
                            }
                        }
                    });
                ui.separator();
                if ui.button("新建 Prefab…").clicked() {
                    actions.push(Action::NewFile);
                }
                ui.label(
                    RichText::new("保存时自动补 .meta；场景编辑器用 UUID 引用 Prefab。")
                        .small()
                        .color(DIM),
                );
            });
    }

    fn nodes_panel(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        egui::SidePanel::left("prefab_nodes")
            .resizable(true)
            .default_width(430.0)
            .width_range(300.0..=720.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("节点").strong());
                    ui.label(RichText::new(format!("{}", prefab_edit::tree_rows(&self.text).map(|r| r.len()).unwrap_or(0))).small().color(DIM));
                });
                ui.separator();
                if self.text.trim().is_empty() {
                    ui.label(RichText::new("打开或新建一个 .prefab.json").color(DIM));
                    return;
                }
                let parsed = match serde_json::from_str::<Value>(&self.text) {
                    Ok(value) => value,
                    Err(_) => {
                        ui.label(RichText::new("JSON 解析失败；先在右侧修好 JSON").color(ERR));
                        return;
                    }
                };
                let rows = prefab_edit::tree_rows(&self.text).unwrap_or_default();

                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("+ 组").clicked() {
                        actions.push(Action::Add(NewNodeKind::Group));
                    }
                    if ui.small_button("+ 方块").clicked() {
                        actions.push(Action::Add(NewNodeKind::Procedural("cube".into())));
                    }
                    if ui.small_button("+ 球").clicked() {
                        actions.push(Action::Add(NewNodeKind::Procedural("sphere".into())));
                    }
                    if ui.small_button("+ 模型引用").clicked() {
                        actions.push(Action::Add(NewNodeKind::ModelRef));
                    }
                    if ui.small_button("+ 嵌套 Prefab").clicked() {
                        actions.push(Action::Add(NewNodeKind::NestedPrefab));
                    }
                    if let Some(index) = self.selected {
                        if ui.small_button("删除选中").clicked() {
                            actions.push(Action::Delete(index));
                        }
                    }
                });
                ui.label(RichText::new("新增节点挂在当前选中节点下；未选中时作为根节点。").small().color(DIM));
                ui.separator();

                egui::ScrollArea::vertical()
                    .id_salt("prefab_tree_scroll")
                    .max_height(210.0)
                    .show(ui, |ui| {
                        for row in &rows {
                            let indent = "  ".repeat(row.depth);
                            let root_mark = if row.is_root { "◆ " } else { "· " };
                            let label = format!("{indent}{root_mark}{}  [{}]", row.name, row.kind);
                            let selected = self.selected == Some(row.index);
                            if ui.selectable_label(selected, label).clicked() {
                                actions.push(Action::Select(row.index));
                            }
                        }
                    });
                ui.separator();

                let Some(selected) = self.selected else {
                    ui.label(RichText::new("在节点树里选一个节点编辑属性").color(DIM));
                    return;
                };
                let Some(node) = parsed.get("nodes").and_then(Value::as_array).and_then(|n| n.get(selected)) else {
                    self.selected = None;
                    ui.label(RichText::new("选中的节点已不存在").color(DIM));
                    return;
                };

                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    self.node_form(ui, selected, node, &rows, actions);
                });
            });
    }

    fn node_form(
        &self,
        ui: &mut egui::Ui,
        index: usize,
        node: &Value,
        rows: &[NodeRow],
        actions: &mut Vec<Action>,
    ) {
        ui.label(RichText::new(format!("节点 #{index}")).strong().small());

        // 名称
        let mut name = node.get("name").and_then(Value::as_str).unwrap_or("").to_string();
        ui.horizontal(|ui| {
            ui.label("名称");
            if ui.add(egui::TextEdit::singleline(&mut name).desired_width(200.0)).changed() {
                actions.push(Action::Edit { index, edit: NodeEdit::Name(name) });
            }
        });

        // 父级
        let current_parent = rows.iter().find(|row| row.index == index).and_then(|row| row.parent);
        let selected_parent_label = current_parent
            .and_then(|parent| rows.iter().find(|row| row.index == parent))
            .map(|row| format!("{} (#{})", row.name, row.index))
            .unwrap_or_else(|| "根节点".to_string());
        ui.horizontal(|ui| {
            ui.label("父级");
            egui::ComboBox::from_id_salt("prefab_node_parent")
                .selected_text(selected_parent_label)
                .width(170.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(current_parent.is_none(), "根节点").clicked() {
                        actions.push(Action::Edit { index, edit: NodeEdit::Parent(None) });
                    }
                    for row in rows {
                        if row.index == index || is_descendant_row(rows, row.index, index) {
                            continue;
                        }
                        if ui
                            .selectable_label(
                                current_parent == Some(row.index),
                                format!("{} (#{})", row.name, row.index),
                            )
                            .clicked()
                        {
                            actions.push(Action::Edit {
                                index,
                                edit: NodeEdit::Parent(Some(row.index)),
                            });
                        }
                    }
                });
        });

        // 变换
        ui.add_space(4.0);
        ui.label(RichText::new("变换").strong().small());
        let mut tf = prefab_edit::node_transform(node);
        let mut tf_changed = false;
        egui::Grid::new("prefab_node_transform")
            .num_columns(4)
            .spacing([6.0, 4.0])
            .show(ui, |ui| {
                ui.label("");
                ui.label(RichText::new("X").small().color(DIM));
                ui.label(RichText::new("Y").small().color(DIM));
                ui.label(RichText::new("Z").small().color(DIM));
                ui.end_row();
                for (label, values, speed) in [
                    ("位置", &mut tf.translation, 0.05f32),
                    ("旋转°", &mut tf.rotation, 0.5f32),
                    ("缩放", &mut tf.scale, 0.05f32),
                ] {
                    ui.label(label);
                    for value in values.iter_mut() {
                        if ui
                            .add(egui::DragValue::new(value).speed(speed).fixed_decimals(3))
                            .changed()
                        {
                            tf_changed = true;
                        }
                    }
                    ui.end_row();
                }
            });
        if tf_changed {
            actions.push(Action::Edit { index, edit: NodeEdit::Transform(tf) });
            return;
        }

        // 几何类型
        ui.add_space(4.0);
        ui.label(RichText::new("几何").strong().small());
        let mesh = node.get("mesh");
        let prefab_ref = node.get("prefab_ref").and_then(Value::as_str);
        let kind = if prefab_ref.is_some() {
            "nested"
        } else if mesh.and_then(|m| m.get("type")).and_then(Value::as_str) == Some("model_ref") {
            "model"
        } else if mesh.is_some() {
            "procedural"
        } else {
            "group"
        };
        let kind_label = match kind {
            "nested" => "嵌套 Prefab",
            "model" => "模型引用",
            "procedural" => "程序化网格",
            _ => "组（无网格）",
        };
        ui.horizontal(|ui| {
            ui.label("类型");
            egui::ComboBox::from_id_salt("prefab_geometry_kind")
                .selected_text(kind_label)
                .width(170.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(kind == "group", "组（无网格）").clicked() && kind != "group" {
                        actions.push(Action::Edit { index, edit: NodeEdit::ClearGeometry });
                    }
                    if ui.selectable_label(kind == "procedural", "程序化网格").clicked() && kind != "procedural" {
                        actions.push(Action::Edit {
                            index,
                            edit: NodeEdit::Procedural {
                                object_type: "cube".into(),
                                color: [0.6, 0.6, 0.65],
                                dimensions: [1.0, 1.0, 1.0],
                            },
                        });
                    }
                    if ui.selectable_label(kind == "model", "模型引用").clicked() && kind != "model" {
                        actions.push(Action::Edit {
                            index,
                            edit: NodeEdit::ModelRef {
                                model_uuid: String::new(),
                                mesh_name: None,
                            },
                        });
                    }
                    if ui.selectable_label(kind == "nested", "嵌套 Prefab").clicked() && kind != "nested" {
                        actions.push(Action::Edit {
                            index,
                            edit: NodeEdit::PrefabRef(Some(String::new())),
                        });
                    }
                });
        });

        match kind {
            "procedural" => {
                let mesh = mesh.unwrap_or(&Value::Null);
                let mut object_type = mesh
                    .get("object_type")
                    .and_then(Value::as_str)
                    .unwrap_or("cube")
                    .to_string();
                let mut color = read_vec3(mesh.get("color"), [0.6, 0.6, 0.65]);
                let mut dimensions = read_vec3(mesh.get("dimensions"), [1.0, 1.0, 1.0]);
                let mut changed = false;
                ui.horizontal(|ui| {
                    ui.label("网格");
                    egui::ComboBox::from_id_salt("prefab_proc_type")
                        .selected_text(object_type.clone())
                        .show_ui(ui, |ui| {
                            for option in ["plane", "cube", "sphere", "cylinder"] {
                                if ui
                                    .selectable_value(&mut object_type, option.to_string(), option)
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label("颜色");
                    if ui.color_edit_button_rgb(&mut color).changed() {
                        changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("尺寸");
                    for value in dimensions.iter_mut() {
                        if ui
                            .add(egui::DragValue::new(value).speed(0.05).fixed_decimals(3))
                            .changed()
                        {
                            changed = true;
                        }
                    }
                });
                if changed {
                    actions.push(Action::Edit {
                        index,
                        edit: NodeEdit::Procedural {
                            object_type,
                            color,
                            dimensions,
                        },
                    });
                }
            }
            "model" => {
                let mesh = mesh.unwrap_or(&Value::Null);
                let mut uuid = mesh
                    .get("model_uuid")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut mesh_name = mesh
                    .get("mesh_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut changed = false;
                ui.horizontal(|ui| {
                    ui.label("model_uuid");
                    if ui
                        .add(egui::TextEdit::singleline(&mut uuid).desired_width(220.0))
                        .changed()
                    {
                        changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("mesh_name");
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut mesh_name)
                                .desired_width(220.0)
                                .hint_text("可选（空=全部）"),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                });
                if changed {
                    actions.push(Action::Edit {
                        index,
                        edit: NodeEdit::ModelRef {
                            model_uuid: uuid,
                            mesh_name: if mesh_name.trim().is_empty() {
                                None
                            } else {
                                Some(mesh_name)
                            },
                        },
                    });
                }
            }
            "nested" => {
                let mut uuid = prefab_ref.unwrap_or("").to_string();
                let mut changed = false;
                ui.horizontal(|ui| {
                    ui.label("prefab_ref");
                    if ui
                        .add(egui::TextEdit::singleline(&mut uuid).desired_width(220.0))
                        .changed()
                    {
                        changed = true;
                    }
                });
                if changed {
                    actions.push(Action::Edit {
                        index,
                        edit: NodeEdit::PrefabRef(Some(uuid)),
                    });
                }
                ui.label(RichText::new("嵌套实例变换覆写（overrides）").strong().small());
                let overrides = node
                    .get("overrides")
                    .and_then(|value| serde_json::from_value::<PrefabOverrides>(value.clone()).ok())
                    .unwrap_or_default();
                let mut translation = overrides.translation;
                let mut rotation = overrides.rotation;
                let mut scale = overrides.scale;
                let mut ov_changed = false;
                ui.horizontal(|ui| {
                    let mut enabled = translation.is_some();
                    if ui.checkbox(&mut enabled, "平移覆写").changed() {
                        translation = if enabled { Some([0.0; 3]) } else { None };
                        ov_changed = true;
                    }
                    let mut value = translation.unwrap_or([0.0; 3]);
                    if enabled && vec3_edit(ui, &mut value, 0.05) {
                        translation = Some(value);
                        ov_changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    let mut enabled = rotation.is_some();
                    if ui.checkbox(&mut enabled, "旋转覆写").changed() {
                        rotation = if enabled { Some([0.0; 3]) } else { None };
                        ov_changed = true;
                    }
                    let mut value = rotation.unwrap_or([0.0; 3]);
                    if enabled && vec3_edit(ui, &mut value, 0.5) {
                        rotation = Some(value);
                        ov_changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    let mut enabled = scale.is_some();
                    if ui.checkbox(&mut enabled, "缩放覆写").changed() {
                        scale = if enabled { Some([1.0; 3]) } else { None };
                        ov_changed = true;
                    }
                    let mut value = scale.unwrap_or([1.0; 3]);
                    if enabled && vec3_edit(ui, &mut value, 0.05) {
                        scale = Some(value);
                        ov_changed = true;
                    }
                });
                if ov_changed {
                    let value = if translation.is_none() && rotation.is_none() && scale.is_none() {
                        None
                    } else {
                        Some(PrefabOverrides {
                            translation,
                            rotation,
                            scale,
                        })
                    };
                    actions.push(Action::Edit {
                        index,
                        edit: NodeEdit::Overrides(value),
                    });
                }
            }
            _ => {
                ui.label(RichText::new("纯变换组节点（无网格）。").small().color(DIM));
            }
        }
    }

    fn json_panel(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Prefab JSON").strong());
                    ui.label(RichText::new("解析后自动显示节点").small().color(DIM));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("格式化").clicked() {
                            actions.push(Action::Format);
                        }
                    });
                });
                ui.separator();
                let validation = if self.text.trim().is_empty() {
                    Ok(Vec::new())
                } else {
                    prefab_edit::validate_prefab(&self.text)
                };
                match &validation {
                    Err(err) => {
                        ui.label(RichText::new(format!("✖ {err}")).color(ERR).small());
                    }
                    Ok(issues) if !issues.is_empty() => {
                        egui::CollapsingHeader::new(
                            RichText::new(format!("⚠ 校验问题 {} 条", issues.len())).color(WARN),
                        )
                        .default_open(true)
                        .show(ui, |ui| {
                            for issue in issues {
                                ui.label(RichText::new(format!("• {issue}")).color(WARN).small());
                            }
                        });
                    }
                    _ => {
                        ui.label(RichText::new("结构校验通过").small().color(DIM));
                    }
                }
                ui.separator();
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let mut text = std::mem::take(&mut self.text);
                        let rows = text.lines().count().max(1);
                        let line_height = ui.text_style_height(&egui::TextStyle::Monospace);
                        let numbers = (1..=rows)
                            .map(|n| n.to_string())
                            .collect::<Vec<_>>()
                            .join("\n");
                        ui.horizontal_top(|ui| {
                            ui.add_space(4.0);
                            ui.label(RichText::new(numbers).monospace().color(DIM));
                            ui.add_space(2.0);
                            ui.add_sized(
                                [
                                    ui.available_width(),
                                    rows as f32 * line_height + line_height,
                                ],
                                egui::TextEdit::multiline(&mut text)
                                    .code_editor()
                                    .desired_width(f32::INFINITY)
                                    .frame(false),
                            );
                        });
                        self.text = text;
                    });
            });
    }

    fn apply_actions(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Open(path) => self.open_file(path),
                Action::NewFile => self.new_file(),
                Action::Save => self.save_now(),
                Action::Reload => {
                    if let Some(path) = self.path.clone() {
                        self.open_file(path);
                    }
                }
                Action::Format => match prefab_edit::normalize(&self.text) {
                    Ok(text) => {
                        self.text = text;
                        self.error = None;
                        self.status = Some("已格式化".to_string());
                    }
                    Err(err) => self.error = Some(err),
                },
                Action::RefreshList => self.reload_files(),
                Action::Select(index) => self.selected = Some(index),
                Action::Add(kind) => {
                    let parent = self.selected;
                    match prefab_edit::add_node(&self.text, kind, parent) {
                        Ok((text, index)) => {
                            self.text = text;
                            self.selected = Some(index);
                            self.error = None;
                            self.status = Some("已新增节点".to_string());
                        }
                        Err(err) => self.error = Some(err),
                    }
                }
                Action::Delete(index) => match prefab_edit::delete_node(&self.text, index) {
                    Ok(text) => {
                        self.text = text;
                        if self.selected == Some(index) {
                            self.selected = None;
                        } else if let Some(selected) = self.selected {
                            if selected > index {
                                self.selected = Some(selected - 1);
                            }
                        }
                        self.error = None;
                        self.status = Some("已删除节点".to_string());
                    }
                    Err(err) => self.error = Some(err),
                },
                Action::Edit { index, edit } => {
                    match prefab_edit::apply_node_edit(&self.text, index, edit) {
                        Ok(text) => {
                            self.text = text;
                            self.error = None;
                            self.status = Some("节点已更新".to_string());
                        }
                        Err(err) => self.error = Some(err),
                    }
                }
            }
        }
    }
}

fn is_descendant_row(rows: &[NodeRow], candidate: usize, root: usize) -> bool {
    let mut current = rows.iter().find(|row| row.index == candidate).and_then(|row| row.parent);
    while let Some(parent) = current {
        if parent == root {
            return true;
        }
        current = rows.iter().find(|row| row.index == parent).and_then(|row| row.parent);
    }
    false
}

fn read_vec3(value: Option<&Value>, default: [f32; 3]) -> [f32; 3] {
    let Some(items) = value.and_then(Value::as_array) else {
        return default;
    };
    if items.len() < 3 {
        return default;
    }
    let mut out = default;
    for i in 0..3 {
        if let Some(v) = items[i].as_f64() {
            out[i] = v as f32;
        }
    }
    out
}

fn vec3_edit(ui: &mut egui::Ui, values: &mut [f32; 3], speed: f32) -> bool {
    let mut changed = false;
    for value in values.iter_mut() {
        if ui
            .add(egui::DragValue::new(value).speed(speed).fixed_decimals(3))
            .changed()
        {
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefab_app_ui_renders_and_actions_edit_text() {
        let dir = std::env::temp_dir().join(format!(
            "geese-prefab-editor-ui-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets/prefabs")).unwrap();
        let mut app = PrefabApp::new(dir.clone());
        app.text = prefab_edit::new_prefab_text("demo");
        app.selected = Some(0);

        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1360.0, 840.0),
            )),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| app.ui(ctx));
        assert!(!output.shapes.is_empty(), "Prefab 编辑器 UI 应产生绘制内容");

        app.apply_actions(vec![Action::Add(NewNodeKind::Procedural("sphere".into()))]);
        assert_eq!(prefab_edit::tree_rows(&app.text).unwrap().len(), 2);
        let added = app.selected.unwrap();
        app.apply_actions(vec![Action::Edit {
            index: added,
            edit: NodeEdit::Name("Ball".into()),
        }]);
        assert!(app.text.contains("\"Ball\""));
        app.apply_actions(vec![Action::Delete(added)]);
        assert_eq!(prefab_edit::tree_rows(&app.text).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
