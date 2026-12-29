# -*- coding: UTF-8 -*-
"""func_monitor 单元测试（不依赖 pyhub 原生扩展，裸 Python 3.12+ 即可运行）。

使用：``python server/engine/tests/test_func_monitor.py``（推荐，无需构建）。
构建好 pyhub 后也可在 server/ 目录下 ``python -m engine.tests.test_func_monitor``。
Python < 3.12（无 sys.monitoring）时整体跳过。
"""
from __future__ import annotations

import asyncio
import os
import sys
import types
import unittest

_HERE = os.path.dirname(os.path.realpath(__file__))
_ENGINE = os.path.dirname(_HERE)
if _ENGINE not in sys.path:
    sys.path.insert(0, _ENGINE)

import func_monitor  # noqa: E402


def sample_add(a, b):
    return a + b


def sample_raise():
    raise ValueError("boom-42")


def sample_outer():
    return sample_add(1, 2)


async def sample_coro():
    await asyncio.sleep(0)
    return 42


async def sample_coro_outer():
    await asyncio.sleep(0)
    v = await sample_coro()
    return v + 1


async def sample_worker(n):
    await asyncio.sleep(0)
    await asyncio.sleep(0)
    return n


async def sample_gather():
    return await asyncio.gather(sample_worker(1), sample_worker(2))


