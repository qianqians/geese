use rand::seq::IndexedMutRandom;
use std::sync::{Arc, Weak};
use tokio::sync::Mutex;
use tracing::{debug, error, info, trace, warn};

use thrift::protocol::TSerializable;

use crate::compact_input::BoundedCompactInputProtocol;

use proto::gate::{
    ClientCallGateHeartbeats, ClientCallHubErr, ClientCallHubNtf, ClientCallHubRpc,
    ClientCallHubRsp, ClientRequestHubLogin, ClientRequestHubReconnect, ClientRequestHubService,
    GateClientService,
};

use proto::hub::{
    ClientCallErr, ClientCallNtf, ClientCallRpc, ClientCallRsp, ClientRequestService, HubService,
};

use proto::client::{ClientService, GateCallHeartbeats};

use queue::Queue;
use time::OffsetTime;

use crate::client_proxy_manager::entry_hub_service;
use crate::client_proxy_manager::{ClientProxy, request_login, request_reconnect};
use crate::conn_manager::ConnManager;

struct ClientEvent {
    proxy: Weak<Mutex<ClientProxy>>,
    ev: GateClientService,
}

pub struct GateClientMsgHandle {
    queue: Queue<Box<ClientEvent>>,
    offset_time: Arc<Mutex<OffsetTime>>,
}

fn deserialize(data: Vec<u8>) -> Result<GateClientService, Box<dyn std::error::Error>> {
    trace!("deserialize begin!");
    // 用有界 compact 读取器：bytes/string/list/map 的长度先校验实际剩余字节，
    // 再分配 / 交生成代码（thrift 自带的 TCompactInputProtocol 会先按不可信长度 vec![]，
    // 客户端发一个十几字节的坏包就能把 gate 打成 OOM）。
    let mut i_prot = BoundedCompactInputProtocol::new(&data);
    let ev_data = GateClientService::read_from_in_protocol(&mut i_prot)?;
    Ok(ev_data)
}

impl GateClientMsgHandle {
    pub fn new(offset_time: Arc<Mutex<OffsetTime>>) -> Arc<Mutex<GateClientMsgHandle>> {
        Arc::new(Mutex::new(GateClientMsgHandle {
            queue: Queue::new(),
            offset_time: offset_time,
        }))
    }

    fn enque_event(&mut self, ev: ClientEvent) {
        let _ = self.queue.enque(Box::new(ev));
    }

    pub async fn on_event(&mut self, _proxy: Arc<Mutex<ClientProxy>>, data: Vec<u8>) {
        trace!("do_client_event begin data:{:?}!", data);

        let _ev = match deserialize(data) {
            Err(e) => {
                error!("GateClientMsgHandle do_event err:{}", e);
                return;
            }
            Ok(d) => d,
        };

        self.enque_event(ClientEvent {
            proxy: Arc::downgrade(&_proxy.clone()),
            ev: _ev,
        });

        trace!("do_client_event end!");
    }

    pub async fn poll(&mut self) {
        loop {
            let opt_ev_data: Option<Box<ClientEvent>>;
            {
                opt_ev_data = self.queue.deque();
            }
            let mut_ev_data = match opt_ev_data {
                None => break,
                Some(ev_data) => ev_data,
            };
            trace!("GateClientMsgHandle poll begin!");
            let proxy = mut_ev_data.proxy.clone();
            match mut_ev_data.ev {
                GateClientService::Login(ev) => {
                    GateClientMsgHandle::do_client_request_hub_login(proxy, ev).await
                }
                GateClientService::Reconnect(ev) => {
                    GateClientMsgHandle::do_client_request_hub_reconnect(proxy, ev).await
                }
                GateClientService::RequestHubService(ev) => {
                    GateClientMsgHandle::do_client_request_hub_service(proxy, ev).await
                }
                GateClientService::CallRpc(ev) => {
                    GateClientMsgHandle::do_call_hub_rpc(proxy, ev).await
                }
                GateClientService::CallRsp(ev) => {
                    GateClientMsgHandle::do_call_hub_rsp(proxy, ev).await
                }
                GateClientService::CallErr(ev) => {
                    GateClientMsgHandle::do_call_hub_err(proxy, ev).await
                }
                GateClientService::CallNtf(ev) => {
                    GateClientMsgHandle::do_call_hub_ntf(proxy, ev).await
                }
                GateClientService::Heartbeats(ev) => {
                    GateClientMsgHandle::do_call_gate_heartbeats(
                        proxy,
                        self.offset_time.clone(),
                        ev,
                    )
                    .await
                }
                GateClientService::Handshake(_ev) => {
                    debug!(
                        "Client version handshake received; version negotiation not yet implemented."
                    );
                }
            }
        }
    }

