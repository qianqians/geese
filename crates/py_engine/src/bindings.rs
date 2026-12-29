//! `engine_api` 接口的 PyO3 包装。
//!
//! 每个 Python 类只把同名方法转发给 `Arc<dyn IPhysics>` / `Arc<dyn IScene>` 等
//! Rust trait 对象；`EngineBridge.interfaces` 属性是统一入口。

use std::sync::Arc;

use engine_api::*;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::EngineBridge;
use crate::adapters::{
    EngineDeferredPlus, EngineForwardPlus, EngineMesh, EnginePhysics, EngineRender, FrameAnimation,
    FrameCamera, FrameMaterials, FramePbr, FrameScene, FrameWinit, UnavailableAudio, UnavailableUi,
};

fn py_err(error: EngineError) -> PyErr {
    PyRuntimeError::new_err(error.to_string())
}

// ---------------------------------------------------------------------------
// IPhysics
// ---------------------------------------------------------------------------

#[pyclass(name = "IPhysics")]
pub struct PyIPhysics {
    inner: Arc<dyn IPhysics>,
}

fn dict_f32(dict: &Bound<'_, PyDict>, key: &str) -> PyResult<f32> {
    dict.get_item(key)?
        .ok_or_else(|| PyRuntimeError::new_err(format!("missing shape argument: {key}")))?
        .extract::<f32>()
}

fn physics_shape(shape_type: &str, shape_args: &Bound<'_, PyDict>) -> PyResult<PhysicsShape> {
    match shape_type {
        "cuboid" => Ok(PhysicsShape::Cuboid {
            hx: dict_f32(shape_args, "hx")?,
            hy: dict_f32(shape_args, "hy")?,
            hz: dict_f32(shape_args, "hz")?,
        }),
        "capsule" => Ok(PhysicsShape::Capsule {
            half_height: dict_f32(shape_args, "half_height")?,
            radius: dict_f32(shape_args, "radius")?,
        }),
        "ball" => Ok(PhysicsShape::Ball {
            radius: dict_f32(shape_args, "radius")?,
        }),
        other => Err(PyRuntimeError::new_err(format!("unknown shape: {other}"))),
    }
}

#[pymethods]
impl PyIPhysics {
    #[getter]
    fn interface_name(&self) -> &'static str {
        self.inner.interface_name()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn add_body(
        &self,
        kind: &str,
        px: f32,
        py: f32,
        pz: f32,
        friction: f32,
        shape_type: &str,
        shape_args: &Bound<'_, PyDict>,
    ) -> PyResult<u64> {
        let kind = PhysicsBodyKind::parse(kind).map_err(py_err)?;
        let shape = physics_shape(shape_type, shape_args)?;
        self.inner
            .add_body(kind, [px, py, pz], friction, shape)
            .map_err(py_err)
    }

    fn remove_body(&self, handle: u64) {
        self.inner.remove_body(handle);
    }

    fn apply_impulse(&self, handle: u64, ix: f32, iy: f32, iz: f32) {
        self.inner.apply_impulse(handle, [ix, iy, iz]);
    }

    fn get_position(&self, handle: u64) -> (f32, f32, f32) {
        let position = self.inner.get_position(handle);
        (position[0], position[1], position[2])
    }

    fn set_translation(&self, handle: u64, x: f32, y: f32, z: f32) {
        self.inner.set_translation(handle, [x, y, z]);
    }

    fn set_linvel(&self, handle: u64, vx: f32, vy: f32, vz: f32) {
        self.inner.set_linear_velocity(handle, [vx, vy, vz]);
    }

    fn get_linvel(&self, handle: u64) -> (f32, f32, f32) {
        let velocity = self.inner.get_linear_velocity(handle);
        (velocity[0], velocity[1], velocity[2])
    }

    fn step(&self, dt: f32) {
        self.inner.step(dt);
    }

    fn check_ground(&self, handle: u64, half_height: f32, radius: f32) -> bool {
        self.inner.check_ground(handle, half_height, radius)
    }

    fn set_gravity(&self, x: f32, y: f32, z: f32) {
        self.inner.set_gravity([x, y, z]);
    }
}

// ---------------------------------------------------------------------------
// IWinit
// ---------------------------------------------------------------------------

#[pyclass(name = "IWinit")]
pub struct PyIWinit {
    inner: Arc<dyn IWinit>,
}

