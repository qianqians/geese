use std::collections::BTreeMap;
use std::sync::Arc;

use tokio::sync::Mutex;

use close_handle::CloseHandle;
use consul::ConsulImpl;
use redis_service::redis_service::RedisService;
use time::OffsetTime;

use proto::hub::{ClientDisconnnect, HubService};
use tracing::{info, trace};

use crate::client_msg_handle::GateClientMsgHandle;
use crate::client_proxy_manager::ClientProxy;
use crate::entity_manager::{Entity, EntityManager};
use crate::hub_msg_handle::GateHubMsgHandle;
use crate::hub_proxy_manager::HubProxy;

/// `close_client` / `close_hub_proxy` 里关 socket 的上限：调用方持着 `conn_mgr`，
/// 不能被一个卡死的 writer 拖住。
pub(crate) const CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

pub struct ConnManager {
    offset_time: Arc<Mutex<OffsetTime>>,
    gate_name: String,
    gate_host: String,
    redis_service: Option<Arc<Mutex<RedisService>>>,
    locks: BTreeMap<String, String>,
    hubs: BTreeMap<String, Arc<Mutex<HubProxy>>>,
    hub_msg_handle: Arc<Mutex<GateHubMsgHandle>>,
    clients: BTreeMap<String, Arc<Mutex<ClientProxy>>>,
    client_msg_handle: Arc<Mutex<GateClientMsgHandle>>,
    entities: EntityManager,
    consul_impl: Arc<Mutex<ConsulImpl>>,
    close: Arc<Mutex<CloseHandle>>,
}

impl ConnManager {
    pub fn new(
        _gate_name: String,
        _gate_host: String,
        _hub_handle: Arc<Mutex<GateHubMsgHandle>>,
        _client_handle: Arc<Mutex<GateClientMsgHandle>>,
        _consul_impl: Arc<Mutex<ConsulImpl>>,
        _offset_time: Arc<Mutex<OffsetTime>>,
        _close: Arc<Mutex<CloseHandle>>,
    ) -> ConnManager {
        ConnManager {
            gate_name: _gate_name,
            gate_host: _gate_host,
            redis_service: None,
            locks: BTreeMap::new(),
            hubs: BTreeMap::new(),
            hub_msg_handle: _hub_handle,
            clients: BTreeMap::new(),
            client_msg_handle: _client_handle,
            entities: EntityManager::new(),
            consul_impl: _consul_impl,
            offset_time: _offset_time,
            close: _close,
        }
    }

    pub fn add_lock(&mut self, lock_key: String, value: String) {
        trace!(
            "ConnManager add_lock lock_key:{} value:{}!",
            lock_key, value
        );
        self.locks.insert(lock_key, value);
    }

    pub fn remove_lock(&mut self, lock_key: String) -> Option<String> {
        trace!("ConnManager remove_lock lock_key:{}!", lock_key);
        return self.locks.remove(&lock_key).clone();
    }

    pub fn get_consul_impl(&self) -> Arc<Mutex<ConsulImpl>> {
        self.consul_impl.clone()
    }

    pub fn set_redis_service(&mut self, _service: Arc<Mutex<RedisService>>) {
        self.redis_service = Some(_service)
    }

    pub fn get_redis_service(&self) -> Arc<Mutex<RedisService>> {
        self.redis_service.clone().unwrap()
    }

    pub fn get_close_handle(&self) -> Arc<Mutex<CloseHandle>> {
        self.close.clone()
    }

    pub fn get_gate_name(&self) -> String {
        self.gate_name.clone()
    }

    pub fn get_gate_host(&self) -> String {
        self.gate_host.clone()
    }

    pub fn update_entity(&mut self, e: Entity) {
        self.entities.update_entity(e)
    }

    pub fn get_entity_mut(&mut self, entity_id: &String) -> Option<&mut Entity> {
        self.entities.get_entity_mut(entity_id)
    }

    pub fn get_entity(&self, entity_id: &String) -> Option<&Entity> {
        self.entities.get_entity(entity_id)
    }

    pub fn delete_entity(&mut self, entity_id: &String) -> Option<Entity> {
        self.entities.delete_entity(entity_id)
    }

