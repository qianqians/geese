//! Inspector 表单的纯逻辑：读取选中条目的可编辑字段，并把表单改动写回场景 JSON 文本。
//!
//! 与 `hierarchy` 一样只操作 `serde_json::Value` / JSON 文本，不依赖 egui，便于单测。

use serde_json::{Map, Value};

use crate::doc::{self, DocError};
use crate::hierarchy::{self, EntryKind, EntryTransform};

const DEFAULT_COLOR: [f32; 3] = [0.5, 0.5, 0.5];

/// 选中条目的可编辑字段快照（`before`/`after` 对比后只写改动字段）。
#[derive(Clone, Debug, PartialEq)]
pub struct EntryInfo {
    /// 条目 id；旧文件里未命名的对象为空串。
    pub id: String,
    pub parent: Option<String>,
    pub transform: EntryTransform,
    pub model_path: Option<String>,
    pub prefab_uuid: Option<String>,
    pub object_type: Option<String>,
    pub color: Option<[f32; 3]>,
    pub tag: Option<String>,
    pub script_count: usize,
}

fn array_of<'a>(root: &'a Value, key: &str) -> &'a [Value] {
    root.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn parse_vec3(value: &Value, default: [f32; 3]) -> Option<[f32; 3]> {
    match value {
        Value::Null => Some(default),
        Value::Array(items) if items.len() >= 3 => Some([
            items[0].as_f64()? as f32,
            items[1].as_f64()? as f32,
            items[2].as_f64()? as f32,
        ]),
        _ => None,
    }
}

fn field_vec3(value: &Value, key: &str, default: [f32; 3]) -> Option<[f32; 3]> {
    parse_vec3(value.get(key).unwrap_or(&Value::Null), default)
}

/// 读取选中条目；下标越界/字段类型不对返回 `None`。
pub fn read_entry(root: &Value, kind: EntryKind, index: usize) -> Option<EntryInfo> {
    let value = hierarchy::entry_value(root, kind, index)?;
    let transform = hierarchy::entry_local_transform(root, kind, index)?;
    let id = hierarchy::entry_id_at(root, kind, index).unwrap_or_default();
    let parent = hierarchy::parent_of(root, kind, index);
    let script_count = value
        .get("script")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let map = value.as_object()?;
    match kind {
        EntryKind::Object => Some(EntryInfo {
            id,
            parent,
            transform,
            model_path: None,
            prefab_uuid: None,
            object_type: map
                .get("object_type")
                .and_then(Value::as_str)
                .map(str::to_string),
            color: Some(field_vec3(value, "color", DEFAULT_COLOR)?),
            tag: map
                .get("tag")
                .and_then(Value::as_str)
                .filter(|tag| !tag.trim().is_empty())
                .map(str::to_string),
            script_count,
        }),
        EntryKind::Model => Some(EntryInfo {
            id,
            parent,
            transform,
            model_path: map
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_string),
            prefab_uuid: None,
            object_type: None,
            color: None,
            tag: None,
            script_count,
        }),
        EntryKind::Prefab => Some(EntryInfo {
            id,
            parent,
            transform,
            model_path: None,
            prefab_uuid: map
                .get("prefab_uuid")
                .and_then(Value::as_str)
                .map(str::to_string),
            object_type: None,
            color: None,
            tag: None,
            script_count,
        }),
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
    Value::Array(
        values
            .iter()
            .map(|value| Value::from(round4(*value)))
            .collect(),
    )
}

fn target_array_mut<'a>(
    root: &'a mut Value,
    kind: EntryKind,
    index: usize,
) -> Result<&'a mut Vec<Value>, DocError> {
    root.get_mut(kind.array_key())
        .and_then(Value::as_array_mut)
        .ok_or_else(|| DocError {
            message: format!("场景清单缺少 `{}` 数组", kind.array_key()),
            line: None,
        })
        .and_then(|entries| {
            if index < entries.len() {
                Ok(entries)
            } else {
                Err(DocError {
                    message: format!("{} 下标 {index} 不存在", kind.label_prefix()),
                    line: None,
                })
            }
        })
}

fn entry_map_mut<'a>(
    root: &'a mut Value,
    kind: EntryKind,
    index: usize,
) -> Result<&'a mut Map<String, Value>, DocError> {
    let entries = target_array_mut(root, kind, index)?;
    entries
        .get_mut(index)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| DocError {
            message: format!("{} 下标 {index} 不是对象", kind.label_prefix()),
            line: None,
        })
}

