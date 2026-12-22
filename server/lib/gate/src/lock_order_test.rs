//! gate 锁序回归测试。
//!
//! 对应 `.thinkrail/context/gate-deadlock-review.md` 的 3 处死锁：
//!   D1 顶号/踢人：持 `conn_mgr` 时二次 `lock()` 同一把（`tokio::sync::Mutex` 不可重入）
//!   D2 迁移落地：同上（`CacheMigrateMsg` 里存的就是 `conn_mgr` 的 clone）
//!   D3 心跳：`conn_mgr ↔ ClientProxy` ABBA（持 client 等 conn_mgr × 持 conn_mgr 等 client）
//!
//! 每条用例都把"可能挂住的那一段"包进 `tokio::time::timeout`：超时就是回归了。
//!
//! 跑：`cargo test -p gate --config 'profile.test.debug=0'`

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Mutex;

use close_handle::CloseHandle;
use consul::ConsulImpl;
use net::NetWriter;
use time::OffsetTime;

use proto::client::{ClientService, GateCallHeartbeats};
use proto::common::{Msg, RpcErr, RpcRsp};
use proto::gate::{
    ClientCallGateHeartbeats, ClientCallHubErr, ClientCallHubNtf, ClientCallHubRpc,
    ClientCallHubRsp, HubCallClientCreateRemoteEntity, HubCallClientGlobal,
    HubCallKickOffClientComplete, HubCallMigrateEntityComplete,
    HubCallTransferEntityComplete, HubCallWaitMigrateEntity,
};
use proto::hub::{ClientDisconnnect, HubService};

use crate::client_msg_handle::GateClientMsgHandle;
use crate::client_proxy_manager::ClientProxy;
use crate::conn_manager::ConnManager;
use crate::entity_manager::Entity;
use crate::hub_msg_handle::GateHubMsgHandle;
use crate::hub_proxy_manager::HubProxy;

const TIMEOUT: Duration = Duration::from_millis(500);

/// 永远发不出去的 writer（模拟"连接已断"）。
struct DeadWriter;

#[async_trait]
impl NetWriter for DeadWriter {
    async fn send(&mut self, _buf: &[u8]) -> bool {
        false
    }
    async fn close(&mut self) {}
}

/// 发送永远失败、但会**记录 close 有没有被调用**的 writer。
///
/// 用来钉住环 4："连接废了"的路径必须真的 close socket，不能只从表里摘掉。
struct FailingRecordingWriter {
    closed: Arc<AtomicBool>,
}

