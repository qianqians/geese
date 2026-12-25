#!/usr/bin/env python3
"""检查 Thrift 生成的 Rust/TS 代码是否与 `crates/proto/proto/*.thrift` 一致。

- Rust：用 thrift 编译器生成到临时目录，与 `crates/proto/src/{common,client,gate,hub,dbproxy}.rs` 逐字节比较；
  要求 thrift 版本 0.19.0（与当前提交的生成代码一致），版本不符时跳过并提示，避免误报；
- TS：用 `crates/proto/node_modules` 中的 `thrift-typescript` 生成到临时目录，与
  `expand/ts/engine/proto/` 递归比较（含旧文件检测）；工具缺失时跳过并提示
  （`npm ci --prefix crates/proto` 安装）。

用法：`python3 scripts/check_thrift_gen.py`
退出码：0 一致或工具不满足条件而跳过 / 1 存在差异。
"""

from __future__ import annotations

import filecmp
import os
import re
import shutil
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
PROTO = REPO / "crates/proto"
THRIFT_FILES = ["common", "client", "gate", "hub", "dbproxy"]
TS_FILES = ["common.thrift", "client.thrift", "gate.thrift"]
EXPECTED_THRIFT_VERSION = "0.19.0"


def find_thrift() -> str | None:
    candidates: list[str | None] = [os.environ.get("THRIFT"), shutil.which("thrift")]
    windows = REPO / "tools/thrift/windows/thrift.exe"
    if windows.is_file():
        candidates.append(str(windows))
    for candidate in candidates:
        if candidate and Path(candidate).is_file():
            return candidate
    return None


def thrift_version(thrift: str) -> str | None:
    try:
        output = subprocess.run(
            [thrift, "--version"], capture_output=True, text=True, check=True
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return None
    match = re.search(r"(\d+\.\d+\.\d+)", output)
    return match.group(1) if match else None


def find_ts_generator() -> list[str] | None:
    entry = (
        PROTO
        / "node_modules/@creditkarma/thrift-typescript/dist/main/bin/index.js"
    )
    node = shutil.which("node")
    if entry.is_file() and node:
        return [node, str(entry)]
    tool = shutil.which("thrift-typescript")
    if tool:
        return [tool]
    return None


def check_rust(errors: list[str]) -> int:
    thrift = find_thrift()
    if not thrift:
        print("跳过 Thrift Rust 生成检查：找不到 thrift 编译器（安装 thrift-compiler / 设置 THRIFT 环境变量）")
        return 0
    version = thrift_version(thrift)
    if version != EXPECTED_THRIFT_VERSION:
        print(
            f"跳过 Thrift Rust 生成检查：需要 thrift {EXPECTED_THRIFT_VERSION}，当前 {version or '未知'}（不同版本生成样板代码不同）"
        )
        return 0

    checked = 0
    tmp_root = REPO / "target"
    tmp_root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="geese-thrift-rs-", dir=tmp_root) as raw_tmp:
        out = Path(raw_tmp)
        for name in THRIFT_FILES:
            rel_out = os.path.relpath(out, PROTO)
            subprocess.run(
                [thrift, "-out", rel_out, "--gen", "rs", f"proto/{name}.thrift"],
                cwd=PROTO,
                check=True,
                stdout=subprocess.DEVNULL,
            )
        for generated in sorted(out.iterdir()):
            if generated.suffix != ".rs":
                continue
            checked += 1
            target = PROTO / "src" / generated.name
            if not target.is_file():
                errors.append(f"缺少 Thrift Rust 生成文件：{target.relative_to(REPO)}")
            elif not filecmp.cmp(generated, target, shallow=False):
                errors.append(f"Thrift Rust 生成文件不一致：{target.relative_to(REPO)}")
    print(f"Thrift Rust 生成检查：{checked} 个文件。")
    return checked


def check_ts(errors: list[str]) -> int:
    generator = find_ts_generator()
    if not generator:
        print(
            "跳过 Thrift TS 生成检查：找不到 thrift-typescript（在 crates/proto 运行 `npm ci` 安装）"
        )
        return 0

    checked = 0
    tmp_root = REPO / "target"
    tmp_root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="geese-thrift-ts-", dir=tmp_root) as raw_tmp:
        out = Path(raw_tmp)
        subprocess.run(
            generator
            + [
                "--target",
                "apache",
                "--sourceDir",
                "./proto",
                "--outDir",
                os.path.relpath(out, PROTO),
                *TS_FILES,
            ],
            cwd=PROTO,
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        target_dir = REPO / "expand/ts/engine/proto"
        generated_names = {path.name for path in out.iterdir() if path.is_file()}
        for generated in sorted(out.iterdir()):
            if not generated.is_file():
                continue
            checked += 1
            target = target_dir / generated.name
            if not target.is_file():
                errors.append(f"缺少 Thrift TS 生成文件：{target.relative_to(REPO)}")
            elif not filecmp.cmp(generated, target, shallow=False):
                errors.append(f"Thrift TS 生成文件不一致：{target.relative_to(REPO)}")
        if target_dir.is_dir():
            for existing in sorted(target_dir.iterdir()):
                if (
                    existing.is_file()
                    and existing.suffix == ".ts"
                    and existing.name not in generated_names
                ):
                    errors.append(
                        f"仓库存在不再生成的旧 TS 文件：{existing.relative_to(REPO)}"
                    )
    print(f"Thrift TS 生成检查：{checked} 个文件。")
    return checked


def main() -> int:
    errors: list[str] = []
    check_rust(errors)
    check_ts(errors)
    if errors:
        print(f"Thrift 生成一致性检查失败（{len(errors)} 个问题）：")
        for error in errors:
            print(f"  - {error}")
        print(
            "\n修复：运行 crates/proto/gen_proto.sh（或 Windows 的 gen_proto.bat）后提交生成更新。"
        )
        return 1
    print("Thrift 生成一致性检查通过。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
