//! WESL 着色器源：模块链接、变体、缓存与热重载。
//!
//! # 为什么是 WESL
//!
//! 核心 WGSL 一个程序只有一个模块，没有 `import`。WESL 是它的社区扩展：源码里可以
//! `import super::pbr_common::{shade_light};`，由链接器展平成一份纯 WGSL 字符串交给
//! `wgpu::Device::create_shader_module`。因此引擎不再需要"把库文件文本前置拼到管线文件
//! 前面"这种字符串手术，也不必维护 WGSL 的 Rust 镜像（旧的 `shader_library.rs` 已删除）。
//!
//! # 源文件从哪里来
//!
//! 解析顺序：`GEESE_SHADER_DIR` > `<project>/assets/shaders/` > 内嵌（`include_str!`）。
//! 工程目录里的 `.wesl` 是运行期真源，内嵌源既是首次运行时的落盘种子
//! （[`ensure_shader_files`]，与材质资产的约定一致），也是找不到文件时的兜底，让编辑器工具、
//! `cargo test` 和任意目录下的裸 `cargo run` 都能直接跑。
//!
//! # 变体
//!
//! 今天有三组编译期 flag，用 WESL 的 `@if` 表达（未启用的 flag 默认 `Disable`）：
//!
//! | flag | 作用 |
//! | --- | --- |
//! | `instanced` | 实例化绘制：`group(2)` 换成 `array<InstanceData>` storage 绑定 |
//! | `skin` | 蒙皮：`skin_matrix()` 从运行时分支改为编译期分支 |
//! | `shadow` | 阴影深度通道的蒙皮支持（蒙皮网格投出真实姿势） |
//!
//! # 两个不变量
//!
//! - **`constants` 是虚拟包**：`MAX_LIGHTS` / `MAX_JOINTS` / cluster 参数由 Rust 侧常量
//!   （[`crate::light::MAX_LIGHTS`] 等）在链接时生成，WGSL 里只 `import constants::…`。
//!   Rust 与 shader 的数值因此只有一个来源。
//! - **链接结果按 `(root, variant)` 缓存**，热重载整体清空并推进 [`generation`]；渲染器记住
//!   自己创建 pipeline 时的 generation，发现过期就把 pipeline 重建一遍。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use wesl::{ModulePath, VirtualResolver, Wesl};

use crate::{common, cluster, light};

/// 一个 `.wesl` 根文件（每份着色器入口一个）。
///
/// `pbr_common` / `camera` / `fullscreen` / `tonemap` 是库模块，同样可以作为根被单独链接
/// （测试会这么做），实际绘制只用到管线根。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShaderRoot {
    // ── 库模块 ──
    PbrCommon,
    Camera,
    Fullscreen,
    // ── Forward+ / Deferred+ 主链 ──
    ForwardPlus,
    ClusterCulling,
    DeferredGeometry,
    DeferredLighting,
    ShadowDepth,
    // ── 独立渲染器 ──
    Lines,
    Sprite,
    Water,
    Fog,
    ParticleSim,
    ParticleRender,
    ReflectionProbe,
    // ── 后处理 ──
    PostTonemap,
    PostBloom,
    PostSsao,
    PostSsr,
    PostDof,
    PostMotionBlur,
    Ssao,
    Ssr,
    Dof,
    MotionBlur,
    // ── 实验/未接线的草稿（保留为可独立链接的模块）──
    HizBuild,
    LodSelect,
    // ── IBL ──
    IblBrdfLut,
    IblIrradiance,
}

impl ShaderRoot {
    /// 文件 stem，同时就是 WESL 模块名（`package::<stem>`）。
    pub fn stem(self) -> &'static str {
        match self {
            Self::PbrCommon => "pbr_common",
            Self::Camera => "camera",
            Self::Fullscreen => "fullscreen",
            Self::ForwardPlus => "forward_plus",
            Self::ClusterCulling => "cluster_culling",
            Self::DeferredGeometry => "deferred_geometry",
            Self::DeferredLighting => "deferred_lighting",
            Self::ShadowDepth => "shadow_depth",
            Self::Lines => "lines",
            Self::Sprite => "sprite",
            Self::Water => "water",
            Self::Fog => "fog",
            Self::ParticleSim => "particle_sim",
            Self::ParticleRender => "particle_render",
            Self::ReflectionProbe => "reflection_probe",
            Self::PostTonemap => "post_tonemap",
            Self::PostBloom => "post_bloom",
            Self::PostSsao => "post_ssao",
            Self::PostSsr => "post_ssr",
            Self::PostDof => "post_dof",
            Self::PostMotionBlur => "post_motion_blur",
            Self::Ssao => "ssao",
            Self::Ssr => "ssr",
            Self::Dof => "dof",
            Self::MotionBlur => "motion_blur",
            Self::HizBuild => "hiz_build",
            Self::LodSelect => "lod_select",
            Self::IblBrdfLut => "ibl_brdf_lut",
            Self::IblIrradiance => "ibl_irradiance",
        }
    }

    /// `<stem>.wesl`，写盘时用。
    pub fn file_name(self) -> String {
        format!("{}.wesl", self.stem())
    }

    /// WESL 模块路径 `package::<stem>`。
    pub fn module_path(self) -> ModulePath {
        let path = format!("package::{}", self.stem());
        path.parse()
            .unwrap_or_else(|_| panic!("shader root `{path}` is not a valid WESL module path"))
    }

    /// 库模块：没有入口点，单独链接时必须保留全部声明（否则会被死代码裁剪清空）。
    pub fn is_library(self) -> bool {
        matches!(self, Self::PbrCommon | Self::Camera | Self::Fullscreen)
    }

    /// 所有根，按 stem 排序无关的固定顺序，供全量链接测试遍历。
    pub const ALL: &'static [ShaderRoot] = &[
        Self::PbrCommon,
        Self::Camera,
        Self::Fullscreen,
        Self::ForwardPlus,
        Self::ClusterCulling,
        Self::DeferredGeometry,
        Self::DeferredLighting,
        Self::ShadowDepth,
        Self::Lines,
        Self::Sprite,
        Self::Water,
        Self::Fog,
        Self::ParticleSim,
        Self::ParticleRender,
        Self::ReflectionProbe,
        Self::PostTonemap,
        Self::PostBloom,
        Self::PostSsao,
        Self::PostSsr,
        Self::PostDof,
        Self::PostMotionBlur,
        Self::Ssao,
        Self::Ssr,
        Self::Dof,
        Self::MotionBlur,
        Self::HizBuild,
        Self::LodSelect,
        Self::IblBrdfLut,
        Self::IblIrradiance,
    ];
}

