//! 动画图文本真源（`.anim-graph.json`）：数据结构、校验与状态机构建。
//!
//! 状态机/BlendTree 画布留在后期，这里把「文本 → 状态机」做成可校验的契约，
//! 供编辑器/CLI（`geese anim-graph validate`）与运行时共用同一套 schema。
//!
//! 示例：
//! ```json
//! {
//!   "version": "1.0",
//!   "name": "player",
//!   "initial_state": "idle",
//!   "parameters": [
//!     { "name": "speed", "type": "float", "default": 0.0 },
//!     { "name": "grounded", "type": "bool", "default": true },
//!     { "name": "jump", "type": "trigger" }
//!   ],
//!   "states": [
//!     { "name": "idle", "speed": 1.0, "blend_tree": { "type": "single", "clip": "idle" } },
//!     { "name": "move", "blend_tree": { "type": "blend1d", "parameter": "speed",
//!         "entries": [ { "threshold": 0.0, "clip": "idle" }, { "threshold": 2.0, "clip": "run" } ] } }
//!   ],
//!   "transitions": [
//!     { "from": "idle", "to": "move", "duration": 0.2,
//!       "condition": { "type": "float_greater", "parameter": "speed", "threshold": 0.1 } },
//!     { "from": "move", "to": "idle", "condition": { "type": "float_less", "parameter": "speed", "threshold": 0.1 } },
//!     { "from": "idle", "to": "jump", "condition": { "type": "trigger", "name": "jump" } }
//!   ]
//! }
//! ```

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::animation_graph::{
    AnimationState, AnimationStateMachine, Blend1DEntry, BlendTree, Transition,
    TransitionCondition,
};

fn default_transition_duration() -> f32 {
    0.2
}
fn default_state_speed() -> f32 {
    1.0
}

