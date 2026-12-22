use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use rand::Rng;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use uuid::Uuid;

use thrift::protocol::{TCompactOutputProtocol, TSerializable};

use net::{NetReader, NetReaderCallback, NetReaderCloseCallback, NetWriter};
use redis_service::redis_service::create_lock_key;
use tcp::tcp_connect::TcpConnect;
use tcp::tcp_server::TcpListenCallback;
use tcp::tcp_socket::{TcpReader, TcpWriter};
use tracing::{error, info, trace};
use wss::wss_server::WSSListenCallback;
use wss::wss_socket::{WSSReader, WSSWriter};

use crate::client_msg_handle::GateClientMsgHandle;
use crate::conn_manager::ConnManager;
use crate::hub_proxy_manager::{HubProxy, HubProxyCloseCallback, HubReaderCallback};

use proto::common::RegServer;

use proto::hub::{ClientRequestLogin, ClientRequestReconnect, HubService, KickOffClient};

use proto::client::{ClientService, NtfConnId, TransferComplete};

pub async fn request_login(
    _hubproxy: Arc<Mutex<HubProxy>>,
    _gate_name: String,
    _gate_host: String,
    _conn_id: String,
    _sdk_uuid: String,
    _argvs: Vec<u8>,
) -> bool {
    trace!("request_login begin!");

    let mut _hub = _hubproxy.as_ref().lock().await;
    trace!("request_login _hubproxy lock!");
    _hub.send_hub_msg(HubService::ClientRequestLogin(ClientRequestLogin::new(
        _gate_name, _gate_host, _conn_id, _sdk_uuid, _argvs,
    )))
    .await
}

pub async fn request_reconnect(
    _hubproxy: Arc<Mutex<HubProxy>>,
    _gate_name: String,
    _gate_host: String,
    _conn_id: String,
    _account_id: String,
    _argvs: Vec<u8>,
) -> bool {
    let mut _hub = _hubproxy.as_ref().lock().await;
    _hub.send_hub_msg(HubService::ClientRequestReconnect(
        ClientRequestReconnect::new(_gate_name, _gate_host, _conn_id, _account_id, _argvs),
    ))
    .await
}

pub async fn entry_hub_service(
    _conn_mgr: Arc<Mutex<ConnManager>>,
    _service_name: String,
) -> Option<Arc<Mutex<HubProxy>>> {
    trace!("entry_hub_service begin!");

    let mut _conn_mgr_handle = _conn_mgr.as_ref().lock().await;
    trace!("entry_hub_service _conn_mgr get lock success!");

    let _close = _conn_mgr_handle.get_close_handle();
    let _gate_name = _conn_mgr_handle.get_gate_name();
    let _entry_service = _service_name.clone();

    let _consul_impl = _conn_mgr_handle.get_consul_impl();
    let mut _impl = _consul_impl.as_ref().lock().await;
    let mut services = match _impl.services(_entry_service.clone()).await {
        None => {
            info!(
                "consul services _entry_service:{} None!",
                _entry_service.clone()
            );
            return None;
        }
        Some(s) => {
            if s.len() <= 0 {
                info!(
                    "consul services _entry_service:{} empty!",
                    _entry_service.clone()
                );
                return None;
            }
            s
        }
    };
    let mut rng = rand::rng();
    loop {
        let index = rng.random_range(0..services.len());
        let service = match services.get(index) {
            None => {
                info!("consul services index:{} None!", index);
                return None;
            }
            Some(s) => s,
        };
        if let Some(_hubproxy) = _conn_mgr_handle.get_hub_proxy(&service.id) {
            return Some(_hubproxy.clone());
        } else {
            let _redis_service = _conn_mgr_handle.get_redis_service();
            let mut _service = _redis_service.as_ref().lock().await;
            let lock_key = create_lock_key(_conn_mgr_handle.get_gate_name(), service.id.clone());
            let value = _service
                .acquire_lock(lock_key.clone(), 3, None)
                .await
                .unwrap_or_default();
            if let Some(_hubproxy) = _conn_mgr_handle.get_hub_proxy(&service.id) {
                let _ = _service
                    .release_lock(lock_key.clone(), value.clone(), None)
                    .await;
                return Some(_hubproxy.clone());
            }

            _conn_mgr_handle.add_lock(lock_key, value);

            if let Ok((rd, wr)) =
                TcpConnect::connect(format!("{}:{}", service.addr, service.port)).await
            {
                let _wr_arc: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> =
                    Arc::new(Mutex::new(Box::new(wr)));
                let _conn_mgr_clone = _conn_mgr.clone();
                let _hubproxy = Arc::new(Mutex::new(HubProxy::new(_wr_arc, _conn_mgr_clone)));
                let _close_cb: Arc<Mutex<Box<dyn NetReaderCloseCallback + Send + 'static>>> =
                    Arc::new(Mutex::new(Box::new(HubProxyCloseCallback::new(
                        _hubproxy.clone(),
                    ))));
                let _ = rd.start(
                    Arc::new(Mutex::new(Box::new(HubReaderCallback::new(
                        _hubproxy.clone(),
                        _conn_mgr_handle.get_hub_msg_handle(),
                    )))),
                    Some(_close_cb),
                );
                _conn_mgr_handle
                    .add_hub_proxy(service.id.to_string(), _hubproxy.clone())
                    .await;
                let _h_clone = _hubproxy.clone();
                let mut _h = _hubproxy.as_ref().lock().await;
                _h.send_hub_msg(HubService::RegServer(RegServer::new(
                    _conn_mgr_handle.get_gate_name(),
                    "gate".to_string(),
                )))
                .await;
                _h.name = Some(service.id.to_string());
                return Some(_h_clone);
            } else {
                error!("entry_hub_service tcp connect faild!");
            }
        }
        services.remove(index);
        if services.len() <= 0 {
            error!("entry_hub_service faild:login!");
            return None;
        }
    }
}

