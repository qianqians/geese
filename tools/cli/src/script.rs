//! `geese script schema`：从 Python behavior 脚本反射导出的 props schema。
//!
//! CLI 本身不链接 Python/引擎：用 `python -c <反射脚本>` 在子进程里执行目标脚本，
//! 注入一个仅含 `behavior` / `audio_play` / `audio_stop` 的 `geese` shim 模块，
//! 再用 `inspect` 读取所有 behavior 子类的属性（`__init__` 关键字参数、类注解与类默认值）。
//! 目标脚本顶层模拟引擎加载时的全局注入（`behavior` 等可直接用），但不会启动引擎运行时。
//!
//! 输出 JSON（stdout）：
//! ```json
//! {
//!   "path": "scripts/spin.py",
//!   "classes": [
//!     {
//!       "name": "spinner",
//!       "doc": "旋转物件",
//!       "props": [
//!         { "name": "speed", "type": "float", "annotation": null, "default": 90.0, "required": false }
//!       ]
//!     }
//!   ]
//! }
//! ```
//! `type` 归一化为 `int` / `float` / `str` / `bool` / `list` / `dict` / `any`，
//! `annotation` 保留原始类型注解文本（未写注解时为 null），供 Inspector 生成表单。

use std::path::Path;
use std::process::Command;

use serde_json::Value;

const SCHEMA_SCRIPT: &str = r#"
import sys, json, inspect, types, os, contextlib

class _Behavior:
    def __init__(self, **props):
        self.props = dict(props)
    def start(self):
        pass
    def update(self, dt):
        pass
    def end(self):
        pass

def main():
    target = os.path.abspath(sys.argv[1])
    display = sys.argv[2] if len(sys.argv) > 2 else target

    geese = types.ModuleType("geese")
    geese.behavior = _Behavior
    geese.audio_play = lambda *args, **kwargs: 0
    geese.audio_stop = lambda *args, **kwargs: None
    sys.modules["geese"] = geese

    directory = os.path.dirname(target)
    if directory and directory not in sys.path:
        sys.path.insert(0, directory)

    with open(target, "r", encoding="utf-8") as handle:
        source = handle.read()
    code = compile(source, target, "exec")
    module = types.ModuleType("geese_schema_target")
    module.__file__ = target
    module.__dict__.update({
        "behavior": _Behavior,
        "audio_play": geese.audio_play,
        "audio_stop": geese.audio_stop,
    })
    # 脚本顶层 print 不能污染 stdout 的 JSON
    with contextlib.redirect_stdout(sys.stderr):
        exec(code, module.__dict__)

    MISSING = object()

    def json_value(value):
        if value is MISSING or value is inspect.Parameter.empty:
            return None
        if isinstance(value, (str, int, float, bool)) or value is None:
            return value
        if isinstance(value, (list, tuple)):
            return [json_value(item) for item in value]
        if isinstance(value, dict):
            return {str(k): json_value(v) for k, v in value.items()}
        return repr(value)

    def type_name(annotation, default=MISSING):
        raw = None
        if annotation is not inspect.Parameter.empty and annotation is not None:
            if isinstance(annotation, str):
                raw = annotation
            elif isinstance(annotation, type):
                raw = annotation.__name__
            else:
                raw = str(annotation)
            low = raw.strip().lower()
            if low.startswith("typing."):
                low = low[len("typing."):]
            if low.startswith("optional[") and low.endswith("]"):
                low = low[len("optional["):-1].strip()
            if "|" in low:
                parts = [p.strip() for p in low.split("|") if p.strip() not in ("none", "nonetype")]
                low = parts[0] if parts else low
            head = low.split("[")[0].strip()
            mapping = {
                "int": "int",
                "float": "float",
                "number": "float",
                "str": "str",
                "string": "str",
                "bool": "bool",
                "boolean": "bool",
                "list": "list",
                "array": "list",
                "tuple": "list",
                "dict": "dict",
                "object": "dict",
            }
            return mapping.get(head, "any"), raw
        if default is not MISSING and default is not inspect.Parameter.empty:
            if isinstance(default, bool):
                return "bool", None
            if isinstance(default, int):
                return "int", None
            if isinstance(default, float):
                return "float", None
            if isinstance(default, str):
                return "str", None
            if isinstance(default, (list, tuple)):
                return "list", None
            if isinstance(default, dict):
                return "dict", None
        return "any", None

    classes = []
    for name, cls in module.__dict__.items():
        if not inspect.isclass(cls) or cls is _Behavior:
            continue
        try:
            if not issubclass(cls, _Behavior):
                continue
        except TypeError:
            continue

        props = {}
        order = []

        def set_prop(prop_name, *, kind=None, annotation=None, default=MISSING, has_default=False, required=None):
            if prop_name in props:
                spec = props[prop_name]
            else:
                spec = {
                    "name": prop_name,
                    "type": "any",
                    "annotation": None,
                    "default": None,
                    "required": False,
                }
                props[prop_name] = spec
                order.append(prop_name)
            if kind is not None:
                spec["type"] = kind
            if annotation is not None:
                spec["annotation"] = annotation
            if has_default:
                spec["default"] = json_value(default)
                spec["required"] = False
            if required is not None:
                spec["required"] = required

        for base in reversed(cls.__mro__):
            if base in (object, _Behavior):
                continue
            try:
                if not issubclass(base, _Behavior):
                    continue
            except TypeError:
                continue
            annotations = base.__dict__.get("__annotations__", {}) or {}
            for prop_name, annotation in annotations.items():
                if prop_name.startswith("_"):
                    continue
                if prop_name in base.__dict__:
                    default = base.__dict__[prop_name]
                    kind, raw = type_name(annotation, default)
                    set_prop(prop_name, kind=kind, annotation=raw, default=default, has_default=True)
                else:
                    kind, raw = type_name(annotation)
                    set_prop(prop_name, kind=kind, annotation=raw, required=True)
            for attr_name, attr_value in base.__dict__.items():
                if attr_name.startswith("_") or attr_name in annotations:
                    continue
                if callable(attr_value) or isinstance(attr_value, (classmethod, staticmethod, property, types.FunctionType, types.ModuleType, type)):
                    continue
                kind, raw = type_name(inspect.Parameter.empty, attr_value)
                set_prop(attr_name, kind=kind, annotation=raw, default=attr_value, has_default=True)

            init = base.__dict__.get("__init__")
            if init is not None and callable(init):
                try:
                    signature = inspect.signature(init)
                except (TypeError, ValueError):
                    signature = None
                if signature is not None:
                    for param in signature.parameters.values():
                        if param.name == "self" or param.name.startswith("_"):
                            continue
                        if param.kind in (inspect.Parameter.VAR_POSITIONAL, inspect.Parameter.VAR_KEYWORD):
                            continue
                        has_default = param.default is not inspect.Parameter.empty
                        if param.annotation is not inspect.Parameter.empty:
                            kind, raw = type_name(param.annotation, param.default)
                        elif param.name in props:
                            kind = props[param.name]["type"]
                            raw = props[param.name]["annotation"]
                        elif has_default:
                            kind, raw = type_name(inspect.Parameter.empty, param.default)
                        else:
                            kind, raw = "any", None
                        set_prop(
                            param.name,
                            kind=kind,
                            annotation=raw,
                            default=param.default,
                            has_default=has_default,
                            required=not has_default,
                        )

        classes.append({
            "name": name,
            "doc": inspect.getdoc(cls) or "",
            "props": [props[p] for p in order],
        })

    print(json.dumps({"path": display, "classes": classes}, ensure_ascii=False, indent=2))

