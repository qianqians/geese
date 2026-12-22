use std::sync::Arc;

use rand::Rng;
use tokio::sync::Mutex;
use async_trait::async_trait;
use tracing::{error, trace};

use thrift::protocol::{TCompactOutputProtocol, TSerializable};

use net::{NetReaderCallback, NetWriter};
use redis_service::redis_service::{RedisService, create_channel_key};
use close_handle::CloseHandle;
use consul::{ConsulImpl, ServiceInfo};

use proto::dbproxy::{
    DbEvent,
    RegHubEvent
};

use crate::hub_service_manager::StdMutex;
use crate::dbproxy_msg_handle::DBCallbackMsgHandle;
use crate::conn_manager::ConnManager;


pub async fn entry_dbproxy_service(
    _dbproxy_msg_handle: Arc<StdMutex<DBCallbackMsgHandle>>, 
    _conn_mgr: Arc<Mutex<ConnManager>>,
    _redis_mq_service: Arc<Mutex<RedisService>>,
    _consul_impl: Arc<Mutex<ConsulImpl>>,
    _close: Arc<Mutex<CloseHandle>>) -> String
{
    let mut services: Vec<ServiceInfo>;
    {
        let mut _impl = _consul_impl.as_ref().lock().await;
        services = match _impl.services("dbproxy".to_string()).await {
            None => return String::new(),
            Some(s) => s
        };
    }

    // 同 entry_hub_service：查不到实例时 gen_range(0..0) 会 panic，
    // 先判空返回空串，避免 panic 变成 "rust future panicked: unknown error"。
    if services.is_empty() {
        error!("entry_dbproxy_service has no available instance!");
        return String::new();
    }

    loop {
        let mut rng = rand::thread_rng();
        let index = rng.gen_range(0..services.len());
        let service = match services.get(index) {
            None => return String::new(),
            Some(s) => s
        };
        
        let mut _conn_mgr_handle = _conn_mgr.as_ref().lock().await;    
        if let Some(_dbproxy) = _conn_mgr_handle.get_dbproxy_proxy(&service.id) {
            trace!("entry_dbproxy_service dbproxy already exists name:{}", service.id.clone());
            return service.id.clone();
        }
        else {
            let mut _service = _redis_mq_service.as_ref().lock().await;
            if let Ok((rd, wr)) = 
                _service.connect(create_channel_key(service.id.clone())).await 
            {
                let _dbproxy = Arc::new(Mutex::new(
                    DBProxyProxy::new(
                        service.id.clone(), 
                        wr.clone(), 
                        _dbproxy_msg_handle)));

                let mut _rd_ref = rd.as_ref().lock().await;
                let _ = _rd_ref.start(Arc::new(Mutex::new(Box::new(DBProxyReaderCallback::new(_dbproxy.clone())))));

                _conn_mgr_handle.add_dbproxy_proxy(_dbproxy.clone()).await;
                let mut _db_send = _dbproxy.as_ref().lock().await;
                trace!("entry_dbproxy_service _db_send lock!");
                _db_send.send_db_msg(DbEvent::RegHub(RegHubEvent::new(_conn_mgr_handle.get_hub_name()))).await;
                trace!("entry_dbproxy_service send_db_msg done!");
                
                trace!("entry_dbproxy_service new dbproxy name:{}", service.id.clone());
                return service.id.clone();
            }
        }
        services.remove(index);
        if services.len() <= 0 {
            error!("entry_dbproxy_service faild!");
            return String::new();
        }
    }
}

pub struct DBProxyProxy {
    pub dbproxy_name: String,
    msg_handle: Arc<StdMutex<DBCallbackMsgHandle>>,
    /// 序列化用的可复用缓冲（自动扩容，见 net::vec_transport）
    tx_buf: Arc<std::sync::Mutex<Vec<u8>>>,
    /// 每对端一个有界发送队列（语义同 `GateProxy.tx`）：
    /// `send_db_msg` 只 `try_send`，写 Redis 由 writer task 做（那是个**同步 lpush**，
    /// 更不该占着调用方）。
    tx: net::SendQueue,
}

impl DBProxyProxy {
    pub fn new(_name: String, _wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>, _handle: Arc<StdMutex<DBCallbackMsgHandle>>) -> DBProxyProxy {
        let (tx, rx) = net::new_send_channel();
        net::spawn_writer_task(_wr.clone(), rx, "dbproxy proxy".to_string());
        DBProxyProxy {
            dbproxy_name: _name,
            msg_handle: _handle,
            tx_buf: net::vec_transport::new_buf(),
            tx,
        }
    }

    pub fn get_msg_handle(&mut self) -> Arc<StdMutex<DBCallbackMsgHandle>> {
        self.msg_handle.clone()
    }

    pub async fn send_db_msg(&mut self, msg: DbEvent) -> bool {
        trace!("DBProxyProxy send_db_msg begin!");
        // 复用缓冲 + 自动扩容：**原来每条消息预分配 16MB**（DB_THRIFT_BUFFER_CAPACITY），
        // 而且超过容量会被静默截断。现在按实际大小增长，稳态零分配。
        let tx_buf = self.tx_buf.clone();
        let tx = self.tx.clone();
        net::send_bytes(&tx, &tx_buf, |transport| {
            let mut o_prot = TCompactOutputProtocol::new(transport);
            match DbEvent::write_to_out_protocol(&msg, &mut o_prot) {
                Ok(_) => true,
                Err(e) => {
                    error!("Failed to serialize Thrift message in send_db_msg: {}", e);
                    false
                }
            }
        })
    }
}

pub struct DBProxyReaderCallback {
    dbproxy: Arc<Mutex<DBProxyProxy>>
}

#[async_trait]
impl NetReaderCallback for DBProxyReaderCallback {
    async fn cb(&mut self, data:Vec<u8>) {
        DBCallbackMsgHandle::on_event(self.dbproxy.clone(), data).await
    }
}

impl DBProxyReaderCallback {
    pub fn new(_dbproxy: Arc<Mutex<DBProxyProxy>>) -> DBProxyReaderCallback {
        DBProxyReaderCallback {
            dbproxy: _dbproxy
        }
    }
}

