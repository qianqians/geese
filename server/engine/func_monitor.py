# -*- coding: UTF-8 -*-
"""基于 sys.monitoring (PEP 669, Python 3.12+) 的函数级调用日志。

在三个事件点插入日志：
  * PY_START  —— 函数调用前（CALL）
  * PY_RETURN —— 函数正常返回后（RETURN）
  * PY_UNWIND —— 函数异常返回（异常向外传播）时（EXCEPTION）

设计要点：
  * 默认关闭。通过配置文件 ``func_monitor`` 段或环境变量 GEESE_FUNC_MONITOR=1 打开，
    由 app.build() 自动接线，日志走 ctx.log（Rust 日志系统）。
  * 只监控游戏/引擎脚本：stdlib、site-packages、engine 内 vendored 第三方库
    （bson/pymongo/redis/msgpack/pyhub/sdk）以及本模块自身默认排除。
    CALL/RETURN 的排除通过对回调返回 sys.monitoring.DISABLE 实现——每个被排除
    的 code object 只触发一次回调，之后零开销；PY_UNWIND 不允许 DISABLE
    （CPython 限制），靠 per-code 过滤缓存 O(1) 跳过。
  * 调用栈按 (线程, asyncio.Task) 分组：hub 的协程在同一线程上交错执行，
    只按线程配对会把 RETURN 配到别的协程上。Task 用弱引用挂清理回调，不泄漏。
  * 故障开放（fail-open）：回调内部任何异常都只会关闭监控并打一条 error，
    绝不影响游戏逻辑。同一 tool 的回调执行期间事件自动抑制，不会递归。
  * Python < 3.12（如 cp310 wheel）没有 sys.monitoring：install() 返回 False，
    模块照常导入，功能静默降级。

手动使用::

    from engine import func_monitor
    func_monitor.install(logger=lambda level, msg: print(level, msg))
    func_monitor.enable()
    ...
    func_monitor.uninstall()

配置示例（player.cfg / rank.cfg）::

    "func_monitor": {
        "enabled": true,
        "level": "debug",          # CALL/RETURN 的日志级别
        "exception_level": "warn", # EXCEPTION 的日志级别
        "log_result": false,       # RETURN 是否附带返回值 repr（截断）
        "include": [],             # 可选：只监控这些路径前缀
        "exclude": []              # 可选：额外排除的路径前缀
    }
"""
from __future__ import annotations

import asyncio
import logging
import os
import sys
import sysconfig
import threading
import time
import weakref

__all__ = [
    "AVAILABLE", "install", "uninstall", "enable", "disable",
    "is_enabled", "tool_id", "set_logger", "setup_from_config",
]

_MON = getattr(sys, "monitoring", None)
AVAILABLE = _MON is not None

_TOOL_NAME = "geese.func_monitor"
# 0/1/2 惯例上留给 debugger/coverage/profiler，优先用空闲的高位 id。
_TOOL_ID_CANDIDATES = (4, 5, 3)

# engine 包内 vendored 的第三方库目录，默认不监控。
_VENDOR_DIRS = ("bson", "pymongo", "redis", "msgpack", "pyhub", "sdk")

_LEVEL_MAP = {
    "trace": logging.DEBUG,
    "debug": logging.DEBUG,
    "info": logging.INFO,
    "warn": logging.WARNING,
    "warning": logging.WARNING,
    "error": logging.ERROR,
}

_fallback_log = logging.getLogger("geese.func_monitor")

_lock = threading.RLock()
_tool_id: int | None = None
_enabled = False
_logger = None            # callable(level: str, message: str)
_level = "debug"
_exception_level = "warn"
_log_result = False
_include: list[str] = []  # 规范化后的路径前缀；空 = 不限制
_exclude: list[str] = []
_filter_cache: dict = {}  # code object -> bool
# (thread_ident, id(task)) -> [weakref(task)|None, [(code, t0), ...]]
_stacks: dict = {}


def _norm(path: str) -> str:
    return os.path.normcase(os.path.abspath(path))


def _default_exclude() -> list[str]:
    roots = []
    paths = sysconfig.get_paths()
    for key in ("stdlib", "platstdlib", "purelib", "platlib"):
        p = paths.get(key)
        if p:
            roots.append(_norm(p))
    here = os.path.dirname(os.path.realpath(__file__))
    for name in _VENDOR_DIRS:
        roots.append(_norm(os.path.join(here, name)))
    roots.append(_norm(os.path.realpath(__file__)))
    return roots


