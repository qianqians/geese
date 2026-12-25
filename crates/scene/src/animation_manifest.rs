//! 动画剪辑 sidecar（`<gltf>.anim.json`）：动画编辑器保存的「文本真源」。
//!
//! 存在 `<model>.anim.json` 时，`scene::import_scene` 会用 sidecar 里的剪辑**整套替换**
//! glTF 自带动画；动画编辑器编辑并保存后，场景预览/`geese run` 下一次导入即可看到变化。
//!
//! JSON 格式：
//! ```json
//! {
//!   "version": "1.0",
//!   "model": "hero.glb",
//!   "clips": [
//!     {
//!       "name": "idle",
//!       "duration": 1.0,
//!       "channels": [
//!         {
//!           "target_node": 2, "target_node_name": "Hips",
//!           "property": "rotation", "interpolation": "linear",
//!           "inputs": [0.0, 1.0],
//!           "outputs": [[0,0,0,1], [0,0.7071,0,0.7071]]
//!         }
//!       ],
//!       "markers": [{ "time": 0.5, "name": "hit" }]
//!     }
//!   ]
//! }
//! ```
//! 输出约定：`translation`/`scale` 每项 `[x,y,z]`；`rotation` 四元数 `[x,y,z,w]`（glTF 顺序）；
//! `cubic_spline` 的 `outputs` 长度是 `inputs` 的 3 倍（in-tangent/value/out-tangent，与 glTF 一致）。

use std::path::{Path, PathBuf};

use avatar::{
    AnimatedProperty, AnimationChannel, AnimationClip, AnimationMarker, AnimationOutputs,
    Interpolation, SceneNode,
};
use cgmath::{Quaternion, Vector3};
use serde::{Deserialize, Serialize};

pub const ANIMATION_SIDECAR_VERSION: &str = "1.0";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnimationSidecar {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub clips: Vec<AnimationClipDef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnimationClipDef {
    pub name: String,
    pub duration: f32,
    #[serde(default)]
    pub channels: Vec<AnimationChannelDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<AnimationMarkerDef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnimationChannelDef {
    /// 可选自定义通道名（动画编辑器填写；不影响采样）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub target_node: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node_name: Option<String>,
    pub property: String,
    #[serde(default = "default_interpolation")]
    pub interpolation: String,
    #[serde(default)]
    pub inputs: Vec<f32>,
    #[serde(default)]
    pub outputs: Vec<Vec<f32>>,
}

fn default_interpolation() -> String {
    "linear".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnimationMarkerDef {
    pub time: f32,
    pub name: String,
}

/// 动画 sidecar 路径：`<gltf>.anim.json`。
pub fn sidecar_path_for(gltf_path: &str) -> PathBuf {
    PathBuf::from(format!("{gltf_path}.anim.json"))
}

fn property_name(property: AnimatedProperty) -> &'static str {
    match property {
        AnimatedProperty::Translation => "translation",
        AnimatedProperty::Rotation => "rotation",
        AnimatedProperty::Scale => "scale",
    }
}

fn parse_property(value: &str) -> Result<AnimatedProperty, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "translation" => Ok(AnimatedProperty::Translation),
        "rotation" => Ok(AnimatedProperty::Rotation),
        "scale" => Ok(AnimatedProperty::Scale),
        other => Err(format!("未知动画通道属性：{other}（可用 translation/rotation/scale）")),
    }
}

fn interpolation_name(interpolation: Interpolation) -> &'static str {
    match interpolation {
        Interpolation::Linear => "linear",
        Interpolation::Step => "step",
        Interpolation::CubicSpline => "cubic_spline",
    }
}

fn parse_interpolation(value: &str) -> Result<Interpolation, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "linear" => Ok(Interpolation::Linear),
        "step" => Ok(Interpolation::Step),
        "cubic_spline" | "cubicspline" => Ok(Interpolation::CubicSpline),
        other => Err(format!(
            "未知插值方式：{other}（可用 linear/step/cubic_spline）"
        )),
    }
}

