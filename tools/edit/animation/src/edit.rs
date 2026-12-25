//! 动画剪辑编辑的纯逻辑：剪辑增删/改名/裁剪/拼接、关键帧增删改、事件标记。
//!
//! 直接操作 `avatar::AnimationClip`（不依赖 egui/渲染），便于单测与在 `LoadedModel` 里复用。

use avatar::{
    AnimatedProperty, AnimationChannel, AnimationClip, AnimationMarker, AnimationOutputs,
    Interpolation, Transform, sample_indices, sample_quat, sample_vec3,
};
use cgmath::{Quaternion, Vector3};

pub fn property_label(property: AnimatedProperty) -> &'static str {
    match property {
        AnimatedProperty::Translation => "translation",
        AnimatedProperty::Rotation => "rotation",
        AnimatedProperty::Scale => "scale",
    }
}

/// 展示用剪辑名（无名剪辑退化为 `clip_{index}`）。
pub fn clip_name(clip: &AnimationClip, index: usize) -> String {
    clip.name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("clip_{index}"))
}

/// 在现有剪辑名里生成不重复的名字（`name`、`name_2`、…）。
pub fn unique_clip_name(clips: &[AnimationClip], base: &str) -> String {
    let base = base.trim();
    let base = if base.is_empty() { "clip" } else { base };
    let existing: Vec<String> = clips
        .iter()
        .enumerate()
        .map(|(index, clip)| clip_name(clip, index))
        .collect();
    if !existing.iter().any(|name| name == base) {
        return base.to_string();
    }
    for suffix in 2.. {
        let candidate = format!("{base}_{suffix}");
        if !existing.iter().any(|name| name == &candidate) {
            return candidate;
        }
    }
    base.to_string()
}

/// 新建空白剪辑并追加到末尾，返回新下标。
pub fn add_blank_clip(clips: &mut Vec<AnimationClip>, base_name: &str) -> usize {
    let name = unique_clip_name(clips, base_name);
    clips.push(AnimationClip {
        name: Some(name),
        duration: 1.0,
        channels: Vec::new(),
        markers: Vec::new(),
    });
    clips.len() - 1
}

/// 复制剪辑并追加到末尾，返回新下标；下标越界返回 None。
pub fn duplicate_clip(clips: &mut Vec<AnimationClip>, index: usize) -> Option<usize> {
    let mut copy = clips.get(index)?.clone();
    let base = format!("{}_copy", clip_name(&copy, index));
    copy.name = Some(unique_clip_name(clips, &base));
    clips.push(copy);
    Some(clips.len() - 1)
}

/// 删除剪辑（至少保留一个）；成功返回 true。
pub fn delete_clip(clips: &mut Vec<AnimationClip>, index: usize) -> bool {
    if clips.len() <= 1 || index >= clips.len() {
        return false;
    }
    clips.remove(index);
    true
}

/// 重命名剪辑（拒绝空名）。
pub fn rename_clip(clip: &mut AnimationClip, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("剪辑名不能为空".to_string());
    }
    clip.name = Some(name.to_string());
    Ok(())
}

/// 设置剪辑时长（必须为有限正数）。
pub fn set_duration(clip: &mut AnimationClip, duration: f32) -> Result<(), String> {
    if !duration.is_finite() || duration <= 0.0 {
        return Err(format!("剪辑时长必须大于 0：{duration}"));
    }
    clip.duration = duration;
    Ok(())
}

fn channel_stride(interpolation: Interpolation) -> usize {
    if interpolation == Interpolation::CubicSpline {
        3
    } else {
        1
    }
}

fn default_value(property: AnimatedProperty) -> Vec<f32> {
    match property {
        AnimatedProperty::Translation => vec![0.0, 0.0, 0.0],
        AnimatedProperty::Rotation => vec![0.0, 0.0, 0.0, 1.0],
        AnimatedProperty::Scale => vec![1.0, 1.0, 1.0],
    }
}

/// 在剪辑里查找同目标节点 + 同属性的已有通道。
pub fn find_channel(
    clip: &AnimationClip,
    target_node: usize,
    property: AnimatedProperty,
) -> Option<usize> {
    clip.channels.iter().position(|channel| {
        channel.target_node == target_node && channel.property == property
    })
}

/// 取节点当前局部变换在某个属性上的值（rotation 为四元数 `[x,y,z,w]`）；
/// 没有节点变换时退回属性默认值（平移/缩放 0 / 1，旋转单位四元数）。
pub fn pose_value(property: AnimatedProperty, transform: Option<&Transform>) -> Vec<f32> {
    let Some(transform) = transform else {
        return default_value(property);
    };
    match property {
        AnimatedProperty::Translation => vec![
            transform.translation.x,
            transform.translation.y,
            transform.translation.z,
        ],
        AnimatedProperty::Rotation => vec![
            transform.rotation.v.x,
            transform.rotation.v.y,
            transform.rotation.v.z,
            transform.rotation.s,
        ],
        AnimatedProperty::Scale => vec![transform.scale.x, transform.scale.y, transform.scale.z],
    }
}