/// 着色器变体 = 一组 WESL 编译期 flag。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ShaderVariant {
    /// 实例化绘制（`group(2)` 为 storage 绑定）。
    pub instanced: bool,
    /// 蒙皮网格。
    pub skin: bool,
    /// 阴影深度通道的蒙皮支持。
    pub shadow: bool,
}

impl ShaderVariant {
    /// 无任何 flag，绝大多数 shader 用它。
    pub const NONE: Self = Self {
        instanced: false,
        skin: false,
        shadow: false,
    };

    pub const INSTANCED: Self = Self {
        instanced: true,
        ..Self::NONE
    };

    pub const SKIN: Self = Self {
        skin: true,
        ..Self::NONE
    };

    /// 网格 → 变体：**唯一的映射点**。
    ///
    /// 下一个变体维度（顶点布局）就接在这里：`MeshFlags` 里已经有
    /// `has_normals` / `has_uv0` / `has_tangents` / `has_skin`，加一维时只改这个函数与
    /// [`ShaderVariant`]，各渲染器不需要知道新维度的存在。
    pub fn for_mesh(flags: &crate::mesh::MeshFlags, instanced: bool) -> Self {
        Self {
            instanced,
            skin: !instanced && flags.has_skin,
            shadow: false,
        }
    }

    /// 阴影通道用的变体：只有蒙皮与否有意义。
    pub fn for_shadow(mesh_variant: Self) -> Self {
        Self {
            instanced: false,
            skin: mesh_variant.skin,
            shadow: mesh_variant.skin,
        }
    }

    /// G-Buffer 几何通道用的变体（不支持实例化）。
    pub fn for_gbuffer(mesh_variant: Self) -> Self {
        Self {
            instanced: false,
            skin: mesh_variant.skin,
            shadow: false,
        }
    }

    /// 交给 WESL 的 flag 列表；未列出的 flag 由 `Features::default()` 视为 `Disable`。
    fn features(self) -> [(&'static str, bool); 3] {
        [
            ("instanced", self.instanced),
            ("skin", self.skin),
            ("shadow", self.shadow),
        ]
    }
}

impl std::fmt::Display for ShaderVariant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut flags: Vec<&str> = Vec::new();
        if self.instanced {
            flags.push("instanced");
        }
        if self.skin {
            flags.push("skin");
        }
        if self.shadow {
            flags.push("shadow");
        }
        if flags.is_empty() {
            f.write_str("base")
        } else {
            f.write_str(&flags.join("+"))
        }
    }
}

/// 链接失败：带上根、变体与 WESL 的诊断（诊断里含源码片段与行列）。
#[derive(Clone, Debug)]
pub struct ShaderLinkError {
    pub root: &'static str,
    pub variant: ShaderVariant,
    pub message: String,
}

impl std::fmt::Display for ShaderLinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "shader `{}` ({}) failed to link:\n{}",
            self.root, self.variant, self.message
        )
    }
}

impl std::error::Error for ShaderLinkError {}

/// shader 源位置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShaderSource {
    /// 编译期嵌入的源（发布兜底 / 没有工程目录时）。
    Embedded,
    /// 磁盘目录里的 `.wesl`（工程 `assets/shaders/`）。
    Disk(PathBuf),
}

impl ShaderSource {
    /// 目录存在就用磁盘源，否则退回内嵌。
    pub fn from_dir(dir: impl AsRef<Path>) -> Self {
        let dir = dir.as_ref();
        if dir.is_dir() {
            Self::Disk(dir.to_path_buf())
        } else {
            Self::Embedded
        }
    }
}

