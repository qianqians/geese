//! Prefab 清单的纯 JSON 编辑逻辑：节点树、增删/改父级、节点字段、嵌套覆写与校验。
//!
//! `.prefab.json` 是唯一真源；所有修改都是「解析 Value → 改字段 → 2 空格 pretty」，
//! 不依赖 egui/wgpu，便于单测。

use std::path::{Path, PathBuf};

use scene::manifest::TransformDef;
use scene::prefab_manifest::PrefabOverrides;
use serde_json::{Map, Value};

/// 节点树的一行（带深度与父级下标）。
#[derive(Clone, Debug, PartialEq)]
pub struct NodeRow {
    pub index: usize,
    pub depth: usize,
    pub parent: Option<usize>,
    pub name: String,
    pub kind: String,
    pub is_root: bool,
}

/// 新建节点的类型。
#[derive(Clone, Debug, PartialEq)]
pub enum NewNodeKind {
    Group,
    Procedural(String),
    ModelRef,
    NestedPrefab,
}

/// 对单个节点的编辑动作。
#[derive(Clone, Debug, PartialEq)]
pub enum NodeEdit {
    Name(String),
    Parent(Option<usize>),
    Transform(TransformDef),
    ClearGeometry,
    Procedural {
        object_type: String,
        color: [f32; 3],
        dimensions: [f32; 3],
    },
    ModelRef {
        model_uuid: String,
        mesh_name: Option<String>,
    },
    PrefabRef(Option<String>),
    Overrides(Option<PrefabOverrides>),
}

fn parse_root(text: &str) -> Result<Value, String> {
    serde_json::from_str::<Value>(text).map_err(|e| format!("JSON 解析失败：{e}"))
}

fn pretty(root: &Value) -> String {
    let mut text = serde_json::to_string_pretty(root).unwrap_or_else(|_| "{}".to_string());
    text.push('\n');
    text
}

fn round4(value: f32) -> f64 {
    let rounded = (value as f64 * 10_000.0).round() / 10_000.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn vec3_json(values: [f32; 3]) -> Value {
    Value::Array(values.iter().map(|v| Value::from(round4(*v))).collect())
}

fn transform_json(tf: &TransformDef) -> Value {
    serde_json::json!({
        "translation": vec3_json(tf.translation),
        "rotation": vec3_json(tf.rotation),
        "scale": vec3_json(tf.scale),
    })
}

fn nodes_mut(root: &mut Value) -> Result<&mut Vec<Value>, String> {
    root.get_mut("nodes")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "缺少 `nodes` 数组".to_string())
}

fn node_name(node: &Value) -> String {
    node.get("name")
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_string()
}

fn node_kind(node: &Value) -> String {
    if let Some(mesh) = node.get("mesh") {
        match mesh.get("type").and_then(Value::as_str) {
            Some("model_ref") => {
                let uuid = mesh.get("model_uuid").and_then(Value::as_str).unwrap_or("");
                format!("模型 {uuid}")
            }
            Some("procedural") => mesh
                .get("object_type")
                .and_then(Value::as_str)
                .unwrap_or("procedural")
                .to_string(),
            _ => "网格".to_string(),
        }
    } else if let Some(prefab_ref) = node.get("prefab_ref").and_then(Value::as_str) {
        format!("嵌套 {prefab_ref}")
    } else {
        "组".to_string()
    }
}

fn default_node(name: &str, kind: NewNodeKind) -> Value {
    let mut node = serde_json::json!({
        "name": name,
        "transform": transform_json(&TransformDef::default()),
        "children": [],
    });
    match kind {
        NewNodeKind::Group => {}
        NewNodeKind::Procedural(object_type) => {
            node["mesh"] = serde_json::json!({
                "type": "procedural",
                "object_type": object_type,
                "color": [0.6, 0.6, 0.65],
                "dimensions": [1.0, 1.0, 1.0],
            });
        }
        NewNodeKind::ModelRef => {
            node["mesh"] = serde_json::json!({
                "type": "model_ref",
                "model_uuid": "",
            });
        }
        NewNodeKind::NestedPrefab => {
            node["prefab_ref"] = Value::String(String::new());
        }
    }
    node
}