def _compute_allowed(filename: str) -> bool:
    # <frozen importlib...> / <string> 之类的伪路径不监控。
    if not filename or filename.startswith("<"):
        return False
    path = _norm(filename)
    sep = os.sep
    for root in _exclude:
        if path == root or path.startswith(root + sep):
            return False
    if _include:
        return any(path == root or path.startswith(root + sep) for root in _include)
    return True


def _allowed(code) -> bool:
    cached = _filter_cache.get(code)
    if cached is not None:
        return cached
    ok = _compute_allowed(code.co_filename)
    _filter_cache[code] = ok
    return ok


def _emit(level: str, message: str) -> None:
    try:
        if _logger is not None:
            _logger(level, message)
        else:
            _fallback_log.log(_LEVEL_MAP.get(level, logging.DEBUG), message)
    except Exception:
        # 日志后端故障不能影响被监控代码。
        pass


def _current_task():
    try:
        return asyncio.current_task()
    except RuntimeError:
        # 没有运行中的事件循环（主循环线程 / db 线程）。
        return None


def _stack_for(task) -> list:
    key = (threading.get_ident(), id(task) if task is not None else 0)
    entry = _stacks.get(key)
    if task is None:
        if entry is None:
            entry = _stacks[key] = [None, []]
        return entry[1]
    ref = entry[0] if entry is not None else None
    if ref is None or ref() is not task:
        # id(task) 可能被复用；弱引用回调负责在 task 被 GC 时清掉条目。
        def _cleanup(r, k=key):
            cur = _stacks.get(k)
            if cur is not None and cur[0] is r:
                _stacks.pop(k, None)
        entry = _stacks[key] = [weakref.ref(task, _cleanup), []]
    return entry[1]


def _push(code) -> int:
    stack = _stack_for(_current_task())
    stack.append((code, time.perf_counter()))
    return len(stack)


def _pop(code):
    """从栈顶向下找匹配的帧并弹出；返回 (depth, elapsed_ms) 或 (None, None)。

    监控可能在函数执行中途才打开，找不到匹配帧时不配对，只打事件本身。
    """
    stack = _stack_for(_current_task())
    for i in range(len(stack) - 1, -1, -1):
        if stack[i][0] is code:
            depth = i + 1
            elapsed_ms = (time.perf_counter() - stack[i][1]) * 1000.0
            del stack[i:]
            return depth, elapsed_ms
    return None, None


def _truncate(text: str, limit: int) -> str:
    if len(text) <= limit:
        return text
    return text[:limit] + "...(truncated)"


def _safe_repr(value, limit: int = 120) -> str:
    try:
        return _truncate(repr(value), limit)
    except Exception:
        return "<repr failed>"


def _panic(exc: Exception) -> None:
    """回调内部出错：关闭监控，绝不让异常进入被监控代码。"""
    global _enabled
    try:
        if _tool_id is not None:
            _MON.set_events(_tool_id, 0)
    except Exception:
        pass
    _enabled = False
    _emit("error", "func_monitor internal error, monitoring disabled: {}".format(_safe_repr(exc, 200)))


def _on_start(code, instruction_offset):
    try:
        if not _allowed(code):
            return _MON.DISABLE
        depth = _push(code)
        _emit(_level, "CALL {} ({}:{}) depth={}".format(
            code.co_qualname, code.co_filename, code.co_firstlineno, depth))
    except Exception as exc:
        _panic(exc)
    return None


def _on_return(code, instruction_offset, retval):
    try:
        if not _allowed(code):
            return _MON.DISABLE
        depth, elapsed_ms = _pop(code)
        msg = "RETURN {} ({}:{})".format(code.co_qualname, code.co_filename, code.co_firstlineno)
        if elapsed_ms is not None:
            msg += " depth={} elapsed={:.3f}ms".format(depth, elapsed_ms)
        if _log_result:
            msg += " result={}".format(_safe_repr(retval))
        _emit(_level, msg)
    except Exception as exc:
        _panic(exc)
    return None


def _on_unwind(code, instruction_offset, exception):
    try:
        if not _allowed(code):
            # 注意：PY_UNWIND 不允许返回 DISABLE（CPython 会移除回调并向被监控
            # 代码抛 ValueError）。排除项靠 _filter_cache 的 O(1) 命中快速跳过。
            return None
        depth, elapsed_ms = _pop(code)
        msg = "EXCEPTION {} ({}:{}) {}: {}".format(
            code.co_qualname, code.co_filename, code.co_firstlineno,
            type(exception).__name__, _truncate(str(exception), 200))
        if elapsed_ms is not None:
            msg += " depth={} elapsed={:.3f}ms".format(depth, elapsed_ms)
        _emit(_exception_level, msg)
    except Exception as exc:
        _panic(exc)
    return None