@unittest.skipUnless(func_monitor.AVAILABLE, "sys.monitoring requires Python 3.12+")
class FuncMonitorTest(unittest.TestCase):
    def setUp(self):
        self.records = []
        func_monitor.uninstall()
        ok = func_monitor.install(logger=lambda level, msg: self.records.append((level, msg)))
        self.assertTrue(ok)
        self.assertTrue(func_monitor.enable())

    def tearDown(self):
        func_monitor.uninstall()

    def messages(self, prefix, name):
        # 消息格式固定为 "{EVENT} {qualname} ({file}:{line})..."，
        # 用 "qualname (" 锚定，避免 sample_coro 误匹配 sample_coro_outer。
        head = prefix + name + " ("
        return [m for lv, m in self.records if m.startswith(head)]

    def test_call_and_return(self):
        self.records.clear()
        self.assertEqual(sample_add(1, 2), 3)
        calls = self.messages("CALL ", "sample_add")
        rets = self.messages("RETURN ", "sample_add")
        self.assertEqual(len(calls), 1)
        self.assertEqual(len(rets), 1)
        self.assertIn("depth=", calls[0])
        self.assertIn("elapsed=", rets[0])

    def test_nested_depth(self):
        self.records.clear()
        sample_outer()
        outer_call = self.messages("CALL ", "sample_outer")[0]
        inner_call = self.messages("CALL ", "sample_add")[0]
        d_outer = int(outer_call.rsplit("depth=", 1)[1])
        d_inner = int(inner_call.rsplit("depth=", 1)[1])
        self.assertEqual(d_inner, d_outer + 1)

    def test_exception_unwind(self):
        self.records.clear()
        with self.assertRaises(ValueError):
            sample_raise()
        excs = self.messages("EXCEPTION ", "sample_raise")
        self.assertEqual(len(excs), 1)
        self.assertIn("ValueError", excs[0])
        self.assertIn("boom-42", excs[0])
        self.assertEqual(self.messages("RETURN ", "sample_raise"), [])

    def test_stdlib_excluded(self):
        self.records.clear()
        os.path.join("a", "b")  # ntpath/posixpath 是纯 Python stdlib，会触发事件
        for lv, m in self.records:
            self.assertNotIn("ntpath", m)
            self.assertNotIn("posixpath", m)

    def test_disable_enable(self):
        func_monitor.disable()
        self.records.clear()
        sample_add(1, 2)
        self.assertEqual(self.records, [])
        func_monitor.enable()
        sample_add(1, 2)
        self.assertTrue(self.messages("CALL ", "sample_add"))

    def test_async_pairing(self):
        self.records.clear()
        asyncio.run(sample_coro_outer())
        for name in ("sample_coro_outer", "sample_coro"):
            self.assertEqual(len(self.messages("CALL ", name)), 1, name)
            rets = self.messages("RETURN ", name)
            self.assertEqual(len(rets), 1, name)
            self.assertIn("elapsed=", rets[0])

    def test_async_interleaved_tasks(self):
        # 同一线程上两个 task 交错执行：按 (线程, task) 配对才不会串栈。
        self.records.clear()
        asyncio.run(sample_gather())
        calls = self.messages("CALL ", "sample_worker")
        rets = self.messages("RETURN ", "sample_worker")
        self.assertEqual(len(calls), 2)
        self.assertEqual(len(rets), 2)
        for m in rets:
            self.assertIn("elapsed=", m)

    def test_log_result(self):
        func_monitor.install(log_result=True)
        self.records.clear()
        sample_add(1, 2)
        rets = self.messages("RETURN ", "sample_add")
        self.assertIn("result=3", rets[0])

    def test_include_filter(self):
        # 用静态夹具（_fm_fixtures/），不在运行时创建临时文件：
        # 沙箱内新建目录不会继承工作区写权限，且静态夹具更可复现。
        root = os.path.join(_HERE, "_fm_fixtures")
        mod_path = os.path.join(root, "included", "fm_sample_mod.py")
        func_monitor.install(include=[root])
        self.records.clear()
        mod = self.load_fixture("fm_sample_mod", mod_path)
        mod.work()
        sample_add(1, 2)  # include 之外 → 不监控
        self.assertTrue(self.messages("CALL ", "work"))
        self.assertTrue(self.messages("RETURN ", "work"))
        self.assertEqual(self.messages("CALL ", "sample_add"), [])

    def test_exclude_filter(self):
        root = os.path.join(_HERE, "_fm_fixtures")
        mod_path = os.path.join(root, "excluded", "fm_excluded_mod.py")
        func_monitor.install(include=[root], exclude=[os.path.join(root, "excluded")])
        self.records.clear()
        mod = self.load_fixture("fm_excluded_mod", mod_path)
        mod.hidden()
        self.assertEqual(self.messages("CALL ", "hidden"), [])

    @staticmethod
    def load_fixture(name, path):
        # compile+exec 而非 importlib：不产生 __pycache__ 运行时写入。
        mod = types.ModuleType(name)
        mod.__file__ = path
        with open(path, encoding="utf-8") as f:
            code = compile(f.read(), path, "exec")
        exec(code, mod.__dict__)
        return mod

    def test_setup_from_config(self):
        func_monitor.uninstall()
        records = []
        ok = func_monitor.setup_from_config(
            {"func_monitor": {"enabled": True}},
            logger=lambda lv, m: records.append((lv, m)))
        self.assertTrue(ok)
        self.assertTrue(func_monitor.is_enabled())
        sample_add(1, 2)
        self.assertTrue(any("sample_add" in m for lv, m in records))
        # 环境变量优先于配置：强制关闭。
        os.environ["GEESE_FUNC_MONITOR"] = "0"
        try:
            ok = func_monitor.setup_from_config({"func_monitor": {"enabled": True}})
            self.assertFalse(ok)
            self.assertFalse(func_monitor.is_enabled())
        finally:
            del os.environ["GEESE_FUNC_MONITOR"]

    def test_setup_from_config_default_off(self):
        func_monitor.uninstall()
        self.assertFalse(func_monitor.setup_from_config({}))
        self.assertFalse(func_monitor.is_enabled())
        self.assertFalse(func_monitor.setup_from_config(None))
        self.assertFalse(func_monitor.is_enabled())

    def test_uninstall_frees_tool(self):
        tid = func_monitor.tool_id()
        self.assertIsNotNone(tid)
        func_monitor.uninstall()
        self.assertIsNone(sys.monitoring.get_tool(tid))
        self.assertIsNone(func_monitor.tool_id())
        self.assertEqual(sample_add(1, 2), 3)

    def test_logger_error_swallowed(self):
        def bad_logger(level, msg):
            raise RuntimeError("logger broken")
        func_monitor.install(logger=bad_logger)
        # 日志后端坏掉：业务调用不受影响，监控继续。
        self.assertEqual(sample_add(1, 2), 3)
        self.assertTrue(func_monitor.is_enabled())

    def test_internal_error_fail_open(self):
        orig = func_monitor._push
        def broken(code):
            raise RuntimeError("internal")
        func_monitor._push = broken
        try:
            # 监控内部出错：业务调用不受影响，监控自动关闭。
            self.assertEqual(sample_add(1, 2), 3)
            self.assertFalse(func_monitor.is_enabled())
        finally:
            func_monitor._push = orig


if __name__ == "__main__":
    unittest.main(verbosity=2)
