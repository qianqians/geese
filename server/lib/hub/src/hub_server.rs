use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::Mutex;
use tracing::{trace, info, warn, error};

use tcp::tcp_server::TcpServer;
use redis_service::redis_service::{RedisService, create_channel_key, create_host_cache_key};
use consul::ConsulImpl;
use close_handle::CloseHandle;

use proto::dbproxy::DbEvent;
use proto::gate::GateHubService;
use proto::hub::HubService;

use crate::gate_proxy_manager::entry_gate_service;
use crate::hub_msg_handle::HubCallbackMsgHandle;
use crate::gate_msg_handle::GateCallbackMsgHandle;
use crate::conn_manager::ConnManager;
use crate::hub_service_manager::{ConnProxyManager, ConnCallbackMsgHandle, StdMutex};
use crate::dbproxy_msg_handle::DBCallbackMsgHandle;
use crate::dbproxy_manager::{DBProxyProxy, entry_dbproxy_service};
use crate::hub_proxy_manager::{entry_direct_hub_server, entry_hub_service};
use crate::pending::Pending;

pub struct HubServer {
    hub_name: String,
    redis_url: String,
    /// 对外公布地址（advertise_ip:port）：写 Redis host cache / 供其它 hub 直连。
    hub_host: String,
    /// 本地监听绑定地址（0.0.0.0:port）。
    hub_bind_host: String,
    hub_redis_service: Option<Arc<Mutex<RedisService>>>,
    hub_tcp_server: Option<TcpServer>,
    conn_mgr: Arc<Mutex<ConnManager>>,
    db_msg_handle: Arc<StdMutex<DBCallbackMsgHandle>>,
    conn_msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    consul_impl: Arc<Mutex<ConsulImpl>>,
    close: Arc<Mutex<CloseHandle>>,
    /// 后台连接任务用的 runtime（`listen_hub_service` 里拿 `Handle::current()`）
    rt_handle: Option<tokio::runtime::Handle>,
    /// 对端还没连上时的待发队列（连上后按序冲刷）
    pending_gates: Arc<Pending<GateHubService>>,
    pending_hubs: Arc<Pending<HubService>>,
    /// 每个对端一把"冲刷互斥锁"：避免两个冲刷同时取队列导致乱序
    gate_flush_locks: Arc<StdMutex<HashMap<String, Arc<Mutex<()>>>>>,
    hub_flush_locks: Arc<StdMutex<HashMap<String, Arc<Mutex<()>>>>>,
}

impl HubServer {
    #[allow(dead_code)]
    pub fn new(
        _hub_name: String,
        _redis_url: String,
        _hub_host: String,
        _consul_impl: Arc<Mutex<ConsulImpl>>) -> Result<HubServer, Box<dyn std::error::Error>> 
    {
        let _bind = _hub_host.clone();
        Self::new_with_bind(_hub_name, _redis_url, _hub_host, _bind, _consul_impl)
    }

    pub fn new_with_bind(
        _hub_name: String,
        _redis_url: String,
        _hub_host: String,
        _hub_bind_host: String,
        _consul_impl: Arc<Mutex<ConsulImpl>>) -> Result<HubServer, Box<dyn std::error::Error>> 
    {
        let _hub_name_server = _hub_name.clone();
        let _conn_mgr = Arc::new(Mutex::new(
            ConnManager::new(
                _hub_name)
            )
        );

        let _close = Arc::new(Mutex::new(CloseHandle::new()));
        let _db_msg_handle = DBCallbackMsgHandle::new();

        let _hub_msg_handle = HubCallbackMsgHandle::new();
        let _gate_msg_handle = GateCallbackMsgHandle::new();
        let _conn_msg_handle = ConnCallbackMsgHandle::new(
            _hub_name_server.clone(), 
            _hub_msg_handle.clone(), 
            _gate_msg_handle.clone(), 
            _conn_mgr.clone(), 
            _close.clone());
        
        Ok(HubServer {
            hub_name: _hub_name_server,
            redis_url: _redis_url,
            hub_host: _hub_host,
            hub_bind_host: _hub_bind_host,
            hub_redis_service: None,
            hub_tcp_server: None,
            conn_mgr: _conn_mgr,
            db_msg_handle: _db_msg_handle,
            conn_msg_handle: _conn_msg_handle,
            consul_impl: _consul_impl,
            close: _close,
            rt_handle: None,
            pending_gates: Pending::new(),
            pending_hubs: Pending::new(),
            gate_flush_locks: Arc::new(StdMutex::new(HashMap::new())),
            hub_flush_locks: Arc::new(StdMutex::new(HashMap::new())),
        })
    }

