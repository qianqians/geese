use std::sync::{Arc, Weak};

use tokio::sync::Mutex;
use tracing::{error, trace, warn};

use thrift::protocol::{TCompactOutputProtocol, TSerializable};
use async_trait::async_trait;

use proto::hub::HubService;

use net::{NetReaderCallback, NetReaderCloseCallback, NetReader, NetWriter};
use tcp::tcp_socket::{TcpReader, TcpWriter};
use tcp::tcp_server::TcpListenCallback;

use crate::conn_manager::ConnManager;
use crate::hub_msg_handle::GateHubMsgHandle;

pub struct HubProxy {
    pub name: Option<String>,
    wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
    /// 全局连接表。**弱引用**：`ConnManager.hubs` 已经强持有本对象，这里再存 `Arc`
    /// 就是 `ConnManager ↔ HubProxy` 的强引用环（"摘表 ≠ 释放"，且半开 socket 不回收）。
    /// `lock_order_test.rs` 的 c2 用例守这个不变量。
    conn_mgr: Weak<Mutex<ConnManager>>,
    /// 序列化用的可复用缓冲（自动扩容，见 net::vec_transport）
    tx_buf: Arc<std::sync::Mutex<Vec<u8>>>
}

impl HubProxy {
    pub fn new(_wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>, _conn_mgr: Arc<Mutex<ConnManager>>) -> HubProxy {
        HubProxy {
            name: None,
            wr: _wr,
            conn_mgr: Arc::downgrade(&_conn_mgr),
            tx_buf: net::vec_transport::new_buf()
        }
    }

    pub async fn set_hub_info(p: Arc<Mutex<HubProxy>>, name: String) {
        let _p_clone = p.clone();
        let _name_clone = name.clone();

        let _conn_mgr_arc: Arc<Mutex<ConnManager>>;
        {
            let mut _p = p.as_ref().lock().await;
            _p.name = Some(name);
            match _p.conn_mgr.upgrade() {
                Some(cm) => _conn_mgr_arc = cm,
                None => {
                    // ConnManager 已经没了（进程正在退出）：只记名字，不再注册
                    error!("set_hub_info: ConnManager is gone, skip add_hub_proxy {}", _name_clone);
                    return;
                }
            }
        }

        let mut _conn_mgr = _conn_mgr_arc.as_ref().lock().await;
        _conn_mgr.add_hub_proxy(_name_clone, _p_clone).await;
    }

    pub fn get_hub_name(&self) -> String {
        self.name.as_ref().unwrap().clone()
    }

    /// 取全局连接表的句柄。`None` = `ConnManager` 已经没了（进程在退出），调用方当作
    /// 事件作废直接返回，**不要 panic**。
    pub fn get_conn_mgr(&mut self) -> Option<Arc<Mutex<ConnManager>>> {
        self.conn_mgr.upgrade()
    }

    /// 关掉这条 hub 连接的写半边（幂等：重复 close 无害）。
    ///
    /// 有超时上限 —— 调用方（`ConnManager::close_hub_proxy`）是持着 `conn_mgr` 调的。
    pub async fn close(&mut self) {
        let mut _wr = self.wr.as_ref().lock().await;
        if tokio::time::timeout(crate::conn_manager::CLOSE_TIMEOUT, _wr.close()).await.is_err() {
            warn!("HubProxy close timeout");
        }
    }

    pub async fn send_hub_msg(&mut self, msg: HubService) -> bool {
        let tx_buf = self.tx_buf.clone();
        net::vec_transport::send_via_buffer(&self.wr, &tx_buf, |transport| {
            let mut o_prot = TCompactOutputProtocol::new(transport);
            match HubService::write_to_out_protocol(&msg, &mut o_prot) {
                Ok(_) => true,
                Err(e) => {
                    error!("send_hub_msg serialize error {}", e);
                    false
                }
            }
        }).await
    }
}

pub struct HubReaderCallback {
    hubproxy: Arc<Mutex<HubProxy>>,
    hub_msg_handle: Arc<Mutex<GateHubMsgHandle>>,
}

#[async_trait]
impl NetReaderCallback for HubReaderCallback {
    async fn cb(&mut self, data:Vec<u8>) {
        trace!("HubReaderCallback cb!");
        let mut _handle = self.hub_msg_handle.as_ref().lock().await;
        trace!("HubReaderCallback cb hub_msg_handle get lock!");
        _handle.on_event(self.hubproxy.clone(), data).await;
        trace!("HubReaderCallback cb hub_msg_handle on_event!");
    }
}

impl HubReaderCallback {
    pub fn new(_hubproxy: Arc<Mutex<HubProxy>>, _hub_msg_handle: Arc<Mutex<GateHubMsgHandle>>) -> HubReaderCallback {
        HubReaderCallback {
            hubproxy: _hubproxy,
            hub_msg_handle: _hub_msg_handle
        }
    }

}

pub struct HubProxyCloseCallback {
    hubproxy: Arc<Mutex<HubProxy>>,
}

impl HubProxyCloseCallback {
    pub fn new(_hubproxy: Arc<Mutex<HubProxy>>) -> HubProxyCloseCallback {
        HubProxyCloseCallback {
            hubproxy: _hubproxy
        }
    }
}

#[async_trait]
impl NetReaderCloseCallback for HubProxyCloseCallback {
    async fn on_close(&mut self) {
        let conn_mgr: Option<Arc<Mutex<ConnManager>>>;
        let name: Option<String>;
        {
            let mut _hub = self.hubproxy.as_ref().lock().await;
            conn_mgr = _hub.conn_mgr.upgrade();
            name = _hub.name.clone();
            let mut _wr = _hub.wr.as_ref().lock().await;
            _wr.close().await;
        }
        // 顺序仍是：hub 锁先放 → 再锁 conn_mgr（与 gate 其余地方同一个锁序）
        if let (Some(n), Some(conn_mgr)) = (name, conn_mgr) {
            let mut _conn_mgr = conn_mgr.as_ref().lock().await;
            _conn_mgr.close_hub_proxy(&n).await;
        }
    }
}

pub struct HubProxyManager {
    conn_mgr: Arc<Mutex<ConnManager>>,
}

#[async_trait]
impl TcpListenCallback for HubProxyManager {
    async fn cb(&mut self, rd: TcpReader, wr: TcpWriter){
        let _wr_arc: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> = Arc::new(Mutex::new(Box::new(wr)));
        let _wr_arc_clone = _wr_arc.clone();
        
        let _hubproxy = Arc::new(Mutex::new(HubProxy::new(_wr_arc, self.conn_mgr.clone())));
        
        let mut _conn_mgr = self.conn_mgr.as_ref().lock().await;
        let _hub_msg_handle = _conn_mgr.get_hub_msg_handle();

        let _close_cb: Arc<Mutex<Box<dyn NetReaderCloseCallback + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(HubProxyCloseCallback::new(_hubproxy.clone()))));
        let _ = rd.start(Arc::new(Mutex::new(Box::new(HubReaderCallback::new(_hubproxy.clone(), _hub_msg_handle)))), Some(_close_cb));
    }
}

impl HubProxyManager {
    pub fn new(_conn_mgr: Arc<Mutex<ConnManager>>) -> Arc<Mutex<Box<dyn TcpListenCallback + Send + 'static>>> {
        Arc::new(Mutex::new(Box::new(HubProxyManager {
            conn_mgr: _conn_mgr,
        })))
    }
}