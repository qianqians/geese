//! `geese config get/set`：读写 `config/project.toml`（保留注释/键序，校验已知字段）。

use std::fs;
use std::path::Path;

use toml_edit::{DocumentMut, InlineTable, Item, Table, Value};

use crate::cli::{ConfigGetOptions, ConfigSetOptions};
use crate::project;

pub fn run_get(cwd: &Path, options: &ConfigGetOptions) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let path = root.join(project::PROJECT_FILE);
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    match options.key.as_deref() {
        None => {
            print!("{text}");
            if !text.is_empty() && !text.ends_with('\n') {
                println!();
            }
        }
        Some(key) => {
            let doc: DocumentMut = text
                .parse()
                .map_err(|e| format!("解析 {} 失败：{e}", path.display()))?;
            let item = get_item(&doc, key)?;
            let leaf = key.rsplit('.').next().unwrap_or(key);
            println!("{}", format_item_for_get(leaf, &item));
        }
    }
    Ok(0)
}

pub fn run_set(cwd: &Path, options: &ConfigSetOptions) -> Result<i32, String> {
    let root = project::require_root(cwd)?;
    let path = root.join(project::PROJECT_FILE);
    let original = fs::read_to_string(&path)
        .map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    let mut doc: DocumentMut = original
        .parse()
        .map_err(|e| format!("解析 {} 失败：{e}", path.display()))?;
    set_path(&mut doc, &options.key, parse_set_value(&options.value))?;
    let updated = doc.to_string();
    let issues = project::validate_project_toml_text(&root, &updated);
    if !issues.is_empty() {
        return Err(format!(
            "{} 校验失败：{}",
            options.key,
            issues.join("；")
        ));
    }
    let changed = crate::jsonedit::write_if_changed(&path, updated.as_bytes())?;
    if changed {
        let item = get_item(&doc, &options.key)?;
        let leaf = options.key.rsplit('.').next().unwrap_or(&options.key);
        println!(
            "已设置 {} = {}",
            options.key,
            format_item_for_get(leaf, &item)
        );
    } else {
        println!("无变化：{}", options.key);
    }
    Ok(0)
}

fn path_segments(key: &str) -> Result<Vec<&str>, String> {
    if key.trim().is_empty() {
        return Err("配置键不能为空（点分 TOML 路径，如 project.name）".to_string());
    }
    let segments: Vec<&str> = key.split('.').collect();
    if segments.iter().any(|segment| segment.trim().is_empty()) {
        return Err(format!("配置键路径非法：{key}"));
    }
    Ok(segments)
}

fn get_item(doc: &DocumentMut, key: &str) -> Result<Item, String> {
    let segments = path_segments(key)?;
    let current = doc.as_table().clone();
    let mut item = None;
    for (index, segment) in segments.iter().enumerate() {
        let next = if index == 0 {
            current
                .get(segment)
                .cloned()
                .ok_or_else(|| format!("找不到配置键：{key}"))?
        } else {
            match item.take() {
                Some(Item::Table(table)) => table
                    .get(segment)
                    .cloned()
                    .ok_or_else(|| format!("找不到配置键：{key}"))?,
                Some(Item::Value(Value::InlineTable(table))) => table
                    .get(segment)
                    .map(|value| Item::Value(value.clone()))
                    .ok_or_else(|| format!("找不到配置键：{key}"))?,
                Some(Item::ArrayOfTables(aot)) => {
                    let idx: usize = segment
                        .parse()
                        .map_err(|_| format!("找不到配置键：{key}（数组表需要下标）"))?;
                    aot.get(idx)
                        .map(|table| Item::Table(table.clone()))
                        .ok_or_else(|| format!("找不到配置键：{key}"))?
                }
                _ => return Err(format!("找不到配置键：{key}")),
            }
        };
        item = Some(next);
    }
    item.ok_or_else(|| format!("找不到配置键：{key}"))
}