    pub fn log(level: String, content: String) {
        match level.as_str() {
            "trace" => trace!("{}", content),
            "debug" => tracing::debug!("{}", content),
            "info"  => info!("{}", content),
            "warn"  => warn!("{}", content),
            "error" => error!("{}", content),
            _       => warn!("unknown log level '{}': {}", level, content),
        }
    }

    pub async fn listen_hub_service(&mut self) -> bool {
        trace!("listen_hub_service begin!");

        // 后台连接任务要用：本函数是在 hub 的 tokio runtime 里 block_on 进来的
        self.rt_handle = Some(tokio::runtime::Handle::current());

        let _conn_msg_handle = self.conn_msg_handle.clone();

        let name = self.hub_name.clone();
        self.hub_redis_service = match RedisService::listen(
            self.redis_url.clone(), 
            create_channel_key(name.clone()), 
            self.close.clone(),
            ConnProxyManager::new_redis_mq_callback(_conn_msg_handle.clone())).await
        {
            Err(e) => {
                error!("listen_hub_service faild err:{}!", e);
                return false;
            },
            Ok(s) => Some(Arc::new(Mutex::new(s)))
        };
        {
            let mut _conn_msg_handle_ref = self.conn_msg_handle.as_ref().lock().unwrap_or_else(|e| e.into_inner());
            _conn_msg_handle_ref.set_redis_service(self.hub_redis_service.clone());
        }

        self.hub_tcp_server = match TcpServer::listen(
            self.hub_bind_host.clone(), 
            self.close.clone(),
            ConnProxyManager::new_tcp_callback(_conn_msg_handle)).await 
        {
            Err(e) => {
                error!("listen_hub_service faild err:{}!", e);
                return false;
            },
            Ok(s) => Some(s)
        };

        {    
            let _rs = match self.hub_redis_service.as_mut() {
                Some(rs) => rs,
                None => {
                    error!("Missing hub_redis_service in listen_hub_service");
                    return true;
                }
            };
            let mut _r = _rs.as_ref().lock().await;
            let _ = _r.set(create_host_cache_key(name.clone()), self.hub_host.clone(), 10, None).await;
        }
        trace!("listen_hub_service end!");

        return true;
    }

    pub async fn entry_dbproxy_service(&mut self) -> String {
        let redis_mq_service = match self.hub_redis_service.clone() {
            Some(s) => s,
            None => {
                error!("Missing hub_redis_service for entry_dbproxy_service");
                return "".to_string();
            }
        };
        entry_dbproxy_service(
            self.db_msg_handle.clone(), 
            self.conn_mgr.clone(),
            redis_mq_service, 
            self.consul_impl.clone(),
            self.close.clone()).await
    }

    pub async fn check_connect_hub_server(&self, hub_name: String) -> bool {
        let mut _conn_mgr = self.conn_mgr.as_ref().lock().await;
        let _hub = _conn_mgr.get_hub_proxy(&hub_name);

        return _hub.is_some();
    }

    /// 把"连对端要用到的 Arc"打成一个快照。
    ///
    /// 给 Python 的 `ctx.entry_hub_service` 用：调用方拿到快照后就可以**放开
    /// HubServer 锁**再去建连，避免一次最长 5s 的连接把同一进程里所有 `send_*` 堵住。
    pub fn peer_ctx(&self) -> PeerCtx {
        PeerCtx {
            hub_name: self.hub_name.clone(),
            conn_msg_handle: self.conn_msg_handle.clone(),
            conn_mgr: self.conn_mgr.clone(),
            consul_impl: self.consul_impl.clone(),
            close: self.close.clone(),
            redis: self.hub_redis_service.clone(),
        }
    }

