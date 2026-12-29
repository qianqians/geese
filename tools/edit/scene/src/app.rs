//! 三栏 UI、拖放添加模型、场景重建与自动保存。
//!
//! 中央的 3D 画面由 `main.rs` 每帧先渲染到这里（面板只是叠在它上面），本模块只负责
//! UI、输入落点和「什么时候重建场景」。

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use agent_panel::AgentPanel;
use camera::{Camera, CameraMode};
use cgmath::{Matrix4, Point3, Vector3};
use edit_prefs::Prefs;
use egui::{Align, Color32, Layout, RichText};
use render::Light;
use scene::Scene;
use scene::manifest::{Environment, SceneManifest};

use crate::doc::{self, DocError, SceneDoc};
use crate::hierarchy::{self, EntryKind, HierarchyRow};
use crate::inspector;
use crate::models::ModelEntry;
use crate::pick;
use crate::prefab_overrides::{self, OverrideField};
use crate::resources::{self, ResourceEntry, ResourceKind};

/// 记录文件：`<工作目录>/.data/scene.json`。
const PREFS_APP: &str = "scene";
/// 记录键：上次编辑的场景文件。
const PREFS_KEY: &str = "scene";

/// 单个模型导入上限（节点数 / 递归深度），与其它工具同档。
const MAX_OBJECTS: usize = 64;
const MAX_DEPTH: usize = 8;

const WARN: Color32 = Color32::from_rgb(0xff, 0xb4, 0x54);
const ERR: Color32 = Color32::from_rgb(0xff, 0x6b, 0x6b);
const DIM: Color32 = Color32::from_rgb(0x8b, 0x8b, 0x98);
const ACCENT: Color32 = Color32::from_rgb(0x4f, 0x8c, 0xff);

/// 一份已构建好的场景，连同渲染它需要的队列构造器与状态栏计数。
pub struct BuiltScene {
    pub scene: Scene,
    pub scene_renderer: render::SceneRenderer,
    pub model_count: usize,
    pub object_count: usize,
    pub prefab_count: usize,
    pub triangle_count: usize,
    /// 可见内容的包围盒（由对象自己的 aabb 并出来）：`Scene::bounds` 是加载器的全局 AABB，
    /// 空场景/只有微小程序时会给出 ±100 的默认盒，拿它取景会把相机推到几百单位外。
    pub bounds: Option<math::AABB>,
    /// 运行时 SceneObject 下标 → 清单条目（程序化物体 / 模型根对象）。
    pub object_map: Vec<Option<Selection>>,
}

/// UI 里触发、需要跳出闭包再执行的动作（避免与 `self` 的可变借用打架）。
enum Action {
    New,
    Open,
    Save,
    Undo,
    Redo,
}

/// 场景层级选中项（对应场景清单里的 models/objects/prefab_instances 下标）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Model(usize),
    Object(usize),
    Prefab(usize),
}

impl Selection {
    fn from_row(row: &HierarchyRow) -> Self {
        match row.kind {
            EntryKind::Model => Selection::Model(row.index),
            EntryKind::Object => Selection::Object(row.index),
            EntryKind::Prefab => Selection::Prefab(row.index),
        }
    }

    pub fn kind(self) -> EntryKind {
        match self {
            Selection::Model(_) => EntryKind::Model,
            Selection::Object(_) => EntryKind::Object,
            Selection::Prefab(_) => EntryKind::Prefab,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Selection::Model(index) | Selection::Object(index) | Selection::Prefab(index) => index,
        }
    }
}

fn selection_from_index(kind: EntryKind, index: usize) -> Selection {
    match kind {
        EntryKind::Model => Selection::Model(index),
        EntryKind::Object => Selection::Object(index),
        EntryKind::Prefab => Selection::Prefab(index),
    }
}

/// 层级面板里收集、离开闭包后执行的动作。
enum HierarchyAction {
    Select(Selection, bool),
    Add(&'static str),
    Duplicate,
    Delete,
    SetParent(Option<String>),
}

/// Inspector 里收集的 Prefab 覆写动作（离开 UI 闭包后统一写回 JSON 文本）。
enum PrefabAction {
    SetField {
        node: String,
        field: OverrideField,
        value: [f32; 3],
    },
    ClearNode(String),
    ClearAll,
}

/// Transform Gizmo 模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GizmoMode {
    Translate,
    Rotate,
    Scale,
}

/// Gizmo 坐标系（世界轴 / 条目本地轴）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GizmoSpace {
    World,
    Local,
}

/// 一次正在进行的 Gizmo 拖拽（保存开始时的文本与变换，每帧从起点重算）。
struct GizmoDrag {
    mode: GizmoMode,
    axis: usize,
    start_text: String,
    /// [0] = 主选中；其余为多选成员（仅平移时一起移动）。
    start_transforms: Vec<(Selection, hierarchy::EntryTransform)>,
    start_pointer: [f32; 2],
    pivot_screen: [f32; 2],
    axis_world: [f32; 3],
    axis_screen_unit: [f32; 2],
    pixels_per_unit: f32,
    start_angle: f32,
}

/// 画一帧 Gizmo 所需的屏幕几何。
struct GizmoGeometry {
    pivot_screen: [f32; 2],
    tips: [Option<[f32; 2]>; 3],
    axes_world: [[f32; 3]; 3],
    axes_screen_unit: [[f32; 2]; 3],
    pixels_per_unit: [f32; 3],
    rings: [Vec<[f32; 2]>; 3],
}

const MAX_UNDO: usize = 100;

pub struct SceneApp {
    /// 启动参数指定的工作目录；记录、模型列表、文件对话框都围绕它。
    workdir: PathBuf,
    prefs: Prefs,
    doc: SceneDoc,
    built: Option<BuiltScene>,
    /// 最近一次应用失败的原因。
    error: Option<DocError>,
    /// 左栏统一资源列表（assets/** + scripts/**/*.py）。
    resources: Vec<ResourceEntry>,
    /// 资源搜索过滤文本 / 类型筛选。
    resource_filter: String,
    resource_kind: Option<ResourceKind>,
    /// 一次性提示（加模型成功、保存成功等）。
    status: Option<String>,
    camera: Camera,
    aspect: f32,
    /// 下一个场景建好后是否重新取景（打开/新建场景时为真，改 JSON 时为假，免得画面乱跳）。
    frame_on_next_build: bool,
    /// 已经为哪份文本弹过「另存为」，避免用户取消后每次应用都再弹一次。
    prompted_text: Option<String>,
    pub lights: Vec<Light>,
    pub ambient: [f32; 3],
    /// 内嵌的 AI 后台开发聊天面板（首次展开时才连接/拉起 daemon）。
    agent: AgentPanel,
    show_agent: bool,
    /// glTF 导入缓存：跨重建复用未变化的模型导入结果（按内容哈希失效）。
    import_cache: scene::loader::GltfImportCache,
    /// 选中项集合（最后一个是主选中；与层级/视口/Gizmo/Inspector 共用）。
    selected: Vec<Selection>,
    /// 层级大纲搜索过滤文本。
    hierarchy_filter: String,
    /// Gizmo 状态。
    gizmo_mode: GizmoMode,
    gizmo_space: GizmoSpace,
    gizmo_snap: bool,
    gizmo_drag: Option<GizmoDrag>,
    /// 撤销/重做快照（场景 JSON 文本快照）。
    undo_stack: Vec<String>,
    redo_stack: Vec<String>,
    last_snapshot_at: Option<Instant>,
    /// 资源数据库扫描出的 Prefab 清单缓存（UUID → 清单，供预览与 Inspector 覆写表使用）。
    prefab_manifests: HashMap<String, scene::prefab_manifest::PrefabManifest>,
    /// 读取失败的 Prefab 清单（UUID → 错误说明）。
    prefab_errors: HashMap<String, String>,
}

impl SceneApp {
    pub fn new(workdir: PathBuf) -> Self {
        let prefs = Prefs::load_in(&workdir, PREFS_APP);
        let aspect = 16.0 / 9.0;
        let agent = AgentPanel::new(workdir.clone());
        Self {
            resources: resources::scan_resources(&workdir),
            resource_filter: String::new(),
            resource_kind: None,
            doc: SceneDoc::blank(),
            built: None,
            error: None,
            status: None,
            camera: Camera::new(
                CameraMode::Orbit {
                    yaw: -0.7,
                    pitch: 0.35,
                    focal_point: Point3::new(0.0, 0.0, 0.0),
                    distance: 8.0,
                    min_distance: 0.2,
                    max_distance: 2000.0,
                },
                aspect,
            ),
            aspect,
            frame_on_next_build: true,
            prompted_text: None,
            prefs,
            lights: default_lights(),
            ambient: [0.12, 0.12, 0.15],
            agent,
            show_agent: false,
            workdir,
            import_cache: scene::loader::GltfImportCache::new(),
            selected: Vec::new(),
            hierarchy_filter: String::new(),
            gizmo_mode: GizmoMode::Translate,
            gizmo_space: GizmoSpace::World,
            gizmo_snap: false,
            gizmo_drag: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_snapshot_at: None,
            prefab_manifests: HashMap::new(),
            prefab_errors: HashMap::new(),
        }
    }

    /// 启动流程：上次记录的场景（文件仍在）→ 文件对话框 → 空状态（空白场景）。
    pub fn startup(&mut self) {
        let recorded = self
            .prefs
            .last_existing(PREFS_KEY)
            .map(|entry| entry.path.clone());
        match recorded {
            Some(path) => self.open_scene(path),
            None => self.open_dialog(),
        }
    }

    // ── 由 `main.rs` 每帧调用的对外接口 ──

    pub fn update_aspect(&mut self, width: u32, height: u32) {
        self.camera.update_aspect(width, height);
        self.aspect = self.camera.aspect;
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.camera.orbit(dx, dy);
    }

    pub fn pan(&mut self, dx: f32, dy: f32) {
        self.camera.pan(dx, dy);
    }

    pub fn zoom(&mut self, delta: f32) {
        self.camera.zoom(delta);
    }

    pub fn view_projection(&self) -> [[f32; 4]; 4] {
        self.camera.view_projection_raw()
    }

    pub fn camera_position(&self) -> [f32; 3] {
        self.camera.camera_position_raw()
    }

    pub fn built(&self) -> Option<&BuiltScene> {
        self.built.as_ref()
    }

    /// 该解析并重建场景了吗（防抖到点，或新建/打开/拖入模型后的立刻应用）。
    pub fn rebuild_due(&self, now: Instant) -> bool {
        self.doc.due(now)
    }

