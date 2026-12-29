# -*- coding: UTF-8 -*-
from __future__ import annotations
import os
import sys
sys.path.append(os.path.dirname(os.path.realpath(__file__)))
import time
import _thread

from collections.abc import Callable
import json
import uuid
import signal
import asyncio

from .redis import *

from .pyhub import HubConnMsgPump, HubDBMsgPump, PhysicsWorld
from .context import context
from .dbproxy_msg_handle import dbproxy_msg_handle
from .conn_msg_handle import conn_msg_handle
from .dbproxy import *
from .physics_sync import PhysicsSyncManager
from .service import *
from .save import *
from .player import *
from .entity import *
from .subentity import *
from .receiver import *
from .login import *
from .get_guid import *
from . import func_monitor

def __handle_exception__(exc_type, exc_value, tb):
    app().error("error Uncaught exception:{}, exc_value:{}, tb:{}".format(exc_type, exc_value, tb))
sys.excepthook = __handle_exception__

def __handle_sigterm__(signal, frame):
    app().close()

def __handle_poll_db_msg_thread__(_app:app):
    _app.poll_db_msg_thread()

def __handle_poll_coroutine_thread__(_app:app):
    asyncio.set_event_loop(_app.__loop__)
    _app.poll_coroutine_thread()

def singleton(cls):
    _instance = {}
    def inner():
        if cls not in _instance:
            _instance[cls] = cls()
        return _instance[cls]
    return inner
    
