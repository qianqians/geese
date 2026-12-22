use std::sync::{Arc, Weak};

use async_trait::async_trait;
use pyo3::prelude::*;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{error, trace, warn};
use thrift::protocol::{TCompactInputProtocol, TSerializable};
use thrift::transport::TBufferChannel;

use close_handle::CloseHandle;
use net::{NetReader, NetReaderCallback, NetReaderCloseCallback, NetWriter};
use queue::Queue;
use redis_service::redis_mq_channel::RedisMQReader;
use redis_service::redis_service::{RedisMQListenCallback, RedisService, create_lock_key};
use tcp::tcp_server::TcpListenCallback;
use tcp::tcp_socket::{TcpReader, TcpWriter};

use proto::common::{RegServer, RegServerCallback};
use proto::gate::{GateHubService, HubCallTransferEntityComplete};
use proto::hub::HubService;

pub type StdMutex<T> = std::sync::Mutex<T>;

use crate::conn_manager::{attach_gate_proxy, attach_hub_proxy, ConnManager};
use crate::gate_msg_handle::GateCallbackMsgHandle;
use crate::gate_proxy_manager::GateProxy;
use crate::hub_msg_handle::HubCallbackMsgHandle;
use crate::hub_proxy_manager::HubProxy;

async fn get_hub_name_async(conn_proxy: &Arc<Mutex<ConnProxy>>) -> String {
    let mut _conn_proxy = conn_proxy.as_ref().lock().await;
    if let Some(_hub_proxy) = _conn_proxy.hubproxy.clone() {
        let _proxy_tmp = _hub_proxy.as_ref().lock().await;
        _proxy_tmp.hub_name.clone().unwrap_or_default()
    } else {
        String::new()
    }
}

async fn get_gate_name_async(conn_proxy: &Arc<Mutex<ConnProxy>>) -> String {
    let mut _conn_proxy = conn_proxy.as_ref().lock().await;
    if let Some(_gate_proxy) = _conn_proxy.gateproxy.clone() {
        let _proxy_tmp = _gate_proxy.as_ref().lock().await;
        _proxy_tmp.gate_name.clone().unwrap_or_default()
    } else {
        String::new()
    }
}