/// `crate::render` 内嵌的 `.wesl` 源（编译期嵌入，和磁盘源内容一致）。
const EMBEDDED: &[(&str, &str)] = &[
    ("pbr_common", include_str!("../shaders/pbr_common.wesl")),
    ("camera", include_str!("../shaders/camera.wesl")),
    ("fullscreen", include_str!("../shaders/fullscreen.wesl")),
    ("forward_plus", include_str!("../shaders/forward_plus.wesl")),
    ("cluster_culling", include_str!("../shaders/cluster_culling.wesl")),
    ("deferred_geometry", include_str!("../shaders/deferred_geometry.wesl")),
    ("deferred_lighting", include_str!("../shaders/deferred_lighting.wesl")),
    ("shadow_depth", include_str!("../shaders/shadow_depth.wesl")),
    ("lines", include_str!("../shaders/lines.wesl")),
    ("sprite", include_str!("../shaders/sprite.wesl")),
    ("water", include_str!("../shaders/water.wesl")),
    ("fog", include_str!("../shaders/fog.wesl")),
    ("particle_sim", include_str!("../shaders/particle_sim.wesl")),
    ("particle_render", include_str!("../shaders/particle_render.wesl")),
    ("reflection_probe", include_str!("../shaders/reflection_probe.wesl")),
    ("post_tonemap", include_str!("../shaders/post_tonemap.wesl")),
    ("post_bloom", include_str!("../shaders/post_bloom.wesl")),
    ("post_ssao", include_str!("../shaders/post_ssao.wesl")),
    ("post_ssr", include_str!("../shaders/post_ssr.wesl")),
    ("post_dof", include_str!("../shaders/post_dof.wesl")),
    ("post_motion_blur", include_str!("../shaders/post_motion_blur.wesl")),
    ("ssao", include_str!("../shaders/ssao.wesl")),
    ("ssr", include_str!("../shaders/ssr.wesl")),
    ("dof", include_str!("../shaders/dof.wesl")),
    ("motion_blur", include_str!("../shaders/motion_blur.wesl")),
    ("hiz_build", include_str!("../shaders/hiz_build.wesl")),
    ("lod_select", include_str!("../shaders/lod_select.wesl")),
    ("ibl_brdf_lut", include_str!("../shaders/ibl_brdf_lut.wesl")),
    ("ibl_irradiance", include_str!("../shaders/ibl_irradiance.wesl")),
];

/// Rust 侧常量 → WESL 虚拟包 `constants`。
///
/// 这是 Rust 与 shader 之间**唯一**的数值来源：WGSL 里写 `import constants::{MAX_LIGHTS};`，
/// 而不是再抄一份字面量。
fn constants_source() -> String {
    format!(
        "const MAX_LIGHTS: u32 = {}u;\n\
         const MAX_JOINTS: u32 = {}u;\n\
         const CLUSTER_TILES_X: u32 = {}u;\n\
         const CLUSTER_TILES_Y: u32 = {}u;\n\
         const CLUSTER_DEPTH_SLICES: u32 = {}u;\n\
         const TOTAL_CLUSTERS: u32 = {}u;\n",
        light::MAX_LIGHTS,
        common::MAX_JOINTS,
        cluster::CLUSTER_TILES_X,
        cluster::CLUSTER_TILES_Y,
        cluster::CLUSTER_DEPTH_SLICES,
        cluster::TOTAL_CLUSTERS,
    )
}

/// WESL 链接器 + 链接结果缓存。可独立构造（测试用），也可挂在全局注册表里。
pub struct ShaderLibrary {
    source: ShaderSource,
    cache: Mutex<HashMap<(ShaderRoot, ShaderVariant), Arc<str>>>,
}

impl ShaderLibrary {
    pub fn new(source: ShaderSource) -> Self {
        Self {
            source,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn source(&self) -> &ShaderSource {
        &self.source
    }

    /// 换源（例如工程目录变了），并清空缓存。
    pub fn set_source(&mut self, source: ShaderSource) {
        self.source = source;
        self.clear_cache();
    }

    pub fn clear_cache(&self) {
        self.cache.lock().expect("shader cache poisoned").clear();
    }

    /// 当前源里的所有模块：`(stem, 源码)`。磁盘源每次链接都重新读，热重载才能看到改动。
    fn collect_modules(&self) -> Vec<(String, String)> {
        match &self.source {
            ShaderSource::Embedded => EMBEDDED
                .iter()
                .map(|(name, src)| ((*name).to_owned(), (*src).to_owned()))
                .collect(),
            ShaderSource::Disk(dir) => match std::fs::read_dir(dir) {
                Ok(entries) => {
                    let mut modules: Vec<(String, String)> = entries
                        .filter_map(|entry| entry.ok())
                        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "wesl"))
                        .filter_map(|entry| {
                            let path = entry.path();
                            let stem = path.file_stem()?.to_str()?.to_owned();
                            let source = std::fs::read_to_string(&path).ok()?;
                            Some((stem, source))
                        })
                        .collect();
                    modules.sort_by(|a, b| a.0.cmp(&b.0));
                    modules
                }
                Err(err) => {
                    log::error!(
                        "shader: cannot read shader dir {}: {err}; falling back to embedded sources",
                        dir.display()
                    );
                    EMBEDDED
                        .iter()
                        .map(|(name, src)| ((*name).to_owned(), (*src).to_owned()))
                        .collect()
                }
            },
        }
    }

