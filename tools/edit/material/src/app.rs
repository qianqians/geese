//! 编辑器状态与 egui UI。
//!
//! 左侧材质列表 + 新建/保存，右侧 PBR 标量参数面板；预览球体由 `main.rs` 每帧渲染到
//! 窗口背景，本模块只负责暴露当前编辑材质与轨道相机。
//!
//! 启动时必选一个**工作目录**（`--workdir`），在本工具里它就等于**项目目录**：材质从
//! `<工作目录>/assets/materials/` 读写，记录写 `<工作目录>/.data/material-editor.json`。
//! 项目在运行期间不可切换，因此没有「选择项目」入口。

use std::path::{Path, PathBuf};

use agent_panel::AgentPanel;
use camera::{Camera, CameraMode};
use cgmath::Point3;
use edit_prefs::Prefs;
use egui::Color32;
use material::{
    AlphaMode, ColorSpace, Material, MaterialLibrary, TextureSlot, TextureSlotDefinition,
    TextureSlots,
};
use render::Light;

use crate::material_store::{LoadedMaterial, MaterialStore};

/// 记录文件：`<工作目录>/.data/material-editor.json`。
const PREFS_APP: &str = "material-editor";
/// 记录键：上次选中的材质文件名（路径恒为工作目录）。
const PREFS_KEY: &str = "project";

pub struct EditorApp {
    /// 工作目录打不开时为 `None`，原因在 `status` 里。
    store: Option<MaterialStore>,
    /// 启动参数指定的工作目录——本工具里等于项目目录。
    workdir: PathBuf,
    selected: usize,
    dirty: bool,
    status: String,
    /// 预览材质库：材质 0 = 当前编辑材质，textures = 从贴图槽加载的纹理。
    /// 标量参数每帧从 `store` 同步；贴图只在选中/槽位变化时重载（不每帧解码）。
    preview_library: MaterialLibrary,
    preview_dirty: bool,
    new_name: String,
    camera: Camera,
    prefs: Prefs,
    pub lights: Vec<Light>,
    pub ambient: [f32; 3],
    /// 内嵌的 AI 后台开发聊天面板（首次展开时才连接/拉起 daemon）。
    agent: AgentPanel,
    show_agent: bool,
}

impl EditorApp {
    /// 工作目录就是项目目录：构造时直接打开，不再有「选择项目」入口。
    pub fn new(workdir: PathBuf) -> Self {
        let prefs = Prefs::load_in(&workdir, PREFS_APP);
        let camera = Camera::new(
            CameraMode::Orbit {
                yaw: -0.7,
                pitch: 0.35,
                focal_point: Point3::new(0.0, 0.0, 0.0),
                // 预览球半径 1、垂直 fov 60°：距离 3.2 时球会占满约 57% 窗高，
                // 四周没有留白也没有地面参照，看着像“顶满屏”。4.0 落到约 45%。
                distance: 4.0,
                min_distance: 1.2,
                max_distance: 20.0,
            },
            1.0,
        );

        let agent = AgentPanel::new(workdir.clone());
        let mut app = Self {
            store: None,
            workdir,
            selected: 0,
            dirty: false,
            status: String::new(),
            preview_library: MaterialLibrary::default(),
            preview_dirty: true,
            new_name: String::new(),
            camera,
            prefs,
            lights: vec![
                Light::directional([-0.5, -1.0, -0.4], [1.0, 0.95, 0.9], 1.5),
                Light::point([2.0, 2.0, 2.0], [0.6, 0.6, 1.0], 8.0, 20.0),
                Light::point([-2.0, 0.5, 1.5], [1.0, 0.7, 0.5], 6.0, 20.0),
            ],
            ambient: [0.08, 0.08, 0.1],
            agent,
            show_agent: false,
        };
        app.open_project();
        app
    }

