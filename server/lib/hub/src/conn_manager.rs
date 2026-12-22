use std::sync::Arc;
use std::collections::BTreeMap;

use tokio::sync::Mutex;
use tracing::{trace, warn};

use tcp::tcp_connect::TcpConnect;
use close_handle::CloseHandle;
use net::{NetReaderCloseCallback, NetReader, NetWriter};

use crate::hub_service_manager::{ConnProxyReaderCallback, ConnProxyCloseCallback, ConnProxy, ConnCallbackMsgHandle};
use crate::dbproxy_manager::DBProxyProxy;
use crate::hub_proxy_manager::HubProxy;
use crate::gate_proxy_manager::GateProxy;
use crate::hub_service_manager::StdMutex;

pub struct ConnManager {
    hub_name: String,
    locks: BTreeMap<String, String>,
    wrs: BTreeMap<String, Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>>,
    dbproxys: BTreeMap<String, Arc<Mutex<DBProxyProxy>>>,
    connproxys: BTreeMap<String, Arc<Mutex<ConnProxy>>>,
    hubproxys: BTreeMap<String, Arc<Mutex<HubProxy>>>,
    gateproxys: BTreeMap<String, Arc<Mutex<GateProxy>>>
}

impl ConnManager {
    pub fn new(_hub_name: String) -> ConnManager 
    {
        ConnManager {
            hub_name: _hub_name,
            locks: BTreeMap::new(),
            wrs: BTreeMap::new(),
            dbproxys: BTreeMap::new(),
            connproxys: BTreeMap::new(),
            hubproxys: BTreeMap::new(),
            gateproxys: BTreeMap::new()
        }
    }

    pub fn add_lock(&mut self, lock_key: String, value: String) {
        self.locks.insert(lock_key, value);
    }

    pub fn remove_lock(&mut self, lock_key: String) -> String {
        match self.locks.remove(&lock_key) {
            Some(value) => value,
            None => {
                warn!("Lock key '{}' not found in ConnManager", lock_key);
                String::new()
            }
        }
    }

    pub fn get_hub_name(&self) -> String {
        self.hub_name.clone()
    }

    pub async fn add_dbproxy_proxy(&mut self, _proxy: Arc<Mutex<DBProxyProxy>>) {
        let _db = _proxy.as_ref().lock().await;
        self.dbproxys.insert(_db.dbproxy_name.clone(), _proxy.clone());
    }

    pub fn get_dbproxy_proxy(&mut self, _dbproxy_name: &str) -> Option<&Arc<Mutex<DBProxyProxy>>> {
        self.dbproxys.get(_dbproxy_name)
    }

    /// 注册 hub proxy。**同步、只 `insert`**。
    ///
    /// 返回该名字对应的**出站** `ConnProxy`（如果有）。调用方要在**放下 `conn_mgr` 之后**
    /// 自己把它填到那条 ConnProxy 的 `hubproxy` 字段上（见 [`attach_hub_proxy`]）。
    ///
    /// ⚠ 它原来在持有 `conn_mgr` 的情况下去锁 `connproxys[name]`，而 handler 全是
    /// `connproxys[name] → conn_mgr`（`RegServer` / `ClientRequestLogin` /
    /// `ClientRequestService` / `ConnProxyCloseCallback::on_close`）—— 反向锁序 + 不可重入
    /// 的 tokio Mutex，一次"调用方正握着它"就永久卡死（H-A）。
    pub fn add_hub_proxy(&mut self, _name: String, _proxy: Arc<Mutex<HubProxy>>) -> Option<Arc<Mutex<ConnProxy>>> {
        self.hubproxys.insert(_name.clone(), _proxy);
        self.connproxys.get(&_name).cloned()
    }

    pub fn get_hub_proxy(&mut self, _hub_name: &str) -> Option<&Arc<Mutex<HubProxy>>> {
        self.hubproxys.get(_hub_name)
    }

    /// 注册 gate proxy。语义同 [`ConnManager::add_hub_proxy`]：**同步、只 `insert`**，
    /// 返回表里的出站 `ConnProxy`，字段由调用方在锁外补。
    pub fn add_gate_proxy(&mut self, _name: String, _proxy: Arc<Mutex<GateProxy>>) -> Option<Arc<Mutex<ConnProxy>>> {
        self.gateproxys.insert(_name.clone(), _proxy);
        self.connproxys.get(&_name).cloned()
    }

    pub fn get_gate_proxy(&mut self, _gate_name: &str) -> Option<&Arc<Mutex<GateProxy>>> {
        self.gateproxys.get(_gate_name)
    }

    /// 连接断开后回收：按对端名称移除 writer、连接 proxy 及其关联的 hub/gate proxy。
    pub fn remove_conn_proxy(&mut self, name: &String) {
        self.wrs.remove(name);
        self.connproxys.remove(name);
        self.hubproxys.remove(name);
        self.gateproxys.remove(name);
    }
}

