//! 场景加载器。
//!
//! 从 `SceneManifest`（`.scene.json`）加载完整的场景：
//! - 合并多个 GLTF 模型（索引导出、变换应用）
//! - 程序化生成内联对象（plane/cube）
//! - 构建最终的 `Scene`

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use cgmath::{Euler, Matrix4, Point3, Rad, SquareMatrix, Vector3};
use cgmath::Matrix;
use math::AABB;
use material::{AlphaMode, Material, MaterialLibrary};
use render::ModelMesh;
use uuid::Uuid;

use asset::database::AssetDatabase;
use crate::manifest::{SceneManifest, TransformDef};
use crate::prefab_loader;
use crate::scene::Scene;
use crate::scene_object::SceneObject;
use crate::scene_object::DirtyFlags;
use crate::import_scene;
use avatar::{SceneNode, Transform};

/// Prefab 嵌套递归深度默认上限。
///
/// 当 `Prefab` A 引用 `Prefab` B 时，实例化过程会递归展开，
/// 此常量限制最大递归层数，防止无限嵌套导致栈溢出。
pub const DEFAULT_MAX_PREFAB_DEPTH: u32 = 8;

// ---------------------------------------------------------------------------
// glTF 导入缓存（场景编辑器增量重建用）
// ---------------------------------------------------------------------------

/// 一次 glTF 导入的结果（可克隆，供缓存复用）。
#[derive(Clone)]
struct ImportedModel {
    nodes: Vec<SceneNode>,
    objects: Vec<SceneObject>,
    materials: MaterialLibrary,
    animations: Vec<avatar::AnimationClip>,
    skins: Vec<avatar::Skin>,
    bounds: AABB,
}

impl ImportedModel {
    fn from_scene(scene: Scene) -> Self {
        let fields = scene.into_parts();
        Self {
            nodes: fields.nodes,
            objects: fields.objects,
            materials: fields.materials,
            animations: fields.animations,
            skins: fields.skins,
            bounds: fields.bounds,
        }
    }
}

/// glTF 导入缓存：按「文件路径 + 内容哈希」缓存导入结果，避免每次场景编辑都重新
/// 解析全部模型。文件内容变化（哈希不同）时自动重新导入。
#[derive(Default)]
pub struct GltfImportCache {
    entries: HashMap<String, (String, ImportedModel)>,
    hits: usize,
    misses: usize,
}

impl GltfImportCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// 缓存命中/未命中计数 `(misses, hits)`。
    pub fn stats(&self) -> (usize, usize) {
        (self.misses, self.hits)
    }

    fn import(
        &mut self,
        gltf_path: &str,
        max_objects: usize,
        max_depth: usize,
    ) -> Result<ImportedModel, Box<dyn std::error::Error>> {
        let mut hash = file_content_hash(Path::new(gltf_path))?;
        // 动画 sidecar（<model>.anim.json）也参与缓存键：改了动画 keyframe 要重新导入
        let sidecar = crate::animation_manifest::sidecar_path_for(gltf_path);
        if sidecar.is_file() {
            hash.push(':');
            hash.push_str(&file_content_hash(&sidecar)?);
        }
        if let Some((cached_hash, model)) = self.entries.get(gltf_path) {
            if *cached_hash == hash {
                self.hits += 1;
                return Ok(model.clone());
            }
        }
        self.misses += 1;
        let scene = import_scene(gltf_path.to_string(), max_objects, max_depth)?;
        let model = ImportedModel::from_scene(scene);
        self.entries
            .insert(gltf_path.to_string(), (hash, model.clone()));
        Ok(model)
    }
}

fn file_content_hash(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let bytes = std::fs::read(path)?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in &bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^= bytes.len() as u64;
    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    Ok(format!("{hash:016x}"))
}