    /// 迁移落地：把实体在迁移期间缓存的调用补发给新 hub，并把归属切到新 hub、清掉迁移态。
    ///
    /// ⚠ 全程在**已经持有的 `&mut self`** 上做，不许再 `lock()` 自己一次：
    ///   原来这个 flush 写在 `Entity::do_cache_msg` 里，缓存项自带 conn_mgr 的 clone，
    ///   一 `lock()` 就是永远等自己（tokio Mutex 不可重入）—— 切图/顶号的迁移落地会把
    ///   整个 gate 主循环挂死。
    ///
    /// 锁序：`conn_mgr → hub`（与 `close_stale_client` 同方向）。
    pub async fn migrate_entity_complete(&mut self, entity_id: &String, hub_name: String) {
        let msgs = match self.entities.get_entity_mut(entity_id) {
            None => return,
            Some(e) => {
                e.set_hub_name(hub_name.clone());
                e.set_is_migrate(false);
                e.take_cache_msg()
            }
        };
        if msgs.is_empty() {
            return;
        }

        let mut delete_hub_name: Option<String> = None;
        for msg in msgs {
            if let Some(_hub_arc) = self.hubs.get(&hub_name) {
                let mut _hub = _hub_arc.as_ref().lock().await;
                if !_hub.send_hub_msg(msg).await {
                    delete_hub_name = Some(hub_name.clone());
                    break;
                }
            }
        }
        if let Some(name) = delete_hub_name {
            self.close_hub_proxy(&name).await;
        }
    }

    pub async fn add_client_proxy(&mut self, proxy: Arc<Mutex<ClientProxy>>) {
        let _clientproxy = proxy.clone();
        let _client = proxy.as_ref().lock().await;
        let conn_id = _client.get_conn_id().clone();
        self.clients.insert(conn_id.clone(), _clientproxy);
        trace!("add_client_proxy conn_id:{}", conn_id);
    }

    pub fn get_client_proxy(&self, conn_id: &String) -> Option<&Arc<Mutex<ClientProxy>>> {
        self.clients.get(conn_id)
    }

    pub fn get_client_msg_handle(&self) -> Arc<Mutex<GateClientMsgHandle>> {
        self.client_msg_handle.clone()
    }

    pub fn get_all_client_proxy(&mut self) -> Vec<Arc<Mutex<ClientProxy>>> {
        // 不复制整张 HashMap：只要 values 的 Arc 克隆（原来 self.clients.clone() 会分配一个新表）
        self.clients.values().cloned().collect()
    }

    pub async fn add_hub_proxy(&mut self, name: String, proxy: Arc<Mutex<HubProxy>>) {
        let _hubproxy = proxy.clone();
        let _hub = proxy.as_ref().lock().await;
        self.hubs.insert(name, _hubproxy);
    }

    pub fn get_hub_proxy(&self, name: &String) -> Option<&Arc<Mutex<HubProxy>>> {
        self.hubs.get(name)
    }

    /// 回收一条 hub 连接：**摘表 + 关 socket**。
    ///
    /// 所有"这条 hub 废了"的路径（发送失败、读线程结束）都必须走这里。以前的
    /// `delete_hub_proxy` 只 `hubs.remove()`，而 `ClientProxy.hub_proxies` 那时是强引用 ——
    /// 于是 hub 对象（含 `wr` ＝ socket 写半边）会被每个在线客户端继续钉住，socket 不 close
    /// 也不释放，直到最后一个客户端断开（环 3）。现在两边都改了：
    /// `hub_proxies` 用 `Weak`、摘表时 `wr.close()`。`lock_order_test.rs` 的 f1/f2 守这条。
    ///
    /// ⚠ 调用方**不能持着这个 `HubProxy` 的锁**调它（里面会再锁一次去 close）。
    pub async fn close_hub_proxy(&mut self, name: &String) {
        if let Some(hub) = self.hubs.remove(name) {
            let mut _h = hub.as_ref().lock().await;
            _h.close().await;
        }
    }

    pub fn get_hub_msg_handle(&self) -> Arc<Mutex<GateHubMsgHandle>> {
        self.hub_msg_handle.clone()
    }