/// 扫描 `<workdir>/assets/prefabs` 下的 `.prefab.json`（递归深度上限 4，跳过隐藏目录）。
pub fn scan_prefabs(workdir: &Path) -> Vec<PathBuf> {
    let root = workdir.join("assets/prefabs");
    let mut found = Vec::new();
    walk(&root, 0, &mut found);
    found.sort();
    found
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk(&entry.path(), depth + 1, out);
        } else if name.ends_with(".prefab.json") {
            out.push(entry.path());
        }
    }
}

/// 新 Prefab 模板：一个根方块节点。
pub fn new_prefab_text(name: &str) -> String {
    let root = serde_json::json!({
        "version": "1.0",
        "name": name,
        "nodes": [default_node("Root", NewNodeKind::Procedural("cube".to_string()))],
        "root_nodes": [0],
    });
    pretty(&root)
}

/// 校验并规范化为 2 空格 pretty + 末尾换行；语法错误返回 Err。
pub fn normalize(text: &str) -> Result<String, String> {
    Ok(pretty(&parse_root(text)?))
}

/// 节点树（根在前，子紧随；环/越界引用安全跳过并在后面补漏）。
pub fn tree_rows(text: &str) -> Result<Vec<NodeRow>, String> {
    let root = parse_root(text)?;
    let nodes = root
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let roots: Vec<usize> = root
        .get("root_nodes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_u64().map(|n| n as usize))
                .collect()
        })
        .unwrap_or_default();
    let mut rows = Vec::new();
    let mut visited = vec![false; nodes.len()];
    for &root_idx in &roots {
        collect(&nodes, root_idx, 0, None, true, &mut visited, &mut rows);
    }
    // 未出现在 root_nodes/子树里的孤儿节点也补出来（显示为根，方便修复清单）
    for idx in 0..nodes.len() {
        if !visited[idx] {
            collect(&nodes, idx, 0, None, false, &mut visited, &mut rows);
        }
    }
    Ok(rows)
}

fn collect(
    nodes: &[Value],
    index: usize,
    depth: usize,
    parent: Option<usize>,
    is_root: bool,
    visited: &mut [bool],
    rows: &mut Vec<NodeRow>,
) {
    if index >= nodes.len() || depth > 64 || visited[index] {
        return;
    }
    visited[index] = true;
    let node = &nodes[index];
    rows.push(NodeRow {
        index,
        depth,
        parent,
        name: node_name(node),
        kind: node_kind(node),
        is_root,
    });
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            if let Some(child_idx) = child.as_u64().map(|n| n as usize) {
                collect(nodes, child_idx, depth + 1, Some(index), false, visited, rows);
            }
        }
    }
}

fn unique_node_name(nodes: &[Value], base: &str) -> String {
    let names: Vec<&str> = nodes
        .iter()
        .filter_map(|node| node.get("name").and_then(Value::as_str))
        .collect();
    if !names.contains(&base) {
        return base.to_string();
    }
    for suffix in 2.. {
        let candidate = format!("{base}_{suffix}");
        if !names.iter().any(|name| *name == candidate) {
            return candidate;
        }
    }
    base.to_string()
}