#[async_trait]
impl NetWriter for FailingRecordingWriter {
    async fn send(&mut self, _buf: &[u8]) -> bool {
        false
    }
    async fn close(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

fn failing_recording_writer(closed: Arc<AtomicBool>) -> Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> {
    Arc::new(Mutex::new(
        Box::new(FailingRecordingWriter { closed }) as Box<dyn NetWriter + Send + 'static>
    ))
}

/// 把写出去的帧记下来（用来验证 gate 有没有给 hub 发 `ClientDisconnnect`）。
struct RecordingWriter {
    /// 用 std Mutex：`NetWriter::send` 是 async，但这里只 push 一下，不需要 await
    frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
}

#[async_trait]
impl NetWriter for RecordingWriter {
    async fn send(&mut self, buf: &[u8]) -> bool {
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).push(buf.to_vec());
        true
    }
    async fn close(&mut self) {}
}

fn recording_writer(frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>>) -> Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> {
    Arc::new(Mutex::new(
        Box::new(RecordingWriter { frames }) as Box<dyn NetWriter + Send + 'static>
    ))
}

/// 正常 writer（发得出去）。
struct OkWriter;

#[async_trait]
impl NetWriter for OkWriter {
    async fn send(&mut self, _buf: &[u8]) -> bool {
        true
    }
    async fn close(&mut self) {}
}

fn dead_writer() -> Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> {
    Arc::new(Mutex::new(Box::new(DeadWriter) as Box<dyn NetWriter + Send + 'static>))
}

fn ok_writer() -> Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> {
    Arc::new(Mutex::new(Box::new(OkWriter) as Box<dyn NetWriter + Send + 'static>))
}

struct Gate {
    conn_mgr: Arc<Mutex<ConnManager>>,
    offset_time: Arc<Mutex<OffsetTime>>,
}

async fn new_gate() -> Gate {
    let offset_time = Arc::new(Mutex::new(OffsetTime::new()));
    let conn_mgr = Arc::new(Mutex::new(ConnManager::new(
        "gate_test".to_string(),
        "127.0.0.1:1".to_string(),
        GateHubMsgHandle::new(),
        GateClientMsgHandle::new(offset_time.clone()),
        Arc::new(Mutex::new(
            ConsulImpl::new("http://127.0.0.1:8500".to_string()).unwrap(),
        )),
        offset_time.clone(),
        Arc::new(Mutex::new(CloseHandle::new())),
    )));
    Gate { conn_mgr, offset_time }
}

impl Gate {
    /// 接一个客户端连接（writer 决定"发得出去/发不出去"），返回 (conn_id, proxy)。
    async fn add_client(
        &self,
        conn_id: &str,
        wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
    ) -> Arc<Mutex<ClientProxy>> {
        let client = Arc::new(Mutex::new(ClientProxy::new(
            conn_id.to_string(),
            wr,
            self.conn_mgr.clone(),
            0,
        )));
        self.conn_mgr.lock().await.add_client_proxy(client.clone()).await;
        client
    }

    /// 接一个 hub（名字要能对上 ClientProxy.hub_proxies 里的 key）。
    async fn add_hub(&self, name: &str) -> Arc<Mutex<HubProxy>> {
        self.add_hub_with(name, ok_writer()).await
    }

    async fn add_hub_with(
        &self,
        name: &str,
        wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
    ) -> Arc<Mutex<HubProxy>> {
        let hub = Arc::new(Mutex::new(HubProxy::new(wr, self.conn_mgr.clone())));
        hub.lock().await.name = Some(name.to_string());
        self.conn_mgr
            .lock()
            .await
            .add_hub_proxy(name.to_string(), hub.clone())
            .await;
        hub
    }
}

// ---------------------------------------------------------------- D1

/// D1：`do_kick_off_client_complete` 必须能在"玩家只归属一个 hub"时走完，
/// 并且真的把连接关掉。
///
/// 修前：`check_hub_kick_off` → `check_all_hub_kick_off` 在持 `conn_mgr` 的情况下再
/// `lock()` 同一把 → 永久挂住（本用例超时）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d1_kick_off_complete_closes_client_without_relocking_conn_mgr() {
    let gate = new_gate().await;
    let client = gate.add_client("conn-1", dead_writer()).await;
    let hub = gate.add_hub("scene").await;
    client
        .lock()
        .await
        .hub_proxies
        .insert("scene".to_string(), Arc::downgrade(&hub));

    let r = tokio::time::timeout(
        TIMEOUT,
        GateHubMsgHandle::do_kick_off_client_complete(
            Arc::downgrade(&hub),
            HubCallKickOffClientComplete::new("conn-1".to_string()),
        ),
    )
    .await;
    assert!(
        r.is_ok(),
        "D1: do_kick_off_client_complete 挂住了 —— 又在持 conn_mgr 时二次 lock 同一把"
    );
    assert!(
        gate.conn_mgr.lock().await.get_client_proxy(&"conn-1".to_string()).is_none(),
        "D1: 最后一个 hub 也完成了 kick off，连接应当被关掉"
    );
}

/// D1 的第二条路径：客户端一个 hub 都没有时，`do_kick_off_client` 也不能二次锁。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d1_kick_off_client_without_hubs_does_not_deadlock() {
    let gate = new_gate().await;
    let _client = gate.add_client("conn-1", dead_writer()).await;
    let hub = gate.add_hub("scene").await;

    let r = tokio::time::timeout(
        TIMEOUT,
        GateHubMsgHandle::do_kick_off_client(
            Arc::downgrade(&hub),
            proto::gate::HubCallKickOffClient::new("conn-1".to_string(), "顶号".to_string()),
        ),
    )
    .await;
    assert!(r.is_ok(), "D1: do_kick_off_client（hub_proxies 为空）挂住了");
}

// ---------------------------------------------------------------- D2

/// D2：实体迁移落地时把缓存的调用 flush 给新 hub，且全程不再二次 `lock()` `conn_mgr`。
///
/// 修前：`do_migrate_entity_complete` 持 `conn_mgr` → `Entity::do_cache_msg` 又 lock 同一个
/// Arc（缓存项里的 `conn_mgr` 就是它的 clone）→ 永久挂住。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d2_migrate_entity_complete_flushes_cache_without_relocking_conn_mgr() {
    let gate = new_gate().await;
    let _hub = gate.add_hub("scene2").await;

    {
        let mut conn_mgr = gate.conn_mgr.lock().await;
        let mut entity = Entity::new(true, "entity-1".to_string(), "scene1".to_string());
        entity.cache_migrate_msg(HubService::ClientDisconnnect(ClientDisconnnect::new(
            "conn-1".to_string(),
        )));
        conn_mgr.update_entity(entity);
    }

    let hub = gate.add_hub("scene2").await;
    let r = tokio::time::timeout(
        TIMEOUT,
        GateHubMsgHandle::do_migrate_entity_complete(
            Arc::downgrade(&hub),
            HubCallMigrateEntityComplete::new("scene2".to_string(), "entity-1".to_string()),
        ),
    )
    .await;
    assert!(
        r.is_ok(),
        "D2: do_migrate_entity_complete 挂住了 —— do_cache_msg 又 lock 了同一把 conn_mgr"
    );

    let conn_mgr = gate.conn_mgr.lock().await;
    let entity = conn_mgr.get_entity(&"entity-1".to_string()).expect("entity 还在表里");
    assert!(!entity.is_migrate(), "D2: 落地后 is_migrate 必须为 false");
    assert_eq!(
        entity.get_hub_name(),
        &"scene2".to_string(),
        "D2: 落地后实体归属改到新 hub"
    );
}

// ---------------------------------------------------------------- D3

/// D3 的一半：心跳发送失败时，**不能**持着 client 锁去等 `conn_mgr`。
///
/// 修前：`do_call_gate_heartbeats` 在 client guard 还活着的时候 `conn_mgr.lock()`；
/// 而心跳巡检 / 断线回调方向相反（conn_mgr → client）→ ABBA，主循环永久卡死。
///
/// 断言方式：测试自己占住 `conn_mgr`，让 handler 卡在它上面，此时 client 锁必须是空的。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d3_heartbeat_failure_releases_client_before_waiting_conn_mgr() {
    let gate = new_gate().await;
    let client = gate.add_client("conn-1", dead_writer()).await;

    // 让 writer task 死掉：后续 send_client_msg 一律返回 false
    let _ = client
        .lock()
        .await
        .send_client_msg(ClientService::Heartbeats(GateCallHeartbeats::new(0)))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let held = gate.conn_mgr.lock().await; // 占住全局锁，handler 会卡在它上面

    let handler_client = client.clone();
    let offset_time = gate.offset_time.clone();
    let handler = tokio::spawn(async move {
        GateClientMsgHandle::do_call_gate_heartbeats(
            Arc::downgrade(&handler_client),
            offset_time,
            ClientCallGateHeartbeats::new(),
        )
        .await;
    });

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        client.try_lock().is_ok(),
        "D3: 心跳发送失败后还持着 client 锁在等 conn_mgr —— ABBA 的一半"
    );