#[pymethods]
impl PyIWinit {
    #[getter]
    fn interface_name(&self) -> &'static str {
        self.inner.interface_name()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn key_down(&self, key: &str) -> PyResult<bool> {
        self.inner.key_down(key).map_err(py_err)
    }

    fn key_pressed(&self, key: &str) -> PyResult<bool> {
        self.inner.key_pressed(key).map_err(py_err)
    }

    fn key_released(&self, key: &str) -> PyResult<bool> {
        self.inner.key_released(key).map_err(py_err)
    }

    fn mouse_down(&self, button: &str) -> PyResult<bool> {
        self.inner.mouse_down(button).map_err(py_err)
    }

    fn mouse_pressed(&self, button: &str) -> PyResult<bool> {
        self.inner.mouse_pressed(button).map_err(py_err)
    }

    fn mouse_released(&self, button: &str) -> PyResult<bool> {
        self.inner.mouse_released(button).map_err(py_err)
    }

    fn mouse_position(&self) -> (f32, f32) {
        let position = self.inner.mouse_position();
        (position[0], position[1])
    }

    fn mouse_delta(&self) -> (f32, f32) {
        let delta = self.inner.mouse_delta();
        (delta[0], delta[1])
    }

    fn scroll_delta(&self) -> (f32, f32) {
        let delta = self.inner.scroll_delta();
        (delta[0], delta[1])
    }
}

// ---------------------------------------------------------------------------
// IUI
// ---------------------------------------------------------------------------

#[pyclass(name = "IUI")]
pub struct PyIUI {
    inner: Arc<dyn IUI>,
}

#[pymethods]
impl PyIUI {
    #[getter]
    fn interface_name(&self) -> &'static str {
        self.inner.interface_name()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn overlay_names(&self) -> PyResult<Vec<String>> {
        self.inner.overlay_names().map_err(py_err)
    }

    fn widget_ids(&self, overlay: &str) -> PyResult<Vec<String>> {
        self.inner.widget_ids(overlay).map_err(py_err)
    }

    fn set_widget_visible(&self, overlay: &str, widget: &str, visible: bool) -> PyResult<()> {
        self.inner
            .set_widget_visible(overlay, widget, visible)
            .map_err(py_err)
    }

    fn set_overlay_visible(&self, overlay: &str, visible: bool) -> PyResult<()> {
        self.inner
            .set_overlay_visible(overlay, visible)
            .map_err(py_err)
    }
}

// ---------------------------------------------------------------------------
// IAudio
// ---------------------------------------------------------------------------

#[pyclass(name = "IAudio")]
pub struct PyIAudio {
    inner: Arc<dyn IAudio>,
}

#[pymethods]
impl PyIAudio {
    #[getter]
    fn interface_name(&self) -> &'static str {
        self.inner.interface_name()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    #[pyo3(signature = (path, volume=1.0, looping=false, channel="sfx"))]
    fn play(&self, path: &str, volume: f32, looping: bool, channel: &str) -> PyResult<u64> {
        self.inner
            .play(path, volume, looping, channel)
            .map_err(py_err)
    }

    fn stop(&self, token: u64) -> PyResult<()> {
        self.inner.stop(token).map_err(py_err)
    }
}

// ---------------------------------------------------------------------------
// IMesh / IMaterial / IPbr
// ---------------------------------------------------------------------------

#[pyclass(name = "IMesh")]
pub struct PyIMesh {
    inner: Arc<dyn IMesh>,
}

#[pymethods]
impl PyIMesh {
    #[getter]
    fn interface_name(&self) -> &'static str {
        self.inner.interface_name()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn count(&self) -> usize {
        self.inner.count()
    }

    fn build_cube(&self, sx: f32, sy: f32, sz: f32, material_index: usize) -> PyResult<usize> {
        self.inner
            .build_cube([sx, sy, sz], material_index)
            .map_err(py_err)
    }

    fn build_plane(&self, sx: f32, sz: f32, material_index: usize) -> PyResult<usize> {
        self.inner
            .build_plane([sx, sz], material_index)
            .map_err(py_err)
    }

    fn build_sphere(&self, radius: f32, segments: u32, material_index: usize) -> PyResult<usize> {
        self.inner
            .build_sphere(radius, segments, material_index)
            .map_err(py_err)
    }