main()
"#;

/// 找可用的 Python 解释器：`$GEESE_PYTHON` → `python`（Windows 约定）→ `python3`。
///
/// 返回候选命令名；真正是否可执行由 [`reflect_file`] 启动时验证。
pub fn python_candidates() -> Vec<String> {
    let mut candidates = Vec::new();
    if let Ok(explicit) = std::env::var("GEESE_PYTHON") {
        let explicit = explicit.trim();
        if !explicit.is_empty() {
            candidates.push(explicit.to_string());
        }
    }
    candidates.push("python".to_string());
    candidates.push("python3".to_string());
    candidates
}

/// 启动 Python 反射脚本并解析 JSON；失败时把 stderr（含 Python traceback）透传给调用方。
pub fn reflect_file(file: &Path, display_path: &str) -> Result<Value, String> {
    let absolute = std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf());
    let mut failures = Vec::new();
    for candidate in python_candidates() {
        let output = match Command::new(&candidate)
            .env("PYTHONIOENCODING", "utf-8")
            .env("PYTHONUTF8", "1")
            .arg("-c")
            .arg(SCHEMA_SCRIPT)
            .arg(&absolute)
            .arg(display_path)
            .output()
        {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                failures.push(format!("{candidate}: 不存在"));
                continue;
            }
            Err(error) => {
                failures.push(format!("{candidate}: {error}"));
                continue;
            }
        };
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = if !stderr.trim().is_empty() {
                stderr.trim_end().to_string()
            } else if !stdout.trim().is_empty() {
                stdout.trim_end().to_string()
            } else {
                format!("退出码 {:?}", output.status.code())
            };
            return Err(format!(
                "反射脚本 {} 失败：\n{detail}",
                display_path
            ));
        }
        let stdout = String::from_utf8(output.stdout)
            .map_err(|e| format!("Python 输出不是 UTF-8：{e}"))?;
        let value: Value = serde_json::from_str(stdout.trim()).map_err(|e| {
            let stderr = String::from_utf8_lossy(&output.stderr);
            format!(
                "解析反射输出失败：{e}（stdout={}；stderr={}）",
                stdout.trim(),
                stderr.trim()
            )
        })?;
        return Ok(value);
    }
    Err(format!(
        "找不到可用的 Python 解释器（试了：{}）；设置 GEESE_PYTHON 或把 python 加入 PATH",
        failures.join("，")
    ))
}