    /// 回收一条连接：**摘表 + 关 socket + 收掉读线程**。
    ///
    /// 所有"这条连接废了"的路径（发送失败、心跳超时、被踢、断线回调）**必须**走这里。
    /// 以前还有另一个只 `clients.remove()` 的 `delete_client_proxy`，12 个调用点都用它 ——
    /// 结果读线程还持有 `Arc<ClientProxy>`、`tx` 不 drop、writer 任务不退、socket 写半边
    /// 永远不关（半开连接，表里却已经没有这条连接）。`lock_order_test.rs` 的 e1/e2 用例守这条。
    ///
    /// ⚠ 关 socket 最多等 [`CLOSE_TIMEOUT`]：调用方（gate 主循环、`do_call_client_ntf` 20Hz 扇出）
    ///   是持着 `conn_mgr` 调的，一个卡死的 writer 任务（它自己最长占着 `wr` 2 秒）不能把全服拖住。
    ///   超时就放它自己去 Drop（`tx` 已随表项一起 drop，writer 任务会自然退出）。
    pub async fn close_client(&mut self, conn_id: &String) {
        let closed = if let Some(client) = self.clients.remove(conn_id) {
            let _c = client.as_ref().lock().await;
            {
                let mut _wr = _c.wr.as_ref().lock().await;
                if tokio::time::timeout(CLOSE_TIMEOUT, _wr.close())
                    .await
                    .is_err()
                {
                    tracing::warn!("close_client timeout conn:{}", conn_id);
                }
            }
            if let Some(_j) = &_c.join {
                _j.abort();
            }
            true
        } else {
            false
        };

        // ⚠ 通知 hub「这条连接没了」——以前只有心跳超时（`close_stale_client`）会发，
        //   而发送失败 / 读线程断开 / 被踢这些路径调的 `close_client` **不发**。
        //   后果（2026-12-13 现场）：连接被摘掉后心跳巡检再也扫不到它 → 这个
        //   `ClientDisconnnect` **永远不会**补发 → 场景侧那个玩家还绑着死连接，
        //   继续给它发 mob_sync 等 ntf；gate 侧这条实体的 `main_conn_id` 还指着已摘的连接，
        //   于是每 ~320ms 刷两行 "unbind main conn / main_conn_id close_client"，
        //   而这个实体的**所有下行永远发不出去**（客户端一个包都收不到）。
        //
        //   锁序：`conn_mgr → hub`（与 `close_stale_client` 一致）。
        if !closed {
            return;
        }
        if let Some(vec_hub) = self.entities.delete_client(conn_id) {
            let mut invaild_hubs: Vec<String> = Vec::new();
            for hub_name in vec_hub.iter() {
                if let Some(_hub_arc) = self.get_hub_proxy(hub_name) {
                    let mut _hub = _hub_arc.as_ref().lock().await;
                    if !_hub
                        .send_hub_msg(HubService::ClientDisconnnect(ClientDisconnnect::new(
                            conn_id.clone(),
                        )))
                        .await
                    {
                        invaild_hubs.push(hub_name.to_string());
                    }
                }
            }
            for invaild_hub_name in invaild_hubs {
                self.close_hub_proxy(&invaild_hub_name).await;
            }
        }
    }

    pub async fn get_utc_unix_time_with_offset(&self) -> i64 {
        let _offset_time = self.offset_time.as_ref().lock().await;
        _offset_time.utc_unix_time_with_offset()
    }

    /// 关闭一条心跳超时的连接。
    ///
    /// "通知 hub"已经收进 [`close_client`] 里了（所有断开路径统一），这里只留日志 + 转调，
    /// 免得两条路径的通知逻辑以后再走岔。
    pub async fn close_stale_client(&mut self, _client_conn_id: &String) {
        info!("ConnManager poll close_client!");
        self.close_client(_client_conn_id).await;
    }
}

/// 挑出心跳超时的连接。
///
/// ⚠ 锁序：**只在锁内拍快照，逐个判心跳时不再持 `conn_mgr`** —— 以前它是
///   `ConnManager` 的方法，调用方（`lib.rs` 的心跳循环）拿着全局锁，这里再挨个
///   `await` 每条连接的内层锁；而心跳 handler 是反过来的（持 client 去等 conn_mgr）
///   → ABBA，两边一起挂死。现在没有内层锁嵌套。
/// 一条连接多久没收到 `client_call_gate_heartbeats` 就判定掉线（毫秒）。
///
/// 客户端每 3 秒发一条（`ServerSDK/app.ts` 的 `TickGateHeartbeats`，引擎侧 `context.ts` 也挂了
/// 一个 3s 的 `setInterval`），这里留 10 倍余量：手机短暂卡顿 / 切前后台不该被当成掉线。
///
/// ⚠ **它和服务端场景侧的空闲判据是一对**：场景 `helper/const.PLAYER_IDLE_TIMEOUT`(60s) 必须
///   严格大于这个值，否则场景会抢在 `close_client` 发 `ClientDisconnnect` 之前把人静默摘掉
///   （2026-12-13 现场：场景写死 10s，比这里短，玩家切后台 10 秒就被移出场景，客户端回来
///   继续发 move 全被 `unhandle client notify` 丢掉）。
///   回归用例：`server/tests/test_player_idle_timeout.py`。
pub const CLIENT_HEARTBEAT_TIMEOUT_MS: i64 = 30_000;

pub async fn collect_stale_clients(
    conn_mgr: &Arc<Mutex<ConnManager>>,
    now_timetmp: i64,
) -> Vec<String> {
    let clients = {
        let mut mgr = conn_mgr.as_ref().lock().await;
        mgr.get_all_client_proxy()
    };

    let mut stale: Vec<String> = Vec::new();
    for _client_arc in clients.iter() {
        let _client = _client_arc.as_ref().lock().await;
        if (now_timetmp - _client.last_heartbeats_timetmp) < CLIENT_HEARTBEAT_TIMEOUT_MS {
            continue;
        }
        stale.push(_client.conn_id.clone());
    }
    stale
}