    fn build_cylinder(
        &self,
        radius: f32,
        height: f32,
        segments: u32,
        material_index: usize,
    ) -> PyResult<usize> {
        self.inner
            .build_cylinder(radius, height, segments, material_index)
            .map_err(py_err)
    }

    fn material_index(&self, mesh: usize) -> PyResult<usize> {
        self.inner.material_index(mesh).map_err(py_err)
    }
}

#[pyclass(name = "IMaterial")]
pub struct PyIMaterial {
    inner: Arc<dyn IMaterial>,
}

#[pymethods]
impl PyIMaterial {
    #[getter]
    fn interface_name(&self) -> &'static str {
        self.inner.interface_name()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn create(
        &self,
        name: &str,
        r: f32,
        g: f32,
        b: f32,
        metallic: f32,
        roughness: f32,
    ) -> PyResult<usize> {
        self.inner
            .create(name, [r, g, b], metallic, roughness)
            .map_err(py_err)
    }

    fn count(&self) -> usize {
        self.inner.count()
    }

    fn name(&self, material: usize) -> PyResult<String> {
        self.inner.name(material).map_err(py_err)
    }
}

#[pyclass(name = "IPbr")]
pub struct PyIPbr {
    inner: Arc<dyn IPbr>,
}

#[pymethods]
impl PyIPbr {
    #[getter]
    fn interface_name(&self) -> &'static str {
        "IPbr"
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    /// 返回 `((r, g, b), metallic, roughness, (er, eg, eb))`。
    #[allow(clippy::type_complexity)]
    fn factors(&self, material: usize) -> PyResult<((f32, f32, f32), f32, f32, (f32, f32, f32))> {
        let factors = self.inner.factors(material).map_err(py_err)?;
        Ok((
            (
                factors.base_color[0],
                factors.base_color[1],
                factors.base_color[2],
            ),
            factors.metallic,
            factors.roughness,
            (
                factors.emissive[0],
                factors.emissive[1],
                factors.emissive[2],
            ),
        ))
    }

    fn set_base_color(&self, material: usize, r: f32, g: f32, b: f32) -> PyResult<()> {
        self.inner
            .set_base_color(material, [r, g, b])
            .map_err(py_err)
    }

    fn set_metallic_roughness(
        &self,
        material: usize,
        metallic: f32,
        roughness: f32,
    ) -> PyResult<()> {
        self.inner
            .set_metallic_roughness(material, metallic, roughness)
            .map_err(py_err)
    }

    fn set_emissive(&self, material: usize, r: f32, g: f32, b: f32) -> PyResult<()> {
        self.inner.set_emissive(material, [r, g, b]).map_err(py_err)
    }
}

// ---------------------------------------------------------------------------
// IAnimation / ICamera / IScene
// ---------------------------------------------------------------------------

#[pyclass(name = "IAnimation")]
pub struct PyIAnimation {
    inner: Arc<dyn IAnimation>,
}

#[pymethods]
impl PyIAnimation {
    #[getter]
    fn interface_name(&self) -> &'static str {
        self.inner.interface_name()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn clip_count(&self) -> usize {
        self.inner.clip_count()
    }

    fn clip_names(&self) -> Vec<String> {
        self.inner.clip_names()
    }

    /// 返回 `(name, duration, channels, markers)`。
    fn clip_info(&self, index: usize) -> PyResult<(String, f32, usize, usize)> {
        let info = self.inner.clip_info(index).map_err(py_err)?;
        Ok((info.name, info.duration, info.channels, info.markers))
    }
}

#[pyclass(name = "ICamera")]
pub struct PyICamera {
    inner: Arc<dyn ICamera>,
}

#[pymethods]
impl PyICamera {
    #[getter]
    fn interface_name(&self) -> &'static str {
        self.inner.interface_name()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn smooth_follow(&self, x: f32, y: f32, z: f32, speed: f32, dt: f32) {
        self.inner.smooth_follow([x, y, z], speed, dt);
    }

    fn set_orbit(&self, yaw: f32, pitch: f32, fx: f32, fy: f32, fz: f32, distance: f32) {
        self.inner.set_orbit(yaw, pitch, [fx, fy, fz], distance);
    }

    fn set_fov(&self, fov_degrees: f32) {
        self.inner.set_fov(fov_degrees);
    }

    fn fov(&self) -> f32 {
        self.inner.fov()
    }

    fn position(&self) -> (f32, f32, f32) {
        let position = self.inner.position();
        (position[0], position[1], position[2])
    }

