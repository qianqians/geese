//! 场景 Prefab 实例的覆写表逻辑（纯 JSON，不依赖 egui/GPU）。
//!
//! 覆写表写在场景清单 `prefab_instances[i].overrides`：
//! `{ "<节点路径>": { translation?, rotation?, scale?, color? } }`；
//! 节点路径从 Prefab 根节点名沿 `children` 用 `/` 连接（如 `Root/Tower`），
//! 与 `prefab_loader` 的匹配规则一致，键序由 B 树保证稳定。

use std::collections::BTreeMap;

use scene::manifest::TransformDef;
use scene::prefab_manifest::{PrefabManifest, PrefabMeshDef, PrefabNodeOverride, PrefabOverrideTable};
use serde_json::{Map, Value};

use crate::doc::{self, DocError};

/// 可覆写的字段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverrideField {
    Translation,
    Rotation,
    Scale,
    Color,
}

impl OverrideField {
    pub fn key(self) -> &'static str {
        match self {
            OverrideField::Translation => "translation",
            OverrideField::Rotation => "rotation",
            OverrideField::Scale => "scale",
            OverrideField::Color => "color",
        }
    }
}

/// Prefab 里一个可覆写节点的展示信息。
#[derive(Clone, Debug)]
pub struct PrefabNodeInfo {
    /// 从根到该节点的路径（节点名用 `/` 连接）。
    pub path: String,
    pub name: String,
    /// 展示用类型摘要（`cube` / `模型` / `嵌套 Prefab` / `组`）。
    pub kind: String,
    pub transform: TransformDef,
    /// 程序化网格的原始颜色（仅 procedural 节点有，供覆写默认值使用）。
    pub color: Option<[f32; 3]>,
}

fn node_kind_label(manifest: &PrefabManifest, node: &scene::prefab_manifest::PrefabNodeDef) -> String {
    if let Some(mesh) = &node.mesh {
        match mesh {
            PrefabMeshDef::ModelRef { .. } => "模型".to_string(),
            PrefabMeshDef::Procedural { object_type, .. } => object_type.clone(),
        }
    } else if let Some(uuid) = &node.prefab_ref {
        let _ = manifest;
        format!("嵌套 Prefab {uuid}")
    } else {
        "组".to_string()
    }
}

/// 按 Prefab 定义遍历节点树，返回所有节点的路径/变换/颜色信息。
pub fn node_entries(manifest: &PrefabManifest) -> Vec<PrefabNodeInfo> {
    let mut result = Vec::new();
    let mut visited = vec![false; manifest.nodes.len()];
    let roots: Vec<usize> = if manifest.root_nodes.is_empty() {
        (0..manifest.nodes.len()).collect()
    } else {
        manifest.root_nodes.clone()
    };
    for root in roots {
        collect_nodes(manifest, root, "", &mut visited, 0, &mut result);
    }
    result
}

fn collect_nodes(
    manifest: &PrefabManifest,
    index: usize,
    prefix: &str,
    visited: &mut [bool],
    depth: usize,
    result: &mut Vec<PrefabNodeInfo>,
) {
    if depth > 64 || index >= manifest.nodes.len() {
        return;
    }
    if visited[index] {
        return;
    }
    visited[index] = true;
    let node = &manifest.nodes[index];
    let path = if prefix.is_empty() {
        node.name.clone()
    } else {
        format!("{prefix}/{}", node.name)
    };
    let color = match &node.mesh {
        Some(PrefabMeshDef::Procedural { color, .. }) => Some(*color),
        _ => None,
    };
    result.push(PrefabNodeInfo {
        path: path.clone(),
        name: node.name.clone(),
        kind: node_kind_label(manifest, node),
        transform: node.transform.clone(),
        color,
    });
    for &child in &node.children {
        collect_nodes(manifest, child, &path, visited, depth + 1, result);
    }
}