/// 新建通道：追加一个以 `time = 0` 为唯一关键帧的通道；同节点 + 同属性已存在时拒绝。
/// `initial_value` 为属性关键帧值（平移/缩放 `[x,y,z]`，旋转 `[x,y,z,w]`）。
pub fn add_channel(
    clip: &mut AnimationClip,
    target_node: usize,
    property: AnimatedProperty,
    interpolation: Interpolation,
    initial_value: &[f32],
) -> Result<usize, String> {
    if let Some(existing) = find_channel(clip, target_node, property) {
        return Err(format!(
            "节点 #{target_node} 已有 {} 通道（下标 {existing}），不能重复新建",
            property_label(property)
        ));
    }
    if initial_value.iter().any(|value| !value.is_finite()) {
        return Err("初始关键帧值必须为有限数".to_string());
    }
    let outputs = match property {
        AnimatedProperty::Translation => {
            if initial_value.len() != 3 {
                return Err("平移关键帧需要 3 个分量 [x,y,z]".to_string());
            }
            let value = Vector3::new(initial_value[0], initial_value[1], initial_value[2]);
            let zero = Vector3::new(0.0, 0.0, 0.0);
            AnimationOutputs::Translations(if interpolation == Interpolation::CubicSpline {
                vec![zero, value, zero]
            } else {
                vec![value]
            })
        }
        AnimatedProperty::Scale => {
            if initial_value.len() != 3 {
                return Err("缩放关键帧需要 3 个分量 [x,y,z]".to_string());
            }
            let value = Vector3::new(initial_value[0], initial_value[1], initial_value[2]);
            let zero = Vector3::new(0.0, 0.0, 0.0);
            AnimationOutputs::Scales(if interpolation == Interpolation::CubicSpline {
                vec![zero, value, zero]
            } else {
                vec![value]
            })
        }
        AnimatedProperty::Rotation => {
            if initial_value.len() != 4 {
                return Err("旋转关键帧需要 4 个分量 [x,y,z,w]".to_string());
            }
            let value = Quaternion::new(
                initial_value[3],
                initial_value[0],
                initial_value[1],
                initial_value[2],
            );
            let identity = Quaternion::new(1.0, 0.0, 0.0, 0.0);
            AnimationOutputs::Rotations(if interpolation == Interpolation::CubicSpline {
                vec![identity, value, identity]
            } else {
                vec![value]
            })
        }
    };
    clip.channels.push(AnimationChannel {
        name: None,
        target_node,
        property,
        interpolation,
        inputs: vec![0.0],
        outputs,
    });
    Ok(clip.channels.len() - 1)
}

/// 删除整个通道（含其关键帧）；下标越界返回 false。
pub fn delete_channel(clip: &mut AnimationClip, index: usize) -> bool {
    if index >= clip.channels.len() {
        return false;
    }
    clip.channels.remove(index);
    true
}

/// 读取关键帧的「值」向量（translation/scale 3 个分量，rotation [x,y,z,w] 4 个分量）。
/// CubicSpline 取每个 key 的 value token（中间那个）。
pub fn key_value(channel: &AnimationChannel, key_index: usize) -> Option<Vec<f32>> {
    if key_index >= channel.inputs.len() {
        return None;
    }
    let raw_index = key_index * channel_stride(channel.interpolation)
        + if channel.interpolation == Interpolation::CubicSpline { 1 } else { 0 };
    match &channel.outputs {
        AnimationOutputs::Translations(values) => {
            let value = values.get(raw_index)?;
            Some(vec![value.x, value.y, value.z])
        }
        AnimationOutputs::Rotations(values) => {
            let q = values.get(raw_index)?;
            Some(vec![q.v.x, q.v.y, q.v.z, q.s])
        }
        AnimationOutputs::Scales(values) => {
            let value = values.get(raw_index)?;
            Some(vec![value.x, value.y, value.z])
        }
    }
}

/// 在当前通道上按时间采样出值向量（空通道返回属性默认值）。
pub fn sample_channel_value(channel: &AnimationChannel, time: f32) -> Vec<f32> {
    if channel.inputs.is_empty() {
        return default_value(channel.property);
    }
    let (left, right, factor, interval) =
        sample_indices(&channel.inputs, time, channel.interpolation);
    match (&channel.property, &channel.outputs) {
        (AnimatedProperty::Translation, AnimationOutputs::Translations(_))
        | (AnimatedProperty::Scale, AnimationOutputs::Scales(_)) => {
            let v = sample_vec3(
                &channel.outputs,
                left,
                right,
                factor,
                interval,
                channel.interpolation,
            );
            vec![v.x, v.y, v.z]
        }
        (AnimatedProperty::Rotation, AnimationOutputs::Rotations(_)) => {
            let q = sample_quat(
                &channel.outputs,
                left,
                right,
                factor,
                interval,
                channel.interpolation,
            );
            vec![q.v.x, q.v.y, q.v.z, q.s]
        }
        _ => default_value(channel.property),
    }
}

/// 修改关键帧值（CubicSpline 只改 value token，切线保持）。
pub fn set_key_value(
    channel: &mut AnimationChannel,
    key_index: usize,
    values: &[f32],
) -> Result<(), String> {
    if key_index >= channel.inputs.len() {
        return Err(format!("关键帧下标 {key_index} 越界"));
    }
    if values.iter().any(|value| !value.is_finite()) {
        return Err("关键帧值必须为有限数".to_string());
    }
    let stride = channel_stride(channel.interpolation);
    let raw_index = key_index * stride
        + if channel.interpolation == Interpolation::CubicSpline { 1 } else { 0 };
    match &mut channel.outputs {
        AnimationOutputs::Translations(buffer) => {
            if values.len() != 3 {
                return Err("平移关键帧需要 3 个分量 [x,y,z]".to_string());
            }
            let slot = buffer
                .get_mut(raw_index)
                .ok_or_else(|| "关键帧输出越界".to_string())?;
            *slot = Vector3::new(values[0], values[1], values[2]);
        }
        AnimationOutputs::Scales(buffer) => {
            if values.len() != 3 {
                return Err("缩放关键帧需要 3 个分量 [x,y,z]".to_string());
            }
            let slot = buffer
                .get_mut(raw_index)
                .ok_or_else(|| "关键帧输出越界".to_string())?;
            *slot = Vector3::new(values[0], values[1], values[2]);
        }
        AnimationOutputs::Rotations(buffer) => {
            if values.len() != 4 {
                return Err("旋转关键帧需要 4 个分量 [x,y,z,w]".to_string());
            }
            let slot = buffer
                .get_mut(raw_index)
                .ok_or_else(|| "关键帧输出越界".to_string())?;
            *slot = Quaternion::new(values[3], values[0], values[1], values[2]);
        }
    }
    Ok(())
}