    pub fn get_db_msg_handle(&self) -> Arc<StdMutex<DBCallbackMsgHandle>> {
        self.db_msg_handle.clone()
    }

    pub fn get_conn_msg_handle(&self) -> Arc<StdMutex<ConnCallbackMsgHandle>> {
        self.conn_msg_handle.clone()
    }

    pub fn set_conn_rt_handle(&self, handle: tokio::runtime::Handle) {
        let mut conn_handle = self.conn_msg_handle.as_ref().lock().unwrap_or_else(|e| e.into_inner());
        conn_handle.set_rt_handle(handle);
    }

    pub async fn gate_host(&self, gate_name: String) -> String {
        let mut _conn_mgr = self.conn_mgr.as_ref().lock().await;
        if let Some(_gate_proxy) = _conn_mgr.get_gate_proxy(&gate_name) {
            let mut _gate = _gate_proxy.as_ref().lock().await;
            return _gate.gate_host.clone().unwrap_or_default();
        }
        return "".to_string();
    }

    pub async fn flush_hub_host_cache(&mut self) {
        let _rs = match self.hub_redis_service.as_mut() {
            Some(rs) => rs,
            None => {
                error!("Missing hub_redis_service in flush_hub_host_cache");
                return;
            }
        };
        let mut _r = _rs.as_ref().lock().await;
        let _ = _r.set(create_host_cache_key(self.hub_name.clone()), self.hub_host.clone(), 10, None).await;
    }

    pub async fn send_db_msg(&mut self, db_name: String, msg: DbEvent) -> bool {
        let _db_arc: Arc<Mutex<DBProxyProxy>>;
        {
            let mut _conn_mgr = self.conn_mgr.as_ref().lock().await;
            trace!("send_db_msg conn_mgr lock!");
            match _conn_mgr.get_dbproxy_proxy(&db_name) {
                Some(db) => _db_arc = db.clone(),
                None => {
                    error!("DBProxy '{}' not found", db_name);
                    return false;
                }
            }
        }
            
        let send_result: bool;
        {
            let mut _db = _db_arc.as_ref().lock().await;
            trace!("send_db_msg _db lock!");
            send_result = _db.send_db_msg(msg).await;
        }
        return send_result;
    }

    /// 给某个 hub 发一条消息。
    ///
    /// 连不上时不再同步建连（会卡 5s），而是入队 + 后台连接，返回 true（已受理）。
    pub async fn send_hub_msg(&mut self, hub_name: String, msg: HubService) -> bool {
        // 快路径：没有排队/连接中的消息，且连接已就绪 → 直接发
        if !self.pending_hubs.is_active(&hub_name) {
            let _proxy = {
                let mut _conn_mgr = self.conn_mgr.as_ref().lock().await;
                _conn_mgr.get_hub_proxy(&hub_name).cloned()
            };
            if let Some(_hub_arc) = _proxy {
                let mut _hub = _hub_arc.as_ref().lock().await;
                return _hub.send_hub_msg(msg).await;
            }
        }

        // 慢路径：入队（保证顺序），必要时起后台连接任务
        let need_connect = self.pending_hubs.enqueue(&hub_name, msg);
        if need_connect {
            self.spawn_hub_connect(hub_name);
        }
        true
    }