fn round(value: f32, digits: i32) -> f32 {
    let factor = 10f32.powi(digits);
    let rounded = (value * factor).round() / factor;
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// 把运行时剪辑转成 JSON 文本友好的定义。
pub fn clip_to_def(
    clip: &AnimationClip,
    default_name: &str,
    nodes: Option<&[SceneNode]>,
) -> AnimationClipDef {
    let name = clip
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(default_name)
        .to_string();
    let channels = clip
        .channels
        .iter()
        .map(|channel| {
            let outputs: Vec<Vec<f32>> = match &channel.outputs {
                AnimationOutputs::Translations(values) => values
                    .iter()
                    .map(|v| vec![round(v.x, 5), round(v.y, 5), round(v.z, 5)])
                    .collect(),
                AnimationOutputs::Rotations(values) => values
                    .iter()
                    .map(|q| vec![round(q.v.x, 5), round(q.v.y, 5), round(q.v.z, 5), round(q.s, 5)])
                    .collect(),
                AnimationOutputs::Scales(values) => values
                    .iter()
                    .map(|v| vec![round(v.x, 5), round(v.y, 5), round(v.z, 5)])
                    .collect(),
            };
            AnimationChannelDef {
                name: channel
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string),
                target_node: channel.target_node,
                target_node_name: nodes
                    .and_then(|nodes| nodes.get(channel.target_node))
                    .and_then(|node| node.name.clone()),
                property: property_name(channel.property).to_string(),
                interpolation: interpolation_name(channel.interpolation).to_string(),
                inputs: channel.inputs.iter().map(|time| round(*time, 5)).collect(),
                outputs,
            }
        })
        .collect();
    AnimationClipDef {
        name,
        duration: round(clip.duration, 5),
        channels,
        markers: clip
            .markers
            .iter()
            .map(|marker| AnimationMarkerDef {
                time: round(marker.time, 5),
                name: marker.name.clone(),
            })
            .collect(),
    }
}