/// 校验问题（`level` 为 `error` 或 `warning`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GraphIssue {
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnimationGraphDoc {
    pub version: String,
    pub name: String,
    #[serde(default)]
    pub initial_state: String,
    #[serde(default)]
    pub parameters: Vec<GraphParameterDef>,
    #[serde(default)]
    pub states: Vec<GraphStateDef>,
    #[serde(default)]
    pub transitions: Vec<GraphTransitionDef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GraphParameterDef {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GraphStateDef {
    pub name: String,
    #[serde(default = "default_state_speed")]
    pub speed: f32,
    pub blend_tree: GraphBlendTreeDef,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GraphBlendTreeDef {
    Single {
        clip: String,
    },
    #[serde(rename = "blend1d")]
    Blend1D {
        parameter: String,
        entries: Vec<GraphBlendEntryDef>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GraphBlendEntryDef {
    pub threshold: f32,
    pub clip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GraphTransitionDef {
    pub from: String,
    pub to: String,
    #[serde(default = "default_transition_duration")]
    pub duration: f32,
    pub condition: GraphConditionDef,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GraphConditionDef {
    Always,
    Trigger { name: String },
    FloatGreater { parameter: String, threshold: f32 },
    FloatLess { parameter: String, threshold: f32 },
    FloatInRange { parameter: String, min: f32, max: f32 },
    Bool { parameter: String, value: bool },
}

fn issue(level: &str, message: impl Into<String>) -> GraphIssue {
    GraphIssue {
        level: level.to_string(),
        message: message.into(),
    }
}

impl AnimationGraphDoc {
    /// 校验结构/引用一致性；error 表示非法图，warning 提示可能的问题（如孤立状态）。
    pub fn validate(&self) -> Vec<GraphIssue> {
        let mut issues = Vec::new();
        if self.version.trim().is_empty() {
            issues.push(issue("error", "缺少非空字段 `version`"));
        }
        if self.name.trim().is_empty() {
            issues.push(issue("error", "缺少非空字段 `name`"));
        }

        // 参数
        let mut parameters: HashMap<&str, &GraphParameterDef> = HashMap::new();
        for (index, parameter) in self.parameters.iter().enumerate() {
            let name = parameter.name.trim();
            if name.is_empty() {
                issues.push(issue("error", format!("parameters[{index}].name 不能为空")));
                continue;
            }
            if parameters.contains_key(name) {
                issues.push(issue("error", format!("参数名重复：`{name}`")));
            } else {
                parameters.insert(name, parameter);
            }
            match parameter.kind.trim() {
                "float" => {
                    if let Some(default) = &parameter.default {
                        if !default.is_number() {
                            issues.push(issue(
                                "error",
                                format!("float 参数 `{name}` 的 default 必须是数字"),
                            ));
                        }
                    }
                }
                "bool" => {
                    if let Some(default) = &parameter.default {
                        if !default.is_boolean() {
                            issues.push(issue(
                                "error",
                                format!("bool 参数 `{name}` 的 default 必须是布尔值"),
                            ));
                        }
                    }
                }
                "trigger" => {
                    if parameter.default.is_some() && !parameter.default.as_ref().is_some_and(|v| v.is_null()) {
                        issues.push(issue(
                            "error",
                            format!("trigger 参数 `{name}` 不接受 default"),
                        ));
                    }
                }
                other => issues.push(issue(
                    "error",
                    format!("参数 `{name}` 的 type 无效：{other}（可用 float/bool/trigger）"),
                )),
            }
        }

        // 状态
        let mut state_names = HashSet::new();
        for (index, state) in self.states.iter().enumerate() {
            let name = state.name.trim();
            if name.is_empty() {
                issues.push(issue("error", format!("states[{index}].name 不能为空")));
                continue;
            }
            if !state_names.insert(name) {
                issues.push(issue("error", format!("状态名重复：`{name}`")));
            }
            if !state.speed.is_finite() || state.speed <= 0.0 {
                issues.push(issue(
                    "error",
                    format!("状态 `{name}` 的 speed 必须是正有限数"),
                ));
            }
            match &state.blend_tree {
                GraphBlendTreeDef::Single { clip } => {
                    if clip.trim().is_empty() {
                        issues.push(issue(
                            "error",
                            format!("状态 `{name}` 的 blend_tree.clip 不能为空"),
                        ));
                    }
                }
                GraphBlendTreeDef::Blend1D { parameter, entries } => {
                    if parameter.trim().is_empty() {
                        issues.push(issue(
                            "error",
                            format!("状态 `{name}` 的 blend1d.parameter 不能为空"),
                        ));
                    } else {
                        match parameters.get(parameter.as_str()) {
                            None => issues.push(issue(
                                "error",
                                format!("状态 `{name}` 的 blend1d 参数 `{parameter}` 未声明"),
                            )),
                            Some(def) if def.kind != "float" => issues.push(issue(
                                "error",
                                format!("状态 `{name}` 的 blend1d 参数 `{parameter}` 必须是 float（实际 {}）", def.kind),
                            )),
                            _ => {}
                        }
                    }
                    if entries.is_empty() {
                        issues.push(issue(
                            "error",
                            format!("状态 `{name}` 的 blend1d.entries 不能为空"),
                        ));
                    }
                    let mut previous: Option<f32> = None;
                    for (entry_index, entry) in entries.iter().enumerate() {
                        if entry.clip.trim().is_empty() {
                            issues.push(issue(
                                "error",
                                format!("状态 `{name}` 的 entries[{entry_index}].clip 不能为空"),
                            ));
                        }
                        if !entry.threshold.is_finite() {
                            issues.push(issue(
                                "error",
                                format!("状态 `{name}` 的 entries[{entry_index}].threshold 非有限数"),
                            ));
                        } else if let Some(prev) = previous {
                            if entry.threshold <= prev {
                                issues.push(issue(
                                    "error",
                                    format!("状态 `{name}` 的 blend1d entries 阈值必须严格递增"),
                                ));
                            }
                        }
                        previous = Some(entry.threshold);
                    }
                }
            }
        }

        if self.states.is_empty() {
            issues.push(issue("error", "states 不能为空"));
        }
        if self.initial_state.trim().is_empty() {
            issues.push(issue("error", "缺少非空字段 `initial_state`"));
        } else if !state_names.contains(self.initial_state.trim()) {
            issues.push(issue(
                "error",
                format!("initial_state `{}` 不在 states 中", self.initial_state),
            ));
        }

        // 迁移
        let mut outgoing: HashMap<&str, usize> = HashMap::new();
        for (index, transition) in self.transitions.iter().enumerate() {
            let from = transition.from.trim();
            let to = transition.to.trim();
            if !state_names.contains(from) {
                issues.push(issue(
                    "error",
                    format!("transitions[{index}].from 状态 `{from}` 不存在"),
                ));
            }
            if !state_names.contains(to) {
                issues.push(issue(
                    "error",
                    format!("transitions[{index}].to 状态 `{to}` 不存在"),
                ));
            }
            if !transition.duration.is_finite() || transition.duration < 0.0 {
                issues.push(issue(
                    "error",
                    format!("transitions[{index}].duration 必须是非负有限数"),
                ));
            }
            *outgoing.entry(from).or_insert(0) += 1;
            match &transition.condition {
                GraphConditionDef::Always => {}
                GraphConditionDef::Trigger { name } => {
                    if name.trim().is_empty() {
                        issues.push(issue(
                            "error",
                            format!("transitions[{index}] 的 trigger.name 不能为空"),
                        ));
                    } else {
                        match parameters.get(name.as_str()) {
                            None => issues.push(issue(
                                "error",
                                format!("transitions[{index}] 的 trigger 参数 `{name}` 未声明"),
                            )),
                            Some(def) if def.kind != "trigger" => issues.push(issue(
                                "error",
                                format!(
                                    "transitions[{index}] 的参数 `{name}` 类型是 `{}`，不能当 trigger 用",
                                    def.kind
                                ),
                            )),
                            _ => {}
                        }
                    }
                }
                GraphConditionDef::FloatGreater {
                    parameter,
                    threshold,
                }
                | GraphConditionDef::FloatLess {
                    parameter,
                    threshold,
                } => {
                    if !threshold.is_finite() {
                        issues.push(issue(
                            "error",
                            format!("transitions[{index}] 的 threshold 非有限数"),
                        ));
                    }
                    match parameters.get(parameter.as_str()) {
                        None => issues.push(issue(
                            "error",
                            format!("transitions[{index}] 的参数 `{parameter}` 未声明"),
                        )),
                        Some(def) if def.kind != "float" => issues.push(issue(
                            "error",
                            format!(
                                "transitions[{index}] 的参数 `{parameter}` 类型是 `{}`，需要 float 参数",
                                def.kind
                            ),
                        )),
                        _ => {}
                    }
                }
                GraphConditionDef::FloatInRange {
                    parameter,
                    min,
                    max,
                } => {
                    if !min.is_finite() || !max.is_finite() || min > max {
                        issues.push(issue(
                            "error",
                            format!("transitions[{index}] 的 min/max 非法（要求有限且 min <= max）"),
                        ));
                    }
                    match parameters.get(parameter.as_str()) {
                        None => issues.push(issue(
                            "error",
                            format!("transitions[{index}] 的参数 `{parameter}` 未声明"),
                        )),
                        Some(def) if def.kind != "float" => issues.push(issue(
                            "error",
                            format!(
                                "transitions[{index}] 的参数 `{parameter}` 类型是 `{}`，需要 float 参数",
                                def.kind
                            ),
                        )),
                        _ => {}
                    }
                }
                GraphConditionDef::Bool { parameter, .. } => match parameters.get(parameter.as_str()) {
                    None => issues.push(issue(
                        "error",
                        format!("transitions[{index}] 的参数 `{parameter}` 未声明"),
                    )),
                    Some(def) if def.kind != "bool" => issues.push(issue(
                        "error",
                        format!(
                            "transitions[{index}] 的参数 `{parameter}` 类型是 `{}`，需要 bool 参数",
                            def.kind
                        ),
                    )),
                    _ => {}
                },
            }
        }

        // 孤立状态提醒（只报警告）
        if !self.initial_state.trim().is_empty() && state_names.contains(self.initial_state.trim()) {
            let mut reachable = HashSet::new();
            let mut stack = vec![self.initial_state.trim()];
            while let Some(current) = stack.pop() {
                if !reachable.insert(current) {
                    continue;
                }
                for transition in &self.transitions {
                    if transition.from.trim() == current {
                        stack.push(transition.to.trim());
                    }
                }
            }
            for state in &self.states {
                let name = state.name.trim();
                if !name.is_empty() && !reachable.contains(name) {
                    issues.push(issue(
                        "warning",
                        format!("状态 `{name}` 从 initial_state 不可达"),
                    ));
                }
            }
        }
        issues
    }

    /// 图中引用的全部剪辑名（去重排序），供编辑器/打包提示。
    pub fn referenced_clips(&self) -> Vec<String> {
        let mut names = std::collections::BTreeSet::new();
        for state in &self.states {
            match &state.blend_tree {
                GraphBlendTreeDef::Single { clip } => {
                    names.insert(clip.clone());
                }
                GraphBlendTreeDef::Blend1D { entries, .. } => {
                    for entry in entries {
                        names.insert(entry.clip.clone());
                    }
                }
            }
        }
        names.into_iter().collect()
    }

    /// 构建运行时状态机；`clip_names` 是场景里可用的剪辑名（按 `Scene.animations` 顺序）。
    /// 校验失败或引用的剪辑不存在时返回全部错误。
    pub fn to_state_machine(
        &self,
        clip_names: &[String],
    ) -> Result<AnimationStateMachine, Vec<String>> {
        let mut errors: Vec<String> = self
            .validate()
            .into_iter()
            .filter(|issue| issue.level == "error")
            .map(|issue| issue.message)
            .collect();
        let clip_index: HashMap<&str, usize> = clip_names
            .iter()
            .enumerate()
            .map(|(index, name)| (name.as_str(), index))
            .collect();
        for clip in self.referenced_clips() {
            if !clip_index.contains_key(clip.as_str()) {
                errors.push(format!("引用的剪辑 `{clip}` 不存在"));
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }

        let mut machine = AnimationStateMachine::new(self.initial_state.trim().to_string());
        for parameter in &self.parameters {
            let name = parameter.name.trim();
            match parameter.kind.trim() {
                "float" => {
                    let value = parameter
                        .default
                        .as_ref()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as f32;
                    machine.set_float(name, value);
                }
                "bool" => {
                    let value = parameter
                        .default
                        .as_ref()
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    machine.set_bool(name, value);
                }
                _ => {}
            }
        }
        for state in &self.states {
            let name = state.name.trim().to_string();
            let tree = match &state.blend_tree {
                GraphBlendTreeDef::Single { clip } => {
                    BlendTree::Single(clip_index[clip.as_str()])
                }
                GraphBlendTreeDef::Blend1D { parameter, entries } => BlendTree::Blend1D {
                    parameter: parameter.trim().to_string(),
                    entries: entries
                        .iter()
                        .map(|entry| Blend1DEntry {
                            threshold: entry.threshold,
                            clip: clip_index[entry.clip.as_str()],
                        })
                        .collect(),
                },
            };
            machine.add_state(AnimationState {
                name,
                tree,
                speed: state.speed,
            });
        }
        for transition in &self.transitions {
            let condition = match &transition.condition {
                GraphConditionDef::Always => TransitionCondition::Always,
                GraphConditionDef::Trigger { name } => {
                    TransitionCondition::Trigger(name.trim().to_string())
                }
                GraphConditionDef::FloatGreater {
                    parameter,
                    threshold,
                } => TransitionCondition::FloatGreater(parameter.trim().to_string(), *threshold),
                GraphConditionDef::FloatLess {
                    parameter,
                    threshold,
                } => TransitionCondition::FloatLess(parameter.trim().to_string(), *threshold),
                GraphConditionDef::FloatInRange {
                    parameter,
                    min,
                    max,
                } => TransitionCondition::FloatInRange(
                    parameter.trim().to_string(),
                    *min,
                    *max,
                ),
                GraphConditionDef::Bool { parameter, value } => {
                    TransitionCondition::Bool(parameter.trim().to_string(), *value)
                }
            };
            machine.add_transition(
                transition.from.trim(),
                Transition {
                    target_state: transition.to.trim().to_string(),
                    duration: transition.duration,
                    condition,
                },
            );
        }
        Ok(machine)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::{AnimationClip, AnimationChannel, AnimationOutputs, Interpolation};
    use cgmath::Vector3;

    fn sample_doc() -> AnimationGraphDoc {
        serde_json::from_str::<AnimationGraphDoc>(
            r#"{
                "version": "1.0",
                "name": "player",
                "initial_state": "idle",
                "parameters": [
                    { "name": "speed", "type": "float", "default": 0.0 },
                    { "name": "grounded", "type": "bool", "default": true },
                    { "name": "jump", "type": "trigger" }
                ],
                "states": [
                    { "name": "idle", "blend_tree": { "type": "single", "clip": "idle" } },
                    { "name": "move", "blend_tree": { "type": "blend1d", "parameter": "speed",
                        "entries": [ { "threshold": 0.0, "clip": "idle" }, { "threshold": 2.0, "clip": "run" } ] } },
                    { "name": "air", "blend_tree": { "type": "single", "clip": "idle" } }
                ],
                "transitions": [
                    { "from": "idle", "to": "move", "condition": { "type": "float_greater", "parameter": "speed", "threshold": 0.1 } },
                    { "from": "move", "to": "idle", "condition": { "type": "float_less", "parameter": "speed", "threshold": 0.1 } },
                    { "from": "idle", "to": "air", "condition": { "type": "trigger", "name": "jump" } },
                    { "from": "air", "to": "idle", "duration": 0.1, "condition": { "type": "bool", "parameter": "grounded", "value": true } }
                ]
            }"#,
        )
        .unwrap()
    }

    fn clip(name: &str) -> AnimationClip {
        AnimationClip {
            name: Some(name.to_string()),
            duration: 1.0,
            channels: vec![AnimationChannel {
                name: None,
                target_node: 0,
                property: crate::animation::AnimatedProperty::Translation,
                interpolation: Interpolation::Linear,
                inputs: vec![0.0],
                outputs: AnimationOutputs::Translations(vec![Vector3::new(0.0, 0.0, 0.0)]),
            }],
            markers: vec![],
        }
    }

    #[test]
    fn valid_doc_serializes_roundtrips_and_validates() {
        let doc = sample_doc();
        let issues = doc.validate();
        assert!(
            issues.iter().all(|issue| issue.level != "error"),
            "{issues:?}"
        );
        let json = serde_json::to_string_pretty(&doc).unwrap();
        let decoded: AnimationGraphDoc = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, doc);
        assert_eq!(
            doc.referenced_clips(),
            vec!["idle".to_string(), "run".to_string()]
        );
    }

    #[test]
    fn invalid_docs_report_structural_errors() {
        let mut doc = sample_doc();
        doc.states.push(GraphStateDef {
            name: "idle".into(),
            speed: 1.0,
            blend_tree: GraphBlendTreeDef::Single { clip: "".into() },
        });
        doc.transitions[0].condition = GraphConditionDef::FloatGreater {
            parameter: "grounded".into(),
            threshold: 1.0,
        };
        doc.transitions[1].to = "missing".into();
        doc.states[1].blend_tree = GraphBlendTreeDef::Blend1D {
            parameter: "speed".into(),
            entries: vec![
                GraphBlendEntryDef { threshold: 2.0, clip: "a".into() },
                GraphBlendEntryDef { threshold: 1.0, clip: "b".into() },
            ],
        };
        let messages = doc
            .validate()
            .into_iter()
            .filter(|issue| issue.level == "error")
            .map(|issue| issue.message)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(messages.contains("状态名重复"), "{messages}");
        assert!(messages.contains("blend_tree.clip"), "{messages}");
        assert!(messages.contains("需要 float 参数"), "{messages}");
        assert!(messages.contains("`missing` 不存在"), "{messages}");
        assert!(messages.contains("严格递增"), "{messages}");
    }

    #[test]
    fn to_state_machine_builds_and_runs_transitions() {
        let doc = sample_doc();
        let clips = vec![clip("idle"), clip("run")];
        let mut machine = doc
            .to_state_machine(&["idle".to_string(), "run".to_string()])
            .unwrap();
        assert_eq!(machine.current_state(), "idle");
        let _active = machine.update(0.1, &clips);
        machine.set_float("speed", 1.0);
        let _ = machine.update(0.1, &clips);
        assert!(machine.is_transitioning() || machine.current_state() == "move");

        let mut machine = doc
            .to_state_machine(&["idle".to_string(), "run".to_string()])
            .unwrap();
        machine.trigger("jump");
        let _ = machine.update(0.1, &clips);
        assert!(machine.is_transitioning());
        let _ = machine.update(0.2, &clips);
        assert_eq!(machine.current_state(), "air");

        let err = match doc.to_state_machine(&["idle".to_string()]) {
            Ok(_) => panic!("缺少 run 剪辑必须报错"),
            Err(errors) => errors,
        };
        assert!(err.iter().any(|message| message.contains("run")), "{err:?}");
    }
}