    /// 打开工作目录（= 项目目录）：会先在该目录补齐内置默认材质，然后加载全部
    /// `.material.json`，并恢复上次选中的材质（不存在则选第 0 个）。
    fn open_project(&mut self) {
        let dir = self.workdir.clone();
        let wanted = self.prefs.last(PREFS_KEY).map(|entry| entry.name.clone());

        match MaterialStore::open(&dir) {
            Ok(store) => {
                self.selected = wanted
                    .and_then(|name| {
                        store
                            .materials()
                            .iter()
                            .position(|loaded| loaded.file_name == name)
                    })
                    .unwrap_or(0);
                self.store = Some(store);
                self.dirty = false;
                self.preview_dirty = true;
                self.status.clear();
                self.sync_prefs();
            }
            Err(err) => {
                self.status = format!("打开项目 {} 失败: {err}", dir.display());
                self.store = None;
            }
        }
    }

    /// 把「项目目录（= 工作目录） + 当前选中的材质文件名」写回记录。
    fn sync_prefs(&mut self) {
        let name = self
            .store
            .as_ref()
            .and_then(|store| store.materials().get(self.selected))
            .map(|loaded| loaded.file_name.clone())
            .unwrap_or_default();
        let workdir = self.workdir.clone();
        self.prefs.set(PREFS_KEY, name, &workdir);
    }