    drop(held);
    tokio::time::timeout(TIMEOUT, handler)
        .await
        .expect("D3: handler 拿到 conn_mgr 之后应当跑完")
        .unwrap();
    assert!(
        gate.conn_mgr
            .lock()
            .await
            .get_client_proxy(&"conn-1".to_string())
            .is_none(),
        "D3: 心跳发不出去的连接应当被摘掉"
    );
}

/// D3 的另一半：心跳巡检逐个判心跳时**不能**持着 `conn_mgr`。
///
/// 修前：`ConnManager::collect_stale_clients(&mut self)` 只能被持锁的调用方调用，
/// 里面再挨个 `await` 连接的内层锁 —— 与上一用例正好相反的方向，两边一交叉就死锁。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d3_stale_scan_does_not_hold_conn_mgr_while_locking_clients() {
    let gate = new_gate().await;
    let client = gate.add_client("conn-1", ok_writer()).await;

    // A：先占住这条连接的 client 锁 400ms
    let a_client = client.clone();
    let a = tokio::spawn(async move {
        let _g = a_client.lock().await;
        tokio::time::sleep(Duration::from_millis(400)).await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    // B：心跳巡检（会卡在 A 占着的 client 锁上）
    let conn_mgr = gate.conn_mgr.clone();
    let b = tokio::spawn(async move {
        crate::conn_manager::collect_stale_clients(&conn_mgr, i64::MAX).await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 关键断言：巡检卡在内层锁上的时候，别人还能拿到全局锁
    let got = tokio::time::timeout(Duration::from_millis(100), gate.conn_mgr.lock()).await;
    assert!(
        got.is_ok(),
        "D3: 心跳巡检持着 conn_mgr 逐条锁连接 —— ABBA 的另一半"
    );
    drop(got);

    let stale = tokio::time::timeout(TIMEOUT, b)
        .await
        .expect("D3: 巡检应当能跑完")
        .unwrap();
    assert_eq!(stale, vec!["conn-1".to_string()], "D3: 超时连接要被挑出来");
    a.abort();
}

// ---------------------------------------------------------------- C: 引用环

/// 环 1：`ConnManager.clients` ↔ `ClientProxy.conn_mgr`。
///
/// 反方向的强引用会让 `Arc` 计数永远多一份、"摘表 ≠ 释放"，而且它是 D1/D3 死锁的共同成因。
/// 断言方式：`ConnManager` 只被测试自己持有时，`strong_count` 必须保持 1。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c1_client_proxy_must_not_pin_conn_mgr() {
    let gate = new_gate().await;
    assert_eq!(Arc::strong_count(&gate.conn_mgr), 1, "前置：只有测试持有 ConnManager");

    let _client = gate.add_client("conn-1", ok_writer()).await;
    assert_eq!(
        Arc::strong_count(&gate.conn_mgr),
        1,
        "ClientProxy 不能持有 conn_mgr 的强引用（环 1：ConnManager.clients ↔ ClientProxy.conn_mgr）"
    );
}

/// 环 2：`ConnManager.hubs` ↔ `HubProxy.conn_mgr`（同一个病）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c2_hub_proxy_must_not_pin_conn_mgr() {
    let gate = new_gate().await;
    assert_eq!(Arc::strong_count(&gate.conn_mgr), 1, "前置：只有测试持有 ConnManager");

    let _hub = gate.add_hub("scene").await;
    assert_eq!(
        Arc::strong_count(&gate.conn_mgr),
        1,
        "HubProxy 不能持有 conn_mgr 的强引用（环 2：ConnManager.hubs ↔ HubProxy.conn_mgr）"
    );
}

/// 环拆掉之后的新边界：`ConnManager` 已经没了（进程正在退出）时，
/// proxy 取不到全局表 → 一律 `None`，handler **当作事件作废直接返回，不能 panic**。
///
/// 这条同时守两件事：① 字段真的是 `Weak`（否则 `ConnManager` 根本不会被释放）；
/// ② 21 个 `let Some(..) = get_conn_mgr() else { return }` 分支真的接住了。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c3_proxy_with_dropped_conn_mgr_degrades_to_none() {
    let gate = new_gate().await;
    let client = gate.add_client("conn-1", dead_writer()).await;
    let hub = gate.add_hub("scene").await;
    client
        .lock()
        .await
        .hub_proxies
        .insert("scene".to_string(), Arc::downgrade(&hub));

    // 让 writer task 死掉：之后 send_client_msg 返回 false（走到需要 conn_mgr 的分支）
    let _ = client
        .lock()
        .await
        .send_client_msg(ClientService::Heartbeats(GateCallHeartbeats::new(0)))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 把 ConnManager 的最后一个强引用丢掉（Weak 才能让它真的销毁）
    let Gate { conn_mgr, offset_time: _ } = gate;
    drop(conn_mgr);

    // ① 两个 proxy 都必须拿不到全局表
    assert!(client.lock().await.get_conn_mgr().is_none(), "ClientProxy 应返回 None");
    assert!(hub.lock().await.get_conn_mgr().is_none(), "HubProxy 应返回 None");

    // ② handler 走 None 分支：不 panic、不挂住
    let h = tokio::spawn({
        let client = client.clone();
        let ot = new_gate_offset_time().await;
        async move {
            GateClientMsgHandle::do_call_gate_heartbeats(
                Arc::downgrade(&client),
                ot,
                ClientCallGateHeartbeats::new(),
            )
            .await;
        }
    });
    tokio::time::timeout(TIMEOUT, h)
        .await
        .expect("D3/C3: conn_mgr 没了时 handler 必须直接返回，不能挂住")
        .expect("handler 不能 panic");
}