/// 从 `.scene.json` 文件路径加载场景。
///
/// `scene_path` 是 `.scene.json` 文件的完整路径。
/// GLTF 模型路径相对于 `scene_path` 的父目录解析。
///
/// **注意**：此函数不传 `AssetDatabase`，因此场景中的 `prefab_instances`
/// 会被静默跳过。如需实例化 Prefab，请使用 `load_scene_from_manifest` 并传入 database。
pub fn load_scene_from_file(scene_path: &str, max_objects: usize, max_depth: usize) -> Result<Scene, Box<dyn std::error::Error>> {
    let path = Path::new(scene_path);
    let base_dir = path.parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());

    let mut file = std::fs::File::open(scene_path)?;
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    let manifest: SceneManifest = serde_json::from_str(&content)?;

    load_scene_from_manifest(&manifest, &base_dir, max_objects, max_depth, None)
}

/// 从已解析的 `SceneManifest` 构建场景。
///
/// `database` 用于解析 Prefab UUID 到文件路径；为 `None` 时跳过 Prefab 实例化。
pub fn load_scene_from_manifest(
    manifest: &SceneManifest,
    base_path: &str,
    max_objects: usize,
    max_depth: usize,
    database: Option<&AssetDatabase>,
) -> Result<Scene, Box<dyn std::error::Error>> {
    load_scene_from_manifest_cached(manifest, base_path, max_objects, max_depth, database, None)
}