fn format_item_for_get(key: &str, item: &Item) -> String {
    match item {
        Item::Value(Value::String(value)) => value.value().to_string(),
        Item::Value(value) => value.to_string().trim().to_string(),
        Item::Table(_) | Item::ArrayOfTables(_) => {
            let mut doc = DocumentMut::new();
            doc.insert(key, item.clone());
            doc.to_string().trim_end().to_string()
        }
        Item::None => String::new(),
    }
}

fn set_path(doc: &mut DocumentMut, key: &str, value: Value) -> Result<(), String> {
    let segments = path_segments(key)?;
    set_in_table(doc.as_table_mut(), &segments, value, key)
}

fn set_in_table(
    table: &mut Table,
    segments: &[&str],
    value: Value,
    full_key: &str,
) -> Result<(), String> {
    let (head, rest) = segments
        .split_first()
        .ok_or_else(|| format!("配置键路径非法：{full_key}"))?;
    if rest.is_empty() {
        table.insert(head, Item::Value(value));
        return Ok(());
    }
    let entry = table
        .entry(head)
        .or_insert_with(|| Item::Table(Table::new()));
    match entry {
        Item::Table(child) => set_in_table(child, rest, value, full_key),
        Item::Value(Value::InlineTable(child)) => {
            set_in_inline_table(child, rest, value, full_key)
        }
        Item::ArrayOfTables(array) => {
            let index: usize = rest[0]
                .parse()
                .map_err(|_| format!("配置键路径 {full_key} 的数组表段需要下标"))?;
            let Some(child) = array.get_mut(index) else {
                return Err(format!("配置键路径下标越界：{full_key}"));
            };
            set_in_table(child, &rest[1..], value, full_key)
        }
        _ => Err(format!("配置键 {} 不是表，无法继续点分路径", head)),
    }
}

fn set_in_inline_table(
    table: &mut InlineTable,
    segments: &[&str],
    value: Value,
    full_key: &str,
) -> Result<(), String> {
    let (head, rest) = segments
        .split_first()
        .ok_or_else(|| format!("配置键路径非法：{full_key}"))?;
    if rest.is_empty() {
        table.insert(*head, value);
        return Ok(());
    }
    if let Some(entry) = table.get_mut(head) {
        return match entry {
            Value::InlineTable(child) => set_in_inline_table(child, rest, value, full_key),
            _ => Err(format!("配置键 {} 不是表，无法继续点分路径", head)),
        };
    }
    let mut child = InlineTable::new();
    set_in_inline_table(&mut child, rest, value, full_key)?;
    table.insert(*head, Value::InlineTable(child));
    Ok(())
}

