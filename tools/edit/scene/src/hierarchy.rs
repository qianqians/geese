//! 场景层级大纲的纯逻辑：从场景 JSON 构建模型/物件/Prefab 树，以及增删/复制/改父级。
//!
//! 读写都基于 `serde_json::Value`（场景文件是真源），不碰窗口/GPU，便于单测。
//! 层级标识：`models[].id`、`objects[].id`（旧文件可缺省）、`prefab_instances[].id`；
//! 父子关系：`models[]/objects[]` 上的可选 `parent` 字段（引用另一条目的 `id`）。

use std::collections::{HashMap, HashSet};

use cgmath::{Euler, Matrix4, Point3, Quaternion, Rad, Rotation3, SquareMatrix, Transform, Vector3};
use serde_json::{Map, Value};

use crate::doc::{self, DocError};

/// 场景清单里的顶层条目种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Model,
    Object,
    Prefab,
}

impl EntryKind {
    pub fn array_key(self) -> &'static str {
        match self {
            EntryKind::Model => "models",
            EntryKind::Object => "objects",
            EntryKind::Prefab => "prefab_instances",
        }
    }

    pub fn label_prefix(self) -> &'static str {
        match self {
            EntryKind::Model => "模型",
            EntryKind::Object => "物件",
            EntryKind::Prefab => "Prefab",
        }
    }
}

/// 一条层级树行（扁平化后带缩进深度）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HierarchyRow {
    pub kind: EntryKind,
    /// 在其对应 JSON 数组里的下标。
    pub index: usize,
    /// 条目 id（可能缺省）。
    pub id: Option<String>,
    /// 显示文本（含类型/路径摘要）。
    pub label: String,
    /// 缩进深度（根 = 0）。
    pub depth: usize,
    /// 是否有子节点（用于图标）。
    pub has_children: bool,
}

#[derive(Clone, Debug)]
struct Node {
    kind: EntryKind,
    index: usize,
    id: Option<String>,
    label: String,
    parent: Option<String>,
    children: Vec<usize>,
}

fn entry_array<'a>(root: &'a Value, key: &str) -> &'a [Value] {
    root.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn entry_id(kind: EntryKind, value: &Value) -> Option<String> {
    match kind {
        EntryKind::Model | EntryKind::Prefab => str_field(value, "id").map(str::to_string),
        EntryKind::Object => str_field(value, "id").map(str::to_string),
    }
}

fn entry_label(kind: EntryKind, value: &Value, index: usize) -> String {
    let name = entry_id(kind, value);
    match kind {
        EntryKind::Model => {
            let id = name.unwrap_or_else(|| format!("#{index}"));
            let path = str_field(value, "path").unwrap_or("?");
            format!("模型 {id} · {path}")
        }
        EntryKind::Object => {
            let object_type = str_field(value, "object_type").unwrap_or("object");
            let name = name.unwrap_or_else(|| format!("#{index}"));
            format!("物件 {name} · {object_type}")
        }
        EntryKind::Prefab => {
            let id = name.unwrap_or_else(|| format!("#{index}"));
            let uuid = str_field(value, "prefab_uuid").unwrap_or("?");
            format!("Prefab {id} · {uuid}")
        }
    }
}