    /// 每帧构建全部 UI。
    pub fn ui(&mut self, ctx: &egui::Context) {
        let mut clicked_material: Option<usize> = None;

        {
            let app = &mut *self;

            // ── 左：工作目录 / 材质列表 / 新建 / 保存 ──
            egui::SidePanel::left("materials")
                .default_width(220.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.heading("材质");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("AI 助手").clicked() {
                                app.show_agent = !app.show_agent;
                            }
                        });
                    });
                    ui.label(
                        egui::RichText::new(app.workdir.display().to_string())
                            .weak()
                            .small(),
                    );
                    ui.add_space(4.0);

                    match &app.store {
                        None => {
                            ui.label(egui::RichText::new("项目未能打开，见下方错误").weak());
                        }
                        Some(store) => {
                            egui::ScrollArea::vertical()
                                .max_height((ui.available_height() - 96.0).max(60.0))
                                .show(ui, |ui| {
                                    for (i, loaded) in store.materials().iter().enumerate() {
                                        let name = loaded
                                            .material
                                            .name
                                            .clone()
                                            .unwrap_or_else(|| loaded.file_name.clone());
                                        if ui.selectable_label(app.selected == i, name).clicked() {
                                            clicked_material = Some(i);
                                        }
                                    }
                                });

                            ui.separator();
                            ui.horizontal(|ui| {
                                ui.label("新建");
                                ui.text_edit_singleline(&mut app.new_name);
                                if ui.button("创建").clicked() {
                                    app.create_material();
                                }
                            });
                            if ui.button("保存").clicked() {
                                app.save();
                            }
                        }
                    }

                    ui.separator();
                    ui.label(&app.status);
                });

            // ── 右：参数面板 ──
            let idx = app.selected;
            let has_store = app.store.is_some();
            let workdir = app.workdir.clone();
            let mut params_changed = false;
            let mut textures_changed = false;
            egui::SidePanel::right("params")
                .default_width(300.0)
                .show(ctx, |ui| {
                    ui.heading("参数");
                    ui.add_space(4.0);
                    match app
                        .store
                        .as_mut()
                        .and_then(|store| store.material_and_textures_mut(idx))
                    {
                        Some((m, textures)) => {
                            let (changed, tex_changed) =
                                params_ui(ui, m, textures, &workdir);
                            params_changed |= changed;
                            textures_changed |= tex_changed;
                        }
                        None => {
                            if has_store {
                                ui.label("没有选中材质");
                            } else {
                                ui.label("工作目录打不开，无法编辑材质");
                            }
                        }
                    }
                });
            if app.show_agent {
                egui::SidePanel::right("material_agent")
                    .resizable(true)
                    .default_width(360.0)
                    .width_range(280.0..=760.0)
                    .show(ctx, |ui| app.agent.ui(ui));
            }
            self.dirty |= params_changed || textures_changed;
            if textures_changed {
                self.preview_dirty = true;
            }
        }

        if let Some(index) = clicked_material {
            if index != self.selected {
                self.selected = index;
                self.status.clear();
                self.sync_prefs();
                self.preview_dirty = true;
            }
        }
    }

    /// 渲染前调用：同步当前材质的标量参数；选中/槽位变化时重载预览贴图。
    pub fn sync_preview(&mut self) {
        if self.preview_dirty || self.preview_library.materials.is_empty() {
            self.reload_preview_library();
            self.preview_dirty = false;
        }
        if let Some(loaded) = self
            .store
            .as_ref()
            .and_then(|store| store.materials().get(self.selected))
        {
            if let Some(dst) = self.preview_library.materials.get_mut(0) {
                // 标量跟着编辑器走，纹理句柄保留预览库里的绑定。
                let mut next = loaded.material.clone();
                for slot in TextureSlot::ALL {
                    next.set_texture_slot(slot, dst.texture_slot(slot));
                }
                *dst = next;
            }
        }
    }

    /// 预览材质库（供主循环渲染球体）。
    pub fn preview_library(&self) -> &MaterialLibrary {
        &self.preview_library
    }

    fn reload_preview_library(&mut self) {
        let mut library = MaterialLibrary::default();
        let Some(loaded) = self
            .store
            .as_ref()
            .and_then(|store| store.materials().get(self.selected))
        else {
            self.preview_library = library;
            return;
        };
        library.insert(loaded.material.clone());
        let asset = crate::material_store::to_asset(&loaded.material, &loaded.textures);
        let report =
            material::apply_material_textures(&mut library, &[asset], &self.workdir);
        if report.failed > 0 {
            self.status = format!("贴图槽加载失败 {} 个（详见日志）", report.failed);
        }
        self.preview_library = library;
    }

    pub fn view_projection(&self) -> [[f32; 4]; 4] {
        self.camera.view_projection_raw()
    }

    pub fn camera_position(&self) -> [f32; 3] {
        self.camera.camera_position_raw()
    }

    pub fn update_aspect(&mut self, width: u32, height: u32) {
        self.camera.update_aspect(width, height);
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.camera.orbit(dx, dy);
    }

    pub fn zoom(&mut self, delta: f32) {
        self.camera.zoom(delta);
    }

    fn create_material(&mut self) {
        let name = self.new_name.trim().to_string();
        if name.is_empty() {
            self.status = "请输入材质名".to_string();
            return;
        }
        if name.contains('/') || name.contains('\\') {
            self.status = "材质名不能包含路径分隔符".to_string();
            return;
        }

        let Some(store) = self.store.as_mut() else {
            self.status = "先选择一个项目目录".to_string();
            return;
        };

        let mut material = Material::default();
        material.name = Some(name.clone());
        store.push(LoadedMaterial {
            file_name: format!("{name}.material.json"),
            material,
            textures: TextureSlots::default(),
        });
        self.selected = store.materials().len() - 1;
        self.dirty = true;
        self.preview_dirty = true;
        self.new_name.clear();
        self.status = format!("已创建 {name}（未保存）");
    }

    fn save(&mut self) {
        let Some(store) = self.store.as_ref() else {
            self.status = "先选择一个项目目录".to_string();
            return;
        };

        let idx = self.selected;
        let result = store
            .materials()
            .get(idx)
            .map(|loaded| store.save(&loaded.material, &loaded.textures));

        match result {
            Some(Ok(())) => {
                self.dirty = false;
                let name = store
                    .materials()
                    .get(idx)
                    .map(|l| l.file_name.clone())
                    .unwrap_or_default();
                self.status = format!("已保存 {name}");
            }
            Some(Err(err)) => self.status = format!("保存失败: {err}"),
            None => self.status = "没有选中材质".to_string(),
        }
    }
}

