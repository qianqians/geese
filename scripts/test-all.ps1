# 逐 crate 运行 cargo test（仓库没有 Cargo workspace，各 crate 独立构建）。
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

$crates = @(
  "asset", "audio", "avatar", "camera", "config", "ecs", "event", "i18n",
  "input", "material", "math", "navmesh", "physics", "render", "save",
  "scene", "terrain", "ui", "vfx"
)

foreach ($crate in $crates) {
  Write-Host "==> cargo test: crates/$crate"
  Push-Location (Join-Path $root "crates/$crate")
  cargo test
  if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
  Pop-Location
}

Write-Host "==> cargo test: crates/game_runtime"
Push-Location (Join-Path $root "crates/game_runtime")
cargo test
if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
Pop-Location

Write-Host "==> cargo test: tools/cli"
Push-Location (Join-Path $root "tools/cli")
cargo test
if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
Pop-Location

Write-Host "全部 crate 测试通过。"