@singleton
class app(object):
    def __init__(self):
        self.ctx:context = None
        
        self.__is_run__ = True
        self.__dbproxy_handle__:dbproxy_msg_handle = None
        self.__conn_handle__:conn_msg_handle = None
        self.__entity_create_method__:dict[str, Callable[[bool, str, str, dict]]] = {}
        self.__entity_migrate_method__:dict[str, Callable[[str, str, str,list[str], list[str], dict], entity|player]] = {}
        self.__conn_pump__ = None
        self.__db_pump__ = None
        self.__physics_tick__:Callable[[float], None] = None
        self.physics_world:PhysicsWorld = None
        self.scene_id:int = 0
        self.scene_bodies:dict = {}
        self.physics_sync:PhysicsSyncManager = None
                
        self.is_idle = True
        self.config:dict = None
        self.redis_proxy:Redis = None
        self.login_handle:login_service = None
        self.dbproxy_mgr:dbproxy_manager = None
        self.service_mgr:service_manager = None
        self.save_mgr:save_manager = None
        self.player_mgr:player_manager = None
        self.entity_mgr:entity_manager = None
        self.subentity_mgr:subentity_manager = None
        self.receiver_mgr:receiver_manager = None
        
        self.__loop__ = asyncio.new_event_loop()
        
        signal.signal(signal.SIGTERM, __handle_sigterm__)
        
    def build(self, cfg_file:str):
        self.config = json.load(open(cfg_file))

        self.ctx = context(cfg_file)
        self.__dbproxy_handle__ = dbproxy_msg_handle()
        self.__conn_handle__ = conn_msg_handle()
        self.dbproxy_mgr = dbproxy_manager(self.ctx, self.__dbproxy_handle__)
        self.service_mgr = service_manager()
        self.save_mgr = save_manager()
        self.entity_mgr = entity_manager()
        self.subentity_mgr = subentity_manager()
        self.receiver_mgr = receiver_manager()
        
        self.__conn_pump__ = HubConnMsgPump(self.ctx.ctx)
        self.__db_pump__ = HubDBMsgPump(self.ctx.ctx)

        pool = ConnectionPool.from_url(self.config["redis_url"])
        self.redis_proxy = Redis(connection_pool=pool)

        # 函数级调用监控（sys.monitoring）：默认关闭，配置 "func_monitor" 段或
        # 环境变量 GEESE_FUNC_MONITOR=1 打开；在函数调用前/正常返回/异常返回
        # 三个点插日志，走 ctx.log。详见 func_monitor.py 模块注释。
        func_monitor.setup_from_config(self.config, logger=lambda level, msg: self.ctx.log(level, msg))
        
    def build_login_service(self, login_event_handle:login_event_handle):
        self.login_handle = login_service(login_event_handle)
        
    def build_player_service(self, player_event_handle:player_event_handle):
        self.player_mgr = player_manager(player_event_handle)
        
    def register_service(self, service:str):
        self.ctx.register_service(service)
        
    def register_migrate(self, entity_type:str, migrate_creator:Callable[[str, dict]]):
        self.__entity_migrate_method__[entity_type] = migrate_creator
        return self
    
    def create_migrate_entity(self, entity_type:str, entity_id:str, main_gate_name:str, main_conn_id:str, gates:list[str], hubs:list[str], argvs: dict):
        _creator = self.__entity_migrate_method__[entity_type]
        _entity = _creator(entity_id, main_gate_name, main_conn_id, gates, hubs, argvs)
        _service = self.service_mgr.get_service(_entity.service_name)
        if _service is not None:
            _service.on_migrate(_entity)

    def register_physics_tick(self, tick:Callable[[float], None]):
        """注入可选的物理推进钩子；signature: ``tick(dt: float) -> None``。

        例：``app().register_physics_tick(lambda dt: scene.step(dt))``。
        默认 dt 与主循环 tick 节奏一致（0.033s）。
        """
        self.__physics_tick__ = tick
        return self

    def build_scene_physics(self, manifest_path: str):
        """
        初始化物理世界并从 .scene.json 加载场景碰撞体。

        调用时机：在 ``build()`` 之后、``run()`` 之前。
        """
        from .scene_physics import load_scene_collision_from_manifest
        self.physics_sync = PhysicsSyncManager(self.ctx)

        self.physics_world = PhysicsWorld()
        self.scene_id = self.physics_world.create_scene((0.0, -9.81, 0.0))

        self.scene_bodies = load_scene_collision_from_manifest(
            self.physics_world,
            self.scene_id,
            manifest_path,
        )

        self.register_physics_tick(
            lambda dt: self.physics_world.step(self.scene_id, dt)
        )

        self.info(
            "scene physics loaded: {} bodies from '{}'",
            len(self.scene_bodies),
            manifest_path,
        )
        return self

    def cast_ray(
        self,
        origin: tuple[float, float, float],
        direction: tuple[float, float, float],
        max_toi: float,
        solid: bool = True,
    ):
        """射线检测工具（Thrift cast_ray_req → cast_ray_rsp）。"""
        if self.physics_world is None:
            return None
        from .physics import _cast_ray
        return _cast_ray(self.physics_world, self.scene_id, origin, direction, max_toi, solid)

    def get_contacts(self):
        """获取本帧碰撞事件（Thrift get_contacts_req → get_contacts_rsp）。"""
        if self.physics_world is None:
            return []
        return self.physics_world.drain_collision_events(self.scene_id)

    def register(self, entity_type:str, creator:Callable[[str, str, dict]]):
        self.__entity_create_method__[entity_type] = creator
        return self
    
    def create_entity(self, is_migrate:bool, entity_type:str, source_hub_name:str, entity_id:str, argvs: dict):
        _creator = self.__entity_create_method__[entity_type]
        _creator(is_migrate, source_hub_name, entity_id, argvs)
        
    def kick_off_client(self, gate_name:str, conn_id:str, prompt_info:str):
        self.ctx.hub_call_kick_off_client(gate_name, conn_id, prompt_info)

    def __unlock_distributed_lock__(self, key:str, value:str):
        try:
            value_lock = self.redis_proxy.get(key)
            if value_lock == value:
                self.redis_proxy.delete(key)
        except Exception:
            self.ctx.log("error", "unlock distributed lock faild key:{} value:{}".format(key, value))

    async def distributed_lock(self, key:str, timeout:int) -> Callable[[], None] | None:
        try:
            value = str(uuid.uuid4())
            deadline = time.monotonic() + max(timeout * 3, 5)
            while not self.redis_proxy.set(key, value, ex=timeout, nx=True):
                if time.monotonic() > deadline:
                    self.ctx.log("error", "distributed lock timeout key:{} timeout:{}".format(key, timeout))
                    return None
                await asyncio.sleep(0.08)
            return lambda : self.__unlock_distributed_lock__(key, value)
        except Exception:
            self.ctx.log("error", "distributed lock faild key:{}".format(key))
        return None
    
    def run_coroutine_async(self, coro):
        asyncio.run_coroutine_threadsafe(coro, self.__loop__)
    
    def trace(self, format: str, *argv):
        message = format.format(*argv) if argv else format
        self.ctx.log("trace", "app " + message)

    def debug(self, format: str, *argv):
        message = format.format(*argv) if argv else format
        self.ctx.log("debug", "app " + message)

    def info(self, format: str, *argv):
        message = format.format(*argv) if argv else format
        self.ctx.log("info", "app " + message)

    def warn(self, format: str, *argv):
        message = format.format(*argv) if argv else format
        self.ctx.log("warn", "app " + message)

    def error(self, format: str, *argv):
        message = format.format(*argv) if argv else format
        self.ctx.log("error", "app " + message)
            
    def close(self):
        self.__is_run__ = False
        func_monitor.uninstall()
        if self.ctx is not None:
            self.ctx.deregister_service()

    def poll_db_msg(self):
        while True:
            if not self.__db_pump__.poll_db_msg(self.__dbproxy_handle__):
                break
            
    def poll_conn_msg(self):
        while True:
            if not self.__conn_pump__.poll_conn_msg(self.__conn_handle__):
                break
    
    def poll_db_msg_thread(self):
        physics_last_time = time.monotonic()
        while self.__is_run__:
            start = time.time()
            try:
                self.poll_db_msg()
            except Exception as ex:
                self.error("poll_db_msg_thread Exception:{0}", ex)
            tick = time.time() - start
            if tick < 0.033:
                time.sleep(0.033 - tick)

    def poll_coroutine_thread(self):
        self.__loop__.run_forever()

    def poll(self, update:Callable[[], None] = None):
        self.ctx.set_health_state(True)
        busy_count = 0
        idle_count = 0
        health_state = True
        while self.__is_run__:
            start = time.time()
            try:
                __conn_begin = time.time()
                self.poll_conn_msg()
                __conn_cost = time.time() - __conn_begin
                if __conn_cost > 1.0:
                    # 主循环里同步处理消息，任何一条消息处理超过 1s 都会把 tick 拖长，
                    # 之前没有任何日志，排查"/health 变 503 被 consul 摘掉"时完全看不出是谁卡的。
                    self.warn("poll_conn_msg slow cost:{0}", __conn_cost)
            except Exception as ex:
                self.error("poll Exception:{0}", ex)
            if self.__physics_tick__ is not None:
                try:
                    now = time.monotonic()
                    dt = now - physics_last_time
                    physics_last_time = now
                    self.__physics_tick__(min(dt, 0.05))
                    if self.physics_sync is not None:
                        self.physics_sync.flush_after_step(self.physics_world, self.scene_id)
                except Exception as ex:
                    self.error("physics tick Exception:{0}", ex)
            tick = time.time() - start
            if tick < 0.033:
                idle_count += 1
                if idle_count > 5:
                    busy_count = 0
                    if not health_state:
                        self.ctx.set_health_state(True)
                    health_state = True
                    self.is_idle = True
                time.sleep(0.033 - tick)
            elif tick > 0.1:
                busy_count += 1
                if busy_count > 5:
                    idle_count = 0
                    if health_state:
                        self.ctx.set_health_state(False)
                    health_state = False
                    self.is_idle = False
            # 每轮向 Rust 侧上报一次当前健康状态，作为心跳：
            # 主循环一旦卡死，Rust 侧的 last_heartbeat 会超时，/health 即返回非 2xx。
            self.ctx.set_health_state(health_state)
            if update is not None:
                # 这一层以前没有 try/except：场景 tick（scene_service.update → scene.update →
                # player_data.scene_data.update）里任何异常都会冒到 main，直接把整个场景进程打死，
                # consul 随后就会摘掉这个 hub（表现为 entry_hub_service 'yunmeng_marsh_1'
                # has no available instance!）。这里兜住，只打日志、不退出。
                try:
                    __update_begin = time.time()
                    update()
                    __update_cost = time.time() - __update_begin
                    if __update_cost > 1.0:
                        self.warn("update slow cost:{0}", __update_cost)
                except Exception as ex:
                    import traceback
                    self.error("poll update Exception:{0}\n{1}", ex, traceback.format_exc())
        self.save_mgr.for_each_entity(lambda entt: entt.save_entity())
            
    def run(self, update:Callable[[], None] = None):
        _thread.start_new_thread(__handle_poll_db_msg_thread__, (self,))
        _thread.start_new_thread(__handle_poll_coroutine_thread__, (self,))
        self.poll(update)
