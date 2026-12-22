use std::sync::Arc;

use rand::Rng;
use tokio::sync::Mutex;
use tracing::{error, trace, warn};

use thrift::protocol::{TCompactOutputProtocol, TSerializable};

use net::NetWriter;
use redis_service::redis_service::{create_host_cache_key, create_lock_key, RedisService};
use close_handle::CloseHandle;
use consul::ConsulImpl;

use proto::common::RegServer;
use proto::hub::HubService;

use crate::conn_manager::{attach_hub_proxy, connect_server, ConnManager};
use crate::hub_service_manager::{ConnCallbackMsgHandle, StdMutex};

/// 按 hub 名连一个 hub（host 从 redis 的 host cache 取，没有就失败）。
///
/// 返回 true = 已连上（或本来就连着）。
pub async fn entry_direct_hub_server(
    hub_name: String,
    self_name: String,
    conn_msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    conn_mgr: Arc<Mutex<ConnManager>>,
    redis_service: Arc<Mutex<RedisService>>,
    close: Arc<Mutex<CloseHandle>>) -> bool
{
    // 1) 已经连着
    {
        let mut _conn_mgr = conn_mgr.as_ref().lock().await;
        if _conn_mgr.get_hub_proxy(&hub_name).is_some() {
            return true;
        }
    }

    // 2) 取 host（不持 conn_mgr）
    let hub_host = {
        let mut _r = redis_service.as_ref().lock().await;
        _r.get(create_host_cache_key(hub_name.clone()), None).await.unwrap_or_default()
    };
    if hub_host.is_empty() {
        warn!("entry_direct_hub_server '{}' has no host cache", hub_name);
        return false;
    }

    connect_hub(hub_name, hub_host, self_name, conn_msg_handle, conn_mgr, redis_service, close).await
}

/// 通过 Consul 找到某个 service 对应的 hub，并保证连上它。
pub async fn entry_hub_service(
    _service: String,
    self_name: String,
    conn_msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    conn_mgr: Arc<Mutex<ConnManager>>,
    redis_service: Arc<Mutex<RedisService>>,
    consul_impl: Arc<Mutex<ConsulImpl>>,
    close: Arc<Mutex<CloseHandle>>) -> String
{
    let _service_name = _service.clone();
    let mut services = {
        let mut _impl = consul_impl.as_ref().lock().await;
        match _impl.services(_service).await {
            None => return String::new(),
            Some(s) => s,
        }
    };
    // consul 里可能一个实例都查不到（服务没启动 / 服务名对不上 / consul -dev 重启丢了注册）。
    // 此时下面的 gen_range(0..0) 会 panic，而 pyo3-async-runtimes 会把 panic 转成
    // "rust future panicked: unknown error" 抛回 Python，调用方拿不到任何有用信息，
    // 所以必须先判空并返回空串（Python 侧按服务不存在处理）。
    if services.is_empty() {
        error!("entry_hub_service '{}' has no available instance!", _service_name);
        return String::new();
    }
    loop {
        let index: usize = {
            let mut rng = rand::thread_rng();
            rng.gen_range(0..services.len())
        };
        let service = match services.get(index) {
            None => return String::new(),
            Some(s) => s.clone(),
        };
        trace!("entry_hub_service:{}-{}", service.id, service.name);

        // 已连上：直接返回（先查一次，省掉 redis/consul 的重复动作）
        {
            let mut _conn_mgr = conn_mgr.as_ref().lock().await;
            if _conn_mgr.get_hub_proxy(&service.id).is_some() {
                return service.id.clone();
            }
        }

        let host = format!("{}:{}", service.addr, service.port);
        if connect_hub(
            service.id.clone(),
            host,
            self_name.clone(),
            conn_msg_handle.clone(),
            conn_mgr.clone(),
            redis_service.clone(),
            close.clone()).await
        {
            return service.id.clone();
        }

        services.remove(index);
        if services.len() <= 0 {
            error!("entry_hub_service faild!");
            return String::new();
        }
    }
}