/// 建一条到对端的 TCP 连接，并把 writer / ConnProxy 注册进 `ConnManager`。
///
/// ⚠ 关键点：**TCP 建连不在 `ConnManager` 锁里做**。
///   以前 `direct_connect_server` 是 `&mut self` 方法，调用方必须一直持有
///   `Arc<Mutex<ConnManager>>`，于是 `TcpConnect::connect`（最长 5s 超时）期间
///   整个 hub 的所有收发都被堵住 —— 一个没起来的 gate 就能让整个进程卡 5 秒。
///   现在只在"查有没有现成 writer"和"插入新 writer"时短暂持锁。
pub async fn connect_server(
    name: String,
    host: String,
    handle: Arc<StdMutex<ConnCallbackMsgHandle>>,
    conn_mgr: Arc<Mutex<ConnManager>>,
    _close: Arc<Mutex<CloseHandle>>) -> Option<Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>>
{
    trace!("connect_server name:{} host:{}", name, host);

    // 1) 已经有连接：直接复用
    {
        let _conn_mgr = conn_mgr.as_ref().lock().await;
        if let Some(wr) = _conn_mgr.wrs.get(&name) {
            return Some(wr.clone());
        }
    }

    // 2) 建连（不持任何全局锁）
    let (rd, wr) = match TcpConnect::connect(host).await {
        Ok(x) => x,
        Err(e) => {
            warn!("connect_server '{}' failed: {}", name, e);
            return None;
        }
    };

    let _wr_arc: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> =
        Arc::new(Mutex::new(Box::new(wr)));
    let _conn_proxy = Arc::new(Mutex::new(
        ConnProxy::new(_wr_arc.clone(), handle.clone())));

    let _close_cb: Arc<Mutex<Box<dyn NetReaderCloseCallback + Send + 'static>>> =
        Arc::new(Mutex::new(Box::new(ConnProxyCloseCallback::new(
            _conn_proxy.clone(), conn_mgr.clone(), Some(name.clone())))));

    // 3) 注册（并发建连时保留先到的那个，自己的连接丢弃）
    {
        let mut _conn_mgr = conn_mgr.as_ref().lock().await;
        if let Some(existing) = _conn_mgr.wrs.get(&name) {
            return Some(existing.clone());
        }
        _conn_mgr.wrs.insert(name.clone(), _wr_arc.clone());
        _conn_mgr.connproxys.insert(name.clone(), _conn_proxy.clone());
    }

    // 4) 注册完成后再起读循环（read 回调里会用到 conn_mgr / proxy 表）
    let _ = rd.start(
        Arc::new(Mutex::new(Box::new(ConnProxyReaderCallback::new(_conn_proxy)))),
        Some(_close_cb));

    Some(_wr_arc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    use proto::common::RegServer;
    use proto::gate::GateHubService;

    use crate::gate_msg_handle::GateCallbackMsgHandle;
    use crate::gate_proxy_manager::GateProxy;
    use crate::hub_msg_handle::HubCallbackMsgHandle;

    /// H-A 回归：`add_gate_proxy` **不能**去锁表里的那条 `ConnProxy`。
    ///
    /// 它原来是 `conn_mgr → connproxys[name]` 的嵌套加锁，而 handler 全是
    /// `connproxys[name] → conn_mgr`（RegServer / ClientRequestLogin / ClientRequestService /
    /// ConnProxyCloseCallback）—— 方向正好相反。现在只是"调用方正握着它"这种最朴素的场景
    /// 就能卡死：tokio Mutex 不可重入，第二次 lock 会永远等自己。
    #[tokio::test]
    async fn add_gate_proxy_must_not_lock_the_table_entry() {
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let conn_mgr = Arc::new(Mutex::new(ConnManager::new("hub_test".to_string())));
        let msg_handle = ConnCallbackMsgHandle::new(
            "hub_test".to_string(),
            HubCallbackMsgHandle::new(),
            GateCallbackMsgHandle::new(),
            conn_mgr.clone(),
            Arc::new(Mutex::new(CloseHandle::new())),
        );
        let wr = connect_server(
            "gate_test".to_string(),
            addr.to_string(),
            msg_handle,
            conn_mgr.clone(),
            Arc::new(Mutex::new(CloseHandle::new())),
        )
        .await
        .expect("connect_server should succeed");

        // 表里那条出站 ConnProxy，并像调用方那样**先握着它的 guard**
        let cp = {
            let m = conn_mgr.as_ref().lock().await;
            m.connproxys.get("gate_test").cloned().expect("connproxys 里应该有它")
        };
        let _held = cp.as_ref().lock().await;

        let wr_for_attach = wr.clone();
        let r = tokio::time::timeout(Duration::from_millis(300), async {
            let mut m = conn_mgr.as_ref().lock().await;
            m.add_gate_proxy(
                "gate_test".to_string(),
                Arc::new(Mutex::new(GateProxy::new(wr))),
            )
        })
        .await;
        assert!(
            r.is_ok(),
            "H-A: 持着 ConnProxy 的锁调 add_gate_proxy 卡住了 —— 它又去锁了同一把"
        );
        let outbound = r.unwrap();
        assert!(outbound.is_some(), "应当把表里那条出站 ConnProxy 返给调用方");

        // 调用方补字段时：同一条 ConnProxy（ptr_eq）必须跳过，否则又是二次加锁
        let extra = Arc::new(Mutex::new(GateProxy::new(wr_for_attach)));
        let r = tokio::time::timeout(
            Duration::from_millis(300),
            attach_gate_proxy(outbound, Some(&cp), extra),
        )
        .await;
        assert!(
            r.is_ok(),
            "H-A: attach_gate_proxy 遇到调用方正持有的同一条 ConnProxy 必须跳过"
        );
    }

    #[tokio::test]
    async fn connect_server_registers_writer_and_frames_messages() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let conn_mgr = Arc::new(Mutex::new(ConnManager::new("hub_test".to_string())));
        let msg_handle = ConnCallbackMsgHandle::new(
            "hub_test".to_string(),
            HubCallbackMsgHandle::new(),
            GateCallbackMsgHandle::new(),
            conn_mgr.clone(),
            Arc::new(Mutex::new(CloseHandle::new())),
        );

        let wr = connect_server(
            "gate_test".to_string(),
            addr.to_string(),
            msg_handle,
            conn_mgr.clone(),
            Arc::new(Mutex::new(CloseHandle::new())),
        )
        .await
        .expect("connect_server should succeed");

        // 同一个名字再连一次：必须复用已有 writer，而不是再建一条连接
        let wr_again = connect_server(
            "gate_test".to_string(),
            addr.to_string(),
            ConnCallbackMsgHandle::new(
                "hub_test".to_string(),
                HubCallbackMsgHandle::new(),
                GateCallbackMsgHandle::new(),
                conn_mgr.clone(),
                Arc::new(Mutex::new(CloseHandle::new())),
            ),
            conn_mgr.clone(),
            Arc::new(Mutex::new(CloseHandle::new())),
        )
        .await
        .expect("second connect should reuse");
        assert!(Arc::ptr_eq(&wr, &wr_again), "同名连接必须复用同一个 writer");

        // 发一条 thrift 消息：对端应收到"4 字节长度 + 消息体"
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut proxy = GateProxy::new(wr);
        assert!(
            proxy
                .send_gate_msg(GateHubService::RegServer(RegServer::new(
                    "hub_test".to_string(),
                    "hub".to_string()
                )))
                .await
        );

        let mut len_buf = [0u8; 4];
        sock.read_exact(&mut len_buf).await.unwrap();
        let len = u32::from_le_bytes(len_buf) as usize;
        assert!(len > 0, "帧长度应该 > 0");

        let mut body = vec![0u8; len];
        sock.read_exact(&mut body).await.unwrap();
        assert_eq!(body.len(), len);
    }
}