/// 渲染右侧参数面板；返回（标量是否变化，贴图槽是否变化）。
fn params_ui(
    ui: &mut egui::Ui,
    m: &mut Material,
    textures: &mut TextureSlots,
    workdir: &Path,
) -> (bool, bool) {
    let mut changed = false;
    let mut textures_changed = false;

    ui.label("基础颜色（线性 RGBA）");
    let mut srgb = Color32::from_rgba_unmultiplied(
        f32_to_u8(linear_to_srgb(m.base_color_factor[0])),
        f32_to_u8(linear_to_srgb(m.base_color_factor[1])),
        f32_to_u8(linear_to_srgb(m.base_color_factor[2])),
        f32_to_u8(m.base_color_factor[3]),
    );
    if ui.color_edit_button_srgba(&mut srgb).changed() {
        m.base_color_factor[0] = srgb_to_linear(u8_to_f32(srgb.r()));
        m.base_color_factor[1] = srgb_to_linear(u8_to_f32(srgb.g()));
        m.base_color_factor[2] = srgb_to_linear(u8_to_f32(srgb.b()));
        m.base_color_factor[3] = u8_to_f32(srgb.a());
        changed = true;
    }

    ui.separator();
    changed |= ui
        .add(egui::Slider::new(&mut m.metallic_factor, 0.0..=1.0).text("金属度"))
        .changed();
    changed |= ui
        .add(egui::Slider::new(&mut m.roughness_factor, 0.0..=1.0).text("粗糙度"))
        .changed();
    changed |= ui
        .add(egui::Slider::new(&mut m.normal_scale, 0.0..=2.0).text("法线强度"))
        .changed();
    changed |= ui
        .add(egui::Slider::new(&mut m.occlusion_strength, 0.0..=1.0).text("AO 强度"))
        .changed();

    ui.separator();
    ui.label("自发光（线性 RGB）");
    let mut e_srgb = [
        f32_to_u8(linear_to_srgb(m.emissive_factor[0])),
        f32_to_u8(linear_to_srgb(m.emissive_factor[1])),
        f32_to_u8(linear_to_srgb(m.emissive_factor[2])),
    ];
    if ui.color_edit_button_srgb(&mut e_srgb).changed() {
        m.emissive_factor = [
            srgb_to_linear(u8_to_f32(e_srgb[0])),
            srgb_to_linear(u8_to_f32(e_srgb[1])),
            srgb_to_linear(u8_to_f32(e_srgb[2])),
        ];
        changed = true;
    }

    ui.separator();
    egui::ComboBox::from_label("透明度模式")
        .selected_text(alpha_mode_label(m.alpha_mode))
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut m.alpha_mode, AlphaMode::Opaque, "不透明");
            ui.selectable_value(&mut m.alpha_mode, AlphaMode::Mask, "镂空");
            ui.selectable_value(&mut m.alpha_mode, AlphaMode::Blend, "混合");
        });
    if m.alpha_mode == AlphaMode::Mask {
        changed |= ui
            .add(egui::Slider::new(&mut m.alpha_cutoff, 0.0..=1.0).text("镂空阈值"))
            .changed();
    }
    changed |= ui.checkbox(&mut m.double_sided, "双面渲染").changed();

    ui.separator();
    ui.label("贴图槽位");
    for slot in TextureSlot::ALL {
        textures_changed |= texture_slot_ui(ui, textures, slot, workdir);
    }

    ui.separator();
    if ui.button("恢复默认").clicked() {
        let name = m.name.clone();
        *m = Material::default();
        m.name = name;
        changed = true;
    }

    (changed, textures_changed)
}