/// 追加节点；`parent=None` 作为根节点。返回 `(新文本, 新节点下标)`。
pub fn add_node(
    text: &str,
    kind: NewNodeKind,
    parent: Option<usize>,
) -> Result<(String, usize), String> {
    let mut root = parse_root(text)?;
    if !root.get("nodes").is_some_and(Value::is_array) {
        root.as_object_mut()
            .ok_or_else(|| "Prefab 根必须是对象".to_string())?
            .insert("nodes".into(), Value::Array(Vec::new()));
    }
    if !root.get("root_nodes").is_some_and(Value::is_array) {
        root.as_object_mut()
            .ok_or_else(|| "Prefab 根必须是对象".to_string())?
            .insert("root_nodes".into(), Value::Array(Vec::new()));
    }
    let base_name = match &kind {
        NewNodeKind::Group => "Group",
        NewNodeKind::Procedural(object_type) => object_type.as_str(),
        NewNodeKind::ModelRef => "Model",
        NewNodeKind::NestedPrefab => "Prefab",
    };
    let unique = {
        let nodes = root.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
        let owned = unique_node_name(&nodes, base_name);
        owned
    };
    let new_index = root
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if let Some(parent_idx) = parent {
        if parent_idx >= new_index {
            return Err(format!("父节点下标 {parent_idx} 不存在"));
        }
    }
    let node = default_node(&unique, kind);
    nodes_mut(&mut root)?.push(node);
    if let Some(parent_idx) = parent {
        let nodes = nodes_mut(&mut root)?;
        let parent_children = nodes[parent_idx]
            .as_object_mut()
            .ok_or_else(|| format!("父节点 {parent_idx} 不是对象"))?
            .entry("children".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        parent_children
            .as_array_mut()
            .ok_or_else(|| format!("父节点 {parent_idx} 的 children 不是数组"))?
            .push(Value::from(new_index));
    } else if let Some(roots) = root.get_mut("root_nodes").and_then(Value::as_array_mut) {
        roots.push(Value::from(new_index));
    }
    Ok((pretty(&root), new_index))
}

fn remap_index(index: usize, removed: usize) -> usize {
    if index > removed { index - 1 } else { index }
}

/// 删除节点：子节点提升到其父级（或根），所有引用下标同步重排。
pub fn delete_node(text: &str, index: usize) -> Result<String, String> {
    let mut root = parse_root(text)?;
    let nodes_len = root
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if index >= nodes_len {
        return Err(format!("节点下标 {index} 不存在"));
    }
    let removed = {
        let nodes = nodes_mut(&mut root)?;
        nodes.remove(index)
    };
    let promoted: Vec<usize> = removed
        .get("children")
        .and_then(Value::as_array)
        .map(|children| {
            children
                .iter()
                .filter_map(|child| child.as_u64().map(|n| n as usize))
                .filter(|child| *child < nodes_len && *child != index)
                .map(|child| remap_index(child, index))
                .collect()
        })
        .unwrap_or_default();
    let parent_after = {
        let nodes = root.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
        nodes.iter().position(|node| {
            node.get("children")
                .and_then(Value::as_array)
                .map(|children| children.iter().any(|c| c.as_u64() == Some(index as u64)))
                .unwrap_or(false)
        })
    };
    let parent_after = parent_after.map(|parent| remap_index(parent, index));
    {
        let nodes = nodes_mut(&mut root)?;
        for node in nodes.iter_mut() {
            let Some(map) = node.as_object_mut() else { continue };
            let Some(children) = map.get_mut("children").and_then(Value::as_array_mut) else {
                continue;
            };
            children.retain(|child| child.as_u64() != Some(index as u64));
            for child in children.iter_mut() {
                if let Some(old) = child.as_u64().map(|n| n as usize) {
                    if old > index {
                        *child = Value::from(old - 1);
                    }
                }
            }
        }
    }
    if let Some(roots) = root.get_mut("root_nodes").and_then(Value::as_array_mut) {
        roots.retain(|root_idx| root_idx.as_u64() != Some(index as u64));
        for root_idx in roots.iter_mut() {
            if let Some(old) = root_idx.as_u64().map(|n| n as usize) {
                if old > index {
                    *root_idx = Value::from(old - 1);
                }
            }
        }
    }
    // 提升被删节点的子节点
    if let Some(parent) = parent_after {
        if let Some(parent_node) = nodes_mut(&mut root)?.get_mut(parent) {
            let children = parent_node
                .as_object_mut()
                .and_then(|map| map.get_mut("children"))
                .and_then(Value::as_array_mut);
            if let Some(children) = children {
                for child in promoted {
                    let value = Value::from(child);
                    if !children.contains(&value) {
                        children.push(value);
                    }
                }
            }
        }
    } else if let Some(roots) = root.get_mut("root_nodes").and_then(Value::as_array_mut) {
        for child in promoted {
            let value = Value::from(child);
            if !roots.contains(&value) {
                roots.push(value);
            }
        }
    }
    Ok(pretty(&root))
}

fn is_descendant(nodes: &[Value], candidate_parent: usize, node: usize) -> bool {
    let mut stack = vec![candidate_parent];
    let mut visited = vec![false; nodes.len()];
    while let Some(current) = stack.pop() {
        if current == node {
            return true;
        }
        if current >= nodes.len() || visited[current] {
            continue;
        }
        visited[current] = true;
        if let Some(children) = nodes[current].get("children").and_then(Value::as_array) {
            for child in children {
                if let Some(idx) = child.as_u64().map(|n| n as usize) {
                    stack.push(idx);
                }
            }
        }
    }
    false
}

/// 修改父级（`None` = 根）；校验下标、自引用与成环。
pub fn set_parent(text: &str, index: usize, parent: Option<usize>) -> Result<String, String> {
    let mut root = parse_root(text)?;
    let nodes_len = root
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if index >= nodes_len {
        return Err(format!("节点下标 {index} 不存在"));
    }
    if let Some(parent_idx) = parent {
        if parent_idx >= nodes_len {
            return Err(format!("父节点下标 {parent_idx} 不存在"));
        }
        if parent_idx == index {
            return Err("节点不能以自己为父级".to_string());
        }
        let nodes = root.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
        if is_descendant(&nodes, index, parent_idx) {
            return Err("父级不能是当前节点的后代（会成环）".to_string());
        }
    }
    {
        let nodes = nodes_mut(&mut root)?;
        for node in nodes.iter_mut() {
            if let Some(children) = node
                .as_object_mut()
                .and_then(|map| map.get_mut("children"))
                .and_then(Value::as_array_mut)
            {
                children.retain(|child| child.as_u64() != Some(index as u64));
            }
        }
    }
    if let Some(roots) = root.get_mut("root_nodes").and_then(Value::as_array_mut) {
        roots.retain(|child| child.as_u64() != Some(index as u64));
    }
    match parent {
        Some(parent_idx) => {
            let nodes = nodes_mut(&mut root)?;
            let parent_map = nodes[parent_idx]
                .as_object_mut()
                .ok_or_else(|| format!("父节点 {parent_idx} 不是对象"))?;
            let children = parent_map
                .entry("children".to_string())
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| format!("父节点 {parent_idx} 的 children 不是数组"))?;
            let value = Value::from(index);
            if !children.contains(&value) {
                children.push(value);
            }
        }
        None => {
            if !root.get("root_nodes").is_some_and(Value::is_array) {
                root.as_object_mut()
                    .ok_or_else(|| "Prefab 根必须是对象".to_string())?
                    .insert("root_nodes".into(), Value::Array(Vec::new()));
            }
            if let Some(roots) = root.get_mut("root_nodes").and_then(Value::as_array_mut) {
                let value = Value::from(index);
                if !roots.contains(&value) {
                    roots.push(value);
                }
            }
        }
    }
    Ok(pretty(&root))
}