async fn new_gate_offset_time() -> Arc<Mutex<OffsetTime>> {
    Arc::new(Mutex::new(OffsetTime::new()))
}

// ---------------------------------------------------------------- E: 摘表必须真的关连接

/// 环 4：`do_call_client_global` 发送失败时，必须**关掉这条连接**（close socket + abort 读线程），
/// 不能只从 `clients` 表里摘掉 —— 只摘表的话读线程还持有 proxy，`tx` 不 drop、writer 任务不退、
/// socket 写半边永远不关（半开连接）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e1_send_failure_must_close_socket_not_only_unregister() {
    let gate = new_gate().await;
    let closed = Arc::new(AtomicBool::new(false));
    let client = gate.add_client("conn-1", failing_recording_writer(closed.clone())).await;

    // 让 writer task 死掉：之后 send_client_msg 一律 false（模拟"连接已断"）
    let _ = client
        .lock()
        .await
        .send_client_msg(ClientService::Heartbeats(GateCallHeartbeats::new(0)))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let hub = gate.add_hub("scene").await;
    let r = tokio::time::timeout(
        TIMEOUT,
        GateHubMsgHandle::do_call_client_global(
            Arc::downgrade(&hub),
            HubCallClientGlobal::new(Msg::new("m".to_string(), vec![])),
        ),
    )
    .await;
    assert!(r.is_ok(), "E1: do_call_client_global 不该挂住");
    assert!(
        closed.load(Ordering::SeqCst),
        "E1: 发送失败只摘表、没 close —— socket 会半开着（环 4）"
    );
    assert!(
        gate.conn_mgr.lock().await.get_client_proxy(&"conn-1".to_string()).is_none(),
        "E1: 表项也要摘掉"
    );
}

/// 环 4 的第二条代表性路径：心跳发不出去时，同样必须 close。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2_heartbeat_failure_must_close_socket() {
    let gate = new_gate().await;
    let closed = Arc::new(AtomicBool::new(false));
    let client = gate.add_client("conn-1", failing_recording_writer(closed.clone())).await;

    let _ = client
        .lock()
        .await
        .send_client_msg(ClientService::Heartbeats(GateCallHeartbeats::new(0)))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let ot = new_gate_offset_time().await;
    let r = tokio::time::timeout(
        TIMEOUT,
        GateClientMsgHandle::do_call_gate_heartbeats(
            Arc::downgrade(&client),
            ot,
            ClientCallGateHeartbeats::new(),
        ),
    )
    .await;
    assert!(r.is_ok(), "E2: 心跳 handler 不该挂住");
    assert!(
        closed.load(Ordering::SeqCst),
        "E2: 心跳发送失败只摘表、没 close（环 4）"
    );
}

// ---------------------------------------------------------------- F: hub_proxies 引用环

/// 环 3 的前半：`ClientProxy.hub_proxies` 不能强持有 `HubProxy`。
///
/// 走真实的插入路径（`do_create_remote_entity` 的 main 分支会 `hub_proxies.insert(...)`），
/// 断言 `HubProxy` 的强引用只有 2 份：本地的 `hub` + `ConnManager.hubs`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn f1_client_hub_proxies_must_not_pin_hub_proxy() {
    let gate = new_gate().await;
    let _client = gate.add_client("conn-1", ok_writer()).await;
    let hub = gate.add_hub("scene").await;
    assert_eq!(Arc::strong_count(&hub), 2, "前置：本地 + ConnManager.hubs");

    let r = tokio::time::timeout(
        TIMEOUT,
        GateHubMsgHandle::do_create_remote_entity(
            Arc::downgrade(&hub),
            HubCallClientCreateRemoteEntity::new(
                false,
                None::<Vec<String>>,
                "conn-1".to_string(),
                "entity-1".to_string(),
                "player_data".to_string(),
                Vec::<u8>::new(),
            ),
        ),
    )
    .await;
    assert!(r.is_ok(), "F1: do_create_remote_entity 不该挂住");

    assert_eq!(
        Arc::strong_count(&hub),
        2,
        "ClientProxy.hub_proxies 不能强持有 HubProxy（环 3：拆表后 hub 会一直被在线客户端钉住）"
    );
}