    /// 解析当前文本并重建场景；成功则按需自动保存。调用方负责先清 GPU 资源缓存。
    pub fn rebuild(&mut self) {
        let text = self.doc.take_attempt();
        let base_dir = self.doc.base_dir(&self.workdir);

        let manifest = match doc::parse_manifest(&text) {
            Ok(manifest) => manifest,
            Err(e) => {
                log::warn!("场景 JSON 解析失败：{e}");
                self.error = Some(e);
                return;
            }
        };

        let base = match base_dir.to_str() {
            Some(base) => base.to_string(),
            None => {
                self.error = Some(DocError {
                    message: format!("场景目录不是合法 UTF-8：{}", base_dir.display()),
                    line: None,
                });
                return;
            }
        };

        // 打开资源数据库（自动补齐缺失的 .meta）并缓存 Prefab 清单：场景里的
        // prefab_instances 通过 UUID 解析到文件，再由 prefab_loader 实例化预览。
        let asset_db = match asset::database::AssetDatabase::open(&self.workdir.to_string_lossy()) {
            Ok(db) => Some(db),
            Err(err) => {
                log::warn!("[prefab] 打开资源数据库失败：{err}");
                None
            }
        };
        self.prefab_manifests.clear();
        self.prefab_errors.clear();
        if let Some(db) = &asset_db {
            for entry in db.entries_of_type(asset::meta::AssetTypeKind::Prefab) {
                let path = db.project_root().join(&entry.path);
                match scene::prefab_loader::load_prefab_manifest(&path.to_string_lossy()) {
                    Ok(prefab) => {
                        self.prefab_manifests.insert(entry.uuid.clone(), prefab);
                    }
                    Err(err) => {
                        self.prefab_errors
                            .insert(entry.uuid.clone(), format!("读取 Prefab {} 失败：{err}", entry.path));
                    }
                }
            }
        }
        let load_result = scene::loader::load_scene_from_manifest_cached(
            &manifest,
            &base,
            MAX_OBJECTS,
            MAX_DEPTH,
            asset_db.as_ref(),
            Some(&mut self.import_cache),
        );
        match load_result {
            Ok(scene) => {
                let triangle_count = scene
                    .objects
                    .iter()
                    .map(|object| object.mesh.indices.len() / 3)
                    .sum();
                let bounds = union_bounds(&scene);
                let object_map = build_object_map(&manifest, &scene);
                self.built = Some(BuiltScene {
                    scene,
                    scene_renderer: render::SceneRenderer::new(render::Material::default()),
                    model_count: manifest.models.len(),
                    object_count: manifest.objects.len(),
                    prefab_count: manifest.prefab_instances.len(),
                    triangle_count,
                    bounds,
                    object_map,
                });
                self.error = None;
                self.apply_environment(&manifest.environment);
                log::info!(
                    "场景重建成功（{}）：模型 {} 个，程序化物体 {} 个，三角面 {}",
                    self.doc.file_name(),
                    manifest.models.len(),
                    manifest.objects.len(),
                    triangle_count
                );
                if self.frame_on_next_build {
                    self.frame_scene();
                    self.frame_on_next_build = false;
                }
                // 选中项越界（删条目/打开别的场景）时剔除
                self.selected.retain(|selected| {
                    let count = match selected {
                        Selection::Model(_) => manifest.models.len(),
                        Selection::Object(_) => manifest.objects.len(),
                        Selection::Prefab(_) => manifest.prefab_instances.len(),
                    };
                    selected.index() < count
                });
                self.autosave();
            }
            Err(e) => {
                log::warn!("加载场景失败：{e}");
                self.error = Some(DocError {
                    message: format!("加载场景失败：{e}"),
                    line: None,
                });
            }
        }
    }

    // ── 文件操作 ──

    fn new_scene(&mut self) {
        self.doc = SceneDoc::blank();
        self.frame_on_next_build = true;
        self.prompted_text = None;
        self.status = Some("新建空白场景".to_string());
    }

    fn open_dialog(&mut self) {
        let start = self.scenes_dir();
        let mut dialog = rfd::FileDialog::new().add_filter("场景 JSON", &["json"]);
        if start.is_dir() {
            dialog = dialog.set_directory(&start);
        } else {
            dialog = dialog.set_directory(&self.workdir);
        }
        if let Some(path) = dialog.pick_file() {
            self.open_scene(path);
        }
    }

    fn open_scene(&mut self, path: PathBuf) {
        match SceneDoc::open(path.clone()) {
            Ok(doc) => {
                self.doc = doc;
                self.frame_on_next_build = true;
                self.prompted_text = None;
                self.status = None;
                self.error = None;
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.prefs.set(PREFS_KEY, name, &path);
            }
            Err(e) => self.error = Some(DocError { message: e, line: None }),
        }
    }

    fn save_now(&mut self) {
        if self.doc.path.is_none() {
            self.save_as_dialog();
            return;
        }
        match self.doc.save() {
            Ok(()) => {
                self.status = Some(format!("已保存 {}", self.doc.file_name()));
                if let Some(path) = self.doc.path.clone() {
                    self.prefs.set(PREFS_KEY, self.doc.file_name(), &path);
                }
            }
            Err(e) => self.error = Some(DocError { message: e, line: None }),
        }
    }

    fn save_as_dialog(&mut self) {
        let dir = self.scenes_dir();
        let mut dialog = rfd::FileDialog::new()
            .add_filter("场景 JSON", &["json"])
            .set_file_name(self.doc.file_name());
        dialog = if dir.is_dir() {
            dialog.set_directory(&dir)
        } else {
            dialog.set_directory(&self.workdir)
        };
        let Some(path) = dialog.save_file() else {
            return;
        };
        match self.doc.write_to(path.clone()) {
            Ok(()) => {
                self.status = Some(format!("已保存 {}", self.doc.file_name()));
                self.prefs.set(PREFS_KEY, self.doc.file_name(), &path);
            }
            Err(e) => self.error = Some(DocError { message: e, line: None }),
        }
    }

    fn scenes_dir(&self) -> PathBuf {
        self.workdir.join("assets/scenes")
    }

    /// 成功应用后才自动写回：有路径就写，没有就弹一次「另存为」（用户取消则不再纠缠）。
    fn autosave(&mut self) {
        if !self.doc.is_dirty() {
            return;
        }
        if self.doc.path.is_some() {
            if let Err(e) = self.doc.save() {
                self.error = Some(DocError { message: e, line: None });
            } else if let Some(path) = self.doc.path.clone() {
                self.prefs.set(PREFS_KEY, self.doc.file_name(), &path);
                self.status = Some(format!("已自动保存 {}", self.doc.file_name()));
            }
            return;
        }
        if self.prompted_text.as_deref() != Some(self.doc.text.as_str()) {
            self.prompted_text = Some(self.doc.text.clone());
            self.save_as_dialog();
        }
    }

    // ── 加模型 / 相机 ──

    /// 拖放落点处加一条 `models` 记录，并立刻应用（不等防抖）。
    fn place_model(&mut self, entry: &ModelEntry, point: [f32; 3]) {
        let base_dir = self.doc.base_dir(&self.workdir);
        match doc::insert_model(&self.doc.text, &base_dir, &entry.path, point) {
            Ok(text) => {
                self.doc.set_text(text, Instant::now());
                self.doc.request_apply();
                self.camera
                    .set_mode_focal_point(Point3::new(point[0], 0.0, point[2]));
                self.status = Some(format!("已加入 {}（{}）", entry.file_name(), point_summary(point)));
                self.prompted_text = None;
            }
            Err(e) => {
                self.error = Some(DocError {
                    message: format!("加入模型失败：{}（先把 JSON 改对）", e),
                    line: e.line,
                });
            }
        }
    }

    // ── 撤销/重做（文本快照）──

    fn push_undo_snapshot(&mut self, coalesce: bool) {
        let now = Instant::now();
        if coalesce {
            if let Some(last) = self.last_snapshot_at {
                if now.duration_since(last) < std::time::Duration::from_millis(700) {
                    self.last_snapshot_at = Some(now);
                    return;
                }
            }
        }
        if self.undo_stack.last() != Some(&self.doc.text) {
            self.undo_stack.push(self.doc.text.clone());
            if self.undo_stack.len() > MAX_UNDO {
                self.undo_stack.remove(0);
            }
            self.redo_stack.clear();
        }
        self.last_snapshot_at = coalesce.then_some(now);
    }

    fn undo(&mut self) {
        let Some(previous) = self.undo_stack.pop() else {
            return;
        };
        self.redo_stack.push(self.doc.text.clone());
        self.doc.set_text(previous, Instant::now());
        self.doc.request_apply();
        self.error = None;
        self.status = Some("已撤销".to_string());
        self.last_snapshot_at = None;
    }

    fn redo(&mut self) {
        let Some(next) = self.redo_stack.pop() else {
            return;
        };
        self.undo_stack.push(self.doc.text.clone());
        self.doc.set_text(next, Instant::now());
        self.doc.request_apply();
        self.error = None;
        self.status = Some("已重做".to_string());
        self.last_snapshot_at = None;
    }

    pub fn gizmo_dragging(&self) -> bool {
        self.gizmo_drag.is_some()
    }

    /// 聚焦主选中条目（F 键）：把轨道相机焦点移到它的世界位置。
    fn focus_selected(&mut self) {
        let Some(selected) = self.primary_selected() else {
            return;
        };
        let Ok(value) = doc::parse_value(&self.doc.text) else {
            return;
        };
        if let Some(position) = hierarchy::entry_world_translation(&value, selected.kind(), selected.index()) {
            self.camera
                .set_mode_focal_point(Point3::new(position[0], position[1], position[2]));
            self.status = Some("已聚焦选中项".to_string());
        }
    }

    /// 开始 Gizmo 拖拽：记录开始文本/变换/屏幕投影。
    fn start_gizmo_drag(&mut self, axis: usize, geometry: &GizmoGeometry, pointer: [f32; 2]) {
        let Some(primary) = self.primary_selected() else {
            return;
        };
        let Ok(root) = doc::parse_value(&self.doc.text) else {
            return;
        };
        let Some(primary_tf) =
            hierarchy::entry_local_transform(&root, primary.kind(), primary.index())
        else {
            return;
        };
        let mut start_transforms = vec![(primary, primary_tf)];
        for sel in &self.selected {
            if *sel == primary {
                continue;
            }
            if let Some(tf) = hierarchy::entry_local_transform(&root, sel.kind(), sel.index()) {
                start_transforms.push((*sel, tf));
            }
        }
        self.push_undo_snapshot(false);
        let start_angle = (pointer[1] - geometry.pivot_screen[1])
            .atan2(pointer[0] - geometry.pivot_screen[0]);
        self.gizmo_drag = Some(GizmoDrag {
            mode: self.gizmo_mode,
            axis,
            start_text: self.doc.text.clone(),
            start_transforms,
            start_pointer: pointer,
            pivot_screen: geometry.pivot_screen,
            axis_world: geometry.axes_world[axis],
            axis_screen_unit: geometry.axes_screen_unit[axis],
            pixels_per_unit: geometry.pixels_per_unit[axis],
            start_angle,
        });
    }

