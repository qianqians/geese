# `geese run --watch` 热重载实跑验证

> 日期：2026-12-24
> 环境：Windows 桌面（Vulkan/GPU 可用），`geese_game` debug 构建，`RUST_LOG=geese_game=info,wgpu_core=warn,wgpu_hal=warn,wgpu=warn,naga=warn,notify=warn`。
> 工程：`.thinkrail/context/_work/watch-e2e`（`geese create proj` 生成后临时改造：默认场景 plane 物件 + `scripts/spin.py` behavior + `assets/materials/plane.material.json` v2 补丁）。

## 结论

**通过**：同一个 `geese_game.exe` 进程（PID 84280）全程未重启，依次完成了材质、脚本、场景三类热重载。

实跑中发现并修复了一个真实缺陷：`ProjectWatcher` 原先只监听 `<project>/assets/`，而场景脚本按约定在 `<project>/scripts/`（不在 assets 下），导致 `.py` 改动的 notifiy 事件收不到、脚本热重载不触发。已修复为额外监听 `scripts/` 以及场景中声明的脚本所在目录（commit `84a76c0`），并补了回归单测。

## 启动

```bash
cd .thinkrail/context/_work/watch-e2e
RUST_LOG='geese_game=info,wgpu_core=warn,wgpu_hal=warn,wgpu=warn,naga=warn,notify=warn' \
  geese run --watch > watch.log 2>&1
```

启动日志（节选）：

```text
Loaded scene: 1 objects, 1 nodes
[material] 场景材质 6 个；内置兜底追加 5 个；.material.json 覆盖 1 个、新增 0 个；贴图加载 0 个，失败 0 个
[hot-reload] 已启用文件监听：...\watch-e2e\assets
[behavior] 实例化 1 个脚本
spin start v1 51e1f586-cdb2-49f4-b92a-45cb1bb9fc84
```

## 1) 脚本热重载（`scripts/spin.py`: v1 → v2）

改文件后约 1 秒：

```text
[hot-reload] 检测到变更：scripts/spin.py（材质=false，场景=false，脚本=true）
spin end v1
[behavior] 实例化 1 个脚本
spin start v2 2435ec98-3f3e-465a-b7f9-2b082c9baf77
```

- 旧实例先 `end()`，模块缓存清空后重新读盘，产生新的 `entity_id` 并 `start()`。
- 同一 PID（84280）。

## 2) 材质热重载（`assets/materials/plane.material.json`: roughness 0.4 → 0.65）

```text
[hot-reload] 检测到变更：assets/materials/plane.material.json（材质=true，场景=false，脚本=false）
[hot-reload] 材质已重载：覆盖 1 个、新增 0 个；贴图加载 0 个，失败 0 个
```

- 场景节点/物理/脚本没有被重建，只重建材质库并清空 GPU 资源缓存。
- 同一 PID（84280）。

## 3) 场景热重载（`assets/scenes/default.scene.json`: 方向光 intensity 1.2 → 1.5）

```text
[hot-reload] 检测到变更：assets/scenes/default.scene.json（材质=false，场景=true，脚本=false）
Loaded scene: 1 objects, 1 nodes
[material] 场景材质 6 个；内置兜底追加 5 个；.material.json 覆盖 1 个、新增 0 个；贴图加载 0 个，失败 0 个
[hot-reload] 场景已重载：1 个对象，1 个节点（相机状态保留）
spin end v2
[behavior] 实例化 1 个脚本
spin start v2 bbe7d506-5315-4c89-ba08-1e809b0da2f9
```

- 场景与材质重新加载、物理世界重建、相机状态保留；脚本按新场景重新实例化。
- 同一 PID（84280）。

## 修复与回归

- `crates/game_runtime/src/hot_reload.rs`：`ProjectWatcher::start` 额外监听 `<project>/scripts/`（存在时），新增 `start_with_dirs` 接收场景声明的其它脚本目录。
- `crates/game_runtime/src/lib.rs`：启动 watcher 前从场景收集脚本父目录；新增 `script_dirs_for_paths` 纯函数与单测。
- 单测：`cd crates/game_runtime && cargo test --lib` → **12 passed**（新增 `project_watcher_reports_script_change_outside_assets`、`script_dirs_collects_existing_declared_parents`）。
- 文档：`crates/game_runtime/SPEC.md` 热重载监听范围同步更新。

## 备注

- `RUST_LOG=info` 会被 `wgpu_core` 的 `Device::maintain` 刷屏；调热重载时建议使用上面的定向过滤。
- 启动日志 `[hot-reload] 已启用文件监听：<assets>` 只打印了 assets 路径，实际还监听了 scripts/（仅日志文案不全，无功能影响）。