    fn view_projection(&self) -> Vec<Vec<f32>> {
        let matrix = self.inner.view_projection();
        matrix.into_iter().map(|row| row.to_vec()).collect()
    }
}

#[pyclass(name = "IScene")]
pub struct PyIScene {
    inner: Arc<dyn IScene>,
}

#[pymethods]
impl PyIScene {
    #[getter]
    fn interface_name(&self) -> &'static str {
        self.inner.interface_name()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn add_static(
        &self,
        mesh: usize,
        tx: f32,
        ty: f32,
        tz: f32,
        sx: f32,
        sy: f32,
        sz: f32,
    ) -> PyResult<String> {
        self.inner
            .add_static(mesh, None, [tx, ty, tz], [sx, sy, sz])
            .map_err(py_err)
    }

    fn add_static_with_material(
        &self,
        mesh: usize,
        material: usize,
        tx: f32,
        ty: f32,
        tz: f32,
        sx: f32,
        sy: f32,
        sz: f32,
    ) -> PyResult<String> {
        self.inner
            .add_static(mesh, Some(material), [tx, ty, tz], [sx, sy, sz])
            .map_err(py_err)
    }

    fn add_dynamic_with_material(
        &self,
        mesh: usize,
        material: usize,
        tx: f32,
        ty: f32,
        tz: f32,
        sx: f32,
        sy: f32,
        sz: f32,
    ) -> PyResult<(String, usize)> {
        self.inner
            .add_dynamic(mesh, Some(material), [tx, ty, tz], [sx, sy, sz])
            .map_err(py_err)
    }

    fn remove_object(&self, entity_id: &str) -> PyResult<()> {
        self.inner.remove_object(entity_id).map_err(py_err)
    }

    fn update_transforms(&self) {
        self.inner.update_transforms();
    }

    fn node_count(&self) -> usize {
        self.inner.node_count()
    }

    fn object_count(&self) -> usize {
        self.inner.object_count()
    }

    fn node_set_translation(&self, node: usize, x: f32, y: f32, z: f32) -> PyResult<()> {
        self.inner
            .set_node_translation(node, [x, y, z])
            .map_err(py_err)
    }

    fn node_set_scale(&self, node: usize, x: f32, y: f32, z: f32) -> PyResult<()> {
        self.inner.set_node_scale(node, [x, y, z]).map_err(py_err)
    }

    fn node_get_scale_y(&self, node: usize) -> PyResult<f32> {
        self.inner.node_scale_y(node).map_err(py_err)
    }

    fn node_set_scale_y(&self, node: usize, y: f32) -> PyResult<()> {
        self.inner.set_node_scale_y(node, y).map_err(py_err)
    }
}

// ---------------------------------------------------------------------------
// IRender / IForwardPlus / IDeferredPlus
// ---------------------------------------------------------------------------

fn dict_vec3(dict: &Bound<'_, PyDict>, key: &str) -> PyResult<[f32; 3]> {
    let value = dict
        .get_item(key)?
        .ok_or_else(|| PyRuntimeError::new_err(format!("missing light field: {key}")))?;
    let (x, y, z) = value.extract::<(f32, f32, f32)>()?;
    Ok([x, y, z])
}

fn light_to_py(py: Python<'_>, light: &LightDesc) -> PyResult<Py<PyDict>> {
    let dict = PyDict::new(py);
    match light {
        LightDesc::Directional {
            direction,
            color,
            intensity,
        } => {
            dict.set_item("type", "directional")?;
            dict.set_item("direction", (direction[0], direction[1], direction[2]))?;
            dict.set_item("color", (color[0], color[1], color[2]))?;
            dict.set_item("intensity", *intensity)?;
        }
        LightDesc::Point {
            position,
            color,
            intensity,
            range,
        } => {
            dict.set_item("type", "point")?;
            dict.set_item("position", (position[0], position[1], position[2]))?;
            dict.set_item("color", (color[0], color[1], color[2]))?;
            dict.set_item("intensity", *intensity)?;
            dict.set_item("range", *range)?;
        }
        LightDesc::Spot {
            position,
            direction,
            color,
            intensity,
            range,
            inner_cone_deg,
            outer_cone_deg,
        } => {
            dict.set_item("type", "spot")?;
            dict.set_item("position", (position[0], position[1], position[2]))?;
            dict.set_item("direction", (direction[0], direction[1], direction[2]))?;
            dict.set_item("color", (color[0], color[1], color[2]))?;
            dict.set_item("intensity", *intensity)?;
            dict.set_item("range", *range)?;
            dict.set_item("inner_cone_deg", *inner_cone_deg)?;
            dict.set_item("outer_cone_deg", *outer_cone_deg)?;
        }
    }
    Ok(dict.unbind())
}