fn id_used_elsewhere(root: &Value, kind: EntryKind, index: usize, id: &str) -> bool {
    for other_kind in [EntryKind::Model, EntryKind::Object, EntryKind::Prefab] {
        for (other_index, value) in array_of(root, other_kind.array_key()).iter().enumerate() {
            if other_kind == kind && other_index == index {
                continue;
            }
            let other_id = value
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty());
            if other_id == Some(id) {
                return true;
            }
        }
    }
    false
}

fn has_children(root: &Value, id: &str) -> bool {
    for kind in [EntryKind::Model, EntryKind::Object] {
        for value in array_of(root, kind.array_key()) {
            if value.get("parent").and_then(Value::as_str) == Some(id) {
                return true;
            }
        }
    }
    false
}

fn update_parent_refs(root: &mut Value, old_id: &str, new_id: &str) {
    for kind in [EntryKind::Model, EntryKind::Object] {
        let Some(entries) = root.get_mut(kind.array_key()).and_then(Value::as_array_mut) else {
            continue;
        };
        for entry in entries {
            let Some(map) = entry.as_object_mut() else {
                continue;
            };
            if map.get("parent").and_then(Value::as_str) == Some(old_id) {
                map.insert("parent".to_string(), Value::String(new_id.to_string()));
            }
        }
    }
}