impl AnimationClipDef {
    /// 转回运行时剪辑；字段非法（属性/插值未知、inputs/outputs 数量不匹配、非有限数等）报错。
    pub fn to_clip(&self) -> Result<AnimationClip, String> {
        if !self.duration.is_finite() || self.duration < 0.0 {
            return Err(format!("剪辑 `{}` 的 duration 非法：{}", self.name, self.duration));
        }
        if !self.name.trim().is_empty() && self.name.trim() != self.name {
            return Err(format!("剪辑名 `{}` 含首尾空白", self.name));
        }
        let mut channels = Vec::with_capacity(self.channels.len());
        for (index, channel) in self.channels.iter().enumerate() {
            let property = parse_property(&channel.property)
                .map_err(|e| format!("剪辑 `{}` 的 channels[{index}]：{e}", self.name))?;
            let interpolation = parse_interpolation(&channel.interpolation)
                .map_err(|e| format!("剪辑 `{}` 的 channels[{index}]：{e}", self.name))?;
            if channel.inputs.iter().any(|time| !time.is_finite()) {
                return Err(format!("剪辑 `{}` 的 channels[{index}].inputs 含非有限数", self.name));
            }
            for pair in channel.inputs.windows(2) {
                if pair[1] < pair[0] {
                    return Err(format!(
                        "剪辑 `{}` 的 channels[{index}].inputs 必须按时间升序",
                        self.name
                    ));
                }
            }
            let stride = if interpolation == Interpolation::CubicSpline { 3 } else { 1 };
            let expected = channel.inputs.len() * stride;
            if channel.outputs.len() != expected {
                return Err(format!(
                    "剪辑 `{}` 的 channels[{index}]：inputs {} 个（插值 {}）需要 {} 个 outputs，实际 {}",
                    self.name,
                    channel.inputs.len(),
                    channel.interpolation,
                    expected,
                    channel.outputs.len()
                ));
            }
            let mut translations = Vec::new();
            let mut rotations = Vec::new();
            let mut scales = Vec::new();
            for (out_idx, output) in channel.outputs.iter().enumerate() {
                if output.iter().any(|v| !v.is_finite()) {
                    return Err(format!(
                        "剪辑 `{}` 的 channels[{index}].outputs[{out_idx}] 含非有限数",
                        self.name
                    ));
                }
                match property {
                    AnimatedProperty::Translation => {
                        if output.len() != 3 {
                            return Err(format!(
                                "剪辑 `{}` 的 channels[{index}].outputs[{out_idx}] 平移需要 [x,y,z]",
                                self.name
                            ));
                        }
                        translations.push(Vector3::new(output[0], output[1], output[2]));
                    }
                    AnimatedProperty::Scale => {
                        if output.len() != 3 {
                            return Err(format!(
                                "剪辑 `{}` 的 channels[{index}].outputs[{out_idx}] 缩放需要 [x,y,z]",
                                self.name
                            ));
                        }
                        scales.push(Vector3::new(output[0], output[1], output[2]));
                    }
                    AnimatedProperty::Rotation => {
                        if output.len() != 4 {
                            return Err(format!(
                                "剪辑 `{}` 的 channels[{index}].outputs[{out_idx}] 旋转需要四元数 [x,y,z,w]",
                                self.name
                            ));
                        }
                        rotations.push(Quaternion::new(output[3], output[0], output[1], output[2]));
                    }
                }
            }
            let outputs = match property {
                AnimatedProperty::Translation => AnimationOutputs::Translations(translations),
                AnimatedProperty::Rotation => AnimationOutputs::Rotations(rotations),
                AnimatedProperty::Scale => AnimationOutputs::Scales(scales),
            };
            channels.push(AnimationChannel {
                name: channel
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string),
                target_node: channel.target_node,
                property,
                interpolation,
                inputs: channel.inputs.clone(),
                outputs,
            });
        }
        let mut markers = Vec::with_capacity(self.markers.len());
        for (index, marker) in self.markers.iter().enumerate() {
            if !marker.time.is_finite() {
                return Err(format!("剪辑 `{}` 的 markers[{index}].time 非有限", self.name));
            }
            markers.push(AnimationMarker {
                time: marker.time,
                name: marker.name.clone(),
            });
        }
        Ok(AnimationClip {
            name: Some(self.name.clone()),
            duration: self.duration,
            channels,
            markers,
        })
    }
}

impl AnimationSidecar {
    /// 将 sidecar 转为运行时剪辑列表（校验 version 与剪辑名唯一）。
    pub fn to_clips(&self) -> Result<Vec<AnimationClip>, String> {
        if self.version.trim().is_empty() {
            return Err("sidecar 缺少 version".to_string());
        }
        let mut names = std::collections::HashSet::new();
        let mut clips = Vec::with_capacity(self.clips.len());
        for (index, clip) in self.clips.iter().enumerate() {
            let name = if clip.name.trim().is_empty() {
                return Err(format!("clips[{index}] 缺少 name"));
            } else {
                clip.name.trim().to_string()
            };
            if !names.insert(name.clone()) {
                return Err(format!("剪辑名重复：`{name}`"));
            }
            clips.push(clip.to_clip()?);
        }
        Ok(clips)
    }

    /// 从运行时剪辑列表构建 sidecar（默认名 `clip_N`，重名报错）。
    pub fn from_clips(
        model_label: Option<String>,
        clips: &[AnimationClip],
        nodes: Option<&[SceneNode]>,
    ) -> Result<Self, String> {
        let mut names = std::collections::HashSet::new();
        let mut defs = Vec::with_capacity(clips.len());
        for (index, clip) in clips.iter().enumerate() {
            let default_name = format!("clip_{index}");
            let def = clip_to_def(clip, &default_name, nodes);
            if !names.insert(def.name.clone()) {
                return Err(format!(
                    "剪辑名重复：`{}`（先改名再保存 sidecar）",
                    def.name
                ));
            }
            defs.push(def);
        }
        Ok(Self {
            version: ANIMATION_SIDECAR_VERSION.to_string(),
            model: model_label,
            clips: defs,
        })
    }
}