/// 分发一条 hub 事件：先解析出来源 hub 名，再回调 Python。
///
/// `ev` 按值传（`FnOnce` 里消费），不再 `ev.clone()` —— 以前每条消息都把
/// payload（`argvs`）整份复制一遍。
fn handle_hub_event<T, F>(
    connproxy: &Weak<Mutex<ConnProxy>>,
    rt: &tokio::runtime::Handle,
    err_msg: &str,
    py: Python<'_>,
    py_handle: Py<PyAny>,
    hub_msg_handle: &Arc<HubCallbackMsgHandle>,
    ev: T,
    f: F,
) where
    F: FnOnce(&HubCallbackMsgHandle, Python<'_>, Py<PyAny>, String, T),
{
    match connproxy.upgrade() {
        Some(conn_proxy) => {
            let hub_name = rt.block_on(get_hub_name_async(&conn_proxy));
            // 不再持锁调 Python：`HubCallbackMsgHandle` 现在是空的、无锁（H-E）
            f(hub_msg_handle, py, py_handle, hub_name, ev);
        }
        None => error!("{}", err_msg),
    }
}

fn handle_gate_event<T, F>(
    connproxy: &Weak<Mutex<ConnProxy>>,
    rt: &tokio::runtime::Handle,
    err_msg: &str,
    py: Python<'_>,
    py_handle: Py<PyAny>,
    gate_msg_handle: &Arc<GateCallbackMsgHandle>,
    ev: T,
    f: F,
) where
    F: FnOnce(&GateCallbackMsgHandle, Python<'_>, Py<PyAny>, String, T),
{
    match connproxy.upgrade() {
        Some(conn_proxy) => {
            let gate_name = rt.block_on(get_gate_name_async(&conn_proxy));
            // 同上：无锁（H-E）
            f(gate_msg_handle, py, py_handle, gate_name, ev);
        }
        None => error!("{}", err_msg),
    }
}

pub struct ConnProxy {
    pub wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
    pub hubproxy: Option<Arc<Mutex<HubProxy>>>,
    pub gateproxy: Option<Arc<Mutex<GateProxy>>>,
    msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
}

impl ConnProxy {
    pub fn new(
        _wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
        _msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    ) -> ConnProxy {
        ConnProxy {
            wr: _wr,
            hubproxy: None,
            gateproxy: None,
            msg_handle: _msg_handle,
        }
    }

    pub fn get_msg_handle(&mut self) -> Arc<StdMutex<ConnCallbackMsgHandle>> {
        self.msg_handle.clone()
    }
}

pub struct ConnEvent {
    connproxy: Weak<Mutex<ConnProxy>>,
    ev: HubService,
}

/// poll 分发期间用到的字段快照：**队列锁已经释放**，只带着几个 Arc/String。
///
/// 以前 `poll` 拿着队列的 `std::sync::Mutex` 把整条消息（包括 `block_on` 建连、
/// Python 回调）处理完才放锁：reader 线程想入队只能干等，而且和 `on_event` 的
/// 加锁顺序相反，构成 ABBA 死锁。
struct PollCtx {
    hub_name: String,
    hub_msg_handle: Arc<HubCallbackMsgHandle>,
    gate_msg_handle: Arc<GateCallbackMsgHandle>,
    conn_mgr: Arc<Mutex<ConnManager>>,
    close: Arc<Mutex<CloseHandle>>,
    redis_service: Option<Arc<Mutex<RedisService>>>,
}

pub struct ConnCallbackMsgHandle {
    /// ⚠ **弱引用**。`RedisService.rds` 里的 reader → 回调 → `ConnProxy` → 本结构体，
    /// 这里再存 `Arc` 就是 `ConnCallbackMsgHandle ↔ RedisService ↔ ConnProxy` 的强引用环（R2）。
    pub redis_service: Option<Weak<Mutex<RedisService>>>,
    hub_name: String,
    hub_msg_handle: Arc<HubCallbackMsgHandle>,
    gate_msg_handle: Arc<GateCallbackMsgHandle>,
    /// ⚠ **弱引用**。`ConnManager.connproxys[]` → `ConnProxy.msg_handle` → 本结构体，
    /// 这里再存 `Arc` 就是 `ConnManager ↔ ConnProxy` 的强引用环（R1）。
    /// 用法：`get_conn_mgr()` 拿 `Option<Arc<..>>`，`None` = 进程在退，事件作废直接返回。
    conn_mgr: Weak<Mutex<ConnManager>>,
    close: Arc<Mutex<CloseHandle>>,
    queue: Queue<Box<ConnEvent>>,
    rt_handle: Option<tokio::runtime::Handle>,
}

fn deserialize(data: Vec<u8>) -> Result<HubService, Box<dyn std::error::Error>> {
    trace!("deserialize begin!");
    let mut t = TBufferChannel::with_capacity(data.len(), 0);
    let _ = t.set_readable_bytes(&data);
    let mut i_prot = TCompactInputProtocol::new(t);
    let ev_data = HubService::read_from_in_protocol(&mut i_prot)?;
    Ok(ev_data)
}

impl ConnCallbackMsgHandle {
    pub fn new(
        _hub_name: String,
        _hub_msg_handle: Arc<HubCallbackMsgHandle>,
        _gate_msg_handle: Arc<GateCallbackMsgHandle>,
        _conn_mgr: Arc<Mutex<ConnManager>>,
        _close: Arc<Mutex<CloseHandle>>,
    ) -> Arc<StdMutex<ConnCallbackMsgHandle>> {
        Arc::new(StdMutex::new(ConnCallbackMsgHandle {
            hub_name: _hub_name,
            hub_msg_handle: _hub_msg_handle,
            gate_msg_handle: _gate_msg_handle,
            redis_service: None,
            conn_mgr: Arc::downgrade(&_conn_mgr),
            close: _close,
            queue: Queue::new(),
            rt_handle: None,
        }))
    }

    pub fn set_rt_handle(&mut self, handle: tokio::runtime::Handle) {
        self.rt_handle = Some(handle);
    }

    /// 取全局连接表的句柄。`None` = `ConnManager` 已经没了（进程在退）——
    /// 调用方当作事件作废直接返回，**不要 panic**。
    pub fn get_conn_mgr(&self) -> Option<Arc<Mutex<ConnManager>>> {
        self.conn_mgr.upgrade()
    }

    /// 记下本进程的 redis service（`listen_hub_service` 里调）。只存 `Weak`。
    pub fn set_redis_service(&mut self, service: Option<Arc<Mutex<RedisService>>>) {
        self.redis_service = service.map(|s| Arc::downgrade(&s));
    }

    fn enque_event(&mut self, ev: ConnEvent) {
        let _ = self.queue.enque(Box::new(ev));
    }

    pub async fn on_event(_proxy: Arc<Mutex<ConnProxy>>, data: Vec<u8>) {
        trace!("do_event begin!");

        let _proxy_clone = _proxy.clone();
        // ⚠ 先拿到队列句柄就**立刻放开 ConnProxy 锁**，再反序列化/入队。
        //   原来的顺序是"持 ConnProxy → 锁队列"，而 poll 是"锁队列 → block_on 去锁
        //   ConnProxy"，两边同时发生就是 ABBA 死锁（表现为整个 hub 卡死、日志不再输出）。
        let _handle_arc = {
            let mut _p = _proxy.as_ref().lock().await;
            _p.get_msg_handle()
        };
        let _ev = match deserialize(data) {
            Err(e) => {
                error!("GateClientMsgHandle do_event err:{}", e);
                return;
            }
            Ok(d) => d,
        };
        let mut _handle = _handle_arc
            .as_ref()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        _handle.enque_event(ConnEvent {
            connproxy: Arc::downgrade(&_proxy_clone),
            ev: _ev,
        })
    }

    pub fn poll(
        _handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
        py: Python<'_>,
        py_handle: Py<PyAny>,
    ) -> bool {
        // 锁内只做两件事：取一条事件、把分发要用的 Arc 拍个快照。
        // 之后所有 block_on / Python 回调都在**锁外**做（见 PollCtx 的注释）。
        let (ev_data, rt, _self) = {
            let mut handle = _handle
                .as_ref()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let ev_data = match handle.queue.deque() {
                None => return false,
                Some(ev_data) => ev_data,
            };
            let rt = handle.rt_handle.as_ref().expect("rt_handle not set").clone();
            // conn_mgr 是弱引用：拿不到说明进程在退，这条事件直接作废（不要再往下跑）
            let Some(conn_mgr) = handle.conn_mgr.upgrade() else {
                error!("ConnCallbackMsgHandle::poll: ConnManager is gone, drop event");
                return false;
            };
            let ctx = PollCtx {
                hub_name: handle.hub_name.clone(),
                hub_msg_handle: handle.hub_msg_handle.clone(),
                gate_msg_handle: handle.gate_msg_handle.clone(),
                conn_mgr,
                close: handle.close.clone(),
                redis_service: handle.redis_service.as_ref().and_then(|w| w.upgrade()),
            };
            (ev_data, rt, ctx)
        };
        let _handle_clone = _handle.clone();

        match ev_data.ev {
            // hub msg handle
            HubService::RegServer(ev) => {
                trace!("ev_data.ev HubService::RegServer!");
                if let Some(conn_proxy) = ev_data.connproxy.upgrade() {
                    let _hub_msg_handle_c = _self.hub_msg_handle.clone();
                    let ev_tmp = ev.clone();
                    rt.block_on(async move {
                        {
                            let mut _conn_proxy = conn_proxy.as_ref().lock().await;

                            let svr_name = ev.name.clone().unwrap_or_default();
                            let svr_type = ev.type_.clone().unwrap_or_default();

                            let cb_msg = RegServerCallback::new(_self.hub_name.clone());

                            if svr_type == "hub" {
                                let _proxy =
                                    Arc::new(Mutex::new(HubProxy::new(_conn_proxy.wr.clone())));

                                let mut _proxy_tmp = _proxy.as_ref().lock().await;
                                _proxy_tmp.hub_name = Some(svr_name.clone());

                                let _outbound_conn = {
                                    let mut _conn_mgr = _self.conn_mgr.as_ref().lock().await;
                                    _conn_mgr.add_hub_proxy(svr_name.clone(), _proxy.clone())
                                };
                                _conn_proxy.hubproxy = Some(_proxy.clone());
                                // 出站那条 ConnProxy 的字段在放下 conn_mgr 之后再补（H-A）
                                attach_hub_proxy(_outbound_conn, Some(&conn_proxy), _proxy.clone()).await;

                                _proxy_tmp
                                    .send_hub_msg(HubService::RegServerCallback(cb_msg))
                                    .await;
                            } else if svr_type == "gate" {
                                let _gate_name_tmp = svr_name.clone();
                                let mut _gate_tmp = GateProxy::new(_conn_proxy.wr.clone());

                                _gate_tmp.gate_name = Some(svr_name.clone());
                                _gate_tmp
                                    .send_gate_msg(GateHubService::RegServerCallback(cb_msg))
                                    .await;

                                let _gateproxy = Arc::new(Mutex::new(_gate_tmp));
                                // 入站 gate 连接不在 conn_mgr.connproxys 里，add_gate_proxy 返回 None，
                                // attach_gate_proxy 什么都不做；这里必须把 gateproxy 记到本条连接上，
                                // 否则 gate 断开时 ConnProxyCloseCallback 找不到对端名，死 GateProxy 永不清理。
                                _conn_proxy.gateproxy = Some(_gateproxy.clone());
                                let _outbound_conn = {
                                    let mut _conn_mgr = _self.conn_mgr.as_ref().lock().await;
                                    _conn_mgr.add_gate_proxy(_gate_name_tmp, _gateproxy.clone())
                                };
                                attach_gate_proxy(_outbound_conn, Some(&conn_proxy), _gateproxy).await;
                            }
                        }
                    });
                    _hub_msg_handle_c.do_reg_hub(py, py_handle, ev_tmp);
                } else {
                    error!("hub reg hub conn_proxy is destory!");
                }
            }
            HubService::RegServerCallback(ev) => {
                trace!("ev_data.ev HubService::RegServerCallback!");
                rt.block_on(async move {
                    let mut _conn_mgr = _self.conn_mgr.as_ref().lock().await;
                    let lock_key = create_lock_key(
                        _self.hub_name.clone(),
                        ev.name.clone().unwrap_or_default(),
                    );
                    let value = _conn_mgr.remove_lock(lock_key.clone());
                    let _redis_service = match _self.redis_service.clone() {
                        Some(s) => s,
                        None => {
                            error!("Missing redis_service in msg handle");
                            return;
                        }
                    };
                    let mut _service = _redis_service.as_ref().lock().await;
                    if let Err(e) = _service.release_lock(lock_key.clone(), value, None).await {
                        error!("Failed to release lock '{}': {}", lock_key, e);
                    }
                });
            }
            HubService::QueryEntity(ev) => {
                trace!("ev_data.ev HubService::QueryEntity!");
                handle_hub_event(
                    &ev_data.connproxy,
                    &rt,
                    "hub query entity conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.hub_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_query_service_entity(py, pyh, name, ev),
                );
            }
            HubService::CreateServiceEntity(ev) => {
                trace!("ev_data.ev HubService::CreateServiceEntity!");
                handle_hub_event(
                    &ev_data.connproxy,
                    &rt,
                    "hub create service entity conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.hub_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_create_service_entity(py, pyh, name, ev),
                );
            }
            HubService::HubForwardClientRequestService(ev) => {
                trace!("ev_data.ev HubService::HubForwardClientRequestService!");
                if let Some(conn_proxy) = ev_data.connproxy.upgrade() {
                    let _hub_msg_handle_c = _self.hub_msg_handle.clone();
                    let ev_tmp = ev.clone();
                    trace!("ev_data.ev HubService::HubForwardClientRequestService! get ev_tmp");
                    let hub_name = rt.block_on(async move {
                        trace!("ev_data.ev HubService::HubForwardClientRequestService! rt.block_on");
                        let mut hub_name: String = "".to_string();
                        {
                            let mut _conn_proxy = conn_proxy.as_ref().lock().await;
                            trace!("ev_data.ev HubService::HubForwardClientRequestService! conn_proxy.lock");

                            if let Some(_hub_proxy) = _conn_proxy.hubproxy.clone() {
                                let _proxy_tmp = _hub_proxy.as_ref().lock().await;
                                trace!("ev_data.ev HubService::HubForwardClientRequestService! hubproxy.lock");

                                hub_name = _proxy_tmp.hub_name.clone().unwrap_or_default();
                                let _gate_name = match ev.gate_name.clone() {
                                    Some(n) => n,
                                    None => {
                                        error!("Missing required field 'gate_name' in HubForwardClientRequestService");
                                        return hub_name;
                                    }
                                };
                                let _gate_host = ev.gate_host.clone().unwrap_or_default();

                                // 建连前先把 conn_mgr / redis 锁都放开：
                                // TCP connect 最长 5s，持锁会把整个 hub 堵住。
                                let _need_connect = {
                                    let mut _conn_mgr = _self.conn_mgr.as_ref().lock().await;
                                    if _conn_mgr.get_gate_proxy(&_gate_name).is_some() {
                                        false
                                    } else {
                                        let _redis_service: Arc<Mutex<RedisService>> = match _self.redis_service.clone() {
                                            Some(s) => s,
                                            None => {
                                                error!("Missing redis_service in msg handle");
                                                return hub_name;
                                            }
                                        };
                                        let mut _service: tokio::sync::MutexGuard<'_, RedisService> = _redis_service.as_ref().lock().await;
                                        let _lock_key = create_lock_key(_gate_name.clone(), _conn_mgr.get_hub_name());
                                        let value = match _service.acquire_lock(_lock_key.clone(), 3, Some(20)).await {
                                            Ok(v) => v,
                                            Err(e) => {
                                                error!("Failed to acquire lock for gate '{}': {}", _gate_name, e);
                                                return hub_name;
                                            }
                                        };
                                        _conn_mgr.add_lock(_lock_key, value);
                                        true
                                    }
                                };
                                if _need_connect {
                                    if let Some(_wr_arc) = crate::conn_manager::connect_server(
                                        _gate_name.clone(),
                                        _gate_host.clone(),
                                        _handle_clone.clone(),
                                        _self.conn_mgr.clone(),
                                        _self.close.clone()).await
                                    {
                                        let mut _gate_tmp = GateProxy::new(_wr_arc);
                                        _gate_tmp.gate_name = Some(_gate_name.clone());
                                        _gate_tmp.gate_host = Some(_gate_host.clone());
                                        _gate_tmp.send_gate_msg(GateHubService::RegServer(RegServer::new(_self.hub_name.clone(), "hub".to_string()))).await;

                                        let _gateproxy = Arc::new(Mutex::new(_gate_tmp));
                                        let _outbound_conn = {
                                            let mut _conn_mgr = _self.conn_mgr.as_ref().lock().await;
                                            _conn_mgr.add_gate_proxy(_gate_name.clone(), _gateproxy.clone())
                                        };
                                        // 不要写 _conn_proxy.gateproxy：这个 ConnProxy 是**来源 hub**的连接，
                                        // 写上去会让它断开时误删健康的 gate proxy（gate 自己的 ConnProxy 由 attach 补）。
                                        attach_gate_proxy(_outbound_conn, Some(&conn_proxy), _gateproxy).await;
                                    }
                                }
                                trace!("ev_data.ev HubService::HubForwardClientRequestService! connect gate done");
                            }
                            else {
                                error!("HubService::HubForwardClientRequestService! wrong msg handle!");
                            }
                        }
                        trace!("ev_data.ev HubService::HubForwardClientRequestService! async move hub_name:{}", hub_name);
                        return hub_name;
                    });

                    trace!(
                        "ev_data.ev HubService::HubForwardClientRequestService! hub_name:{}",
                        hub_name
                    );
                    _hub_msg_handle_c
                        .do_forward_client_request_service(py, py_handle, hub_name, ev_tmp);
                } else {
                    error!("hub forward client request service conn_proxy is destory!");
                }
            }
            HubService::HubForwardClientRequestServiceExt(ev) => {
                trace!("ev_data.ev HubService::HubForwardClientRequestServiceExt!");
                if let Some(conn_proxy) = ev_data.connproxy.upgrade() {
                    let _hub_msg_handle_c = _self.hub_msg_handle.clone();
                    let ev_tmp = ev.clone();
                    let hub_name = rt.block_on(async move {
                        let mut hub_name: String = "".to_string();
                        {
                            let mut _conn_proxy = conn_proxy.as_ref().lock().await;

                            if let Some(_hub_proxy) = _conn_proxy.hubproxy.clone() {
                                let _proxy_tmp = _hub_proxy.as_ref().lock().await;
                                hub_name = _proxy_tmp.hub_name.clone().unwrap_or_default();

                                for info in ev.request_infos.unwrap_or_default() {
                                    let _gate_name = match info.gate_name.clone() {
                                        Some(n) => n,
                                        None => {
                                            error!("Missing required field 'gate_name' in HubForwardClientRequestServiceExt");
                                            continue;
                                        }
                                    };
                                    let _gate_host = info.gate_host.clone().unwrap_or_default();

                                    // 同 HubForwardClientRequestService：建连不持 conn_mgr / redis 锁
                                    let _need_connect = {
                                        let mut _conn_mgr = _self.conn_mgr.as_ref().lock().await;
                                        if _conn_mgr.get_gate_proxy(&_gate_name).is_some() {
                                            false
                                        } else {
                                            let _redis_service = match _self.redis_service.clone() {
                                                Some(s) => s,
                                                None => {
                                                    error!("Missing redis_service in msg handle");
                                                    return hub_name;
                                                }
                                            };
                                            let mut _service = _redis_service.as_ref().lock().await;
                                            let _lock_key = create_lock_key(_gate_name.clone(), _conn_mgr.get_hub_name());

                                            let value = match _service.acquire_lock(_lock_key.clone(), 3, Some(20)).await {
                                                Ok(v) => v,
                                                Err(e) => {
                                                    error!("Failed to acquire lock for gate '{}': {}", _gate_name, e);
                                                    return hub_name;
                                                }
                                            };
                                            _conn_mgr.add_lock(_lock_key, value);
                                            true
                                        }
                                    };
                                    if _need_connect {
                                        if let Some(_wr_arc) = crate::conn_manager::connect_server(
                                            _gate_name.clone(),
                                            _gate_host.clone(),
                                            _handle_clone.clone(),
                                            _self.conn_mgr.clone(),
                                            _self.close.clone()).await
                                        {
                                            let mut _gate_tmp = GateProxy::new(_wr_arc);
                                            _gate_tmp.gate_name = Some(_gate_name.clone());
                                            _gate_tmp.gate_host = Some(_gate_host.clone());
                                            _gate_tmp.send_gate_msg(GateHubService::RegServer(RegServer::new(_self.hub_name.clone(), "hub".to_string()))).await;

                                            let _gateproxy = Arc::new(Mutex::new(_gate_tmp));
                                            let _outbound_conn = {
                                                let mut _conn_mgr = _self.conn_mgr.as_ref().lock().await;
                                                _conn_mgr.add_gate_proxy(_gate_name.clone(), _gateproxy.clone())
                                            };
                                            // 同 HubForwardClientRequestService：不能覆盖源 hub 的 ConnProxy.gateproxy
                                            attach_gate_proxy(_outbound_conn, Some(&conn_proxy), _gateproxy).await;
                                        }
                                    }
                                }
                            }
                            else {
                                error!("HubService::HubForwardClientRequestService! wrong msg handle!");
                            }
                        }
                        return hub_name;
                    });

                    _hub_msg_handle_c
                        .do_forward_client_request_service_ext(py, py_handle, hub_name, ev_tmp);
                } else {
                    error!("hub forward client request service conn_proxy is destory!");
                }
            }
            HubService::HubCallRpc(ev) => {
                trace!("ev_data.ev HubService::HubCallRpc!");
                handle_hub_event(
                    &ev_data.connproxy,
                    &rt,
                    "hub call rpc conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.hub_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_call_hub_rpc(py, pyh, name, ev),
                );
            }
            HubService::HubCallRsp(ev) => {
                trace!("ev_data.ev HubService::HubCallRsp!");
                handle_hub_event(
                    &ev_data.connproxy,
                    &rt,
                    "hub call rsp conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.hub_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_call_hub_rsp(py, pyh, name, ev),
                );
            }
            HubService::HubCallErr(ev) => {
                trace!("ev_data.ev HubService::HubCallErr!");
                handle_hub_event(
                    &ev_data.connproxy,
                    &rt,
                    "hub call err conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.hub_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_call_hub_err(py, pyh, name, ev),
                );
            }
            HubService::HubCallNtf(ev) => {
                trace!("ev_data.ev HubService::HubCallNtf!");
                handle_hub_event(
                    &ev_data.connproxy,
                    &rt,
                    "hub call ntf conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.hub_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_call_hub_ntf(py, pyh, name, ev),
                );
            }
            HubService::WaitMigrateEntity(ev) => {
                trace!("ev_data.ev HubService::WaitMigrateEntity!");
                handle_hub_event(
                    &ev_data.connproxy,
                    &rt,
                    "wait migrate entity conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.hub_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_wait_migrate_entity(py, pyh, name, ev),
                );
            }
            HubService::MigrateEntity(ev) => {
                trace!("ev_data.ev HubService::MigrateEntity!");
                handle_hub_event(
                    &ev_data.connproxy,
                    &rt,
                    "migrate entity conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.hub_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_migrate_entity(py, pyh, name, ev),
                );
            }
            HubService::CreateMigrateEntity(ev) => {
                trace!("ev_data.ev HubService::CreateMigrateEntity!");
                handle_hub_event(
                    &ev_data.connproxy,
                    &rt,
                    "migrate entity complete conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.hub_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_create_migrate_entity(py, pyh, name, ev),
                );
            }
            HubService::MigrateEntityComplete(ev) => {
                trace!("ev_data.ev HubService::MigrateEntityComplete!");
                handle_hub_event(
                    &ev_data.connproxy,
                    &rt,
                    "migrate entity complete conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.hub_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_migrate_entity_complete(py, pyh, name, ev),
                );
            }

            // gate msg handle
            HubService::ClientRequestLogin(ev) => {
                if let Some(conn_proxy) = ev_data.connproxy.upgrade() {
                    let _gate_msg_handle_c = _self.gate_msg_handle.clone();
                    let ev_tmp = ev.clone();
                    rt.block_on(async move {
                        {
                            let mut _conn_proxy = conn_proxy.as_ref().lock().await;

                            let _gate_name = match ev.gate_name.clone() {
                                Some(n) => n,
                                None => {
                                    error!(
                                        "Missing required field 'gate_name' in ClientRequestLogin"
                                    );
                                    return;
                                }
                            };
                            let _proxy =
                                Arc::new(Mutex::new(GateProxy::new(_conn_proxy.wr.clone())));

                            let _outbound_conn = {
                                let mut _conn_mgr = _self.conn_mgr.as_ref().lock().await;
                                _conn_mgr.add_gate_proxy(_gate_name.clone(), _proxy.clone())
                            };
                            _conn_proxy.gateproxy = Some(_proxy.clone());
                            attach_gate_proxy(_outbound_conn, Some(&conn_proxy), _proxy.clone()).await;

                            let mut _proxy_tmp = _proxy.as_ref().lock().await;
                            _proxy_tmp.gate_name = Some(_gate_name.clone());
                            _proxy_tmp.gate_host = Some(ev.clone().gate_host.unwrap_or_default());

                            let cb_msg = RegServerCallback::new(_self.hub_name.clone());
                            let msg = GateHubService::RegServerCallback(cb_msg);
                            _proxy_tmp.send_gate_msg(msg).await;
                        }
                    });

                    _gate_msg_handle_c.do_client_request_login(py, py_handle, ev_tmp);
                } else {
                    error!("gate client request login conn_proxy is destory!");
                }
            }
            HubService::ClientRequestReconnect(ev) => {
                if let Some(conn_proxy) = ev_data.connproxy.upgrade() {
                    let _gate_msg_handle_c = _self.gate_msg_handle.clone();
                    let _ev_tmp = ev.clone();
                    rt.block_on(async move {
                        {
                            let mut _conn_proxy = conn_proxy.as_ref().lock().await;

                            let _gate_name = match ev.gate_name.clone() {
                            Some(n) => n,
                            None => {
                                error!("Missing required field 'gate_name' in ClientRequestReconnect");
                                return;
                            }
                        };

                            let _proxy = Arc::new(Mutex::new(
                                GateProxy::new(_conn_proxy.wr.clone())
                            ));
                            let mut _proxy_tmp = _proxy.as_ref().lock().await;

                            _proxy_tmp.gate_name = Some(_gate_name.clone());
                            _proxy_tmp.gate_host = ev.gate_host;

                            let _outbound_conn = {
                                let mut _conn_mgr = _self.conn_mgr.as_ref().lock().await;
                                _conn_mgr.add_gate_proxy(_gate_name.clone(), _proxy.clone())
                            };
                            _conn_proxy.gateproxy = Some(_proxy.clone());
                            attach_gate_proxy(_outbound_conn, Some(&conn_proxy), _proxy.clone()).await;

                            let cb_msg = RegServerCallback::new(_self.hub_name.clone());
                            let msg = GateHubService::RegServerCallback(cb_msg);
                            _proxy_tmp.send_gate_msg(msg).await;
                        }
                    });

                    _gate_msg_handle_c.do_client_request_reconnect(py, py_handle, _ev_tmp);
                } else {
                    error!("gate client request reconnect conn_proxy is destory!");
                }
            }
            HubService::TransferMsgEnd(ev) => {
                // 只是 gate 对"Transfer 已下发"的确认。原来用它取消 1 秒的顶号兜底 Timer，
                // 那个兜底本身是坏的（`on_reconnect` 里 argvs 必 KeyError）已删除 —— 现在
                // 这条消息没有需要做的清理，消费掉、留一行 trace 就行。
                trace!("TransferMsgEnd conn_id:{:?} (nothing to clean)", ev.conn_id);
            }
            HubService::TransferEntityControl(ev) => {
                trace!(
                    "TransferEntityControl conn_id={:?} entity_id={:?}",
                    ev.conn_id, ev.entity_id
                );

                let conn_id = ev.conn_id.clone();
                let entity_id = ev.entity_id.clone();

                _self
                    .gate_msg_handle
                    .do_transfer_entity_control(py, py_handle, ev);

                if let Some(conn_proxy) = ev_data.connproxy.upgrade() {
                    _ = rt.block_on(async move {
                        let mut _conn_proxy = conn_proxy.as_ref().lock().await;

                        if let Some(_gate_proxy) = &_conn_proxy.gateproxy {
                            let mut _proxy_tmp = _gate_proxy.as_ref().lock().await;
                            _proxy_tmp
                                .send_gate_msg(GateHubService::TransferComplete(
                                    HubCallTransferEntityComplete::new(
                                        conn_id.unwrap_or_default(),
                                        entity_id.unwrap_or_default(),
                                    ),
                                ))
                                .await;
                        } else {
                            error!("HubService::TransferEntityControl! wrong msg handle!");
                        }

                        trace!("TransferEntityControl send_gate_msg end!");
                    });
                } else {
                    error!("gate client Transfer Entity Control conn_proxy is destory!");
                }

                trace!("TransferEntityControl end!");
            }
            HubService::KickOffClient(ev) => {
                handle_gate_event(
                    &ev_data.connproxy,
                    &rt,
                    "gate client kick off conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.gate_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_client_kick_off(py, pyh, name, ev),
                );
            }
            HubService::ClientDisconnnect(ev) => {
                handle_gate_event(
                    &ev_data.connproxy,
                    &rt,
                    "gate client disconnect conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.gate_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_client_disconnnect(py, pyh, name, ev),
                );
            }
            HubService::ClientRequestService(ev) => {
                if let Some(conn_proxy) = ev_data.connproxy.upgrade() {
                    let _gate_msg_handle_c = _self.gate_msg_handle.clone();
                    let _ev_tmp = ev.clone();
                    let gate_name = rt.block_on(async move {
                        let gate_name: String;
                        {
                            let mut _conn_proxy = conn_proxy.as_ref().lock().await;

                            if let Some(_gate_proxy) = _conn_proxy.gateproxy.clone() {
                                let _proxy_tmp = _gate_proxy.as_ref().lock().await;
                                gate_name = _proxy_tmp.gate_name.clone().unwrap_or_default();
                            } else {
                                gate_name = ev.gate_name.unwrap_or_default();
                                let _proxy =
                                    Arc::new(Mutex::new(GateProxy::new(_conn_proxy.wr.clone())));
                                let mut _proxy_tmp = _proxy.as_ref().lock().await;

                                _proxy_tmp.gate_name = Some(gate_name.clone());
                                _proxy_tmp.gate_host = ev.gate_host;

                                let _outbound_conn = {
                                    let mut _conn_mgr = _self.conn_mgr.as_ref().lock().await;
                                    _conn_mgr.add_gate_proxy(gate_name.clone(), _proxy.clone())
                                };
                                _conn_proxy.gateproxy = Some(_proxy.clone());
                                // 出站那条 ConnProxy 在锁外补（H-A：add_*_proxy 不再锁它）
                                attach_gate_proxy(_outbound_conn, Some(&conn_proxy), _proxy.clone()).await;

                                let cb_msg = RegServerCallback::new(_self.hub_name.clone());
                                let msg = GateHubService::RegServerCallback(cb_msg);
                                _proxy_tmp.send_gate_msg(msg).await;

                                warn!("HubService::ClientRequestService! wrong msg handle!");
                            }
                        }
                        return gate_name;
                    });
                    _gate_msg_handle_c.do_client_request_service(py, py_handle, gate_name, _ev_tmp);
                } else {
                    error!("gate client request service conn_proxy is destory!");
                }
            }
            HubService::ClientCallRpc(ev) => {
                handle_gate_event(
                    &ev_data.connproxy,
                    &rt,
                    "gate client call rpc conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.gate_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_client_call_rpc(py, pyh, name, ev),
                );
            }
            HubService::ClientCallRsp(ev) => {
                handle_gate_event(
                    &ev_data.connproxy,
                    &rt,
                    "gate client call rsp conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.gate_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_client_call_rsp(py, pyh, name, ev),
                );
            }
            HubService::ClientCallErr(ev) => {
                handle_gate_event(
                    &ev_data.connproxy,
                    &rt,
                    "gate client call err conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.gate_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_client_call_err(py, pyh, name, ev),
                );
            }
            HubService::ClientCallNtf(ev) => {
                handle_gate_event(
                    &ev_data.connproxy,
                    &rt,
                    "gate client call ntf conn_proxy is destory!",
                    py,
                    py_handle,
                    &_self.gate_msg_handle,
                    ev,
                    |h, py, pyh, name, ev| h.do_client_call_ntf(py, pyh, name, ev),
                );
            }
        };

        return true;
    }
}

pub struct ConnProxyReaderCallback {
    connproxy: Arc<Mutex<ConnProxy>>,
}

#[async_trait]
impl NetReaderCallback for ConnProxyReaderCallback {
    async fn cb(&mut self, data: Vec<u8>) {
        ConnCallbackMsgHandle::on_event(self.connproxy.clone(), data).await
    }
}

impl ConnProxyReaderCallback {
    pub fn new(_connproxy: Arc<Mutex<ConnProxy>>) -> ConnProxyReaderCallback {
        ConnProxyReaderCallback {
            connproxy: _connproxy,
        }
    }
}

pub struct ConnProxyCloseCallback {
    connproxy: Arc<Mutex<ConnProxy>>,
    conn_mgr: Arc<Mutex<ConnManager>>,
    name: Option<String>,
}

impl ConnProxyCloseCallback {
    pub fn new(
        _connproxy: Arc<Mutex<ConnProxy>>,
        _conn_mgr: Arc<Mutex<ConnManager>>,
        _name: Option<String>,
    ) -> ConnProxyCloseCallback {
        ConnProxyCloseCallback {
            connproxy: _connproxy,
            conn_mgr: _conn_mgr,
            name: _name,
        }
    }
}

#[async_trait]
impl NetReaderCloseCallback for ConnProxyCloseCallback {
    async fn on_close(&mut self) {
        let wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>;
        let mut peer_name = self.name.clone();
        {
            let mut _conn = self.connproxy.as_ref().lock().await;
            wr = _conn.wr.clone();
            if peer_name.is_none() {
                if let Some(gp) = &_conn.gateproxy {
                    let g = gp.as_ref().lock().await;
                    peer_name = g.gate_name.clone();
                }
            }
            if peer_name.is_none() {
                if let Some(hp) = &_conn.hubproxy {
                    let h = hp.as_ref().lock().await;
                    peer_name = h.hub_name.clone();
                }
            }
        }

        let mut _wr = wr.as_ref().lock().await;
        _wr.close().await;
        drop(_wr);

        if let Some(n) = peer_name {
            let mut _conn_mgr = self.conn_mgr.as_ref().lock().await;
            _conn_mgr.remove_conn_proxy(&n);
        }
    }
}

pub struct ConnProxyManager {
    conn_msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    join_list: Vec<JoinHandle<()>>,
}

#[async_trait]
impl RedisMQListenCallback for ConnProxyManager {
    async fn redis_mq_cb(
        &mut self,
        rd: Arc<Mutex<RedisMQReader>>,
        wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
    ) {
        self.prune_joins();
        let _connproxy = Arc::new(Mutex::new(ConnProxy::new(wr, self.conn_msg_handle.clone())));
        let mut _rd_ref = rd.as_ref().lock().await;
        self.join_list
            .push(_rd_ref.start(Arc::new(Mutex::new(Box::new(
                ConnProxyReaderCallback::new(_connproxy),
            )))));
    }
}

#[async_trait]
impl TcpListenCallback for ConnProxyManager {
    async fn cb(&mut self, rd: TcpReader, wr: TcpWriter) {
        self.prune_joins();
        let _wr_arc: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(wr)));
        let _connproxy = Arc::new(Mutex::new(ConnProxy::new(
            _wr_arc,
            self.conn_msg_handle.clone(),
        )));
        let conn_mgr = {
            let h = self
                .conn_msg_handle
                .as_ref()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            h.get_conn_mgr()
        };
        let Some(conn_mgr) = conn_mgr else {
            // ConnManager 没了 = 进程在退：不再给这条新连接起读线程（它会随 wr 一起关掉）
            error!("ConnProxyManager::cb: ConnManager is gone, skip new connection");
            return;
        };
        let _close_cb: Arc<Mutex<Box<dyn NetReaderCloseCallback + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(ConnProxyCloseCallback::new(
                _connproxy.clone(),
                conn_mgr,
                None,
            ))));
        self.join_list.push(rd.start(
            Arc::new(Mutex::new(Box::new(ConnProxyReaderCallback::new(
                _connproxy,
            )))),
            Some(_close_cb),
        ));
    }
}

impl ConnProxyManager {
    /// 清理已结束的 reader 任务句柄，避免连接重连时 `join_list` 无限增长。
    fn prune_joins(&mut self) {
        self.join_list.retain(|j| !j.is_finished());
    }

    pub fn new_tcp_callback(
        _conn_msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    ) -> Arc<Mutex<Box<dyn TcpListenCallback + Send + 'static>>> {
        Arc::new(Mutex::new(Box::new(ConnProxyManager {
            conn_msg_handle: _conn_msg_handle,
            join_list: Vec::new(),
        })))
    }

    pub fn new_redis_mq_callback(
        _conn_msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    ) -> Arc<Mutex<Box<dyn RedisMQListenCallback + Send + 'static>>> {
        Arc::new(Mutex::new(Box::new(ConnProxyManager {
            conn_msg_handle: _conn_msg_handle,
            join_list: Vec::new(),
        })))
    }
}