/// 应用单节点编辑动作（所有修改都写回 JSON 文本）。
pub fn apply_node_edit(text: &str, index: usize, edit: NodeEdit) -> Result<String, String> {
    if let NodeEdit::Parent(parent) = &edit {
        return set_parent(text, index, *parent);
    }
    let mut root = parse_root(text)?;
    let nodes_len = root
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if index >= nodes_len {
        return Err(format!("节点下标 {index} 不存在"));
    }
    let node = nodes_mut(&mut root)?
        .get_mut(index)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("节点 {index} 不是对象"))?;
    match edit {
        NodeEdit::Parent(_) => unreachable!(),
        NodeEdit::Name(name) => {
            let name = name.trim();
            if name.is_empty() {
                return Err("节点 name 不能为空".to_string());
            }
            node.insert("name".into(), Value::String(name.to_string()));
        }
        NodeEdit::Transform(transform) => {
            node.insert("transform".into(), transform_json(&transform));
        }
        NodeEdit::ClearGeometry => {
            node.remove("mesh");
            node.remove("prefab_ref");
        }
        NodeEdit::Procedural {
            object_type,
            color,
            dimensions,
        } => {
            if object_type.trim().is_empty() {
                return Err("程序化类型不能为空".to_string());
            }
            node.insert(
                "mesh".into(),
                serde_json::json!({
                    "type": "procedural",
                    "object_type": object_type,
                    "color": vec3_json(color),
                    "dimensions": vec3_json(dimensions),
                }),
            );
            node.remove("prefab_ref");
        }
        NodeEdit::ModelRef {
            model_uuid,
            mesh_name,
        } => {
            let mut mesh = Map::new();
            mesh.insert("type".into(), Value::String("model_ref".into()));
            mesh.insert("model_uuid".into(), Value::String(model_uuid));
            if let Some(mesh_name) = mesh_name.filter(|name| !name.trim().is_empty()) {
                mesh.insert("mesh_name".into(), Value::String(mesh_name));
            }
            node.insert("mesh".into(), Value::Object(mesh));
            node.remove("prefab_ref");
        }
        NodeEdit::PrefabRef(uuid) => match uuid {
            Some(uuid) => {
                node.insert("prefab_ref".into(), Value::String(uuid));
                node.remove("mesh");
            }
            None => {
                node.remove("prefab_ref");
            }
        },
        NodeEdit::Overrides(overrides) => match overrides {
            Some(overrides) => {
                let mut map = Map::new();
                if let Some(translation) = overrides.translation {
                    map.insert("translation".into(), vec3_json(translation));
                }
                if let Some(rotation) = overrides.rotation {
                    map.insert("rotation".into(), vec3_json(rotation));
                }
                if let Some(scale) = overrides.scale {
                    map.insert("scale".into(), vec3_json(scale));
                }
                if map.is_empty() {
                    node.remove("overrides");
                } else {
                    node.insert("overrides".into(), Value::Object(map));
                }
            }
            None => {
                node.remove("overrides");
            }
        },
    }
    Ok(pretty(&root))
}