/// 同 [`load_scene_from_manifest`]，但可传入跨多次加载复用的 [`GltfImportCache`]。
///
/// 场景编辑器每次应用 JSON 都调用本函数并共享同一个 cache，未变化的 glTF 不再重新导入。
pub fn load_scene_from_manifest_cached(
    manifest: &SceneManifest,
    base_path: &str,
    max_objects: usize,
    max_depth: usize,
    database: Option<&AssetDatabase>,
    mut cache: Option<&mut GltfImportCache>,
) -> Result<Scene, Box<dyn std::error::Error>> {
    let mut all_nodes: Vec<SceneNode> = vec![];
    let mut all_objects: Vec<SceneObject> = vec![];
    let mut all_materials = MaterialLibrary::default();
    let mut all_animations: Vec<avatar::AnimationClip> = vec![];
    let mut all_skins: Vec<avatar::Skin> = vec![];
    let mut global_bounds = AABB::new(
        Point3::new(std::f32::MAX, std::f32::MAX, std::f32::MAX),
        Point3::new(std::f32::MIN, std::f32::MIN, std::f32::MIN),
    );

    // 层级：model/object 的 id → 根节点下标；parent 待所有节点建好后统一应用。
    let mut id_to_root: HashMap<String, usize> = HashMap::new();
    let mut parent_edges: Vec<(String, Vec<usize>)> = Vec::new();

    // 1. 加载每个 GLTF 模型
    for model in &manifest.models {
        let gltf_path = format!("{}/{}", base_path, model.path);
        let mut imported = match cache.as_deref_mut() {
            Some(cache) => cache.import(&gltf_path, max_objects, max_depth)?,
            None => ImportedModel::from_scene(import_scene(gltf_path, max_objects, max_depth)?),
        };

        let node_offset = all_nodes.len();
        let object_offset = all_objects.len();
        let skin_offset = all_skins.len();
        let material_offset = all_materials.materials.len();

        let transform_matrix = build_transform_matrix(&model.transform);

        // 记录该模型的根节点（glTF 文档可能有多个根）；parent 在最后统一应用。
        let model_roots: Vec<usize> = imported
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.parent.is_none())
            .map(|(index, _)| node_offset + index)
            .collect();
        if let Some(&first_root) = model_roots.first() {
            id_to_root.entry(model.id.clone()).or_insert(first_root);
        }
        if let Some(parent_id) = &model.parent {
            if !model_roots.is_empty() {
                parent_edges.push((parent_id.clone(), model_roots.clone()));
            }
        }

        // 对根节点应用变换 + 偏移所有索引引用
        for node in &mut imported.nodes {
            if node.parent.is_none() {
                apply_transform_to_root(node, &model.transform);
            }
            offset_node_indices(node, node_offset, object_offset, skin_offset, material_offset);
        }

        // 偏移 SceneObject 中的 node/skin/material 引用
        for obj in &mut imported.objects {
            obj.node += node_offset;
            if let Some(ref mut skin_h) = obj.mesh.skin {
                skin_h.0 += skin_offset;
            }
            if let Some(ref mut mat_h) = obj.mesh.material {
                mat_h.0 += material_offset;
            }
        }

        // 把 manifest 里的脚本挂到该模型的根对象上（glTF 可能有多个根节点，挂第一个），
        // 并把根对象的 entity 类型标为 `model`——脚本里读 `self.entity_type` 就是它。
        let root_object = imported
            .objects
            .iter()
            .position(|obj| {
                imported
                    .nodes
                    .get(obj.node)
                    .map(|node| node.parent.is_none())
                    .unwrap_or(false)
            });
        if let Some(index) = root_object {
            let object = &mut imported.objects[index];
            object.entity_type = "model".to_string();
            object.scripts = model.script.clone();
        }

        // 偏移 skin 中的 joint 引用
        for skin in &mut imported.skins {
            for joint in &mut skin.joints {
                *joint += node_offset;
            }
        }

        // 偏移 animation channel 中的 target_node
        for anim in &mut imported.animations {
            for channel in &mut anim.channels {
                channel.target_node += node_offset;
            }
        }

        // 合并 AABB
        let transformed_bounds = transform_aabb_merge(imported.bounds, transform_matrix);
        global_bounds = merge_aabb(global_bounds, transformed_bounds);

        // 追加到全局列表
        all_nodes.append(&mut imported.nodes);
        all_objects.append(&mut imported.objects);
        all_materials.materials.append(&mut imported.materials.materials);
        all_materials.textures.append(&mut imported.materials.textures);
        all_animations.append(&mut imported.animations);
        all_skins.append(&mut imported.skins);
    }

    // 构建中间 Scene，供 Prefab 实例化和程序化对象添加
    let mut scene = Scene::new(
        all_nodes,
        all_objects,
        all_materials,
        all_animations,
        all_skins,
        global_bounds,
        max_objects,
        max_depth,
    );

    // 1.5. 处理 Prefab 实例引用
    if !manifest.prefab_instances.is_empty() {
        if let Some(db) = database {
            for prefab_def in &manifest.prefab_instances {
                let entry = db.entry_by_uuid(&prefab_def.prefab_uuid)
                    .ok_or_else(|| format!(
                        "[loader] Prefab UUID '{}' not found in database (instance '{}')",
                        prefab_def.prefab_uuid, prefab_def.id
                    ))?;
                let prefab_abs_path = db.project_root().join(&entry.path);
                let prefab_manifest = prefab_loader::load_prefab_manifest(
                    &prefab_abs_path.to_string_lossy()
                )?;
                prefab_loader::instantiate_prefab_with_overrides(
                    &mut scene,
                    &prefab_manifest,
                    &prefab_def.transform,
                    db,
                    DEFAULT_MAX_PREFAB_DEPTH,
                    Some(&prefab_def.overrides),
                )?;
            }
        } else {
            log::warn!(
                "[loader] {} prefab instance(s) in manifest but no AssetDatabase provided; skipping",
                manifest.prefab_instances.len()
            );
        }
    }

    // 2. 处理程序化内联对象
    for obj_def in &manifest.objects {
        // 程序化物体统一用「单位网格 + 节点 scale = manifest.scale」：
        // 这样 plane/cube/sphere/cylinder 的 scale 都以同一方式作用到世界变换，
        // 也保证 local_aabb([-0.5,0.5]^3) 经 world scale 后与可见几何一致。
        let (mesh, color) = match obj_def.object_type.as_str() {
            "plane" => (
                crate::primitives::create_plane_mesh_procedural(1.0, 1.0),
                obj_def.color,
            ),
            "cube" => (
                crate::primitives::create_cube_mesh_procedural(1.0, 1.0, 1.0),
                obj_def.color,
            ),
            "sphere" => (
                crate::primitives::create_sphere_mesh_procedural(0.5, 32, 16),
                obj_def.color,
            ),
            "cylinder" => (
                crate::primitives::create_cylinder_mesh_procedural(0.5, 1.0, 32),
                obj_def.color,
            ),
            _ => continue,
        };

        let material_idx = scene.materials.materials.len();
        scene.materials.materials.push(create_pbr_material(&obj_def.object_type, color));

        let mut obj_mesh = mesh;
        obj_mesh.material = Some(render::MaterialHandle(material_idx));

        let node_index = scene.nodes.len();
        if let Some(id) = &obj_def.id {
            if !id.trim().is_empty() {
                id_to_root.entry(id.clone()).or_insert(node_index);
            }
        }
        if let Some(parent_id) = &obj_def.parent {
            if !parent_id.trim().is_empty() {
                parent_edges.push((parent_id.clone(), vec![node_index]));
            }
        }
        let entity_id = add_procedural_object(
            &mut scene.nodes,
            &mut scene.objects,
            obj_mesh,
            obj_def.position,
            obj_def.rotation_euler.unwrap_or([0.0, 0.0, 0.0]),
            obj_def.scale,
            obj_def.tag.clone(),
            &obj_def.object_type,
            obj_def.script.clone(),
        );
        if let Some(events) = &obj_def.events {
            scene.add_event_component(entity_id, events.clone());
        }

        // 更新全局 AABB
        let pos = Point3::new(obj_def.position[0], obj_def.position[1], obj_def.position[2]);
        let half = Vector3::new(
            obj_def.scale[0] * 0.5,
            obj_def.scale[1] * 0.5,
            obj_def.scale[2] * 0.5,
        );
        scene.bounds = merge_aabb(
            scene.bounds,
            AABB::new(pos - half, pos + half),
        );
    }

    // 3. 处理环境光照
    setup_environment(&manifest.environment, &mut scene.nodes, &mut scene.objects);

    // 3.5 应用 model/object 的 parent 引用（引用 id 映射到根节点；跳过自引用/循环/缺失父级）
    for (parent_id, children) in &parent_edges {
        let Some(&parent_node) = id_to_root.get(parent_id) else {
            log::warn!("[loader] parent `{parent_id}` 不存在，忽略该父子关系");
            continue;
        };
        for &child in children {
            if child == parent_node || child >= scene.nodes.len() || parent_node >= scene.nodes.len() {
                continue;
            }
            // 向上走父链，若遇到 child 成环则拒绝
            let mut cursor = Some(parent_node);
            let mut cycle = false;
            while let Some(index) = cursor {
                if index == child {
                    cycle = true;
                    break;
                }
                cursor = scene.nodes.get(index).and_then(|node| node.parent);
            }
            if cycle {
                log::warn!("[loader] 父子关系成环（child {child} -> parent {parent_node}），已忽略");
                continue;
            }
            scene.nodes[child].parent = Some(parent_node);
            if !scene.nodes[parent_node].children.contains(&child) {
                scene.nodes[parent_node].children.push(child);
            }
        }
    }

    // 4. 如果没有任何内容，使用默认 bounds
    if scene.bounds.min.x == std::f32::MAX {
        scene.bounds = AABB::new(
            Point3::new(-100.0, -100.0, -100.0),
            Point3::new(100.0, 100.0, 100.0),
        );
    }

    // 5. 更新世界变换（程序化对象和 Prefab 实例的 AABB 需要从局部变换到世界空间）
    //    然后重建索引（static/dynamic 分类）和八叉树
    scene.update_world_transforms();
    scene.rebuild_object_indices();
    scene.rebuild_octree();

    Ok(scene)
}