pub struct ClientProxy {
    pub conn_id: String,
    pub wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
    /// 这条客户端"归属"哪些 hub。**弱引用**：`ConnManager.hubs` 已经强持有它们，
    /// 这里再存 `Arc` 的话，hub 从表里摘掉之后仍会被每个在线客户端钉住 ——
    /// socket 写半边既不 close 也不释放，直到最后一个客户端断开（环 3）。
    /// `lock_order_test.rs` 的 f1/f2 用例守这条。
    pub hub_proxies: BTreeMap<String, Weak<Mutex<HubProxy>>>,
    pub join: Option<JoinHandle<()>>,
    pub last_heartbeats_timetmp: i64,
    pub entities: BTreeSet<String>,
    pub wait_transfer_entity: BTreeSet<String>,
    /// 全局连接表。**弱引用**：`ConnManager.clients` 已经强持有本对象，这里再存 `Arc`
    /// 就是一条 `ConnManager ↔ ClientProxy` 的强引用环（"摘表 ≠ 释放" + `Drop` 不触发，
    /// 也是 D1/D3 死锁的共同成因）。`lock_order_test.rs` 的 c1 用例守这个不变量。
    ///
    /// ⚠ 用法：`get_conn_mgr()` 拿到 `Option<Arc<..>>`，**必须当场放掉 client 锁**再去
    /// `await` 它（持 client 锁等 conn_mgr 就是 ABBA）。
    conn_mgr: Weak<Mutex<ConnManager>>,
    /// 每连接一个有界发送队列：写 socket 由独立 writer task 做。
    ///
    /// 以前 hub ntf 在 gate 主循环里 `lock(wr).await.write_all()`：一个慢客户端
    /// 不读包，gate 的主循环就卡在这条连接上，后面所有玩家/所有 hub 消息一起堵。
    /// 现在主循环只 `try_send` 入队（微秒级），队列满 → 直接判定这条连接失效，
    /// 不再拖累别人。`Arc<Vec<u8>>` 让一条广播只序列化/分配一次，N 个接收者共享。
    tx: tokio::sync::mpsc::Sender<Arc<Vec<u8>>>,
}

