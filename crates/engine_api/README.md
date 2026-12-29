# engine_api — Rust 接口层与 Python 调用约定

`engine_api` 只定义 trait 和数据对象，不依赖 PyO3。所有接口实现和 PyO3 包装都在
`py_engine`；`game_runtime` 只作为宿主提供音频命令队列和渲染线程回调，不依赖
`engine_api`，也不实现这些 trait。

## 接口一览

| Rust trait | Python 类 | Python 入口 | 当前后端 |
| --- | --- | --- | --- |
| `IPhysics` | `IPhysics` | `bridge.interfaces.physics` | `PhysicsClient`（异步命令 + 最近快照） |
| `IWinit` | `IWinit` | `bridge.interfaces.winit` | winit → `InputState` 的帧输入快照 |
| `IUI` | `IUI` | `bridge.interfaces.ui` | 默认不可用；宿主可用 `EngineBridge::with_ui` 注入 |
| `IAudio` | `IAudio` | `bridge.interfaces.audio` | `py_engine::QueuedAudio`（宿主提供入队回调，`game_runtime` 消费队列） |
| `IMesh` | `IMesh` | `bridge.interfaces.mesh` | 全局网格注册表与程序化网格构建 |
| `IMaterial` | `IMaterial` | `bridge.interfaces.material` | 全局材质注册表 + 场景材质库 |
| `IAnimation` | `IAnimation` | `bridge.interfaces.animation` | 场景动画片段查询 |
| `ICamera` | `ICamera` | `bridge.interfaces.camera` | 当前帧 `Camera` |
| `IScene` | `IScene` | `bridge.interfaces.scene` | 当前帧 `Scene` |
| `IRender` | `IRender` | `bridge.interfaces.render` | 全局灯光 / 环境光注册表 |
| `IPbr` | `IPbr` | `bridge.interfaces.pbr` | 场景材质的 PBR 因子 |
| `IForwardPlus` | `IForwardPlus` | `bridge.interfaces.forward_plus` | `py_engine` 路径实现 + render thread 的真实 `WgpuSceneRenderer`；支持 `activate()` / `is_active()` |
| `IDeferredPlus` | `IDeferredPlus` | `bridge.interfaces.deferred_plus` | `py_engine` 路径实现 + render thread 的真实 `WgpuSceneRenderer`；支持 `activate()` / `is_active()` |

## Python 调用

`EngineBridge` 的 `interfaces` 属性是唯一入口；每个属性返回只把方法转发给 Rust trait
对象的 `I...` 对象。仍然支持用接口名索引：

```python
api = bridge.interfaces

if api.winit.key_pressed("Space"):
    api.physics.apply_impulse(player_body, 0.0, 5.0, 0.0)

mesh = api.mesh.build_cube(1.0, 1.0, 1.0, mat)
entity_id, node = api.scene.add_dynamic_with_material(
    mesh, mat, 0.0, 1.0, 0.0, 1.0, 1.0, 1.0)
api.scene.node_set_translation(node, 1.0, 2.0, 3.0)

api.render.clear_lights()
api.render.add_directional((0.0, -1.0, 0.0), (1.0, 1.0, 1.0), 1.0)
api.pbr.set_emissive(mat, 0.1, 0.2, 0.3)

api.deferred_plus.activate()       # 渲染线程在下一帧切换到 Deferred+
# 下一帧之后：
# print(api.deferred_plus.is_active())   -> True
# api.forward_plus.activate()           # 再切回 Forward+

physics = api.get("IPhysics")      # 或 api["IPhysics"]
assert physics.interface_name == "IPhysics"
print(api.names())                 # 13 个接口名
```

`EngineBridge.interfaces` 返回的容器和现有 `EngineBridge` 一样是**帧局部**的：
只应在当前 `update(bridge, dt)` 回调内使用，不要缓存到下一帧。

## 约定

- Rust 侧所有 trait 继承 `IEngineInterface`：`interface_name()` 返回稳定的 `I...`
  名称，`is_available()` 表示当前宿主是否接入了真实后端。
- 参数错误 / 未接入后端返回 `EngineError`；Python 包装统一抛 `RuntimeError`。
- `IUI` 当前只有默认不可用实现。接入时用 `EngineBridge::with_ui` 注入
  `Arc<dyn IUI>`；Python 接口无需变化。
- `IForwardPlus` / `IDeferredPlus` 除了能力与 pass 描述，还会把 `activate()` 请求发给
  render thread；渲染线程重建 `WgpuSceneRenderer` 后 `is_active()` 才变为 true
  （异步、下一帧生效），初始路径仍由工程配置决定。两条路径消费同一份由
  `IScene` / `ICamera` / `IRender` / `IPbr` / `IMesh` / `IAnimation` 维护的场景快照。
- 旧的扁平 `bridge.physics_*` / `bridge.scene_*` 方法保留用于兼容旧脚本，新脚本应调用
  `bridge.interfaces` 下的接口对象。

## IRender 扩展

`bridge.interfaces.render` 除了灯光/环境光外还提供：

- 灯光：`add_directional` / `add_point` / `add_spot` 返回索引；`light(i)` 返回字典
  （`{"type": "directional|point|spot", ...}`），`lights()`、`set_light(i, dict)`、
  `remove_light(i)` 可查询/修改/删除已有灯光。删除后后续索引会前移。
- 后处理：`post_process_settings()` / `set_post_process_settings(enabled,
  tonemap_enabled, exposure, bloom_enabled, bloom_threshold, bloom_intensity)`。
  渲染线程按这些参数重建 ACES + Bloom 链；`enabled=false` 时直接输出到 surface。
- 阴影：`shadow_settings()` / `set_shadow_settings(enabled, cascades,
  atlas_resolution, distance, lambda, pcf_radius, depth_bias)` 保存配置。
  注意当前 Forward+ 着色器还没有 shadow map 采样，Deferred+ 也不支持阴影，因此
  这些值目前是配置状态，不会改变画面阴影。
- Pass：`render_passes()`、`set_pass_enabled(name, enabled)`、`is_pass_enabled(name)`。
  `post_process` / `tonemap` / `bloom` 会实际生效；`shadow` 只切配置；
  `cluster_culling` / `forward_main` / `deferred_geometry` / `deferred_lighting`
  是必需 pass，不能关闭。
- 统计：`render_stats()` 返回 `(draw_calls, vertices, indices, missing_materials)`
  或 `None`；`set_pass_timing_enabled(True)` 后 `pass_timings()` 返回
  `[(name, duration_ms), ...]`（目前只有 Forward+ 有 GPU pass 计时，Deferred+ 为空）。
- 分辨率：`resolution()` 返回最近一次实际渲染目标的物理像素尺寸；
  `set_resolution(width, height)` 向渲染线程请求调整窗口大小，异步生效。