// ---------------------------------------------------------------------------
// 辅助函数
// ---------------------------------------------------------------------------

/// 构建 4x4 变换矩阵，用于 AABB 变换。
pub(crate) fn build_transform_matrix(tf: &TransformDef) -> Matrix4<f32> {
    use cgmath::Rotation3;
    let translation = Matrix4::from_translation(Vector3::new(
        tf.translation[0],
        tf.translation[1],
        tf.translation[2],
    ));
    let rotation = cgmath::Quaternion::from_angle_y(Rad(tf.rotation[1].to_radians()))
        * cgmath::Quaternion::from_angle_x(Rad(tf.rotation[0].to_radians()))
        * cgmath::Quaternion::from_angle_z(Rad(tf.rotation[2].to_radians()));
    let scale = Matrix4::from_nonuniform_scale(tf.scale[0], tf.scale[1], tf.scale[2]);
    translation * Matrix4::from(rotation) * scale
}

/// 对 GLTF 根节点应用外部变换。
pub(crate) fn apply_transform_to_root(node: &mut SceneNode, tf: &TransformDef) {
    use cgmath::Rotation3;
    let rot = cgmath::Quaternion::from_angle_y(Rad(tf.rotation[1].to_radians()))
        * cgmath::Quaternion::from_angle_x(Rad(tf.rotation[0].to_radians()))
        * cgmath::Quaternion::from_angle_z(Rad(tf.rotation[2].to_radians()));
    node.local_transform.translation =
        Vector3::new(tf.translation[0], tf.translation[1], tf.translation[2]);
    node.local_transform.rotation = rot;
    node.local_transform.scale = Vector3::new(tf.scale[0], tf.scale[1], tf.scale[2]);
}

