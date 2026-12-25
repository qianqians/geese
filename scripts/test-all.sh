#!/usr/bin/env bash
# 逐 crate 运行 cargo test（仓库没有 Cargo workspace，各 crate 独立构建）。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

CRATES=(
  asset audio avatar camera config ecs event i18n input material math
  navmesh physics render save scene terrain ui vfx
)

for crate in "${CRATES[@]}"; do
  echo "==> cargo test: crates/$crate"
  (cd "$ROOT/crates/$crate" && cargo test)
done

echo "==> cargo test: crates/game_runtime"
(cd "$ROOT/crates/game_runtime" && cargo test)

echo "==> cargo test: tools/cli"
(cd "$ROOT/tools/cli" && cargo test)

echo "全部 crate 测试通过。"