/// 读取某个 Prefab 实例的覆写表；缺省/非法字段退化为空表。
pub fn instance_overrides(root: &Value, instance_index: usize) -> Option<PrefabOverrideTable> {
    let instance = root
        .get("prefab_instances")
        .and_then(Value::as_array)
        .and_then(|instances| instances.get(instance_index))?;
    match instance.get("overrides") {
        None | Some(Value::Null) => Some(PrefabOverrideTable::new()),
        Some(value) => serde_json::from_value(value.clone()).ok(),
    }
}

fn round4(value: f32) -> f64 {
    let rounded = (value as f64 * 10_000.0).round() / 10_000.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn vec3_value(values: [f32; 3]) -> Value {
    Value::Array(values.iter().map(|v| Value::from(round4(*v))).collect())
}

fn parse_root(text: &str) -> Result<Value, DocError> {
    doc::parse_value(text)
}

fn instance_map_mut<'a>(root: &'a mut Value, index: usize) -> Result<&'a mut Map<String, Value>, DocError> {
    root.get_mut("prefab_instances")
        .and_then(Value::as_array_mut)
        .and_then(|instances| instances.get_mut(index))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| DocError {
            message: format!("prefab_instances[{index}] 不存在或不是对象"),
            line: None,
        })
}

fn overrides_map_mut<'a>(
    instance: &'a mut Map<String, Value>,
) -> Result<&'a mut Map<String, Value>, DocError> {
    let value = instance
        .entry("overrides".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    value.as_object_mut().ok_or_else(|| DocError {
        message: "prefab 实例的 `overrides` 必须是对象".to_string(),
        line: None,
    })
}