    fn hub_flush_lock(&self, name: &str) -> Arc<Mutex<()>> {
        let mut _locks = self.hub_flush_locks.lock().unwrap_or_else(|e| e.into_inner());
        _locks
            .entry(name.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn spawn_hub_connect(&self, hub_name: String) {
        let _rt = match self.rt_handle.clone() {
            Some(rt) => rt,
            None => {
                warn!("spawn_hub_connect '{}': runtime not ready", hub_name);
                self.pending_hubs.abort(&hub_name);
                return;
            }
        };
        let _redis = match self.hub_redis_service.clone() {
            Some(rs) => rs,
            None => {
                error!("spawn_hub_connect '{}': missing redis service", hub_name);
                self.pending_hubs.abort(&hub_name);
                return;
            }
        };
        let conn_msg_handle = self.conn_msg_handle.clone();
        let conn_mgr = self.conn_mgr.clone();
        let close = self.close.clone();
        let self_name = self.hub_name.clone();
        let pending = self.pending_hubs.clone();
        let flush_lock = self.hub_flush_lock(&hub_name);

        _rt.spawn(async move {
            let ok = entry_direct_hub_server(
                hub_name.clone(),
                self_name,
                conn_msg_handle,
                conn_mgr.clone(),
                _redis,
                close).await;
            if ok {
                flush_hub(&hub_name, &pending, &conn_mgr, &flush_lock).await;
            } else {
                pending.abort(&hub_name);
            }
        });
    }

    /// 给某个 gate 发一条消息。
    ///
    /// 连不上时不再同步建连（会卡 5s），而是入队 + 后台连接，返回 true（已受理）。
    pub async fn send_gate_msg(&mut self, gate_name: String, msg: GateHubService) -> bool {
        trace!("send_gate_msg gate_name:{}", gate_name);

        // 快路径
        if !self.pending_gates.is_active(&gate_name) {
            let _proxy = {
                let mut _conn_mgr = self.conn_mgr.as_ref().lock().await;
                _conn_mgr.get_gate_proxy(&gate_name).cloned()
            };
            if let Some(_gate_arc) = _proxy {
                let mut _gate = _gate_arc.as_ref().lock().await;
                return _gate.send_gate_msg(msg).await;
            }
        }

        // 慢路径：入队 + 后台连接
        let need_connect = self.pending_gates.enqueue(&gate_name, msg);
        if need_connect {
            self.spawn_gate_connect(gate_name);
        }
        true
    }

    fn gate_flush_lock(&self, name: &str) -> Arc<Mutex<()>> {
        let mut _locks = self.gate_flush_locks.lock().unwrap_or_else(|e| e.into_inner());
        _locks
            .entry(name.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn spawn_gate_connect(&self, gate_name: String) {
        let _rt = match self.rt_handle.clone() {
            Some(rt) => rt,
            None => {
                warn!("spawn_gate_connect '{}': runtime not ready", gate_name);
                self.pending_gates.abort(&gate_name);
                return;
            }
        };
        let _redis = match self.hub_redis_service.clone() {
            Some(rs) => rs,
            None => {
                error!("spawn_gate_connect '{}': missing redis service", gate_name);
                self.pending_gates.abort(&gate_name);
                return;
            }
        };
        let conn_msg_handle = self.conn_msg_handle.clone();
        let conn_mgr = self.conn_mgr.clone();
        let close = self.close.clone();
        let self_name = self.hub_name.clone();
        let pending = self.pending_gates.clone();
        let flush_lock = self.gate_flush_lock(&gate_name);

        _rt.spawn(async move {
            let ok = entry_gate_service(
                gate_name.clone(),
                self_name,
                conn_msg_handle,
                conn_mgr.clone(),
                _redis,
                close).await;
            if ok {
                flush_gate(&gate_name, &pending, &conn_mgr, &flush_lock).await;
            } else {
                pending.abort(&gate_name);
            }
        });
    }
}

/// 把某个 gate 的排队消息按序发完。
///
/// 调用方通过 `flush_lock` 串行化（同一对端同一时间只有一个冲刷者），
/// 队列在锁内 `take` 出去、锁外发送 —— 发送期间新到的消息会继续入队，
/// 下一轮 `take` 再取，顺序不会乱。
async fn flush_gate(
    name: &str,
    pending: &Arc<Pending<GateHubService>>,
    conn_mgr: &Arc<Mutex<ConnManager>>,
    lock: &Arc<Mutex<()>>,
) {
    let _g = lock.lock().await;
    loop {
        let batch = match pending.take(name) {
            Some(b) => b,
            None => return,
        };
        let _proxy = {
            let mut _conn_mgr = conn_mgr.as_ref().lock().await;
            _conn_mgr.get_gate_proxy(name).cloned()
        };
        let _gate_arc = match _proxy {
            Some(p) => p,
            None => {
                // 连接又断了：消息放回队首，下次发送再重试
                pending.put_back(name, batch);
                return;
            }
        };
        let mut _gate = _gate_arc.as_ref().lock().await;
        for msg in batch {
            if !_gate.send_gate_msg(msg).await {
                // 写失败说明连接坏了：剩下的直接丢（客户端会重连/重登）。
                // ⚠ 必须 `abort`：不然后面 `enqueue` 看到的还是 `connecting = true`，
                //   于是**再也不会**要求建连，这个对端就永久只进不出（消息全堆在内存里）。
                pending.abort(name);
                return;
            }
        }
    }
}

/// 把某个 hub 的排队消息按序发完（语义同 `flush_gate`）。
async fn flush_hub(
    name: &str,
    pending: &Arc<Pending<HubService>>,
    conn_mgr: &Arc<Mutex<ConnManager>>,
    lock: &Arc<Mutex<()>>,
) {
    let _g = lock.lock().await;
    loop {
        let batch = match pending.take(name) {
            Some(b) => b,
            None => return,
        };
        let _proxy = {
            let mut _conn_mgr = conn_mgr.as_ref().lock().await;
            _conn_mgr.get_hub_proxy(name).cloned()
        };
        let _hub_arc = match _proxy {
            Some(p) => p,
            None => {
                pending.put_back(name, batch);
                return;
            }
        };
        let mut _hub = _hub_arc.as_ref().lock().await;
        for msg in batch {
            if !_hub.send_hub_msg(msg).await {
                // 同上：放弃这一批的同时必须把 `connecting` 清掉，否则这个对端永久只进不出
                pending.abort(name);
                return;
            }
        }
    }
}

/// 连对端所需的字段快照（不持有 `HubServer` 锁）。
#[derive(Clone)]
pub struct PeerCtx {
    pub hub_name: String,
    pub conn_msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    pub conn_mgr: Arc<Mutex<ConnManager>>,
    pub consul_impl: Arc<Mutex<ConsulImpl>>,
    pub close: Arc<Mutex<CloseHandle>>,
    pub redis: Option<Arc<Mutex<RedisService>>>,
}

fn peer_redis(ctx: &PeerCtx) -> Option<Arc<Mutex<RedisService>>> {
    match ctx.redis.clone() {
        Some(r) => Some(r),
        None => {
            error!("Missing hub_redis_service for entry_*");
            None
        }
    }
}

/// 通过 Consul 找 service 并连上（不持 `HubServer` 锁）。
pub async fn connect_hub_service(ctx: &PeerCtx, service_name: String) -> String {
    let _redis = match peer_redis(ctx) {
        Some(r) => r,
        None => return String::new(),
    };
    entry_hub_service(
        service_name,
        ctx.hub_name.clone(),
        ctx.conn_msg_handle.clone(),
        ctx.conn_mgr.clone(),
        _redis,
        ctx.consul_impl.clone(),
        ctx.close.clone()).await
}

/// 按 hub 名连（Redis host 缓存，不持 `HubServer` 锁）。
pub async fn connect_direct_hub(ctx: &PeerCtx, hub_name: String) -> bool {
    let _redis = match peer_redis(ctx) {
        Some(r) => r,
        None => return false,
    };
    entry_direct_hub_server(
        hub_name,
        ctx.hub_name.clone(),
        ctx.conn_msg_handle.clone(),
        ctx.conn_mgr.clone(),
        _redis,
        ctx.close.clone()).await
}

/// 按 gate 名连（Redis host 缓存，不持 `HubServer` 锁）。
pub async fn connect_gate(ctx: &PeerCtx, gate_name: String) -> bool {
    let _redis = match peer_redis(ctx) {
        Some(r) => r,
        None => return false,
    };
    entry_gate_service(
        gate_name,
        ctx.hub_name.clone(),
        ctx.conn_msg_handle.clone(),
        ctx.conn_mgr.clone(),
        _redis,
        ctx.close.clone()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    use proto::common::RegServer;

    use net::NetWriter;

    use crate::conn_manager::connect_server;
    use crate::gate_proxy_manager::GateProxy;

    struct DeadWriter;

    #[async_trait::async_trait]
    impl NetWriter for DeadWriter {
        async fn send(&mut self, _buf: &[u8]) -> bool {
            false
        }
        async fn close(&mut self) {}
    }

    fn reg_server_msg() -> GateHubService {
        GateHubService::RegServer(RegServer::new("hub_test".to_string(), "hub".to_string()))
    }

    /// Python `hub_call_replace_client` → `ctx.hub_call_transfer_client` 在 Rust 侧的全部动作：
    /// 往**旧 gate** 发一条 `GateHubService::Transfer`，五个字段一个都不能错。
    ///
    /// 这里直接走 `send_gate_msg` + 真实 TCP 收帧反序列化，等于把
    /// "pyo3 方法体 → 编码 → 线上字节 → gate 解码" 这一段钉住。
    #[tokio::test]
    async fn transfer_client_message_carries_expected_fields() {
        use thrift::protocol::{TCompactInputProtocol, TSerializable};
        use thrift::transport::TBufferChannel;

        use proto::gate::{GateHubService, HubCallTransferClient};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let consul = Arc::new(Mutex::new(
            ConsulImpl::new("http://127.0.0.1:8500".to_string()).unwrap(),
        ));
        let mut hub = HubServer::new(
            "hub_test".to_string(),
            "".to_string(),
            "127.0.0.1:0".to_string(),
            consul,
        )
        .unwrap();

        let wr = connect_server(
            "gate_old".to_string(),
            addr.to_string(),
            hub.conn_msg_handle.clone(),
            hub.conn_mgr.clone(),
            hub.close.clone(),
        )
        .await
        .expect("connect_server should succeed");
        {
            let mut m = hub.conn_mgr.as_ref().lock().await;
            let _ = m.add_gate_proxy(
                "gate_old".to_string(),
                Arc::new(Mutex::new(GateProxy::new(wr))),
            );
        }
        let (mut sock, _) = listener.accept().await.unwrap();

        // 等价于 `lib.rs::hub_call_transfer_client` 的方法体
        let sent = hub
            .send_gate_msg(
                "gate_old".to_string(),
                GateHubService::Transfer(HubCallTransferClient::new(
                    "conn_old".to_string(),
                    "Login at other terminal device!".to_string(),
                    "gate_new".to_string(),
                    "conn_new".to_string(),
                    true,
                )),
            )
            .await;
        assert!(sent, "send_gate_msg 应当受理");

        // gate 侧：读 4 字节长度头 + 帧体，按 GateHubService 解码
        let mut len_buf = [0u8; 4];
        sock.read_exact(&mut len_buf).await.unwrap();
        let len = u32::from_le_bytes(len_buf) as usize;
        let mut body = vec![0u8; len];
        sock.read_exact(&mut body).await.unwrap();

        let mut t = TBufferChannel::with_capacity(body.len(), 0);
        let _ = t.set_readable_bytes(&body);
        let mut i_prot = TCompactInputProtocol::new(t);
        match GateHubService::read_from_in_protocol(&mut i_prot).expect("frame should decode") {
            GateHubService::Transfer(ev) => {
                assert_eq!(ev.conn_id.as_deref(), Some("conn_old"), "conn_id 必须是**旧**连接");
                assert_eq!(ev.prompt_info.as_deref(), Some("Login at other terminal device!"));
                assert_eq!(ev.new_gate.as_deref(), Some("gate_new"));
                assert_eq!(ev.new_conn_id.as_deref(), Some("conn_new"));
                // login 的 `is_replace` 落到 thrift 的 `is_reconnect` 上（值是"这是重连请求"）
                assert_eq!(ev.is_reconnect, Some(true));
            }
            _ => panic!("必须在旧 gate 上收到 Transfer"),
        }
    }

    /// 冲刷中途发送失败时，`pending` 必须被清干净。
    ///
    /// 否则该对端会永久停在 "`connecting = true` + 队列只进不出"：
    /// 之后每次 `send_*` 都走慢路径，而 `enqueue` 因为 `connecting` 已经是 true 而
    /// **不会**再要求建连 —— 消息永远发不出去，内存一路涨。
    #[tokio::test]
    async fn flush_gate_drops_queue_when_send_fails() {
        let gate = "gate_dead";
        let conn_mgr = Arc::new(Mutex::new(ConnManager::new("hub_test".to_string())));
        let wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(DeadWriter)));
        {
            let mut m = conn_mgr.as_ref().lock().await;
            let _ = m.add_gate_proxy(gate.to_string(), Arc::new(Mutex::new(GateProxy::new(wr))));
        }

        // 先把这个 peer 的 writer task 弄死：发一条 → DeadWriter 返回 false → 任务退出、队列关闭。
        // 这样后面 `flush_gate` 的 send **一定**失败（不依赖调度顺序）。
        {
            let mut p = conn_mgr.as_ref().lock().await;
            let proxy = p.get_gate_proxy(&gate.to_string()).cloned().unwrap();
            let mut g = proxy.as_ref().lock().await;
            assert!(g.send_gate_msg(reg_server_msg()).await, "入队 should succeed");
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        let pending = Pending::<GateHubService>::new();
        assert!(pending.enqueue(gate, reg_server_msg()), "第一条应当要求建连");

        flush_gate(gate, &pending, &conn_mgr, &Arc::new(Mutex::new(()))).await;

        assert!(
            !pending.is_active(gate),
            "发送失败后不能停在 connecting=true（这个对端会永久只进不出）"
        );
        assert!(
            pending.enqueue(gate, reg_server_msg()),
            "失败之后的下一次发送必须重新要求建连"
        );
    }

    /// `send_gate_msg` 的热路径：连接已就绪时直接写 socket，并带上 4 字节长度头。
    #[tokio::test]
    async fn send_gate_msg_fast_path_writes_frame() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let consul = Arc::new(Mutex::new(
            ConsulImpl::new("http://127.0.0.1:8500".to_string()).unwrap(),
        ));
        let mut hub = HubServer::new(
            "hub_test".to_string(),
            "".to_string(),
            "127.0.0.1:0".to_string(),
            consul,
        )
        .unwrap();

        let wr = connect_server(
            "gate_test".to_string(),
            addr.to_string(),
            hub.conn_msg_handle.clone(),
            hub.conn_mgr.clone(),
            hub.close.clone(),
        )
        .await
        .expect("connect_server should succeed");

        {
            let mut _conn_mgr = hub.conn_mgr.as_ref().lock().await;
            let _ = _conn_mgr.add_gate_proxy(
                "gate_test".to_string(),
                Arc::new(Mutex::new(GateProxy::new(wr))),
            );
        }

        let (mut sock, _) = listener.accept().await.unwrap();

        let sent = hub
            .send_gate_msg(
                "gate_test".to_string(),
                GateHubService::RegServer(RegServer::new(
                    "hub_test".to_string(),
                    "hub".to_string(),
                )),
            )
            .await;
        assert!(sent, "send_gate_msg 应该成功");

        let mut len_buf = [0u8; 4];
        sock.read_exact(&mut len_buf).await.unwrap();
        let len = u32::from_le_bytes(len_buf) as usize;
        assert!(len > 0, "帧长度应该 > 0");
        let mut body = vec![0u8; len];
        sock.read_exact(&mut body).await.unwrap();
    }
}