/// 偏移 SceneNode 中的所有索引引用。
pub(crate) fn offset_node_indices(
    node: &mut SceneNode,
    node_offset: usize,
    object_offset: usize,
    _skin_offset: usize,
    _material_offset: usize,
) {
    node.id += node_offset;
    if let Some(ref mut parent) = node.parent {
        *parent += node_offset;
    }
    for child in &mut node.children {
        *child += node_offset;
    }
    for obj_idx in &mut node.objects {
        *obj_idx += object_offset;
    }
}

/// 合并两个 AABB。
pub(crate) fn merge_aabb(a: AABB, b: AABB) -> AABB {
    AABB {
        min: Point3::new(
            a.min.x.min(b.min.x),
            a.min.y.min(b.min.y),
            a.min.z.min(b.min.z),
        ),
        max: Point3::new(
            a.max.x.max(b.max.x),
            a.max.y.max(b.max.y),
            a.max.z.max(b.max.z),
        ),
    }
}

/// 用变换矩阵变换 AABB 并与目标合并。
fn transform_aabb_merge(mut target: AABB, matrix: Matrix4<f32>) -> AABB {
    use cgmath::Transform;
    let corners = [
        Point3::new(target.min.x, target.min.y, target.min.z),
        Point3::new(target.min.x, target.min.y, target.max.z),
        Point3::new(target.min.x, target.max.y, target.min.z),
        Point3::new(target.min.x, target.max.y, target.max.z),
        Point3::new(target.max.x, target.min.y, target.min.z),
        Point3::new(target.max.x, target.min.y, target.max.z),
        Point3::new(target.max.x, target.max.y, target.min.z),
        Point3::new(target.max.x, target.max.y, target.max.z),
    ];
    target.min = Point3::new(std::f32::MAX, std::f32::MAX, std::f32::MAX);
    target.max = Point3::new(std::f32::MIN, std::f32::MIN, std::f32::MIN);
    for corner in &corners {
        let p = matrix.transform_point(*corner);
        target.min.x = target.min.x.min(p.x);
        target.min.y = target.min.y.min(p.y);
        target.min.z = target.min.z.min(p.z);
        target.max.x = target.max.x.max(p.x);
        target.max.y = target.max.y.max(p.y);
        target.max.z = target.max.z.max(p.z);
    }
    target
}