/// 读取节点 TransformDef（缺省字段用默认值）。
pub fn node_transform(node: &Value) -> TransformDef {
    let mut tf = TransformDef::default();
    let Some(transform) = node.get("transform") else {
        return tf;
    };
    let read_vec3 = |key: &str, target: &mut [f32; 3]| {
        if let Some(items) = transform.get(key).and_then(Value::as_array) {
            if items.len() >= 3 {
                for i in 0..3 {
                    if let Some(v) = items[i].as_f64() {
                        target[i] = v as f32;
                    }
                }
            }
        }
    };
    read_vec3("translation", &mut tf.translation);
    read_vec3("rotation", &mut tf.rotation);
    read_vec3("scale", &mut tf.scale);
    tf
}

/// 语义校验：结构/下标/互斥/环/字段类型；空 Vec 表示通过。
pub fn validate_prefab(text: &str) -> Result<Vec<String>, String> {
    let root = parse_root(text)?;
    let mut issues = Vec::new();
    let Some(obj) = root.as_object() else {
        return Ok(vec!["Prefab 根必须是 JSON 对象".to_string()]);
    };
    if !obj
        .get("version")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        issues.push("缺少非空字符串字段 `version`".to_string());
    }
    if !obj
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        issues.push("缺少非空字符串字段 `name`".to_string());
    }
    let nodes = obj.get("nodes").and_then(Value::as_array);
    let Some(nodes) = nodes else {
        issues.push("`nodes` 必须是数组".to_string());
        return Ok(issues);
    };
    let root_nodes = obj
        .get("root_nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut seen_roots = std::collections::HashSet::new();
    for root_idx in &root_nodes {
        match root_idx.as_u64().map(|n| n as usize) {
            Some(index) if index < nodes.len() => {
                if !seen_roots.insert(index) {
                    issues.push(format!("root_nodes 中下标 {index} 重复"));
                }
            }
            Some(index) => issues.push(format!("root_nodes 下标 {index} 越界")),
            None => issues.push("root_nodes 只能包含非负整数".to_string()),
        }
    }
    for (index, node) in nodes.iter().enumerate() {
        let Some(map) = node.as_object() else {
            issues.push(format!("nodes[{index}] 必须是对象"));
            continue;
        };
        let name = map.get("name").and_then(Value::as_str).unwrap_or("");
        if name.trim().is_empty() {
            issues.push(format!("nodes[{index}].name 不能为空"));
        }
        let children = map.get("children").and_then(Value::as_array).cloned().unwrap_or_default();
        for child in &children {
            match child.as_u64().map(|n| n as usize) {
                Some(child_idx) if child_idx < nodes.len() => {
                    if child_idx == index {
                        issues.push(format!("nodes[{index}] 的 children 不能指向自己"));
                    }
                }
                Some(child_idx) => issues.push(format!("nodes[{index}].children 下标 {child_idx} 越界")),
                None => issues.push(format!("nodes[{index}].children 只能包含非负整数")),
            }
        }
        let has_mesh = map.get("mesh").is_some();
        let has_prefab = map.get("prefab_ref").is_some();
        if has_mesh && has_prefab {
            issues.push(format!("nodes[{index}] 的 `mesh` 与 `prefab_ref` 互斥"));
        }
        if let Some(mesh) = map.get("mesh") {
            let Some(mesh_obj) = mesh.as_object() else {
                issues.push(format!("nodes[{index}].mesh 必须是对象"));
                continue;
            };
            match mesh_obj.get("type").and_then(Value::as_str) {
                Some("model_ref") => {
                    let uuid = mesh_obj.get("model_uuid").and_then(Value::as_str).unwrap_or("");
                    if uuid.trim().is_empty() {
                        issues.push(format!("nodes[{index}].mesh.model_uuid 不能为空"));
                    }
                }
                Some("procedural") => {
                    let object_type = mesh_obj.get("object_type").and_then(Value::as_str).unwrap_or("");
                    if !matches!(object_type, "plane" | "cube" | "sphere" | "cylinder") {
                        issues.push(format!(
                            "nodes[{index}].mesh.object_type 无效：{object_type:?}（plane/cube/sphere/cylinder）"
                        ));
                    }
                    for key in ["color", "dimensions"] {
                        if let Some(value) = mesh_obj.get(key) {
                            if !vec3_valid(value) {
                                issues.push(format!("nodes[{index}].mesh.{key} 必须是长度 3 的数值数组"));
                            }
                        }
                    }
                }
                Some(other) => issues.push(format!("nodes[{index}].mesh.type 未知：{other}")),
                None => issues.push(format!("nodes[{index}].mesh 缺少 type")),
            }
        }
        if let Some(prefab_ref) = map.get("prefab_ref") {
            if !prefab_ref.as_str().is_some_and(|s| !s.trim().is_empty()) {
                issues.push(format!("nodes[{index}].prefab_ref 必须是非空字符串"));
            }
        }
        if let Some(transform) = map.get("transform") {
            let Some(tf) = transform.as_object() else {
                issues.push(format!("nodes[{index}].transform 必须是对象"));
                continue;
            };
            for key in ["translation", "rotation", "scale"] {
                if let Some(value) = tf.get(key) {
                    if !vec3_valid(value) {
                        issues.push(format!("nodes[{index}].transform.{key} 必须是长度 3 的数值数组"));
                    }
                }
            }
        }
    }
    // 环检测（children 有向图）
    let mut state = vec![0u8; nodes.len()];
    fn cycle(
        nodes: &[Value],
        index: usize,
        state: &mut [u8],
        issues: &mut Vec<String>,
    ) {
        if index >= nodes.len() {
            return;
        }
        if state[index] == 1 {
            issues.push(format!("节点 children 存在环（涉及 nodes[{index}]）"));
            return;
        }
        if state[index] == 2 {
            return;
        }
        state[index] = 1;
        if let Some(children) = nodes[index].get("children").and_then(Value::as_array) {
            for child in children {
                if let Some(child_idx) = child.as_u64().map(|n| n as usize) {
                    cycle(nodes, child_idx, state, issues);
                }
            }
        }
        state[index] = 2;
    }
    for index in 0..nodes.len() {
        if state[index] == 0 {
            cycle(nodes, index, &mut state, &mut issues);
        }
    }
    Ok(issues)
}

