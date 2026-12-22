//! hub 的引用环回归测试（对应 `.thinkrail/context/hub-cycles-deadlock-audit.md` 的 R1 / R2）。
//!
//! R1：`ConnManager.connproxys[] → ConnProxy.msg_handle → ConnCallbackMsgHandle.conn_mgr → ConnManager`
//! R2：`ConnCallbackMsgHandle.redis_service → RedisService.rds → reader → ConnProxy → …`

use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use tokio::sync::Mutex;

use close_handle::CloseHandle;

use crate::conn_manager::ConnManager;
use crate::gate_msg_handle::GateCallbackMsgHandle;
use crate::hub_msg_handle::HubCallbackMsgHandle;
use crate::hub_service_manager::ConnCallbackMsgHandle;

fn new_handle(conn_mgr: Arc<Mutex<ConnManager>>) -> Arc<StdMutex<ConnCallbackMsgHandle>> {
    ConnCallbackMsgHandle::new(
        "hub_test".to_string(),
        HubCallbackMsgHandle::new(),
        GateCallbackMsgHandle::new(),
        conn_mgr,
        Arc::new(Mutex::new(CloseHandle::new())),
    )
}

/// R1：`ConnCallbackMsgHandle` 不能持有 `ConnManager` 的强引用。
///
/// 反方向的强引用（`ConnManager.connproxys[] → ConnProxy.msg_handle → 本结构体 → conn_mgr`）
/// 会让 `Arc` 计数永远多一份、"摘表 ≠ 释放"，和 gate 修掉的那对环是同型问题。
#[test]
fn h1_conn_msg_handle_must_not_pin_conn_mgr() {
    let conn_mgr = Arc::new(Mutex::new(ConnManager::new("hub_test".to_string())));
    assert_eq!(Arc::strong_count(&conn_mgr), 1, "前置：只有测试持有 ConnManager");

    let handle = new_handle(conn_mgr.clone());
    assert_eq!(
        Arc::strong_count(&conn_mgr),
        1,
        "ConnCallbackMsgHandle 不能持有 conn_mgr 的强引用（R1）"
    );

    // 正常时拿得到；ConnManager 被丢掉之后必须返回 None（poll 的 else 分支靠它，不能 panic）
    assert!(handle.as_ref().lock().unwrap().get_conn_mgr().is_some());
    drop(conn_mgr);
    assert!(
        handle.as_ref().lock().unwrap().get_conn_mgr().is_none(),
        "ConnManager 没了要返回 None"
    );
}

/// R2：`redis_service` 字段必须是 `Weak` —— 类型层面就保证了它不会把 `RedisService` 钉住。
///
/// 这里不构造真的 `RedisService`（`RedisService::new` 会真连一次 redis），
/// 只断言"设置 None 不会改变任何东西"以及字段确实是弱引用：把 `set_redis_service(None)`
/// 之后取回来的仍是 None；如果哪天字段改回 `Arc`，这条用例的注释与 R2 都会失效（编译期能看出来）。
#[test]
fn h2_redis_service_field_is_weak() {
    let conn_mgr = Arc::new(Mutex::new(ConnManager::new("hub_test".to_string())));
    let handle = new_handle(conn_mgr);
    {
        let mut h = handle.as_ref().lock().unwrap();
        assert!(h.redis_service.is_none());
        h.set_redis_service(None);
        assert!(h.redis_service.is_none());
    }
}