/// 单个贴图槽位行：显示当前路径 + “选择…”/“清空”按钮 + 色彩空间标注。
/// 返回该槽位是否被改动。
fn texture_slot_ui(
    ui: &mut egui::Ui,
    textures: &mut TextureSlots,
    slot: TextureSlot,
    workdir: &Path,
) -> bool {
    let mut changed = false;
    let label = texture_slot_label(slot);

    ui.horizontal(|ui| {
        if let Some(def) = textures.get(slot) {
            ui.label(format!("{label}："));
            ui.label(egui::RichText::new(&def.path).monospace().small());
            let cs = match def.effective_color_space(slot) {
                ColorSpace::Srgb => "sRGB",
                ColorSpace::Linear => "线性",
            };
            ui.label(egui::RichText::new(format!("({cs})")).weak().small());
        } else {
            ui.label(format!("{label}："));
            ui.label(egui::RichText::new("未设置").weak());
        }
    });
    ui.horizontal(|ui| {
        if ui.small_button("选择…").clicked() {
            if let Some(picked) = pick_texture_file(workdir) {
                let path = relative_texture_path(workdir, &picked);
                match textures.get_mut(slot) {
                    Some(def) => {
                        if def.path != path {
                            def.path = path;
                            changed = true;
                        }
                    }
                    None => {
                        textures.set(
                            slot,
                            Some(TextureSlotDefinition {
                                path,
                                color_space: None,
                                sampler: None,
                                scale: None,
                                strength: None,
                            }),
                        );
                        changed = true;
                    }
                }
            }
        }
        if textures.get(slot).is_some() && ui.small_button("清空").clicked() {
            textures.set(slot, None);
            changed = true;
        }
    });
    ui.add_space(2.0);
    changed
}

fn texture_slot_label(slot: TextureSlot) -> &'static str {
    match slot {
        TextureSlot::BaseColor => "基础颜色",
        TextureSlot::MetallicRoughness => "金属度/粗糙度",
        TextureSlot::Normal => "法线",
        TextureSlot::Occlusion => "AO",
        TextureSlot::Emissive => "自发光",
    }
}

fn pick_texture_file(workdir: &Path) -> Option<PathBuf> {
    let textures_dir = workdir.join("assets/textures");
    let start = if textures_dir.is_dir() {
        textures_dir
    } else {
        workdir.to_path_buf()
    };
    rfd::FileDialog::new()
        .add_filter("纹理", &["png", "jpg", "jpeg"])
        .set_directory(start)
        .pick_file()
}

/// 工程内的绝对路径存成相对工程根（`/` 分隔），工程外保持绝对路径。
fn relative_texture_path(workdir: &Path, picked: &Path) -> String {
    let path = picked.strip_prefix(workdir).unwrap_or(picked);
    path.to_string_lossy().replace('\\', "/")
}

fn alpha_mode_label(mode: AlphaMode) -> &'static str {
    match mode {
        AlphaMode::Opaque => "不透明",
        AlphaMode::Mask => "镂空",
        AlphaMode::Blend => "混合",
    }
}

// ── 颜色空间转换：.material.json 存线性，egui 编辑用 sRGB ──

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn f32_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn u8_to_f32(v: u8) -> f32 {
    v as f32 / 255.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srgb_linear_roundtrip() {
        for c in [0.0, 0.1, 0.25, 0.5, 0.75, 1.0] {
            let round = srgb_to_linear(linear_to_srgb(c));
            assert!((round - c).abs() < 1e-4, "roundtrip failed for {c}: {round}");
        }
    }

    #[test]
    fn srgb_mid_gray() {
        // 线性 0.5 对应 sRGB 约 0.735
        assert!((linear_to_srgb(0.5) - 0.735).abs() < 0.005);
    }

    #[test]
    fn relative_texture_path_inside_and_outside_workdir() {
        let workdir = Path::new("D:/proj");
        assert_eq!(
            relative_texture_path(workdir, Path::new("D:/proj/assets/textures/a.png")),
            "assets/textures/a.png"
        );
        assert_eq!(
            relative_texture_path(workdir, Path::new("D:/other/b.png")),
            "D:/other/b.png"
        );
    }
}