/// 把 hub proxy 记到"表里那条**出站** `ConnProxy`"上。
///
/// ⚠ 必须在**放下 `conn_mgr` 之后**调：`add_hub_proxy` 只做 `insert`（H-A 修的就是它原来
/// 在持有 `conn_mgr` 时去锁这条 ConnProxy）。`held` 是调用方此刻可能正握着 guard 的那条
/// （入站连接）；与目标相同时跳过 —— 同一把 tokio Mutex 二次加锁 = 永久等自己。
pub(crate) async fn attach_hub_proxy(
    outbound: Option<Arc<Mutex<ConnProxy>>>,
    held: Option<&Arc<Mutex<ConnProxy>>>,
    proxy: Arc<Mutex<HubProxy>>,
) {
    let Some(_connproxy) = outbound else { return };
    if let Some(h) = held {
        if Arc::ptr_eq(&_connproxy, h) {
            return;
        }
    }
    _connproxy.as_ref().lock().await.hubproxy = Some(proxy);
}

/// 同 [`attach_hub_proxy`]，给 gate 用。
pub(crate) async fn attach_gate_proxy(
    outbound: Option<Arc<Mutex<ConnProxy>>>,
    held: Option<&Arc<Mutex<ConnProxy>>>,
    proxy: Arc<Mutex<GateProxy>>,
) {
    let Some(_connproxy) = outbound else { return };
    if let Some(h) = held {
        if Arc::ptr_eq(&_connproxy, h) {
            return;
        }
    }
    _connproxy.as_ref().lock().await.gateproxy = Some(proxy);
}