/// 环 3 的后半：`close_hub_proxy` 必须**同时**摘表和关 socket。
///
/// 以前只有 `delete_hub_proxy`（`hubs.remove()`），而客户端那边还强持着这个 HubProxy，
/// 于是 socket 写半边既不 close 也不释放，直到最后一个在线客户端断开。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn f2_close_hub_proxy_closes_socket_and_releases() {
    let gate = new_gate().await;
    let closed = Arc::new(AtomicBool::new(false));
    let hub = gate.add_hub_with("scene", failing_recording_writer(closed.clone())).await;
    assert_eq!(Arc::strong_count(&hub), 2, "前置：本地 + ConnManager.hubs");

    let r = tokio::time::timeout(TIMEOUT, async {
        gate.conn_mgr.lock().await.close_hub_proxy(&"scene".to_string()).await;
    })
    .await;
    assert!(r.is_ok(), "F2: close_hub_proxy 不该挂住");

    assert!(
        closed.load(Ordering::SeqCst),
        "F2: 摘表必须同时 close hub 的 socket（环 3）"
    );
    assert_eq!(Arc::strong_count(&hub), 1, "F2: 摘表后只剩测试自己那份");
    assert!(
        gate.conn_mgr.lock().await.get_hub_proxy(&"scene".to_string()).is_none(),
        "F2: 表项也要摘掉"
    );
}

// ---------------------------------------------------------------- G: 心跳巡检必须能退出

/// 环 5：`GateServer::join()` 会 `await heartbeats_join`。巡检任务是 `loop`，以前**没有任何
/// 退出条件** —— 主循环停了它还在跑，于是 `join()` 永不返回、consul 注销和 `gate exit!` 全都
/// 执行不到（进程只能被外部 kill）。
///
/// 这里直接跑真实的巡检函数（`redis` 传 `None`，避开"要真 redis 才能构造 RedisService"）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g1_heartbeats_poll_exits_on_close() {
    let gate = new_gate().await;
    let close = Arc::new(Mutex::new(CloseHandle::new()));

    let h = tokio::spawn({
        let conn_mgr = gate.conn_mgr.clone();
        let close = close.clone();
        async move {
            crate::start_conn_heartbeats_poll(
                conn_mgr,
                None,
                close,
                "gate_test".to_string(),
                "127.0.0.1:1".to_string(),
            )
            .await;
        }
    });

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!h.is_finished(), "G1: 没收到 close 时巡检循环不该退出");

    close.lock().await.close();
    tokio::time::timeout(Duration::from_secs(2), h)
        .await
        .expect("G1: 收到 close 后心跳巡检必须退出（否则 GateServer::join() 永不返回、consul 不注销）")
        .expect("G1: 巡检任务不能 panic");
}

// ---------------------------------------------------------------- H: 断开必须通知 hub / 解绑 main