    /// 拖拽中：从 `start_text` 重算当前变换并写回文本（不立刻触发重建，松手才 apply）。
    fn update_gizmo_drag(&mut self, drag: &GizmoDrag, pointer: [f32; 2]) {
        let dx = pointer[0] - drag.start_pointer[0];
        let dy = pointer[1] - drag.start_pointer[1];
        let pixels_along = dx * drag.axis_screen_unit[0] + dy * drag.axis_screen_unit[1];
        let mut delta_units = pixels_along / drag.pixels_per_unit.max(4.0);
        let start_root = match doc::parse_value(&drag.start_text) {
            Ok(value) => value,
            Err(_) => return,
        };
        match drag.mode {
            GizmoMode::Translate => {
                if self.gizmo_snap {
                    delta_units = (delta_units / 0.25).round() * 0.25;
                }
                let axis = Vector3::new(drag.axis_world[0], drag.axis_world[1], drag.axis_world[2]);
                let delta = axis * delta_units;
                let mut next_text = drag.start_text.clone();
                for (selected, start_tf) in &drag.start_transforms {
                    let Some(start_world) = hierarchy::entry_world_translation(
                        &start_root,
                        selected.kind(),
                        selected.index(),
                    ) else {
                        continue;
                    };
                    let world = [
                        start_world[0] + delta.x,
                        start_world[1] + delta.y,
                        start_world[2] + delta.z,
                    ];
                    let Some(local) = hierarchy::local_translation_for_world(
                        &start_root,
                        selected.kind(),
                        selected.index(),
                        world,
                    ) else {
                        continue;
                    };
                    let mut tf = *start_tf;
                    tf.translation = local;
                    if let Ok(updated) =
                        hierarchy::set_local_transform(&next_text, selected.kind(), selected.index(), &tf)
                    {
                        next_text = updated;
                    }
                }
                self.doc.set_text(next_text, Instant::now());
            }
            GizmoMode::Rotate => {
                let mut delta_deg = ((pointer[1] - drag.pivot_screen[1])
                    .atan2(pointer[0] - drag.pivot_screen[0])
                    - drag.start_angle)
                    .to_degrees();
                while delta_deg > 180.0 {
                    delta_deg -= 360.0;
                }
                while delta_deg < -180.0 {
                    delta_deg += 360.0;
                }
                if self.gizmo_snap {
                    delta_deg = (delta_deg / 15.0).round() * 15.0;
                }
                let (selected, start_tf) = &drag.start_transforms[0];
                let mut tf = *start_tf;
                tf.rotation_deg[drag.axis] += delta_deg;
                if let Ok(updated) =
                    hierarchy::set_local_transform(&drag.start_text, selected.kind(), selected.index(), &tf)
                {
                    self.doc.set_text(updated, Instant::now());
                }
            }
            GizmoMode::Scale => {
                if self.gizmo_snap {
                    delta_units = (delta_units / 0.1).round() * 0.1;
                }
                let (selected, start_tf) = &drag.start_transforms[0];
                let mut tf = *start_tf;
                tf.scale[drag.axis] = (tf.scale[drag.axis] + delta_units).max(0.01);
                if let Ok(updated) =
                    hierarchy::set_local_transform(&drag.start_text, selected.kind(), selected.index(), &tf)
                {
                    self.doc.set_text(updated, Instant::now());
                }
            }
        }
    }

    // ── 选中集合 ──

    /// 主选中项（最后一个选中的）。
    pub fn primary_selected(&self) -> Option<Selection> {
        self.selected.last().copied()
    }

    pub fn is_selected(&self, selection: Selection) -> bool {
        self.selected.contains(&selection)
    }

    fn select_only(&mut self, selection: Selection) {
        self.selected.clear();
        self.selected.push(selection);
    }

    fn toggle_selected(&mut self, selection: Selection) {
        if let Some(pos) = self.selected.iter().position(|s| *s == selection) {
            self.selected.remove(pos);
        } else {
            self.selected.push(selection);
        }
    }

    // ── 层级大纲操作（全部通过 JSON 文本真源改动）──

    fn add_object(&mut self, object_type: &str) {
        self.push_undo_snapshot(false);
        let mut text = self.doc.text.clone();
        let parent = if let Some(selected) = self
            .primary_selected()
            .filter(|selection| selection.kind() != EntryKind::Prefab)
        {
            // 选中项没有 id 时先补一个，保证新物体能挂在它下面。
            match hierarchy::ensure_entry_id(&text, selected.kind(), selected.index()) {
                Ok((updated, id)) => {
                    text = updated;
                    Some(id)
                }
                Err(_) => None,
            }
        } else {
            None
        };
        match hierarchy::insert_object(&text, object_type, parent.as_deref()) {
            Ok((updated, index)) => {
                self.doc.set_text(updated, Instant::now());
                self.doc.request_apply();
                self.select_only(Selection::Object(index));
                self.error = None;
                self.status = Some(format!("已添加 {object_type}"));
                self.prompted_text = None;
            }
            Err(err) => self.error = Some(err),
        }
    }

    fn duplicate_selected(&mut self) {
        let Some(selected) = self.primary_selected() else {
            return;
        };
        self.push_undo_snapshot(false);
        match hierarchy::duplicate_entry(&self.doc.text, selected.kind(), selected.index()) {
            Ok((text, index, id)) => {
                self.doc.set_text(text, Instant::now());
                self.doc.request_apply();
                self.select_only(selection_from_index(selected.kind(), index));
                self.error = None;
                self.status = Some(format!("已复制为 {id}"));
                self.prompted_text = None;
            }
            Err(err) => self.error = Some(err),
        }
    }

    fn delete_selected(&mut self) {
        let Some(selected) = self.primary_selected() else {
            return;
        };
        self.push_undo_snapshot(false);
        match hierarchy::delete_entry(&self.doc.text, selected.kind(), selected.index()) {
            Ok(text) => {
                self.doc.set_text(text, Instant::now());
                self.doc.request_apply();
                self.selected.clear();
                self.error = None;
                self.status = Some("已删除选中条目".to_string());
                self.prompted_text = None;
            }
            Err(err) => self.error = Some(err),
        }
    }

    fn set_selected_parent(&mut self, parent: Option<String>) {
        let Some(selected) = self.primary_selected() else {
            return;
        };
        if selected.kind() == EntryKind::Prefab {
            return;
        }
        self.push_undo_snapshot(false);
        match hierarchy::set_parent(
            &self.doc.text,
            selected.kind(),
            selected.index(),
            parent.as_deref(),
        ) {
            Ok(text) => {
                self.doc.set_text(text, Instant::now());
                self.doc.request_apply();
                self.error = None;
                self.status = Some(match parent {
                    Some(id) => format!("父级设为 {id}"),
                    None => "已设为根节点".to_string(),
                });
                self.prompted_text = None;
            }
            Err(err) => self.error = Some(err),
        }
    }

    fn apply_environment(&mut self, environment: &Environment) {
        self.ambient = environment.ambient;
        self.lights.clear();
        for light in &environment.directional_lights {
            self.lights.push(Light::directional(
                light.direction,
                light.color,
                light.intensity,
            ));
        }
        if self.lights.is_empty() {
            // 场景没写光照时给一盏默认方向光，否则预览一片黑。
            self.lights = default_lights();
        }
    }

    /// 按场景包围盒重新取景。
    fn frame_scene(&mut self) {
        let Some(built) = &self.built else {
            return;
        };
        let (center, radius) = match built.bounds {
            Some(bounds) => {
                let size = bounds.size();
                let radius = size.x.max(size.y).max(size.z) * 0.5;
                (bounds.center(), radius)
            }
            None => (Point3::new(0.0, 0.0, 0.0), 3.0),
        };
        let radius = if radius.is_finite() && radius > 0.01 {
            radius.min(500.0)
        } else {
            3.0
        };
        // 很小的场景（一个小方块）按比例算出来的距离会把相机贴到物体脸上，给个下限。
        let distance = (radius * 2.6).max(2.5);
        self.camera = Camera::new(
            CameraMode::Orbit {
                yaw: -0.7,
                pitch: 0.35,
                focal_point: center,
                distance,
                min_distance: 0.1,
                max_distance: 2000.0,
            },
            self.aspect,
        );
    }

    fn refresh_resources(&mut self) {
        self.resources = resources::scan_resources(&self.workdir);
        self.status = Some(format!("资源 {} 个", self.resources.len()));
    }

    // ── UI ──