/// 真正建连 + 注册 HubProxy 的公共路径。
///
/// ⚠ TCP 建连期间**不持有 `ConnManager` 锁**（以前持锁建连，最长 5s 会堵死整个 hub）。
async fn connect_hub(
    hub_name: String,
    host: String,
    self_name: String,
    conn_msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    conn_mgr: Arc<Mutex<ConnManager>>,
    redis_service: Arc<Mutex<RedisService>>,
    close: Arc<Mutex<CloseHandle>>) -> bool
{
    // 跨进程连接锁：同一个目标 hub 同一时间只允许一个连接者
    let lock_key = create_lock_key(self_name.clone(), hub_name.clone());
    let value = {
        let mut _r = redis_service.as_ref().lock().await;
        match _r.acquire_lock(lock_key.clone(), 3, Some(20)).await {
            Ok(v) => v,
            Err(e) => {
                error!("Failed to acquire lock for hub '{}': {}", hub_name, e);
                return false;
            }
        }
    };

    // 抢锁期间别人可能已经连上了
    {
        let mut _conn_mgr = conn_mgr.as_ref().lock().await;
        if _conn_mgr.get_hub_proxy(&hub_name).is_some() {
            drop(_conn_mgr);
            if !value.is_empty() {
                let mut _r = redis_service.as_ref().lock().await;
                let _ = _r.release_lock(lock_key.clone(), value, None).await;
            }
            return true;
        }
        _conn_mgr.add_lock(lock_key.clone(), value.clone());
    }

    let wr = match connect_server(
        hub_name.clone(),
        host,
        conn_msg_handle,
        conn_mgr.clone(),
        close).await
    {
        Some(w) => w,
        None => {
            let mut _conn_mgr = conn_mgr.as_ref().lock().await;
            _conn_mgr.remove_lock(lock_key);
            return false;
        }
    };

    let _hubproxy = Arc::new(Mutex::new(HubProxy::new(wr)));
    {
        let mut _hub_send = _hubproxy.as_ref().lock().await;
        _hub_send.send_hub_msg(HubService::RegServer(RegServer::new(
            self_name,
            "hub".to_string()))).await;
        _hub_send.hub_name = Some(hub_name.clone());
    }
    let _outbound_conn = {
        let mut _conn_mgr = conn_mgr.as_ref().lock().await;
        _conn_mgr.add_hub_proxy(hub_name.clone(), _hubproxy.clone())
    };
    // 出站连接自己的 ConnProxy 的 `hubproxy` 字段：在放下 conn_mgr 之后再补（H-A）
    attach_hub_proxy(_outbound_conn, None, _hubproxy.clone()).await;
    true
}

pub struct HubProxy {
    pub hub_name: Option<String>,
    /// 序列化用的可复用缓冲（自动扩容，见 net::vec_transport）
    tx_buf: Arc<std::sync::Mutex<Vec<u8>>>,
    /// 每对端一个有界发送队列（语义同 `GateProxy.tx`）。
    tx: net::SendQueue,
}

impl HubProxy {
    pub fn new(_wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>) -> HubProxy 
    {
        let (tx, rx) = net::new_send_channel();
        net::spawn_writer_task(_wr.clone(), rx, "hub proxy".to_string());
        HubProxy {
            hub_name: None,
            tx_buf: net::vec_transport::new_buf(),
            tx,
        }
    }

    pub async fn send_hub_msg(&mut self, msg: HubService) -> bool {
        // 复用缓冲 + 自动扩容（原来每条消息预分配 1MB，且超容量会被静默截断）
        // ⚠ 只序列化 + 入队，**不等 socket**（H-B：调用方持 GIL + 持 HubServer 锁）
        let tx_buf = self.tx_buf.clone();
        let tx = self.tx.clone();
        net::send_bytes(&tx, &tx_buf, |transport| {
            let mut o_prot = TCompactOutputProtocol::new(transport);
            match HubService::write_to_out_protocol(&msg, &mut o_prot) {
                Ok(_) => true,
                Err(e) => {
                    error!("Failed to serialize Thrift message in send_hub_msg: {}", e);
                    false
                }
            }
        })
    }
}