/// 连接被 `close_client` 回收时，**必须**给该连接名下的 hub 发 `ClientDisconnnect`。
///
/// 以前只有心跳超时那条路（`close_stale_client`）会发；发送失败 / 读线程断开 / 被踢
/// 走的都是 `close_client`，它只摘表 + 关 socket。后果（2026-12-13 现场）：连接被摘掉后
/// 心跳巡检再也扫不到它 → `ClientDisconnnect` **永远补不上** → 场景侧玩家还绑着死连接、
/// 一直发 ntf；gate 侧实体 `main_conn_id` 还指着它 → 每 ~320ms 刷
/// "unbind main conn / main_conn_id close_client"，而这个实体的所有下行都发不出去。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_client_must_notify_hub_with_client_disconnect() {
    use thrift::protocol::{TCompactInputProtocol, TSerializable};
    use thrift::transport::TBufferChannel;

    let gate = new_gate().await;
    let client = gate.add_client("conn-1", ok_writer()).await;

    // hub 用"记录帧"的 writer，好解码看 gate 发了什么
    let frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hub = gate.add_hub_with("scene", recording_writer(frames.clone())).await;

    // 把这个连接登记到这个 hub 名下（entities.client_hub_map）
    {
        let mut m = gate.conn_mgr.lock().await;
        let mut e = crate::entity_manager::Entity::new(false, "entity-1".to_string(), "scene".to_string());
        e.set_main_conn_id(Some("conn-1".to_string()));
        m.update_entity(e);
    }
    client
        .lock()
        .await
        .hub_proxies
        .insert("scene".to_string(), Arc::downgrade(&hub));

    gate.conn_mgr.lock().await.close_client(&"conn-1".to_string()).await;

    // 等 writer task 把帧写出去
    let got = tokio::time::timeout(TIMEOUT, async {
        loop {
            if !frames.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    got.expect("close_client 之后必须给 hub 发一条 ClientDisconnnect");

    let frame = frames.lock().unwrap_or_else(|e| e.into_inner())[0].clone();
    let mut t = TBufferChannel::with_capacity(frame.len(), 0);
    let _ = t.set_readable_bytes(&frame);
    let mut i_prot = TCompactInputProtocol::new(t);
    match proto::hub::HubService::read_from_in_protocol(&mut i_prot).expect("frame should decode") {
        proto::hub::HubService::ClientDisconnnect(ev) => {
            assert_eq!(ev.conn_id.as_deref(), Some("conn-1"));
        }
        _ => panic!("应当是 ClientDisconnnect"),
    }
}

/// `main_conn_id` 指向一条**已经不在 `clients` 表里**的连接时，gate 必须把它解绑（CAS），
/// 而不是每来一条 ntf 就刷两行日志、什么都不改 —— 否则这个实体的所有下行永远发不出去。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_main_conn_is_unbound_by_ntf() {
    use thrift::protocol::{TCompactInputProtocol, TSerializable};
    use thrift::transport::TBufferChannel;
    use proto::common::Msg;
    use proto::gate::HubCallClientNtf;

    let gate = new_gate().await;
    let frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hub = gate.add_hub_with("scene", recording_writer(frames.clone())).await;
    {
        let mut m = gate.conn_mgr.lock().await;
        let mut e = crate::entity_manager::Entity::new(false, "entity-1".to_string(), "scene".to_string());
        e.set_main_conn_id(Some("dead-conn".to_string())); // 表里没有这条连接
        m.update_entity(e);
    }

    for _ in 0..2 {
        let r = tokio::time::timeout(
            TIMEOUT,
            GateHubMsgHandle::do_call_client_ntf(
                Arc::downgrade(&hub),
                HubCallClientNtf::new(
                    None::<String>,
                    "entity-1".to_string(),
                    Msg::new("mob_sync".to_string(), vec![1u8]),
                ),
            ),
        )
        .await;
        assert!(r.is_ok(), "do_call_client_ntf 不该挂住");
    }

    // P2-3：解绑 main 后必须通知实体所属 hub（ClientDisconnnect），且只发一次。
    let got = tokio::time::timeout(TIMEOUT, async {
        loop {
            if !frames.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await;
    got.expect("do_call_client_ntf 解绑 main 后应通知 hub");
    let list = frames.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(list.len(), 1, "同一次解绑只发一条 ClientDisconnnect");
    let frame = list[0].clone();
    drop(list);
    let mut t = TBufferChannel::with_capacity(frame.len(), 0);
    let _ = t.set_readable_bytes(&frame);
    let mut i_prot = TCompactInputProtocol::new(t);
    match proto::hub::HubService::read_from_in_protocol(&mut i_prot).expect("frame should decode") {
        proto::hub::HubService::ClientDisconnnect(ev) => {
            assert_eq!(ev.conn_id.as_deref(), Some("dead-conn"));
        }
        _ => panic!("应当是 ClientDisconnnect"),
    }

    let m = gate.conn_mgr.lock().await;
    let e = m.get_entity(&"entity-1".to_string()).expect("entity 还在表里");
    assert_eq!(
        e.get_main_conn_id(),
        None,
        "main 指向已摘掉的连接时，ntf 必须真的解绑（否则每条 ntf 都 main_missing、永远发不出去）"
    );
}

/// P2-1：`do_call_client_rpc` 发送失败时必须在**真实实体**上解绑 main_conn_id，
/// 不能对 `get_mut_entity` 的克隆副本调用 set_main_conn_id。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_send_failure_unbinds_real_entity_main_conn() {
    use proto::common::Msg;
    use proto::gate::HubCallClientRpc;

    let gate = new_gate().await;
    let closed = Arc::new(AtomicBool::new(false));
    let client = gate.add_client("conn-1", failing_recording_writer(closed.clone())).await;
    // 先让 writer task 因投递失败退出，之后 send_client_msg 才会返回 false
    let _ = client
        .lock()
        .await
        .send_client_msg(ClientService::Heartbeats(GateCallHeartbeats::new(0)))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let hub = gate.add_hub("scene").await;
    {
        let mut m = gate.conn_mgr.lock().await;
        let mut e = Entity::new(false, "entity-1".to_string(), "scene".to_string());
        e.set_main_conn_id(Some("conn-1".to_string()));
        m.update_entity(e);
    }

    let r = tokio::time::timeout(
        TIMEOUT,
        GateHubMsgHandle::do_call_client_rpc(
            Arc::downgrade(&hub),
            HubCallClientRpc::new(
                "entity-1".to_string(),
                1i64,
                Msg::new("m".to_string(), vec![1u8]),
            ),
        ),
    ).await;
    assert!(r.is_ok(), "do_call_client_rpc 不该挂住");
    assert!(closed.load(Ordering::SeqCst), "发送失败应关闭连接");
    let m = gate.conn_mgr.lock().await;
    let e = m.get_entity(&"entity-1".to_string()).expect("entity 还在表里");
    assert_eq!(
        e.get_main_conn_id(),
        None,
        "发送失败必须清掉真实实体的 main_conn_id（P2-1 克隆副本 bug）"
    );
}

// ---------------------------------------------------------------- I: 连接归属校验（P0-2 / P0-3）

async fn setup_owned_entity(gate: &Gate, hub: &Arc<Mutex<HubProxy>>, owner: &str, entity_id: &str) {
    let _ = hub;
    let mut m = gate.conn_mgr.lock().await;
    let mut e = Entity::new(false, entity_id.to_string(), "scene".to_string());
    e.set_main_conn_id(Some(owner.to_string()));
    m.update_entity(e);
}

fn frames_empty(frames: &Arc<std::sync::Mutex<Vec<Vec<u8>>>>) -> bool {
    frames.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

/// P0-2/P0-3：只有实体的 main_conn_id 可以替它发上行。
/// 非主连接（包括同一 conn 的旁观者/其他连接）发 Rpc / Rsp / Err / Ntf 都必须被 gate 拒绝，
/// 一条消息也不能转发到 hub。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_uplink_rejects_non_owner_conn_for_all_message_kinds() {
    let gate = new_gate().await;
    let frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hub = gate.add_hub_with("scene", recording_writer(frames.clone())).await;
    let owner = gate.add_client("conn-owner", ok_writer()).await;
    let attacker = gate.add_client("conn-attacker", ok_writer()).await;
    setup_owned_entity(&gate, &hub, "conn-owner", "entity-1").await;

    // 攻击者连接不是 main_conn_id：四类消息全部拒绝
    GateClientMsgHandle::do_call_hub_rpc(
        Arc::downgrade(&attacker),
        ClientCallHubRpc::new("entity-1".to_string(), 1i64, Msg::new("m".to_string(), vec![1u8])),
    ).await;
    GateClientMsgHandle::do_call_hub_rsp(
        Arc::downgrade(&attacker),
        ClientCallHubRsp::new(RpcRsp::new("entity-1".to_string(), 2i64, vec![1u8])),
    ).await;
    GateClientMsgHandle::do_call_hub_err(
        Arc::downgrade(&attacker),
        ClientCallHubErr::new(RpcErr::new("entity-1".to_string(), 3i64, vec![1u8])),
    ).await;
    GateClientMsgHandle::do_call_hub_ntf(
        Arc::downgrade(&attacker),
        ClientCallHubNtf::new("entity-1".to_string(), Msg::new("move".to_string(), vec![8u8])),
    ).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        frames_empty(&frames),
        "非主连接用别人的 entity_id 发上行必须被 gate 拒绝，不能有任何一帧到 hub"
    );

    // 主连接本人：四类消息都放行到 hub
    GateClientMsgHandle::do_call_hub_rpc(
        Arc::downgrade(&owner),
        ClientCallHubRpc::new("entity-1".to_string(), 1i64, Msg::new("m".to_string(), vec![1u8])),
    ).await;
    GateClientMsgHandle::do_call_hub_rsp(
        Arc::downgrade(&owner),
        ClientCallHubRsp::new(RpcRsp::new("entity-1".to_string(), 2i64, vec![1u8])),
    ).await;
    GateClientMsgHandle::do_call_hub_err(
        Arc::downgrade(&owner),
        ClientCallHubErr::new(RpcErr::new("entity-1".to_string(), 3i64, vec![1u8])),
    ).await;
    GateClientMsgHandle::do_call_hub_ntf(
        Arc::downgrade(&owner),
        ClientCallHubNtf::new("entity-1".to_string(), Msg::new("move".to_string(), vec![8u8])),
    ).await;
    let n = frames.lock().unwrap_or_else(|e| e.into_inner()).len();
    assert_eq!(n, 4, "主连接本人的四类上行都应转发到 hub");
}

/// P0-2：`conn_ids` 只是广播订阅者（同场景其他玩家/怪），不能作为身份授权；
/// 同时主连接已被清理时也不能再像以前那样 `adopt_main` 把任意连接提升为主连接。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_uplink_rejects_subscriber_and_does_not_adopt_missing_main() {
    let gate = new_gate().await;
    let frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _hub = gate.add_hub_with("scene", recording_writer(frames.clone())).await;
    let attacker = gate.add_client("conn-subscriber", ok_writer()).await;
    let _ = gate.add_client("conn-owner", ok_writer()).await;
    {
        let mut m = gate.conn_mgr.lock().await;
        let mut e = Entity::new(false, "entity-1".to_string(), "scene".to_string());
        e.set_main_conn_id(Some("conn-owner".to_string()));
        e.add_conn_id("conn-subscriber".to_string()); // 只是观察者
        m.update_entity(e);
    }
    GateClientMsgHandle::do_call_hub_ntf(
        Arc::downgrade(&attacker),
        ClientCallHubNtf::new("entity-1".to_string(), Msg::new("move".to_string(), vec![8u8])),
    ).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(frames_empty(&frames), "conn_ids 里的订阅连接不能替实体发 ntf");

    // 主连接已从 clients 表消失（proxy 被回收）时，任意其它连接发 ntf 也不能接管 main_conn_id
    let gate2 = new_gate().await;
    let frames2: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _hub = gate2.add_hub_with("scene", recording_writer(frames2.clone())).await;
    let hijacker = gate2.add_client("conn-hijacker", ok_writer()).await;
    {
        let mut m = gate2.conn_mgr.lock().await;
        let mut e = Entity::new(false, "entity-2".to_string(), "scene".to_string());
        e.set_main_conn_id(Some("conn-dead".to_string())); // 不在 clients 表里
        m.update_entity(e);
    }
    GateClientMsgHandle::do_call_hub_ntf(
        Arc::downgrade(&hijacker),
        ClientCallHubNtf::new("entity-2".to_string(), Msg::new("move".to_string(), vec![8u8])),
    ).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(frames_empty(&frames2), "主子连接缺失时不能把别的连接 adopt 成主连接");
    let m = gate2.conn_mgr.lock().await;
    let e = m.get_entity(&"entity-2".to_string()).expect("entity 还在表里");
    assert_eq!(
        e.get_main_conn_id().as_deref(),
        Some("conn-dead"),
        "拒绝的 ntf 不能修改 main_conn_id"
    );
}

/// 未知 entity_id 的上行也直接丢弃，不转发到 hub、不修改任何实体。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_uplink_rejects_unknown_entity() {
    let gate = new_gate().await;
    let frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _hub = gate.add_hub_with("scene", recording_writer(frames.clone())).await;
    let client = gate.add_client("conn-1", ok_writer()).await;
    GateClientMsgHandle::do_call_hub_rpc(
        Arc::downgrade(&client),
        ClientCallHubRpc::new("no-such-entity".to_string(), 1i64, Msg::new("m".to_string(), vec![1u8])),
    ).await;
    GateClientMsgHandle::do_call_hub_ntf(
        Arc::downgrade(&client),
        ClientCallHubNtf::new("no-such-entity".to_string(), Msg::new("move".to_string(), vec![8u8])),
    ).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(frames_empty(&frames), "未知 entity 的上行不能转发到 hub");
}