fn vec3_valid(value: &Value) -> bool {
    value
        .as_array()
        .map(|items| {
            items.len() == 3
                && items
                    .iter()
                    .all(|item| item.as_f64().map(f64::is_finite).unwrap_or(false))
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_prefab_is_valid_and_has_root_cube() {
        let text = new_prefab_text("barrel");
        assert!(validate_prefab(&text).unwrap().is_empty());
        let rows = tree_rows(&text).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Root");
        assert_eq!(rows[0].kind, "cube");
        assert!(rows[0].is_root);
    }

    #[test]
    fn add_delete_and_parent_keep_indices_consistent() {
        let text = new_prefab_text("barrel");
        let (text, group) = add_node(&text, NewNodeKind::Group, None).unwrap();
        let (text, cube) = add_node(
            &text,
            NewNodeKind::Procedural("cube".into()),
            Some(group),
        )
        .unwrap();
        assert_eq!(group, 1);
        assert_eq!(cube, 2);
        let rows = tree_rows(&text).unwrap();
        let cube_row = rows.iter().find(|row| row.index == cube).unwrap();
        assert_eq!(cube_row.depth, 1);
        assert_eq!(cube_row.parent, Some(group));

        // 成环拒绝：把组挂到自己的子方块下
        assert!(set_parent(&text, group, Some(cube)).is_err());
        // 移到根
        let text = set_parent(&text, cube, None).unwrap();
        let rows = tree_rows(&text).unwrap();
        assert!(rows.iter().any(|row| row.index == cube && row.is_root));

        // 删除组后其子节点被提升
        let text = set_parent(&text, cube, Some(group)).unwrap();
        let text = delete_node(&text, group).unwrap();
        let rows = tree_rows(&text).unwrap();
        let row = rows.iter().find(|row| row.index == 1).unwrap_or_else(|| rows.last().unwrap());
        assert_eq!(row.name, "cube");
        assert!(row.is_root, "被删节点的子节点应提升为根：{rows:?}");
    }

    #[test]
    fn node_edits_update_fields_and_enforce_mesh_prefab_exclusion() {
        let text = new_prefab_text("barrel");
        let text = apply_node_edit(&text, 0, NodeEdit::Name("Body".into())).unwrap();
        let text = apply_node_edit(
            &text,
            0,
            NodeEdit::Transform(TransformDef {
                translation: [1.0, 2.0, 3.0],
                rotation: [0.0, 45.0, 0.0],
                scale: [2.0, 2.0, 2.0],
            }),
        )
        .unwrap();
        let text = apply_node_edit(
            &text,
            0,
            NodeEdit::Procedural {
                object_type: "sphere".into(),
                color: [1.0, 0.0, 0.0],
                dimensions: [1.0, 1.0, 1.0],
            },
        )
        .unwrap();
        let root = parse_root(&text).unwrap();
        let node = &root["nodes"][0];
        assert_eq!(node["name"], "Body");
        assert_eq!(node["transform"]["translation"], serde_json::json!([1.0, 2.0, 3.0]));
        assert_eq!(node["mesh"]["object_type"], "sphere");
        assert!(validate_prefab(&text).unwrap().is_empty());

        // 设置嵌套 Prefab 会清掉 mesh；改回程序化会清掉 prefab_ref
        let text = apply_node_edit(&text, 0, NodeEdit::PrefabRef(Some("uuid-1".into()))).unwrap();
        let root = parse_root(&text).unwrap();
        assert!(root["nodes"][0].get("mesh").is_none());
        assert_eq!(root["nodes"][0]["prefab_ref"], "uuid-1");
        let text = apply_node_edit(
            &text,
            0,
            NodeEdit::ModelRef {
                model_uuid: "model-uuid".into(),
                mesh_name: Some("mesh_a".into()),
            },
        )
        .unwrap();
        let root = parse_root(&text).unwrap();
        assert!(root["nodes"][0].get("prefab_ref").is_none());
        assert_eq!(root["nodes"][0]["mesh"]["model_uuid"], "model-uuid");
        assert_eq!(root["nodes"][0]["mesh"]["mesh_name"], "mesh_a");
    }

    #[test]
    fn validation_reports_structural_problems() {
        let bad = r#"{
            "version": "1.0",
            "name": "bad",
            "nodes": [
                { "name": "A", "children": [1], "mesh": { "type": "procedural", "object_type": "cone" } },
                { "name": "B", "children": [0], "prefab_ref": "", "mesh": { "type": "model_ref", "model_uuid": "" } }
            ],
            "root_nodes": [0, 5]
        }"#;
        let issues = validate_prefab(bad).unwrap();
        let joined = issues.join("\n");
        assert!(joined.contains("object_type"), "{joined}");
        assert!(joined.contains("互斥"), "{joined}");
        assert!(joined.contains("model_uuid"), "{joined}");
        assert!(joined.contains("越界"), "{joined}");
        assert!(joined.contains("环"), "{joined}");
    }

    #[test]
    fn scan_finds_prefabs_and_skips_hidden() {
        let dir = std::env::temp_dir().join(format!("prefab-edit-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets/prefabs/sub")).unwrap();
        std::fs::create_dir_all(dir.join("assets/prefabs/.hidden")).unwrap();
        std::fs::write(dir.join("assets/prefabs/a.prefab.json"), new_prefab_text("a")).unwrap();
        std::fs::write(dir.join("assets/prefabs/sub/b.prefab.json"), new_prefab_text("b")).unwrap();
        std::fs::write(dir.join("assets/prefabs/.hidden/c.prefab.json"), new_prefab_text("c")).unwrap();
        std::fs::write(dir.join("assets/prefabs/ignore.json"), "{}").unwrap();
        let found = scan_prefabs(&dir);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|p| p.to_string_lossy().ends_with(".prefab.json")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