/// 插入关键帧（按时间排序）；同时间点则更新值。返回关键帧下标。
pub fn insert_key(
    channel: &mut AnimationChannel,
    time: f32,
    value: Option<&[f32]>,
) -> Result<usize, String> {
    if !time.is_finite() || time < 0.0 {
        return Err(format!("关键帧时间必须是非负有限数：{time}"));
    }
    let fallback = sample_channel_value(channel, time);
    let values: Vec<f32> = match value {
        Some(values) => values.to_vec(),
        None => fallback,
    };
    if values.iter().any(|v| !v.is_finite()) {
        return Err("关键帧值必须为有限数".to_string());
    }
    // 同时间点（误差 1e-5 内）直接覆盖
    if let Some(pos) = channel
        .inputs
        .iter()
        .position(|existing| (existing - time).abs() < 1e-5)
    {
        set_key_value(channel, pos, &values)?;
        return Ok(pos);
    }
    let position = channel
        .inputs
        .iter()
        .position(|existing| *existing > time)
        .unwrap_or(channel.inputs.len());
    let stride = channel_stride(channel.interpolation);
    match &mut channel.outputs {
        AnimationOutputs::Translations(buffer) => {
            if values.len() != 3 {
                return Err("平移关键帧需要 3 个分量 [x,y,z]".to_string());
            }
            let v = Vector3::new(values[0], values[1], values[2]);
            let base = position * stride;
            for _ in 0..stride {
                buffer.insert(base, v);
            }
        }
        AnimationOutputs::Scales(buffer) => {
            if values.len() != 3 {
                return Err("缩放关键帧需要 3 个分量 [x,y,z]".to_string());
            }
            let v = Vector3::new(values[0], values[1], values[2]);
            let base = position * stride;
            for _ in 0..stride {
                buffer.insert(base, v);
            }
        }
        AnimationOutputs::Rotations(buffer) => {
            if values.len() != 4 {
                return Err("旋转关键帧需要 4 个分量 [x,y,z,w]".to_string());
            }
            let q = Quaternion::new(values[3], values[0], values[1], values[2]);
            let base = position * stride;
            for _ in 0..stride {
                buffer.insert(base, q);
            }
        }
    }
    channel.inputs.insert(position, time);
    Ok(position)
}

/// 删除关键帧；返回是否删除成功。
pub fn remove_key(channel: &mut AnimationChannel, key_index: usize) -> bool {
    if key_index >= channel.inputs.len() {
        return false;
    }
    let stride = channel_stride(channel.interpolation);
    let start = key_index * stride;
    match &mut channel.outputs {
        AnimationOutputs::Translations(buffer) => {
            if start + stride <= buffer.len() {
                buffer.drain(start..start + stride);
            }
        }
        AnimationOutputs::Scales(buffer) => {
            if start + stride <= buffer.len() {
                buffer.drain(start..start + stride);
            }
        }
        AnimationOutputs::Rotations(buffer) => {
            if start + stride <= buffer.len() {
                buffer.drain(start..start + stride);
            }
        }
    }
    channel.inputs.remove(key_index);
    true
}