    pub fn ui(&mut self, ctx: &egui::Context) {
        let save_shortcut = ctx.input_mut(|input| {
            input.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::S,
            ))
        });

        // 非文本输入时：撤销/重做 + Gizmo 快捷键
        if !ctx.wants_keyboard_input() {
            let undo_shortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Z);
            let redo_shift = egui::KeyboardShortcut::new(
                egui::Modifiers {
                    command: true,
                    shift: true,
                    ..Default::default()
                },
                egui::Key::Z,
            );
            let redo_y = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Y);
            let undo = ctx.input_mut(|input| input.consume_shortcut(&undo_shortcut));
            let redo = ctx.input_mut(|input| {
                input.consume_shortcut(&redo_shift) || input.consume_shortcut(&redo_y)
            });
            if undo {
                self.undo();
            }
            if redo {
                self.redo();
            }
            let (key_w, key_e, key_r, key_x, key_f, key_delete) = ctx.input(|input| {
                (
                    input.key_pressed(egui::Key::W),
                    input.key_pressed(egui::Key::E),
                    input.key_pressed(egui::Key::R),
                    input.key_pressed(egui::Key::X),
                    input.key_pressed(egui::Key::F),
                    input.key_pressed(egui::Key::Delete)
                        || input.key_pressed(egui::Key::Backspace),
                )
            });
            if key_w {
                self.gizmo_mode = GizmoMode::Translate;
            }
            if key_e {
                self.gizmo_mode = GizmoMode::Rotate;
            }
            if key_r {
                self.gizmo_mode = GizmoMode::Scale;
            }
            if key_x {
                self.gizmo_space = if self.gizmo_space == GizmoSpace::World {
                    GizmoSpace::Local
                } else {
                    GizmoSpace::World
                };
            }
            if key_f {
                self.focus_selected();
            }
            if key_delete {
                self.delete_selected();
            }
        }

        egui::TopBottomPanel::top("scene_toolbar").show(ctx, |ui| self.toolbar_ui(ui));
        egui::TopBottomPanel::bottom("scene_status").show(ctx, |ui| self.status_ui(ui));
        egui::SidePanel::left("scene_hierarchy")
            .resizable(true)
            .default_width(260.0)
            .width_range(210.0..=520.0)
            .show(ctx, |ui| self.hierarchy_ui(ui));
        egui::SidePanel::left("scene_resources")
            .resizable(true)
            .default_width(230.0)
            .width_range(180.0..=480.0)
            .show(ctx, |ui| self.resources_ui(ui));
        egui::SidePanel::right("scene_json")
            .resizable(true)
            .default_width(420.0)
            .width_range(260.0..=1000.0)
            .show(ctx, |ui| {
                egui::TopBottomPanel::top("scene_inspector")
                    .resizable(true)
                    .default_height(330.0)
                    .height_range(140.0..=720.0)
                    .show_inside(ui, |ui| self.inspector_ui(ui));
                self.json_ui(ui);
            });
        if self.show_agent {
            egui::SidePanel::right("scene_agent")
                .resizable(true)
                .default_width(360.0)
                .width_range(280.0..=760.0)
                .show(ctx, |ui| self.agent.ui(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| self.preview_ui(ui));

        if save_shortcut {
            self.save_now();
        }
    }

    fn toolbar_ui(&mut self, ui: &mut egui::Ui) {
        let mut action: Option<Action> = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new("scene").strong().color(ACCENT));
            ui.separator();
            ui.label(RichText::new(self.doc.file_name()).strong());
            if self.doc.is_dirty() {
                ui.label(RichText::new("● 未保存").color(WARN));
            } else {
                ui.label(RichText::new("已保存").color(DIM));
            }
            ui.separator();
            if ui
                .add_enabled(!self.undo_stack.is_empty(), egui::Button::new("撤销"))
                .clicked()
            {
                action = Some(Action::Undo);
            }
            if ui
                .add_enabled(!self.redo_stack.is_empty(), egui::Button::new("重做"))
                .clicked()
            {
                action = Some(Action::Redo);
            }
            ui.separator();
            if ui
                .selectable_label(self.gizmo_mode == GizmoMode::Translate, "移动(W)")
                .clicked()
            {
                self.gizmo_mode = GizmoMode::Translate;
            }
            if ui
                .selectable_label(self.gizmo_mode == GizmoMode::Rotate, "旋转(E)")
                .clicked()
            {
                self.gizmo_mode = GizmoMode::Rotate;
            }
            if ui
                .selectable_label(self.gizmo_mode == GizmoMode::Scale, "缩放(R)")
                .clicked()
            {
                self.gizmo_mode = GizmoMode::Scale;
            }
            if ui
                .selectable_label(self.gizmo_space == GizmoSpace::World, "世界(X)")
                .clicked()
            {
                self.gizmo_space = if self.gizmo_space == GizmoSpace::World {
                    GizmoSpace::Local
                } else {
                    GizmoSpace::World
                };
            }
            ui.checkbox(&mut self.gizmo_snap, "吸附");

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("保存").clicked() {
                    action = Some(Action::Save);
                }
                if ui.button("AI 助手").clicked() {
                    self.show_agent = !self.show_agent;
                }
                if ui.button("打开…").clicked() {
                    action = Some(Action::Open);
                }
                if ui.button("新建").clicked() {
                    action = Some(Action::New);
                }
                ui.separator();
                ui.label(
                    RichText::new(format!("工作目录 {}", self.workdir.display())).color(DIM),
                );
            });
        });

        match action {
            Some(Action::New) => self.new_scene(),
            Some(Action::Open) => self.open_dialog(),
            Some(Action::Save) => self.save_now(),
            Some(Action::Undo) => self.undo(),
            Some(Action::Redo) => self.redo(),
            None => {}
        }
    }

    fn status_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            match &self.built {
                Some(built) => {
                    ui.label(
                        RichText::new(format!(
                            "模型 {} · 程序化物体 {} · 三角面 {}",
                            built.model_count, built.object_count, built.triangle_count
                        ))
                        .color(DIM),
                    );
                    if built.prefab_count > 0 {
                        ui.label(
                            RichText::new(format!(
                                "Prefab 实例 {}",
                                built.prefab_count
                            ))
                            .color(DIM),
                        );
                    }
                }
                None => {
                    ui.label(RichText::new("空场景").color(DIM));
                }
            }

            if let Some(error) = &self.error {
                ui.label(RichText::new(format!("✖ {error}")).color(ERR));
            } else if let Some(status) = &self.status {
                ui.label(RichText::new(status.clone()).color(DIM));
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new("左键旋转/点选 · 中键平移 · 滚轮缩放 · W/E/R Gizmo · X 世界/本地 · F 聚焦").color(DIM));
            });
        });
    }

    fn hierarchy_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("层级").strong());
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("搜索");
            ui.add(
                egui::TextEdit::singleline(&mut self.hierarchy_filter)
                    .desired_width(150.0)
                    .hint_text("id / 类型"),
            );
        });

        let mut action: Option<HierarchyAction> = None;
        ui.horizontal_wrapped(|ui| {
            for object_type in ["cube", "sphere", "cylinder", "plane"] {
                if ui.small_button(format!("+ {object_type}")).clicked() {
                    action = Some(HierarchyAction::Add(object_type));
                }
            }
        });

        let parsed = doc::parse_value(&self.doc.text);
        let root = parsed.as_ref().ok();

        if let Some(selected) = self.primary_selected() {
            ui.separator();
            ui.horizontal(|ui| {
                let label = match selected {
                    Selection::Model(index) => format!("模型 #{index}"),
                    Selection::Object(index) => format!("物件 #{index}"),
                    Selection::Prefab(index) => format!("Prefab #{index}"),
                };
                ui.label(RichText::new(label).color(DIM));
                if ui.small_button("复制").clicked() {
                    action = Some(HierarchyAction::Duplicate);
                }
                if ui.small_button("删除").clicked() {
                    action = Some(HierarchyAction::Delete);
                }
            });
            if selected.kind() != EntryKind::Prefab {
                if let Some(root) = root {
                    let current_parent =
                        hierarchy::parent_of(root, selected.kind(), selected.index());
                    let candidates =
                        hierarchy::parent_candidates(root, selected.kind(), selected.index());
                    let current_text = current_parent
                        .clone()
                        .unwrap_or_else(|| "根节点".to_string());
                    egui::ComboBox::from_id_salt("scene_hierarchy_parent")
                        .selected_text(format!("父级：{current_text}"))
                        .width(230.0)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(current_parent.is_none(), "根节点")
                                .clicked()
                                && current_parent.is_some()
                            {
                                action = Some(HierarchyAction::SetParent(None));
                            }
                            for (id, label) in &candidates {
                                let is_current = current_parent.as_deref() == Some(id.as_str());
                                if ui
                                    .selectable_label(is_current, format!("{label} [{id}]"))
                                    .clicked()
                                    && !is_current
                                {
                                    action = Some(HierarchyAction::SetParent(Some(id.clone())));
                                }
                            }
                        });
                }
            }
        }

        ui.separator();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let Some(root) = root else {
                    ui.label(
                        RichText::new("JSON 解析失败，层级大纲暂不可用").color(ERR).small(),
                    );
                    return;
                };
                let rows = hierarchy::build_rows(root);
                let visible = hierarchy::filter_rows(&rows, &self.hierarchy_filter);
                if visible.is_empty() {
                    ui.label(RichText::new("（空 / 无匹配条目）").small().color(DIM));
                    return;
                }
                let additive = ui.input(|i| {
                    i.modifiers.shift || i.modifiers.ctrl || i.modifiers.command
                });
                for row in &visible {
                    let selection = Selection::from_row(row);
                    let is_selected = self.is_selected(selection);
                    ui.horizontal(|ui| {
                        ui.add_space(row.depth as f32 * 14.0);
                        let prefix = if row.has_children { "▾ " } else { "· " };
                        if ui
                            .selectable_label(is_selected, format!("{prefix}{}", row.label))
                            .clicked()
                        {
                            action = Some(HierarchyAction::Select(selection, additive));
                        }
                    });
                }
            });

        match action {
            Some(HierarchyAction::Select(selection, additive)) => {
                if additive {
                    self.toggle_selected(selection);
                } else {
                    self.select_only(selection);
                }
                self.status = Some(format!("已选中 {:?}", selection));
            }
            Some(HierarchyAction::Add(object_type)) => self.add_object(object_type),
            Some(HierarchyAction::Duplicate) => self.duplicate_selected(),
            Some(HierarchyAction::Delete) => self.delete_selected(),
            Some(HierarchyAction::SetParent(parent)) => self.set_selected_parent(parent),
            None => {}
        }
    }

    fn resources_ui(&mut self, ui: &mut egui::Ui) {
        let mut refresh = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("资源").strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("刷新").clicked() {
                    refresh = true;
                }
            });
        });
        ui.separator();
        ui.add(
            egui::TextEdit::singleline(&mut self.resource_filter)
                .desired_width(f32::INFINITY)
                .hint_text("搜索路径/文件名"),
        );
        ui.horizontal(|ui| {
            ui.label("类型");
            let selected = self
                .resource_kind
                .map(|kind| kind.label())
                .unwrap_or("全部类型");
            egui::ComboBox::from_id_salt("scene_resource_kind")
                .selected_text(selected)
                .width(140.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.resource_kind, None, "全部类型");
                    for kind in ResourceKind::ALL {
                        ui.selectable_value(&mut self.resource_kind, Some(kind), kind.label());
                    }
                });
        });
        ui.separator();

        if self.resources.is_empty() {
            ui.label(RichText::new("assets/ 与 scripts/ 下没有资源").color(DIM));
            ui.label(
                RichText::new("放入模型/贴图/脚本等后点「刷新」")
                    .small()
                    .color(DIM),
            );
        } else {
            let filtered = resources::filter_resources(
                &self.resources,
                &self.resource_filter,
                self.resource_kind,
            );
            if filtered.is_empty() {
                ui.label(RichText::new("没有匹配的资源").color(DIM));
            } else {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for kind in ResourceKind::ALL {
                            let entries: Vec<&ResourceEntry> = filtered
                                .iter()
                                .copied()
                                .filter(|entry| entry.kind == kind)
                                .collect();
                            if entries.is_empty() {
                                continue;
                            }
                            egui::CollapsingHeader::new(format!(
                                "{} ({})",
                                kind.label(),
                                entries.len()
                            ))
                            .default_open(true)
                            .show(ui, |ui| {
                                for entry in entries {
                                    let tooltip = resources::entry_tooltip(entry);
                                    if let Some(model) = &entry.model {
                                        let id = ui.make_persistent_id((
                                            "resource_model",
                                            &entry.rel,
                                        ));
                                        ui.dnd_drag_source(id, model.clone(), |ui| {
                                            ui.label(format!("▣ {}", entry.file_name()));
                                        })
                                        .response
                                        .on_hover_text(tooltip);
                                    } else {
                                        ui.label(format!("▫ {}", entry.file_name()))
                                            .on_hover_text(tooltip);
                                    }
                                }
                            });
                        }
                    });
            }
        }

        ui.separator();
        ui.label(RichText::new("把模型拖到中间画面放置").small().color(DIM));
        if refresh {
            self.refresh_resources();
        }
    }

    fn json_ui(&mut self, ui: &mut egui::Ui) {
        let mut format = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("场景 JSON").strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("格式化").clicked() {
                    format = true;
                }
                ui.label(RichText::new("停顿后自动应用").small().color(DIM));
            });
        });
        ui.separator();

        if let Some(error) = &self.error {
            let text = format!("✖ {error}");
            egui::TopBottomPanel::bottom("scene_json_error").show_inside(ui, |ui| {
                ui.add_space(4.0);
                ui.label(RichText::new(text).color(ERR).small());
                ui.add_space(2.0);
                ui.label(
                    RichText::new("画面停在上一版有效场景")
                        .small()
                        .color(DIM),
                );
                ui.add_space(4.0);
            });
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show_inside(ui, |ui| {
                let mut text = std::mem::take(&mut self.doc.text);
                let rows = text.lines().count().max(1);
                let line_height = ui.text_style_height(&egui::TextStyle::Monospace);
                let numbers = (1..=rows)
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join("\n");

                let mut changed = false;
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            ui.add_space(6.0);
                            ui.label(RichText::new(numbers).monospace().color(DIM));
                            ui.add_space(2.0);
                            let response = ui.add_sized(
                                [
                                    ui.available_width(),
                                    rows as f32 * line_height + line_height,
                                ],
                                egui::TextEdit::multiline(&mut text)
                                    .code_editor()
                                    .desired_width(f32::INFINITY)
                                    .frame(false),
                            );
                            changed = response.changed();
                        });
                    });

                // 顺序要紧：先 `set_text` 记时间戳，否则防抖计时永远不启动。
                if changed {
                    self.doc.set_text(text, Instant::now());
                } else {
                    self.doc.text = text;
                }
            });

        if format {
            match doc::parse_value(&self.doc.text) {
                Ok(value) => {
                    let pretty = doc::pretty(&value);
                    self.doc.set_text(pretty, Instant::now());
                }
                Err(e) => self.error = Some(e),
            }
        }
    }

    fn inspector_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Inspector").strong().color(ACCENT));
            if let Some(primary) = self.primary_selected() {
                ui.label(
                    RichText::new(format!(
                        "{} #{}",
                        primary.kind().label_prefix(),
                        primary.index()
                    ))
                    .small()
                    .color(DIM),
                );
                if self.selected.len() > 1 {
                    ui.label(
                        RichText::new(format!("共 {} 项 · 仅编辑主选中", self.selected.len()))
                            .small()
                            .color(WARN),
                    );
                }
            }
        });
        ui.separator();

        let Some(primary) = self.primary_selected() else {
            ui.label(
                RichText::new("未选中条目。\n在层级大纲或视口里点击一个对象。")
                    .small()
                    .color(DIM),
            );
            return;
        };
        let Ok(root) = doc::parse_value(&self.doc.text) else {
            ui.label(
                RichText::new("场景 JSON 解析失败，Inspector 暂不可用")
                    .small()
                    .color(ERR),
            );
            return;
        };
        let Some(before) = inspector::read_entry(&root, primary.kind(), primary.index()) else {
            ui.label(RichText::new("当前选中的条目已不存在").small().color(DIM));
            return;
        };
        let mut after = before.clone();
        let mut changed = false;

        // Prefab 覆写表数据（全部在闭包外克隆出来，避免与 `self` 的可变借用打架）
        let mut prefab_actions: Vec<PrefabAction> = Vec::new();
        let prefab_view = if primary.kind() == EntryKind::Prefab {
            let uuid = after.prefab_uuid.clone().unwrap_or_default();
            self.prefab_manifests.get(&uuid).map(|manifest| {
                (
                    prefab_overrides::node_entries(manifest),
                    prefab_overrides::instance_overrides(&root, primary.index())
                        .unwrap_or_default(),
                )
            })
        } else {
            None
        };
        let prefab_error = if primary.kind() == EntryKind::Prefab && prefab_view.is_none() {
            let uuid = after.prefab_uuid.clone().unwrap_or_default();
            Some(
                self.prefab_errors
                    .get(&uuid)
                    .cloned()
                    .unwrap_or_else(|| {
                        if uuid.trim().is_empty() {
                            "缺少 prefab_uuid".to_string()
                        } else {
                            format!("找不到 Prefab 资源（uuid={uuid}）；确认 assets/ 下有对应 .prefab.json 及其 .meta")
                        }
                    }),
            )
        } else {
            None
        };

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.label(RichText::new("基本").strong().small());
                egui::Grid::new("scene_inspector_basic")
                    .num_columns(2)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("id");
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut after.id)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("条目唯一 id"),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        ui.end_row();

                        ui.label("父级");
                        if primary.kind() == EntryKind::Prefab {
                            ui.label(RichText::new("Prefab 不支持父级").small().color(DIM));
                        } else {
                            let candidates = hierarchy::parent_candidates(
                                &root,
                                primary.kind(),
                                primary.index(),
                            );
                            let selected_label = after
                                .parent
                                .clone()
                                .unwrap_or_else(|| "根节点".to_string());
                            egui::ComboBox::from_id_salt("scene_inspector_parent")
                                .selected_text(selected_label)
                                .width(180.0)
                                .show_ui(ui, |ui| {
                                    if ui
                                        .selectable_value(&mut after.parent, None, "根节点")
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                    for (id, label) in &candidates {
                                        if ui
                                            .selectable_value(
                                                &mut after.parent,
                                                Some(id.clone()),
                                                format!("{id} · {label}"),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    }
                                });
                        }
                        ui.end_row();
                    });

                ui.add_space(6.0);
                ui.label(RichText::new("变换").strong().small());
                egui::Grid::new("scene_inspector_transform")
                    .num_columns(4)
                    .spacing([6.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("");
                        ui.label(RichText::new("X").small().color(DIM));
                        ui.label(RichText::new("Y").small().color(DIM));
                        ui.label(RichText::new("Z").small().color(DIM));
                        ui.end_row();
                        inspector_drag_row(
                            ui,
                            "位置",
                            &mut after.transform.translation,
                            0.05,
                            &mut changed,
                        );
                        inspector_drag_row(
                            ui,
                            "旋转°",
                            &mut after.transform.rotation_deg,
                            0.5,
                            &mut changed,
                        );
                        inspector_drag_row(
                            ui,
                            "缩放",
                            &mut after.transform.scale,
                            0.05,
                            &mut changed,
                        );
                    });

                ui.add_space(6.0);
                match primary.kind() {
                    EntryKind::Object => {
                        ui.label(RichText::new("物件").strong().small());
                        egui::Grid::new("scene_inspector_object")
                            .num_columns(2)
                            .spacing([8.0, 4.0])
                            .show(ui, |ui| {
                                ui.label("类型");
                                let mut object_type = after
                                    .object_type
                                    .clone()
                                    .unwrap_or_else(|| "cube".to_string());
                                egui::ComboBox::from_id_salt("scene_inspector_object_type")
                                    .selected_text(object_type.clone())
                                    .width(150.0)
                                    .show_ui(ui, |ui| {
                                        for kind in ["plane", "cube", "sphere", "cylinder"] {
                                            if ui
                                                .selectable_value(
                                                    &mut object_type,
                                                    kind.to_string(),
                                                    kind,
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                        }
                                    });
                                if after.object_type.as_deref() != Some(object_type.as_str()) {
                                    after.object_type = Some(object_type);
                                    changed = true;
                                }
                                ui.end_row();

                                ui.label("颜色");
                                let mut color = after.color.unwrap_or([0.5, 0.5, 0.5]);
                                if ui.color_edit_button_rgb(&mut color).changed() {
                                    after.color = Some(color);
                                    changed = true;
                                }
                                ui.end_row();

                                ui.label("tag");
                                let mut tag = after.tag.clone().unwrap_or_default();
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(&mut tag)
                                            .desired_width(f32::INFINITY)
                                            .hint_text("可选 tag（如 player_spawn）"),
                                    )
                                    .changed()
                                {
                                    after.tag = if tag.trim().is_empty() {
                                        None
                                    } else {
                                        Some(tag)
                                    };
                                    changed = true;
                                }
                                ui.end_row();
                            });
                    }
                    EntryKind::Model => {
                        ui.label(RichText::new("模型").strong().small());
                        egui::Grid::new("scene_inspector_model")
                            .num_columns(2)
                            .spacing([8.0, 4.0])
                            .show(ui, |ui| {
                                ui.label("path");
                                let mut path = after.model_path.clone().unwrap_or_default();
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(&mut path)
                                            .desired_width(f32::INFINITY)
                                            .hint_text("assets/models/xxx.gltf"),
                                    )
                                    .changed()
                                {
                                    after.model_path = Some(path);
                                    changed = true;
                                }
                                ui.end_row();
                            });
                    }
                    EntryKind::Prefab => {
                        ui.label(RichText::new("Prefab").strong().small());
                        egui::Grid::new("scene_inspector_prefab")
                            .num_columns(2)
                            .spacing([8.0, 4.0])
                            .show(ui, |ui| {
                                ui.label("prefab_uuid");
                                let mut uuid = after.prefab_uuid.clone().unwrap_or_default();
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(&mut uuid)
                                            .desired_width(f32::INFINITY),
                                    )
                                    .changed()
                                {
                                    after.prefab_uuid = Some(uuid);
                                    changed = true;
                                }
                                ui.end_row();
                            });
                        if let Some(error) = &prefab_error {
                            ui.label(RichText::new(error).color(ERR).small());
                        } else if let Some((nodes, overrides)) = &prefab_view {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("覆写表").strong().small());
                                if !overrides.is_empty()
                                    && ui.small_button("还原全部").clicked()
                                {
                                    prefab_actions.push(PrefabAction::ClearAll);
                                }
                            });
                            if nodes.is_empty() {
                                ui.label(RichText::new("Prefab 没有可覆写的节点").small().color(DIM));
                            }
                            for node in nodes {
                                let node_override = overrides.get(&node.path);
                                let has_override = node_override.is_some_and(|entry| {
                                    entry.translation.is_some()
                                        || entry.rotation.is_some()
                                        || entry.scale.is_some()
                                        || entry.color.is_some()
                                });
                                let title = format!("{}  ·  {}", node.path, node.kind);
                                egui::CollapsingHeader::new(title)
                                    .id_salt(format!("prefab_node_{}", node.path))
                                    .default_open(has_override)
                                    .show(ui, |ui| {
                                        let mut translation = node_override
                                            .and_then(|entry| entry.translation)
                                            .unwrap_or(node.transform.translation);
                                        if override_vec3_row(ui, "平移", &mut translation, 0.05) {
                                            prefab_actions.push(PrefabAction::SetField {
                                                node: node.path.clone(),
                                                field: OverrideField::Translation,
                                                value: translation,
                                            });
                                        }
                                        let mut rotation = node_override
                                            .and_then(|entry| entry.rotation)
                                            .unwrap_or(node.transform.rotation);
                                        if override_vec3_row(ui, "旋转", &mut rotation, 0.5) {
                                            prefab_actions.push(PrefabAction::SetField {
                                                node: node.path.clone(),
                                                field: OverrideField::Rotation,
                                                value: rotation,
                                            });
                                        }
                                        let mut scale = node_override
                                            .and_then(|entry| entry.scale)
                                            .unwrap_or(node.transform.scale);
                                        if override_vec3_row(ui, "缩放", &mut scale, 0.05) {
                                            prefab_actions.push(PrefabAction::SetField {
                                                node: node.path.clone(),
                                                field: OverrideField::Scale,
                                                value: scale,
                                            });
                                        }
                                        if let Some(base_color) = node.color {
                                            let mut color = node_override
                                                .and_then(|entry| entry.color)
                                                .unwrap_or(base_color);
                                            ui.horizontal(|ui| {
                                                ui.label("颜色");
                                                if ui.color_edit_button_rgb(&mut color).changed() {
                                                    prefab_actions.push(PrefabAction::SetField {
                                                        node: node.path.clone(),
                                                        field: OverrideField::Color,
                                                        value: color,
                                                    });
                                                }
                                            });
                                        }
                                        if has_override
                                            && ui.small_button("还原该节点").clicked()
                                        {
                                            prefab_actions.push(PrefabAction::ClearNode(
                                                node.path.clone(),
                                            ));
                                        }
                                    });
                            }
                            ui.label(
                                RichText::new("覆写写入 prefab_instances[].overrides，自动重建预览并可撤销。")
                                    .small()
                                    .color(DIM),
                            );
                        }
                    }
                }

                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "脚本 {} 个（在 JSON 中编辑）",
                        before.script_count
                    ))
                    .small()
                    .color(DIM),
                );
            });

        if changed && after != before {
            self.push_undo_snapshot(true);
            match inspector::apply_edit(
                &self.doc.text,
                primary.kind(),
                primary.index(),
                &before,
                &after,
            ) {
                Ok(text) => {
                    self.doc.set_text(text, Instant::now());
                    self.error = None;
                    self.prompted_text = None;
                    self.status = Some("Inspector 已修改".to_string());
                }
                Err(err) => self.error = Some(err),
            }
        }
        if !prefab_actions.is_empty() {
            self.apply_prefab_actions(primary, prefab_actions);
        }
    }

    fn apply_prefab_actions(&mut self, primary: Selection, actions: Vec<PrefabAction>) {
        if primary.kind() != EntryKind::Prefab {
            return;
        }
        let mut text = self.doc.text.clone();
        let mut immediate = false;
        for action in actions {
            let next = match action {
                PrefabAction::SetField {
                    node,
                    field,
                    value,
                } => prefab_overrides::set_override(
                    &text,
                    primary.index(),
                    &node,
                    field,
                    value,
                ),
                PrefabAction::ClearNode(node) => {
                    immediate = true;
                    prefab_overrides::clear_node_override(&text, primary.index(), &node)
                }
                PrefabAction::ClearAll => {
                    immediate = true;
                    prefab_overrides::clear_all_overrides(&text, primary.index())
                }
            };
            match next {
                Ok(updated) => text = updated,
                Err(err) => {
                    self.error = Some(err);
                    return;
                }
            }
        }
        if text != self.doc.text {
            self.push_undo_snapshot(true);
            self.doc.set_text(text, Instant::now());
            if immediate {
                self.doc.request_apply();
            }
            self.error = None;
            self.prompted_text = None;
            self.status = Some("Prefab 覆写已修改".to_string());
        }
    }

    fn preview_ui(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        let response = ui.allocate_rect(rect, egui::Sense::click_and_drag());

        let screen = ui.ctx().screen_rect().size();
        let viewport = [screen.x.max(1.0), screen.y.max(1.0)];
        let view_projection = self.camera.view_projection_matrix();
        let camera_position = self.camera_position();

        let hover_payload = response.dnd_hover_payload::<ModelEntry>();
        let drop_payload = response.dnd_release_payload::<ModelEntry>();
        let pointer = ui.input(|i| i.pointer.hover_pos());
        let pointer_pos = ui.input(|i| i.pointer.latest_pos()).or(pointer);
        let pointer_down = ui.input(|i| i.pointer.primary_down());
        let pointer_pressed = ui.input(|i| i.pointer.primary_pressed());
        let multi_modifier = ui.input(|i| {
            i.modifiers.shift || i.modifiers.ctrl || i.modifiers.command
        });
        let payload_active = egui::DragAndDrop::has_any_payload(ui.ctx());

        let drop_point = pointer
            .filter(|_| hover_payload.is_some())
            .and_then(|p| pick::ground_point([p.x, p.y], viewport, &view_projection));

        let parsed = doc::parse_value(&self.doc.text);
        let root_value = parsed.as_ref().ok();
        let primary = self.primary_selected();

        let gizmo_geometry = match (primary, root_value) {
            (Some(primary), Some(root)) => build_gizmo_geometry(
                root,
                primary,
                self.gizmo_mode,
                self.gizmo_space,
                camera_position,
                viewport,
                &view_projection,
            ),
            _ => None,
        };

        // ── 1) 更新进行中的 Gizmo 拖拽（松手才 request_apply 重建）──
        let had_gizmo_drag = self.gizmo_drag.is_some();
        if let Some(drag) = self.gizmo_drag.take() {
            if pointer_down {
                let current = pointer_pos
                    .map(|p| [p.x, p.y])
                    .unwrap_or(drag.start_pointer);
                self.update_gizmo_drag(&drag, current);
                self.gizmo_drag = Some(drag);
            } else {
                self.doc.request_apply();
                self.status = Some("变换已应用".to_string());
            }
        }

        // ── 2) 按下时命中 Gizmo 手柄则开始拖拽（否则走相机旋转/点选）──
        let mut started_gizmo = false;
        if !had_gizmo_drag
            && self.gizmo_drag.is_none()
            && pointer_pressed
            && !payload_active
        {
            if let (Some(geometry), Some(pointer)) = (&gizmo_geometry, pointer_pos) {
                if rect.contains(pointer) {
                    if let Some(axis) =
                        hit_test_gizmo(geometry, [pointer.x, pointer.y], self.gizmo_mode)
                    {
                        self.start_gizmo_drag(axis, geometry, [pointer.x, pointer.y]);
                        started_gizmo = true;
                    }
                }
            }
        }

        // ── 3) 视口单击：拾取对象（Shift/Ctrl 多选切换；点空白清空）──
        if !had_gizmo_drag
            && !started_gizmo
            && self.gizmo_drag.is_none()
            && response.clicked()
            && !payload_active
        {
            if let Some(pointer) = pointer_pos {
                let hit = pick::screen_ray([pointer.x, pointer.y], viewport, &view_projection)
                    .and_then(|(origin, direction)| {
                        self.built
                            .as_ref()
                            .and_then(|built| pick_scene_object(built, origin, direction))
                    });
                match hit {
                    Some(selection) => {
                        if multi_modifier {
                            self.toggle_selected(selection);
                        } else {
                            self.select_only(selection);
                        }
                        self.status = Some(format!("已选中 {:?}", selection));
                    }
                    None => {
                        if !multi_modifier {
                            self.selected.clear();
                        }
                    }
                }
            }
        }

        // ── 4) 叠加层：放置提示、选中包围盒/标记、Gizmo ──
        {
            let painter = ui.painter();
            if let Some(point) = drop_point {
                if let Some(screen_pos) =
                    pick::project_to_screen(point, viewport, &view_projection)
                {
                    let center = egui::pos2(screen_pos[0], screen_pos[1]);
                    let stroke = egui::Stroke::new(1.5, ACCENT);
                    painter.circle_stroke(center, 9.0, stroke);
                    painter.line_segment(
                        [
                            egui::pos2(center.x - 15.0, center.y),
                            egui::pos2(center.x + 15.0, center.y),
                        ],
                        stroke,
                    );
                    painter.line_segment(
                        [
                            egui::pos2(center.x, center.y - 15.0),
                            egui::pos2(center.x, center.y + 15.0),
                        ],
                        stroke,
                    );
                }
                if let (Some(payload), Some(pointer)) = (hover_payload.as_ref(), pointer) {
                    painter.text(
                        pointer + egui::vec2(14.0, 14.0),
                        egui::Align2::LEFT_TOP,
                        format!("松手放置 {}", payload.file_name()),
                        egui::FontId::proportional(12.0),
                        Color32::WHITE,
                    );
                }
            }

            // 选中条目的运行时包围盒（蓝线）
            if let Some(built) = &self.built {
                for (runtime_index, selection) in built.object_map.iter().enumerate() {
                    let Some(selection) = selection else {
                        continue;
                    };
                    if !self.is_selected(*selection) {
                        continue;
                    }
                    if let Some(object) = built.scene.objects.get(runtime_index) {
                        draw_aabb_outline(
                            painter,
                            &object.aabb,
                            viewport,
                            &view_projection,
                            Color32::from_rgb(0x60, 0xa8, 0xff),
                        );
                    }
                }
            }

            // 选中条目位置标记（黄框，使用含父级层级的世界位置）
            if let Some(root) = root_value {
                for selected in &self.selected {
                    if let Some(position) =
                        hierarchy::entry_world_translation(root, selected.kind(), selected.index())
                    {
                        if let Some(screen_pos) =
                            pick::project_to_screen(position, viewport, &view_projection)
                        {
                            let center = egui::pos2(screen_pos[0], screen_pos[1]);
                            let stroke =
                                egui::Stroke::new(2.0, Color32::from_rgb(0xff, 0xd0, 0x50));
                            painter.rect_stroke(
                                egui::Rect::from_center_size(center, egui::vec2(14.0, 14.0)),
                                0.0,
                                stroke,
                            );
                        }
                    }
                }
            }

            // Gizmo 手柄
            if let Some(geometry) = &gizmo_geometry {
                let active_axis = self.gizmo_drag.as_ref().map(|drag| drag.axis);
                let hovered_axis = if active_axis.is_some() {
                    None
                } else {
                    pointer.and_then(|pointer| {
                        if rect.contains(pointer) {
                            hit_test_gizmo(geometry, [pointer.x, pointer.y], self.gizmo_mode)
                        } else {
                            None
                        }
                    })
                };
                draw_gizmo(
                    painter,
                    geometry,
                    self.gizmo_mode,
                    hovered_axis,
                    active_axis,
                );
            }

            if self.built.is_none() && self.error.is_none() {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "新建或打开一个 .scene.json",
                    egui::FontId::proportional(14.0),
                    DIM,
                );
            }
        }

        if let Some(entry) = drop_payload {
            match drop_point {
                Some(point) => self.place_model(&entry, point),
                None => {
                    self.status =
                        Some("视线与地面平行，没算出落点；换个角度再拖".to_string());
                }
            }
        }
    }
}

fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn normalize3(v: [f32; 3]) -> Option<[f32; 3]> {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-6 {
        Some([v[0] / len, v[1] / len, v[2] / len])
    } else {
        None
    }
}

/// 运行时 SceneObject → 清单条目映射：
/// - 程序化物体在 loader 里最后追加，按 manifest.objects 中受支持类型顺序一一对应；
/// - 模型根对象：`entity_type == "model"` 且节点没有父级，按出现顺序映射到 manifest.models。
fn build_object_map(manifest: &SceneManifest, scene: &Scene) -> Vec<Option<Selection>> {
    let mut map = vec![None; scene.objects.len()];
    let supported: Vec<usize> = manifest
        .objects
        .iter()
        .enumerate()
        .filter(|(_, object)| {
            matches!(
                object.object_type.as_str(),
                "plane" | "cube" | "sphere" | "cylinder"
            )
        })
        .map(|(index, _)| index)
        .collect();
    let start = scene.objects.len().saturating_sub(supported.len());
    for (offset, manifest_index) in supported.into_iter().enumerate() {
        if let Some(slot) = map.get_mut(start + offset) {
            *slot = Some(Selection::Object(manifest_index));
        }
    }
    let mut model_index = 0usize;
    for (runtime_index, object) in scene.objects.iter().enumerate() {
        if map[runtime_index].is_some() {
            continue;
        }
        let is_root = scene
            .nodes
            .get(object.node)
            .map(|node| node.parent.is_none())
            .unwrap_or(false);
        if object.entity_type == "model" && is_root && model_index < manifest.models.len() {
            map[runtime_index] = Some(Selection::Model(model_index));
            model_index += 1;
        }
    }
    map
}

