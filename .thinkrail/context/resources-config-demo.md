# 资源面板与 `geese config` 实跑效果

演示工程：`.thinkrail/context/_work/demo-resources`（由 `geese create proj` 建出，放入模型、贴图、材质、Prefab、动画 sidecar、动画图、UI、脚本、音频并执行过 `geese cook`）。

## 1. 场景编辑器「资源」面板

![场景编辑器资源面板](ui-check/resources-panel-demo.png)

- 左栏「资源」统一扫描 `assets/**` 与 `scripts/**/*.py`，按类型分组：模型(1)、贴图(2)、材质(1)、场景(1)、Prefab(1)、动画(1)、动画图(1)、UI(1)、脚本(1)、音频(1)、着色器(29)。
- 顶部有搜索框与「类型」下拉筛选；模型条目（`animated.gltf`）保留拖拽到中间视口，其余只读。
- 截图里中间 3D 视口是真实渲染（默认场景地面），右侧 Inspector/场景 JSON、左侧层级大纲均正常工作。

## 2. 资产清单（含 `.import.json` 烘焙状态）

`geese assets` 实际输出：

```text
TYPE             SIZE  COOKED       REFS           PATH
anim_graph      212 B  -            d0/r0          assets/anim_graphs/player.anim-graph.json
audio            16 B  -            d0/r0          assets/audio/hit.wav
material        184 B  -            d1/r0          assets/materials/red.material.json
other           132 B  -            d0/r1          assets/models/animated.bin
model          2.7 KB  up_to_date   d1/r1          assets/models/animated.gltf
animation      1.4 KB  -            d1/r0          assets/models/animated.gltf.anim.json
prefab          933 B  -            d0/r0          assets/prefabs/demo.prefab.json
scene           749 B  -            d0/r0          assets/scenes/default.scene.json
texture          74 B  needs_cook   d0/r0          assets/textures/blue.png
texture          75 B  up_to_date   d0/r1          assets/textures/red.png
ui               61 B  -            d0/r0          assets/ui/hud.ui.json
script           78 B  -            d0/r0          scripts/spin.py
```

`red.png` 带 `.import.json`（`rgba8unorm-srgb`）且已烘焙 → `up_to_date`；`blue.png` 是烘焙后新加的 → `needs_cook`。

## 3. `geese config get/set` 实际效果

```text
$ geese config get project.name
demo-resources

$ geese config get camera
[camera]
type = "Free"
fov = 60
z_near = 0.1
z_far = 1000
eye_height = 1.7
follow_offset = [0, 5, 8]
follow_smooth = 0.1

$ geese config set camera.fov 75
已设置 camera.fov = 75

$ geese config set player.move_speed 7
已设置 player.move_speed = 7

$ geese config get player.move_speed
7

$ geese config set project.name '""'
geese: project.name 校验失败：project.name 不能为空   # exit=1，不写盘
```

写回后的 `config/project.toml` 保留了原始注释和键序（只改了 `fov = 75`，自动补出 `[player]` 段）：

```toml
# demo-resources 项目配置
# 由 `geese create proj` 生成

[project]
name = "demo-resources"
template = "empty"
scene = "assets/scenes/default.scene.json"

[camera]
type = "Free"
fov = 75
z_near = 0.1
z_far = 1000
eye_height = 1.7
follow_offset = [0, 5, 8]
follow_smooth = 0.1

[player]
move_speed = 7
```

`geese validate`：`校验结果：通过（共检查 5 个文件）`（默认同时检查了 `config/project.toml` 与 `.import.json` 等文件）。