impl ClientProxy {
    pub fn new(
        _conn_id: String,
        _wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
        _conn_mgr: Arc<Mutex<ConnManager>>,
        start_time: i64,
    ) -> ClientProxy {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Arc<Vec<u8>>>(1024);
        let wr_task = _wr.clone();
        tokio::spawn(async move {
            while let Some(bytes) = rx.recv().await {
                // 只在本条发送期间持 wr 锁：close_client 要拿这把锁关连接。
                let mut wr = wr_task.as_ref().lock().await;
                let ok = match tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    wr.send(bytes.as_slice()),
                )
                .await
                {
                    Ok(ok) => ok,
                    Err(_) => {
                        error!("writer send timeout conn");
                        false
                    }
                };
                if !ok {
                    break;
                }
            }
        });
        ClientProxy {
            conn_id: _conn_id,
            wr: _wr,
            hub_proxies: BTreeMap::new(),
            join: None,
            entities: BTreeSet::new(),
            wait_transfer_entity: BTreeSet::new(),
            conn_mgr: Arc::downgrade(&_conn_mgr),
            last_heartbeats_timetmp: start_time,
            tx: tx,
        }
    }

    pub fn set_join(&mut self, j: JoinHandle<()>) {
        self.join = Some(j)
    }

    pub fn get_conn_id(&self) -> &String {
        &self.conn_id
    }

    /// 取全局连接表的句柄。
    ///
    /// 返回 `None` = `ConnManager` 已经没了（进程在退出）—— 调用方当作事件作废直接返回，
    /// **不要 panic**。
    ///
    /// ⚠ **拿到之后必须当场把 client 锁放掉，再去 `await` 这把锁。**
    ///   持着 client guard 去 `conn_mgr.lock()` 就是 `conn_mgr ↔ client` 的 ABBA 死锁：
    ///   心跳巡检 / 断线回调都是反方向（conn_mgr → client），两边一交叉 gate 主循环就永久卡死。
    ///   `lock_order_test.rs` 的 D3 两条用例守这个不变量。
    pub fn get_conn_mgr(&mut self) -> Option<Arc<Mutex<ConnManager>>> {
        self.conn_mgr.upgrade()
    }

    pub fn set_wait_transfer_entity(&mut self, _entity_id: String) {
        self.wait_transfer_entity.insert(_entity_id);
    }

    /// 通知所有归属 hub「这个客户端下线了」，返回**这条连接是否已经没有归属 hub**
    /// （= 该关连接了）。
    ///
    /// ⚠ 只做判断，**不在这里关连接**：调用方本来就持有 `conn_mgr`，这里再
    /// `self.conn_mgr.lock()` 一次就是永远等自己（`tokio::sync::Mutex` 不可重入，
    /// 整个 gate 主循环会卡死）。关连接由调用方在放下 client 锁之后自己做。
    pub async fn ntf_client_offline(&mut self, _proxy: Arc<Mutex<HubProxy>>) -> bool {
        for _weak_hub in self.hub_proxies.values() {
            let Some(_hub_arc) = _weak_hub.upgrade() else {
                continue;
            };
            let mut _hub = _hub_arc.as_ref().lock().await;
            _hub.send_hub_msg(HubService::KickOffClient(KickOffClient::new(
                self.conn_id.clone(),
            )))
            .await;
        }
        self.prune_dead_hub_proxies();
        self.hub_proxies.is_empty()
    }

    /// 丢掉已经销毁的 hub 弱引用。
    ///
    /// 必须做：`hub_proxies` 只存 `Weak`，hub 从 `ConnManager.hubs` 摘掉后就悬空了；
    /// 不清理的话 `is_empty()` 会误判"还有归属 hub"，该关的连接就不关了。
    fn prune_dead_hub_proxies(&mut self) {
        self.hub_proxies.retain(|_, w| w.strong_count() > 0);
    }

    /// 这个 hub 已完成 kick off：从归属里摘掉它，返回「是否已经没有归属 hub」。
    /// ↩ 与 `ntf_client_offline` 同一条规矩：**这里不碰 `conn_mgr`**。
    pub fn check_hub_kick_off(&mut self, hub_name: String) -> bool {
        self.hub_proxies.remove(&hub_name);
        self.prune_dead_hub_proxies();
        self.hub_proxies.is_empty()
    }

    async fn check_all_hub_transfer(&mut self) {
        if self.wait_transfer_entity.len() <= 0 {
            self.send_client_msg(ClientService::TransferComplete(TransferComplete::new()))
                .await;
        }
    }
    pub async fn check_hub_transfer(&mut self, entity_id: String) {
        self.wait_transfer_entity.remove(&entity_id);
        self.check_all_hub_transfer().await;
    }

    /// 发送**已经序列化好的** `ClientService` body（不含 4 字节长度头）。
    ///
    /// 扇出同一条通知时，所有接收者的 `Arc` 指向同一块字节：序列化一次、分配一次，
    /// N 个连接共享；写 socket 由每个连接自己的 writer task 完成，主循环只入队。
    pub async fn send_client_bytes(&mut self, bytes: Arc<Vec<u8>>) -> bool {
        match self.tx.try_send(bytes) {
            Ok(_) => true,
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                error!("send queue full conn:{}", self.conn_id);
                false
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    pub async fn send_client_msg(&mut self, msg: ClientService) -> bool {
        // 序列化到独立 Vec（TVecTransport 自动扩容，不会像小 TBufferChannel 那样截断）。
        // 入队后由 writer task 发送；调用方（gate 主循环）不再等 socket。
        let buf = net::vec_transport::new_buf();
        let bytes = match net::vec_transport::serialize_to_bytes(&buf, |transport| {
            let mut o_prot = TCompactOutputProtocol::new(transport);
            ClientService::write_to_out_protocol(&msg, &mut o_prot).is_ok()
        }) {
            Some(v) => v,
            None => return false,
        };
        self.send_client_bytes(Arc::new(bytes)).await
    }

    pub fn set_timetmp(&mut self, timetmp: i64) {
        self.last_heartbeats_timetmp = timetmp
    }
}

pub struct ClientReaderCallback {
    clientproxy: Arc<Mutex<ClientProxy>>,
    client_msg_handle: Arc<Mutex<GateClientMsgHandle>>,
}

#[async_trait]
impl NetReaderCallback for ClientReaderCallback {
    async fn cb(&mut self, data: Vec<u8>) {
        trace!("ClientReaderCallback NetReaderCallback cb!");
        let mut _handle = self.client_msg_handle.as_ref().lock().await;
        trace!("ClientReaderCallback cb client_msg_handle get lock!");
        _handle.on_event(self.clientproxy.clone(), data).await;
        trace!("ClientReaderCallback cb client_msg_handle on_event!");
    }
}

impl ClientReaderCallback {
    pub fn new(
        _clientproxy: Arc<Mutex<ClientProxy>>,
        _client_msg_handle: Arc<Mutex<GateClientMsgHandle>>,
    ) -> ClientReaderCallback {
        ClientReaderCallback {
            clientproxy: _clientproxy,
            client_msg_handle: _client_msg_handle,
        }
    }
}

pub struct ClientProxyCloseCallback {
    conn_id: String,
    conn_mgr: Arc<Mutex<ConnManager>>,
}

impl ClientProxyCloseCallback {
    pub fn new(_conn_id: String, _conn_mgr: Arc<Mutex<ConnManager>>) -> ClientProxyCloseCallback {
        ClientProxyCloseCallback {
            conn_id: _conn_id,
            conn_mgr: _conn_mgr,
        }
    }
}

#[async_trait]
impl NetReaderCloseCallback for ClientProxyCloseCallback {
    async fn on_close(&mut self) {
        let mut _conn_mgr = self.conn_mgr.as_ref().lock().await;
        _conn_mgr.close_client(&self.conn_id).await;
    }
}

pub struct TcpClientProxyManager {
    conn_mgr: Arc<Mutex<ConnManager>>,
}

#[async_trait]
impl TcpListenCallback for TcpClientProxyManager {
    async fn cb(&mut self, rd: TcpReader, wr: TcpWriter) {
        trace!("tcp listen callback!");

        let _wr_arc: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(wr)));
        let _conn_id = Uuid::new_v4().to_string();

        let _utc_unix_time: i64;
        {
            let _conn_mgr_offset_clone = self.conn_mgr.clone();
            let _conn_mgr_offset = _conn_mgr_offset_clone.as_ref().lock().await;
            _utc_unix_time = _conn_mgr_offset.get_utc_unix_time_with_offset().await;
        }
        let _clientproxy = Arc::new(Mutex::new(ClientProxy::new(
            _conn_id.clone(),
            _wr_arc.clone(),
            self.conn_mgr.clone(),
            _utc_unix_time,
        )));
        let _clientproxy_clone = _clientproxy.clone();
        let _client_msg_handle: Arc<Mutex<GateClientMsgHandle>>;
        {
            trace!("tcp listen _conn_mgr lock begin!");
            let mut _conn_mgr = self.conn_mgr.as_ref().lock().await;
            _conn_mgr.add_client_proxy(_clientproxy_clone.clone()).await;
            _client_msg_handle = _conn_mgr.get_client_msg_handle();
            trace!("tcp listen _conn_mgr lock end!");
        }

        let _close_cb: Arc<Mutex<Box<dyn NetReaderCloseCallback + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(ClientProxyCloseCallback::new(
                _conn_id.clone(),
                self.conn_mgr.clone(),
            ))));
        let join = rd.start(
            Arc::new(Mutex::new(Box::new(ClientReaderCallback::new(
                _clientproxy_clone.clone(),
                _client_msg_handle,
            )))),
            Some(_close_cb),
        );
        {
            trace!("TcpListenCallback cb _clientproxy lock begin!");
            let mut _client_tmp = _clientproxy.as_ref().lock().await;
            trace!("TcpListenCallback cb _clientproxy lock success!");
            _client_tmp.set_join(join);
            _client_tmp
                .send_client_msg(ClientService::ConnId(NtfConnId::new(_conn_id.clone())))
                .await;
        }
    }
}