/// Gizmo 三个世界轴方向（世界模式 = XYZ；本地模式 = 条目世界矩阵的列方向，归一化）。
fn gizmo_axes(
    root: &serde_json::Value,
    selected: Selection,
    space: GizmoSpace,
) -> [[f32; 3]; 3] {
    let world = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    if space == GizmoSpace::World {
        return world;
    }
    let Some(matrix) = hierarchy::world_matrix(root, selected.kind(), selected.index()) else {
        return world;
    };
    let axes = [
        normalize3([matrix.x.x, matrix.x.y, matrix.x.z]),
        normalize3([matrix.y.x, matrix.y.y, matrix.y.z]),
        normalize3([matrix.z.x, matrix.z.y, matrix.z.z]),
    ];
    match (axes[0], axes[1], axes[2]) {
        (Some(x), Some(y), Some(z)) => [x, y, z],
        _ => world,
    }
}

fn build_gizmo_geometry(
    root: &serde_json::Value,
    selected: Selection,
    mode: GizmoMode,
    space: GizmoSpace,
    camera_position: [f32; 3],
    viewport: [f32; 2],
    view_projection: &Matrix4<f32>,
) -> Option<GizmoGeometry> {
    let pivot_world = hierarchy::entry_world_translation(root, selected.kind(), selected.index())?;
    let pivot_screen = pick::project_to_screen(pivot_world, viewport, view_projection)?;
    let axes_world = gizmo_axes(root, selected, space);
    let dx = pivot_world[0] - camera_position[0];
    let dy = pivot_world[1] - camera_position[1];
    let dz = pivot_world[2] - camera_position[2];
    let distance = (dx * dx + dy * dy + dz * dz).sqrt();
    let length = (distance * 0.16).clamp(0.25, 100.0);

    let mut tips = [None; 3];
    let mut axes_screen_unit = [[1.0, 0.0]; 3];
    let mut pixels_per_unit = [60.0f32; 3];
    let mut rings: [Vec<[f32; 2]>; 3] = [Vec::new(), Vec::new(), Vec::new()];

    for axis in 0..3 {
        let unit_tip = add3(pivot_world, axes_world[axis]);
        if let Some(tip) = pick::project_to_screen(unit_tip, viewport, view_projection) {
            let sx = tip[0] - pivot_screen[0];
            let sy = tip[1] - pivot_screen[1];
            let len = (sx * sx + sy * sy).sqrt();
            if len > 1e-3 {
                axes_screen_unit[axis] = [sx / len, sy / len];
                pixels_per_unit[axis] = len;
            }
        }
        let tip_world = add3(pivot_world, scale3(axes_world[axis], length));
        tips[axis] = pick::project_to_screen(tip_world, viewport, view_projection);
        if mode == GizmoMode::Rotate {
            let (u, v) = match axis {
                0 => (1, 2),
                1 => (0, 2),
                _ => (0, 1),
            };
            let radius = length * 0.85;
            let mut ring = Vec::new();
            for step in 0..=32 {
                let angle = step as f32 / 32.0 * std::f32::consts::TAU;
                let point = add3(
                    pivot_world,
                    add3(
                        scale3(axes_world[u], angle.cos() * radius),
                        scale3(axes_world[v], angle.sin() * radius),
                    ),
                );
                if let Some(screen) = pick::project_to_screen(point, viewport, view_projection) {
                    ring.push(screen);
                }
            }
            rings[axis] = ring;
        }
    }

    Some(GizmoGeometry {
        pivot_screen,
        tips,
        axes_world,
        axes_screen_unit,
        pixels_per_unit,
        rings,
    })
}