    fn resolver(&self) -> VirtualResolver<'static> {
        let mut resolver = VirtualResolver::new();
        for (stem, source) in self.collect_modules() {
            let path: ModulePath = format!("package::{stem}")
                .parse()
                .unwrap_or_else(|_| panic!("shader module `{stem}` is not a valid module path"));
            resolver.add_module(path, source.into());
        }
        resolver.add_module("constants".parse().expect("constants"), constants_source().into());
        resolver
    }

    /// 链接一个根到纯 WGSL（带缓存）。
    pub fn link(
        &self,
        root: ShaderRoot,
        variant: ShaderVariant,
    ) -> Result<Arc<str>, ShaderLinkError> {
        let key = (root, variant);
        if let Some(hit) = self
            .cache
            .lock()
            .expect("shader cache poisoned")
            .get(&key)
            .cloned()
        {
            return Ok(hit);
        }

        let mut compiler = Wesl::new(".").set_custom_resolver(self.resolver());
        compiler.set_options(wesl::CompileOptions {
            keep_root: root.is_library(),
            ..Default::default()
        });
        compiler.set_features(variant.features());

        let wgsl: Arc<str> = compiler
            .compile(&root.module_path())
            .map_err(|err| ShaderLinkError {
                root: root.stem(),
                variant,
                message: err.to_string(),
            })?
            .to_string()
            .into();

        self.cache
            .lock()
            .expect("shader cache poisoned")
            .insert(key, wgsl.clone());
        Ok(wgsl)
    }
}

// ─── 全局注册表 ───────────────────────────────────────────────────────────────

struct Registry {
    library: RwLock<ShaderLibrary>,
    generation: AtomicU64,
    /// 磁盘源目录（供 watcher 与 `ensure_shader_files` 定位），内嵌源时为 `None`。
    watch_dir: Mutex<Option<PathBuf>>,
}

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| Registry {
        library: RwLock::new(ShaderLibrary::new(ShaderSource::Embedded)),
        generation: AtomicU64::new(0),
        watch_dir: Mutex::new(None),
    })
}

/// 装配着色器源并启动热重载监听（可重复调用，后者覆盖前者）。
///
/// `project_dir` 为工程根；解析顺序见模块文档。找不到工程目录时用内嵌源，
/// 一切照常工作，只是没有热重载。
pub fn init(project_dir: Option<&Path>) {
    let env_dir = std::env::var_os("GEESE_SHADER_DIR").map(PathBuf::from);
    let resolved = env_dir.or_else(|| {
        let dir = project_dir?.join("assets").join("shaders");
        match ensure_shader_files(project_dir?) {
            Ok(_) => Some(dir),
            Err(err) => {
                log::error!("shader: cannot materialise project shader files: {err}");
                None
            }
        }
    });

    let source = match &resolved {
        Some(dir) => ShaderSource::from_dir(dir),
        None => ShaderSource::Embedded,
    };

    let registry = registry();
    registry
        .library
        .write()
        .expect("shader library poisoned")
        .set_source(source.clone());
    *registry.watch_dir.lock().expect("watch dir poisoned") =
        (source != ShaderSource::Embedded).then(|| source_dir(&source)).flatten();

    if let Some(dir) = source_dir(&source) {
        watch(dir);
    } else {
        log::info!("shader: using embedded sources (no project shader dir, hot reload disabled)");
    }
}

fn source_dir(source: &ShaderSource) -> Option<PathBuf> {
    match source {
        ShaderSource::Disk(dir) => Some(dir.clone()),
        ShaderSource::Embedded => None,
    }
}

/// 离线校验失败项。
#[derive(Debug, Clone)]
pub struct ShaderCheckFailure {
    pub root: &'static str,
    pub variant: String,
    /// `link` / `parse` / `validate`
    pub stage: &'static str,
    pub message: String,
}

/// 离线校验报告。
#[derive(Debug, Clone)]
pub struct ShaderCheckReport {
    /// 使用的源：`embedded` 或磁盘目录。
    pub source: String,
    pub roots: usize,
    pub variants: usize,
    pub checks: usize,
    pub passed: usize,
    pub failures: Vec<ShaderCheckFailure>,
    pub elapsed_ms: u128,
}

