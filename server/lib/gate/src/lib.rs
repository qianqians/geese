use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tokio::sync::Mutex;
use tokio::time::interval;
use tracing::info;

use tcp::tcp_server::TcpServer;
use wss::wss_server::WSSServer;
use redis_service::redis_service::{RedisService, create_host_cache_key};
use close_handle::CloseHandle;
use health::HealthHandle;
use consul::ConsulImpl;
use time::OffsetTime;

mod client_proxy_manager;
mod hub_proxy_manager;
mod compact_input;
#[cfg(test)]
mod lock_order_test;
mod conn_manager;
mod hub_msg_handle;
mod client_msg_handle;
mod entity_manager;

use crate::hub_proxy_manager::HubProxyManager;
use crate::conn_manager::ConnManager;
use crate::hub_msg_handle::GateHubMsgHandle;
use crate::client_msg_handle::GateClientMsgHandle;
use crate::client_proxy_manager::{
    TcpClientProxyManager, 
    WSSClientProxyManager
};

#[derive(Deserialize, Serialize, Debug)]
pub struct WSSCfg {
    client_wss_port: u16,
    client_wss_pfx: String,
    client_wss_password: String
}

impl WSSCfg {
    pub fn new(_port: u16, _pfx: String, _password: String) -> WSSCfg {
        WSSCfg {
            client_wss_port: _port,
            client_wss_pfx: _pfx,
            client_wss_password: _password
        }
    }
}

