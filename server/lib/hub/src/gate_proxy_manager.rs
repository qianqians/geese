use std::sync::Arc;

use tokio::sync::Mutex;
use tracing::{error, warn};

use thrift::protocol::{TCompactOutputProtocol, TSerializable};

use net::NetWriter;

use proto::common::RegServer;
use proto::gate::GateHubService;

use close_handle::CloseHandle;
use redis_service::redis_service::{create_host_cache_key, create_lock_key, RedisService};

use crate::conn_manager::{attach_gate_proxy, connect_server, ConnManager};
use crate::hub_service_manager::{ConnCallbackMsgHandle, StdMutex};

/// 主动连一个 gate（跨进程连接锁 + Redis host 缓存 + TCP 建连 + 注册 GateProxy）。
///
/// ⚠ 这里**不再持有 `ConnManager` 锁去建连**：建连最长 5s，持锁会让整个 hub 停摆。
///   拿锁只做"查/插入 proxy"这两件很短的事。
///
/// 返回 true 表示"连上了（或本来就连着）"，调用方可以放心冲刷排队消息。
pub async fn entry_gate_service(
    gate_name: String,
    self_hub_name: String,
    conn_msg_handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    conn_mgr: Arc<Mutex<ConnManager>>,
    redis_service: Arc<Mutex<RedisService>>,
    close: Arc<Mutex<CloseHandle>>) -> bool
{
    // 1) 已经连着：直接成功
    {
        let mut _conn_mgr = conn_mgr.as_ref().lock().await;
        if _conn_mgr.get_gate_proxy(&gate_name).is_some() {
            return true;
        }
    }

    // 2) 从 redis 取 gate 的 host（拿不到就没法连）
    let gate_host = {
        let mut _r = redis_service.as_ref().lock().await;
        _r.get(create_host_cache_key(gate_name.clone()), None).await.unwrap_or_default()
    };
    if gate_host.is_empty() {
        warn!("entry_gate_service '{}' has no host cache, skip connect", gate_name);
        return false;
    }

    // 3) 跨进程连接锁：同一个 gate 同一时间只允许一个 hub 去连（保持原有语义）
    let lock_key = create_lock_key(self_hub_name.clone(), gate_name.clone());
    let value = {
        let mut _r = redis_service.as_ref().lock().await;
        match _r.acquire_lock(lock_key.clone(), 3, Some(20)).await {
            Ok(v) => v,
            Err(e) => {
                error!("Failed to acquire lock for gate '{}': {}", gate_name, e);
                return false;
            }
        }
    };

    // 4) 抢锁期间别人可能已经连上了
    {
        let mut _conn_mgr = conn_mgr.as_ref().lock().await;
        if _conn_mgr.get_gate_proxy(&gate_name).is_some() {
            drop(_conn_mgr);
            if !value.is_empty() {
                let mut _r = redis_service.as_ref().lock().await;
                let _ = _r.release_lock(lock_key.clone(), value, None).await;
            }
            return true;
        }
        _conn_mgr.add_lock(lock_key.clone(), value.clone());
    }

    // 5) 建连（不持锁，慢也只会慢这一条连接）
    let wr = match connect_server(
        gate_name.clone(),
        gate_host.clone(),
        conn_msg_handle,
        conn_mgr.clone(),
        close.clone()).await
    {
        Some(w) => w,
        None => {
            let mut _conn_mgr = conn_mgr.as_ref().lock().await;
            _conn_mgr.remove_lock(lock_key);
            return false;
        }
    };

    // 6) 注册 GateProxy（只持锁做插入）
    let mut _gate = GateProxy::new(wr);
    _gate.gate_name = Some(gate_name.clone());
    _gate.gate_host = Some(gate_host);
    let _gate_proxy = Arc::new(Mutex::new(_gate));
    let _outbound_conn = {
        let mut _conn_mgr = conn_mgr.as_ref().lock().await;
        _conn_mgr.add_gate_proxy(gate_name.clone(), _gate_proxy.clone())
    };
    // 出站连接自己的 ConnProxy 的 `gateproxy` 字段：在放下 conn_mgr 之后再补（H-A）
    attach_gate_proxy(_outbound_conn, None, _gate_proxy.clone()).await;

    // 7) 锁外发 RegServer（gate 会回 RegServerCallback，那边释放 redis 连接锁）
    {
        let mut _g = _gate_proxy.as_ref().lock().await;
        _g.send_gate_msg(GateHubService::RegServer(RegServer::new(
            self_hub_name,
            "hub".to_string()))).await;
    }

    true
}

pub struct GateProxy {
    pub gate_name: Option<String>,
    pub gate_host: Option<String>,
    /// 序列化用的可复用缓冲（自动扩容，见 net::vec_transport）
    tx_buf: Arc<std::sync::Mutex<Vec<u8>>>,
    /// 每对端一个有界发送队列：`send_gate_msg` 只 `try_send`，写 socket 由 writer task 做。
    tx: net::SendQueue,
}