/// 只保留指定类（`--class <名>`）；找不到时报错并列出可用类名。
pub fn filter_class(mut schema: Value, class: Option<&str>) -> Result<Value, String> {
    let Some(wanted) = class else {
        return Ok(schema);
    };
    let classes = schema
        .get_mut("classes")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "反射输出缺少 classes 数组".to_string())?;
    let available: Vec<String> = classes
        .iter()
        .filter_map(|entry| entry.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    let Some(position) = classes
        .iter()
        .position(|entry| entry.get("name").and_then(Value::as_str) == Some(wanted))
    else {
        return Err(format!(
            "脚本里没有名为 `{wanted}` 的 behavior 类（可用：{}）",
            if available.is_empty() {
                "无".to_string()
            } else {
                available.join("、")
            }
        ));
    };
    let chosen = classes.remove(position);
    classes.clear();
    classes.push(chosen);
    Ok(schema)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "geese-cli-script-schema-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_script(dir: &Path, name: &str, source: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, source).unwrap();
        path
    }

    fn python_ready() -> bool {
        python_candidates().iter().any(|candidate| {
            Command::new(candidate)
                .arg("-c")
                .arg("import sys")
                .output()
                .map(|output| output.status.success())
                .unwrap_or(false)
        })
    }

    #[test]
    fn reflect_exports_init_params_annotations_and_defaults() {
        if !python_ready() {
            eprintln!("跳过：本机没有可用 Python");
            return;
        }
        let dir = tmp_dir("reflect");
        let path = write_script(
            &dir,
            "spin.py",
            r#"
print("top-level noise")

class spinner(behavior):
    """旋转物件"""
    turns: int = 2

    def __init__(self, speed=90.0, label: str = "spin", active: bool = True, **props):
        self.speed = speed

    def update(self, dt):
        pass

class bystander:
    pass
"#,
        );
        let schema = reflect_file(&path, "scripts/spin.py").unwrap();
        assert_eq!(schema["path"], "scripts/spin.py");
        let classes = schema["classes"].as_array().unwrap();
        assert_eq!(classes.len(), 1, "只导出 behavior 子类：{schema}");
        let spinner = &classes[0];
        assert_eq!(spinner["name"], "spinner");
        assert_eq!(spinner["doc"], "旋转物件");
        let props = spinner["props"].as_array().unwrap();
        let by_name = |name: &str| {
            props
                .iter()
                .find(|prop| prop["name"] == name)
                .unwrap_or_else(|| panic!("缺少 prop {name}：{props:?}"))
        };
        assert_eq!(by_name("turns")["type"], "int");
        assert_eq!(by_name("turns")["default"], 2);
        assert_eq!(by_name("turns")["required"], false);
        assert_eq!(by_name("speed")["type"], "float");
        assert_eq!(by_name("speed")["default"], 90.0);
        assert_eq!(by_name("label")["type"], "str");
        assert_eq!(by_name("label")["annotation"], "str");
        assert_eq!(by_name("active")["type"], "bool");
        assert_eq!(by_name("active")["default"], true);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reflect_merges_inherited_props_and_reports_required() {
        if !python_ready() {
            eprintln!("跳过：本机没有可用 Python");
            return;
        }
        let dir = tmp_dir("inherit");
        let path = write_script(
            &dir,
            "chain.py",
            r#"
class base_mover(behavior):
    speed = 1.5

class jumper(base_mover):
    def __init__(self, speed, height: float = 2.0):
        pass
"#,
        );
        let schema = reflect_file(&path, "scripts/chain.py").unwrap();
        let classes = schema["classes"].as_array().unwrap();
        assert_eq!(classes.len(), 2);
        let jumper = classes
            .iter()
            .find(|class| class["name"] == "jumper")
            .unwrap();
        let props = jumper["props"].as_array().unwrap();
        let speed = props.iter().find(|p| p["name"] == "speed").unwrap();
        assert_eq!(speed["required"], true, "子类 __init__ 必填参数覆盖默认");
        assert_eq!(speed["type"], "float");
        let height = props.iter().find(|p| p["name"] == "height").unwrap();
        assert_eq!(height["type"], "float");
        assert_eq!(height["default"], 2.0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn filter_class_keeps_one_and_errors_on_missing() {
        let schema = serde_json::json!({
            "path": "s.py",
            "classes": [
                {"name": "a", "doc": "", "props": []},
                {"name": "b", "doc": "", "props": []}
            ]
        });
        let filtered = filter_class(schema.clone(), Some("b")).unwrap();
        assert_eq!(filtered["classes"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["classes"][0]["name"], "b");
        let err = filter_class(schema, Some("missing")).unwrap_err();
        assert!(err.contains("missing") && err.contains("a、b"), "{err}");
    }

    #[test]
    fn bad_script_surfaces_python_error() {
        if !python_ready() {
            eprintln!("跳过：本机没有可用 Python");
            return;
        }
        let dir = tmp_dir("bad");
        let path = write_script(&dir, "bad.py", "class broken(behavior)\n    pass\n");
        let err = reflect_file(&path, "scripts/bad.py").unwrap_err();
        assert!(err.contains("SyntaxError"), "应带 Python 语法错误：{err}");
        let _ = fs::remove_dir_all(&dir);
    }
}