/// 离线校验全部 WESL 根 × 使用的变体（链接 → naga 解析 → naga 校验）。
///
/// `project_dir` 存在且带 `assets/shaders/` 时用工程磁盘源，否则用内嵌源（不写盘）。
pub fn check_all_shaders(project_dir: Option<&Path>) -> ShaderCheckReport {
    let started = std::time::Instant::now();
    let source = match project_dir {
        Some(root) => {
            let dir = root.join("assets").join("shaders");
            if dir.is_dir() {
                ShaderSource::Disk(dir)
            } else {
                ShaderSource::Embedded
            }
        }
        None => ShaderSource::Embedded,
    };
    let source_label = match &source {
        ShaderSource::Embedded => "embedded".to_string(),
        ShaderSource::Disk(dir) => dir.display().to_string(),
    };
    let library = ShaderLibrary::new(source);

    let mut variants: Vec<ShaderVariant> = Vec::new();
    for variant in [
        ShaderVariant::NONE,
        ShaderVariant::INSTANCED,
        ShaderVariant::SKIN,
        ShaderVariant { shadow: true, ..ShaderVariant::NONE },
    ] {
        if !variants.contains(&variant) {
            variants.push(variant);
        }
    }

    let mut report = ShaderCheckReport {
        source: source_label,
        roots: ShaderRoot::ALL.len(),
        variants: variants.len(),
        checks: 0,
        passed: 0,
        failures: Vec::new(),
        elapsed_ms: 0,
    };

    for root in ShaderRoot::ALL {
        for variant in &variants {
            report.checks += 1;
            let wgsl = match library.link(*root, *variant) {
                Ok(wgsl) => wgsl,
                Err(err) => {
                    report.failures.push(ShaderCheckFailure {
                        root: root.stem(),
                        variant: variant.to_string(),
                        stage: "link",
                        message: err.message,
                    });
                    continue;
                }
            };
            let module = match naga::front::wgsl::parse_str(&wgsl) {
                Ok(module) => module,
                Err(err) => {
                    report.failures.push(ShaderCheckFailure {
                        root: root.stem(),
                        variant: variant.to_string(),
                        stage: "parse",
                        message: err.emit_to_string(&wgsl),
                    });
                    continue;
                }
            };
            if let Err(err) = naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            {
                report.failures.push(ShaderCheckFailure {
                    root: root.stem(),
                    variant: variant.to_string(),
                    stage: "validate",
                    message: format!("{err:?}"),
                });
            } else {
                report.passed += 1;
            }
        }
    }

    report.elapsed_ms = started.elapsed().as_millis();
    report
}

/// 链接一个根（走全局注册表与缓存）。
pub fn link(root: ShaderRoot, variant: ShaderVariant) -> Result<Arc<str>, ShaderLinkError> {
    registry()
        .library
        .read()
        .expect("shader library poisoned")
        .link(root, variant)
}

/// 链接并创建 `wgpu::ShaderModule`。
pub fn create_module(
    device: &wgpu::Device,
    root: ShaderRoot,
    variant: ShaderVariant,
) -> Result<wgpu::ShaderModule, ShaderLinkError> {
    let source = link(root, variant)?;
    Ok(device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(root.stem()),
        source: wgpu::ShaderSource::Wgsl((&*source).into()),
    }))
}

/// 链接并创建模块；失败即 panic —— 没有任何可用着色器时无法渲染。
///
/// 只在创建/重建 pipeline 时调用：热重载失败会保留上一份 pipeline，不会走到这里。
pub fn require_module(
    device: &wgpu::Device,
    root: ShaderRoot,
    variant: ShaderVariant,
) -> wgpu::ShaderModule {
    create_module(device, root, variant).unwrap_or_else(|err| {
        log::error!("{err}");
        panic!("{err}")
    })
}

/// 当前 shader 代次。渲染器在创建 pipeline 时记下它，发现变化就重建 pipeline。
pub fn generation() -> u64 {
    registry().generation.load(Ordering::Acquire)
}

/// 丢弃链接缓存并推进代次——下一次链接会重新读源、重新编译。
pub fn reload() {
    let registry = registry();
    registry
        .library
        .read()
        .expect("shader library poisoned")
        .clear_cache();
    let generation = registry.generation.fetch_add(1, Ordering::AcqRel) + 1;
    log::info!("shader: reloaded (generation {generation})");
}

/// 把内嵌的 `.wesl` 源写到 `<project>/assets/shaders/`。
///
/// 与材质资产同样的语义：目录**不存在**时才落盘；之后工程完全控制（改名、加文件、
/// 删文件都不会被覆盖）。返回实际写出的文件列表。
pub fn ensure_shader_files(project_dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let dir = project_dir.join("assets").join("shaders");
    if dir.is_dir() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(&dir)?;
    let mut written = Vec::new();
    for (stem, source) in EMBEDDED {
        let path = dir.join(format!("{stem}.wesl"));
        std::fs::write(&path, source)?;
        written.push(path);
    }
    log::info!(
        "shader: wrote {} default shader file(s) to {}",
        written.len(),
        dir.display()
    );
    Ok(written)
}

// ─── 热重载监听 ───────────────────────────────────────────────────────────────

/// 监听 shader 目录，变化后重载（同一批事件合并成一次重载）。
#[cfg(not(target_arch = "wasm32"))]
fn watch(dir: PathBuf) {
    use notify::{RecursiveMode, Watcher};

    static STARTED: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    let started = STARTED.get_or_init(|| Mutex::new(Vec::new()));
    {
        let mut started = started.lock().expect("watcher registry poisoned");
        if started.contains(&dir) {
            return;
        }
        started.push(dir.clone());
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = match notify::recommended_watcher(move |event| {
        let _ = tx.send(event);
    }) {
        Ok(watcher) => watcher,
        Err(err) => {
            log::error!("shader: cannot start file watcher for {}: {err}", dir.display());
            return;
        }
    };
    if let Err(err) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
        log::error!("shader: cannot watch {}: {err}", dir.display());
        return;
    }

    std::thread::Builder::new()
        .name("geese-shader-watch".into())
        .spawn(move || {
            // watcher 必须活在这个线程里，drop 即停止监听。
            let _watcher = watcher;
            log::info!("shader: watching {} for hot reload", dir.display());
            while rx.recv().is_ok() {
                // 一次保存往往触发多个事件（写临时文件 + rename），合并成一次重载。
                std::thread::sleep(std::time::Duration::from_millis(120));
                while rx.try_recv().is_ok() {}
                reload();
            }
        })
        .map(|_| ())
        .unwrap_or_else(|err| log::error!("shader: cannot spawn watcher thread: {err}"));
}

