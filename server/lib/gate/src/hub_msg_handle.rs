use std::sync::{Arc, Weak};

use tokio::sync::Mutex;
use tracing::{trace, info, warn, error};

use thrift::protocol::{TCompactInputProtocol, TCompactOutputProtocol, TSerializable};
use thrift::transport::TBufferChannel;

use redis_service::redis_service::create_lock_key;

use proto::common::{RegServer, RegServerCallback};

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
    HubCallTransferEntityComplete,
    HubCallWaitMigrateEntity,
    HubCallMigrateEntityComplete,
};

use proto::client::{
    ClientService,
    CreateRemoteEntity,
    DeleteRemoteEntity,
    RefreshEntity,
    KickOff,
    CallRpc,
    CallRsp,
    CallErr,
    CallNtf,
    CallGlobal
};

use proto::hub::{
    ClientDisconnnect,
    HubService,
    TransferMsgEnd,
    TransferEntityControl
};

use queue::Queue;

use crate::client_proxy_manager::ClientProxy;
use crate::entity_manager::{Entity, should_clear_main};
use crate::conn_manager::ConnManager;
use crate::hub_proxy_manager::HubProxy;

struct HubEvent {
    proxy: Weak<Mutex<HubProxy>>,
    ev: GateHubService
}

pub struct GateHubMsgHandle {
    queue: Queue<Box<HubEvent>>
}

fn deserialize(data: Vec<u8>) -> Result<GateHubService, Box<dyn std::error::Error>> {
    trace!("deserialize begin!");
    let mut t = TBufferChannel::with_capacity(data.len(), 0);
    let _ = t.set_readable_bytes(&data);
    let mut i_prot = TCompactInputProtocol::new(t);
    let ev_data = GateHubService::read_from_in_protocol(&mut i_prot)?;
    Ok(ev_data)
}

/// 取实体主连接快照（锁只在快照期间持有，返回的是克隆字符串）。
///
/// 不要在这里返回 `Entity` 的克隆：调用方随后修改 `main_conn_id` 只会改到副本，
/// 真表里的实体纹丝不动（P2-1）。需要改状态时用 `clear_entity_main_conn`。
async fn get_entity_main_conn(_conn_mgr_arc: Arc<Mutex<ConnManager>>, entity_id: &String) -> Option<String> {
    let _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
    _conn_mgr.get_entity(entity_id).and_then(|e| e.get_main_conn_id())
}

async fn entity_exists(_conn_mgr_arc: Arc<Mutex<ConnManager>>, entity_id: &String) -> bool {
    let _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
    _conn_mgr.get_entity(entity_id).is_some()
}

/// 仅当实体当前主连接仍是 `conn_id` 时解绑（CAS，避免抹掉刚绑上的新连接）。
async fn clear_entity_main_conn(
    _conn_mgr_arc: Arc<Mutex<ConnManager>>,
    entity_id: &String,
    conn_id: &String,
) -> bool {
    let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
    let Some(_entity) = _conn_mgr.get_entity_mut(entity_id) else {
        return false;
    };
    if _entity.get_main_conn_id().as_deref() == Some(conn_id.as_str()) {
        _entity.set_main_conn_id(None);
        true
    } else {
        false
    }
}

impl GateHubMsgHandle {
    pub fn new() -> Arc<Mutex<GateHubMsgHandle>> {
        Arc::new(Mutex::new(GateHubMsgHandle {
            queue: Queue::new(), 
        }))
    }

    fn enque_event(&mut self, ev: HubEvent) {
        let _ = self.queue.enque(Box::new(ev));
    }

    pub async fn on_event(&mut self, _proxy: Arc<Mutex<HubProxy>>, data: Vec<u8>) {
        trace!("do_hub_event begin!");

        let _ev: GateHubService;
        {
            _ev = match deserialize(data) {
                Err(e) => {
                    error!("GateHubMsgHandle do_event err:{}", e);
                    return;
                }
                Ok(d) => d
            };
        }

        self.enque_event(HubEvent {
            proxy: Arc::downgrade(&_proxy.clone()),
            ev: _ev
        });

        trace!("do_hub_event end!");
    }