/// 修改关键帧时间并保持时间升序（输出块随 key 一起移动）。
pub fn set_key_time(channel: &mut AnimationChannel, key_index: usize, time: f32) -> Result<(), String> {
    if key_index >= channel.inputs.len() {
        return Err(format!("关键帧下标 {key_index} 越界"));
    }
    if !time.is_finite() || time < 0.0 {
        return Err(format!("关键帧时间必须是非负有限数：{time}"));
    }
    channel.inputs[key_index] = time;
    let stride = channel_stride(channel.interpolation);
    let count = channel.inputs.len();
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|a, b| {
        channel.inputs[*a]
            .partial_cmp(&channel.inputs[*b])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let new_inputs: Vec<f32> = order.iter().map(|index| channel.inputs[*index]).collect();
    match &mut channel.outputs {
        AnimationOutputs::Translations(buffer) => {
            let mut new_buffer = Vec::with_capacity(buffer.len());
            for index in &order {
                let start = index * stride;
                if start + stride <= buffer.len() {
                    new_buffer.extend_from_slice(&buffer[start..start + stride]);
                }
            }
            *buffer = new_buffer;
        }
        AnimationOutputs::Scales(buffer) => {
            let mut new_buffer = Vec::with_capacity(buffer.len());
            for index in &order {
                let start = index * stride;
                if start + stride <= buffer.len() {
                    new_buffer.extend_from_slice(&buffer[start..start + stride]);
                }
            }
            *buffer = new_buffer;
        }
        AnimationOutputs::Rotations(buffer) => {
            let mut new_buffer = Vec::with_capacity(buffer.len());
            for index in &order {
                let start = index * stride;
                if start + stride <= buffer.len() {
                    new_buffer.extend_from_slice(&buffer[start..start + stride]);
                }
            }
            *buffer = new_buffer;
        }
    }
    channel.inputs = new_inputs;
    Ok(())
}

/// 修改通道插值方式；Linear↔Step 直接改，涉及 CubicSpline 时做输出展开/收缩（切线置零）。
pub fn set_interpolation(channel: &mut AnimationChannel, interpolation: Interpolation) -> Result<(), String> {
    if channel.interpolation == interpolation {
        return Ok(());
    }
    let from_cubic = channel.interpolation == Interpolation::CubicSpline;
    let to_cubic = interpolation == Interpolation::CubicSpline;
    if from_cubic == to_cubic {
        channel.interpolation = interpolation;
        return Ok(());
    }
    let count = channel.inputs.len();
    let values: Vec<Vec<f32>> = (0..count)
        .filter_map(|index| key_value(channel, index))
        .collect();
    let outputs = match channel.property {
        AnimatedProperty::Translation => {
            let mut out = Vec::new();
            for value in &values {
                if value.len() != 3 {
                    return Err("平移关键帧需要 3 个分量 [x,y,z]".into());
                }
                let v = Vector3::new(value[0], value[1], value[2]);
                if to_cubic {
                    out.extend([Vector3::new(0.0, 0.0, 0.0), v, Vector3::new(0.0, 0.0, 0.0)]);
                } else {
                    out.push(v);
                }
            }
            AnimationOutputs::Translations(out)
        }
        AnimatedProperty::Scale => {
            let mut out = Vec::new();
            for value in &values {
                if value.len() != 3 {
                    return Err("缩放关键帧需要 3 个分量 [x,y,z]".into());
                }
                let v = Vector3::new(value[0], value[1], value[2]);
                if to_cubic {
                    out.extend([Vector3::new(0.0, 0.0, 0.0), v, Vector3::new(0.0, 0.0, 0.0)]);
                } else {
                    out.push(v);
                }
            }
            AnimationOutputs::Scales(out)
        }
        AnimatedProperty::Rotation => {
            let mut out = Vec::new();
            for value in &values {
                if value.len() != 4 {
                    return Err("旋转关键帧需要 4 个分量 [x,y,z,w]".into());
                }
                let q = Quaternion::new(value[3], value[0], value[1], value[2]);
                if to_cubic {
                    out.extend([
                        Quaternion::new(1.0, 0.0, 0.0, 0.0),
                        q,
                        Quaternion::new(1.0, 0.0, 0.0, 0.0),
                    ]);
                } else {
                    out.push(q);
                }
            }
            AnimationOutputs::Rotations(out)
        }
    };
    channel.outputs = outputs;
    channel.interpolation = interpolation;
    Ok(())
}

/// 裁剪剪辑到 `[start, end]`（秒）。Linear/Step 在边界采样并补关键帧；CubicSpline 保留范围内原关键帧。
pub fn trim_clip(clip: &AnimationClip, start: f32, end: f32) -> Result<AnimationClip, String> {
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
        return Err(format!("裁剪区间非法：start={start}, end={end}"));
    }
    if start >= clip.duration {
        return Err(format!("裁剪起点 {start} 超出剪辑时长 {}", clip.duration));
    }
    let end = end.min(clip.duration);
    let mut channels = Vec::new();
    for channel in &clip.channels {
        if channel.inputs.is_empty() {
            channels.push(channel.clone());
            continue;
        }
        if channel.interpolation == Interpolation::CubicSpline {
            let stride = 3;
            let raw = outputs_to_vecs(channel.property, &channel.outputs);
            let mut new_inputs = Vec::new();
            let mut new_raw: Vec<Vec<f32>> = Vec::new();
            for (idx, time) in channel.inputs.iter().enumerate() {
                if *time >= start && *time <= end {
                    new_inputs.push(*time - start);
                    let base = idx * stride;
                    if base + stride <= raw.len() {
                        new_raw.extend_from_slice(&raw[base..base + stride]);
                    }
                }
            }
            if new_inputs.is_empty() {
                continue;
            }
            channels.push(AnimationChannel {
                name: channel.name.clone(),
                target_node: channel.target_node,
                property: channel.property,
                interpolation: channel.interpolation,
                inputs: new_inputs,
                outputs: vecs_to_outputs(channel.property, &new_raw)?,
            });
        } else {
            let mut times = vec![start];
            for time in &channel.inputs {
                if *time > start + 1e-5 && *time < end - 1e-5 {
                    times.push(*time);
                }
            }
            if end > start + 1e-5 {
                times.push(end);
            }
            // 去重并排序
            times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            times.dedup_by(|a, b| (*a - *b).abs() < 1e-5);
            let mut new_inputs = Vec::with_capacity(times.len());
            let mut new_values = Vec::with_capacity(times.len());
            for time in times {
                new_inputs.push(time - start);
                new_values.push(sample_channel_value(channel, time));
            }
            channels.push(AnimationChannel {
                name: channel.name.clone(),
                target_node: channel.target_node,
                property: channel.property,
                interpolation: channel.interpolation,
                inputs: new_inputs,
                outputs: values_to_outputs(channel.property, &new_values)?,
            });
        }
    }
    let markers = clip
        .markers
        .iter()
        .filter(|marker| marker.time >= start && marker.time <= end)
        .map(|marker| AnimationMarker {
            time: marker.time - start,
            name: marker.name.clone(),
        })
        .collect();
    Ok(AnimationClip {
        name: clip.name.clone(),
        duration: end - start,
        channels,
        markers,
    })
}

fn outputs_to_vecs(property: AnimatedProperty, outputs: &AnimationOutputs) -> Vec<Vec<f32>> {
    match (property, outputs) {
        (AnimatedProperty::Translation, AnimationOutputs::Translations(values))
        | (AnimatedProperty::Scale, AnimationOutputs::Scales(values)) => values
            .iter()
            .map(|v| vec![v.x, v.y, v.z])
            .collect(),
        (AnimatedProperty::Rotation, AnimationOutputs::Rotations(values)) => values
            .iter()
            .map(|q| vec![q.v.x, q.v.y, q.v.z, q.s])
            .collect(),
        _ => Vec::new(),
    }
}

fn vecs_to_outputs(property: AnimatedProperty, values: &[Vec<f32>]) -> Result<AnimationOutputs, String> {
    match property {
        AnimatedProperty::Translation => {
            let mut out = Vec::new();
            for value in values {
                if value.len() != 3 {
                    return Err("平移关键帧需要 3 个分量".into());
                }
                out.push(Vector3::new(value[0], value[1], value[2]));
            }
            Ok(AnimationOutputs::Translations(out))
        }
        AnimatedProperty::Scale => {
            let mut out = Vec::new();
            for value in values {
                if value.len() != 3 {
                    return Err("缩放关键帧需要 3 个分量".into());
                }
                out.push(Vector3::new(value[0], value[1], value[2]));
            }
            Ok(AnimationOutputs::Scales(out))
        }
        AnimatedProperty::Rotation => {
            let mut out = Vec::new();
            for value in values {
                if value.len() != 4 {
                    return Err("旋转关键帧需要 4 个分量".into());
                }
                out.push(Quaternion::new(value[3], value[0], value[1], value[2]));
            }
            Ok(AnimationOutputs::Rotations(out))
        }
    }
}