/// 等 close 信号。`CloseHandle` 只有一个 `AtomicBool`、没有 watch 通道，只能轮询；
/// 100ms 粒度足够让退出不被 10s 的心跳间隔拖住。
async fn wait_close(close: Arc<Mutex<CloseHandle>>) {
    loop {
        {
            let _c = close.as_ref().lock().await;
            if _c.is_closed() {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// 客户端心跳巡检 + gate host cache 续期（10s 一轮）。
///
/// `redis` 为 `Option` 只为可测：单测不想为了一条"能不能退出"的断言去起真 redis
/// （`RedisService::new` 会真连一次）；生产路径永远传 `Some`。
async fn start_conn_heartbeats_poll(conn_mgr: Arc<Mutex<ConnManager>>,
                                    redis: Option<Arc<Mutex<RedisService>>>,
                                    close: Arc<Mutex<CloseHandle>>,
                                    gate_name: String,
                                    gate_hub_host: String) {
    let mut interval = interval(Duration::from_secs(10));
    loop {
        // ⚠ 必须能**退出**：主循环停了之后 `GateServer::join()` 会 await 这个任务（`heartbeats_join`）。
        //   原来是裸 `interval.tick().await`，close 了也照样转 —— `join()` 永不返回，
        //   consul 注销和 `gate exit!` 全都执行不到（环 5）。
        //   用 select 而不是"每轮开头查一下 is_closed"：心跳间隔 10s，只查开头会让退出最多等 10s。
        tokio::select! {
            _ = interval.tick() => {}
            _ = wait_close(close.clone()) => {
                info!("gate heartbeats poll exit (close)");
                return;
            }
        }

        // ⚠ 必须**周期性**续期 gate 自己的 host cache（`<gate>:host`）。
        //   原来只在 `GateServer::new` 里写一次、TTL 10 秒 —— 10 秒后这个 key 就没了，
        //   之后任何 hub 想**新建**一条到 gate 的连接都会拿到空串：
        //   `entry_gate_service` 打一行 "has no host cache, skip connect" 然后直接失败。
        //   线上表现：场景服永远建不起到 gate 的通道 → 实体一直发不出去 →
        //   客户端 select 回 ok 却永远拿不到自己的实体（要重选很多次也不行）。
        //   写 30s TTL、每 10 秒续一次，留足余量，gate 挂掉时 key 也会自然过期。
        if let Some(_redis) = redis.as_ref() {
            let mut _r = _redis.as_ref().lock().await;
            if let Err(e) = _r.set(create_host_cache_key(gate_name.clone()),
                                  gate_hub_host.clone(), 30, None).await {
                tracing::error!("gate host cache refresh faild: {}", e);
            }
        }

        // 第一步：只在锁内拍快照，判心跳在锁外（不再持全局锁逐条锁连接：那是
        // `conn_mgr ↔ client` ABBA 的一半，见 gate-deadlock-review.md D3）
        let now = {
            let mgr = conn_mgr.lock().await;
            mgr.get_utc_unix_time_with_offset().await
        };
        let stale = conn_manager::collect_stale_clients(&conn_mgr, now).await;

        // 第二步：逐个关闭。每次只短暂持锁，中间留给登录/断开/主循环抢锁的机会。
        // （原来是把整段"关连接 + 通知 hub"都放在一把锁里，一个慢 hub 就堵死全服。）
        for id in stale.iter() {
            let mut mgr = conn_mgr.lock().await;
            mgr.close_stale_client(id).await;
        }
    }
}

pub struct GateServer {
    tcp_server: TcpServer,
    client_server: Option<TcpServer>,
    ws_server: Option<WSSServer>,
    wss_server: Option<WSSServer>,
    conn_mgr: Arc<Mutex<ConnManager>>,
    health: Arc<Mutex<HealthHandle>>,
    offset_time: Arc<Mutex<OffsetTime>>,
    heartbeats_join: JoinHandle<()>,
    close: Arc<Mutex<CloseHandle>>
}

impl GateServer {
    pub async fn new(
        gate_name: String,
        gate_hub_host: String,
        redis_url: String,
        client_tcp_host: Option<String>, 
        client_ws_host: Option<String>, 
        client_wss_cfg: Option<WSSCfg>, 
        consul_impl: Arc<Mutex<ConsulImpl>>,
        health_handle: Arc<Mutex<HealthHandle>>) -> Result<GateServer, Box<dyn std::error::Error>> 
    {
        let offset_time = Arc::new(Mutex::new(OffsetTime::new()));

        let _hub_handle = GateHubMsgHandle::new();
        let _client_handle = GateClientMsgHandle::new(offset_time.clone());
        let _close = Arc::new(Mutex::new(CloseHandle::new()));
        
        let _conn_mgr = Arc::new(Mutex::new(ConnManager::new(
            gate_name.clone(), gate_hub_host.clone(), _hub_handle, _client_handle, consul_impl, offset_time.clone(), _close.clone())));
        let _conn_mgr_clone = _conn_mgr.clone();

        let _redis_service = Arc::new(Mutex::new(RedisService::new(
            redis_url, gate_name.clone()).await?));
        {
            let mut _conn_mgr_handle = _conn_mgr.as_ref().lock().await;
            _conn_mgr_handle.set_redis_service(_redis_service.clone());
        }

        let _tcp_s = TcpServer::listen(gate_hub_host.clone(), _close.clone(),
            HubProxyManager::new(_conn_mgr_clone.clone())).await?;
        let _client_s = match client_tcp_host {
            None => None,
            Some(_host) => Some(TcpServer::listen(_host, _close.clone(),
                TcpClientProxyManager::new(_conn_mgr_clone.clone())).await?)
        };
        let _ws_s = match client_ws_host {
            None => None,
            Some(_host) => Some(WSSServer::listen_ws(_host, _close.clone(),
                WSSClientProxyManager::new(_conn_mgr_clone.clone())).await?)
        };
        let _wss_s = match client_wss_cfg {
            None => None,
            Some(_cfg) => {
                let client_wss_host = format!("0.0.0.0:{}", _cfg.client_wss_port);
                Some(WSSServer::listen_wss(
                    client_wss_host, 
                    _cfg.client_wss_pfx,
                    _cfg.client_wss_password,
                    _close.clone(),
                    WSSClientProxyManager::new(_conn_mgr_clone.clone())).await?)
            }
        };

        let _rs = _redis_service.clone();
        {
            let mut _r = _rs.as_ref().lock().await;
            // 30s TTL（每 10s 由 start_conn_heartbeats_poll 续期）：只写一次 + 10s TTL
            // 会让 gate 在启动 10 秒后就“从 host cache 里消失”，见那个函数的说明。
            let _ = _r.set(create_host_cache_key(gate_name.clone()), gate_hub_host.clone(), 30, None).await;
        }

        let conn_mgr_clone_for_poll = _conn_mgr_clone.clone();
        let _redis_for_poll = _redis_service.clone();
        let _gate_name_for_poll = gate_name.clone();
        let _gate_host_for_poll = gate_hub_host.clone();
        let _close_for_poll = _close.clone();
        let _join = tokio::spawn(async move {
            start_conn_heartbeats_poll(conn_mgr_clone_for_poll, Some(_redis_for_poll),
                                       _close_for_poll,
                                       _gate_name_for_poll, _gate_host_for_poll).await;
        });

        Ok(GateServer {
            tcp_server: _tcp_s,
            client_server: _client_s,
            ws_server: _ws_s,
            wss_server: _wss_s,
            conn_mgr: _conn_mgr_clone,
            health: health_handle,
            offset_time: offset_time,
            heartbeats_join: _join,
            close: _close
        })
    }

    pub async fn get_utc_unix_time_with_offset(&self) -> i64{
        let offset_time_impl = self.offset_time.as_ref().lock().await;
        offset_time_impl.utc_unix_time_with_offset()
    }

    pub async fn run(&mut self) {
        // 计时一律用**单调时钟** Instant：不受 NTP 校时 / 时区切换影响，
        // 并且不用为了取时间反复锁 offset_time（原来一帧要锁 3 次 async mutex）。
        // offset_time 只服务于"游戏内时间"（日志时间戳、业务计时），不参与限帧。
        loop {
            // 每轮心跳：表示“主循环仍在正常运转”。
            {
                let mut _health = self.health.as_ref().lock().await;
                _health.heartbeat();
            }

            let begin = std::time::Instant::now();
            
            let hub_msg_handle:Option<Arc<Mutex<GateHubMsgHandle>>>;
            let client_msg_handle: Option<Arc<Mutex<GateClientMsgHandle>>>;
            {
                let mut _h = self.conn_mgr.as_ref().lock().await;
                hub_msg_handle = Some(_h.get_hub_msg_handle());
                client_msg_handle = Some(_h.get_client_msg_handle());
            }
            if let Some(_handle) = hub_msg_handle {
                let mut _handle_l = _handle.as_ref().lock().await;
                _handle_l.poll().await;
            }
            if let Some(_handle) = client_msg_handle {
                let mut _handle_l = _handle.as_ref().lock().await;
                _handle_l.poll().await;
            }

            let tick = begin.elapsed().as_millis() as u64;

            let _c_ref = self.close.as_ref().lock().await;
            if _c_ref.is_closed() {
                break;
            }

            if tick < 10 {
                // 转发粒度必须**小于**上游发包间隔，否则两条位置包会落进同一个 poll：
                // 一起被 deque 出去 → 客户端先收两包、再空 33ms，表现就是一顿一顿 + 回拉。
                // 之前是 33ms：服务端 30Hz(33ms) 时刚好踩线，50ms/80ms 反而正常，
                // 这个“50ms OK、30ms 不行”的阈值就是这么来的。
                // 但 sleep(0) 等于不让出 CPU（每轮空转占满一个核心，P2-2），至少让出 2ms。
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
    }

    pub async fn close(&self) {
        info!("start close!");

        let mut _c_handle = self.close.as_ref().lock().await;
        _c_handle.close();
    }

    pub async fn join(self) {
        info!("await work done!");

        // `gate_main` 先 `run().await` 直到关闭信号退出，再调用 `join().await`；
        // 这里再 run 一次会重新进入主循环并越过关闭信号（P2-2）。
        self.tcp_server.join().await;
        if let Some(client_server) = self.client_server {
            let _ = client_server.join().await;
        }
        if let Some(ws_server) = self.ws_server {
            let _ = ws_server.join().await;
        }
        if let Some(wss_server) = self.wss_server {
            let _ = wss_server.join().await;
        }

        let _ = self.heartbeats_join.await;

        info!("work done!");
    }

}