/// 读取 sidecar 文件。
pub fn load_sidecar(path: &Path) -> Result<AnimationSidecar, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    serde_json::from_str::<AnimationSidecar>(&text)
        .map_err(|e| format!("解析 {} 失败：{e}", path.display()))
}

/// 保存 sidecar 到 `<model_path>.anim.json`（2 空格 pretty + 末尾换行）。
pub fn save_sidecar(
    model_path: &Path,
    clips: &[AnimationClip],
    nodes: Option<&[SceneNode]>,
) -> Result<PathBuf, String> {
    let model_label = model_path
        .file_name()
        .map(|name| name.to_string_lossy().to_string());
    let sidecar = AnimationSidecar::from_clips(model_label, clips, nodes)?;
    let text = serde_json::to_string_pretty(&sidecar)
        .map_err(|e| format!("序列化 sidecar 失败：{e}"))?
        + "\n";
    let path = sidecar_path_for(&model_path.to_string_lossy());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建 {} 失败：{e}", parent.display()))?;
    }
    std::fs::write(&path, text).map_err(|e| format!("写入 {} 失败：{e}", path.display()))?;
    Ok(path)
}

/// 导入 glTF 时应用相邻的 `<gltf>.anim.json`：存在则整套替换 animations，不存在返回 false。
pub fn apply_sidecar_from_path(
    gltf_path: &str,
    animations: &mut Vec<AnimationClip>,
) -> Result<bool, String> {
    let sidecar_path = sidecar_path_for(gltf_path);
    if !sidecar_path.is_file() {
        return Ok(false);
    }
    let sidecar = load_sidecar(&sidecar_path)?;
    let clips = sidecar
        .to_clips()
        .map_err(|e| format!("{}：{e}", sidecar_path.display()))?;
    *animations = clips;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_clip() -> AnimationClip {
        AnimationClip {
            name: Some("idle".into()),
            duration: 1.0,
            channels: vec![
                AnimationChannel {
                    name: Some("move_x".into()),
                    target_node: 1,
                    property: AnimatedProperty::Translation,
                    interpolation: Interpolation::Linear,
                    inputs: vec![0.0, 1.0],
                    outputs: AnimationOutputs::Translations(vec![
                        Vector3::new(0.0, 0.0, 0.0),
                        Vector3::new(0.0, 1.0, 0.0),
                    ]),
                },
                AnimationChannel {
                    name: None,
                    target_node: 2,
                    property: AnimatedProperty::Rotation,
                    interpolation: Interpolation::Step,
                    inputs: vec![0.0, 0.5],
                    outputs: AnimationOutputs::Rotations(vec![
                        Quaternion::new(1.0, 0.0, 0.0, 0.0),
                        Quaternion::new(0.7071, 0.0, 0.7071, 0.0),
                    ]),
                },
            ],
            markers: vec![AnimationMarker {
                time: 0.25,
                name: "footstep".into(),
            }],
        }
    }

    #[test]
    fn clip_roundtrips_through_sidecar_definition() {
        let clip = sample_clip();
        let def = clip_to_def(&clip, "clip_0", None);
        assert_eq!(def.name, "idle");
        assert_eq!(def.channels[0].name.as_deref(), Some("move_x"));
        assert_eq!(def.channels[0].property, "translation");
        assert_eq!(def.channels[1].property, "rotation");
        assert_eq!(def.channels[1].interpolation, "step");
        let json = serde_json::to_string_pretty(&def).unwrap();
        let restored_def: AnimationClipDef = serde_json::from_str(&json).unwrap();
        let restored = restored_def.to_clip().unwrap();
        assert_eq!(restored.duration, 1.0);
        assert_eq!(restored.channels.len(), 2);
        assert_eq!(restored.channels[0].name.as_deref(), Some("move_x"));
        assert_eq!(restored.channels[1].name, None);
        assert_eq!(restored.channels[0].inputs, vec![0.0, 1.0]);
        match &restored.channels[1].outputs {
            AnimationOutputs::Rotations(values) => {
                assert!((values[1].s - 0.7071).abs() < 1e-4);
                assert!((values[1].v.y - 0.7071).abs() < 1e-4);
            }
            _ => panic!("rotation outputs expected"),
        }
        assert_eq!(restored.markers.len(), 1);
        assert_eq!(restored.markers[0].name, "footstep");
        // 旋转输出按 [x,y,z,w] 存
        assert_eq!(def.channels[1].outputs[1].len(), 4);
        assert!((def.channels[1].outputs[1][3] - 0.7071).abs() < 1e-4);
    }

    #[test]
    fn sidecar_rejects_malformed_channels_and_duplicate_clip_names() {
        let mut def = clip_to_def(&sample_clip(), "clip_0", None);
        def.channels[0].outputs.pop();
        let err = def.to_clip().unwrap_err();
        assert!(err.contains("outputs"), "{err}");

        let mut bad_property = clip_to_def(&sample_clip(), "clip_0", None);
        bad_property.channels[0].property = "opacity".into();
        assert!(bad_property.to_clip().unwrap_err().contains("属性"));

        let mut sidecar = AnimationSidecar {
            version: "1.0".into(),
            model: None,
            clips: vec![
                clip_to_def(&sample_clip(), "clip_0", None),
                clip_to_def(&sample_clip(), "clip_1", None),
            ],
        };
        assert!(sidecar.to_clips().is_err(), "重名剪辑应被拒绝");
        sidecar.clips[1].name = "walk".into();
        let clips = sidecar.to_clips().unwrap();
        assert_eq!(clips.len(), 2);
    }

    #[test]
    fn sidecar_channel_name_is_optional_and_normalized() {
        let json = r#"{
            "version": "1.0",
            "clips": [
                {
                    "name": "walk",
                    "duration": 1.0,
                    "channels": [
                        { "target_node": 0, "property": "translation", "inputs": [0.0, 1.0],
                          "outputs": [[0,0,0], [1,0,0]] },
                        { "name": "  custom  ", "target_node": 0, "property": "scale",
                          "inputs": [0.0], "outputs": [[1,1,1]] }
                    ]
                }
            ]
        }"#;
        let sidecar: AnimationSidecar = serde_json::from_str(json).unwrap();
        let clips = sidecar.to_clips().unwrap();
        assert_eq!(clips[0].channels[0].name, None, "旧 sidecar 无 name 字段");
        assert_eq!(clips[0].channels[1].name.as_deref(), Some("custom"));

        // 空白 name 归一为 None
        let mut def = clip_to_def(&sample_clip(), "clip_0", None);
        def.channels[0].name = Some("   ".into());
        let clip = def.to_clip().unwrap();
        assert_eq!(clip.channels[0].name, None);
    }

    #[test]
    fn save_load_and_apply_sidecar_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "geese-animation-sidecar-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model_path = dir.join("hero.glb");
        std::fs::write(&model_path, "dummy").unwrap();
        let clip = sample_clip();
        let sidecar_path = save_sidecar(&model_path, &[clip.clone()], None).unwrap();
        assert!(sidecar_path.exists());
        assert!(sidecar_path.to_string_lossy().ends_with(".glb.anim.json"));

        let mut animations = vec![AnimationClip {
            name: Some("old".into()),
            duration: 0.1,
            channels: vec![],
            markers: vec![],
        }];
        let applied = apply_sidecar_from_path(&model_path.to_string_lossy(), &mut animations).unwrap();
        assert!(applied);
        assert_eq!(animations.len(), 1);
        assert_eq!(animations[0].name.as_deref(), Some("idle"));

        // 没有 sidecar 的模型不替换动画
        let other = dir.join("other.glb");
        std::fs::write(&other, "dummy").unwrap();
        let mut untouched = vec![clip];
        assert!(!apply_sidecar_from_path(&other.to_string_lossy(), &mut untouched).unwrap());
        assert_eq!(untouched.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