/// 把场景 JSON 拍平成层级树行（父在前、子紧随；父级缺失/成环时退化为根节点显示）。
pub fn build_rows(root: &Value) -> Vec<HierarchyRow> {
    let mut nodes: Vec<Node> = Vec::new();
    let mut order: Vec<usize> = Vec::new();

    for (kind, key) in [
        (EntryKind::Model, "models"),
        (EntryKind::Object, "objects"),
        (EntryKind::Prefab, "prefab_instances"),
    ] {
        for (index, value) in entry_array(root, key).iter().enumerate() {
            let id = entry_id(kind, value);
            let label = entry_label(kind, value, index);
            let parent = match kind {
                EntryKind::Prefab => None,
                _ => str_field(value, "parent").map(str::to_string),
            };
            let node_index = nodes.len();
            nodes.push(Node {
                kind,
                index,
                id,
                label,
                parent,
                children: Vec::new(),
            });
            order.push(node_index);
        }
    }

    let mut id_to_node: HashMap<String, usize> = HashMap::new();
    for (node_index, node) in nodes.iter().enumerate() {
        if let Some(id) = &node.id {
            id_to_node.entry(id.clone()).or_insert(node_index);
        }
    }

    let mut has_parent: HashSet<usize> = HashSet::new();
    // 先记下每个节点的父节点下标（按 id 找；找不到当根）
    let mut parent_of: Vec<Option<usize>> = vec![None; nodes.len()];
    for (node_index, node) in nodes.iter().enumerate() {
        if let Some(parent_id) = &node.parent {
            if let Some(&parent_index) = id_to_node.get(parent_id) {
                if parent_index != node_index {
                    parent_of[node_index] = Some(parent_index);
                }
            }
        }
    }
    // 去掉成环节点（沿父链走回自身则视为根）
    for node_index in 0..nodes.len() {
        let mut cursor = parent_of[node_index];
        let mut steps = 0usize;
        while let Some(parent_index) = cursor {
            if parent_index == node_index {
                parent_of[node_index] = None;
                break;
            }
            cursor = parent_of[parent_index];
            steps += 1;
            if steps > nodes.len() {
                parent_of[node_index] = None;
                break;
            }
        }
    }
    for (node_index, parent) in parent_of.iter().enumerate() {
        if let Some(parent_index) = parent {
            nodes[*parent_index].children.push(node_index);
            has_parent.insert(node_index);
        }
    }

    let mut rows = Vec::with_capacity(nodes.len());
    let mut visited: HashSet<usize> = HashSet::new();
    fn visit(
        node_index: usize,
        depth: usize,
        nodes: &[Node],
        visited: &mut HashSet<usize>,
        rows: &mut Vec<HierarchyRow>,
    ) {
        if !visited.insert(node_index) {
            return;
        }
        let node = &nodes[node_index];
        rows.push(HierarchyRow {
            kind: node.kind,
            index: node.index,
            id: node.id.clone(),
            label: node.label.clone(),
            depth,
            has_children: !node.children.is_empty(),
        });
        for &child in &node.children {
            visit(child, depth + 1, nodes, visited, rows);
        }
    }
    // 根节点按原始顺序；全部访问不到（如成环）的节点补作根，保证不丢条目
    for &node_index in &order {
        if !has_parent.contains(&node_index) {
            visit(node_index, 0, &nodes, &mut visited, &mut rows);
        }
    }
    for &node_index in &order {
        if !visited.contains(&node_index) {
            visit(node_index, 0, &nodes, &mut visited, &mut rows);
        }
    }
    rows
}

/// 过滤层级行：保留匹配项及其所有祖先；不匹配则返回空。
pub fn filter_rows(rows: &[HierarchyRow], query: &str) -> Vec<HierarchyRow> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return rows.to_vec();
    }
    let mut keep = vec![false; rows.len()];
    let mut stack: Vec<usize> = Vec::new();
    for (row_index, row) in rows.iter().enumerate() {
        while stack.len() > row.depth {
            stack.pop();
        }
        let haystack = format!(
            "{} {} {}",
            row.label,
            row.id.as_deref().unwrap_or(""),
            row.kind.label_prefix()
        )
        .to_lowercase();
        if haystack.contains(&needle) {
            keep[row_index] = true;
            for &ancestor in &stack {
                keep[ancestor] = true;
            }
        }
        stack.push(row_index);
    }
    rows.iter()
        .enumerate()
        .filter(|(index, _)| keep[*index])
        .map(|(_, row)| row.clone())
        .collect()
}

// ---------------------------------------------------------------------------
// JSON 编辑操作
// ---------------------------------------------------------------------------

fn parse_root(text: &str) -> Result<Value, DocError> {
    let value = doc::parse_value(text)?;
    if !value.is_object() {
        return Err(DocError {
            message: "场景 JSON 的顶层必须是对象".to_string(),
            line: None,
        });
    }
    Ok(value)
}

fn all_ids(root: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    for (kind, key) in [
        (EntryKind::Model, "models"),
        (EntryKind::Object, "objects"),
        (EntryKind::Prefab, "prefab_instances"),
    ] {
        for value in entry_array(root, key) {
            if let Some(id) = entry_id(kind, value) {
                ids.push(id);
            }
        }
    }
    ids
}