    pub async fn poll(&mut self) {
        loop {
            let mut_ev_data: Box<HubEvent>;
            {
                let opt_ev_data = self.queue.deque();
                mut_ev_data = match opt_ev_data {
                    None => break,
                    Some(ev_data) => ev_data
                };
            }
            trace!("GateHubMsgHandle poll begin!");
            let proxy = mut_ev_data.proxy.clone();
            match mut_ev_data.ev {
                GateHubService::RegServer(ev) => GateHubMsgHandle::do_reg_hub(proxy, ev).await,
                GateHubService::RegServerCallback(ev) => GateHubMsgHandle::do_reg_server_callback(proxy, ev).await,
                GateHubService::CreateRemoteEntity(ev) => GateHubMsgHandle::do_create_remote_entity(proxy, ev).await,
                GateHubService::DeleteRemoteEntity(ev) => GateHubMsgHandle::do_delete_remote_entity(proxy, ev).await,
                GateHubService::ClientRemoveRemoteEntity(ev) => GateHubMsgHandle::do_client_remove_remote_entity(proxy, ev).await,
                GateHubService::RefreshEntity(ev) => GateHubMsgHandle::do_refresh_entity(proxy, ev).await,
                GateHubService::CallRpc(ev) => GateHubMsgHandle::do_call_client_rpc(proxy, ev).await,
                GateHubService::CallRsp(ev) => GateHubMsgHandle::do_call_client_rsp(proxy, ev).await,
                GateHubService::CallErr(ev) => GateHubMsgHandle::do_call_client_err(proxy, ev).await,
                GateHubService::CallNtf(ev) => GateHubMsgHandle::do_call_client_ntf(proxy, ev).await,
                GateHubService::CallGlobal(ev) => GateHubMsgHandle::do_call_client_global(proxy, ev).await,
                GateHubService::KickOff(ev) => GateHubMsgHandle::do_kick_off_client(proxy, ev).await,
                GateHubService::KickOffComplete(ev) => GateHubMsgHandle::do_kick_off_client_complete(proxy, ev).await,
                GateHubService::Transfer(ev) => GateHubMsgHandle::do_transfer_client(proxy, ev).await,
                GateHubService::TransferComplete(ev) => GateHubMsgHandle::do_transfer_entity_complete(proxy, ev).await,
                GateHubService::WaitMigrateEntity(ev) => GateHubMsgHandle::do_wait_migrate_entity(proxy, ev).await,
                GateHubService::MigrateEntityComplete(ev) => GateHubMsgHandle::do_migrate_entity_complete(proxy, ev).await,
            }
        }
    }

    pub async fn do_reg_hub(_proxy: Weak<Mutex<HubProxy>>, ev: RegServer) {
        trace!("do_hub_event reg_hub begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let name = ev.name.unwrap();
            HubProxy::set_hub_info(_proxy_handle.clone(), name).await;

            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _hub = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _hub.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }

            let gate_name: String;
            {
                let _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                gate_name = _conn_mgr.get_gate_name();
            }

            let cb_msg = RegServerCallback::new(gate_name);
            let msg = HubService::RegServerCallback(cb_msg);
            {
                let mut _hub = _proxy_handle.as_ref().lock().await;
                _hub.send_hub_msg(msg).await;
            }
        }
        else {
            error!("do_reg_hub HubProxy is destory!");
        }