#[cfg(target_arch = "wasm32")]
fn watch(_dir: PathBuf) {
    // 浏览器里没有文件系统事件；热重载只在原生平台可用。
}

#[cfg(test)]
mod tests {
    use super::*;

    fn embedded() -> ShaderLibrary {
        ShaderLibrary::new(ShaderSource::Embedded)
    }

    #[test]
    fn check_all_shaders_embedded_passes() {
        let report = check_all_shaders(None);
        assert_eq!(report.source, "embedded");
        assert_eq!(report.checks, ShaderRoot::ALL.len() * report.variants);
        assert_eq!(report.passed, report.checks);
        assert!(report.failures.is_empty(), "{:?}", report.failures);
    }

    /// 全部根都能独立链接（不依赖 Rust 侧的前置拼接）。
    #[test]
    fn every_root_links_standalone() {
        let library = embedded();
        let mut failures = Vec::new();
        for root in ShaderRoot::ALL {
            if let Err(err) = library.link(*root, ShaderVariant::NONE) {
                failures.push(err.to_string());
            }
        }
        assert!(
            failures.is_empty(),
            "{} shader root(s) failed to link:\n{}",
            failures.len(),
            failures.join("\n---\n")
        );
    }

    /// 链接结果经 naga 解析 + 校验（与 wgpu 22.1 同一套 naga）。
    #[test]
    fn every_root_produces_valid_wgsl() {
        let library = embedded();
        for root in ShaderRoot::ALL {
            let wgsl = library
                .link(*root, ShaderVariant::NONE)
                .unwrap_or_else(|err| panic!("{err}"));
            let module = naga::front::wgsl::parse_str(&wgsl).unwrap_or_else(|err| {
                panic!("{}: invalid WGSL: {}", root.stem(), err.emit_to_string(&wgsl))
            });
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap_or_else(|err| panic!("{}: failed validation: {err:?}", root.stem()));
        }
    }

    /// `MAX_LIGHTS` 只有一个来源：`light::MAX_LIGHTS` 注入 `constants` 模块。
    #[test]
    fn max_lights_has_a_single_source() {
        let library = embedded();
        let wgsl = library.link(ShaderRoot::PbrCommon, ShaderVariant::NONE).unwrap();
        let module = naga::front::wgsl::parse_str(&wgsl).expect("valid WGSL");

        let light_storage = module
            .types
            .iter()
            .find_map(|(_, ty)| {
                let name = ty.name.as_deref()?;
                name.ends_with("LightStorage").then_some(ty)
            })
            .expect("LightStorage struct missing");

        let naga::TypeInner::Struct { members, .. } = &light_storage.inner else {
            unreachable!()
        };
        let lights = members
            .iter()
            .find(|member| member.name.as_deref() == Some("lights"))
            .expect("LightStorage.lights missing");

        let naga::TypeInner::Array { size, .. } = module.types[lights.ty].inner else {
            panic!("LightStorage.lights is not an array");
        };
        assert_eq!(
            size,
            naga::ArraySize::Constant(
                std::num::NonZeroU32::new(light::MAX_LIGHTS as u32).expect("MAX_LIGHTS > 0")
            ),
            "LightStorage.lights size drifted from light::MAX_LIGHTS"
        );
    }

    /// 管线实际会用到的变体组合：都能链接并通过 naga 校验。
    ///
    /// `instanced` 与 `skin` 互斥（实例化路径不做蒙皮），所以不枚举两者的乘积。
    #[test]
    fn used_variants_link_and_validate() {
        let library = embedded();
        let combos = [
            (ShaderRoot::ForwardPlus, ShaderVariant::NONE),
            (ShaderRoot::ForwardPlus, ShaderVariant::INSTANCED),
            (ShaderRoot::ForwardPlus, ShaderVariant::SKIN),
            (ShaderRoot::ShadowDepth, ShaderVariant::NONE),
            (ShaderRoot::ShadowDepth, ShaderVariant {
                shadow: true,
                ..ShaderVariant::NONE
            }),
        ];
        for (root, variant) in combos {
            let wgsl = library
                .link(root, variant)
                .unwrap_or_else(|err| panic!("{err}"));
            let module = naga::front::wgsl::parse_str(&wgsl).unwrap_or_else(|err| {
                panic!(
                    "{} ({variant}): invalid WGSL: {}",
                    root.stem(),
                    err.emit_to_string(&wgsl)
                )
            });
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap_or_else(|err| {
                panic!("{} ({variant}): failed validation: {err:?}", root.stem())
            });
        }
    }