impl GateProxy {
    pub fn new(_wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>) -> GateProxy 
    {
        let (tx, rx) = net::new_send_channel();
        net::spawn_writer_task(_wr.clone(), rx, "gate proxy".to_string());
        GateProxy {
            gate_name: None,
            gate_host: None,
            tx_buf: net::vec_transport::new_buf(),
            tx,
        }
    }

    pub async fn send_gate_msg(&mut self, msg: GateHubService) -> bool {
        // 复用缓冲 + 自动扩容（原来每条消息预分配 1MB，且超容量会被静默截断）
        // ⚠ 只序列化 + 入队，**不等 socket**（H-B：调用方持 GIL + 持 HubServer 锁）
        let tx_buf = self.tx_buf.clone();
        let tx = self.tx.clone();
        net::send_bytes(&tx, &tx_buf, |transport| {
            let mut o_prot = TCompactOutputProtocol::new(transport);
            match GateHubService::write_to_out_protocol(&msg, &mut o_prot) {
                Ok(_) => true,
                Err(e) => {
                    error!("Failed to serialize Thrift message in send_gate_msg: {}", e);
                    false
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use net::NetWriter;
    use thrift::protocol::TSerializable;
    use thrift::transport::TBufferChannel;

    use proto::common::RegServer;

    /// 永远写不进去的 writer（等价于对端不读包、socket 缓冲满）。
    struct StuckWriter;

    #[async_trait]
    impl NetWriter for StuckWriter {
        async fn send(&mut self, _buf: &[u8]) -> bool {
            // 永远 pending：和"卡住的 socket 写"同构
            std::future::pending::<()>().await;
            false
        }
        async fn close(&mut self) {}
    }

    /// 把写出去的东西记下来，用来验证"入队后按序真的写出去了"。
    struct RecordingWriter {
        frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
    }

    #[async_trait]
    impl NetWriter for RecordingWriter {
        async fn send(&mut self, buf: &[u8]) -> bool {
            self.frames.lock().unwrap().push(buf.to_vec());
            true
        }
        async fn close(&mut self) {}
    }

    fn reg(name: &str) -> GateHubService {
        GateHubService::RegServer(RegServer::new(name.to_string(), "hub".to_string()))
    }

    fn decode(bytes: &[u8]) -> GateHubService {
        let mut t = TBufferChannel::with_capacity(bytes.len(), 0);
        let _ = t.set_readable_bytes(bytes);
        let mut i = thrift::protocol::TCompactInputProtocol::new(t);
        GateHubService::read_from_in_protocol(&mut i).expect("frame should decode")
    }

    /// H-B 的核心：`send_gate_msg` **不许等 socket 写**。
    ///
    /// 它是 Python 主线程持 GIL + 持 `HubServer` 锁调进来的，等一次写 = 一个不读包的对端
    /// 冻住整个 hub 进程。
    #[tokio::test]
    async fn send_gate_msg_does_not_wait_for_socket() {
        let wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(StuckWriter)));
        let proxy = Arc::new(Mutex::new(GateProxy::new(wr)));

        let r = tokio::time::timeout(Duration::from_millis(200), async move {
            let mut p = proxy.as_ref().lock().await;
            p.send_gate_msg(reg("h")).await
        })
        .await;
        let ok = r.expect("send_gate_msg 必须立刻返回（只入队，不等 socket）");
        assert!(ok, "入队成功应当返回 true");
    }

    /// 队列满了 = 这个对端废了：`send_gate_msg` 必须返回 false（`flush_*` 靠这个判死连接）。
    #[tokio::test]
    async fn send_gate_msg_returns_false_when_queue_full() {
        let wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(StuckWriter)));
        let proxy = Arc::new(Mutex::new(GateProxy::new(wr)));

        let mut p = proxy.as_ref().lock().await;
        // 写不出去 → 队列只进不出，塞满 SEND_QUEUE_CAPACITY 之后就该 false
        let mut rejected = 0;
        for _ in 0..(net::SEND_QUEUE_CAPACITY + 8) {
            if !p.send_gate_msg(reg("h")).await {
                rejected += 1;
            }
        }
        assert!(rejected > 0, "队列必须是有界的：塞满之后要返回 false");
    }

    /// 入队之后要按序真的写出去（队列不能丢包、不能乱序）。
    #[tokio::test]
    async fn send_gate_msg_enqueues_in_order_and_writer_drains() {
        let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
        let wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(RecordingWriter { frames: frames.clone() })));
        let proxy = Arc::new(Mutex::new(GateProxy::new(wr)));

        for name in ["a", "b", "c"] {
            let mut p = proxy.as_ref().lock().await;
            assert!(p.send_gate_msg(reg(name)).await, "入队 should succeed");
        }

        // 等 writer task 把三帧写完
        let ok = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if frames.lock().unwrap().len() >= 3 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        ok.expect("writer task 应当把队列冲干净");

        let got: Vec<String> = frames
            .lock()
            .unwrap()
            .iter()
            .map(|bytes| match decode(bytes) {
                GateHubService::RegServer(ev) => ev.name.unwrap(),
                _ => panic!("unexpected frame"),
            })
            .collect();
        assert_eq!(got, vec!["a".to_string(), "b".to_string(), "c".to_string()], "顺序不能乱");
    }
}