// ---------------------------------------------------------------- J: P0-5 断开必须通知 hub

/// 真实创建路径是 `update_entity(Entity::new(...))` 之后才 `set_main_conn_id(Some(conn))`；
/// `close_client` 也必须能定位到该 conn 绑定的 hub 并发送 `ClientDisconnnect`，同时解绑死连接。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_client_notifies_hub_without_stale_client_hub_map() {
    use thrift::protocol::{TCompactInputProtocol, TSerializable};
    use thrift::transport::TBufferChannel;

    let gate = new_gate().await;
    let _client = gate.add_client("conn-1", ok_writer()).await;
    let frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _hub = gate.add_hub_with("scene", recording_writer(frames.clone())).await;

    // 模拟线上真实路径：先 update_entity（此时 main_conn_id=None），之后才绑 main / conn_ids
    {
        let mut m = gate.conn_mgr.lock().await;
        let e = Entity::new(false, "entity-1".to_string(), "scene".to_string());
        m.update_entity(e);
        m.get_entity_mut(&"entity-1".to_string())
            .unwrap()
            .set_main_conn_id(Some("conn-1".to_string()));
        let mut e2 = Entity::new(false, "entity-2".to_string(), "scene".to_string());
        e2.add_conn_id("conn-1".to_string());
        m.update_entity(e2);
    }

    gate.conn_mgr.lock().await.close_client(&"conn-1".to_string()).await;

    let got = tokio::time::timeout(TIMEOUT, async {
        loop {
            if !frames.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await;
    got.expect("close_client 后必须给 hub 发 ClientDisconnnect（不能依赖永远为空的 client_hub_map）");
    let list = frames.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(list.len(), 1, "同一 conn 指向同一 hub 只发一条 ClientDisconnnect");
    let frame = list[0].clone();
    drop(list);
    let mut t = TBufferChannel::with_capacity(frame.len(), 0);
    let _ = t.set_readable_bytes(&frame);
    let mut i_prot = TCompactInputProtocol::new(t);
    match proto::hub::HubService::read_from_in_protocol(&mut i_prot).expect("frame should decode") {
        proto::hub::HubService::ClientDisconnnect(ev) => {
            assert_eq!(ev.conn_id.as_deref(), Some("conn-1"));
        }
        _ => panic!("应当是 ClientDisconnnect"),
    }

    let m = gate.conn_mgr.lock().await;
    let e1 = m.get_entity(&"entity-1".to_string()).expect("entity-1 还在表里");
    assert_eq!(e1.get_main_conn_id(), None, "断开的连接要从 main_conn_id 上解绑");
    let e2 = m.get_entity(&"entity-2".to_string()).expect("entity-2 还在表里");
    assert!(e2.get_conn_ids().is_empty(), "断开的连接要从 conn_ids 上移除");
}

// ---------------------------------------------------------------- K: P0-6 锁序

/// `do_transfer_entity_complete`：先取 conn_mgr 句柄就放 HubProxy 锁，绝不能持 hub 等 conn_mgr
/// （与 close_client 的 conn_mgr → hub 形成 ABBA）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transfer_entity_complete_does_not_hold_hub_lock_while_waiting_conn_mgr() {
    let gate = new_gate().await;
    let _client = gate.add_client("conn-1", ok_writer()).await;
    let hub = gate.add_hub("scene").await;

    let held = gate.conn_mgr.lock().await; // 占住全局锁，handler 会卡在它上面
    let h = tokio::spawn({
        let hub = hub.clone();
        async move {
            GateHubMsgHandle::do_transfer_entity_complete(
                Arc::downgrade(&hub),
                HubCallTransferEntityComplete::new("conn-1".to_string(), "entity-1".to_string()),
            ).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        hub.try_lock().is_ok(),
        "do_transfer_entity_complete 持着 HubProxy 锁等 ConnManager —— ABBA"
    );
    drop(held);
    tokio::time::timeout(TIMEOUT, h)
        .await
        .expect("handler 拿到 conn_mgr 后应跑完")
        .unwrap();
}

/// `do_wait_migrate_entity` 同样不能持 HubProxy 锁等 ConnManager。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_migrate_entity_does_not_hold_hub_lock_while_waiting_conn_mgr() {
    let gate = new_gate().await;
    let hub = gate.add_hub("scene").await;
    {
        let mut m = gate.conn_mgr.lock().await;
        let e = Entity::new(false, "entity-1".to_string(), "scene".to_string());
        m.update_entity(e);
    }

    let held = gate.conn_mgr.lock().await;
    let h = tokio::spawn({
        let hub = hub.clone();
        async move {
            GateHubMsgHandle::do_wait_migrate_entity(
                Arc::downgrade(&hub),
                HubCallWaitMigrateEntity::new("entity-1".to_string()),
            ).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        hub.try_lock().is_ok(),
        "do_wait_migrate_entity 持着 HubProxy 锁等 ConnManager —— ABBA"
    );
    drop(held);
    tokio::time::timeout(TIMEOUT, h)
        .await
        .expect("handler 拿到 conn_mgr 后应跑完")
        .unwrap();
    let m = gate.conn_mgr.lock().await;
    let e = m.get_entity(&"entity-1".to_string()).expect("entity-1 还在表里");
    assert!(e.is_migrate(), "拿到 conn_mgr 后应设置 is_migrate=true");
}