fn values_to_outputs(property: AnimatedProperty, values: &[Vec<f32>]) -> Result<AnimationOutputs, String> {
    match property {
        AnimatedProperty::Translation => {
            let mut out = Vec::new();
            for value in values {
                if value.len() != 3 {
                    return Err("平移关键帧需要 3 个分量".into());
                }
                out.push(Vector3::new(value[0], value[1], value[2]));
            }
            Ok(AnimationOutputs::Translations(out))
        }
        AnimatedProperty::Scale => {
            let mut out = Vec::new();
            for value in values {
                if value.len() != 3 {
                    return Err("缩放关键帧需要 3 个分量".into());
                }
                out.push(Vector3::new(value[0], value[1], value[2]));
            }
            Ok(AnimationOutputs::Scales(out))
        }
        AnimatedProperty::Rotation => {
            let mut out = Vec::new();
            for value in values {
                if value.len() != 4 {
                    return Err("旋转关键帧需要 4 个分量".into());
                }
                out.push(Quaternion::new(value[3], value[0], value[1], value[2]));
            }
            Ok(AnimationOutputs::Rotations(out))
        }
    }
}

/// 拼接两个剪辑：`second` 接在 `first` 之后；相同 (target_node, property, interpolation) 通道合并。
pub fn concatenate(first: &AnimationClip, second: &AnimationClip, name: &str) -> AnimationClip {
    let offset = first.duration;
    let mut channels = first.channels.clone();
    for channel in &second.channels {
        let mut shifted = channel.clone();
        for time in &mut shifted.inputs {
            *time += offset;
        }
        if let Some(existing) = channels.iter_mut().find(|candidate| {
            candidate.target_node == shifted.target_node
                && candidate.property == shifted.property
                && candidate.interpolation == shifted.interpolation
        }) {
            if existing.name.is_none() {
                existing.name = shifted.name.clone();
            }
            existing.inputs.extend(shifted.inputs);
            match (&mut existing.outputs, &shifted.outputs) {
                (AnimationOutputs::Translations(a), AnimationOutputs::Translations(b)) => {
                    a.extend(b.iter().copied())
                }
                (AnimationOutputs::Scales(a), AnimationOutputs::Scales(b)) => {
                    a.extend(b.iter().copied())
                }
                (AnimationOutputs::Rotations(a), AnimationOutputs::Rotations(b)) => {
                    a.extend(b.iter().copied())
                }
                _ => {}
            }
            let mut order: Vec<usize> = (0..existing.inputs.len()).collect();
            order.sort_by(|a, b| {
                existing.inputs[*a]
                    .partial_cmp(&existing.inputs[*b])
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            let stride = channel_stride(existing.interpolation);
            let new_inputs: Vec<f32> = order.iter().map(|index| existing.inputs[*index]).collect();
            match &mut existing.outputs {
                AnimationOutputs::Translations(buffer) => {
                    let mut out = Vec::new();
                    for index in order {
                        out.extend_from_slice(&buffer[index * stride..(index + 1) * stride]);
                    }
                    *buffer = out;
                }
                AnimationOutputs::Scales(buffer) => {
                    let mut out = Vec::new();
                    for index in order {
                        out.extend_from_slice(&buffer[index * stride..(index + 1) * stride]);
                    }
                    *buffer = out;
                }
                AnimationOutputs::Rotations(buffer) => {
                    let mut out = Vec::new();
                    for index in order {
                        out.extend_from_slice(&buffer[index * stride..(index + 1) * stride]);
                    }
                    *buffer = out;
                }
            }
            existing.inputs = new_inputs;
        } else {
            channels.push(shifted);
        }
    }
    let mut markers = first.markers.clone();
    markers.extend(second.markers.iter().map(|marker| AnimationMarker {
        time: marker.time + offset,
        name: marker.name.clone(),
    }));
    markers.sort_by(|a, b| a.time.partial_cmp(&b.time).unwrap_or(std::cmp::Ordering::Equal));
    AnimationClip {
        name: Some(name.to_string()),
        duration: first.duration + second.duration,
        channels,
        markers,
    }
}

/// 把 `second_index` 拼接到 `first_index` 之后，作为新剪辑追加；返回新下标。
pub fn join_clips(
    clips: &mut Vec<AnimationClip>,
    first_index: usize,
    second_index: usize,
    base_name: &str,
) -> Result<usize, String> {
    if first_index >= clips.len() || second_index >= clips.len() {
        return Err("拼接的剪辑下标越界".to_string());
    }
    if first_index == second_index {
        return Err("不能把剪辑与自身拼接".to_string());
    }
    let name = unique_clip_name(clips, base_name);
    let joined = concatenate(&clips[first_index], &clips[second_index], &name);
    clips.push(joined);
    Ok(clips.len() - 1)
}

// ── 事件标记 ──

pub fn add_marker(clip: &mut AnimationClip, time: f32, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("事件标记名不能为空".to_string());
    }
    if !time.is_finite() || time < 0.0 {
        return Err(format!("事件时间必须是非负有限数：{time}"));
    }
    clip.markers.push(AnimationMarker {
        time,
        name: name.to_string(),
    });
    clip.markers
        .sort_by(|a, b| a.time.partial_cmp(&b.time).unwrap_or(std::cmp::Ordering::Equal));
    Ok(())
}

pub fn remove_marker(clip: &mut AnimationClip, index: usize) -> bool {
    if index >= clip.markers.len() {
        return false;
    }
    clip.markers.remove(index);
    true
}

pub fn set_marker(clip: &mut AnimationClip, index: usize, time: f32, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("事件标记名不能为空".to_string());
    }
    if !time.is_finite() || time < 0.0 {
        return Err(format!("事件时间必须是非负有限数：{time}"));
    }
    let marker = clip
        .markers
        .get_mut(index)
        .ok_or_else(|| format!("事件下标 {index} 越界"))?;
    marker.time = time;
    marker.name = name.to_string();
    clip.markers
        .sort_by(|a, b| a.time.partial_cmp(&b.time).unwrap_or(std::cmp::Ordering::Equal));
    Ok(())
}