impl TcpClientProxyManager {
    pub fn new(
        _conn_mgr: Arc<Mutex<ConnManager>>,
    ) -> Arc<Mutex<Box<dyn TcpListenCallback + Send + 'static>>> {
        Arc::new(Mutex::new(Box::new(TcpClientProxyManager {
            conn_mgr: _conn_mgr,
        })))
    }
}

pub struct WSSClientProxyManager {
    conn_mgr: Arc<Mutex<ConnManager>>,
}

#[async_trait]
impl WSSListenCallback for WSSClientProxyManager {
    async fn cb(&mut self, rd: WSSReader, wr: WSSWriter) {
        trace!("wss listen callback!");

        let _wr_arc: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(wr)));
        let _conn_id = Uuid::new_v4().to_string();

        let utc_uinx_time: i64;
        {
            let _conn_mgr_offset_clone = self.conn_mgr.clone();
            let _conn_mgr = _conn_mgr_offset_clone.as_ref().lock().await;
            utc_uinx_time = _conn_mgr.get_utc_unix_time_with_offset().await;
        }
        let _clientproxy = Arc::new(Mutex::new(ClientProxy::new(
            _conn_id.clone(),
            _wr_arc.clone(),
            self.conn_mgr.clone(),
            utc_uinx_time,
        )));
        let _clientproxy_clone = _clientproxy.clone();
        let _client_msg_handle: Arc<Mutex<GateClientMsgHandle>>;
        {
            trace!("wss listen _conn_mgr lock begin!");
            let mut _conn_mgr = self.conn_mgr.as_ref().lock().await;
            _conn_mgr.add_client_proxy(_clientproxy_clone.clone()).await;
            _client_msg_handle = _conn_mgr.get_client_msg_handle();
            trace!("wss listen _conn_mgr lock end!");
        }

        let _close_cb: Arc<Mutex<Box<dyn NetReaderCloseCallback + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(ClientProxyCloseCallback::new(
                _conn_id.clone(),
                self.conn_mgr.clone(),
            ))));
        let join = rd.start(
            Arc::new(Mutex::new(Box::new(ClientReaderCallback::new(
                _clientproxy_clone.clone(),
                _client_msg_handle,
            )))),
            Some(_close_cb),
        );
        {
            trace!("WSSListenCallback cb _clientproxy lock begin!");
            let mut _client_tmp = _clientproxy.as_ref().lock().await;
            trace!("WSSListenCallback cb _clientproxy lock success!");
            _client_tmp.set_join(join);
            _client_tmp
                .send_client_msg(ClientService::ConnId(NtfConnId::new(_conn_id.clone())))
                .await;
        }
    }
}

impl WSSClientProxyManager {
    pub fn new(
        _conn_mgr: Arc<Mutex<ConnManager>>,
    ) -> Arc<Mutex<Box<dyn WSSListenCallback + Send + 'static>>> {
        Arc::new(Mutex::new(Box::new(WSSClientProxyManager {
            conn_mgr: _conn_mgr,
        })))
    }
}
