use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use consulrs::api::check::common::AgentServiceCheckBuilder;
use consulrs::api::service::requests::RegisterServiceRequest;
use pyo3::prelude::*;
use pyo3::exceptions::PyValueError;
use serde::{Deserialize, Serialize};
use tracing_appender::non_blocking::WorkerGuard;
use tracing::{info, error, trace};

use health::HealthHandle;
use consul::ConsulImpl;
use config::{load_data_from_file, load_cfg_from_data};
use time::OffsetTime;

use proto::common::{
    Msg,
    RpcRsp,
    RpcErr,
    RegServer,
};

use proto::dbproxy::{
    DbEvent,
    GetGuidEvent,
    CreateObjectEvent,
    UpdateObjectEvent,
    FindAndModifyEvent,
    RemoveObjectEvent,
    GetObjectInfoEvent,
    GetObjectCountEvent,
};

use proto::hub::{
    HubService,
    QueryServiceEntity,
    CreateServiceEntity,
    HubForwardClientRequestService,
    HubCallHubRpc,
    HubCallHubRsp,
    HubCallHubErr,
    HubCallHubNtf,
    HubCallHubWaitMigrateEntity,
    HubCallHubMigrateEntity,
    HubCallHubCreateMigrateEntity,
    HubCallHubMigrateEntityComplete,
    ForwardClientRequestInfo,
    HubForwardClientRequestServiceExt,
};

use proto::gate::{
    GateHubService,
    HubCallClientCreateRemoteEntity,
    HubCallClientDeleteRemoteEntity,
    HubCallClientRemoveRemoteEntity,
    HubCallClientRefreshEntity,
    HubCallClientRpc,
    HubCallClientRsp,
    HubCallClientErr,
    HubCallClientNtf,
    HubCallClientGlobal,
    HubCallKickOffClient,
    HubCallKickOffClientComplete,
    HubCallTransferClient,
    HubCallWaitMigrateEntity,
    HubCallMigrateEntityComplete,
};

mod dbproxy_manager;
mod dbproxy_msg_handle;
mod hub_proxy_manager;
mod hub_msg_handle;
mod gate_proxy_manager;
mod gate_msg_handle;
mod hub_service_manager;
mod conn_manager;
mod hub_server;
mod pending;
#[cfg(test)]
mod lock_cycle_test;
pub mod aoi_py;

use crate::hub_server::HubServer;
use crate::dbproxy_msg_handle::DBCallbackMsgHandle;
use crate::hub_service_manager::{ConnCallbackMsgHandle, StdMutex};

#[derive(Deserialize, Serialize, Debug)]
struct HubCfg {
    name: String,
    consul_url: String,
    health_port: u16,
    advertise_ip: String,
    redis_url: String,
    save_time_interval: u32,
    migrate_time_interval: u32,
    service_port: u16,
    jaeger_url: Option<String>,
    log_level: String,
    log_file: String,
    log_dir: String
}

#[pyclass]
pub struct HubContext {
    hub_name: String,
    service_port: u16,
    health_port: u16,
    advertise_ip: String,
    save_time_interval: u32,
    migrate_time_interval: u32,
    /// 本 hub 注册过 consul 的 service id 列表（deregister 时按这个逐个摘）。
    reg_service_ids: Vec<String>,
    _guard: WorkerGuard, 
    _join_health: JoinHandle<()>,
    _listen_rt: tokio::runtime::Runtime,
    _health_rt: tokio::runtime::Runtime,
    offset_time: Arc<Mutex<OffsetTime>>,
    health_handle: Arc<Mutex<HealthHandle>>,
    consul_impl: Arc<Mutex<ConsulImpl>>,
    server: Arc<Mutex<HubServer>>
}

/// Helper macro: clones the server Arc, blocks on the tokio runtime,
/// acquires the server lock, and executes `$body` with `$handle` bound
/// to `&mut HubServer`.
///
/// ⚠ 绑定上的 `#[allow(unused_mut)]` 是必须的：
///   宏里统一写成 `let mut $handle`，但调用点里有的方法只取 `&self`
///   （例如 `check_connect_hub_server`），那些展开处就会报
///   "variable does not need to be mutable"。宏没法按调用点决定要不要 `mut`，
///   所以在这里统一允许；需要 `&mut` 的调用点（`send_gate_msg` / `send_db_msg` /
///   `flush_hub_host_cache` 等）依然能正常借用。
macro_rules! with_server {
    ($slf:expr, |$handle:ident| $body:expr) => {{
        let _server = $slf.server.clone();
        $slf._listen_rt.handle().block_on(async move {
            #[allow(unused_mut)]
            let mut $handle = _server.as_ref().lock().await;
            $body
        })
    }};
}