/// 添加程序化生成的对象。
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_procedural_object(
    nodes: &mut Vec<SceneNode>,
    objects: &mut Vec<SceneObject>,
    mesh: ModelMesh,
    position: [f32; 3],
    rotation_euler: [f32; 3],
    scale: [f32; 3],
    _tag: Option<String>,
    entity_type: &str,
    scripts: Vec<crate::ScriptDef>,
) -> String {
    let entity_id = Uuid::new_v4().to_string();
    let node_id = nodes.len();

    let translation = Vector3::new(position[0], position[1], position[2]);
    let rotation: cgmath::Quaternion<f32> = Euler::new(
        Rad(rotation_euler[0].to_radians()),
        Rad(rotation_euler[1].to_radians()),
        Rad(rotation_euler[2].to_radians()),
    )
    .into();
    let transform = Transform {
        translation,
        rotation,
        scale: Vector3::new(scale[0], scale[1], scale[2]),
    };

    let mut node = SceneNode::new(node_id, None, transform);
    node.objects = vec![objects.len()];
    nodes.push(node);

    // local_aabb 在本地坐标系中，相对于节点位置
    let half = Vector3::new(0.5, 0.5, 0.5);
    let local_aabb = AABB::new(
        Point3::new(-half.x, -half.y, -half.z),
        Point3::new(half.x, half.y, half.z),
    );

    let model_matrix = transform.matrix();
    objects.push(SceneObject {
        entity_id: entity_id.clone(),
        node: node_id,
        mesh_name: None,
        local_aabb,
        aabb: local_aabb,
        center: Point3::new(0.0, 0.0, 0.0),
        mesh,
        model_matrix: model_matrix.into(),
        normal_matrix: model_matrix.invert().unwrap_or(Matrix4::identity()).transpose().into(),
        joint_matrices: vec![],
        dirty: DirtyFlags::all(),
        prefab_source: None,
        entity_type: entity_type.to_string(),
        scripts,
    });
    entity_id
}

/// 设置环境光照（创建光源节点和对象）。
fn setup_environment(
    _env: &crate::manifest::Environment,
    _nodes: &mut Vec<SceneNode>,
    _objects: &mut Vec<SceneObject>,
) {
    // 方向光信息已保存在 manifest 中，后续渲染器可从此读取。
    // 当前 Scene 通过 AABB bounds 和 frustum 管理渲染，
    // 光源作为场景元数据，随 manifest 一起传递。
}

