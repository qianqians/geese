//! 预览窗口的状态与 egui UI。
//!
//! 左侧是剪辑列表、底部是控制条与状态栏；中央留给 `main.rs` 每帧渲染的模型画面，
//! 这里只画 UI 与空状态提示。相机交互（拖动旋转 / 滚轮缩放）由 `main.rs` 转发。
//!
//! 所有运行数据都在启动时指定的工作目录里：记录写 `<workdir>/.data/`。

use std::path::{Path, PathBuf};
use std::time::Instant;

use agent_panel::AgentPanel;
use avatar::{AnimatedProperty, Interpolation};
use camera::{Camera, CameraMode};
use cgmath::Point3;
use edit_prefs::Prefs;
use egui::Color32;
use render::Light;

use crate::edit;
use crate::model::LoadedModel;

/// 记录文件：`<工作目录>/.data/animation-preview.json`。
const PREFS_APP: &str = "animation-preview";
/// 记录键：上次打开的模型。
const PREFS_KEY: &str = "model";

/// UI 里触发、需要在面板闭包外执行的动作（避免与 `self` 的可变借用打架）。
enum Action {
    OpenDialog,
    SelectClip(usize),
    Seek(f32),
    /// 弹原生对话框选替换源文件。
    OpenSourceDialog,
    /// 把当前选中的子网格换成源文件里这个下标的网格。
    ApplySwap(usize),
    RestoreSelected,
    RestoreAll,
    // ── 动画剪辑编辑 ──
    NewClip,
    DuplicateClip,
    DeleteClip,
    JoinNextClip,
    RenameClip(String),
    SetClipDuration(f32),
    TrimClip { start: f32, end: f32 },
    SetInterpolation(Interpolation),
    AddKeyframe,
    DeleteKeyframe(usize),
    SetKeyTime { index: usize, time: f32 },
    SetKeyValue { index: usize, values: Vec<f32> },
    AddMarker { time: f32, name: String },
    DeleteMarker(usize),
    SetMarker { index: usize, time: f32, name: String },
    SaveSidecar,
    AddChannel {
        node: usize,
        property: AnimatedProperty,
        interpolation: Interpolation,
    },
    DeleteChannel(usize),
    RenameChannel { channel: usize, name: String },
    RebindChannel { channel: usize, node: usize },
}

pub struct PreviewApp {
    model: Option<LoadedModel>,
    /// 启动参数指定的工作目录；记录与文件对话框都围绕它。
    workdir: PathBuf,
    camera: Camera,
    aspect: f32,
    playing: bool,
    /// 拖动时间轴之前的播放状态，松手后恢复。
    resume_after_scrub: Option<bool>,
    /// 加载失败的说明，显示在状态栏。
    error: Option<String>,
    /// 当前选中的子网格（替换目标），默认第 0 个。
    selected_submesh: usize,
    /// 源网格选择窗口是否打开。
    source_picker_open: bool,
    /// 最近一次替换失败的原因，显示在子网格段落下。
    swap_error: Option<String>,
    /// 动画编辑：当前选中的通道 / 关键帧。
    selected_channel: usize,
    selected_key: Option<usize>,
    /// 新事件标记名输入框。
    new_marker_name: String,
    /// 裁剪区间（秒）。
    trim_start: f32,
    trim_end: f32,
    /// sidecar 保存结果提示。
    sidecar_status: Option<String>,
    /// 新建通道选择状态。
    new_channel_node: usize,
    new_channel_property: AnimatedProperty,
    new_channel_interpolation: Interpolation,
    /// 等待二次确认删除的通道下标。
    pending_delete_channel: Option<usize>,
    /// 等待二次确认改绑的 (通道下标, 目标节点下标)。
    pending_rebind_channel: Option<(usize, usize)>,
    /// 最近一次成功改绑的提示（切换剪辑/重开模型时清除）。
    action_notice: Option<String>,
    prefs: Prefs,
    last_frame: Instant,
    pub lights: Vec<Light>,
    pub ambient: [f32; 3],
    /// 内嵌的 AI 后台开发聊天面板（首次展开时才连接/拉起 daemon）。
    agent: AgentPanel,
    show_agent: bool,
}

impl PreviewApp {
    pub fn new(workdir: PathBuf) -> Self {
        let prefs = Prefs::load_in(&workdir, PREFS_APP);
        let agent = AgentPanel::new(workdir.clone());

        Self {
            model: None,
            workdir,
            camera: Camera::new(
                CameraMode::Orbit {
                    yaw: -0.7,
                    pitch: 0.25,
                    focal_point: Point3::new(0.0, 0.0, 0.0),
                    distance: 3.0,
                    min_distance: 0.2,
                    max_distance: 200.0,
                },
                1.0,
            ),
            aspect: 1.0,
            playing: true,
            resume_after_scrub: None,
            error: None,
            selected_submesh: 0,
            source_picker_open: false,
            swap_error: None,
            selected_channel: 0,
            selected_key: None,
            new_marker_name: String::new(),
            trim_start: 0.0,
            trim_end: 0.0,
            sidecar_status: None,
            new_channel_node: 0,
            new_channel_property: AnimatedProperty::Translation,
            new_channel_interpolation: Interpolation::Linear,
            pending_delete_channel: None,
            pending_rebind_channel: None,
            action_notice: None,
            prefs,
            last_frame: Instant::now(),
            lights: vec![
                Light::directional([-0.5, -1.0, -0.4], [1.0, 0.95, 0.9], 1.5),
                Light::point([2.0, 2.0, 2.0], [0.6, 0.6, 1.0], 8.0, 20.0),
                Light::point([-2.0, 0.5, 1.5], [1.0, 0.7, 0.5], 6.0, 20.0),
            ],
            ambient: [0.12, 0.12, 0.15],
            agent,
            show_agent: false,
        }
    }

    /// 启动流程：上次记录的模型（文件仍在）→ 弹窗 → 空状态。
    pub fn startup(&mut self) {
        let recorded = self
            .prefs
            .last_existing(PREFS_KEY)
            .map(|entry| entry.path.clone());

        match recorded {
            Some(path) => self.open_model(&path),
            None => self.open_model_dialog(),
        }
    }

    /// 弹原生文件对话框选模型（初始目录为工作目录）；取消则维持当前状态。
    pub fn open_model_dialog(&mut self) {
        let picked = rfd::FileDialog::new()
            .set_directory(&self.workdir)
            .add_filter("glTF 模型", &["gltf", "glb"])
            .pick_file();
        if let Some(path) = picked {
            self.open_model(&path);
        }
    }

