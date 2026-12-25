#!/usr/bin/env python3
"""检查 RPC 生成代码（`.juggle` → Python/TS 桩）是否与当前 IDL + 生成器一致。

做法：把 `crates/physics/proto` 与 `sample/proto` 的 IDL 重新生成到临时目录，
再与仓库里跟踪的生成文件逐字节比较（只读，不改动工作区）。

用法：`python3 scripts/check_rpc_gen.py`
退出码：0 一致 / 1 存在缺失、差异或过期文件。
"""

from __future__ import annotations

import filecmp
import subprocess
import sys

# Windows 控制台/重定向时统一按 UTF-8 输出中文
try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
except Exception:
    pass
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
RPC = REPO / "rpc"


def run_generator(args: list[str]) -> None:
    subprocess.run(
        [sys.executable, *args],
        cwd=RPC,
        check=True,
        stdout=subprocess.DEVNULL,
    )


def main() -> int:
    if not (RPC / "genc2h.py").is_file():
        print(f"找不到 rpc 生成器目录：{RPC}", file=sys.stderr)
        return 2

    physics_proto = REPO / "crates/physics/proto"
    sample_proto = REPO / "sample/proto/proto"

    with tempfile.TemporaryDirectory(prefix="geese-rpc-gen-") as raw_tmp:
        tmp = Path(raw_tmp)
        physics_client = tmp / "physics/client"
        physics_server = tmp / "physics/server"
        sample_client_py = tmp / "sample/client_py"
        sample_server_py = tmp / "sample/server_py"
        sample_client_ts = tmp / "sample/client_ts"
        for directory in (
            physics_client,
            physics_server,
            sample_client_py,
            sample_server_py,
            sample_client_ts,
        ):
            directory.mkdir(parents=True, exist_ok=True)

        jobs = [
            # 物理模块（crates/physics/gen.sh 等价）
            [
                "genc2h.py",
                "python",
                str(physics_proto / "client_call_hub"),
                str(physics_proto / "common"),
                str(physics_client),
                str(physics_server),
            ],
            [
                "genh2c.py",
                "python",
                str(physics_proto / "hub_call_client"),
                str(physics_proto / "common"),
                str(physics_client),
                str(physics_server),
            ],
            # sample（sample/proto/gen.bat 等价）
            [
                "genc2h.py",
                "python",
                str(sample_proto / "client_call_hub"),
                str(sample_proto / "common"),
                str(sample_client_py),
                str(sample_server_py),
            ],
            [
                "genc2h.py",
                "ts",
                str(sample_proto / "client_call_hub"),
                str(sample_proto / "common"),
                str(sample_client_ts),
            ],
            [
                "genh2c.py",
                "python",
                str(sample_proto / "hub_call_client"),
                str(sample_proto / "common"),
                str(sample_client_py),
                str(sample_server_py),
            ],
            [
                "genh2c.py",
                "ts",
                str(sample_proto / "hub_call_client"),
                str(sample_proto / "common"),
                str(sample_client_ts),
            ],
            [
                "genh2h.py",
                "python",
                str(sample_proto / "hub_call_hub"),
                str(sample_proto / "common"),
                str(sample_server_py),
            ],
        ]
        for args in jobs:
            run_generator(args)

        cases = [
            (physics_client, REPO / "crates/physics/python/client", ("_cli.py", "_svr.py")),
            (physics_server, REPO / "crates/physics/python/server", ("_cli.py", "_svr.py")),
            (sample_client_py, REPO / "sample/client/py/engine", ("_cli.py", "_svr.py")),
            (sample_server_py, REPO / "sample/server/src/engine", ("_cli.py", "_svr.py")),
            (sample_client_ts, REPO / "sample/client/ts/engine", ("_cli.ts",)),
        ]

        errors: list[str] = []
        checked = 0
        for generated_dir, repo_dir, suffixes in cases:
            generated = sorted(p for p in generated_dir.iterdir() if p.is_file())
            generated_names = {p.name for p in generated}
            for path in generated:
                checked += 1
                target = repo_dir / path.name
                if not target.is_file():
                    errors.append(f"缺少生成文件：{target.relative_to(REPO)}")
                elif not filecmp.cmp(path, target, shallow=False):
                    errors.append(f"生成文件不一致：{target.relative_to(REPO)}")
            # 仓库里多出来的旧生成文件（按后缀识别，忽略手写子目录如 engine/）
            if repo_dir.is_dir():
                for existing in sorted(repo_dir.iterdir()):
                    if not existing.is_file():
                        continue
                    if not any(existing.name.endswith(suffix) for suffix in suffixes):
                        continue
                    if existing.name not in generated_names:
                        errors.append(
                            f"仓库存在不再生成的旧文件：{existing.relative_to(REPO)}"
                        )

    if errors:
        print(f"RPC 生成一致性检查失败（检查 {checked} 个文件，{len(errors)} 个问题）：")
        for error in errors:
            print(f"  - {error}")
        print(
            "\n修复：重新运行生成器（bash crates/physics/gen.sh 与 sample/proto 里的生成命令）并提交更新。"
        )
        return 1
    print(f"RPC 生成一致性检查通过：{checked} 个生成文件与 IDL/生成器一致。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