    pub async fn do_client_request_hub_login(
        _proxy: Weak<Mutex<ClientProxy>>,
        ev: ClientRequestHubLogin,
    ) {
        trace!("do_client_event client_request_hub_login begin!");

        if ev.sdk_uuid.is_none() {
            warn!("do_client_request_hub_login wrong argvs ev.sdk_uuid.is_none");
            return;
        }

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr: Arc<Mutex<ConnManager>>;
            let _conn_id: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr = _cm_tmp;
                _conn_id = _p.get_conn_id().clone();
            }

            // ⚠ gate 依赖的是 rand 0.8（Cargo.toml: rand = "0.8.5"）：
            //   0.8 里没有 `rand::rng()`（那是 0.9 才改的名），全局 RNG 用 `thread_rng()`。
            let mut rng = rand::rng();
            let mut choices = ["login0", "login1", "login2"];
            if let Some(&mut chosen) = choices.choose_mut(&mut rng) {
                let _hub_proxy = entry_hub_service(_conn_mgr.clone(), chosen.to_string()).await;
                if let Some(_hub) = _hub_proxy {
                    let mut _conn_mgr_handle = _conn_mgr.as_ref().lock().await;
                    trace!("do_client_event client_request_hub_login _conn_mgr_handle lock!");
                    let _gate_name = _conn_mgr_handle.get_gate_name();
                    let _gate_host = _conn_mgr_handle.get_gate_host();

                    if !request_login(
                        _hub.clone(),
                        _gate_name,
                        _gate_host,
                        _conn_id,
                        ev.sdk_uuid.unwrap(),
                        ev.argvs.unwrap(),
                    )
                    .await
                    {
                        // ⚠ 不能在持 hub 锁时调 close_hub_proxy（它会再锁同一个 HubProxy 去 close）
                        let _hub_name = {
                            let _hub_handle = _hub.as_ref().lock().await;
                            _hub_handle.get_hub_name()
                        };
                        _conn_mgr_handle.close_hub_proxy(&_hub_name).await;
                    }
                }
            }
        } else {
            error!("do_client_request_hub_login ClientProxy is destory!");
        }
    }

    pub async fn do_client_request_hub_reconnect(
        _proxy: Weak<Mutex<ClientProxy>>,
        ev: ClientRequestHubReconnect,
    ) {
        trace!("do_client_event client_request_hub_reconnect begin!");

        if ev.account_id.is_none() {
            warn!("do_client_request_hub_reconnect wrong argvs ev.account_id.is_none");
            return;
        }

        if ev.argvs.is_none() {
            warn!("do_client_request_hub_reconnect wrong argvs ev.token.is_none");
            return;
        }

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr: Arc<Mutex<ConnManager>>;
            let _conn_id: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr = _cm_tmp;
                _conn_id = _p.get_conn_id().clone();
            }

            let mut rng = rand::rng();
            let mut choices = ["login0", "login1", "login2"];
            if let Some(&mut chosen) = choices.choose_mut(&mut rng) {
                let _hub_proxy = entry_hub_service(_conn_mgr.clone(), chosen.to_string()).await;
                if let Some(_hub) = _hub_proxy {
                    let mut _conn_mgr_handle = _conn_mgr.as_ref().lock().await;
                    let _gate_name = _conn_mgr_handle.get_gate_name();
                    let _gate_host = _conn_mgr_handle.get_gate_host();

                    if !request_reconnect(
                        _hub.clone(),
                        _gate_name,
                        _gate_host,
                        _conn_id,
                        ev.account_id.unwrap(),
                        ev.argvs.unwrap(),
                    )
                    .await
                    {
                        // 同上：先取名字、放 hub 锁，再 close
                        let _hub_name = {
                            let _hub_handle = _hub.as_ref().lock().await;
                            _hub_handle.get_hub_name()
                        };
                        _conn_mgr_handle.close_hub_proxy(&_hub_name).await;
                    }
                }
            }
        } else {
            error!("do_client_request_hub_reconnect ClientProxy is destory!");
        }
    }

    pub async fn do_client_request_hub_service(
        _proxy: Weak<Mutex<ClientProxy>>,
        ev: ClientRequestHubService,
    ) {
        trace!("do_client_event client_request_hub_service begin!");

        if ev.service_name.is_none() {
            warn!("do_client_request_hub_service wrong argvs ev.service_name.is_none");
            return;
        }

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr: Arc<Mutex<ConnManager>>;
            let _conn_id: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr = _cm_tmp;
                _conn_id = _p.get_conn_id().clone();
            }

            let _hub_proxy =
                entry_hub_service(_conn_mgr.clone(), ev.service_name.clone().unwrap()).await;
            if let Some(_hub) = _hub_proxy {
                let mut _conn_mgr_handle = _conn_mgr.as_ref().lock().await;
                let _gate_name = _conn_mgr_handle.get_gate_name();
                let _gate_host = _conn_mgr_handle.get_gate_host();

                // ⚠ 同上：发送在 hub 锁内，close 必须等锁放下（close_hub_proxy 会再锁一次）
                let (_hub_name, send_ok) = {
                    let mut _hub_handle = _hub.as_ref().lock().await;
                    let ok = _hub_handle
                        .send_hub_msg(HubService::ClientRequestService(ClientRequestService::new(
                            ev.service_name.unwrap(),
                            _gate_name,
                            _gate_host,
                            _conn_id,
                            ev.argvs.unwrap(),
                        )))
                        .await;
                    (_hub_handle.get_hub_name(), ok)
                };
                if !send_ok {
                    _conn_mgr_handle.close_hub_proxy(&_hub_name).await;
                }
            }
        } else {
            error!("do_client_request_hub_service ClientProxy is destory!");
        }
    }

    pub async fn do_call_hub_rpc(_proxy: Weak<Mutex<ClientProxy>>, ev: ClientCallHubRpc) {
        trace!("do_client_event call_hub_rpc begin!");

        if ev.message.is_none() {
            warn!("do_call_hub_rpc wrong argvs ev.message.is_none");
            return;
        }

        if ev.entity_id.is_none() {
            warn!("do_call_hub_rpc wrong argvs ev.entity_id.is_none");
            return;
        }

        if ev.msg_cb_id.is_none() {
            warn!("do_call_hub_rpc wrong argvs ev.msg_cb_id.is_none");
            return;
        }

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            let _conn_id: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
                _conn_id = _p.get_conn_id().clone();
            }

            let event = ev.message.unwrap();
            let entity_id = ev.entity_id.unwrap();
            let _msg = HubService::ClientCallRpc(ClientCallRpc::new(
                _conn_id.clone(),
                entity_id.clone(),
                ev.msg_cb_id.unwrap(),
                event,
            ));
            {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                let Some(_entity) = _conn_mgr.get_entity_mut(&entity_id) else {
                    warn!(
                        "do_call_hub_rpc drop: entity not found entity:{} conn:{}",
                        entity_id, _conn_id
                    );
                    return;
                };
                if !_entity.is_main_conn(&_conn_id) {
                    warn!(
                        "do_call_hub_rpc reject: conn:{} is not main conn of entity:{}",
                        _conn_id, entity_id
                    );
                    return;
                }
                if _entity.is_migrate() {
                    _entity.cache_migrate_msg(_msg);
                    return;
                }
            }

            let mut delete_hub_name: Option<String> = None;
            {
                let _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                if let Some(_entity) = _conn_mgr.get_entity(&entity_id) {
                    if !_entity.is_main_conn(&_conn_id) {
                        warn!(
                            "do_call_hub_rpc reject: conn:{} is not main conn of entity:{}",
                            _conn_id, entity_id
                        );
                        return;
                    }
                    let hub_name = _entity.get_hub_name();
                    if let Some(_hub_arc) = _conn_mgr.get_hub_proxy(hub_name) {
                        let mut _hub = _hub_arc.as_ref().lock().await;
                        if !_hub.send_hub_msg(_msg).await {
                            delete_hub_name = Some(hub_name.clone());
                        }
                    }
                }
            }
            if let Some(name) = delete_hub_name {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                _conn_mgr.close_hub_proxy(&name).await;
            }
        } else {
            error!("do_call_hub_rpc ClientProxy is destory!");
        }
    }

    pub async fn do_call_hub_rsp(_proxy: Weak<Mutex<ClientProxy>>, ev: ClientCallHubRsp) {
        trace!("do_client_event call_hub_rsp begin!");

        if ev.rsp.is_none() {
            warn!("do_call_hub_rsp wrong argvs ev.rsp.is_none");
            return;
        }

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            let _conn_id: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
                _conn_id = _p.get_conn_id().clone();
            }

            if let Some(event) = ev.rsp {
                if event.entity_id.is_none() {
                    warn!("do_call_hub_rsp wrong argvs event.entity_id.is_none");
                    return;
                }

                if event.msg_cb_id.is_none() {
                    warn!("do_call_hub_rsp wrong argvs event.msg_cb_id.is_none");
                    return;
                }

                if event.argvs.is_none() {
                    warn!("do_call_hub_rsp wrong argvs event.argvs.is_none");
                    return;
                }

                let event_tmp_main = event.clone();
                let entity_id = event.entity_id.unwrap();
                let _msg = HubService::ClientCallRsp(ClientCallRsp::new(event_tmp_main));
                {
                    let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                    let Some(_entity) = _conn_mgr.get_entity_mut(&entity_id) else {
                        warn!(
                            "do_call_hub_rsp drop: entity not found entity:{} conn:{}",
                            entity_id, _conn_id
                        );
                        return;
                    };
                    if !_entity.is_main_conn(&_conn_id) {
                        warn!(
                            "do_call_hub_rsp reject: conn:{} is not main conn of entity:{}",
                            _conn_id, entity_id
                        );
                        return;
                    }
                    if _entity.is_migrate() {
                        _entity.cache_migrate_msg(_msg);
                        return;
                    }
                }

                let mut delete_hub_name: Option<String> = None;
                {
                    let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                    if let Some(_entity) = _conn_mgr.get_entity(&entity_id) {
                        if !_entity.is_main_conn(&_conn_id) {
                            warn!(
                                "do_call_hub_rsp reject: conn:{} is not main conn of entity:{}",
                                _conn_id, entity_id
                            );
                            return;
                        }
                        let hub_name = _entity.get_hub_name();
                        if let Some(_hub_arc) = _conn_mgr.get_hub_proxy(hub_name) {
                            let mut _hub = _hub_arc.as_ref().lock().await;
                            if !_hub.send_hub_msg(_msg).await {
                                delete_hub_name = Some(hub_name.clone());
                            }
                        }
                    }
                }
                if let Some(name) = delete_hub_name {
                    let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                    _conn_mgr.close_hub_proxy(&name).await;
                }
            }
        } else {
            error!("do_call_hub_rsp ClientProxy is destory!");
        }
    }

    pub async fn do_call_hub_err(_proxy: Weak<Mutex<ClientProxy>>, ev: ClientCallHubErr) {
        trace!("do_client_event call_hub_err begin!");

        if ev.err.is_none() {
            warn!("do_call_hub_err wrong argvs ev.err.is_none");
            return;
        }

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            let _conn_id: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
                _conn_id = _p.get_conn_id().clone();
            }

            if let Some(event) = ev.err {
                if event.entity_id.is_none() {
                    warn!("do_call_hub_err wrong argvs event.entity_id.is_none");
                    return;
                }

                if event.msg_cb_id.is_none() {
                    warn!("do_call_hub_err wrong argvs event.msg_cb_id.is_none");
                    return;
                }

                if event.argvs.is_none() {
                    warn!("do_call_hub_err wrong argvs event.argvs.is_none");
                    return;
                }

                let event_tmp_main = event.clone();
                let entity_id = event.entity_id.unwrap();
                let _msg = HubService::ClientCallErr(ClientCallErr::new(event_tmp_main));
                {
                    let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                    let Some(_entity) = _conn_mgr.get_entity_mut(&entity_id) else {
                        warn!(
                            "do_call_hub_err drop: entity not found entity:{} conn:{}",
                            entity_id, _conn_id
                        );
                        return;
                    };
                    if !_entity.is_main_conn(&_conn_id) {
                        warn!(
                            "do_call_hub_err reject: conn:{} is not main conn of entity:{}",
                            _conn_id, entity_id
                        );
                        return;
                    }
                    if _entity.is_migrate() {
                        _entity.cache_migrate_msg(_msg);
                        return;
                    }
                }

                let mut delete_hub_name: Option<String> = None;
                {
                    let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                    if let Some(_entity) = _conn_mgr.get_entity(&entity_id) {
                        if !_entity.is_main_conn(&_conn_id) {
                            warn!(
                                "do_call_hub_err reject: conn:{} is not main conn of entity:{}",
                                _conn_id, entity_id
                            );
                            return;
                        }
                        let hub_name = _entity.get_hub_name();
                        if let Some(_hub_arc) = _conn_mgr.get_hub_proxy(hub_name) {
                            let mut _hub = _hub_arc.as_ref().lock().await;
                            if !_hub.send_hub_msg(_msg).await {
                                delete_hub_name = Some(hub_name.clone());
                            }
                        }
                    }
                }
                if let Some(name) = delete_hub_name {
                    let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                    _conn_mgr.close_hub_proxy(&name).await;
                }
            }
        } else {
            error!("do_call_hub_err ClientProxy is destory!");
        }
    }

    pub async fn do_call_hub_ntf(_proxy: Weak<Mutex<ClientProxy>>, ev: ClientCallHubNtf) {
        trace!("do_client_event call_hub_ntf begin!");

        if ev.entity_id.is_none() {
            warn!("do_call_hub_ntf wrong argvs ev.entity_id.is_none");
            return;
        }

        if ev.message.is_none() {
            warn!("do_call_hub_ntf wrong argvs ev.message.is_none");
            return;
        }

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            let conn_id: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
                conn_id = _p.get_conn_id().clone();
            }

            let event = ev.message.unwrap();
            let entity_id = ev.entity_id.unwrap();
            let _msg = HubService::ClientCallNtf(ClientCallNtf::new(entity_id.clone(), event));
            {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                let Some(_entity) = _conn_mgr.get_entity_mut(&entity_id) else {
                    warn!(
                        "do_call_hub_ntf drop: entity not found entity:{} conn:{}",
                        entity_id, conn_id
                    );
                    return;
                };
                if !_entity.is_main_conn(&conn_id) {
                    warn!(
                        "do_call_hub_ntf reject: conn:{} is not main conn of entity:{}",
                        conn_id, entity_id
                    );
                    return;
                }
                if _entity.is_migrate() {
                    _entity.cache_migrate_msg(_msg);
                    return;
                }
            }

            let mut delete_hub_name: Option<String> = None;
            {
                let _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                if let Some(_entity) = _conn_mgr.get_entity(&entity_id) {
                    if !_entity.is_main_conn(&conn_id) {
                        warn!(
                            "do_call_hub_ntf reject: conn:{} is not main conn of entity:{}",
                            conn_id, entity_id
                        );
                        return;
                    }

                    let hub_name = _entity.get_hub_name();
                    if let Some(_hub_arc) = _conn_mgr.get_hub_proxy(hub_name) {
                        let mut _hub = _hub_arc.as_ref().lock().await;
                        if !_hub.send_hub_msg(_msg).await {
                            delete_hub_name = Some(hub_name.clone());
                        }
                    } else {
                        // 以前这里是静默丢弃：hub proxy 没了就什么都不发，
                        // 客户端看起来正常，场景却 10 秒收不到上行把人踢了。必须留下痕迹。
                        error!(
                            "do_call_hub_ntf drop: hub proxy not found hub:{} entity:{} conn:{}",
                            hub_name, entity_id, conn_id
                        );
                    }
                } else {
                    // 同上：gate 里没有这个实体的登记时，旧代码直接什么也不做。
                    warn!(
                        "do_call_hub_ntf drop: entity not found entity:{} conn:{}",
                        entity_id, conn_id
                    );
                }
            }
            if let Some(name) = delete_hub_name {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                _conn_mgr.close_hub_proxy(&name).await;
            }
        } else {
            error!("do_call_hub_ntf ClientProxy is destory!");
        }
    }

    pub async fn do_call_gate_heartbeats(
        _proxy: Weak<Mutex<ClientProxy>>,
        offset_time: Arc<Mutex<OffsetTime>>,
        _: ClientCallGateHeartbeats,
    ) {
        trace!("do_client_event call_gate_heartbeats begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            // ⚠ 锁序（`conn_mgr ↔ client` 的那一半）：
            //   发送失败后要去 `conn_mgr` 删连接，**必须先放下 client 锁**。
            //   反过来（持 client 等 conn_mgr）会和心跳巡检 / 断线回调（两者都是
            //   conn_mgr → client）成为 ABBA，gate 主循环永久卡死。
            //   做法：先锁一下只把 conn_mgr 的 Arc 取出来（立刻放锁）→ 持 client 发心跳
            //   → 出作用域放下 client → 最后才 `await` conn_mgr。
            let _conn_mgr_arc = {
                let mut _p = _proxy_handle.as_ref().lock().await;
                _p.get_conn_mgr()
            };
            let Some(_conn_mgr_arc) = _conn_mgr_arc else {
                error!("conn_mgr 已释放（gate 正在退出），丢弃心跳事件");
                return;
            };

            let offline_conn_id: Option<String> = {
                let mut _client = _proxy_handle.as_ref().lock().await;
                let _offset_time = offset_time.as_ref().lock().await;
                let _utc_unix_time = _offset_time.utc_unix_time_with_offset();
                _client.set_timetmp(_utc_unix_time);
                if _client
                    .send_client_msg(ClientService::Heartbeats(GateCallHeartbeats::new(
                        _utc_unix_time,
                    )))
                    .await
                {
                    None
                } else {
                    Some(_client.get_conn_id().clone())
                }
            };

            if let Some(conn_id) = offline_conn_id {
                let mut _conn_mgr_tmp = _conn_mgr_arc.as_ref().lock().await;
                _conn_mgr_tmp.close_client(&conn_id).await;

                info!("do_call_gate_heartbeats close_client conn:{}", conn_id);
            }
        } else {
            error!("do_call_gate_heartbeats ClientProxy is destory!");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserialize_accepts_normal_login_payload() {
        // GateClientService field 1 (Login) -> ClientRequestHubLogin
        //   field 1 sdk_uuid = "abc"
        //   field 2 argvs = [1, 2]
        let buf: Vec<u8> = vec![0x1C, 0x18, 3, b'a', b'b', b'c', 0x18, 2, 1, 2, 0x00, 0x00];
        let ev = deserialize(buf).expect("正常包必须能解析");
        match ev {
            GateClientService::Login(login) => {
                assert_eq!(login.sdk_uuid.as_deref(), Some("abc"));
                assert_eq!(login.argvs.as_deref(), Some(&[1u8, 2u8][..]));
            }
            _ => panic!("应当解析为 Login"),
        }
    }

    #[test]
    fn deserialize_rejects_huge_sdk_uuid_length_without_oom() {
        // GateClientService field 1 (Login) -> ClientRequestHubLogin field 1 (string)
        // 长度 varint 写成 0xFFFFFFFF（5 字节），后面没有数据。
        let buf: Vec<u8> = vec![0x1C, 0x18, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F];
        let err = deserialize(buf).expect_err("超大字符串长度必须被拒绝");
        let _ = err;
    }

    #[test]
    fn deserialize_rejects_huge_unknown_list_count_without_oom() {
        // GateClientService field 1 (Login) -> ClientRequestHubLogin 未知 field 9（list）
        // list 头类型 I32（0x05），count varint = 0xFFFFFFFF -> 生成代码的 skip 也必须被拦住。
        let buf: Vec<u8> = vec![0x1C, 0x99, 0xF5, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F];
        let err = deserialize(buf).expect_err("超大集合计数必须被拒绝");
        let _ = err;
    }
}