pub fn create_pbr_material(name: &str, color: [f32; 3]) -> Material {
    Material {
        name: Some(name.to_string()),
        base_color_factor: [color[0], color[1], color[2], 1.0],
        metallic_factor: 0.0,
        roughness_factor: 0.8,
        emissive_factor: [0.0, 0.0, 0.0],
        alpha_mode: AlphaMode::Opaque,
        alpha_cutoff: 0.5,
        base_color_texture: None,
        normal_texture: None,
        normal_scale: 1.0,
        metallic_roughness_texture: None,
        occlusion_texture: None,
        occlusion_strength: 1.0,
        emissive_texture: None,
        double_sided: false,
        custom_shader: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{SceneManifest, SceneObjectDef};

    #[test]
    fn load_empty_manifest() {
        let manifest = SceneManifest::empty("EmptyTest");
        let scene = load_scene_from_manifest(&manifest, ".", 100, 4, None);
        assert!(scene.is_ok());
        let scene = scene.unwrap();
        assert!(scene.objects().is_empty());
    }

    #[test]
    fn load_manifest_with_procedural_objects() {
        let mut manifest = SceneManifest::empty("ProcTest");
        manifest.objects.push(SceneObjectDef {
            id: None,
            parent: None,
            object_type: "plane".into(),
            position: [0.0, 0.0, 0.0],
            scale: [10.0, 1.0, 10.0],
            color: [0.5, 0.5, 0.5],
            rotation_euler: None,
            tag: None,
            physics: None,
            navmesh: None,
            character_controller: None,
            script: Vec::new(),
            events: None,
            _body_kind: None,
        });
        manifest.objects.push(SceneObjectDef {
            id: None,
            parent: None,
            object_type: "cube".into(),
            position: [5.0, 0.5, -3.0],
            scale: [1.0, 1.0, 1.0],
            color: [0.8, 0.3, 0.3],
            rotation_euler: Some([0.0, 45.0, 0.0]),
            tag: None,
            physics: None,
            navmesh: None,
            character_controller: None,
            script: Vec::new(),
            events: None,
            _body_kind: None,
        });

        let scene = load_scene_from_manifest(&manifest, ".", 100, 4, None);
        assert!(scene.is_ok());
        let scene = scene.unwrap();
        assert!(scene.objects().len() >= 2);
    }

    #[test]
    fn manifest_events_register_on_scene_and_trigger() {
        let mut manifest = SceneManifest::empty("EventTest");
        manifest.objects.push(SceneObjectDef {
            id: None,
            parent: None,
            object_type: "cube".into(),
            position: [0.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0],
            color: [0.5, 0.5, 0.5],
            rotation_euler: None,
            tag: None,
            physics: None,
            navmesh: None,
            character_controller: None,
            script: Vec::new(),
            events: Some(event::EventComponentDef {
                entries: vec![event::EventEntryDef {
                    trigger: "on_enter".into(),
                    response: "open_door".into(),
                }],
            }),
            _body_kind: None,
        });

        let mut scene = load_scene_from_manifest(&manifest, ".", 100, 4, None).unwrap();
        assert_eq!(scene.objects().len(), 1);
        scene.evaluate_event_components();
        let triggered = scene.drain_triggered_events();
        assert_eq!(triggered.len(), 1);
        assert_eq!(triggered[0].1, "open_door");
        assert_eq!(triggered[0].0, scene.objects()[0].entity_id);
    }

    #[test]
    fn procedural_primitives_apply_manifest_scale_via_node_transform() {
        let mut manifest = SceneManifest::empty("ScaleTest");
        for (object_type, scale) in [
            ("sphere", [2.0, 3.0, 4.0]),
            ("cylinder", [1.5, 2.5, 1.5]),
            ("plane", [10.0, 1.0, 10.0]),
        ] {
            manifest.objects.push(SceneObjectDef {
                id: None,
                parent: None,
                object_type: object_type.into(),
                position: [0.0, 0.0, 0.0],
                scale,
                color: [0.5, 0.5, 0.5],
                rotation_euler: None,
                tag: None,
                physics: None,
                navmesh: None,
                character_controller: None,
                script: Vec::new(),
                events: None,
                _body_kind: None,
            });
        }
        let mut scene = load_scene_from_manifest(&manifest, ".", 100, 4, None).unwrap();
        scene.update_world_transforms();
        for (obj, scale) in scene.objects().iter().zip([
            [2.0f32, 3.0, 4.0],
            [1.5, 2.5, 1.5],
            [10.0, 1.0, 10.0],
        ]) {
            let size = obj.aabb.max - obj.aabb.min;
            // 转动/缩放后统一比较对角分量长度（plane/cylinder 的 y 是 local ±0.5 * scale）
            assert!(
                (size.x - scale[0]).abs() < 1e-3
                    && (size.y - scale[1]).abs() < 1e-3
                    && (size.z - scale[2]).abs() < 1e-3,
                "scale {scale:?} not applied, aabb size = {size:?}"
            );
        }
    }

    fn write_triangle_gltf(dir: &Path) {
        let mut bin = Vec::new();
        for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        std::fs::write(dir.join("tri.bin"), &bin).unwrap();
        let gltf = r#"{
  "asset": { "version": "2.0" },
  "scene": 0,
  "scenes": [ { "nodes": [0] } ],
  "nodes": [ { "mesh": 0 } ],
  "meshes": [ { "name": "tri", "primitives": [ { "attributes": { "POSITION": 0 }, "indices": 1 } ] } ],
  "buffers": [ { "uri": "tri.bin", "byteLength": 42 } ],
  "bufferViews": [
    { "buffer": 0, "byteOffset": 0, "byteLength": 36, "target": 34962 },
    { "buffer": 0, "byteOffset": 36, "byteLength": 6, "target": 34963 }
  ],
  "accessors": [
    { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0,0,0], "max": [1,1,0] },
    { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" }
  ]
}"#;
        std::fs::write(dir.join("tri.gltf"), gltf).unwrap();
    }

    #[test]
    fn manifest_parent_links_objects_and_model_roots() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("manifest_parent_links");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        write_triangle_gltf(&root);

        let manifest: SceneManifest = serde_json::from_str(
            r#"{
              "version": "1.0", "name": "parent",
              "models": [ { "id": "parent_model", "path": "tri.gltf",
                             "transform": { "translation": [5.0, 0.0, 0.0] } } ],
              "objects": [
                { "id": "parent_obj", "object_type": "cube", "position": [2.0, 0.0, 0.0], "scale": [1,1,1] },
                { "id": "child_obj", "parent": "parent_obj", "object_type": "sphere",
                  "position": [1.0, 0.0, 0.0], "scale": [1,1,1] },
                { "id": "model_child", "parent": "parent_model", "object_type": "plane",
                  "position": [1.0, 0.0, 0.0], "scale": [1,1,1] }
              ]
            }"#,
        )
        .unwrap();
        let base = root.to_string_lossy().to_string();
        let mut scene = load_scene_from_manifest(&manifest, &base, 100, 8, None).unwrap();
        scene.update_world_transforms();

        // parent_obj 的世界位置 [2,0,0]；child_obj 相对它 [1,0,0] → [3,0,0]
        let child = scene
            .objects()
            .iter()
            .find(|object| object.entity_type == "sphere")
            .expect("应有 sphere 对象");
        assert!(
            (child.aabb.center().x - 3.0).abs() < 1e-3,
            "child_obj 世界中心应继承父级平移：{:?}",
            child.aabb.center()
        );

        // parent_model 根节点平移 [5,0,0]；model_child 相对它 [1,0,0] → [6,0,0]
        let model_child = scene
            .objects()
            .iter()
            .find(|object| object.entity_type == "plane")
            .expect("应有 plane 对象");
        assert!(
            (model_child.aabb.center().x - 6.0).abs() < 1e-3,
            "model_child 世界中心应继承模型根节点平移：{:?}",
            model_child.aabb.center()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gltf_import_cache_hits_unchanged_and_misses_when_content_changes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("gltf_import_cache");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        write_triangle_gltf(&root);

        let manifest: SceneManifest = serde_json::from_str(
            r#"{"version":"1.0","name":"cache","models":[{"id":"tri","path":"tri.gltf"}]}"#,
        )
        .unwrap();
        let base = root.to_string_lossy().to_string();
        let mut cache = GltfImportCache::new();

        let scene1 = load_scene_from_manifest_cached(
            &manifest,
            &base,
            100,
            8,
            None,
            Some(&mut cache),
        )
        .unwrap();
        assert_eq!(scene1.objects().len(), 1);
        assert_eq!(cache.stats(), (1, 0), "首次应导入（miss 1）");

        let scene2 = load_scene_from_manifest_cached(
            &manifest,
            &base,
            100,
            8,
            None,
            Some(&mut cache),
        )
        .unwrap();
        assert_eq!(scene2.objects().len(), 1);
        assert_eq!(cache.stats(), (1, 1), "未变化时应命中缓存");

        // 修改 gltf 内容（加一个换行）→ 内容哈希变化 → 重新导入
        let text = std::fs::read_to_string(root.join("tri.gltf")).unwrap();
        std::fs::write(root.join("tri.gltf"), format!("{text}\n")).unwrap();
        let _ = load_scene_from_manifest_cached(
            &manifest,
            &base,
            100,
            8,
            None,
            Some(&mut cache),
        )
        .unwrap();
        assert_eq!(cache.stats(), (2, 1), "内容变化应失效缓存");
        let _ = std::fs::remove_dir_all(&root);
    }
}