/// 写入一个覆写字段（值按 4 位小数取整）；空表时自动创建 `overrides`。
pub fn set_override(
    text: &str,
    instance_index: usize,
    node_path: &str,
    field: OverrideField,
    value: [f32; 3],
) -> Result<String, DocError> {
    let node_path = node_path.trim();
    if node_path.is_empty() {
        return Err(DocError {
            message: "覆写节点路径不能为空".to_string(),
            line: None,
        });
    }
    let mut root = parse_root(text)?;
    let instance = instance_map_mut(&mut root, instance_index)?;
    let overrides = overrides_map_mut(instance)?;
    let node_entry = overrides
        .entry(node_path.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let node_map = node_entry.as_object_mut().ok_or_else(|| DocError {
        message: format!("节点 `{node_path}` 的覆写项必须是对象"),
        line: None,
    })?;
    node_map.insert(field.key().to_string(), vec3_value(value));
    Ok(doc::pretty(&root))
}

/// 清除某个节点的全部覆写字段；覆写表空了就删掉 `overrides` 字段。
pub fn clear_node_override(
    text: &str,
    instance_index: usize,
    node_path: &str,
) -> Result<String, DocError> {
    let node_path = node_path.trim();
    let mut root = parse_root(text)?;
    let instance = instance_map_mut(&mut root, instance_index)?;
    if let Some(overrides) = instance.get_mut("overrides").and_then(Value::as_object_mut) {
        overrides.remove(node_path);
        if overrides.is_empty() {
            instance.remove("overrides");
        }
    }
    Ok(doc::pretty(&root))
}

/// 清除该实例的全部覆写（删掉 `overrides` 字段）。
pub fn clear_all_overrides(text: &str, instance_index: usize) -> Result<String, DocError> {
    let mut root = parse_root(text)?;
    let instance = instance_map_mut(&mut root, instance_index)?;
    instance.remove("overrides");
    Ok(doc::pretty(&root))
}

/// 读取某节点的覆写字段（未覆写返回 None）。
pub fn get_override(
    table: &PrefabOverrideTable,
    node_path: &str,
    field: OverrideField,
) -> Option<[f32; 3]> {
    let entry: &PrefabNodeOverride = table.get(node_path)?;
    match field {
        OverrideField::Translation => entry.translation,
        OverrideField::Rotation => entry.rotation,
        OverrideField::Scale => entry.scale,
        OverrideField::Color => entry.color,
    }
}

/// 把覆写表按节点路径归并（便于测试/摘要）。
pub fn table_len(table: &PrefabOverrideTable) -> usize {
    table.values().filter(|entry| {
        entry.translation.is_some()
            || entry.rotation.is_some()
            || entry.scale.is_some()
            || entry.color.is_some()
    }).count()
}

/// 保留给未来按字段写入的便捷空表构造。
pub fn empty_table() -> PrefabOverrideTable {
    BTreeMap::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use scene::prefab_manifest::{PrefabNodeDef, PrefabOverrides, PrefabMeshDef};

    fn prefab_manifest() -> PrefabManifest {
        PrefabManifest {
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
                    transform: TransformDef {
                        translation: [1.0, 0.0, 0.0],
                        rotation: [0.0; 3],
                        scale: [1.0; 3],
                    },
                    children: vec![],
                    mesh: Some(PrefabMeshDef::Procedural {
                        object_type: "cube".into(),
                        color: [0.5, 0.5, 0.5],
                        dimensions: [1.0, 1.0, 1.0],
                    }),
                    prefab_ref: None,
                    overrides: Some(PrefabOverrides::default()),
                    physics: None,
                    navmesh: None,
                    character_controller: None,
                    _body_kind: None,
                },
            ],
            root_nodes: vec![0],
        }
    }

    fn scene_text() -> String {
        doc::pretty(&serde_json::json!({
            "version": "1.0",
            "name": "test",
            "models": [],
            "objects": [],
            "prefab_instances": [
                { "id": "tower_1", "prefab_uuid": "uuid-1", "transform": { "translation": [10, 0, 0] } }
            ]
        }))
    }

    #[test]
    fn node_entries_walks_root_to_children_with_paths() {
        let entries = node_entries(&prefab_manifest());
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "Root");
        assert_eq!(entries[0].kind, "组");
        assert_eq!(entries[1].path, "Root/Tower");
        assert_eq!(entries[1].kind, "cube");
        assert_eq!(entries[1].transform.translation, [1.0, 0.0, 0.0]);
        assert_eq!(entries[1].color, Some([0.5, 0.5, 0.5]));
    }

    #[test]
    fn set_clear_override_fields_roundtrip_through_json() {
        let text = scene_text();
        let updated = set_override(
            &text,
            0,
            "Root/Tower",
            OverrideField::Translation,
            [4.0, 2.0, 0.0],
        )
        .unwrap();
        let updated = set_override(
            &updated,
            0,
            "Root/Tower",
            OverrideField::Color,
            [1.0, 0.0, 0.0],
        )
        .unwrap();
        let root = doc::parse_value(&updated).unwrap();
        let table = instance_overrides(&root, 0).unwrap();
        assert_eq!(
            get_override(&table, "Root/Tower", OverrideField::Translation),
            Some([4.0, 2.0, 0.0])
        );
        assert_eq!(
            get_override(&table, "Root/Tower", OverrideField::Color),
            Some([1.0, 0.0, 0.0])
        );
        assert_eq!(table_len(&table), 1);

        let cleared = clear_node_override(&updated, 0, "Root/Tower").unwrap();
        let root = doc::parse_value(&cleared).unwrap();
        assert!(root["prefab_instances"][0].get("overrides").is_none());
        assert!(instance_overrides(&root, 0).unwrap().is_empty());
    }

    #[test]
    fn clear_all_overrides_removes_field() {
        let text = scene_text();
        let updated = set_override(&text, 0, "Root/Tower", OverrideField::Scale, [2.0, 2.0, 2.0]).unwrap();
        let cleared = clear_all_overrides(&updated, 0).unwrap();
        let root = doc::parse_value(&cleared).unwrap();
        assert!(root["prefab_instances"][0].get("overrides").is_none());
    }

    #[test]
    fn bad_instance_index_is_an_error() {
        let text = scene_text();
        assert!(set_override(&text, 5, "Root", OverrideField::Translation, [0.0; 3]).is_err());
        assert!(set_override(&text, 0, "  ", OverrideField::Translation, [0.0; 3]).is_err());
    }
}