    /// 加载指定模型；成功则记到 prefs 并重新取景，失败只更新状态栏。
    pub fn open_model(&mut self, path: &Path) {
        log::info!("加载模型 {}", path.display());
        match LoadedModel::load(path) {
            Ok(model) => {
                self.frame_camera(&model);
                self.playing = true;
                self.resume_after_scrub = None;
                self.error = None;
                self.selected_submesh = 0;
                self.source_picker_open = false;
                self.swap_error = None;
                let name = model.name.clone();
                self.model = Some(model);
                self.selected_channel = 0;
                self.selected_key = None;
                self.trim_start = 0.0;
                self.trim_end = self.model.as_ref().map(|model| model.duration()).unwrap_or(0.0);
                self.sidecar_status = None;
                self.new_channel_node = 0;
                self.new_channel_property = AnimatedProperty::Translation;
                self.new_channel_interpolation = Interpolation::Linear;
                self.pending_delete_channel = None;
                self.pending_rebind_channel = None;
                self.action_notice = None;
                self.prefs.set(PREFS_KEY, name, path);
            }
            Err(err) => {
                // 记录不覆盖：下次启动还能试同一个路径，或由用户重新选择。
                self.error = Some(format!("加载 {} 失败：{err}", path.display()));
                self.model = None;
            }
        }
    }

    /// 弹原生文件对话框选替换源文件（初始目录为当前模型所在目录）；取消则不动。
    fn open_source_dialog(&mut self) {
        let start_dir = self
            .model
            .as_ref()
            .and_then(|model| model.path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| self.workdir.clone());

        let picked = rfd::FileDialog::new()
            .set_directory(start_dir)
            .add_filter("glTF 模型", &["gltf", "glb"])
            .pick_file();
        let Some(path) = picked else {
            return;
        };

        let Some(model) = &mut self.model else {
            self.swap_error = Some("先加载一个模型".to_string());
            return;
        };
        match model.load_source(&path) {
            Ok(()) => {
                self.source_picker_open = true;
                self.swap_error = None;
            }
            Err(err) => self.swap_error = Some(format!("加载源文件失败: {err}")),
        }
    }