fn point_segment_distance(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let ap = [p[0] - a[0], p[1] - a[1]];
    let len2 = ab[0] * ab[0] + ab[1] * ab[1];
    let t = if len2 > 1e-6 {
        ((ap[0] * ab[0] + ap[1] * ab[1]) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let closest = [a[0] + ab[0] * t, a[1] + ab[1] * t];
    let dx = p[0] - closest[0];
    let dy = p[1] - closest[1];
    (dx * dx + dy * dy).sqrt()
}

fn polyline_distance(p: [f32; 2], points: &[[f32; 2]]) -> f32 {
    let mut best = f32::INFINITY;
    for pair in points.windows(2) {
        best = best.min(point_segment_distance(p, pair[0], pair[1]));
    }
    best
}

fn hit_test_gizmo(geometry: &GizmoGeometry, pointer: [f32; 2], mode: GizmoMode) -> Option<usize> {
    let mut best: Option<(f32, usize)> = None;
    for axis in 0..3 {
        let distance = match mode {
            GizmoMode::Rotate => {
                if geometry.rings[axis].len() < 2 {
                    f32::INFINITY
                } else {
                    polyline_distance(pointer, &geometry.rings[axis])
                }
            }
            _ => match geometry.tips[axis] {
                Some(tip) => point_segment_distance(pointer, geometry.pivot_screen, tip),
                None => f32::INFINITY,
            },
        };
        let threshold = if mode == GizmoMode::Rotate { 9.0 } else { 11.0 };
        if distance <= threshold && best.map(|(best_d, _)| distance < best_d).unwrap_or(true) {
            best = Some((distance, axis));
        }
    }
    best.map(|(_, axis)| axis)
}

fn draw_gizmo(
    painter: &egui::Painter,
    geometry: &GizmoGeometry,
    mode: GizmoMode,
    hovered: Option<usize>,
    active: Option<usize>,
) {
    let base_colors = [
        Color32::from_rgb(0xe0, 0x58, 0x58),
        Color32::from_rgb(0x58, 0xc0, 0x68),
        Color32::from_rgb(0x60, 0x90, 0xf0),
    ];
    let pivot = egui::pos2(geometry.pivot_screen[0], geometry.pivot_screen[1]);
    for axis in 0..3 {
        let highlighted = active == Some(axis) || (active.is_none() && hovered == Some(axis));
        let color = if highlighted {
            Color32::from_rgb(0xff, 0xf0, 0x80)
        } else {
            base_colors[axis]
        };
        let stroke = egui::Stroke::new(if highlighted { 3.0 } else { 2.0 }, color);
        match mode {
            GizmoMode::Rotate => {
                let ring = &geometry.rings[axis];
                for pair in ring.windows(2) {
                    painter.line_segment(
                        [egui::pos2(pair[0][0], pair[0][1]), egui::pos2(pair[1][0], pair[1][1])],
                        stroke,
                    );
                }
            }
            GizmoMode::Translate => {
                if let Some(tip) = geometry.tips[axis] {
                    let end = egui::pos2(tip[0], tip[1]);
                    painter.line_segment([pivot, end], stroke);
                    painter.circle_filled(end, if highlighted { 5.0 } else { 4.0 }, color);
                }
            }
            GizmoMode::Scale => {
                if let Some(tip) = geometry.tips[axis] {
                    let end = egui::pos2(tip[0], tip[1]);
                    painter.line_segment([pivot, end], stroke);
                    let dir = egui::vec2(tip[0] - pivot.x, tip[1] - pivot.y);
                    let dir = if dir.length() > 1e-3 {
                        dir.normalized() * 4.0
                    } else {
                        egui::Vec2::new(4.0, 0.0)
                    };
                    let perp = egui::vec2(-dir.y, dir.x);
                    let quad = vec![end + dir + perp, end + dir - perp, end - dir - perp, end - dir + perp];
                    painter.add(egui::Shape::convex_polygon(quad, color, egui::Stroke::NONE));
                }
            }
        }
    }
    painter.circle_stroke(pivot, 4.0, egui::Stroke::new(1.5, Color32::WHITE));
}

fn override_vec3_row(
    ui: &mut egui::Ui,
    label: &str,
    values: &mut [f32; 3],
    speed: f32,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(label);
        for value in values.iter_mut() {
            if ui
                .add(
                    egui::DragValue::new(value)
                        .speed(speed)
                        .fixed_decimals(3),
                )
                .changed()
            {
                changed = true;
            }
        }
    });
    changed
}

fn inspector_drag_row(
    ui: &mut egui::Ui,
    label: &str,
    values: &mut [f32; 3],
    speed: f32,
    changed: &mut bool,
) {
    ui.label(label);
    for value in values.iter_mut() {
        if ui
            .add(
                egui::DragValue::new(value)
                    .speed(speed)
                    .fixed_decimals(3),
            )
            .changed()
        {
            *changed = true;
        }
    }
    ui.end_row();
}

fn draw_aabb_outline(
    painter: &egui::Painter,
    aabb: &math::AABB,
    viewport: [f32; 2],
    view_projection: &Matrix4<f32>,
    color: Color32,
) {
    let min = aabb.min;
    let max = aabb.max;
    let corners = [
        [min.x, min.y, min.z],
        [max.x, min.y, min.z],
        [max.x, max.y, min.z],
        [min.x, max.y, min.z],
        [min.x, min.y, max.z],
        [max.x, min.y, max.z],
        [max.x, max.y, max.z],
        [min.x, max.y, max.z],
    ];
    let projected: Vec<Option<egui::Pos2>> = corners
        .iter()
        .map(|corner| {
            pick::project_to_screen(*corner, viewport, view_projection)
                .map(|screen| egui::pos2(screen[0], screen[1]))
        })
        .collect();
    let edges = [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 0),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 4),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];
    let stroke = egui::Stroke::new(1.5, color);
    for (a, b) in edges {
        if let (Some(pa), Some(pb)) = (projected[a], projected[b]) {
            painter.line_segment([pa, pb], stroke);
        }
    }
}