fn unique_id(base: &str, existing: &[String]) -> String {
    let base = if base.trim().is_empty() { "item" } else { base.trim() };
    if !existing.iter().any(|id| id == base) {
        return base.to_string();
    }
    let mut suffix = 2;
    loop {
        let candidate = format!("{base}_{suffix}");
        if !existing.iter().any(|id| *id == candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn entries_mut<'a>(root: &'a mut Value, kind: EntryKind) -> Result<&'a mut Vec<Value>, DocError> {
    let object = root.as_object_mut().ok_or_else(|| DocError {
        message: "场景 JSON 的顶层必须是对象".to_string(),
        line: None,
    })?;
    let key = kind.array_key();
    let slot = object
        .entry(key.to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    slot.as_array_mut().ok_or_else(|| DocError {
        message: format!("`{key}` 必须是数组"),
        line: None,
    })
}

fn round2(v: f32) -> f64 {
    let r = (v as f64 * 100.0).round() / 100.0;
    if r == 0.0 { 0.0 } else { r }
}

/// 往 `objects` 追加一个程序化物体；返回新文本与新条目下标。
pub fn insert_object(
    text: &str,
    object_type: &str,
    parent: Option<&str>,
) -> Result<(String, usize), DocError> {
    let mut root = parse_root(text)?;
    let ids = all_ids(&root);
    let id = unique_id(object_type, &ids);
    let objects = entries_mut(&mut root, EntryKind::Object)?;
    let mut entry = Map::new();
    entry.insert("id".to_string(), Value::String(id));
    entry.insert("object_type".to_string(), Value::String(object_type.to_string()));
    entry.insert(
        "position".to_string(),
        Value::Array(vec![Value::from(0.0), Value::from(0.0), Value::from(0.0)]),
    );
    entry.insert(
        "scale".to_string(),
        Value::Array(vec![Value::from(1.0), Value::from(1.0), Value::from(1.0)]),
    );
    entry.insert(
        "color".to_string(),
        Value::Array(vec![Value::from(0.7), Value::from(0.7), Value::from(0.72)]),
    );
    if let Some(parent) = parent.map(str::trim).filter(|p| !p.is_empty()) {
        if ids.iter().any(|existing| existing == parent) {
            entry.insert("parent".to_string(), Value::String(parent.to_string()));
        }
    }
    objects.push(Value::Object(entry));
    let index = objects.len() - 1;
    Ok((doc::pretty(&root), index))
}

/// 复制一个条目到所在数组末尾；返回新文本、新条目下标与新 id。
pub fn duplicate_entry(
    text: &str,
    kind: EntryKind,
    index: usize,
) -> Result<(String, usize, String), DocError> {
    let mut root = parse_root(text)?;
    let existing_ids = all_ids(&root);
    let source = entry_array(&root, kind.array_key())
        .get(index)
        .cloned()
        .ok_or_else(|| DocError {
            message: format!("{} 下标 {index} 不存在", kind.label_prefix()),
            line: None,
        })?;
    let base = entry_id(kind, &source).unwrap_or_else(|| match kind {
        EntryKind::Object => str_field(&source, "object_type").unwrap_or("object").to_string(),
        EntryKind::Model => "model".to_string(),
        EntryKind::Prefab => "prefab".to_string(),
    });
    let new_id = unique_id(&format!("{base}_copy"), &existing_ids);
    let mut new_entry = source;
    let object = new_entry.as_object_mut().ok_or_else(|| DocError {
        message: "条目必须是 JSON 对象".to_string(),
        line: None,
    })?;
    object.insert("id".to_string(), Value::String(new_id.clone()));
    let array = entries_mut(&mut root, kind)?;
    array.push(new_entry);
    let new_index = array.len() - 1;
    Ok((doc::pretty(&root), new_index, new_id))
}

/// 删除一个条目，并清理指向它的 parent 引用。
pub fn delete_entry(text: &str, kind: EntryKind, index: usize) -> Result<String, DocError> {
    let mut root = parse_root(text)?;
    let removed_id = entry_array(&root, kind.array_key())
        .get(index)
        .and_then(|value| entry_id(kind, value));
    let array = entries_mut(&mut root, kind)?;
    if index >= array.len() {
        return Err(DocError {
            message: format!("{} 下标 {index} 不存在", kind.label_prefix()),
            line: None,
        });
    }
    array.remove(index);
    if let Some(removed_id) = removed_id {
        for other_kind in [EntryKind::Model, EntryKind::Object] {
            if let Some(object) = root.as_object_mut() {
                if let Some(entries) = object
                    .get_mut(other_kind.array_key())
                    .and_then(Value::as_array_mut)
                {
                    for entry in entries {
                        if let Some(map) = entry.as_object_mut() {
                            if map.get("parent").and_then(Value::as_str) == Some(removed_id.as_str()) {
                                map.remove("parent");
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(doc::pretty(&root))
}

/// 设置条目的父级（`None` = 根节点）。校验父级存在且不成环。
pub fn set_parent(
    text: &str,
    kind: EntryKind,
    index: usize,
    parent: Option<&str>,
) -> Result<String, DocError> {
    let mut root = parse_root(text)?;
    let child_id = entry_array(&root, kind.array_key())
        .get(index)
        .and_then(|value| entry_id(kind, value));
    let parent = parent.map(str::trim).filter(|p| !p.is_empty());

    if let Some(parent_id) = parent {
        if Some(parent_id) == child_id.as_deref() {
            return Err(DocError {
                message: "不能把节点设为自己的子节点".to_string(),
                line: None,
            });
        }
        // 父级必须存在（model/object 的 id 之一）
        let mut parent_exists = false;
        let mut parent_chain: HashMap<String, Option<String>> = HashMap::new();
        for k in [EntryKind::Model, EntryKind::Object] {
            for entry in entry_array(&root, k.array_key()) {
                if let Some(id) = entry_id(k, entry) {
                    if id == parent_id {
                        parent_exists = true;
                    }
                    parent_chain.insert(id, str_field(entry, "parent").map(str::to_string));
                }
            }
        }
        if !parent_exists {
            return Err(DocError {
                message: format!("父级 `{parent_id}` 不存在"),
                line: None,
            });
        }
        // 从 parent 向上走，遇到 child 则成环
        if let Some(child_id) = child_id.as_deref() {
            let mut cursor = Some(parent_id.to_string());
            let mut steps = 0usize;
            while let Some(current) = cursor {
                if current == child_id {
                    return Err(DocError {
                        message: "该父级会形成循环引用".to_string(),
                        line: None,
                    });
                }
                cursor = parent_chain.get(&current).cloned().flatten();
                steps += 1;
                if steps > parent_chain.len() + 1 {
                    break;
                }
            }
        }
    }

    let entries = entries_mut(&mut root, kind)?;
    let entry = entries.get_mut(index).and_then(Value::as_object_mut).ok_or_else(|| DocError {
        message: format!("{} 下标 {index} 不存在", kind.label_prefix()),
        line: None,
    })?;
    match parent {
        Some(parent_id) => {
            entry.insert("parent".to_string(), Value::String(parent_id.to_string()));
        }
        None => {
            entry.remove("parent");
        }
    }
    Ok(doc::pretty(&root))
}

/// 可作为 `parent` 的候选（`(id, 显示名)`）：排除自身与自身后代。
pub fn parent_candidates(
    root: &Value,
    kind: EntryKind,
    index: usize,
) -> Vec<(String, String)> {
    let self_id = entry_array(root, kind.array_key())
        .get(index)
        .and_then(|value| entry_id(kind, value));
    // 计算禁止选中集合：自身 id 及其全部后代 id
    let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut all: Vec<(String, String)> = Vec::new();
    for k in [EntryKind::Model, EntryKind::Object] {
        for entry in entry_array(root, k.array_key()) {
            let Some(id) = entry_id(k, entry) else {
                continue;
            };
            let label = entry_label(k, entry, 0);
            all.push((id.clone(), label));
            if let Some(parent) = str_field(entry, "parent") {
                children_map
                    .entry(parent.to_string())
                    .or_default()
                    .push(id);
            }
        }
    }
    let mut forbidden: HashSet<String> = HashSet::new();
    if let Some(self_id) = &self_id {
        let mut stack = vec![self_id.clone()];
        while let Some(current) = stack.pop() {
            if !forbidden.insert(current.clone()) {
                continue;
            }
            if let Some(children) = children_map.get(&current) {
                for child in children {
                    stack.push(child.clone());
                }
            }
        }
    }
    all.into_iter()
        .filter(|(id, _)| !forbidden.contains(id))
        .collect()
}

/// 给 `objects[index]` 生成一个补全后的场景文本（仅当它没有 id 时分配 id）。
pub fn ensure_entry_id(
    text: &str,
    kind: EntryKind,
    index: usize,
) -> Result<(String, String), DocError> {
    let mut root = parse_root(text)?;
    let ids = all_ids(&root);
    let existing = entry_array(&root, kind.array_key())
        .get(index)
        .cloned()
        .ok_or_else(|| DocError {
            message: format!("{} 下标 {index} 不存在", kind.label_prefix()),
            line: None,
        })?;
    if let Some(id) = entry_id(kind, &existing) {
        return Ok((text.to_string(), id));
    }
    let base = match kind {
        EntryKind::Object => str_field(&existing, "object_type").unwrap_or("object").to_string(),
        EntryKind::Model => "model".to_string(),
        EntryKind::Prefab => "prefab".to_string(),
    };
    let id = unique_id(&base, &ids);
    let entries = entries_mut(&mut root, kind)?;
    if let Some(map) = entries.get_mut(index).and_then(Value::as_object_mut) {
        map.insert("id".to_string(), Value::String(id.clone()));
    }
    Ok((doc::pretty(&root), id))
}

/// 取某个条目的 id（没有则 None）。
pub fn entry_id_at(root: &Value, kind: EntryKind, index: usize) -> Option<String> {
    entry_array(root, kind.array_key())
        .get(index)
        .and_then(|value| entry_id(kind, value))
}

/// 取某个条目的本地平移（用于选中标记）：物件读 `position`，模型/Prefab 读 `transform.translation`。
pub fn entry_translation(root: &Value, kind: EntryKind, index: usize) -> Option<[f32; 3]> {
    let value = entry_array(root, kind.array_key()).get(index)?;
    let array = match kind {
        EntryKind::Object => value.get("position").and_then(Value::as_array),
        EntryKind::Model | EntryKind::Prefab => value
            .get("transform")
            .and_then(|t| t.get("translation"))
            .and_then(Value::as_array),
    }?;
    if array.len() < 3 {
        return None;
    }
    Some([
        array[0].as_f64()? as f32,
        array[1].as_f64()? as f32,
        array[2].as_f64()? as f32,
    ])
}

// ---------------------------------------------------------------------------
// 变换（层级世界矩阵 / 本地平移换算）
// ---------------------------------------------------------------------------

/// 条目本地变换（旋转用欧拉角度数，与场景清单一致）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EntryTransform {
    pub translation: [f32; 3],
    pub rotation_deg: [f32; 3],
    pub scale: [f32; 3],
}

impl Default for EntryTransform {
    fn default() -> Self {
        Self {
            translation: [0.0; 3],
            rotation_deg: [0.0; 3],
            scale: [1.0; 3],
        }
    }
}

fn parse_vec3(value: Option<&Value>, default: [f32; 3]) -> Option<[f32; 3]> {
    match value {
        None => Some(default),
        Some(value) => {
            let array = value.as_array()?;
            if array.len() < 3 {
                return None;
            }
            Some([
                array[0].as_f64()? as f32,
                array[1].as_f64()? as f32,
                array[2].as_f64()? as f32,
            ])
        }
    }
}

/// 读取条目的本地变换（物件读 `position`/`rotation_euler`/`scale`；模型/Prefab 读 `transform.*`）。
pub fn entry_local_transform(
    root: &Value,
    kind: EntryKind,
    index: usize,
) -> Option<EntryTransform> {
    let value = entry_array(root, kind.array_key()).get(index)?;
    match kind {
        EntryKind::Object => Some(EntryTransform {
            translation: parse_vec3(value.get("position"), [0.0; 3])?,
            rotation_deg: parse_vec3(value.get("rotation_euler"), [0.0; 3])?,
            scale: parse_vec3(value.get("scale"), [1.0; 3])?,
        }),
        EntryKind::Model | EntryKind::Prefab => {
            let transform = value.get("transform");
            Some(EntryTransform {
                translation: parse_vec3(
                    transform.and_then(|t| t.get("translation")),
                    [0.0; 3],
                )?,
                rotation_deg: parse_vec3(
                    transform.and_then(|t| t.get("rotation")),
                    [0.0; 3],
                )?,
                scale: parse_vec3(transform.and_then(|t| t.get("scale")), [1.0; 3])?,
            })
        }
    }
}

/// 构造条目的本地矩阵（与 loader 的约定一致：T * R * S；对象旋转走 cgmath Euler）。
fn local_matrix(kind: EntryKind, tf: &EntryTransform) -> Matrix4<f32> {
    let translation = Matrix4::from_translation(Vector3::new(
        tf.translation[0],
        tf.translation[1],
        tf.translation[2],
    ));
    let rotation: Quaternion<f32> = match kind {
        EntryKind::Object => Euler::new(
            Rad(tf.rotation_deg[0].to_radians()),
            Rad(tf.rotation_deg[1].to_radians()),
            Rad(tf.rotation_deg[2].to_radians()),
        )
        .into(),
        EntryKind::Model | EntryKind::Prefab => {
            Quaternion::from_angle_y(Rad(tf.rotation_deg[1].to_radians()))
                * Quaternion::from_angle_x(Rad(tf.rotation_deg[0].to_radians()))
                * Quaternion::from_angle_z(Rad(tf.rotation_deg[2].to_radians()))
        }
    };
    let scale = Matrix4::from_nonuniform_scale(tf.scale[0], tf.scale[1], tf.scale[2]);
    translation * Matrix4::from(rotation) * scale
}

/// 按 id 找条目（models 优先于 objects）。
pub fn find_entry_by_id(root: &Value, id: &str) -> Option<(EntryKind, usize)> {
    for kind in [EntryKind::Model, EntryKind::Object] {
        for (index, value) in entry_array(root, kind.array_key()).iter().enumerate() {
            if entry_id(kind, value).as_deref() == Some(id) {
                return Some((kind, index));
            }
        }
    }
    None
}

fn world_matrix_inner(
    root: &Value,
    kind: EntryKind,
    index: usize,
    depth: usize,
    visited: &mut HashSet<(EntryKind, usize)>,
) -> Option<Matrix4<f32>> {
    if depth > 64 || !visited.insert((kind, index)) {
        return None;
    }
    let tf = entry_local_transform(root, kind, index)?;
    let local = local_matrix(kind, &tf);
    let parent = entry_array(root, kind.array_key())
        .get(index)
        .and_then(|value| str_field(value, "parent"))
        .and_then(|parent_id| find_entry_by_id(root, parent_id));
    match parent {
        Some((parent_kind, parent_index)) if (parent_kind, parent_index) != (kind, index) => {
            match world_matrix_inner(root, parent_kind, parent_index, depth + 1, visited) {
                Some(parent_world) => Some(parent_world * local),
                None => Some(local),
            }
        }
        _ => Some(local),
    }
}

/// 条目在世界空间的变换矩阵（沿 parent 链累乘；成环/缺失父级时退化为本地矩阵）。
pub fn world_matrix(root: &Value, kind: EntryKind, index: usize) -> Option<Matrix4<f32>> {
    let mut visited = HashSet::new();
    world_matrix_inner(root, kind, index, 0, &mut visited)
}

/// 条目原点的世界坐标。
pub fn entry_world_translation(root: &Value, kind: EntryKind, index: usize) -> Option<[f32; 3]> {
    let matrix = world_matrix(root, kind, index)?;
    let position = matrix.transform_point(Point3::new(0.0, 0.0, 0.0));
    Some([position.x, position.y, position.z])
}

/// 把世界坐标换算成条目的本地平移（考虑父级世界变换；根节点原样返回）。
pub fn local_translation_for_world(
    root: &Value,
    kind: EntryKind,
    index: usize,
    world: [f32; 3],
) -> Option<[f32; 3]> {
    let parent_id = entry_array(root, kind.array_key())
        .get(index)
        .and_then(|value| str_field(value, "parent"));
    let point = Point3::new(world[0], world[1], world[2]);
    let local_point = match parent_id.and_then(|id| find_entry_by_id(root, id)) {
        Some((parent_kind, parent_index)) => {
            let parent_matrix = world_matrix(root, parent_kind, parent_index)?;
            let inverse = parent_matrix.invert()?;
            inverse.transform_point(point)
        }
        None => point,
    };
    Some([local_point.x, local_point.y, local_point.z])
}

fn round4(value: f32) -> f64 {
    let rounded = (value as f64 * 10_000.0).round() / 10_000.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn vec3_value(values: [f32; 3]) -> Value {
    Value::Array(values.iter().map(|v| Value::from(round4(*v))).collect())
}

/// 写回条目的本地变换（规范化 pretty 文本）。
pub fn set_local_transform(
    text: &str,
    kind: EntryKind,
    index: usize,
    transform: &EntryTransform,
) -> Result<String, DocError> {
    let mut root = parse_root(text)?;
    let entries = entries_mut(&mut root, kind)?;
    let map = entries
        .get_mut(index)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| DocError {
            message: format!("{} 下标 {index} 不存在", kind.label_prefix()),
            line: None,
        })?;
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
    Ok(doc::pretty(&root))
}

/// 通用条目编辑：解析 → 对目标条目的 JSON 对象执行 `edit` → pretty 写回。
pub fn edit_entry(
    text: &str,
    kind: EntryKind,
    index: usize,
    edit: impl FnOnce(&mut Map<String, Value>),
) -> Result<String, DocError> {
    let mut root = parse_root(text)?;
    let entries = entries_mut(&mut root, kind)?;
    let map = entries
        .get_mut(index)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| DocError {
            message: format!("{} 下标 {index} 不存在", kind.label_prefix()),
            line: None,
        })?;
    edit(map);
    Ok(doc::pretty(&root))
}

/// 通用文档编辑：解析 → 对顶层对象执行 `edit` → pretty 写回。
pub fn edit_document(
    text: &str,
    edit: impl FnOnce(&mut Map<String, Value>),
) -> Result<String, DocError> {
    let mut root = parse_root(text)?;
    let map = root.as_object_mut().ok_or_else(|| DocError {
        message: "场景 JSON 的顶层必须是对象".to_string(),
        line: None,
    })?;
    edit(map);
    Ok(doc::pretty(&root))
}

/// 读取条目的 JSON 对象引用（只读）。
pub fn entry_value(root: &Value, kind: EntryKind, index: usize) -> Option<&Value> {
    entry_array(root, kind.array_key()).get(index)
}

/// 详情摘要（给状态栏/测试用）：条目的 `parent` 原样返回 None / Some。
pub fn parent_of(root: &Value, kind: EntryKind, index: usize) -> Option<String> {
    entry_array(root, kind.array_key())
        .get(index)
        .and_then(|value| str_field(value, "parent"))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        serde_json::json!({
            "version": "1.0", "name": "h",
            "models": [
                { "id": "car", "path": "car.gltf" },
                { "id": "wheel", "path": "wheel.gltf", "parent": "car" },
                { "id": "nut", "path": "nut.gltf", "parent": "wheel" }
            ],
            "objects": [
                { "id": "box", "object_type": "cube", "position": [0,0,0] },
                { "object_type": "sphere", "position": [1,0,0], "parent": "car" }
            ],
            "prefab_instances": [ { "id": "door", "prefab_uuid": "u-1" } ]
        })
    }

    #[test]
    fn build_rows_orders_children_after_parent_with_depth() {
        let rows = build_rows(&sample());
        let labels: Vec<(usize, &str)> = rows
            .iter()
            .map(|row| (row.depth, row.label.split_whitespace().nth(1).unwrap_or("")))
            .collect();
        // car(depth0) → wheel(1) → nut(2)；box(0)；sphere 挂在 car 下(1)；door(0)
        assert_eq!(
            labels,
            vec![
                (0, "car"),
                (1, "wheel"),
                (2, "nut"),
                (1, "#1"),
                (0, "box"),
                (0, "door"),
            ]
        );
        assert!(rows[0].has_children);
        assert!(!rows[2].has_children);
    }

    #[test]
    fn filter_rows_keeps_ancestors_of_matches() {
        let rows = build_rows(&sample());
        let filtered = filter_rows(&rows, "nut");
        let names: Vec<&str> = filtered
            .iter()
            .map(|row| row.label.split_whitespace().nth(1).unwrap_or(""))
            .collect();
        assert_eq!(names, vec!["car", "wheel", "nut"]);
    }

    #[test]
    fn insert_object_appends_unique_id_with_optional_parent() {
        let text = doc::pretty(&sample());
        let (text2, index) = insert_object(&text, "cube", Some("car")).unwrap();
        let value: Value = serde_json::from_str(&text2).unwrap();
        let objects = value["objects"].as_array().unwrap();
        assert_eq!(index, 2);
        assert_eq!(objects[2]["id"], "cube");
        assert_eq!(objects[2]["object_type"], "cube");
        assert_eq!(objects[2]["parent"], "car");
        // 再插一个 cube → cube_2
        let (text3, index3) = insert_object(&text2, "cube", None).unwrap();
        assert_eq!(index3, 3);
        let value3: Value = serde_json::from_str(&text3).unwrap();
        assert_eq!(value3["objects"][3]["id"], "cube_2");
        assert!(value3["objects"][3].get("parent").is_none());
    }

    #[test]
    fn duplicate_entry_gets_unique_id_and_delete_cleans_parent_refs() {
        let text = doc::pretty(&sample());
        let (dup, index, new_id) = duplicate_entry(&text, EntryKind::Model, 0).unwrap();
        let value: Value = serde_json::from_str(&dup).unwrap();
        assert_eq!(index, 3);
        assert_eq!(new_id, "car_copy");
        assert_eq!(value["models"][3]["id"], "car_copy");

        // 删除 car → wheel 的 parent 被清空（成为根）
        let deleted = delete_entry(&text, EntryKind::Model, 0).unwrap();
        let value: Value = serde_json::from_str(&deleted).unwrap();
        assert_eq!(value["models"].as_array().unwrap().len(), 2);
        assert!(value["models"][0].get("parent").is_none());
        // nut 的 parent 仍指向 wheel（存在）
        assert_eq!(value["models"][1]["parent"], "wheel");
    }

    #[test]
    fn set_parent_validates_existence_and_cycles() {
        let text = doc::pretty(&sample());
        let ok = set_parent(&text, EntryKind::Model, 0, Some("box")).unwrap();
        let value: Value = serde_json::from_str(&ok).unwrap();
        assert_eq!(value["models"][0]["parent"], "box");
        assert!(parent_of(&value, EntryKind::Model, 0).as_deref() == Some("box"));

        // 自引用 / 成环（car -> wheel 会成环，因为 wheel 已经是 car 的子）
        assert!(set_parent(&text, EntryKind::Model, 0, Some("car")).is_err());
        assert!(set_parent(&text, EntryKind::Model, 0, Some("wheel")).is_err());
        // 父级不存在
        assert!(set_parent(&text, EntryKind::Model, 0, Some("nope")).is_err());
        // 清除父级
        let cleared = set_parent(&text, EntryKind::Model, 1, None).unwrap();
        let value: Value = serde_json::from_str(&cleared).unwrap();
        assert!(value["models"][1].get("parent").is_none());
    }

    #[test]
    fn parent_candidates_exclude_self_and_descendants() {
        let root = sample();
        let candidates = parent_candidates(&root, EntryKind::Model, 0);
        let ids: Vec<&str> = candidates.iter().map(|(id, _)| id.as_str()).collect();
        // car 的后代 wheel/nut 以及自身都被排除；box 可选（Prefab 不参与 parent）
        assert!(!ids.contains(&"car"));
        assert!(!ids.contains(&"wheel"));
        assert!(!ids.contains(&"nut"));
        assert!(ids.contains(&"box"));
    }

    #[test]
    fn ensure_entry_id_assigns_for_legacy_object() {
        let text = r#"{ "version": "1.0", "name": "t", "objects": [ { "object_type": "sphere" } ] }"#;
        let (text2, id) = ensure_entry_id(text, EntryKind::Object, 0).unwrap();
        assert_eq!(id, "sphere");
        let value: Value = serde_json::from_str(&text2).unwrap();
        assert_eq!(value["objects"][0]["id"], "sphere");
        let (text3, id3) = ensure_entry_id(&text2, EntryKind::Object, 0).unwrap();
        assert_eq!(id3, "sphere");
        assert_eq!(text3, text2);
    }

    #[test]
    fn cyclic_input_does_not_hang_or_drop_rows() {
        let root = serde_json::json!({
            "models": [
                { "id": "a", "path": "a.gltf", "parent": "b" },
                { "id": "b", "path": "b.gltf", "parent": "a" }
            ]
        });
        let rows = build_rows(&root);
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn world_matrix_composes_parent_translation_and_local_transform_roundtrip() {
        let root = sample();
        let car = world_matrix(&root, EntryKind::Model, 0).unwrap();
        let car_pos = car.transform_point(Point3::new(0.0, 0.0, 0.0));
        assert!((car_pos.x).abs() < 1e-6);

        let mut text = doc::pretty(&root);
        let tf = EntryTransform {
            translation: [2.0, 0.0, 0.0],
            rotation_deg: [0.0, 90.0, 0.0],
            scale: [1.0, 1.0, 1.0],
        };
        text = set_local_transform(&text, EntryKind::Model, 0, &tf).unwrap();
        let updated: Value = serde_json::from_str(&text).unwrap();
        let car_world = world_matrix(&updated, EntryKind::Model, 0).unwrap();
        let car_pos = car_world.transform_point(Point3::new(0.0, 0.0, 0.0));
        assert!((car_pos.x - 2.0).abs() < 1e-3);
        let read_back = entry_local_transform(&updated, EntryKind::Model, 0).unwrap();
        assert!((read_back.translation[0] - 2.0).abs() < 1e-4);
        assert!((read_back.rotation_deg[1] - 90.0).abs() < 1e-4);

        let child = EntryTransform {
            translation: [0.0, 1.0, 0.0],
            ..EntryTransform::default()
        };
        let text = set_local_transform(&text, EntryKind::Model, 1, &child).unwrap();
        let updated: Value = serde_json::from_str(&text).unwrap();
        let wheel_world = entry_world_translation(&updated, EntryKind::Model, 1).unwrap();
        assert!((wheel_world[0] - 2.0).abs() < 1e-3, "world={wheel_world:?}");
        let back = local_translation_for_world(&updated, EntryKind::Model, 1, wheel_world).unwrap();
        assert!(
            (back[0]).abs() < 1e-3 && (back[1] - 1.0).abs() < 1e-3 && back[2].abs() < 1e-3,
            "back={back:?}"
        );
    }

    #[test]
    fn edit_entry_and_document_patch_json() {
        let text = doc::pretty(&sample());
        let edited = edit_entry(&text, EntryKind::Object, 0, |map| {
            map.insert("tag".to_string(), Value::String("hero".to_string()));
        })
        .unwrap();
        let value: Value = serde_json::from_str(&edited).unwrap();
        assert_eq!(value["objects"][0]["tag"], "hero");
        let edited = edit_document(&edited, |root| {
            root.insert("name".to_string(), Value::String("renamed".to_string()));
        })
        .unwrap();
        let value: Value = serde_json::from_str(&edited).unwrap();
        assert_eq!(value["name"], "renamed");
    }
}