    /// 推进动画（`main.rs` 每帧调用一次）。
    pub fn advance(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;

        if let Some(model) = &mut self.model {
            model.tick(dt, self.playing);
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context) {
        let mut actions: Vec<Action> = Vec::new();

        {
            let app = &mut *self;
            egui::TopBottomPanel::bottom("status")
                .show(ctx, |ui| app.status_bar(ui));
            egui::TopBottomPanel::bottom("controls")
                .show(ctx, |ui| app.controls(ui, &mut actions));
            egui::SidePanel::left("preview_left")
                .default_width(260.0)
                .show(ctx, |ui| app.side_panel(ui, &mut actions));
            if app.show_agent {
                egui::SidePanel::right("animation_agent")
                    .resizable(true)
                    .default_width(360.0)
                    .width_range(280.0..=760.0)
                    .show(ctx, |ui| app.agent.ui(ui));
            }
            egui::SidePanel::right("animation_editor")
                .resizable(true)
                .default_width(380.0)
                .width_range(300.0..=720.0)
                .show(ctx, |ui| app.editor_panel(ui, &mut actions));
            // 中央不画背景，让 main.rs 渲染的 3D 画面透出来。
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
                .show(ctx, |ui| app.empty_hint(ui, &mut actions));
        }

        self.source_picker_window(ctx, &mut actions);
        self.delete_channel_confirm_window(ctx, &mut actions);
        self.rebind_confirm_window(ctx, &mut actions);

        for action in actions {
            match action {
                Action::OpenDialog => self.open_model_dialog(),
                Action::SelectClip(index) => {
                    let mut duration = 0.0;
                    if let Some(model) = &mut self.model {
                        model.select_clip(index);
                        duration = model.duration();
                    }
                    self.selected_channel = 0;
                    self.selected_key = None;
                    self.pending_delete_channel = None;
                    self.pending_rebind_channel = None;
                    self.action_notice = None;
                    self.trim_start = 0.0;
                    self.trim_end = duration;
                    self.playing = true;
                }
                Action::Seek(time) => {
                    if let Some(model) = &mut self.model {
                        model.seek(time);
                    }
                }
                Action::OpenSourceDialog => self.open_source_dialog(),
                Action::ApplySwap(source_object) => {
                    let target = self.selected_submesh;
                    let result = self
                        .model
                        .as_mut()
                        .map(|model| model.apply_swap(target, source_object));
                    match result {
                        Some(Ok(())) => self.swap_error = None,
                        Some(Err(err)) => self.swap_error = Some(err),
                        None => self.swap_error = Some("先加载一个模型".to_string()),
                    }
                }
                Action::RestoreSelected => {
                    let target = self.selected_submesh;
                    if let Some(model) = &mut self.model {
                        model.restore(target);
                    }
                    self.swap_error = None;
                }
                Action::RestoreAll => {
                    if let Some(model) = &mut self.model {
                        model.restore_all();
                    }
                    self.swap_error = None;
                }
                Action::NewClip => {
                    let mut duration = 0.0;
                    if let Some(model) = &mut self.model {
                        let index = edit::add_blank_clip(&mut model.scene.animations, "new_clip");
                        model.mark_clips_edited();
                        model.select_clip(index);
                        duration = model.duration();
                    }
                    self.selected_channel = 0;
                    self.selected_key = None;
                    self.pending_rebind_channel = None;
                    self.action_notice = None;
                    self.trim_start = 0.0;
                    self.trim_end = duration;
                    self.sidecar_status = None;
                    self.error = None;
                    self.playing = true;
                }
                Action::DuplicateClip => {
                    if let Some(model) = &mut self.model {
                        let current = model.current_clip();
                        if let Some(index) = edit::duplicate_clip(&mut model.scene.animations, current) {
                            model.mark_clips_edited();
                            model.select_clip(index);
                            let duration = model.duration();
                            self.selected_channel = 0;
                            self.selected_key = None;
                            self.pending_rebind_channel = None;
                            self.action_notice = None;
                            self.trim_start = 0.0;
                            self.trim_end = duration;
                            self.sidecar_status = None;
                            self.error = None;
                        }
                    }
                    self.playing = true;
                }
                Action::DeleteClip => {
                    let mut duration = 0.0;
                    let mut success = false;
                    if let Some(model) = &mut self.model {
                        let current = model.current_clip();
                        if edit::delete_clip(&mut model.scene.animations, current) {
                            let next = current.min(model.scene.animations.len().saturating_sub(1));
                            model.mark_clips_edited();
                            model.select_clip(next);
                            duration = model.duration();
                            success = true;
                        }
                    }
                    if success {
                        self.selected_channel = 0;
                        self.selected_key = None;
                        self.pending_rebind_channel = None;
                        self.action_notice = None;
                        self.trim_start = 0.0;
                        self.trim_end = duration;
                        self.sidecar_status = None;
                        self.error = None;
                    } else {
                        self.error = Some("至少保留一个剪辑".to_string());
                    }
                    self.playing = true;
                }
                Action::JoinNextClip => {
                    let mut error = None;
                    if let Some(model) = &mut self.model {
                        let current = model.current_clip();
                        let next = current + 1;
                        if next < model.scene.animations.len() {
                            let base = format!("{}_join", edit::clip_name(
                                &model.scene.animations[current],
                                current,
                            ));
                            match edit::join_clips(&mut model.scene.animations, current, next, &base) {
                                Ok(index) => {
                                    model.mark_clips_edited();
                                    model.select_clip(index);
                                    let duration = model.duration();
                                    self.selected_channel = 0;
                                    self.selected_key = None;
                                    self.pending_rebind_channel = None;
                                    self.action_notice = None;
                                    self.trim_start = 0.0;
                                    self.trim_end = duration;
                                    self.sidecar_status = None;
                                }
                                Err(err) => error = Some(err),
                            }
                        }
                    }
                    if let Some(err) = error {
                        self.error = Some(err);
                    } else {
                        self.error = None;
                    }
                    self.playing = true;
                }
                Action::RenameClip(name) => {
                    let mut edit_error = None;
                    if let Some(model) = &mut self.model {
                        let index = model.current_clip();
                        if let Some(clip) = model.scene.animations.get_mut(index) {
                            if let Err(err) = edit::rename_clip(clip, &name) {
                                edit_error = Some(err);
                            } else {
                                model.mark_clips_edited();
                            }
                        }
                    }
                    self.error = edit_error;
                    self.sidecar_status = None;
                }
                Action::SetClipDuration(duration) => {
                    let mut edit_error = None;
                    if let Some(model) = &mut self.model {
                        let index = model.current_clip();
                        if let Some(clip) = model.scene.animations.get_mut(index) {
                            if let Err(err) = edit::set_duration(clip, duration) {
                                edit_error = Some(err);
                            } else {
                                model.mark_clips_edited();
                                self.trim_end = self.trim_end.min(duration);
                            }
                        }
                    }
                    self.error = edit_error;
                    self.sidecar_status = None;
                }
                Action::TrimClip { start, end } => {
                    let mut edit_error = None;
                    if let Some(model) = &mut self.model {
                        let index = model.current_clip();
                        let trimmed = model
                            .scene
                            .animations
                            .get(index)
                            .ok_or_else(|| "当前没有剪辑".to_string())
                            .and_then(|clip| edit::trim_clip(clip, start, end));
                        match trimmed {
                            Ok(clip) => {
                                model.scene.animations[index] = clip;
                                model.mark_clips_edited();
                                self.trim_start = 0.0;
                                self.trim_end = model.duration();
                                self.selected_key = None;
                            }
                            Err(err) => edit_error = Some(err),
                        }
                    }
                    self.error = edit_error;
                    self.sidecar_status = None;
                }
                Action::SetInterpolation(interpolation) => {
                    let mut edit_error = None;
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        if let Some(channel) = model
                            .scene
                            .animations
                            .get_mut(clip_index)
                            .and_then(|clip| clip.channels.get_mut(self.selected_channel))
                        {
                            if let Err(err) = edit::set_interpolation(channel, interpolation) {
                                edit_error = Some(err);
                            } else {
                                model.mark_clips_edited();
                                self.selected_key = None;
                            }
                        }
                    }
                    self.error = edit_error;
                    self.sidecar_status = None;
                }
                Action::AddKeyframe => {
                    let mut edit_error = None;
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        let time = model.time();
                        if let Some(channel) = model
                            .scene
                            .animations
                            .get_mut(clip_index)
                            .and_then(|clip| clip.channels.get_mut(self.selected_channel))
                        {
                            match edit::insert_key(channel, time, None) {
                                Ok(key_index) => {
                                    self.selected_key = Some(key_index);
                                    model.mark_clips_edited();
                                }
                                Err(err) => edit_error = Some(err),
                            }
                        }
                    }
                    self.error = edit_error;
                    self.sidecar_status = None;
                }
                Action::DeleteKeyframe(index) => {
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        let mut removed = false;
                        let mut remaining = 0usize;
                        if let Some(channel) = model
                            .scene
                            .animations
                            .get_mut(clip_index)
                            .and_then(|clip| clip.channels.get_mut(self.selected_channel))
                        {
                            if edit::remove_key(channel, index) {
                                removed = true;
                                remaining = channel.inputs.len();
                            }
                        }
                        if removed {
                            model.mark_clips_edited();
                            self.selected_key = if remaining == 0 {
                                None
                            } else {
                                Some(index.min(remaining - 1))
                            };
                        }
                    }
                    self.sidecar_status = None;
                }
                Action::SetKeyTime { index, time } => {
                    let mut edit_error = None;
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        if let Some(channel) = model
                            .scene
                            .animations
                            .get_mut(clip_index)
                            .and_then(|clip| clip.channels.get_mut(self.selected_channel))
                        {
                            if let Err(err) = edit::set_key_time(channel, index, time) {
                                edit_error = Some(err);
                            } else {
                                model.mark_clips_edited();
                                self.selected_key = None;
                            }
                        }
                    }
                    self.error = edit_error;
                    self.sidecar_status = None;
                }
                Action::SetKeyValue { index, values } => {
                    let mut edit_error = None;
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        if let Some(channel) = model
                            .scene
                            .animations
                            .get_mut(clip_index)
                            .and_then(|clip| clip.channels.get_mut(self.selected_channel))
                        {
                            if let Err(err) = edit::set_key_value(channel, index, &values) {
                                edit_error = Some(err);
                            } else {
                                model.mark_clips_edited();
                            }
                        }
                    }
                    self.error = edit_error;
                    self.sidecar_status = None;
                }
                Action::AddMarker { time, name } => {
                    let mut edit_error = None;
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        if let Some(clip) = model.scene.animations.get_mut(clip_index) {
                            match edit::add_marker(clip, time, &name) {
                                Ok(()) => model.mark_clips_edited(),
                                Err(err) => edit_error = Some(err),
                            }
                        }
                    }
                    self.error = edit_error;
                    self.sidecar_status = None;
                }
                Action::DeleteMarker(index) => {
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        if let Some(clip) = model.scene.animations.get_mut(clip_index) {
                            if edit::remove_marker(clip, index) {
                                model.mark_clips_edited();
                            }
                        }
                    }
                    self.sidecar_status = None;
                }
                Action::SetMarker { index, time, name } => {
                    let mut edit_error = None;
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        if let Some(clip) = model.scene.animations.get_mut(clip_index) {
                            match edit::set_marker(clip, index, time, &name) {
                                Ok(()) => model.mark_clips_edited(),
                                Err(err) => edit_error = Some(err),
                            }
                        }
                    }
                    self.error = edit_error;
                    self.sidecar_status = None;
                }
                Action::SaveSidecar => {
                    let mut message = None;
                    let mut edit_error = None;
                    if let Some(model) = &mut self.model {
                        match model.save_animation_sidecar() {
                            Ok(path) => message = Some(format!("已保存 {}", path.display())),
                            Err(err) => edit_error = Some(format!("保存 sidecar 失败：{err}")),
                        }
                    }
                    self.sidecar_status = message;
                    self.error = edit_error;
                }
                Action::AddChannel {
                    node,
                    property,
                    interpolation,
                } => {
                    let mut edit_error = None;
                    let mut created = None;
                    let mut duplicate = None;
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        duplicate = model
                            .scene
                            .animations
                            .get(clip_index)
                            .and_then(|clip| edit::find_channel(clip, node, property));
                        if duplicate.is_none() {
                            if node >= model.scene.nodes.len() {
                                edit_error = Some(format!("场景节点 #{node} 不存在"));
                            } else {
                                let initial = edit::pose_value(
                                    property,
                                    Some(&model.scene.nodes[node].local_transform),
                                );
                                let result = model
                                    .scene
                                    .animations
                                    .get_mut(clip_index)
                                    .ok_or_else(|| "当前没有剪辑".to_string())
                                    .and_then(|clip| {
                                        edit::add_channel(
                                            clip,
                                            node,
                                            property,
                                            interpolation,
                                            &initial,
                                        )
                                    });
                                match result {
                                    Ok(index) => {
                                        model.mark_clips_edited();
                                        created = Some(index);
                                    }
                                    Err(err) => edit_error = Some(err),
                                }
                            }
                        }
                    }
                    if let Some(existing) = duplicate {
                        self.selected_channel = existing;
                        self.selected_key = None;
                        edit_error = Some(format!(
                            "节点 #{node} 已有 {} 通道（已选中既有通道）",
                            edit::property_label(property)
                        ));
                    } else if let Some(index) = created {
                        self.selected_channel = index;
                        self.selected_key = Some(0);
                        self.sidecar_status = None;
                    }
                    self.error = edit_error;
                }
                Action::DeleteChannel(index) => {
                    let mut deleted = false;
                    let mut remaining = 0usize;
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        if let Some(clip) = model.scene.animations.get_mut(clip_index) {
                            if edit::delete_channel(clip, index) {
                                deleted = true;
                                remaining = clip.channels.len();
                            }
                        }
                        if deleted {
                            model.mark_clips_edited();
                        }
                    }
                    if deleted {
                        self.selected_channel = if remaining == 0 {
                            0
                        } else {
                            index.min(remaining - 1)
                        };
                        self.selected_key = None;
                        self.error = None;
                        self.sidecar_status = None;
                    }
                }
                Action::RenameChannel { channel, name } => {
                    let mut edit_error = None;
                    let mut renamed = false;
                    if let Some(model) = &mut self.model {
                        let clip_index = model.current_clip();
                        if let Some(target) = model
                            .scene
                            .animations
                            .get_mut(clip_index)
                            .and_then(|clip| clip.channels.get_mut(channel))
                        {
                            match edit::rename_channel(target, &name) {
                                Ok(()) => renamed = true,
                                Err(err) => edit_error = Some(err),
                            }
                        } else {
                            edit_error = Some(format!("通道下标 {channel} 不存在"));
                        }
                        if renamed {
                            model.mark_clips_edited();
                        }
                    }
                    self.error = edit_error;
                    self.sidecar_status = None;
                }
                Action::RebindChannel { channel, node } => {
                    let mut edit_error = None;
                    let mut notice = None;
                    if let Some(model) = &mut self.model {
                        if node >= model.scene.nodes.len() {
                            edit_error = Some(format!("场景节点 #{node} 不存在"));
                        } else {
                            let clip_index = model.current_clip();
                            let old = model
                                .scene
                                .animations
                                .get(clip_index)
                                .and_then(|clip| clip.channels.get(channel))
                                .map(|target| (target.target_node, target.property));
                            let Some((old_node, property)) = old else {
                                edit_error = Some(format!("通道下标 {channel} 不存在"));
                                self.error = edit_error;
                                self.action_notice = None;
                                self.sidecar_status = None;
                                continue;
                            };
                            let result = model
                                .scene
                                .animations
                                .get_mut(clip_index)
                                .ok_or_else(|| "当前没有剪辑".to_string())
                                .and_then(|clip| edit::rebind_channel(clip, channel, node));
                            match result {
                                Ok(()) => {
                                    let label = |index: usize| {
                                        model
                                            .scene
                                            .nodes
                                            .get(index)
                                            .and_then(|node| node.name.clone())
                                            .filter(|name| !name.is_empty())
                                            .map(|name| format!("{name} (#{index})"))
                                            .unwrap_or_else(|| format!("#{index}"))
                                    };
                                    let old_label = label(old_node);
                                    let new_label = label(node);
                                    model.mark_clips_edited();
                                    notice = Some(format!(
                                        "已改绑 {}：{old_label} → {new_label}",
                                        edit::property_label(property)
                                    ));
                                }
                                Err(err) => edit_error = Some(err),
                            }
                        }
                    }
                    self.error = edit_error;
                    self.action_notice = notice;
                    self.sidecar_status = None;
                }
            }
        }
    }

    fn delete_channel_confirm_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(index) = self.pending_delete_channel else {
            return;
        };
        let Some(model) = &self.model else {
            self.pending_delete_channel = None;
            return;
        };
        let clip_index = model.current_clip();
        let label = model
            .scene
            .animations
            .get(clip_index)
            .and_then(|clip| clip.channels.get(index))
            .map(|channel| {
                edit::channel_label(
                    channel,
                    model
                        .scene
                        .nodes
                        .get(channel.target_node)
                        .and_then(|node| node.name.as_deref()),
                )
            })
            .unwrap_or_else(|| format!("通道 #{index}"));
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new("删除通道？")
            .collapsible(false)
            .resizable(false)
            .default_width(430.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(format!("确认删除通道 `{label}`？其全部关键帧会一并删除。"));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    if ui.button("确认删除").clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            actions.push(Action::DeleteChannel(index));
            self.pending_delete_channel = None;
        } else if cancel || !open {
            self.pending_delete_channel = None;
        }
    }

    fn rebind_confirm_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some((channel_index, target_node)) = self.pending_rebind_channel else {
            return;
        };
        let Some(model) = &self.model else {
            self.pending_rebind_channel = None;
            return;
        };
        let clip_index = model.current_clip();
        let Some(channel) = model
            .scene
            .animations
            .get(clip_index)
            .and_then(|clip| clip.channels.get(channel_index))
        else {
            self.pending_rebind_channel = None;
            return;
        };
        let node_label = |index: usize| {
            model
                .scene
                .nodes
                .get(index)
                .and_then(|node| node.name.clone())
                .filter(|name| !name.is_empty())
                .map(|name| format!("{name} (#{index})"))
                .unwrap_or_else(|| format!("#{index}"))
        };
        let old_label = node_label(channel.target_node);
        let new_label = node_label(target_node);
        let label = edit::channel_label(
            channel,
            model
                .scene
                .nodes
                .get(channel.target_node)
                .and_then(|node| node.name.as_deref()),
        );
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new("改绑节点？")
            .collapsible(false)
            .resizable(false)
            .default_width(440.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(format!(
                    "将通道 `{label}` 从 `{old_label}` 改绑到 `{new_label}`？"
                ));
                ui.label("全部关键帧时间与数值保持原样。");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    if ui.button("确认改绑").clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            actions.push(Action::RebindChannel {
                channel: channel_index,
                node: target_node,
            });
            self.pending_rebind_channel = None;
        } else if cancel || !open {
            self.pending_rebind_channel = None;
        }
    }

    fn editor_panel(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let Some(model) = &self.model else {
            ui.label(egui::RichText::new("先加载一个 glTF/GLB 模型").weak());
            return;
        };
        let current = model.current_clip();
        let time = model.time();
        let dirty = model.clips_dirty();
        let clips_len = model.clips.len();
        let clip = model.scene.animations.get(current).cloned();
        let node_names: Vec<Option<String>> = model.scene.nodes.iter().map(|n| n.name.clone()).collect();
        let sidecar_path = scene::animation_manifest::sidecar_path_for(&model.path.to_string_lossy());

        ui.horizontal(|ui| {
            ui.heading("动画编辑");
            if dirty {
                ui.label(egui::RichText::new("● 未保存").color(Color32::from_rgb(0xe2, 0xb0, 0x4a)));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("保存 .anim.json").clicked() {
                    actions.push(Action::SaveSidecar);
                }
            });
        });
        ui.label(
            egui::RichText::new(format!("sidecar：{}", sidecar_path.display()))
                .weak()
                .small(),
        );
        if let Some(notice) = &self.action_notice {
            ui.label(
                egui::RichText::new(notice)
                    .small()
                    .color(Color32::from_rgb(0x7f, 0xd0, 0x8a)),
            );
        }
        if let Some(status) = &self.sidecar_status {
            ui.label(egui::RichText::new(status).weak().small());
        }
        ui.separator();

        ui.horizontal_wrapped(|ui| {
            if ui.button("新建剪辑").clicked() {
                actions.push(Action::NewClip);
            }
            if ui.button("复制").clicked() {
                actions.push(Action::DuplicateClip);
            }
            if ui
                .add_enabled(clips_len > 1, egui::Button::new("删除"))
                .clicked()
            {
                actions.push(Action::DeleteClip);
            }
            if ui
                .add_enabled(current + 1 < clips_len, egui::Button::new("拼接下一个"))
                .clicked()
            {
                actions.push(Action::JoinNextClip);
            }
        });

        if let Some(clip_data) = clip.as_ref() {
            let mut name = edit::clip_name(clip_data, current);
            ui.horizontal(|ui| {
                ui.label("名称");
                if ui
                    .add(egui::TextEdit::singleline(&mut name).desired_width(150.0))
                    .changed()
                {
                    actions.push(Action::RenameClip(name.clone()));
                }
                ui.label("时长");
                let mut clip_duration = clip_data.duration;
                if ui
                    .add(
                        egui::DragValue::new(&mut clip_duration)
                            .speed(0.02)
                            .range(0.01..=10_000.0)
                            .fixed_decimals(3),
                    )
                    .changed()
                {
                    actions.push(Action::SetClipDuration(clip_duration));
                }
            });
            ui.horizontal(|ui| {
                ui.label("裁剪");
                ui.add(
                    egui::DragValue::new(&mut self.trim_start)
                        .speed(0.02)
                        .range(0.0..=clip_data.duration.max(0.0))
                        .fixed_decimals(3),
                );
                ui.label("→");
                ui.add(
                    egui::DragValue::new(&mut self.trim_end)
                        .speed(0.02)
                        .range(0.0..=clip_data.duration.max(0.0))
                        .fixed_decimals(3),
                );
                if ui.button("应用裁剪").clicked() {
                    actions.push(Action::TrimClip {
                        start: self.trim_start,
                        end: self.trim_end,
                    });
                }
            });

            ui.add_space(4.0);
            ui.label(egui::RichText::new("通道").strong());
            if node_names.is_empty() {
                ui.label(egui::RichText::new("场景没有节点，无法新建通道").weak().small());
            } else {
                if self.new_channel_node >= node_names.len() {
                    self.new_channel_node = 0;
                }
                let node_label = node_names
                    .get(self.new_channel_node)
                    .and_then(|name| name.clone())
                    .filter(|name| !name.is_empty())
                    .map(|name| format!("{name} (#{})", self.new_channel_node))
                    .unwrap_or_else(|| format!("#{}", self.new_channel_node));
                let interpolation_label = |interpolation: Interpolation| match interpolation {
                    Interpolation::Linear => "linear",
                    Interpolation::Step => "step",
                    Interpolation::CubicSpline => "cubic_spline",
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label("新建");
                    egui::ComboBox::from_id_salt("new_channel_node")
                        .selected_text(node_label)
                        .width(140.0)
                        .show_ui(ui, |ui| {
                            for (node_index, name) in node_names.iter().enumerate() {
                                let label = name
                                    .as_deref()
                                    .filter(|name| !name.is_empty())
                                    .map(|name| format!("{name} (#{node_index})"))
                                    .unwrap_or_else(|| format!("#{node_index}"));
                                ui.selectable_value(
                                    &mut self.new_channel_node,
                                    node_index,
                                    label,
                                );
                            }
                        });
                    egui::ComboBox::from_id_salt("new_channel_property")
                        .selected_text(edit::property_label(self.new_channel_property))
                        .width(96.0)
                        .show_ui(ui, |ui| {
                            for property in [
                                AnimatedProperty::Translation,
                                AnimatedProperty::Rotation,
                                AnimatedProperty::Scale,
                            ] {
                                ui.selectable_value(
                                    &mut self.new_channel_property,
                                    property,
                                    edit::property_label(property),
                                );
                            }
                        });
                    egui::ComboBox::from_id_salt("new_channel_interpolation")
                        .selected_text(interpolation_label(self.new_channel_interpolation))
                        .width(100.0)
                        .show_ui(ui, |ui| {
                            for interpolation in [
                                Interpolation::Linear,
                                Interpolation::Step,
                                Interpolation::CubicSpline,
                            ] {
                                ui.selectable_value(
                                    &mut self.new_channel_interpolation,
                                    interpolation,
                                    interpolation_label(interpolation),
                                );
                            }
                        });
                    if ui.button("+ 添加通道").clicked() {
                        actions.push(Action::AddChannel {
                            node: self.new_channel_node,
                            property: self.new_channel_property,
                            interpolation: self.new_channel_interpolation,
                        });
                    }
                });
            }
            if clip_data.channels.is_empty() {
                ui.label(egui::RichText::new("没有动画通道；用「+ 添加通道」新建").weak().small());
            }
            if self.selected_channel >= clip_data.channels.len() {
                self.selected_channel = 0;
                self.selected_key = None;
            }
            let mut picked_channel: Option<usize> = None;
            egui::ScrollArea::vertical()
                .id_salt("animation_channels")
                .max_height(120.0)
                .show(ui, |ui| {
                    for (channel_index, channel) in clip_data.channels.iter().enumerate() {
                        let label = edit::channel_label(
                            channel,
                            node_names
                                .get(channel.target_node)
                                .and_then(|name| name.as_deref()),
                        );
                        if ui
                            .selectable_label(self.selected_channel == channel_index, label)
                            .clicked()
                        {
                            picked_channel = Some(channel_index);
                        }
                    }
                });
            if let Some(index) = picked_channel {
                self.selected_channel = index;
                self.selected_key = None;
            }

            if let Some(channel) = clip_data.channels.get(self.selected_channel) {
                ui.horizontal(|ui| {
                    ui.label("名称");
                    let mut name = channel.name.clone().unwrap_or_default();
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut name)
                                .desired_width(180.0)
                                .hint_text("可选通道名"),
                        )
                        .changed()
                    {
                        actions.push(Action::RenameChannel {
                            channel: self.selected_channel,
                            name,
                        });
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("节点");
                    let node_label = |node_index: usize, name: &Option<String>| {
                        name.as_deref()
                            .filter(|name| !name.is_empty())
                            .map(|name| format!("{name} (#{node_index})"))
                            .unwrap_or_else(|| format!("#{node_index}"))
                    };
                    let current_label = node_label(
                        channel.target_node,
                        node_names.get(channel.target_node).unwrap_or(&None),
                    );
                    egui::ComboBox::from_id_salt("animation_channel_node")
                        .selected_text(current_label)
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            for (node_index, name) in node_names.iter().enumerate() {
                                let label = node_label(node_index, name);
                                if ui
                                    .selectable_label(node_index == channel.target_node, label)
                                    .clicked()
                                    && node_index != channel.target_node
                                {
                                    let property = channel.property;
                                    let duplicate = clip_data
                                        .channels
                                        .iter()
                                        .enumerate()
                                        .find_map(|(other_index, other)| {
                                            (other_index != self.selected_channel
                                                && other.target_node == node_index
                                                && other.property == property)
                                                .then_some(other_index)
                                        });
                                    if let Some(existing) = duplicate {
                                        self.pending_rebind_channel = None;
                                        self.action_notice = None;
                                        self.error = Some(format!(
                                            "节点 #{node_index} 已有 {} 通道（下标 {existing}），不能重绑",
                                            edit::property_label(property)
                                        ));
                                    } else {
                                        self.error = None;
                                        self.pending_rebind_channel =
                                            Some((self.selected_channel, node_index));
                                    }
                                }
                            }
                        });
                    ui.label(
                        egui::RichText::new("重绑只改目标节点，关键帧保留")
                            .weak()
                            .small(),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("插值");
                    let mut interpolation = channel.interpolation;
                    let interpolation_label = match interpolation {
                        Interpolation::Linear => "linear",
                        Interpolation::Step => "step",
                        Interpolation::CubicSpline => "cubic_spline",
                    };
                    egui::ComboBox::from_id_salt("animation_interpolation")
                        .selected_text(interpolation_label)
                        .show_ui(ui, |ui| {
                            for (option, text) in [
                                (Interpolation::Linear, "linear"),
                                (Interpolation::Step, "step"),
                                (Interpolation::CubicSpline, "cubic_spline"),
                            ] {
                                if ui
                                    .selectable_value(&mut interpolation, option, text)
                                    .changed()
                                {
                                    actions.push(Action::SetInterpolation(option));
                                }
                            }
                        });
                    if ui.button("+ 当前时间关键帧").clicked() {
                        actions.push(Action::AddKeyframe);
                    }
                    if ui.button("删除通道").clicked() {
                        self.pending_delete_channel = Some(self.selected_channel);
                    }
                    ui.label(egui::RichText::new(format!("{:.2}s", time)).weak().small());
                });

                ui.label(egui::RichText::new(format!("关键帧（{}）", channel.inputs.len())).strong().small());
                egui::ScrollArea::vertical()
                    .id_salt("animation_keys")
                    .max_height(110.0)
                    .show(ui, |ui| {
                        for key_index in 0..channel.inputs.len() {
                            let value = edit::key_value(channel, key_index).unwrap_or_default();
                            let value_text = value
                                .iter()
                                .map(|v| format!("{v:.2}"))
                                .collect::<Vec<_>>()
                                .join(", ");
                            let label = format!(
                                "{:.3}s  [{}]",
                                channel.inputs[key_index], value_text
                            );
                            if ui
                                .selectable_label(self.selected_key == Some(key_index), label)
                                .clicked()
                            {
                                self.selected_key = Some(key_index);
                            }
                        }
                    });
                if let Some(key_index) = self.selected_key {
                    if key_index < channel.inputs.len() {
                        let mut key_time = channel.inputs[key_index];
                        let mut values = edit::key_value(channel, key_index).unwrap_or_default();
                        let mut time_changed = false;
                        let mut value_changed = false;
                        ui.horizontal(|ui| {
                            ui.label("时间");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut key_time)
                                        .speed(0.01)
                                        .range(0.0..=10_000.0)
                                        .fixed_decimals(3),
                                )
                                .changed()
                            {
                                time_changed = true;
                            }
                            if ui.small_button("删除关键帧").clicked() {
                                actions.push(Action::DeleteKeyframe(key_index));
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("值");
                            for value in values.iter_mut() {
                                if ui
                                    .add(egui::DragValue::new(value).speed(0.01).fixed_decimals(3))
                                    .changed()
                                {
                                    value_changed = true;
                                }
                            }
                        });
                        if time_changed {
                            actions.push(Action::SetKeyTime {
                                index: key_index,
                                time: key_time,
                            });
                        }
                        if value_changed {
                            actions.push(Action::SetKeyValue {
                                index: key_index,
                                values,
                            });
                        }
                    }
                }
            }

            ui.add_space(4.0);
            ui.label(egui::RichText::new(format!("事件标记（{}）", clip_data.markers.len())).strong());
            egui::ScrollArea::vertical()
                .id_salt("animation_markers")
                .max_height(120.0)
                .show(ui, |ui| {
                    for (marker_index, marker) in clip_data.markers.iter().enumerate() {
                        let mut marker_time = marker.time;
                        let mut marker_name = marker.name.clone();
                        ui.horizontal(|ui| {
                            let time_changed = ui
                                .add(
                                    egui::DragValue::new(&mut marker_time)
                                        .speed(0.01)
                                        .range(0.0..=10_000.0)
                                        .fixed_decimals(3),
                                )
                                .changed();
                            let name_changed = ui
                                .add(egui::TextEdit::singleline(&mut marker_name).desired_width(110.0))
                                .changed();
                            if time_changed || name_changed {
                                actions.push(Action::SetMarker {
                                    index: marker_index,
                                    time: marker_time,
                                    name: marker_name,
                                });
                            }
                            if ui.small_button("删除").clicked() {
                                actions.push(Action::DeleteMarker(marker_index));
                            }
                        });
                    }
                });
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_marker_name)
                        .desired_width(130.0)
                        .hint_text("事件名"),
                );
                if ui.button("在当前时间添加").clicked() {
                    let name = std::mem::take(&mut self.new_marker_name);
                    actions.push(Action::AddMarker { time, name });
                }
            });
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("改完点「保存 .anim.json」写 <model>.gltf.anim.json；geese run --watch 会热重载。")
                    .weak()
                    .small(),
            );
        }
    }

    /// 源文件已加载时的「选源网格」二级窗口；点一项即替换当前目标。
    fn source_picker_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if !self.source_picker_open {
            return;
        }
        let Some(model) = &self.model else {
            self.source_picker_open = false;
            return;
        };

        let rows: Vec<(usize, String, String)> = model
            .source_submeshes()
            .into_iter()
            .map(|view| (view.index, view.title(), view.detail()))
            .collect();
        let source_name = model.source_name().unwrap_or("未选择").to_string();
        let target = self.selected_submesh;

        let mut open = true;
        let mut picked: Option<usize> = None;
        egui::Window::new(format!("源网格 — {source_name}"))
            .open(&mut open)
            .resizable(true)
            .default_width(320.0)
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(format!("点一项即替换当前目标子网格 #{target}"))
                        .weak()
                        .small(),
                );
                ui.separator();
                if rows.is_empty() {
                    ui.label(egui::RichText::new("该文件没有可用的网格").weak());
                }
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for (index, title, detail) in &rows {
                            if ui
                                .selectable_label(false, format!("{title}\n{detail}"))
                                .clicked()
                            {
                                picked = Some(*index);
                            }
                        }
                    });
            });

        if let Some(index) = picked {
            actions.push(Action::ApplySwap(index));
            self.source_picker_open = false;
        } else if !open {
            self.source_picker_open = false;
        }
    }

    // ── 渲染侧需要的东西 ──

    pub fn model(&self) -> Option<&LoadedModel> {
        self.model.as_ref()
    }

    pub fn view_projection(&self) -> [[f32; 4]; 4] {
        self.camera.view_projection_raw()
    }

    pub fn camera_position(&self) -> [f32; 3] {
        self.camera.camera_position_raw()
    }

    pub fn update_aspect(&mut self, width: u32, height: u32) {
        self.camera.update_aspect(width, height);
        self.aspect = self.camera.aspect;
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.camera.orbit(dx, dy);
    }

    pub fn zoom(&mut self, delta: f32) {
        self.camera.zoom(delta);
    }

    // ── 内部 ──

    /// 按模型包围盒取景：中心为焦点，距离约为半径的 2.6 倍。
    fn frame_camera(&mut self, model: &LoadedModel) {
        let bounds = &model.scene.bounds;
        let center = bounds.center();
        let size = bounds.size();
        let radius = (size.x.max(size.y).max(size.z)) * 0.5;
        let radius = if radius.is_finite() && radius > 0.01 {
            radius
        } else {
            1.0
        };

        self.camera = Camera::new(
            CameraMode::Orbit {
                yaw: -0.7,
                pitch: 0.25,
                focal_point: center,
                distance: radius * 2.6,
                min_distance: radius * 0.2,
                max_distance: radius * 20.0,
            },
            self.aspect,
        );
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            match &self.model {
                Some(model) => {
                    ui.label(egui::RichText::new(&model.name).strong());
                    ui.label(
                        egui::RichText::new(model.path.display().to_string())
                            .weak()
                            .small(),
                    );
                    ui.separator();

                    if model.joint_count > render::MAX_JOINTS {
                        ui.label(
                            egui::RichText::new(format!(
                                "⚠ 关节 {} / {}",
                                model.joint_count,
                                render::MAX_JOINTS
                            ))
                            .color(Color32::from_rgb(0xe2, 0xb0, 0x4a)),
                        );
                        ui.label(
                            egui::RichText::new("超出的关节不参与蒙皮，模型会扭曲")
                                .weak()
                                .small(),
                        );
                    } else {
                        ui.label(format!("关节 {} / {}", model.joint_count, render::MAX_JOINTS));
                    }

                    ui.separator();
                    ui.label(format!("剪辑 {}", model.clips.len()));
                    ui.separator();
                    ui.label(format!("子网格 {}", model.scene.objects.len()));
                }
                None => {
                    ui.label(egui::RichText::new("未加载模型").weak());
                }
            }

            ui.separator();
            ui.label(
                egui::RichText::new(format!("工作目录 {}", self.workdir.display()))
                    .weak()
                    .small(),
            );

            if let Some(err) = &self.error {
                ui.separator();
                ui.label(egui::RichText::new(err).color(Color32::from_rgb(0xe0, 0x6c, 0x75)));
            }
        });
    }

    fn controls(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.add_space(4.0);

        let Some(model) = &mut self.model else {
            ui.label(egui::RichText::new("先用左侧「打开模型…」选一个 glTF/GLB").weak());
            ui.add_space(4.0);
            return;
        };

        let duration = model.duration();
        let current = model.current_clip();

        ui.horizontal(|ui| {
            let selected_text = model
                .clips
                .get(current)
                .map(|clip| format!("{} ({:.2}s)", clip.name, clip.duration))
                .unwrap_or_else(|| "没有剪辑".to_string());

            egui::ComboBox::from_id_salt("clip_combo")
                .selected_text(selected_text)
                .show_ui(ui, |ui| {
                    if model.clips.is_empty() {
                        ui.label("没有剪辑");
                    }
                    for clip in &model.clips {
                        if ui
                            .selectable_label(clip.index == current, &clip.name)
                            .clicked()
                        {
                            actions.push(Action::SelectClip(clip.index));
                        }
                    }
                });

            let play_label = if self.playing { "⏸ 暂停" } else { "▶ 播放" };
            if ui.button(play_label).clicked() {
                self.playing = !self.playing;
            }
            if ui.button("⟲ 重置").clicked() {
                actions.push(Action::Seek(0.0));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(format!("{:.2}s / {:.2}s", model.time(), duration));
            });
        });

        ui.add_space(2.0);
        if duration > 0.0 {
            let mut time = model.time();
            let response = ui.add(
                egui::Slider::new(&mut time, 0.0..=duration)
                    .show_value(false)
                    .trailing_fill(true),
            );

            if response.drag_started() {
                self.resume_after_scrub = Some(self.playing);
                self.playing = false;
            }
            if response.dragged() || response.clicked() {
                actions.push(Action::Seek(time));
            }
            if response.drag_stopped() {
                if self.resume_after_scrub.take() == Some(true) {
                    self.playing = true;
                }
            }
        }
        ui.add_space(4.0);
    }

    fn side_panel(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            ui.heading("剪辑");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("AI 助手").clicked() {
                    self.show_agent = !self.show_agent;
                }
            });
        });
        ui.add_space(4.0);
        self.clip_section(ui, actions);

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);
        self.submesh_section(ui, actions);

        ui.separator();
        if ui.button("打开模型…").clicked() {
            actions.push(Action::OpenDialog);
        }

        ui.add_space(8.0);
        ui.label(
            egui::RichText::new("左键拖动旋转 · 滚轮缩放\n点击剪辑从头播放 · 点项切换替换目标")
                .weak()
                .small(),
        );
    }

    fn clip_section(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        match &self.model {
            None => {
                ui.label(egui::RichText::new("未选择模型").weak());
            }
            Some(model) => {
                if model.clips.is_empty() {
                    ui.label(egui::RichText::new("该模型没有动画剪辑").weak());
                }
                let current = model.current_clip();
                for clip in &model.clips {
                    let label = format!("{}  ({:.2}s)", clip.name, clip.duration);
                    if ui.selectable_label(clip.index == current, label).clicked() {
                        actions.push(Action::SelectClip(clip.index));
                    }
                }
            }
        }
    }

    /// 子网格列表 + 替换入口。列表项点击即选中为替换目标，默认第 0 个。
    fn submesh_section(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        // 先把要显示的数据取出来，避免闭包里与 `self` 的可变借用打架。
        let rows: Vec<(usize, String, String, bool, Option<String>)> = match &self.model {
            None => Vec::new(),
            Some(model) => model
                .submeshes()
                .into_iter()
                .map(|view| {
                    let swapped = model.is_swapped(view.index);
                    let origin = model.swap_origin(view.index);
                    (view.index, view.title(), view.detail(), swapped, origin)
                })
                .collect(),
        };
        let source_name = self.model.as_ref().and_then(|m| m.source_name()).map(str::to_string);
        let selected = self.selected_submesh;
        let can_restore = self.model.as_ref().is_some_and(|m| m.is_swapped(selected));
        let can_restore_all = self.model.as_ref().is_some_and(|m| m.has_swaps());

        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("子网格").strong());
            ui.label(
                egui::RichText::new(format!("{}", rows.len()))
                    .weak()
                    .small(),
            );
        });
        ui.add_space(2.0);

        if rows.is_empty() {
            ui.label(egui::RichText::new("没有可替换的子网格").weak().small());
        }

        let mut clicked: Option<usize> = None;
        egui::ScrollArea::vertical()
            .id_salt("submeshes")
            .max_height(150.0)
            .show(ui, |ui| {
                for (index, title, detail, swapped, origin) in &rows {
                    let is_selected = *index == selected;
                    let mut label = title.clone();
                    if *swapped {
                        label.push_str("  [已替换]");
                    }
                    let response = ui.selectable_label(is_selected, label);
                    ui.label(egui::RichText::new(detail).weak().small());
                    if let Some(origin) = origin {
                        ui.label(egui::RichText::new(origin).weak().small());
                    }
                    if response.clicked() {
                        clicked = Some(*index);
                    }
                }
            });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button("换源文件…").clicked() {
                actions.push(Action::OpenSourceDialog);
            }
            if let Some(name) = &source_name {
                if ui
                    .button(format!("选源网格… ({name})"))
                    .clicked()
                {
                    self.source_picker_open = true;
                }
            }
        });
        ui.horizontal(|ui| {
            if ui
                .add_enabled(can_restore, egui::Button::new("恢复选中"))
                .clicked()
            {
                actions.push(Action::RestoreSelected);
            }
            if ui
                .add_enabled(can_restore_all, egui::Button::new("全部恢复"))
                .clicked()
            {
                actions.push(Action::RestoreAll);
            }
        });

        if let Some(err) = &self.swap_error {
            ui.label(egui::RichText::new(err).color(Color32::from_rgb(0xe0, 0x6c, 0x75)).small());
        }

        if let Some(index) = clicked {
            if index != self.selected_submesh {
                self.selected_submesh = index;
                self.swap_error = None;
            }
        }
    }

    fn empty_hint(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        if self.model.is_some() || self.error.is_some() {
            return;
        }

        let mut open = false;
        ui.centered_and_justified(|ui| {
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("未选择模型").size(18.0));
                ui.add_space(8.0);
                open = ui.button("打开模型…").clicked();
            });
        });
        if open {
            actions.push(Action::OpenDialog);
        }
    }
}