/// 先按 TOML 字面量解析（bool/数字/引号字符串/数组/inline table）；失败按裸字符串。
fn parse_set_value(raw: &str) -> Value {
    if let Ok(doc) = format!("value = {raw}\n").parse::<DocumentMut>() {
        if let Some(Item::Value(value)) = doc.get("value") {
            return value.clone();
        }
    }
    Value::from(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{ConfigGetOptions, ConfigSetOptions};

    fn tmp(tag: &str) -> std::path::PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("geese-config-{tag}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(root.join("assets/scenes")).unwrap();
        fs::write(root.join("assets/scenes/default.scene.json"), "{}").unwrap();
        fs::write(
            root.join("config/project.toml"),
            "# 头部注释\n[project]\nname = \"demo\"\ntemplate = \"empty\"\nscene = \"assets/scenes/default.scene.json\"\n\n[camera]\ntype = \"Free\"\nfov = 60\nz_near = 0.1\nz_far = 1000\nfollow_offset = [0, 5, 8]\n\n[player]\nmove_speed = 5\n",
        )
        .unwrap();
        root
    }

    #[test]
    fn get_reads_whole_file_and_dotted_values() {
        let root = tmp("get");
        let opts = ConfigGetOptions { key: None };
        run_get(&root, &opts).unwrap();
        let item = get_item(
            &fs::read_to_string(root.join("config/project.toml"))
                .unwrap()
                .parse::<DocumentMut>()
                .unwrap(),
            "project.name",
        )
        .unwrap();
        assert_eq!(format_item_for_get("name", &item), "demo");

        let doc: DocumentMut = fs::read_to_string(root.join("config/project.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let fov = get_item(&doc, "camera.fov").unwrap();
        assert_eq!(format_item_for_get("fov", &fov), "60");
        let offset = get_item(&doc, "camera.follow_offset").unwrap();
        assert_eq!(format_item_for_get("follow_offset", &offset), "[0, 5, 8]");
        let camera = get_item(&doc, "camera").unwrap();
        let text = format_item_for_get("camera", &camera);
        assert!(text.contains("[camera]"), "{text}");
        assert!(text.contains("fov = 60"), "{text}");
        assert!(get_item(&doc, "camera.nope").is_err());
        assert!(get_item(&doc, "camera..fov").is_err());
    }

    #[test]
    fn set_preserves_comments_creates_tables_and_validates_known_fields() {
        let root = tmp("set");
        let path = root.join("config/project.toml");

        run_set(
            &root,
            &ConfigSetOptions {
                key: "camera.fov".into(),
                value: "75".into(),
            },
        )
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# 头部注释\n"), "保留注释：{text}");
        assert!(text.contains("fov = 75"), "{text}");
        assert!(!text.contains("fov = 60"), "{text}");

        // 缺失中间表自动创建
        run_set(
            &root,
            &ConfigSetOptions {
                key: "player.custom.volume".into(),
                value: "0.5".into(),
            },
        )
        .unwrap();
        run_set(
            &root,
            &ConfigSetOptions {
                key: "game.type".into(),
                value: "\"python\"".into(),
            },
        )
        .unwrap();
        run_set(
            &root,
            &ConfigSetOptions {
                key: "game.width".into(),
                value: "1280".into(),
            },
        )
        .unwrap();
        // 未知路径允许写入
        run_set(
            &root,
            &ConfigSetOptions {
                key: "scripting.future_flag".into(),
                value: "true".into(),
            },
        )
        .unwrap();
        // 裸字符串回落
        run_set(
            &root,
            &ConfigSetOptions {
                key: "game.module".into(),
                value: "jump game".into(),
            },
        )
        .unwrap();
        let doc: DocumentMut = fs::read_to_string(&path).unwrap().parse().unwrap();
        assert_eq!(
            format_item_for_get("volume", &get_item(&doc, "player.custom.volume").unwrap()),
            "0.5"
        );
        assert_eq!(
            format_item_for_get("type", &get_item(&doc, "game.type").unwrap()),
            "python"
        );
        assert_eq!(
            format_item_for_get(
                "future_flag",
                &get_item(&doc, "scripting.future_flag").unwrap()
            ),
            "true"
        );
        assert_eq!(
            format_item_for_get("module", &get_item(&doc, "game.module").unwrap()),
            "jump game"
        );

        // 非法已知字段拒绝且不写盘
        let before = fs::read_to_string(&path).unwrap();
        assert!(run_set(
            &root,
            &ConfigSetOptions {
                key: "project.name".into(),
                value: "\"\"".into(),
            }
        )
        .is_err());
        assert!(run_set(
            &root,
            &ConfigSetOptions {
                key: "camera.fov".into(),
                value: "999".into(),
            }
        )
        .is_err());
        assert!(run_set(
            &root,
            &ConfigSetOptions {
                key: "game.width".into(),
                value: "0".into(),
            }
        )
        .is_err());
        assert!(run_set(
            &root,
            &ConfigSetOptions {
                key: "game.type".into(),
                value: "\"cobol\"".into(),
            }
        )
        .is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        // 内容未变不重写
        run_set(
            &root,
            &ConfigSetOptions {
                key: "camera.fov".into(),
                value: "75".into(),
            },
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }
}