fn light_from_py(dict: &Bound<'_, PyDict>) -> PyResult<LightDesc> {
    let kind: String = dict
        .get_item("type")?
        .ok_or_else(|| PyRuntimeError::new_err("missing light field: type"))?
        .extract()?;
    match kind.to_ascii_lowercase().as_str() {
        "directional" => Ok(LightDesc::Directional {
            direction: dict_vec3(dict, "direction")?,
            color: dict_vec3(dict, "color")?,
            intensity: dict_f32(dict, "intensity")?,
        }),
        "point" => Ok(LightDesc::Point {
            position: dict_vec3(dict, "position")?,
            color: dict_vec3(dict, "color")?,
            intensity: dict_f32(dict, "intensity")?,
            range: dict_f32(dict, "range")?,
        }),
        "spot" => Ok(LightDesc::Spot {
            position: dict_vec3(dict, "position")?,
            direction: dict_vec3(dict, "direction")?,
            color: dict_vec3(dict, "color")?,
            intensity: dict_f32(dict, "intensity")?,
            range: dict_f32(dict, "range")?,
            inner_cone_deg: dict_f32(dict, "inner_cone_deg")?,
            outer_cone_deg: dict_f32(dict, "outer_cone_deg")?,
        }),
        other => Err(PyRuntimeError::new_err(format!(
            "unknown light type: {other}"
        ))),
    }
}

#[pyclass(name = "IRender")]
pub struct PyIRender {
    inner: Arc<dyn IRender>,
}

#[pymethods]
impl PyIRender {
    #[getter]
    fn interface_name(&self) -> &'static str {
        self.inner.interface_name()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn clear_lights(&self) {
        self.inner.clear_lights();
    }

    fn add_directional(
        &self,
        dx: f32,
        dy: f32,
        dz: f32,
        r: f32,
        g: f32,
        b: f32,
        intensity: f32,
    ) -> usize {
        self.inner
            .add_directional_light([dx, dy, dz], [r, g, b], intensity)
    }

    fn add_point(
        &self,
        px: f32,
        py: f32,
        pz: f32,
        r: f32,
        g: f32,
        b: f32,
        intensity: f32,
        range: f32,
    ) -> usize {
        self.inner
            .add_point_light([px, py, pz], [r, g, b], intensity, range)
    }

    #[allow(clippy::too_many_arguments)]
    fn add_spot(
        &self,
        px: f32,
        py: f32,
        pz: f32,
        dx: f32,
        dy: f32,
        dz: f32,
        r: f32,
        g: f32,
        b: f32,
        intensity: f32,
        range: f32,
        inner_cone_deg: f32,
        outer_cone_deg: f32,
    ) -> usize {
        self.inner.add_spot_light(
            [px, py, pz],
            [dx, dy, dz],
            [r, g, b],
            intensity,
            range,
            inner_cone_deg,
            outer_cone_deg,
        )
    }

    fn remove_light(&self, index: usize) -> PyResult<()> {
        self.inner.remove_light(index).map_err(py_err)
    }

    fn light(&self, py: Python<'_>, index: usize) -> PyResult<Py<PyDict>> {
        let light = self.inner.light(index).map_err(py_err)?;
        light_to_py(py, &light)
    }

    fn lights(&self, py: Python<'_>) -> PyResult<Vec<Py<PyDict>>> {
        self.inner
            .lights()
            .iter()
            .map(|light| light_to_py(py, light))
            .collect()
    }

    fn set_light(&self, index: usize, light: &Bound<'_, PyDict>) -> PyResult<()> {
        let light = light_from_py(light)?;
        self.inner.set_light(index, light).map_err(py_err)
    }

    fn set_ambient(&self, r: f32, g: f32, b: f32) {
        self.inner.set_ambient([r, g, b]);
    }

    fn ambient(&self) -> (f32, f32, f32) {
        let ambient = self.inner.ambient();
        (ambient[0], ambient[1], ambient[2])
    }

    fn light_count(&self) -> usize {
        self.inner.light_count()
    }