def set_logger(logger) -> None:
    """注入日志后端：callable(level: str, message: str)。None = 回退到 logging。"""
    global _logger
    _logger = logger


def install(include=None, exclude=None, level: str = "debug",
            exception_level: str = "warn", log_result: bool = False,
            logger=None) -> bool:
    """注册监控回调（不自动开启事件，需再调 enable()）。

    include/exclude 为路径前缀列表；include 为空表示"排除项之外全部监控"。
    重复调用 = 重新配置。Python < 3.12 或无空闲 tool id 时返回 False。
    """
    global _tool_id, _level, _exception_level, _log_result, _include, _exclude
    if not AVAILABLE:
        return False
    with _lock:
        if _tool_id is None:
            for cand in _TOOL_ID_CANDIDATES:
                try:
                    _MON.use_tool_id(cand, _TOOL_NAME)
                    _tool_id = cand
                    break
                except ValueError:
                    continue
            if _tool_id is None:
                _emit("warn", "func_monitor: no free sys.monitoring tool id, disabled")
                return False
            ev = _MON.events
            _MON.register_callback(_tool_id, ev.PY_START, _on_start)
            _MON.register_callback(_tool_id, ev.PY_RETURN, _on_return)
            _MON.register_callback(_tool_id, ev.PY_UNWIND, _on_unwind)
        _level = level
        _exception_level = exception_level
        _log_result = bool(log_result)
        if logger is not None:
            set_logger(logger)
        _include = [_norm(p) for p in (include or [])]
        _exclude = _default_exclude() + [_norm(p) for p in (exclude or [])]
        _filter_cache.clear()
        _stacks.clear()
        if _enabled:
            # 让之前被 DISABLE 的 code object 重新按新过滤规则评估。
            _MON.restart_events()
        return True


def enable() -> bool:
    if not AVAILABLE or _tool_id is None:
        return False
    global _enabled
    with _lock:
        ev = _MON.events
        _MON.restart_events()
        _MON.set_events(_tool_id, ev.PY_START | ev.PY_RETURN | ev.PY_UNWIND)
        _enabled = True
    return True


def disable() -> bool:
    global _enabled
    if not AVAILABLE or _tool_id is None:
        _enabled = False
        return False
    with _lock:
        _MON.set_events(_tool_id, 0)
        _enabled = False
        _stacks.clear()
    return True


def uninstall() -> None:
    global _tool_id, _enabled
    if not AVAILABLE:
        return
    with _lock:
        if _tool_id is not None:
            ev = _MON.events
            _MON.set_events(_tool_id, 0)
            _MON.register_callback(_tool_id, ev.PY_START, None)
            _MON.register_callback(_tool_id, ev.PY_RETURN, None)
            _MON.register_callback(_tool_id, ev.PY_UNWIND, None)
            _MON.free_tool_id(_tool_id)
            _tool_id = None
        _enabled = False
        _filter_cache.clear()
        _stacks.clear()


def is_enabled() -> bool:
    return _enabled


def tool_id() -> int | None:
    return _tool_id


def setup_from_config(config, logger=None) -> bool:
    """app.build() 入口：读 config["func_monitor"] + 环境变量开关。

    环境变量 GEESE_FUNC_MONITOR=1/true/on 强制开启，=0/false/off 强制关闭，
    优先级高于配置文件。返回最终是否开启。
    """
    cfg = {}
    if isinstance(config, dict):
        cfg = config.get("func_monitor") or {}
    enabled = bool(cfg.get("enabled", False))
    env = os.environ.get("GEESE_FUNC_MONITOR")
    if env is not None:
        enabled = env.strip().lower() in ("1", "true", "on", "yes")
    if not enabled:
        disable()
        return False
    ok = install(
        include=cfg.get("include"),
        exclude=cfg.get("exclude"),
        level=cfg.get("level", "debug"),
        exception_level=cfg.get("exception_level", "warn"),
        log_result=bool(cfg.get("log_result", False)),
        logger=logger,
    )
    if ok:
        enable()
        _emit("info", "func_monitor enabled (tool_id={}, level={}, exception_level={})".format(
            _tool_id, _level, _exception_level))
    return ok