        trace!("do_hub_event reg_hub end!");
    }

    pub async fn do_reg_server_callback(_proxy: Weak<Mutex<HubProxy>>, ev: RegServerCallback) {
        trace!("do_hub_event do_reg_server_callback begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let name = ev.name.unwrap();

            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _hub = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _hub.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }

            let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
            let lock_key = create_lock_key(name, _conn_mgr.get_gate_name());
            if let Some(value) = _conn_mgr.remove_lock(lock_key.clone()) {
                let _service = _conn_mgr.get_redis_service();
                let mut _s = _service.as_ref().lock().await;
                let _ = _s.release_lock(lock_key, value, None).await;
            }
        }
        else {
            error!("do_reg_hub HubProxy is destory!");
        }

        trace!("do_hub_event do_reg_server_callback end!");
    }

    pub async fn do_create_remote_entity(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallClientCreateRemoteEntity) {
        trace!("do_hub_event create_remote_entity begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _proxy_clone = _proxy_handle.clone();

            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            let _source_hub_name: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
                _source_hub_name = _p.get_hub_name();
            }

            let is_migrate = ev.is_migrate.unwrap();
            let entity_id = ev.entity_id.unwrap();
            let entity_type = ev.entity_type.unwrap();
            let argvs = ev.argvs.unwrap();

            let mut main_send_ret = false;
            if let Some(main_conn_id) = ev.main_conn_id.clone() {
                if !main_conn_id.is_empty() {
                    let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                    if let Some(_client_arc) = _conn_mgr.get_client_proxy(&main_conn_id.clone()) {
                        let mut _client = _client_arc.as_ref().lock().await;
                        if _client.send_client_msg(
                            ClientService::CreateRemoteEntity(
                                CreateRemoteEntity::new(entity_id.clone(), entity_type.clone(), true, argvs.clone()))).await 
                        {
                            main_send_ret = true;
                            _client.entities.insert(entity_id.clone());
                        }
                    }
                }
            }
            if main_send_ret {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                let _entity = match _conn_mgr.get_entity_mut(&entity_id) {
                    None => {
                        let e = Entity::new(is_migrate.clone(), entity_id.clone(), _source_hub_name.clone());
                        _conn_mgr.update_entity(e);
                        _conn_mgr.get_entity_mut(&entity_id.clone()).unwrap()
                    }
                    Some(e) => e
                };
                if let Some(main_conn_id) = ev.main_conn_id.clone() {
                    _entity.set_main_conn_id(Some(main_conn_id.clone()));
                    if let Some(_client_arc) = _conn_mgr.get_client_proxy(&main_conn_id.clone()) {
                        let mut _client = _client_arc.as_ref().lock().await;
                        _client.hub_proxies.insert(_source_hub_name.clone(), Arc::downgrade(&_proxy_clone));
                    }
                }
            }
            else {
                if let Some(main_conn_id) = ev.main_conn_id.clone() {
                    if !main_conn_id.is_empty() {
                        let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                        // ⚠ 这是**真丢包**，而且场景侧完全看不到（hub 的 send_gate_msg 只代表"入队"）：
                        //   gate 的 conn 表里没有这条 conn（登录侧转发了一个已过期的 conn_id，
                        //   或客户端已换连接）。以前这里只有一行不带 entity 的 INFO，
                        //   2026-12-14 "进不去游戏" 就是靠把三段日志拼起来才定位到的。
                        //   现在带全 entity / conn / hub，并且升 WARN —— 出现即代表有下行被丢。
                        warn!("do_create_remote_entity main_conn_id close_client! conn:{} entity:{} hub:{}",
                              main_conn_id, entity_id, _source_hub_name);
                        _conn_mgr.close_client(&main_conn_id).await;
                    }
                }
            }

            if let Some(conn_dis) = ev.conn_id {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                for id in conn_dis.iter() {
                    let mut send_ret = false;
                    {
                        if let Some(_client_arc) = _conn_mgr.get_client_proxy(id) {
                            let mut _client = _client_arc.as_ref().lock().await;
                            if _client.send_client_msg(ClientService::CreateRemoteEntity(CreateRemoteEntity::new(entity_id.clone(), entity_type.clone(), false, argvs.clone()))).await {
                                send_ret = true;
                                _client.entities.insert(entity_id.clone());
                            }
                        }
                    }
                    if send_ret {
                        let _entity = match _conn_mgr.get_entity_mut(&entity_id) {
                            None => {
                                let e = Entity::new(is_migrate.clone(), entity_id.clone(), _source_hub_name.clone());
                                _conn_mgr.update_entity(e);
                                _conn_mgr.get_entity_mut(&entity_id.clone()).unwrap()
                            }
                            Some(e) => e
                        };
                        _entity.add_conn_id(id.to_string());
                        if let Some(_client_arc) = _conn_mgr.get_client_proxy(id) {
                            let mut _client = _client_arc.as_ref().lock().await;
                            _client.hub_proxies.insert(_source_hub_name.clone(), Arc::downgrade(&_proxy_clone));
                        }
                    }
                    else {
                        warn!("do_create_remote_entity conn_dis close_client! conn:{} entity:{} hub:{}",
                              id, entity_id, _source_hub_name);
                        _conn_mgr.close_client(id).await;
                    }
                }
            }
        }
        else {
            error!("do_create_remote_entity HubProxy is destory!");
        }

        trace!("do_hub_event create_remote_entity end!");
    }

    pub async fn do_delete_remote_entity(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallClientDeleteRemoteEntity) {
        trace!("do_hub_event delete_remote_entity begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }
            let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;

            let entity_id = ev.entity_id.unwrap();
            if let Some(_entity) = _conn_mgr.delete_entity(&entity_id) {
                if let Some(main_conn_id) = _entity.get_main_conn_id() {
                    let mut main_send_ret = false;
                    {
                        if let Some(_client_arc) = _conn_mgr.get_client_proxy(&main_conn_id) {
                            let mut _client = _client_arc.as_ref().lock().await;
                            if _client.send_client_msg(ClientService::DeleteRemoteEntity(DeleteRemoteEntity::new(entity_id.clone()))).await {
                                main_send_ret = true;
                            }
                            _client.entities.remove(&entity_id);
                        }
                    }
                    if !main_send_ret {
                        _conn_mgr.close_client(&main_conn_id).await;
                        
                        info!("do_delete_remote_entity main_conn_id close_client!");
                    }
                }
                for id in _entity.get_conn_ids().iter() {
                    let mut send_ret = false;
                    {
                        if let Some(_client_arc) = _conn_mgr.get_client_proxy(id) {
                            let mut _client = _client_arc.as_ref().lock().await;
                            if _client.send_client_msg(ClientService::DeleteRemoteEntity(DeleteRemoteEntity::new(entity_id.clone()))).await {
                                send_ret = true;
                            }
                            _client.entities.remove(&entity_id);
                        }
                    }
                    if !send_ret {
                        _conn_mgr.close_client(id).await;
                        
                        info!("do_delete_remote_entity get_conn_ids close_client!");
                    }
                }
            }
        }
        else {
            error!("do_delete_remote_entity HubProxy is destory!");
        }

        trace!("do_hub_event delete_remote_entity end!");
    }

    pub async fn do_client_remove_remote_entity(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallClientRemoveRemoteEntity) {
        trace!("do_hub_event delete_remote_entity begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }
            let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;

            let entity_id = ev.entity_id.unwrap();
            let conn_id = ev.conn_id.unwrap();
            let mut send_ret = false;
            {
                if let Some(_client_arc) = _conn_mgr.get_client_proxy(&conn_id) {
                    let mut _client = _client_arc.as_ref().lock().await;
                    if _client.send_client_msg(ClientService::DeleteRemoteEntity(DeleteRemoteEntity::new(entity_id.clone()))).await {
                        send_ret = true;
                    }
                    _client.entities.remove(&entity_id);
                }
            }
            if !send_ret {
                _conn_mgr.close_client(&conn_id).await;
                info!("do_client_remove_remote_entity get_conn_ids close_client!");
            }
                
            if let Some(_entity) = _conn_mgr.get_entity_mut(&entity_id) {
                _entity.delete_conn_id(&conn_id);
            }
        }
    }

    pub async fn do_refresh_entity(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallClientRefreshEntity) {
        trace!("do_hub_event do_refresh_entity begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _proxy_clone = _proxy_handle.clone();

            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            let _source_hub_name: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
                _source_hub_name = _p.get_hub_name();
            }
            
            let is_migrate = ev.is_migrate.unwrap();
            let is_main = ev.is_main.unwrap();
            let conn_id = ev.conn_id.unwrap();
            let entity_id = ev.entity_id.unwrap();
            let entity_type = ev.entity_type.unwrap();
            let argvs = ev.argvs.unwrap();

            let mut send_ret = false;
            {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                if let Some(_client_arc) = _conn_mgr.get_client_proxy(&conn_id.clone()) {
                    let mut _client = _client_arc.as_ref().lock().await;
                    if _client.send_client_msg(ClientService::RefreshEntity(RefreshEntity::new(entity_id.clone(), entity_type.clone(), is_main.clone(), argvs.clone()))).await {
                        send_ret = true;
                        _client.entities.insert(entity_id.clone());
                    }
                }
            }
            if send_ret {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                let _entity = match _conn_mgr.get_entity_mut(&entity_id) {
                    None => {
                        let e = Entity::new(is_migrate, entity_id.clone(), _source_hub_name.clone());
                        _conn_mgr.update_entity(e);
                        _conn_mgr.get_entity_mut(&entity_id.clone()).unwrap()
                    }
                    Some(e) => e
                };
                if is_main {
                    _entity.set_main_conn_id(Some(conn_id.clone()));
                    if let Some(_client_arc) = _conn_mgr.get_client_proxy(&conn_id.clone()) {
                        let mut _client = _client_arc.as_ref().lock().await;
                        _client.hub_proxies.insert(_source_hub_name.clone(), Arc::downgrade(&_proxy_clone));
                    }
                }
                else {
                    _entity.add_conn_id(conn_id.clone());
                }
            }
            else {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                _conn_mgr.close_client(&conn_id).await;
                        
                info!("do_refresh_entity conn_id close_client!");
            }
        }
        else {
            error!("do_refresh_entity HubProxy is destory!");
        }

        trace!("do_hub_event do_refresh_entity end!");
    }

    pub async fn do_call_client_rpc(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallClientRpc) {
        trace!("do_hub_event call_client_rpc begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            let hub_name: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
                hub_name = _p.get_hub_name();
            }
            
            let event = ev.message.unwrap();
            let entity_id = ev.entity_id.unwrap();
            let msg_cb_id = ev.msg_cb_id.unwrap();
            if let Some(main_conn_id) = get_entity_main_conn(_conn_mgr_arc.clone(), &entity_id).await {
                let mut main_send_ret = false;
                {
                    let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                    if let Some(_client_arc) = _conn_mgr.get_client_proxy(&main_conn_id) {
                        let mut _client = _client_arc.as_ref().lock().await;
                        if _client.send_client_msg(ClientService::CallRpc(CallRpc::new(hub_name, entity_id.clone(), msg_cb_id, event))).await {
                            main_send_ret = true;
                        }
                    }
                }
                if !main_send_ret {
                    // 在真表上 CAS 解绑（不是实体副本），再关闭连接（close_client 也会兜底清绑定）
                    let _ = clear_entity_main_conn(_conn_mgr_arc.clone(), &entity_id, &main_conn_id).await;
                    let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                    _conn_mgr.close_client(&main_conn_id).await;
                    
                    info!("do_call_client_rpc main_conn_id close_client!");
                }
            }
        }
        else {
            error!("do_call_client_rpc HubProxy is destory!");
        }

        trace!("do_hub_event call_client_rpc end!");
    }

    pub async fn do_call_client_rsp(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallClientRsp) {
        trace!("do_hub_event call_client_rpc begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }
            
            let event = ev.rsp.unwrap();
            let conn_id = ev.conn_id.unwrap();
            let entity_id = event.clone().entity_id.unwrap();
            if entity_exists(_conn_mgr_arc.clone(), &entity_id).await {
                let mut send_ret = false;
                {
                    let mut _conn_mgr_tmp = _conn_mgr_arc.as_ref().lock().await;
                    if let Some(_client_arc) = _conn_mgr_tmp.get_client_proxy(&conn_id) {
                        let mut _client = _client_arc.as_ref().lock().await;
                        if _client.send_client_msg(ClientService::CallRsp(CallRsp::new(event.clone()))).await {
                            send_ret = true;
                        }
                    }
                }
                if !send_ret {
                    let _ = clear_entity_main_conn(_conn_mgr_arc.clone(), &entity_id, &conn_id).await;
                    let mut _conn_mgr_tmp = _conn_mgr_arc.as_ref().lock().await;
                    _conn_mgr_tmp.close_client(&conn_id).await;
                        
                    info!("do_call_client_rsp conn_id close_client!");
                }
            }
        }
        else {
            error!("do_call_client_rsp HubProxy is destory!");
        }

        trace!("do_hub_event call_client_rpc end!");
    }

    pub async fn do_call_client_err(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallClientErr) {
        trace!("do_hub_event call_client_rpc begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }
            
            let event = ev.err.unwrap();
            let conn_id = ev.conn_id.unwrap();
            let entity_id = event.clone().entity_id.unwrap();
            if entity_exists(_conn_mgr_arc.clone(), &entity_id).await {
                let mut send_ret = false;
                {
                    let mut _conn_mgr_tmp = _conn_mgr_arc.as_ref().lock().await;
                    if let Some(_client_arc) = _conn_mgr_tmp.get_client_proxy(&conn_id) {
                        let mut _client = _client_arc.as_ref().lock().await;
                        if _client.send_client_msg(ClientService::CallErr(CallErr::new(event.clone()))).await {
                            send_ret = true;
                        }
                    }
                }
                if !send_ret {
                    let _ = clear_entity_main_conn(_conn_mgr_arc.clone(), &entity_id, &conn_id).await;
                    let mut _conn_mgr_tmp = _conn_mgr_arc.as_ref().lock().await;
                    _conn_mgr_tmp.close_client(&conn_id).await;
                        
                    info!("do_call_client_err conn_id close_client!");
                }
            }
        }
        else {
            error!("do_call_client_err HubProxy is destory!");
        }

        trace!("do_hub_event call_client_rpc end!");
    }

    /// 位置通知（20Hz 最高频路径）。
    ///
    /// 这一版把两件事修掉了：
    ///   1) **不再持全局锁做 I/O**：原来在 `ConnManager` 锁里 `await send_client_msg`，
    ///      一个慢连接会把整个 gate 的连接表堵住（别的玩家登录/断开/每帧 poll 全在等）。
    ///   2) **全局锁次数 2+n → 1**：一次锁把"要发给谁 + 连接句柄"都取出来，之后整段发送不碰全局锁。
    ///
    /// 顺带修了一个老 bug：以前发送失败时是对 `Entity` 的**副本**调 `set_main_conn_id(None)`，
    /// 等于什么都没做；这里改成 `get_entity_mut` 在真表上清。
    pub async fn do_call_client_ntf(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallClientNtf) {
        trace!("do_hub_event call_client_ntf begin!");

        let Some(_proxy_handle) = _proxy.upgrade() else {
            error!("do_call_client_ntf HubProxy is destory!");
            return;
        };

        let (_conn_mgr_opt, hub_name): (Option<Arc<Mutex<ConnManager>>>, String) = {
            let mut _p = _proxy_handle.as_ref().lock().await;
            (_p.get_conn_mgr(), _p.get_hub_name())
        };
        let Some(_conn_mgr_arc) = _conn_mgr_opt else {
            error!("conn_mgr 已释放（gate 正在退出），丢弃 ntf 事件");
            return;
        };

        let (Some(entity_id), Some(event)) = (ev.entity_id, ev.message) else {
            return;
        };

        // ---- 一次锁：快照"发给谁" + 取连接句柄（同一把锁内完成，锁外不碰全局表）----
        let (main_conn_id, clients): (Option<String>, Vec<(String, Arc<Mutex<ClientProxy>>)>) = {
            let _conn_mgr = _conn_mgr_arc.as_ref().lock().await;

            if let Some(ref conn_id) = ev.conn_id {
                // 指定连接：只发给它
                let clients = _conn_mgr.get_client_proxy(conn_id)
                    .map(|c| vec![(conn_id.clone(), c.clone())])
                    .unwrap_or_default();
                (None, clients)
            } else {
                let Some(_entity) = _conn_mgr.get_entity(&entity_id) else {
                    return;
                };
                let main_conn_id = _entity.get_main_conn_id();
                let ids = _entity.get_conn_ids().clone();

                let mut clients: Vec<(String, Arc<Mutex<ClientProxy>>)> = Vec::with_capacity(ids.len() + 1);
                if let Some(ref mid) = main_conn_id {
                    if let Some(c) = _conn_mgr.get_client_proxy(mid) {
                        clients.push((mid.clone(), c.clone()));
                    }
                }
                for id in ids.iter() {
                    if main_conn_id.as_ref() == Some(id) {
                        continue;                       // 已经在上面加过，避免重复发
                    }
                    if let Some(c) = _conn_mgr.get_client_proxy(id) {
                        clients.push((id.clone(), c.clone()));
                    }
                }
                (main_conn_id, clients)
            }
        };

        // ---- 发送：同一条通知对 N 个接收者字节完全相同，序列化一次，写 N 次 ----
        // 以前每个接收者都 event.clone() + Thrift 序列化一遍；mob 整表 3.7KB、P=50
        // 就是每 tick 50 次序列化 + 50 份 payload 拷贝。
        let frame = {
            let msg = ClientService::CallNtf(CallNtf::new(
                hub_name.clone(), entity_id.clone(), event));
            let buf = net::vec_transport::new_buf();
            match net::vec_transport::serialize_to_bytes(&buf, |transport| {
                let mut o_prot = TCompactOutputProtocol::new(transport);
                ClientService::write_to_out_protocol(&msg, &mut o_prot).is_ok()
            }) {
                Some(v) => std::sync::Arc::new(v),
                None => {
                    error!("do_call_client_ntf serialize failed entity:{}", entity_id);
                    return;
                }
            }
        };
        let mut failed: Vec<String> = Vec::new();
        for (id, client_arc) in clients.iter() {
            let _ok = {
                let mut _client = client_arc.as_ref().lock().await;
                _client.send_client_bytes(frame.clone()).await
            };
            if !_ok {
                failed.push(id.clone());
            }
        }

        // 主连接"找不到句柄"才算失效。
        // ⚠ 单次发送失败**不**算失效：失败的 proxy 下面就会被删掉，下一轮自然会变成
        //   main_missing；这一轮就解绑，会让"客户端刚好在这一瞬间恢复"变成僵尸会话。
        // ⚠ 定向发送（ev.conn_id 指定某条连接）跟主连接健不健康完全无关，更不能顺手解绑 ——
        //   旧逻辑写的是 `explicit_conn || main_failed || main_missing`，任何一次定向 ntf
        //   都会把 main_conn_id 清掉，玩家随后的上行就会被判成"非法连接"。
        let main_missing = main_conn_id.as_ref()
            .map(|mid| !clients.iter().any(|(id, _)| id == mid))
            .unwrap_or(false);

        // ---- 清理：一次锁 ----
        if !failed.is_empty() || main_missing {
            let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;

            // ⚠ 解绑必须“比较后再改”（CAS）：`main_conn_id` 是**上一把锁**里取的，
            //   这两把锁之间 hub 完全可能已经把主连接换成新的（顶号 / 重连都走
            //   `do_create_remote_entity` / `do_refresh_entity` 的 is_main 分支）。
            //   无条件 `set_main_conn_id(None)` 会把刚绑上的新连接抹掉，之后广播 ntf 的
            //   接收者列表全是空的 —— 客户端看着连着、世界不动，最后被判死。
            let clear_main = if main_missing {
                let cur_main = _conn_mgr.get_entity(&entity_id)
                    .and_then(|e| e.get_main_conn_id());
                should_clear_main(main_conn_id.as_ref(), cur_main.as_ref())
            } else {
                false
            };

            if clear_main {
                if let Some(ref mid) = main_conn_id {
                    //_conn_mgr.close_client(mid).await;
                    warn!("do_call_client_ntf main_conn_id close_client! conn:{} entity:{} hub:{}",
                          mid, entity_id, hub_name);
                }
            } else if main_missing {
                // 主连接在快照后被换掉了（顶号/重连）：这条连接的生命周期归 transfer 管，
                // 这里不动它，只留痕迹。
                info!("do_call_client_ntf skip stale main cleanup entity:{} snap:{:?}", entity_id, main_conn_id);
            }

            for id in failed.iter() {
                _conn_mgr.close_client(id).await;
                info!("do_call_client_ntf conn close_client! conn:{}", id);
            }

            let mut notify_main: Option<(String, String)> = None;
            if let Some(_entity) = _conn_mgr.get_entity_mut(&entity_id) {
                if clear_main {
                    // ⚠ 必须**真的解绑**：`clear_main` 已经是 CAS 结果（当前 main 仍等于快照），
                    //   所以这里安全。以前这行是注释掉的，只打日志 —— 于是实体永远指着一个
                    //   已经不在 `clients` 表里的连接：每条 ntf 都 `main_missing`、收件人列表为空，
                    //   **这个实体的所有下行永远发不出去**，还每 3~5 条刷一次日志（2026-12-13 现场：
                    //   每 ~320ms 两行 "unbind main conn / main_conn_id close_client"，客户端一个包收不到）。
                    _entity.set_main_conn_id(None);
                    if let Some(_mid) = main_conn_id.clone() {
                        // 通知实体所属 hub：旧连接已断开，免得 hub 侧残留玩家/实体绑定状态（P2-3）。
                        notify_main = Some((_entity.get_hub_name().clone(), _mid));
                    }
                    info!("do_call_client_ntf unbind main conn entity:{}", entity_id);
                }
                for id in failed.iter() {
                    _entity.delete_conn_id(id);
                }
            }

            if let Some((_hname, _mid)) = notify_main {
                if let Some(_hub_arc) = _conn_mgr.get_hub_proxy(&_hname).cloned() {
                    let mut _hub = _hub_arc.as_ref().lock().await;
                    if !_hub.send_hub_msg(HubService::ClientDisconnnect(
                        ClientDisconnnect::new(_mid.clone()))).await {
                        drop(_hub);
                        _conn_mgr.close_hub_proxy(&_hname).await;
                    }
                }
            }
        }

        trace!("do_hub_event call_client_ntf end!");
    }

    pub async fn do_call_client_global(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallClientGlobal) {
        trace!("do_hub_event call_client_global begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            let hub_name: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
                hub_name = _p.get_hub_name();
            }
            
            let event = ev.message.unwrap();
            // 先在短锁里取连接句柄快照；发送循环不再持 conn_mgr 锁，避免一个慢连接
            // 在 await send 上把整张连接表（登录/断开/消息 poll）全部堵住（P2-2）。
            let _clients = {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                _conn_mgr.get_all_client_proxy()
            };
            // ⚠ 发送时只持 client 锁、不关连接：先收集失败连接，锁外再统一 close。
            let mut failed: Vec<String> = Vec::new();
            for _client_arc in _clients.iter() {
                let mut _client = _client_arc.as_ref().lock().await;
                let _event_tmp = event.clone();
                let ok = _client.send_client_msg(ClientService::CallGlobal(CallGlobal::new(hub_name.clone(), _event_tmp))).await;
                if !ok {
                    failed.push(_client.get_conn_id().clone());
                }
            }
            if !failed.is_empty() {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                for conn_id in failed.iter() {
                    _conn_mgr.close_client(conn_id).await;
                    info!("do_call_client_global send failed, close_client conn:{}", conn_id);
                }
            }
        }
        else {
            error!("do_call_client_global HubProxy is destory!");
        }

        trace!("do_hub_event call_client_global end!");
    }

    pub async fn do_kick_off_client(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallKickOffClient) {
        trace!("do_hub_event kick_off_client begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _proxy_clone = _proxy_handle.clone();

            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }

            let conn_id = ev.conn_id.unwrap();
            let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
            if let Some(_client_arc) = _conn_mgr.get_client_proxy(&conn_id).cloned() {
                // ⚠ 锁序：**已经持着 conn_mgr**，所以关连接的动作必须等 client 锁放下之后再做
                //   （`ntf_client_offline` 只返回「是否该关」，不再自己 lock conn_mgr ——
                //   tokio Mutex 不可重入，那样会永远等自己，主循环整个卡死）。
                let close_client = {
                    let mut _client = _client_arc.as_ref().lock().await;
                    let _ = _client.send_client_msg(ClientService::KickOff(KickOff::new(ev.prompt_info.unwrap()))).await;
                    _client.ntf_client_offline(_proxy_clone).await
                };
                if close_client {
                    _conn_mgr.close_client(&conn_id).await;
                    info!("do_kick_off_client close_client conn:{}", conn_id);
                }
            }
        }
        else {
            error!("do_kick_off_client HubProxy is destory!");
        }

        trace!("do_hub_event kick_off_client end!");
    }
    
    pub async fn do_kick_off_client_complete(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallKickOffClientComplete) {
        trace!("do_hub_event kick_off_client_complete begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            // hub 锁只用来取句柄 / 名字，拿到就放 —— 下面还要拿 conn_mgr 和 client。
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            let hub_name: String;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
                hub_name = _p.get_hub_name();
            }

            let conn_id = ev.conn_id.unwrap();
            let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
            if let Some(_client_arc) = _conn_mgr.get_client_proxy(&conn_id).cloned() {
                // ⚠ 锁序：`check_hub_kick_off` 只返回「是否已经没有归属 hub」，**它不碰
                //   conn_mgr**（我们正持着）；关连接在放下 client 锁之后再做。
                let close_client = {
                    let mut _client = _client_arc.as_ref().lock().await;
                    _client.check_hub_kick_off(hub_name)
                };
                if close_client {
                    _conn_mgr.close_client(&conn_id).await;
                    info!("do_kick_off_client_complete close_client conn:{}", conn_id);
                }
            }
        }
        else {
            error!("do_kick_off_client_complete HubProxy is destory!");
        }

        trace!("do_hub_event kick_off_client_complete end!");
    }

    pub async fn do_transfer_client(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallTransferClient) {
        trace!("do_hub_event transfer_client begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            let _proxy_clone = _proxy_handle.clone();

            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }

            let conn_id = ev.conn_id.unwrap();
            let new_gate_name = ev.new_gate.unwrap();
            let new_conn_id = ev.new_conn_id.unwrap();
            let is_reconnect = ev.is_reconnect.unwrap_or_default();
            let prompt_info = ev.prompt_info.clone().unwrap_or_default();
            trace!("do_hub_event transfer_client conn_id:{conn_id} ,new_gate_name:{new_gate_name}, new_conn_id:{new_conn_id}");

            // ⚠ 不能在持有 `_client`（_client_arc 的 guard）的情况下再 `_client_arc.lock().await`：
            // tokio::sync::Mutex 不可重入，第二次 lock 会永远等自己释放锁，
            // 导致 gate 主循环（lib.rs 里 hub_msg_handle/client_msg_handle 的 poll）整体卡死，
            // 表现就是 TransferMsgEnd 发不出去、其它 hub 的 TransferEntityControl 也发不出去，
            // 新客户端永远收不到 entity 消息。
            // 因此这里先把 (hub, entity, is_main) 收集到本地 vec，释放锁之后再发送。
            let mut transfers: Vec<(Arc<Mutex<HubProxy>>, String, bool)> = Vec::new();
            {
                let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
                if let Some(_client_arc) = _conn_mgr.get_client_proxy(&conn_id) {
                    let mut _client = _client_arc.as_ref().lock().await;
                    let _ = _client.send_client_msg(ClientService::KickOff(KickOff::new(prompt_info))).await;

                    for _weak_hub in _client.hub_proxies.values() {
                        // 弱引用：hub 已经从表里摘掉就跳过（不能把它钉在这里）
                        let Some(_hub_proxy) = _weak_hub.upgrade() else { continue };
                        let _hub_name = {
                            let _hub = _hub_proxy.as_ref().lock().await;
                            _hub.get_hub_name()
                        };
                        for _entity_id in &_client.entities {
                            if let Some(entity) = _conn_mgr.get_entity(_entity_id) {
                                if entity.get_hub_name().eq(&_hub_name) {
                                    let is_main = entity.get_main_conn_id().unwrap_or_default() == conn_id;
                                    transfers.push((_hub_proxy.clone(), _entity_id.clone(), is_main));
                                }
                            }
                        }
                    }

                    for (_, _entity_id, _) in transfers.iter() {
                        _client.set_wait_transfer_entity(_entity_id.clone());
                    }
                }
            }

            for (_hub_proxy, _entity_id, is_main) in transfers {
                let mut _hub = _hub_proxy.as_ref().lock().await;
                trace!("do_hub_event transfer_client send TransferEntityControl entity_id:{_entity_id} is_main:{is_main}");
                _hub.send_hub_msg(HubService::TransferEntityControl(TransferEntityControl::new(
                    _entity_id, is_main, is_reconnect, new_gate_name.clone(), new_conn_id.clone()))).await;
            }

            {
                let mut _p = _proxy_clone.as_ref().lock().await;
                _p.send_hub_msg(HubService::TransferMsgEnd(TransferMsgEnd::new(new_conn_id, true))).await;
            }
        }
        else {
            error!("do_transfer_client HubProxy is destory!");
        }

        trace!("do_hub_event transfer_client end!");
    }

    pub async fn do_transfer_entity_complete(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallTransferEntityComplete) {
        trace!("do_hub_event transfer_client_complete begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            // ⚠ 锁序：HubProxy 锁只用来取 conn_mgr，拿到就放；接下来要拿 conn_mgr → client，
            //   与 close_client / 心跳巡检（conn_mgr → hub/client）同向。
            //   以前带着 HubProxy guard 等 conn_mgr 是 ABBA（lock_order_test 守门）。
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }
            let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
            if let Some(conn_id) = ev.conn_id {
                if let Some(_client_arc) = _conn_mgr.get_client_proxy(&conn_id) {
                    let mut _client = _client_arc.as_ref().lock().await;
                    if let Some(entity_id) = ev.entity_id {
                        _client.check_hub_transfer(entity_id).await;
                    }
                }
            }
        }
        else {
            error!("do_transfer_client_complete HubProxy is destory!");
        }

        trace!("do_hub_event transfer_client_complete end!");
    }

    pub async fn do_wait_migrate_entity(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallWaitMigrateEntity) {
        trace!("do_hub_event wait_migrate_entity begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            // ⚠ 同上：先取到 conn_mgr 的 Arc 就放下 HubProxy 锁，不能带着 hub 锁等 conn_mgr。
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }
            let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
            if let Some(_entity_id) = ev.entity_id {
                if let Some(_entity) = _conn_mgr.get_entity_mut(&_entity_id) {
                    _entity.set_is_migrate(true);
                }
            }
        }
        else {
            error!("do_wait_migrate_entity HubProxy is destory!");
        }

        trace!("do_hub_event wait_migrate_entity end!");
    }

    pub async fn do_migrate_entity_complete(_proxy: Weak<Mutex<HubProxy>>, ev: HubCallMigrateEntityComplete) {
        trace!("do_hub_event migrate_entity_complete begin!");

        if let Some(_proxy_handle) = _proxy.upgrade() {
            // ⚠ hub 锁只用来取 conn_mgr，拿到就放：下面 flush 会往**这个 hub 自己**发消息，
            //   带着 `_p` 去 lock 同一个 HubProxy 就是又一种"永远等自己"
            //   （`ev.hub_name` 就是发送方自己，hub/lib.rs `hub_call_gate_migrate_entity_complete`）。
            let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
            {
                let mut _p = _proxy_handle.as_ref().lock().await;
                let Some(_cm_tmp) = _p.get_conn_mgr() else {
                    error!("conn_mgr 已释放（gate 正在退出），丢弃事件");
                    return;
                };
                _conn_mgr_arc = _cm_tmp;
            }
            let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
            // flush 在 ConnManager 自己身上做（它已经持着锁）——以前是 Entity::do_cache_msg
            // 在锁里再 lock 一次自己，迁移落地直接挂死。
            _conn_mgr.migrate_entity_complete(&ev.entity_id.unwrap(), ev.hub_name.unwrap()).await;
        }
        else {
            error!("do_migrate_entity_complete HubProxy is destory!");
        }

        trace!("do_hub_event migrate_entity_complete end!");
    }
    
}