fn pick_scene_object(
    built: &BuiltScene,
    ray_origin: [f32; 3],
    ray_direction: [f32; 3],
) -> Option<Selection> {
    let mut best: Option<(f32, Selection)> = None;
    for (index, object) in built.scene.objects.iter().enumerate() {
        let Some(selection) = built.object_map.get(index).copied().flatten() else {
            continue;
        };
        let min = [object.aabb.min.x, object.aabb.min.y, object.aabb.min.z];
        let max = [object.aabb.max.x, object.aabb.max.y, object.aabb.max.z];
        if let Some(t) = pick::ray_aabb(ray_origin, ray_direction, min, max) {
            if best.map(|(best_t, _)| t < best_t).unwrap_or(true) {
                best = Some((t, selection));
            }
        }
    }
    best.map(|(_, selection)| selection)
}

fn default_lights() -> Vec<Light> {
    vec![Light::directional(
        [-0.5, -1.0, -0.4],
        [1.0, 0.95, 0.9],
        1.5,
    )]
}

/// 所有对象 aabb 的并集；没有可用对象时为 `None`。
fn union_bounds(scene: &Scene) -> Option<math::AABB> {
    let mut min = Point3::new(f32::MAX, f32::MAX, f32::MAX);
    let mut max = Point3::new(f32::MIN, f32::MIN, f32::MIN);
    let mut any = false;

    for object in &scene.objects {
        let aabb = object.aabb;
        let finite = [aabb.min.x, aabb.min.y, aabb.min.z, aabb.max.x, aabb.max.y, aabb.max.z]
            .iter()
            .all(|v| v.is_finite());
        if !finite {
            continue;
        }
        any = true;
        min.x = min.x.min(aabb.min.x);
        min.y = min.y.min(aabb.min.y);
        min.z = min.z.min(aabb.min.z);
        max.x = max.x.max(aabb.max.x);
        max.y = max.y.max(aabb.max.y);
        max.z = max.z.max(aabb.max.z);
    }

    if !any {
        return None;
    }
    Some(math::AABB::new(min, max))
}

fn point_summary(point: [f32; 3]) -> String {
    format!("{:.2}, {:.2}", point[0], point[2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use camera::{Camera, CameraMode};

    fn orbit_camera() -> Camera {
        let mut camera = Camera::new(
            CameraMode::Orbit {
                yaw: -0.6,
                pitch: 0.45,
                focal_point: Point3::new(0.0, 1.0, 0.0),
                distance: 8.0,
                min_distance: 0.2,
                max_distance: 200.0,
            },
            16.0 / 9.0,
        );
        camera.update_aspect(1280, 720);
        camera
    }

    fn scene_with_cube() -> serde_json::Value {
        serde_json::json!({
            "version": 1,
            "models": [],
            "prefab_instances": [],
            "objects": [{
                "id": "cube_1",
                "object_type": "cube",
                "position": [0.0, 1.0, 0.0],
                "scale": [1.0, 1.0, 1.0]
            }]
        })
    }

    #[test]
    fn gizmo_geometry_axes_are_hittable_at_their_midpoint() {
        let camera = orbit_camera();
        let vp = camera.view_projection_matrix();
        let viewport = [1280.0, 720.0];
        let eye = camera.eye_position();
        let root = scene_with_cube();
        let geometry = build_gizmo_geometry(
            &root,
            Selection::Object(0),
            GizmoMode::Translate,
            GizmoSpace::World,
            [eye.x, eye.y, eye.z],
            viewport,
            &vp,
        )
        .expect("选中物体应能构建 Gizmo");

        let pivot = geometry.pivot_screen;
        for axis in 0..3 {
            let tip = geometry.tips[axis].expect("轴端点应可投影");
            let mid = [(pivot[0] + tip[0]) * 0.5, (pivot[1] + tip[1]) * 0.5];
            assert_eq!(
                hit_test_gizmo(&geometry, mid, GizmoMode::Translate),
                Some(axis),
                "在轴 {axis} 中点应命中该轴"
            );
        }
        assert!(hit_test_gizmo(
            &geometry,
            [pivot[0] + 250.0, pivot[1] + 250.0],
            GizmoMode::Translate
        )
        .is_none());
    }

    fn test_workdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "geese-scene-editor-app-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn inspector_renders_for_object_model_and_prefab() {
        let mut app = SceneApp::new(test_workdir("inspector-render"));
        app.doc.set_text(
            doc::pretty(&serde_json::json!({
                "version": "1.0",
                "name": "inspector",
                "models": [{ "id": "car", "path": "car.gltf" }],
                "objects": [{ "id": "box", "object_type": "cube", "position": [0.0, 1.0, 0.0] }],
                "prefab_instances": [{ "id": "door", "prefab_uuid": "uuid-1" }]
            })),
            Instant::now(),
        );
        let ctx = egui::Context::default();
        for selection in [Selection::Object(0), Selection::Model(0), Selection::Prefab(0)] {
            app.selected = vec![selection];
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 720.0),
                )),
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| {
                egui::SidePanel::left("test_inspector")
                    .show(ctx, |ui| app.inspector_ui(ui));
            });
            assert!(!output.shapes.is_empty(), "Inspector 应产生绘制内容");
        }
    }

    #[test]
    fn prefab_inspector_renders_overrides_and_actions_update_json() {
        let mut app = SceneApp::new(test_workdir("prefab-overrides"));
        app.doc.set_text(
            doc::pretty(&serde_json::json!({
                "version": "1.0",
                "name": "prefab-test",
                "models": [],
                "objects": [],
                "prefab_instances": [
                    { "id": "tower_1", "prefab_uuid": "uuid-1", "transform": { "translation": [10.0, 0.0, 0.0] } }
                ]
            })),
            Instant::now(),
        );
        use scene::manifest::TransformDef;
        use scene::prefab_manifest::{PrefabManifest, PrefabMeshDef, PrefabNodeDef};
        let manifest = PrefabManifest {
            version: "1.0".into(),
            name: "tower".into(),
            nodes: vec![
                PrefabNodeDef {
                    name: "Root".into(),
                    transform: TransformDef::default(),
                    children: vec![1],
                    mesh: None,
                    prefab_ref: None,
                    overrides: None,
                    physics: None,
                    navmesh: None,
                    character_controller: None,
                    _body_kind: None,
                },
                PrefabNodeDef {
                    name: "Tower".into(),
                    transform: TransformDef::default(),
                    children: vec![],
                    mesh: Some(PrefabMeshDef::Procedural {
                        object_type: "cube".into(),
                        color: [0.5, 0.5, 0.5],
                        dimensions: [1.0, 1.0, 1.0],
                    }),
                    prefab_ref: None,
                    overrides: None,
                    physics: None,
                    navmesh: None,
                    character_controller: None,
                    _body_kind: None,
                },
            ],
            root_nodes: vec![0],
        };
        app.prefab_manifests.insert("uuid-1".into(), manifest);
        app.selected = vec![Selection::Prefab(0)];

        app.apply_prefab_actions(
            Selection::Prefab(0),
            vec![PrefabAction::SetField {
                node: "Root/Tower".into(),
                field: OverrideField::Color,
                value: [1.0, 0.0, 0.0],
            }],
        );
        let root = doc::parse_value(&app.doc.text).unwrap();
        assert_eq!(
            root["prefab_instances"][0]["overrides"]["Root/Tower"]["color"],
            serde_json::json!([1.0, 0.0, 0.0])
        );
        app.apply_prefab_actions(Selection::Prefab(0), vec![PrefabAction::ClearAll]);
        let root = doc::parse_value(&app.doc.text).unwrap();
        assert!(root["prefab_instances"][0].get("overrides").is_none());

        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 900.0),
            )),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            egui::SidePanel::left("test_prefab_inspector")
                .show(ctx, |ui| app.inspector_ui(ui));
        });
        assert!(!output.shapes.is_empty());
    }

    #[test]
    fn resources_ui_renders_unified_asset_list() {
        let workdir = test_workdir("resources-ui");
        std::fs::create_dir_all(workdir.join("assets/models")).unwrap();
        std::fs::create_dir_all(workdir.join("assets/textures")).unwrap();
        std::fs::create_dir_all(workdir.join("scripts")).unwrap();
        std::fs::write(workdir.join("assets/models/hero.glb"), b"glb").unwrap();
        std::fs::write(workdir.join("assets/textures/red.png"), b"png").unwrap();
        std::fs::write(workdir.join("scripts/spin.py"), "class Spin(behavior):\n    pass\n").unwrap();

        let mut app = SceneApp::new(workdir);
        assert_eq!(app.resources.len(), 3);
        app.resource_filter = "hero".into();
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 900.0),
            )),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            egui::SidePanel::left("test_resources")
                .show(ctx, |ui| app.resources_ui(ui));
        });
        assert!(!output.shapes.is_empty(), "统一资源列表应产生绘制内容");

        // 清空搜索后按类型过滤
        app.resource_filter.clear();
        app.resource_kind = Some(ResourceKind::Texture);
        assert_eq!(
            resources::filter_resources(&app.resources, &app.resource_filter, app.resource_kind).len(),
            1
        );
    }

    #[test]
    fn undo_redo_restores_text_snapshots_and_requests_apply() {
        let mut app = SceneApp::new(test_workdir("undo-redo"));
        let initial = doc::pretty(&serde_json::json!({
            "version": "1.0",
            "name": "t",
            "models": [],
            "objects": [],
            "prefab_instances": []
        }));
        app.doc.text = initial.clone();
        app.push_undo_snapshot(false);
        let changed = initial.replace("\"t\"", "\"u\"");
        app.doc.set_text(changed.clone(), Instant::now());

        app.undo();
        assert_eq!(app.doc.text, initial);
        assert!(app.doc.due(Instant::now()), "撤销后应立即请求重建");

        app.redo();
        assert_eq!(app.doc.text, changed);
        assert!(app.doc.due(Instant::now()), "重做后应立即请求重建");
    }

    #[test]
    fn rotate_gizmo_rings_are_hittable() {
        let camera = orbit_camera();
        let vp = camera.view_projection_matrix();
        let viewport = [1280.0, 720.0];
        let eye = camera.eye_position();
        let root = scene_with_cube();
        let geometry = build_gizmo_geometry(
            &root,
            Selection::Object(0),
            GizmoMode::Rotate,
            GizmoSpace::World,
            [eye.x, eye.y, eye.z],
            viewport,
            &vp,
        )
        .expect("旋转 Gizmo 应可构建");

        for axis in 0..3 {
            assert!(geometry.rings[axis].len() >= 3, "旋转环应有投影点");
            // 取 45° 处（避开各环在坐标轴上的公共交点）
            let point = geometry.rings[axis][4];
            assert_eq!(
                hit_test_gizmo(&geometry, point, GizmoMode::Rotate),
                Some(axis),
                "在环 {axis} 上应命中该轴"
            );
        }
    }
}