    /// 工程目录里的 `.wesl` 是可用的真源：落盘 → 从磁盘链接 → 改一行 → 链接结果跟着变。
    #[test]
    fn disk_source_round_trip() {
        let root = std::env::temp_dir().join(format!(
            "geese-shader-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&root).unwrap();

        // 首次落盘：写满内嵌源
        let written = ensure_shader_files(&root).expect("ensure_shader_files");
        assert!(!written.is_empty(), "no shader files were materialised");
        let dir = root.join("assets").join("shaders");

        // 第二次调用不应覆盖（工程已接管该目录）
        let again = ensure_shader_files(&root).expect("ensure_shader_files");
        assert!(again.is_empty(), "second call must not overwrite project files");

        let library = ShaderLibrary::new(ShaderSource::from_dir(&dir));
        library
            .link(ShaderRoot::PostTonemap, ShaderVariant::NONE)
            .expect("disk source must link");

        // 把工程里的一个文件改坏 → 链接失败。这正是「磁盘是真源」的证据（热重载读的就是它）。
        std::fs::write(dir.join("post_tonemap.wesl"), "this is not wgsl").unwrap();
        let library = ShaderLibrary::new(ShaderSource::from_dir(&dir));
        assert!(
            library.link(ShaderRoot::PostTonemap, ShaderVariant::NONE).is_err(),
            "edits on disk did not reach the linker"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    /// 网格 → 变体只有一个映射点，蒙皮与实例化互斥。
    #[test]
    fn mesh_flags_mapping() {
        use crate::mesh::MeshFlags;

        let plain = MeshFlags {
            has_normals: true,
            has_uv0: true,
            has_tangents: false,
            has_skin: false,
        };
        assert_eq!(ShaderVariant::for_mesh(&plain, false), ShaderVariant::NONE);

        let skinned = MeshFlags {
            has_skin: true,
            ..plain
        };
        assert_eq!(ShaderVariant::for_mesh(&skinned, false), ShaderVariant::SKIN);
        // 实例化路径不做蒙皮：变体必须是 INSTANCED
        assert_eq!(
            ShaderVariant::for_mesh(&skinned, true),
            ShaderVariant::INSTANCED
        );
        // 阴影通道只有蒙皮与否有意义
        assert_eq!(
            ShaderVariant::for_shadow(ShaderVariant::SKIN),
            ShaderVariant {
                instanced: false,
                skin: true,
                shadow: true
            }
        );
        assert_eq!(
            ShaderVariant::for_shadow(ShaderVariant::INSTANCED),
            ShaderVariant::NONE
        );
    }

    /// 着色器 entry point 在某个 `@location` 上声明的顶点输入类型。
    fn format_of_naga_type(module: &naga::Module, ty: naga::Handle<naga::Type>) -> Option<wgpu::VertexFormat> {
        use naga::{ScalarKind, TypeInner, VectorSize};

        let TypeInner::Vector { size, scalar } = module.types[ty].inner else {
            return None;
        };
        let components = match size {
            VectorSize::Bi => 2,
            VectorSize::Tri => 3,
            VectorSize::Quad => 4,
        };
        match (scalar.kind, scalar.width, components) {
            (ScalarKind::Float, 4, 2) => Some(wgpu::VertexFormat::Float32x2),
            (ScalarKind::Float, 4, 3) => Some(wgpu::VertexFormat::Float32x3),
            (ScalarKind::Float, 4, 4) => Some(wgpu::VertexFormat::Float32x4),
            (ScalarKind::Uint, 4, 2) => Some(wgpu::VertexFormat::Uint32x2),
            (ScalarKind::Uint, 4, 3) => Some(wgpu::VertexFormat::Uint32x3),
            (ScalarKind::Uint, 4, 4) => Some(wgpu::VertexFormat::Uint32x4),
            _ => None,
        }
    }

    /// 递归收集一个参数（或它的 struct 成员）上的 `@location`。
    ///
    /// 两种常见写法都要认：`vs_main(@location(0) pos: vec3f, …)` 是参数自带 binding；
    /// `vs_main(input: VertexInput)` 则是 binding 落在入参 struct 的成员上。
    fn collect_locations(
        module: &naga::Module,
        ty: naga::Handle<naga::Type>,
        binding: Option<&naga::Binding>,
        inputs: &mut std::collections::BTreeMap<u32, wgpu::VertexFormat>,
    ) {
        match binding {
            Some(naga::Binding::Location { location, .. }) => {
                let format = format_of_naga_type(module, ty).unwrap_or_else(|| {
                    panic!("@location({location}) 的类型不是受支持的顶点格式")
                });
                inputs.insert(*location, format);
            }
            Some(naga::Binding::BuiltIn(_)) => {} // instance_index 之类不是顶点属性
            None => {
                if let naga::TypeInner::Struct { members, .. } = &module.types[ty].inner {
                    for member in members {
                        collect_locations(module, member.ty, member.binding.as_ref(), inputs);
                    }
                }
            }
        }
    }

    /// 从链接产物里读出 vertex entry point 的 `(location, 类型)` 集合。
    fn shader_vertex_inputs(wgsl: &str) -> std::collections::BTreeMap<u32, wgpu::VertexFormat> {
        let module = naga::front::wgsl::parse_str(wgsl).expect("linked WGSL must parse");
        let entry = module
            .entry_points
            .iter()
            .find(|entry| entry.stage == naga::ShaderStage::Vertex)
            .expect("shader has no vertex entry point");

        let mut inputs = std::collections::BTreeMap::new();
        for argument in &entry.function.arguments {
            collect_locations(&module, argument.ty, argument.binding.as_ref(), &mut inputs);
        }
        inputs
    }

    /// **Rust 侧顶点布局 ↔ WGSL 侧 `@location` 的自动校验**。
    ///
    /// 这两处是手写的两套东西：`GpuVertex::layout()` 给出 `(shader_location, format)`，
    /// `.wesl` 里写 `@location(N)` 与字段类型。以前它们只靠"看起来一样"对齐——给 shader
    /// 换个 location 或改个字段宽度都不会有任何报错。这里用 naga 反射把两边逐槽比对。
    ///
    /// 判据是**子集**而非相等：shader 可以只声明它用到的槽位（`shadow_depth` 非蒙皮变体
    /// 只读 `@location(0)`），但凡是它声明了的槽位，Rust 布局必须提供且类型一致。
    #[test]
    fn vertex_inputs_match_shader_locations() {
        use std::collections::BTreeMap;

        let library = embedded();
        // 两种顶点布局都必须提供着色器声明的那些槽位（布局对 shader 不可见，所以逐个校验）。
        let rust_inputs_of = |kind: crate::VertexLayoutKind| -> BTreeMap<u32, wgpu::VertexFormat> {
            kind.layouts()
                .iter()
                .flat_map(|layout| layout.attributes.iter())
                .map(|attribute| (attribute.shader_location, attribute.format))
                .collect()
        };
        let layouts: Vec<(crate::VertexLayoutKind, BTreeMap<u32, wgpu::VertexFormat>)> =
            crate::VertexLayoutKind::ALL
                .into_iter()
                .map(|kind| (kind, rust_inputs_of(kind)))
                .collect();

        let cases = [
            (ShaderRoot::ForwardPlus, ShaderVariant::NONE),
            (ShaderRoot::ForwardPlus, ShaderVariant::INSTANCED),
            (ShaderRoot::ForwardPlus, ShaderVariant::SKIN),
            (ShaderRoot::DeferredGeometry, ShaderVariant::NONE),
            (
                ShaderRoot::DeferredGeometry,
                ShaderVariant {
                    skin: true,
                    ..ShaderVariant::NONE
                },
            ),
            (ShaderRoot::ShadowDepth, ShaderVariant::NONE),
            (
                ShaderRoot::ShadowDepth,
                ShaderVariant {
                    shadow: true,
                    ..ShaderVariant::NONE
                },
            ),
        ];

        for (root, variant) in cases {
            let wgsl = library
                .link(root, variant)
                .unwrap_or_else(|err| panic!("{err}"));
            let shader_inputs = shader_vertex_inputs(&wgsl);

            for (kind, rust_inputs) in &layouts {
                for (location, shader_format) in &shader_inputs {
                    let rust_format = rust_inputs.get(location).unwrap_or_else(|| {
                        panic!(
                            "{} ({variant}, {kind:?}): shader 使用 @location({location})，                             但该布局没有这个槽位",
                            root.stem()
                        )
                    });
                    assert_eq!(
                        rust_format,
                        shader_format,
                        "{} ({variant}, {kind:?}): @location({location}) 类型不一致——                         Rust 布局是 {rust_format:?}，shader 声明的是 {shader_format:?}",
                        root.stem()
                    );
                }

                // 主渲染路径必须用满六个槽位（shadow 的两个变体是刻意的子集）
                if matches!(root, ShaderRoot::ForwardPlus) {
                    assert_eq!(
                        shader_inputs.len(),
                        rust_inputs.len(),
                        "{} ({kind:?}): forward_plus 应当声明全部 {} 个属性，实际 {} 个",
                        root.stem(),
                        rust_inputs.len(),
                        shader_inputs.len()
                    );
                }
            }
        }
    }

    /// `instanced` flag 打开才出现 storage 绑定，关闭时必须被裁掉。
    #[test]
    fn instanced_variant_shape() {
        let library = embedded();
        let base = library.link(ShaderRoot::ForwardPlus, ShaderVariant::NONE).unwrap();
        let instanced = library
            .link(ShaderRoot::ForwardPlus, ShaderVariant::INSTANCED)
            .unwrap();

        let base_module = naga::front::wgsl::parse_str(&base).expect("valid WGSL");
        let instanced_module = naga::front::wgsl::parse_str(&instanced).expect("valid WGSL");

        let has_instance_storage = |module: &naga::Module| {
            module.global_variables.iter().any(|(_, var)| {
                let naga::TypeInner::Array { base, .. } = module.types[var.ty].inner else {
                    return false;
                };
                module.types[base]
                    .name
                    .as_deref()
                    .is_some_and(|name| name.contains("InstanceData"))
            })
        };
        assert!(!has_instance_storage(&base_module));
        assert!(has_instance_storage(&instanced_module));
    }
}