#[pymethods]
impl HubContext {
    #[new]
    pub fn new(cfg_file: String) -> PyResult<Self> {
        info!("hub start!");

        let cfg_data = match load_data_from_file(cfg_file.to_string()) {
            Err(e) => {
                error!("hub load_data_from_file faild {}, {}!", cfg_file, e);
                return Err(PyValueError::new_err("hub load_data_from_file faild!"));
            },
            Ok(_cfg_data) => _cfg_data
        };
        let cfg = match load_cfg_from_data::<HubCfg>(&cfg_data) {
            Err(e) => {
                error!("hub load_cfg_from_data faild {}, {}!", cfg_data, e);
                return Err(PyValueError::new_err("hub load_cfg_from_data faild!"));
            },
            Ok(_cfg) => _cfg
        };
        let _name = format!("hub_{}", cfg.name);

        let (_, _guard) = log::init(cfg.log_level, cfg.log_dir, cfg.log_file, cfg.jaeger_url, Some(_name.clone()));
    
        let offset_time = Arc::new(Mutex::new(OffsetTime::new()));

        let _health_port = cfg.health_port;
        let _health_host = format!("0.0.0.0:{}", _health_port);
        let _health_handle = HealthHandle::new(_health_host.clone());
        let _advertise_ip = cfg.advertise_ip.clone();
    
        let consul_impl = match ConsulImpl::new(cfg.consul_url) {
            Err(e) => {
                error!("Hub ConsulImpl new faild {}!", e);
                return Err(PyValueError::new_err("Hub ConsulImpl new faild!"));
            },
            Ok(c) => c
        };
        let _consul_impl_arc = Arc::new(Mutex::new(consul_impl));
        let _consul_impl_clone = _consul_impl_arc.clone();
    
        // bind 用 0.0.0.0（所有网卡），公布到 Redis host cache 用 advertise_ip：
        // 以前把 0.0.0.0 写进 host cache，entry_direct_hub_server 直连会连到本机/失败。
        let _hub_bind_host = format!("0.0.0.0:{}", cfg.service_port);
        let _hub_host = format!("{}:{}", cfg.advertise_ip, cfg.service_port);
        let server = match HubServer::new_with_bind(_name.clone(), cfg.redis_url, _hub_host, _hub_bind_host, _consul_impl_arc) {
            Err(e) => {
                error!("Hub HubServer new faild {}!", e);
                return Err(PyValueError::new_err("Hub HubServer new faild!"));
            },
            Ok(_s) => Arc::new(Mutex::new(_s))
        };

        let rt = tokio::runtime::Runtime::new().unwrap();
        let _s = server.clone();
        let rt_handle = rt.handle().clone();
        let listen_ok = rt.block_on(async move {
            let mut _s_handle = _s.as_ref().lock().await;
            let ok = _s_handle.listen_hub_service().await;
            _s_handle.set_conn_rt_handle(rt_handle);
            ok
        });
        if !listen_ok {
            error!("Hub listen_hub_service failed for {}!", _name);
            return Err(PyValueError::new_err("hub listen_hub_service failed!"));
        }
        //server.as_ref().blocking_lock().set_conn_rt_handle(rt.handle().clone());
        trace!("listen_hub_service rt.block_on end!");
        
        let rt_join_health = tokio::runtime::Runtime::new().unwrap();
        // 先绑定健康检查端口，失败则在注册 consul 前直接报错退出。
        let _health_listener = match rt_join_health.block_on(HealthHandle::bind(_health_host.clone())) {
            Ok(l) => l,
            Err(e) => {
                error!("Hub health bind failed {}!", e);
                return Err(PyValueError::new_err("Hub health bind failed!"));
            }
        };
        trace!("_health_listener end!");
        let _join_health = rt_join_health.spawn({
            let _health_handle_clone = _health_handle.clone();
            async move {
                if let Err(e) = HealthHandle::serve(_health_listener, _health_handle_clone).await {
                    error!("health service error: {}", e);
                }
            }
        });
        trace!("_join_health rt_join_health.spawn end!");

        Ok(HubContext {
            hub_name: _name,
            service_port: cfg.service_port,
            health_port: _health_port,
            advertise_ip: _advertise_ip,
            save_time_interval: cfg.save_time_interval,
            migrate_time_interval: cfg.migrate_time_interval,
            reg_service_ids: Vec::new(),
            offset_time: offset_time,
            health_handle: _health_handle,
            _guard: _guard,
            _join_health: _join_health,
            _listen_rt: rt,
            _health_rt: rt_join_health,
            consul_impl: _consul_impl_clone,
            server: server.clone()
        })
    }