    /// 返回 `(enabled, tonemap_enabled, exposure, bloom_enabled, bloom_threshold, bloom_intensity)`。
    fn post_process_settings(&self) -> PyResult<(bool, bool, f32, bool, f32, f32)> {
        let settings = self.inner.post_process_settings().map_err(py_err)?;
        Ok((
            settings.enabled,
            settings.tonemap_enabled,
            settings.exposure,
            settings.bloom_enabled,
            settings.bloom_threshold,
            settings.bloom_intensity,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn set_post_process_settings(
        &self,
        enabled: bool,
        tonemap_enabled: bool,
        exposure: f32,
        bloom_enabled: bool,
        bloom_threshold: f32,
        bloom_intensity: f32,
    ) -> PyResult<()> {
        self.inner
            .set_post_process_settings(PostProcessSettings {
                enabled,
                tonemap_enabled,
                exposure,
                bloom_enabled,
                bloom_threshold,
                bloom_intensity,
            })
            .map_err(py_err)
    }

    /// 返回 `(enabled, cascades, atlas_resolution, distance, lambda, pcf_radius, depth_bias)`。
    fn shadow_settings(&self) -> PyResult<(bool, u32, u32, f32, f32, f32, f32)> {
        let settings = self.inner.shadow_settings().map_err(py_err)?;
        Ok((
            settings.enabled,
            settings.cascades,
            settings.atlas_resolution,
            settings.distance,
            settings.lambda,
            settings.pcf_radius,
            settings.depth_bias,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn set_shadow_settings(
        &self,
        enabled: bool,
        cascades: u32,
        atlas_resolution: u32,
        distance: f32,
        lambda: f32,
        pcf_radius: f32,
        depth_bias: f32,
    ) -> PyResult<()> {
        self.inner
            .set_shadow_settings(ShadowSettings {
                enabled,
                cascades,
                atlas_resolution,
                distance,
                lambda,
                pcf_radius,
                depth_bias,
            })
            .map_err(py_err)
    }

    fn render_passes(&self) -> PyResult<Vec<String>> {
        self.inner.render_passes().map_err(py_err)
    }

    fn set_pass_enabled(&self, pass: &str, enabled: bool) -> PyResult<()> {
        self.inner.set_pass_enabled(pass, enabled).map_err(py_err)
    }

    fn is_pass_enabled(&self, pass: &str) -> PyResult<bool> {
        self.inner.is_pass_enabled(pass).map_err(py_err)
    }

    /// 返回 `(draw_calls, vertices, indices, missing_materials)`；尚未渲染过时为 None。
    fn render_stats(&self) -> Option<(usize, usize, usize, usize)> {
        self.inner.render_stats().map(|stats| {
            (
                stats.draw_calls,
                stats.vertices,
                stats.indices,
                stats.missing_materials,
            )
        })
    }

    /// 最近一帧 GPU pass 计时 `[(name, duration_ms), ...]`。
    fn pass_timings(&self) -> Vec<(String, f64)> {
        self.inner
            .pass_timings()
            .into_iter()
            .map(|timing| (timing.name, timing.duration_ms))
            .collect()
    }

    fn set_pass_timing_enabled(&self, enabled: bool) -> PyResult<()> {
        self.inner.set_pass_timing_enabled(enabled).map_err(py_err)
    }

    fn pass_timing_enabled(&self) -> bool {
        self.inner.pass_timing_enabled()
    }

    fn resolution(&self) -> PyResult<(u32, u32)> {
        let resolution = self.inner.resolution().map_err(py_err)?;
        Ok((resolution[0], resolution[1]))
    }

    fn set_resolution(&self, width: u32, height: u32) -> PyResult<()> {
        self.inner.set_resolution(width, height).map_err(py_err)
    }
}

fn path_kind(info: &RenderPathInfo) -> &'static str {
    info.path.as_str()
}

#[pyclass(name = "IForwardPlus")]
pub struct PyIForwardPlus {
    inner: Arc<dyn IForwardPlus>,
}

#[pymethods]
impl PyIForwardPlus {
    #[getter]
    fn interface_name(&self) -> &'static str {
        "IForwardPlus"
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn is_active(&self) -> bool {
        self.inner.is_active()
    }

    /// 请求渲染线程切换到 Forward+（下一帧生效）。
    fn activate(&self) -> PyResult<()> {
        self.inner.activate().map_err(py_err)
    }

    fn kind(&self) -> &'static str {
        path_kind(&self.inner.info())
    }

    fn display_name(&self) -> String {
        self.inner.info().display_name
    }

    fn uses_render_graph(&self) -> bool {
        self.inner.info().uses_render_graph
    }

    fn supports_shadows(&self) -> bool {
        self.inner.info().supports_shadows
    }

    fn passes(&self) -> Vec<String> {
        self.inner.info().passes
    }

    fn description(&self) -> String {
        self.inner.info().description
    }
}

#[pyclass(name = "IDeferredPlus")]
pub struct PyIDeferredPlus {
    inner: Arc<dyn IDeferredPlus>,
}

#[pymethods]
impl PyIDeferredPlus {
    #[getter]
    fn interface_name(&self) -> &'static str {
        "IDeferredPlus"
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn is_active(&self) -> bool {
        self.inner.is_active()
    }

    /// 请求渲染线程切换到 Deferred+（下一帧生效）。
    fn activate(&self) -> PyResult<()> {
        self.inner.activate().map_err(py_err)
    }

    fn kind(&self) -> &'static str {
        path_kind(&self.inner.info())
    }

    fn display_name(&self) -> String {
        self.inner.info().display_name
    }

    fn uses_render_graph(&self) -> bool {
        self.inner.info().uses_render_graph
    }

    fn supports_shadows(&self) -> bool {
        self.inner.info().supports_shadows
    }

    fn passes(&self) -> Vec<String> {
        self.inner.info().passes
    }

    fn description(&self) -> String {
        self.inner.info().description
    }
}

// ---------------------------------------------------------------------------
// EngineInterfaces 统一入口
// ---------------------------------------------------------------------------

/// `bridge.interfaces` 返回的容器：一次拿到全部 13 个接口的 Python 包装。
///
/// 字段里的 `Arc<dyn I...>` 是 Rust trait 对象；Python 侧只能通过对应的
/// `I...` 类调用，不能绕过接口访问子系统。
#[pyclass(name = "EngineInterfaces")]
pub struct PyEngineInterfaces {
    physics: Arc<dyn IPhysics>,
    winit: Arc<dyn IWinit>,
    ui: Arc<dyn IUI>,
    audio: Arc<dyn IAudio>,
    mesh: Arc<dyn IMesh>,
    material: Arc<dyn IMaterial>,
    animation: Arc<dyn IAnimation>,
    camera: Arc<dyn ICamera>,
    scene: Arc<dyn IScene>,
    render: Arc<dyn IRender>,
    pbr: Arc<dyn IPbr>,
    deferred_plus: Arc<dyn IDeferredPlus>,
    forward_plus: Arc<dyn IForwardPlus>,
}

pub(crate) fn engine_interfaces(bridge: &EngineBridge) -> PyEngineInterfaces {
    PyEngineInterfaces {
        physics: Arc::new(EnginePhysics {
            client: bridge.physics.clone(),
        }),
        winit: Arc::new(FrameWinit {
            input: bridge.input,
        }),
        ui: bridge
            .interfaces
            .ui
            .clone()
            .unwrap_or_else(|| Arc::new(UnavailableUi)),
        audio: bridge
            .interfaces
            .audio
            .clone()
            .unwrap_or_else(|| Arc::new(UnavailableAudio)),
        mesh: Arc::new(EngineMesh),
        material: Arc::new(FrameMaterials {
            scene: bridge.scene,
        }),
        animation: Arc::new(FrameAnimation {
            scene: bridge.scene,
        }),
        camera: Arc::new(FrameCamera {
            camera: bridge.camera,
        }),
        scene: Arc::new(FrameScene {
            scene: bridge.scene,
        }),
        render: Arc::new(EngineRender {
            runtime: bridge.interfaces.render_runtime.clone(),
            path: bridge.interfaces.render_path.clone(),
        }),
        pbr: Arc::new(FramePbr {
            scene: bridge.scene,
        }),
        deferred_plus: Arc::new(EngineDeferredPlus {
            runtime: bridge.interfaces.render_path.clone(),
        }),
        forward_plus: Arc::new(EngineForwardPlus {
            runtime: bridge.interfaces.render_path.clone(),
        }),
    }
}

#[pymethods]
impl PyEngineInterfaces {
    #[getter]
    fn physics(&self) -> PyIPhysics {
        PyIPhysics {
            inner: self.physics.clone(),
        }
    }

    #[getter]
    fn winit(&self) -> PyIWinit {
        PyIWinit {
            inner: self.winit.clone(),
        }
    }

    #[getter]
    fn ui(&self) -> PyIUI {
        PyIUI {
            inner: self.ui.clone(),
        }
    }

    #[getter]
    fn audio(&self) -> PyIAudio {
        PyIAudio {
            inner: self.audio.clone(),
        }
    }

    #[getter]
    fn mesh(&self) -> PyIMesh {
        PyIMesh {
            inner: self.mesh.clone(),
        }
    }

    #[getter]
    fn material(&self) -> PyIMaterial {
        PyIMaterial {
            inner: self.material.clone(),
        }
    }

    #[getter]
    fn animation(&self) -> PyIAnimation {
        PyIAnimation {
            inner: self.animation.clone(),
        }
    }

    #[getter]
    fn camera(&self) -> PyICamera {
        PyICamera {
            inner: self.camera.clone(),
        }
    }

    #[getter]
    fn scene(&self) -> PyIScene {
        PyIScene {
            inner: self.scene.clone(),
        }
    }

    #[getter]
    fn render(&self) -> PyIRender {
        PyIRender {
            inner: self.render.clone(),
        }
    }

    #[getter]
    fn pbr(&self) -> PyIPbr {
        PyIPbr {
            inner: self.pbr.clone(),
        }
    }

    #[getter]
    fn forward_plus(&self) -> PyIForwardPlus {
        PyIForwardPlus {
            inner: self.forward_plus.clone(),
        }
    }

    #[getter]
    fn deferred_plus(&self) -> PyIDeferredPlus {
        PyIDeferredPlus {
            inner: self.deferred_plus.clone(),
        }
    }

    /// 按接口名取对象：`bridge.interfaces.get("IPhysics")`。
    fn get(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let object = match name {
            "IPhysics" | "physics" => Py::new(py, self.physics())?.into_any(),
            "IWinit" | "winit" => Py::new(py, self.winit())?.into_any(),
            "IUI" | "ui" => Py::new(py, self.ui())?.into_any(),
            "IAudio" | "audio" => Py::new(py, self.audio())?.into_any(),
            "IMesh" | "mesh" => Py::new(py, self.mesh())?.into_any(),
            "IMaterial" | "material" => Py::new(py, self.material())?.into_any(),
            "IAnimation" | "animation" => Py::new(py, self.animation())?.into_any(),
            "ICamera" | "camera" => Py::new(py, self.camera())?.into_any(),
            "IScene" | "scene" => Py::new(py, self.scene())?.into_any(),
            "IRender" | "render" => Py::new(py, self.render())?.into_any(),
            "IPbr" | "pbr" => Py::new(py, self.pbr())?.into_any(),
            "IDeferredPlus" | "deferred_plus" => Py::new(py, self.deferred_plus())?.into_any(),
            "IForwardPlus" | "forward_plus" => Py::new(py, self.forward_plus())?.into_any(),
            other => {
                return Err(PyRuntimeError::new_err(format!(
                    "unknown engine interface: {other}"
                )));
            }
        };
        Ok(object)
    }

    /// `bridge.interfaces["IPhysics"]` 等价于 `get("IPhysics")`。
    fn __getitem__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        self.get(py, name)
    }

    #[staticmethod]
    fn names() -> Vec<&'static str> {
        vec![
            "IPhysics",
            "IWinit",
            "IUI",
            "IAudio",
            "IMesh",
            "IMaterial",
            "IAnimation",
            "ICamera",
            "IScene",
            "IRender",
            "IPbr",
            "IDeferredPlus",
            "IForwardPlus",
        ]
    }
}

pub(crate) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PyIPhysics>()?;
    module.add_class::<PyIWinit>()?;
    module.add_class::<PyIUI>()?;
    module.add_class::<PyIAudio>()?;
    module.add_class::<PyIMesh>()?;
    module.add_class::<PyIMaterial>()?;
    module.add_class::<PyIAnimation>()?;
    module.add_class::<PyICamera>()?;
    module.add_class::<PyIScene>()?;
    module.add_class::<PyIRender>()?;
    module.add_class::<PyIPbr>()?;
    module.add_class::<PyIForwardPlus>()?;
    module.add_class::<PyIDeferredPlus>()?;
    module.add_class::<PyEngineInterfaces>()?;
    Ok(())
}
