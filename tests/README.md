# tests — 最小测试资产库与离屏渲染 golden

- `assets/models/triangle.gltf` + `triangle.bin`：最小 glTF 模型（单三角形，无材质）。
- `assets/textures/red.png`：4×4 纯红 PNG。
- `assets/materials/red.material.json`：v2 材质（标量 + `base_color` 贴图槽引用 `red.png`）。
- `assets/scenes/basic.scene.json`：基础场景（glTF 模型 + 程序化立方体 + 环境光/方向光）。

## 离屏渲染 golden

`crates/game_runtime` 的 `headless_scene_render_matches_golden` 测试用 headless wgpu
渲染 `basic.scene.json`（128×96，Forward+）并读回像素，与 `golden/basic_128x96.rgba`
（原始 RGBA8，按行排列）做带容差比较（平均通道差 < 3.0、大差异像素占比 ≤ 2%），同
时检查画面确实画出了几何（非背景像素 > 5%）。没有可用 GPU 适配器时测试直接跳过。

更新基线（换 GPU/渲染改动后需要人工确认差异）：

```bash
cd crates/game_runtime && GEESE_UPDATE_GOLDEN=1 cargo test --lib headless_scene_render_matches_golden
```