    pub fn hub_name(slf: PyRefMut<'_, Self>) -> String {
        slf.hub_name.clone()
    }

    pub fn save_time_interval(slf: PyRefMut<'_, Self>) -> u32 {
        slf.save_time_interval
    }

    pub fn migrate_time_interval(slf: PyRefMut<'_, Self>) -> u32 {
        slf.migrate_time_interval
    }

    pub fn gate_host(slf: PyRefMut<'_, Self>, gate_name:String) -> String {
        trace!("gate_host gate_name:{} begin!", gate_name);
        with_server!(slf, |s| s.gate_host(gate_name).await)
    }

    pub fn set_time_offset(slf: PyRefMut<'_, Self>, offset: i64) {
        trace!("set_time_offset offset:{} begin!", offset);

        let _offset_time = slf.offset_time.clone();
        slf._listen_rt.handle().block_on(async move {
            let _offset_time_handle = _offset_time.as_ref().lock().await;
            _offset_time_handle.set_time_offset(offset);
        })
    }

    pub fn utc_unix_time_with_offset(slf: PyRefMut<'_, Self>) -> i64 {
        let _offset_time = slf.offset_time.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _offset_time_handle = _offset_time.as_ref().lock().await;
            _offset_time_handle.utc_unix_time_with_offset()
        })
    }

    pub fn log(_: PyRefMut<'_, Self>, level: String, content: String) {
        HubServer::log(level, content)
    }

    pub fn register_service(mut slf: PyRefMut<'_, Self>, service: String) {
        let _health_port = slf.health_port;
        let _consul_impl_clone = slf.consul_impl.clone();
        let _name = slf.hub_name.clone();
        // ⚠ 一个 hub 进程可能注册多个 service（场景服就注册了
        //   yunmeng_marsh_1 / liangjie_mountain_1 两个）。consul 是按 **Service.ID**
        //   去重的，之前 id 直接写 hub_name，后注册的会把前一个整个替换掉 ——
        //   表现就是 catalog/service/<先注册的服务名> 查回来是空数组，
        //   entry_hub_service 一直报 "no available instance"。
        //   所以 id 必须带上 service 名（"hub_scene0_yunmeng_marsh_1"）。
        let _id = format!("{}_{}", _name, service);
        if !slf.reg_service_ids.iter().any(|v| v == &_id) {
            slf.reg_service_ids.push(_id.clone());
        }
        let _service_port = slf.service_port;
        let _advertise_ip = slf.advertise_ip.clone();

        slf._listen_rt.handle().block_on(async move {
            let _health_host = format!("http://{_advertise_ip}:{_health_port}/health");
    
            let mut _consul_impl = _consul_impl_clone.as_ref().lock().await;
            _consul_impl.register(service.clone(), Some(
                RegisterServiceRequest::builder()
                    .name(service.clone())
                    .id(_id)
                    .address(_advertise_ip)
                    .port(_service_port)
                    // 把真正的 hub 名带在 meta 里：consul 的 Service.ID 上面已经
                    // 加了 service 后缀（保证一个进程能注册多个服务不互相顶掉），
                    // 但 hub 之间通信用的名字必须是 "hub_scene0" 这种进程级名字
                    // （entry_hub_service / conn_mgr 的 proxy key / 本地自调用判断都依赖它）。
                    // crates/consul::services() 会优先读这个 meta。
                    .meta(HashMap::from([("hub_name".to_string(), _name.clone())]))
                    .check(AgentServiceCheckBuilder::default()
                        .name("health_check")
                        .interval("10s")
                        .timeout("15s")
                        // 原来是 30s：主循环累计卡顿被健康检查判 critical 后，consul 会把服务摘掉，
                        // 而注册只在启动时做一次 —— 被摘掉就再也回不来（进程活着但
                        // entry_hub_service 查不到）。放长到 10 分钟，给重新注册/恢复留时间；
                        // Python 侧 flush_hub_host_cache 每 10s 会重新注册一次。
                        .deregister_critical_service_after("600s")
                        .http(_health_host)
                        .status("passing")
                        .build()
                        .unwrap()
                    ),
                ),
            ).await;
        })
    }

    pub fn deregister_service(slf: PyRefMut<'_, Self>) {
        let _consul_impl_clone = slf.consul_impl.clone();
        let _ids = slf.reg_service_ids.clone();

        slf._listen_rt.handle().block_on(async move {
            let mut _consul_impl = _consul_impl_clone.as_ref().lock().await;
            for _id in _ids {
                _consul_impl.deregister(_id).await;
            }
        });
    }

    pub fn set_health_state(slf: PyRefMut<'_, Self>, _status: bool) {
        let _health_handle = slf.health_handle.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _handle = _health_handle.as_ref().lock().await;
            _handle.set_health_status(_status);
        });
    }

    pub fn entry_dbproxy_service(slf: PyRefMut<'_, Self>) -> String {
        trace!("entry_dbproxy_service begin!");
        with_server!(slf, |s| s.entry_dbproxy_service().await)
    }

    pub fn entry_hub_service(slf: PyRefMut<'_, Self>, service_name: String) -> PyResult<Bound<'_, PyAny>> {
        trace!("entry_hub_service begin!");

        let _server = slf.server.clone();
        let py = slf.py();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            // 只锁一下拿快照，**放开锁再建连**：一次最长 5s 的连接不能把同进程的
            // `send_*`（主循环/场景 tick）一起堵住。
            let _ctx = {
                let _server_handle = _server.as_ref().lock().await;
                _server_handle.peer_ctx()
            };
            let _hub_id = crate::hub_server::connect_hub_service(&_ctx, service_name).await;
            Ok(_hub_id)
        })
    }

    pub fn entry_direct_hub_server(slf: PyRefMut<'_, Self>, hub_name: String) -> PyResult<Bound<'_, PyAny>> {
        trace!("entry_direct_hub_server begin!");

        let _server = slf.server.clone();
        let py = slf.py();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let _ctx = {
                let _server_handle = _server.as_ref().lock().await;
                _server_handle.peer_ctx()
            };
            let _ = crate::hub_server::connect_direct_hub(&_ctx, hub_name).await;
            Ok(())
        })
    }

    pub fn check_connect_hub_server(slf: PyRefMut<'_, Self>, hub_name: String) -> bool {
        trace!("check_connect_hub_server begin!");
        with_server!(slf, |s| s.check_connect_hub_server(hub_name).await)
    }

    pub fn entry_gate_service(slf: PyRefMut<'_, Self>, gate_name: String) -> PyResult<Bound<'_, PyAny>> {
        trace!("entry_gate_service begin!");

        let _server = slf.server.clone();
        let py = slf.py();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let _ctx = {
                let _server_handle = _server.as_ref().lock().await;
                _server_handle.peer_ctx()
            };
            let _ = crate::hub_server::connect_gate(&_ctx, gate_name).await;
            Ok(())
        })
    }

    pub fn flush_hub_host_cache(slf: PyRefMut<'_, Self>) {
        trace!("flush_hub_host_cache begin!");
        with_server!(slf, |s| s.flush_hub_host_cache().await)
    }

    pub fn reg_hub_to_hub(slf: PyRefMut<'_, Self>, hub_name: String) -> bool {
        trace!("reg_hub_to_hub begin!");
        let _self_name = slf.hub_name.clone();
        with_server!(slf, |s| s.send_hub_msg(hub_name, HubService::RegServer(RegServer::new(_self_name, "hub".to_string()))).await)
    }

    pub fn query_service(slf: PyRefMut<'_, Self>, hub_name: String, service_name: String) -> bool {
        trace!("query_service begin!");
        with_server!(slf, |s| s.send_hub_msg(hub_name, HubService::QueryEntity(QueryServiceEntity::new(service_name))).await)
    }

    pub fn create_service_entity(
        slf: PyRefMut<'_, Self>, 
        is_migrate: bool,
        hub_name: String, 
        service_name: String, 
        entity_id: String,
        entity_type: String,
        argvs: Vec<u8>) -> bool 
    {
        trace!("create_service_entity begin!");

        let _server = slf.server.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _server_handle = _server.as_ref().lock().await;
            _server_handle.send_hub_msg(hub_name, HubService::CreateServiceEntity(CreateServiceEntity::new(is_migrate, service_name, entity_id, entity_type, argvs))).await
        })
    }

    pub fn forward_client_request_service(
        slf: PyRefMut<'_, Self>, 
        hub_name: String, 
        service_name: String, 
        gate_name: String, 
        gate_host: String, 
        conn_id: String,
        argvs: Vec<u8>) -> bool 
    {
        trace!("forward_client_request_service begin!");

        let _server = slf.server.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _server_handle = _server.as_ref().lock().await;
            _server_handle.send_hub_msg(hub_name, 
                HubService::HubForwardClientRequestService(HubForwardClientRequestService::new(service_name, gate_name, gate_host, conn_id, argvs))).await
        })
    }

    pub fn forward_client_request_service_ext(
        slf: PyRefMut<'_, Self>, 
        hub_name: String, 
        service_name: String, 
        info: Vec<(String, String, String, Vec<u8>)>) -> bool 
    {
        trace!("forward_client_request_service_ext begin!");

        let mut request_infos: Vec<ForwardClientRequestInfo> = Vec::new();
        for (gate_name, gate_host, conn_id, argvs) in info {
            request_infos.push(ForwardClientRequestInfo::new(gate_name, gate_host, conn_id, argvs));
        }

        let _server = slf.server.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _server_handle = _server.as_ref().lock().await;
            _server_handle.send_hub_msg(hub_name, 
                HubService::HubForwardClientRequestServiceExt(HubForwardClientRequestServiceExt::new(service_name, request_infos))).await
        })
    }

    pub fn hub_call_hub_rpc(
        slf: PyRefMut<'_, Self>, 
        hub_name: String, 
        entity_id: String, 
        msg_cb_id: i64,
        method: String,
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_hub_rpc begin!");

        let _server = slf.server.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _server_handle = _server.as_ref().lock().await;
            _server_handle.send_hub_msg(
                hub_name, 
                HubService::HubCallRpc(
                    HubCallHubRpc::new(entity_id, msg_cb_id, Msg::new(method, argvs)))).await
        })
    }

    pub fn hub_call_hub_rsp(
        slf: PyRefMut<'_, Self>, 
        hub_name: String, 
        entity_id: String, 
        msg_cb_id: i64,
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_hub_rsp begin!");

        let _server = slf.server.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _server_handle = _server.as_ref().lock().await;
            _server_handle.send_hub_msg(
                hub_name, 
                HubService::HubCallRsp(
                    HubCallHubRsp::new(RpcRsp::new(entity_id, msg_cb_id, argvs)))).await
        })
    }

    pub fn hub_call_hub_err(
        slf: PyRefMut<'_, Self>, 
        hub_name: String, 
        entity_id: String, 
        msg_cb_id: i64,
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_hub_err begin!");

        let _server = slf.server.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _server_handle = _server.as_ref().lock().await;
            _server_handle.send_hub_msg(
                hub_name, 
                HubService::HubCallErr(
                    HubCallHubErr::new(RpcErr::new(entity_id, msg_cb_id, argvs)))).await
        })
    }

    pub fn hub_call_hub_ntf(
        slf: PyRefMut<'_, Self>, 
        hub_name: String, 
        entity_id: String, 
        method: String,
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_hub_ntf begin!");

        let _server = slf.server.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _server_handle = _server.as_ref().lock().await;
            _server_handle.send_hub_msg(
                hub_name, 
                HubService::HubCallNtf(
                    HubCallHubNtf::new(entity_id, Msg::new(method, argvs)))).await
        })
    }

    pub fn hub_call_hub_wait_migrate_entity(
        slf: PyRefMut<'_, Self>, 
        hub_name: String, 
        entity_id: String) -> bool 
    {
        trace!("hub_call_hub_wait_migrate_entity begin!");
        with_server!(slf, |s| s.send_hub_msg(hub_name, HubService::WaitMigrateEntity(HubCallHubWaitMigrateEntity::new(entity_id))).await)
    }

    pub fn hub_call_hub_migrate_entity(
        slf: PyRefMut<'_, Self>, 
        hub_name: String, 
        service_name: String,
        entity_type: String,
        entity_id: String,
        main_gate_name: String,
        main_conn_id: String,
        gates: Vec<String>,
        hubs: Vec<String>,
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_hub_migrate_entity begin!");

        let _server = slf.server.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _server_handle = _server.as_ref().lock().await;
            _server_handle.send_hub_msg(
                hub_name, 
                HubService::MigrateEntity(
                    HubCallHubMigrateEntity::new(service_name, entity_id, entity_type, main_gate_name, main_conn_id, gates, hubs, argvs))).await
        })
    }

    pub fn hub_call_create_migrate_entity(slf: PyRefMut<'_, Self>, hub_name: String, entity_id: String) -> bool {
        trace!("hub_call_hub_migrate_entity_complete begin!");

        let _server = slf.server.clone();
        let _self_name = slf.hub_name.clone();
        slf._listen_rt.handle().block_on(async move {
            let mut _server_handle = _server.as_ref().lock().await;
            _server_handle.send_hub_msg(
                hub_name, 
                HubService::CreateMigrateEntity(
                    HubCallHubCreateMigrateEntity::new(_self_name, entity_id))).await
        })
    }

    #[pyo3(signature = (hub_name, entity_id, new_hub_name = None))]
    pub fn hub_call_hub_migrate_entity_complete(
        slf: PyRefMut<'_, Self>, 
        hub_name: String, 
        entity_id: String,
        new_hub_name: Option<String>) -> bool 
    {
        trace!("hub_call_hub_migrate_entity_complete begin!");

        let _server = slf.server.clone();
        // 迁移完成后实体已归属的 hub（目标 hub）：gate/有镜像 subentity 的 hub 要用它
        // 更新归属，不能再用调用方自己（源 hub）——否则会把实体绑回旧 hub。
        let _self_name = new_hub_name.filter(|s| !s.is_empty()).unwrap_or_else(|| slf.hub_name.clone());
        slf._listen_rt.handle().block_on(async move {
            let mut _server_handle = _server.as_ref().lock().await;
            _server_handle.send_hub_msg(
                hub_name, 
                HubService::MigrateEntityComplete(
                    HubCallHubMigrateEntityComplete::new(_self_name, entity_id))).await
        })
    }

    pub fn hub_call_client_create_remote_entity(
        slf: PyRefMut<'_, Self>, 
        gate_name: String, 
        is_migrate: bool,
        conn_id: Vec<String>, 
        main_conn_id: String, 
        entity_id: String, 
        entity_type: String, 
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_client_create_remote_entity begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::CreateRemoteEntity(HubCallClientCreateRemoteEntity::new(is_migrate, conn_id, main_conn_id, entity_id, entity_type, argvs))).await)
    }

    pub fn hub_call_client_delete_remote_entity(slf: PyRefMut<'_, Self>, gate_name: String, entity_id: String) -> bool {
        trace!("hub_call_client_delete_remote_entity begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::DeleteRemoteEntity(HubCallClientDeleteRemoteEntity::new(entity_id))).await)
    }

    pub fn hub_call_client_remove_remote_entity(slf: PyRefMut<'_, Self>, gate_name: String, entity_id: String, conn_id: String) -> bool {
        trace!("hub_call_client_delete_remote_entity begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::ClientRemoveRemoteEntity(HubCallClientRemoveRemoteEntity::new(entity_id, conn_id))).await)
    }

    pub fn hub_call_client_refresh_entity(slf: PyRefMut<'_, Self>, 
        gate_name: String, 
        is_migrate: bool,
        conn_id: String, 
        is_main: bool, 
        entity_id: String, 
        entity_type: String, 
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_client_refresh_entity begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::RefreshEntity(HubCallClientRefreshEntity::new(is_migrate, conn_id, is_main, entity_id, entity_type, argvs))).await)
    }

    pub fn hub_call_client_rpc(
        slf: PyRefMut<'_, Self>, 
        gate_name: String, 
        entity_id: String, 
        msg_cb_id: i64, 
        method: String, 
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_client_rpc begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::CallRpc(HubCallClientRpc::new(entity_id, msg_cb_id, Msg::new(method, argvs)))).await)
    }

    pub fn hub_call_client_rsp(
        slf: PyRefMut<'_, Self>, 
        gate_name: String, 
        conn_id: String, 
        entity_id: String, 
        msg_cb_id: i64, 
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_client_rsp begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::CallRsp(HubCallClientRsp::new(conn_id, RpcRsp::new(entity_id, msg_cb_id, argvs)))).await)
    }

    pub fn hub_call_client_err(
        slf: PyRefMut<'_, Self>, 
        gate_name: String, 
        conn_id: String, 
        entity_id: String, 
        msg_cb_id: i64, 
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_client_err begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::CallErr(HubCallClientErr::new(conn_id, RpcErr::new(entity_id, msg_cb_id, argvs)))).await)
    }

    pub fn hub_call_client_ntf(
        slf: PyRefMut<'_, Self>, 
        gate_name: String, 
        conn_id: Option<String>, 
        entity_id: String, 
        method: String, 
        argvs: Vec<u8>) -> bool 
    {
        trace!("hub_call_client_ntf begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::CallNtf(HubCallClientNtf::new(conn_id, entity_id, Msg::new(method, argvs)))).await)
    }

    pub fn hub_call_client_global(slf: PyRefMut<'_, Self>, gate_name: String, method: String, argvs: Vec<u8>) -> bool {
        trace!("hub_call_client_global begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::CallGlobal(HubCallClientGlobal::new(Msg::new(method, argvs)))).await)
    }

    pub fn hub_call_kick_off_client(slf: PyRefMut<'_, Self>, old_gate_name: String, old_conn_id: String, prompt_info: String) -> bool {
        trace!("hub_call_kick_off_client begin!");
        with_server!(slf, |s| s.send_gate_msg(old_gate_name, GateHubService::KickOff(HubCallKickOffClient::new(old_conn_id, prompt_info))).await)
    }

    pub fn hub_call_kick_off_client_complete(slf: PyRefMut<'_, Self>, gate_name: String, conn_id: String) -> bool {
        trace!("hub_call_kick_off_client_complete begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::KickOffComplete(HubCallKickOffClientComplete::new(conn_id))).await)
    }

    pub fn hub_call_transfer_client(slf: PyRefMut<'_, Self>, old_gate_name: String, old_conn_id: String, new_gate_name: String, new_conn_id: String, is_replace: bool, prompt_info: String) -> bool {
        trace!("hub_call_transfer_client begin!");
        with_server!(slf, |s| s.send_gate_msg(old_gate_name, GateHubService::Transfer(HubCallTransferClient::new(old_conn_id, prompt_info, new_gate_name, new_conn_id, is_replace))).await)
    }

    pub fn hub_call_gate_wait_migrate_entity(slf: PyRefMut<'_, Self>, gate_name: String, entity_id: String) -> bool {
        trace!("hub_call_gate_wait_migrate_entity begin!");
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::WaitMigrateEntity(HubCallWaitMigrateEntity::new(entity_id))).await)
    }

    #[pyo3(signature = (gate_name, entity_id, new_hub_name = None))]
    pub fn hub_call_gate_migrate_entity_complete(slf: PyRefMut<'_, Self>, gate_name: String, entity_id: String, new_hub_name: Option<String>) -> bool {
        trace!("hub_call_gate_migrate_entity_complete begin!");
        // gate 要收到的是实体迁移后的目标 hub 名（用于更新 Entity.hub_name 并回放缓存消息），
        // 不是调用方（源 hub）自己的名字。
        let _self_name = new_hub_name.filter(|s| !s.is_empty()).unwrap_or_else(|| slf.hub_name.clone());
        with_server!(slf, |s| s.send_gate_msg(gate_name, GateHubService::MigrateEntityComplete(HubCallMigrateEntityComplete::new(_self_name, entity_id))).await)
    }

    pub fn get_guid(
        slf: PyRefMut<'_, Self>, 
        dbproxy_name: String,
        db: String,
        collection: String,
        callback_id: String) -> bool 
    {
        trace!("get_guid begin!");
        with_server!(slf, |s| {
            trace!("get_guid _server_handle lock!");
            s.send_db_msg(dbproxy_name.clone(), DbEvent::GetGuid(GetGuidEvent::new(db, collection, callback_id))).await
        })
    }

    pub fn create_object(
        slf: PyRefMut<'_, Self>, 
        dbproxy_name: String,
        db: String,
        collection: String,
        callback_id: String,
        object_info: Vec<u8>) -> bool 
    {
        trace!("create_object begin!");
        with_server!(slf, |s| s.send_db_msg(dbproxy_name, DbEvent::CreateObject(CreateObjectEvent::new(db, collection, callback_id, object_info))).await)
    }

    pub fn update_object(
        slf: PyRefMut<'_, Self>, 
        dbproxy_name: String,
        db: String,
        collection: String,
        callback_id: String,
        query_info: Vec<u8>,
        updata_info: Vec<u8>,
        _upsert: bool) -> bool 
    {
        trace!("update_object begin!");
        with_server!(slf, |s| s.send_db_msg(dbproxy_name, DbEvent::UpdateObject(UpdateObjectEvent::new(db, collection, callback_id, query_info, updata_info, _upsert))).await)
    }

    pub fn find_and_modify(
        slf: PyRefMut<'_, Self>, 
        dbproxy_name: String,
        db: String,
        collection: String,
        callback_id: String,
        query_info: Vec<u8>,
        updata_info: Vec<u8>,
        _new: bool,
        _upsert: bool) -> bool 
    {
        trace!("find_and_modify begin!");
        with_server!(slf, |s| s.send_db_msg(dbproxy_name, DbEvent::FindAndModify(FindAndModifyEvent::new(db, collection, callback_id, query_info, updata_info, _new, _upsert))).await)
    }

    pub fn remove_object(
        slf: PyRefMut<'_, Self>, 
        dbproxy_name: String,
        db: String,
        collection: String,
        callback_id: String,
        query_info: Vec<u8>) -> bool 
    {
        trace!("remove_object begin!");
        with_server!(slf, |s| s.send_db_msg(dbproxy_name, DbEvent::RemoveObject(RemoveObjectEvent::new(db, collection, callback_id, query_info))).await)
    }

    pub fn get_object_info(
        slf: PyRefMut<'_, Self>, 
        dbproxy_name: String,
        db: String,
        collection: String,
        callback_id: String,
        query_info: Vec<u8>,
        skip: i32,
        limit: i32,
        sort: String,
        ascending: bool) -> bool 
    {
        trace!("get_object_info begin!");
        with_server!(slf, |s| s.send_db_msg(dbproxy_name, DbEvent::GetObjectInfo(GetObjectInfoEvent::new(db, collection, callback_id, query_info, skip, limit, sort, ascending))).await)
    }

    pub fn get_object_one(
        slf: PyRefMut<'_, Self>, 
        dbproxy_name: String,
        db: String,
        collection: String,
        callback_id: String,
        query_info: Vec<u8>) -> bool 
    {
        trace!("get_object_one begin!");
        with_server!(slf, |s| s.send_db_msg(dbproxy_name.clone(), DbEvent::GetObjectInfo(GetObjectInfoEvent::new(db, collection, callback_id, query_info, 0, 1, "".to_string(), false))).await)
    }

    pub fn get_object_count(
        slf: PyRefMut<'_, Self>, 
        dbproxy_name: String,
        db: String,
        collection: String,
        callback_id: String,
        query_info: Vec<u8>) -> bool 
    {
        trace!("get_object_count begin!");
        with_server!(slf, |s| s.send_db_msg(dbproxy_name, DbEvent::GetObjectCount(GetObjectCountEvent::new(db, collection, callback_id, query_info))).await)
    }
}