fn write_transform(map: &mut Map<String, Value>, kind: EntryKind, transform: &EntryTransform) -> Result<(), DocError> {
    match kind {
        EntryKind::Object => {
            map.insert("position".to_string(), vec3_value(transform.translation));
            map.insert(
                "rotation_euler".to_string(),
                vec3_value(transform.rotation_deg),
            );
            map.insert("scale".to_string(), vec3_value(transform.scale));
        }
        EntryKind::Model | EntryKind::Prefab => {
            let transform_value = map
                .entry("transform".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            let transform_map = transform_value.as_object_mut().ok_or_else(|| DocError {
                message: "`transform` 必须是对象".to_string(),
                line: None,
            })?;
            transform_map.insert("translation".to_string(), vec3_value(transform.translation));
            transform_map.insert("rotation".to_string(), vec3_value(transform.rotation_deg));
            transform_map.insert("scale".to_string(), vec3_value(transform.scale));
        }
    }
    Ok(())
}

/// 把 Inspector 表单的改动写回文本：只写 `before` → `after` 之间变化的字段。
/// id 重命名会同步改写所有指向旧 id 的 `parent`；父级改动复用 `hierarchy::set_parent` 校验。
pub fn apply_edit(
    text: &str,
    kind: EntryKind,
    index: usize,
    before: &EntryInfo,
    after: &EntryInfo,
) -> Result<String, DocError> {
    if before == after {
        return Ok(text.to_string());
    }
    if kind == EntryKind::Prefab && after.parent != before.parent {
        return Err(DocError {
            message: "Prefab 实例不支持父级".to_string(),
            line: None,
        });
    }

    let mut working = text.to_string();
    if after.parent != before.parent {
        working = hierarchy::set_parent(&working, kind, index, after.parent.as_deref())?;
    }

    let mut root = doc::parse_value(&working)?;

    let old_id = hierarchy::entry_id_at(&root, kind, index);
    let new_id = after.id.trim().to_string();
    if after.id != before.id || old_id.as_deref().unwrap_or("") != new_id {
        if new_id.is_empty() {
            if kind != EntryKind::Object {
                return Err(DocError {
                    message: "模型 / Prefab 的 id 不能为空".to_string(),
                    line: None,
                });
            }
            if let Some(old) = old_id.as_deref() {
                if has_children(&root, old) {
                    return Err(DocError {
                        message: format!("id `{old}` 被子节点引用，不能清空"),
                        line: None,
                    });
                }
            }
        } else {
            if id_used_elsewhere(&root, kind, index, &new_id) {
                return Err(DocError {
                    message: format!("id `{new_id}` 已被其它条目占用"),
                    line: None,
                });
            }
            if let Some(old) = old_id.as_deref() {
                if old != new_id {
                    update_parent_refs(&mut root, old, &new_id);
                }
            }
        }
        if !new_id.is_empty() {
            let map = entry_map_mut(&mut root, kind, index)?;
            map.insert("id".to_string(), Value::String(new_id.clone()));
        } else {
            let map = entry_map_mut(&mut root, kind, index)?;
            map.remove("id");
        }
    }

    let map = entry_map_mut(&mut root, kind, index)?;
    if after.transform != before.transform {
        write_transform(map, kind, &after.transform)?;
    }

    match kind {
        EntryKind::Object => {
            if after.object_type != before.object_type {
                let object_type = after.object_type.clone().unwrap_or_default();
                if object_type.trim().is_empty() {
                    return Err(DocError {
                        message: "object_type 不能为空".to_string(),
                        line: None,
                    });
                }
                map.insert("object_type".to_string(), Value::String(object_type));
            }
            if after.color != before.color {
                map.insert(
                    "color".to_string(),
                    vec3_value(after.color.unwrap_or(DEFAULT_COLOR)),
                );
            }
            if after.tag != before.tag {
                match after.tag.as_deref().map(str::trim).filter(|tag| !tag.is_empty()) {
                    Some(tag) => {
                        map.insert("tag".to_string(), Value::String(tag.to_string()));
                    }
                    None => {
                        map.remove("tag");
                    }
                }
            }
        }
        EntryKind::Model => {
            if after.model_path != before.model_path {
                let path = after.model_path.clone().unwrap_or_default();
                if path.trim().is_empty() {
                    return Err(DocError {
                        message: "模型 path 不能为空".to_string(),
                        line: None,
                    });
                }
                map.insert("path".to_string(), Value::String(path));
            }
        }
        EntryKind::Prefab => {
            if after.prefab_uuid != before.prefab_uuid {
                let uuid = after.prefab_uuid.clone().unwrap_or_default();
                if uuid.trim().is_empty() {
                    return Err(DocError {
                        message: "prefab_uuid 不能为空".to_string(),
                        line: None,
                    });
                }
                map.insert("prefab_uuid".to_string(), Value::String(uuid));
            }
        }
    }

    Ok(doc::pretty(&root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_text() -> String {
        doc::pretty(&serde_json::json!({
            "version": "1.0",
            "name": "inspector-test",
            "models": [
                { "id": "car", "path": "car.gltf", "transform": { "translation": [0.0, 0.0, 0.0] } },
                { "id": "wheel", "path": "wheel.gltf", "parent": "car" }
            ],
            "objects": [
                {
                    "id": "box",
                    "object_type": "cube",
                    "position": [1.0, 2.0, 3.0],
                    "scale": [1.0, 1.0, 1.0],
                    "color": [0.5, 0.5, 0.5]
                }
            ],
            "prefab_instances": [
                { "id": "door", "prefab_uuid": "uuid-1" }
            ]
        }))
    }

    #[test]
    fn read_entry_reads_object_model_and_prefab() {
        let root = doc::parse_value(&sample_text()).unwrap();
        let object = read_entry(&root, EntryKind::Object, 0).unwrap();
        assert_eq!(object.id, "box");
        assert_eq!(object.object_type.as_deref(), Some("cube"));
        assert_eq!(object.transform.translation, [1.0, 2.0, 3.0]);
        assert_eq!(object.color, Some([0.5, 0.5, 0.5]));
        assert_eq!(object.tag, None);

        let model = read_entry(&root, EntryKind::Model, 1).unwrap();
        assert_eq!(model.id, "wheel");
        assert_eq!(model.parent.as_deref(), Some("car"));
        assert_eq!(model.model_path.as_deref(), Some("wheel.gltf"));
        assert_eq!(model.transform.scale, [1.0, 1.0, 1.0]);

        let prefab = read_entry(&root, EntryKind::Prefab, 0).unwrap();
        assert_eq!(prefab.prefab_uuid.as_deref(), Some("uuid-1"));
    }

    #[test]
    fn apply_edit_updates_transform_color_and_tag() {
        let text = sample_text();
        let root = doc::parse_value(&text).unwrap();
        let before = read_entry(&root, EntryKind::Object, 0).unwrap();
        let mut after = before.clone();
        after.transform.translation = [4.0, 5.0, 6.0];
        after.color = Some([1.0, 0.0, 0.0]);
        after.tag = Some("spawn".to_string());
        after.object_type = Some("sphere".to_string());

        let updated = apply_edit(&text, EntryKind::Object, 0, &before, &after).unwrap();
        let updated_root = doc::parse_value(&updated).unwrap();
        let info = read_entry(&updated_root, EntryKind::Object, 0).unwrap();
        assert_eq!(info.transform.translation, [4.0, 5.0, 6.0]);
        assert_eq!(info.color, Some([1.0, 0.0, 0.0]));
        assert_eq!(info.tag.as_deref(), Some("spawn"));
        assert_eq!(info.object_type.as_deref(), Some("sphere"));
        // 其它条目不变
        assert_eq!(
            read_entry(&updated_root, EntryKind::Model, 0)
                .unwrap()
                .model_path
                .as_deref(),
            Some("car.gltf")
        );

        // 清空 tag 会移除字段
        let with_tag = after.clone();
        after.tag = None;
        let updated = apply_edit(&updated, EntryKind::Object, 0, &with_tag, &after).unwrap();
        let updated_root = doc::parse_value(&updated).unwrap();
        assert!(updated_root["objects"][0].get("tag").is_none());
    }

    #[test]
    fn apply_edit_renames_id_and_rewrites_child_parent_refs() {
        let text = sample_text();
        let root = doc::parse_value(&text).unwrap();
        let before = read_entry(&root, EntryKind::Model, 0).unwrap();
        let mut after = before.clone();
        after.id = "vehicle".to_string();

        let updated = apply_edit(&text, EntryKind::Model, 0, &before, &after).unwrap();
        let updated_root = doc::parse_value(&updated).unwrap();
        assert_eq!(
            read_entry(&updated_root, EntryKind::Model, 0).unwrap().id,
            "vehicle"
        );
        assert_eq!(
            read_entry(&updated_root, EntryKind::Model, 1)
                .unwrap()
                .parent
                .as_deref(),
            Some("vehicle")
        );
    }

    #[test]
    fn apply_edit_rejects_duplicate_id_and_parent_cycles() {
        let text = sample_text();
        let root = doc::parse_value(&text).unwrap();

        let before = read_entry(&root, EntryKind::Object, 0).unwrap();
        let mut duplicate = before.clone();
        duplicate.id = "car".to_string();
        assert!(apply_edit(&text, EntryKind::Object, 0, &before, &duplicate).is_err());

        let car_before = read_entry(&root, EntryKind::Model, 0).unwrap();
        let mut cycle = car_before.clone();
        cycle.parent = Some("wheel".to_string()); // wheel 是 car 的子节点
        assert!(apply_edit(&text, EntryKind::Model, 0, &car_before, &cycle).is_err());

        let mut clear_model_id = car_before.clone();
        clear_model_id.id = String::new();
        assert!(apply_edit(&text, EntryKind::Model, 0, &car_before, &clear_model_id).is_err());

        // 被引用的对象不能清空 id
        let with_child = apply_edit(
            &text,
            EntryKind::Model,
            1,
            &read_entry(&root, EntryKind::Model, 1).unwrap(),
            &{
                let mut child = read_entry(&root, EntryKind::Model, 1).unwrap();
                child.parent = Some("box".to_string());
                child
            },
        )
        .unwrap();
        let with_child_root = doc::parse_value(&with_child).unwrap();
        let object_before = read_entry(&with_child_root, EntryKind::Object, 0).unwrap();
        let mut clear_object_id = object_before.clone();
        clear_object_id.id = String::new();
        assert!(
            apply_edit(&with_child, EntryKind::Object, 0, &object_before, &clear_object_id)
                .is_err()
        );
    }

    #[test]
    fn apply_edit_updates_model_path_and_prefab_uuid() {
        let text = sample_text();
        let root = doc::parse_value(&text).unwrap();

        let model_before = read_entry(&root, EntryKind::Model, 0).unwrap();
        let mut model_after = model_before.clone();
        model_after.model_path = Some("assets/models/truck.glb".to_string());
        let updated = apply_edit(&text, EntryKind::Model, 0, &model_before, &model_after).unwrap();
        let updated_root = doc::parse_value(&updated).unwrap();
        assert_eq!(
            read_entry(&updated_root, EntryKind::Model, 0)
                .unwrap()
                .model_path
                .as_deref(),
            Some("assets/models/truck.glb")
        );

        let prefab_before = read_entry(&root, EntryKind::Prefab, 0).unwrap();
        let mut prefab_after = prefab_before.clone();
        prefab_after.prefab_uuid = Some("uuid-2".to_string());
        let updated = apply_edit(&text, EntryKind::Prefab, 0, &prefab_before, &prefab_after).unwrap();
        let updated_root = doc::parse_value(&updated).unwrap();
        assert_eq!(
            read_entry(&updated_root, EntryKind::Prefab, 0)
                .unwrap()
                .prefab_uuid
                .as_deref(),
            Some("uuid-2")
        );
    }

    #[test]
    fn unchanged_edit_returns_original_text() {
        let text = sample_text();
        let root = doc::parse_value(&text).unwrap();
        let info = read_entry(&root, EntryKind::Object, 0).unwrap();
        assert_eq!(apply_edit(&text, EntryKind::Object, 0, &info, &info).unwrap(), text);
    }
}