/// 设置通道自定义名：trim 后写回 `Some`，空串清空为 `None`（回退自动标签）。
pub fn rename_channel(channel: &mut AnimationChannel, name: &str) -> Result<(), String> {
    let name = name.trim();
    channel.name = if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    };
    Ok(())
}

/// 重绑定通道目标节点：只改 `target_node`，关键帧数据原样保留。
/// 同剪辑里目标节点已有同属性通道（排除自身）时拒绝。
pub fn rebind_channel(
    clip: &mut AnimationClip,
    channel_index: usize,
    target_node: usize,
) -> Result<(), String> {
    let Some(channel) = clip.channels.get(channel_index) else {
        return Err(format!("通道下标 {channel_index} 不存在"));
    };
    let property = channel.property;
    if let Some(existing) = clip.channels.iter().enumerate().find_map(|(index, candidate)| {
        (index != channel_index
            && candidate.target_node == target_node
            && candidate.property == property)
            .then_some(index)
    }) {
        return Err(format!(
            "节点 #{target_node} 已有 {} 通道（下标 {existing}），不能重绑",
            property_label(property)
        ));
    }
    clip.channels[channel_index].target_node = target_node;
    Ok(())
}

/// 通道展示名：有自定义名时显示 `名称 · 自动标签`，否则回退自动标签。
pub fn channel_label(channel: &AnimationChannel, node_name: Option<&str>) -> String {
    let node = match node_name {
        Some(name) if !name.is_empty() => format!("{name} (#{})", channel.target_node),
        _ => format!("#{}", channel.target_node),
    };
    let interpolation = match channel.interpolation {
        Interpolation::Linear => "linear",
        Interpolation::Step => "step",
        Interpolation::CubicSpline => "cubic",
    };
    let base = format!(
        "{node} · {} · {}",
        property_label(channel.property),
        interpolation
    );
    match channel
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) => format!("{name} · {base}"),
        None => base,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip_with_translation() -> AnimationClip {
        AnimationClip {
            name: Some("walk".into()),
            duration: 1.0,
            channels: vec![AnimationChannel {
                name: None,
                target_node: 1,
                property: AnimatedProperty::Translation,
                interpolation: Interpolation::Linear,
                inputs: vec![0.0, 0.5, 1.0],
                outputs: AnimationOutputs::Translations(vec![
                    Vector3::new(0.0, 0.0, 0.0),
                    Vector3::new(1.0, 0.0, 0.0),
                    Vector3::new(2.0, 0.0, 0.0),
                ]),
            }],
            markers: vec![AnimationMarker {
                time: 0.5,
                name: "step".into(),
            }],
        }
    }

    #[test]
    fn clip_add_duplicate_delete_and_rename() {
        let mut clips = vec![clip_with_translation()];
        let blank = add_blank_clip(&mut clips, "new");
        assert_eq!(blank, 1);
        assert_eq!(clips[1].name.as_deref(), Some("new"));
        let dup = duplicate_clip(&mut clips, 0).unwrap();
        assert_eq!(clips[dup].name.as_deref(), Some("walk_copy"));
        assert_eq!(clips[dup].channels.len(), 1);
        assert!(delete_clip(&mut clips, dup));
        assert!(delete_clip(&mut clips, 0), "还有两个剪辑时可删");
        assert!(!delete_clip(&mut clips, 0), "最后一个剪辑不能删");
        rename_clip(&mut clips[0], "run").unwrap();
        assert_eq!(clips[0].name.as_deref(), Some("run"));
        assert!(rename_clip(&mut clips[0], "  ").is_err());
        assert!(set_duration(&mut clips[0], 0.0).is_err());
        set_duration(&mut clips[0], 2.5).unwrap();
        assert_eq!(clips[0].duration, 2.5);
    }

    #[test]
    fn keyframes_can_be_sampled_inserted_edited_and_removed() {
        let mut clip = clip_with_translation();
        let channel = &mut clip.channels[0];
        assert_eq!(key_value(channel, 1), Some(vec![1.0, 0.0, 0.0]));
        let sampled = sample_channel_value(channel, 0.25);
        assert!((sampled[0] - 0.5).abs() < 1e-5);

        let inserted = insert_key(channel, 0.25, None).unwrap();
        assert_eq!(inserted, 1);
        assert_eq!(channel.inputs, vec![0.0, 0.25, 0.5, 1.0]);
        let value = key_value(channel, 1).unwrap();
        assert!((value[0] - 0.5).abs() < 1e-5);

        set_key_value(channel, 1, &[9.0, 0.0, 0.0]).unwrap();
        assert_eq!(key_value(channel, 1), Some(vec![9.0, 0.0, 0.0]));
        set_key_time(channel, 1, 0.75).unwrap();
        assert_eq!(channel.inputs, vec![0.0, 0.5, 0.75, 1.0]);
        assert_eq!(key_value(channel, 2), Some(vec![9.0, 0.0, 0.0]));

        assert!(remove_key(channel, 2));
        assert_eq!(channel.inputs, vec![0.0, 0.5, 1.0]);
        assert_eq!(key_value(channel, 2), Some(vec![2.0, 0.0, 0.0]));
        assert!(remove_key(channel, 99) == false);
    }

    #[test]
    fn interpolation_change_and_cubic_key_editing() {
        let mut clip = clip_with_translation();
        let channel = &mut clip.channels[0];
        set_interpolation(channel, Interpolation::Step).unwrap();
        assert_eq!(channel.interpolation, Interpolation::Step);
        set_interpolation(channel, Interpolation::CubicSpline).unwrap();
        assert_eq!(channel.outputs.len(), 9);
        assert_eq!(key_value(channel, 1), Some(vec![1.0, 0.0, 0.0]));
        insert_key(channel, 0.25, None).unwrap();
        assert_eq!(channel.inputs.len(), 4);
        assert_eq!(channel.outputs.len(), 12);
        set_interpolation(channel, Interpolation::Linear).unwrap();
        assert_eq!(channel.outputs.len(), 4);
    }

    #[test]
    fn trim_and_concatenate_clips() {
        let clip = clip_with_translation();
        let trimmed = trim_clip(&clip, 0.25, 0.75).unwrap();
        assert!((trimmed.duration - 0.5).abs() < 1e-5);
        let channel = &trimmed.channels[0];
        assert_eq!(channel.inputs.len(), 3, "边界 key + 0.5 原 key：{:?}", channel.inputs);
        assert!(key_value(channel, 0).unwrap()[0] > 0.4);
        assert!((channel.inputs.last().copied().unwrap() - 0.5).abs() < 1e-5);
        assert_eq!(trimmed.markers.len(), 1);
        assert!((trimmed.markers[0].time - 0.25).abs() < 1e-5);
        assert!(trim_clip(&clip, 0.8, 0.2).is_err());

        let second = AnimationClip {
            name: Some("jump".into()),
            duration: 0.5,
            channels: vec![AnimationChannel {
                name: None,
                target_node: 1,
                property: AnimatedProperty::Translation,
                interpolation: Interpolation::Linear,
                inputs: vec![0.0, 0.5],
                outputs: AnimationOutputs::Translations(vec![
                    Vector3::new(2.0, 0.0, 0.0),
                    Vector3::new(3.0, 0.0, 0.0),
                ]),
            }],
            markers: vec![AnimationMarker {
                time: 0.2,
                name: "land".into(),
            }],
        };
        let joined = concatenate(&clip, &second, "walk_jump");
        assert_eq!(joined.name.as_deref(), Some("walk_jump"));
        assert!((joined.duration - 1.5).abs() < 1e-5);
        assert_eq!(joined.channels.len(), 1, "相同通道合并");
        assert_eq!(joined.channels[0].inputs.len(), 5);
        assert_eq!(joined.channels[0].inputs.last().copied(), Some(1.5));
        assert_eq!(joined.markers.len(), 2);
        assert!((joined.markers[1].time - 1.2).abs() < 1e-5);

        let mut clips = vec![clip.clone(), second.clone()];
        let joined_index = join_clips(&mut clips, 0, 1, "combined").unwrap();
        assert_eq!(clips[joined_index].name.as_deref(), Some("combined"));
        assert!(join_clips(&mut clips, 0, 0, "bad").is_err());
        assert!(join_clips(&mut clips, 0, 8, "bad").is_err());
    }

    #[test]
    fn pose_value_reads_current_transform_and_falls_back_to_defaults() {
        let transform = Transform {
            translation: Vector3::new(1.0, 2.0, 3.0),
            rotation: Quaternion::new(0.7071, 0.0, 0.7071, 0.0),
            scale: Vector3::new(2.0, 3.0, 4.0),
        };
        assert_eq!(
            pose_value(AnimatedProperty::Translation, Some(&transform)),
            vec![1.0, 2.0, 3.0]
        );
        assert_eq!(
            pose_value(AnimatedProperty::Scale, Some(&transform)),
            vec![2.0, 3.0, 4.0]
        );
        let rotation = pose_value(AnimatedProperty::Rotation, Some(&transform));
        assert_eq!(rotation.len(), 4);
        assert!((rotation[3] - 0.7071).abs() < 1e-4);
        assert!((rotation[1] - 0.7071).abs() < 1e-4);

        assert_eq!(pose_value(AnimatedProperty::Translation, None), vec![0.0, 0.0, 0.0]);
        assert_eq!(pose_value(AnimatedProperty::Scale, None), vec![1.0, 1.0, 1.0]);
        assert_eq!(
            pose_value(AnimatedProperty::Rotation, None),
            vec![0.0, 0.0, 0.0, 1.0]
        );
    }

    #[test]
    fn add_channel_creates_initial_key_and_rejects_duplicates() {
        let mut clip = AnimationClip {
            name: Some("empty".into()),
            duration: 1.0,
            channels: Vec::new(),
            markers: Vec::new(),
        };
        let transform = Transform {
            translation: Vector3::new(1.0, 2.0, 3.0),
            rotation: Quaternion::new(1.0, 0.0, 0.0, 0.0),
            scale: Vector3::new(2.0, 3.0, 4.0),
        };
        let translation = pose_value(AnimatedProperty::Translation, Some(&transform));
        let index = add_channel(
            &mut clip,
            2,
            AnimatedProperty::Translation,
            Interpolation::Linear,
            &translation,
        )
        .unwrap();
        assert_eq!(index, 0);
        let channel = &clip.channels[0];
        assert_eq!(channel.target_node, 2);
        assert_eq!(channel.inputs, vec![0.0]);
        assert_eq!(key_value(channel, 0), Some(vec![1.0, 2.0, 3.0]));
        assert_eq!(sample_channel_value(channel, 7.0), vec![1.0, 2.0, 3.0]);
        assert_eq!(find_channel(&clip, 2, AnimatedProperty::Translation), Some(0));

        // 同节点同属性重复新建被拒绝，且不追加通道
        let second = add_channel(
            &mut clip,
            2,
            AnimatedProperty::Translation,
            Interpolation::Step,
            &translation,
        );
        assert!(second.is_err(), "重复通道应被拒绝");
        assert_eq!(clip.channels.len(), 1);

        // 旋转 cubic：3 份输出（in/value/out），value token 是当前四元数
        let rotation = pose_value(AnimatedProperty::Rotation, Some(&transform));
        let rotation_index = add_channel(
            &mut clip,
            2,
            AnimatedProperty::Rotation,
            Interpolation::CubicSpline,
            &rotation,
        )
        .unwrap();
        assert_eq!(rotation_index, 1);
        let rotation_channel = &clip.channels[1];
        assert_eq!(rotation_channel.outputs.len(), 3);
        assert_eq!(key_value(rotation_channel, 0), Some(vec![0.0, 0.0, 0.0, 1.0]));

        // 分量长度错误
        assert!(add_channel(
            &mut clip,
            3,
            AnimatedProperty::Scale,
            Interpolation::Linear,
            &[1.0, 2.0],
        )
        .is_err());
        assert!(clip.channels.iter().all(|c| c.target_node != 3));
    }

    #[test]
    fn delete_channel_removes_whole_channel_and_bounds_check() {
        let mut clip = clip_with_translation();
        clip.channels.push(AnimationChannel {
            name: None,
            target_node: 2,
            property: AnimatedProperty::Scale,
            interpolation: Interpolation::Step,
            inputs: vec![0.0, 1.0],
            outputs: AnimationOutputs::Scales(vec![
                Vector3::new(1.0, 1.0, 1.0),
                Vector3::new(2.0, 2.0, 2.0),
            ]),
        });
        assert!(delete_channel(&mut clip, 0));
        assert_eq!(clip.channels.len(), 1);
        assert_eq!(clip.channels[0].target_node, 2);
        assert!(!delete_channel(&mut clip, 9));
        assert!(delete_channel(&mut clip, 0));
        assert!(clip.channels.is_empty());
        assert!(!delete_channel(&mut clip, 0));
    }

    #[test]
    fn channel_rename_is_used_in_label_and_empty_name_clears_it() {
        let mut clip = clip_with_translation();
        let channel = &mut clip.channels[0];
        assert_eq!(
            channel_label(channel, Some("Tri")),
            "Tri (#1) · translation · linear"
        );
        rename_channel(channel, "  mover  ").unwrap();
        assert_eq!(channel.name.as_deref(), Some("mover"));
        assert_eq!(
            channel_label(channel, Some("Tri")),
            "mover · Tri (#1) · translation · linear"
        );
        rename_channel(channel, "   ").unwrap();
        assert_eq!(channel.name, None);
        assert_eq!(
            channel_label(channel, Some("Tri")),
            "Tri (#1) · translation · linear"
        );

        // trim 保留通道名
        rename_channel(channel, "mover").unwrap();
        let trimmed = trim_clip(&clip, 0.0, 0.5).unwrap();
        assert_eq!(trimmed.channels[0].name.as_deref(), Some("mover"));
    }

    #[test]
    fn rebind_channel_updates_target_keeps_keys_and_rejects_duplicates() {
        let mut clip = clip_with_translation();
        clip.channels.push(AnimationChannel {
            name: None,
            target_node: 1,
            property: AnimatedProperty::Rotation,
            interpolation: Interpolation::Linear,
            inputs: vec![0.0, 1.0],
            outputs: AnimationOutputs::Rotations(vec![
                Quaternion::new(1.0, 0.0, 0.0, 0.0),
                Quaternion::new(0.7071, 0.0, 0.7071, 0.0),
            ]),
        });
        clip.channels.push(AnimationChannel {
            name: Some("target_rot".into()),
            target_node: 2,
            property: AnimatedProperty::Rotation,
            interpolation: Interpolation::Step,
            inputs: vec![0.0],
            outputs: AnimationOutputs::Rotations(vec![Quaternion::new(1.0, 0.0, 0.0, 0.0)]),
        });

        // 平移通道从 node 1 改绑到 node 2（node 2 只有 rotation，不冲突）
        let before_inputs = clip.channels[0].inputs.clone();
        let before_value = key_value(&clip.channels[0], 1);
        rebind_channel(&mut clip, 0, 2).unwrap();
        assert_eq!(clip.channels[0].target_node, 2);
        assert_eq!(clip.channels[0].inputs, before_inputs);
        assert_eq!(key_value(&clip.channels[0], 1), before_value);

        // 旋转通道 node 1 → node 2 会与既有 target_rot 冲突，拒绝且原绑定不变
        let err = rebind_channel(&mut clip, 1, 2).unwrap_err();
        assert!(err.contains("已有 rotation 通道"), "{err}");
        assert_eq!(clip.channels[1].target_node, 1);

        // 改绑到自己当前节点不算重复
        rebind_channel(&mut clip, 1, 1).unwrap();
        assert_eq!(clip.channels[1].target_node, 1);
        // 非法通道下标报错
        assert!(rebind_channel(&mut clip, 99, 0).is_err());
    }

    #[test]
    fn concatenate_preserves_and_reuses_channel_name() {
        let mut first = clip_with_translation();
        rename_channel(&mut first.channels[0], "walk_x").unwrap();
        let mut second = first.clone();
        second.name = Some("jump".into());
        second.duration = 0.5;
        let joined = concatenate(&first, &second, "joined");
        assert_eq!(joined.channels.len(), 1);
        assert_eq!(joined.channels[0].name.as_deref(), Some("walk_x"));

        // 合并到无名通道时采用被合并通道的名字
        let mut unnamed = clip_with_translation();
        unnamed.channels[0].name = None;
        let named = second;
        let joined = concatenate(&unnamed, &named, "joined2");
        assert_eq!(joined.channels[0].name.as_deref(), Some("walk_x"));
    }

    #[test]
    fn markers_add_edit_remove_and_sort() {
        let mut clip = clip_with_translation();
        add_marker(&mut clip, 0.75, "late").unwrap();
        add_marker(&mut clip, 0.25, "early").unwrap();
        let names: Vec<&str> = clip.markers.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["early", "step", "late"]);
        set_marker(&mut clip, 0, 0.1, "renamed").unwrap();
        assert_eq!(clip.markers[0].name, "renamed");
        assert!(add_marker(&mut clip, 0.2, " ").is_err());
        assert!(remove_marker(&mut clip, 0));
        assert!(!remove_marker(&mut clip, 99));
    }
}