#[pyclass]
pub struct HubConnMsgPump {
    conn_msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
}

#[pymethods]
impl HubConnMsgPump {
    #[new]
    pub fn new(ctx: PyRefMut<HubContext>) -> PyResult<Self> {
        let _server_handle = {
            let mut attempts = 0;
            loop {
                match ctx.server.as_ref().try_lock() {
                    Ok(guard) => break guard,
                    Err(_) if attempts < 50 => {
                        attempts += 1;
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => {
                        error!("Failed to acquire server lock after 500ms");
                        return Err(PyValueError::new_err("Failed to acquire server lock after 500ms"));
                    },
                }
            }
        };

        Ok(HubConnMsgPump{
            conn_msg_handle: _server_handle.get_conn_msg_handle()
        })
    }

    pub fn poll_conn_msg<'a>(slf: PyRefMut<'a, Self>, py_handle: Py<PyAny>) -> bool {
        let py = slf.py();
        ConnCallbackMsgHandle::poll(slf.conn_msg_handle.clone(), py, py_handle)
    }
}

#[pyclass]
pub struct HubDBMsgPump {
    db_msg_handle: Arc<StdMutex<DBCallbackMsgHandle>>,
}

#[pymethods]
impl HubDBMsgPump {
    #[new]
    pub fn new(ctx: PyRefMut<HubContext>) -> PyResult<Self> {
        let _server_handle = {
            let mut attempts = 0;
            loop {
                match ctx.server.as_ref().try_lock() {
                    Ok(guard) => break guard,
                    Err(_) if attempts < 50 => {
                        attempts += 1;
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => {
                        error!("Failed to acquire server lock after 500ms");
                        return Err(PyValueError::new_err("Failed to acquire server lock after 500ms"));
                    },
                }
            }
        };

        Ok(HubDBMsgPump{
            db_msg_handle: _server_handle.get_db_msg_handle()
        })
    }

    pub fn poll_db_msg<'a>(slf: PyRefMut<'a, Self>, py_handle: Py<PyAny>) -> bool {
        let py = slf.py();
        DBCallbackMsgHandle::poll(slf.db_msg_handle.clone(), py, py_handle)
    }
}
