//! 单个对端的「待发消息 + 建连中」状态。
//!
//! 为什么需要它：`HubServer::send_hub_msg` / `send_gate_msg` 建连是**异步**的
//! （`entry_*` 最长 5s），但调用方（Python 主循环）不能等 —— 所以第一次发不出去时把消息
//! 排队，并且**只让一个后台任务**去给这个对端建连；连上之后由 `flush_hub` / `flush_gate`
//! 按序把队列冲出去。
//!
//! 语义（由 `hub_server.rs` 的调用点共同定义）：
//! - `is_active(name)`：有排队消息、或正在建连 → 调用方走「慢路径」，不去撞已经就绪的连接（保序）
//! - `enqueue(name, msg)`：入队；返回 `true` 表示「现在该起来建连了」（本次是第一条，且当前没人在连）
//! - `take(name)`：冲刷时整批取走；`None` = 队列空了（冲刷结束）→ 顺手清掉「建连中」
//! - `put_back(name, batch)`：连接又断了 → 整批放回**队首**（保序），并清掉「建连中」，
//!   让下一次发送重新起一个建连任务
//! - `abort(name)`：建连失败 → 整队**静默丢弃**（调用方本来就只能把 send 的返回值当"已受理"）
//!
//! 注意：这些方法都是同步的。调用点（`send_*` / `flush_*`）在 `await` 之间调用它们，
//! 所以内部只用 `std::sync::Mutex` 护住一次 map/vec 操作，**绝不跨 await 持锁**。
//!
//! ⚠ 本文件是**按调用点重建**的（原文件从未进过仓库：`.gitignore` 的 `lib/` 规则把
//! `server/rust/server/lib/` 下新增的文件吃掉了）。语义以 `hub_server.rs` 的 5 个调用点为据。

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

/// 一个对端的排队状态。
struct PeerQueue<T> {
    queue: VecDeque<T>,
    /// 是否已经有后台任务在给它建连（同一对端同一时间只让一个去连）。
    connecting: bool,
}

pub struct Pending<T> {
    peers: Mutex<BTreeMap<String, PeerQueue<T>>>,
}

impl<T> Pending<T> {
    pub fn new() -> Arc<Pending<T>> {
        Arc::new(Pending {
            peers: Mutex::new(BTreeMap::new()),
        })
    }

    fn lock_peers(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, PeerQueue<T>>> {
        // 这里的临界区只有 map/vec 操作，不会 panic；真被 poison 也接着用，别把 hub 拖死
        self.peers.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 有排队消息，或者正在建连。
    pub fn is_active(&self, name: &str) -> bool {
        let peers = self.lock_peers();
        match peers.get(name) {
            None => false,
            Some(p) => p.connecting || !p.queue.is_empty(),
        }
    }

    /// 入队。返回 `true` = 现在该起一个建连任务了。
    pub fn enqueue(&self, name: &str, msg: T) -> bool {
        let mut peers = self.lock_peers();
        let peer = peers.entry(name.to_string()).or_insert_with(|| PeerQueue {
            queue: VecDeque::new(),
            connecting: false,
        });
        peer.queue.push_back(msg);
        let need_connect = !peer.connecting;
        peer.connecting = true;
        need_connect
    }

    /// 冲刷：整批取走。`None` = 已经没有待发消息（冲刷结束）。
    pub fn take(&self, name: &str) -> Option<Vec<T>> {
        let mut peers = self.lock_peers();
        if let Some(peer) = peers.get_mut(name) {
            if !peer.queue.is_empty() {
                return Some(peer.queue.drain(..).collect());
            }
            // 冲完了：允许下一次发送重新起建连任务
            peer.connecting = false;
        }
        // 空壳条目顺手回收，避免 map 里攒一堆只含 connecting=false 的 key
        peers.remove(name);
        None
    }

    /// 连接又断了：整批放回**队首**（保序），并允许下一次发送重新起建连任务。
    pub fn put_back(&self, name: &str, batch: Vec<T>) {
        let mut peers = self.lock_peers();
        let peer = peers.entry(name.to_string()).or_insert_with(|| PeerQueue {
            queue: VecDeque::new(),
            connecting: false,
        });
        for msg in batch.into_iter().rev() {
            peer.queue.push_front(msg);
        }
        peer.connecting = false;
    }

    /// 建连失败：整队静默丢弃。
    pub fn abort(&self, name: &str) {
        let mut peers = self.lock_peers();
        peers.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_enqueue_asks_for_connect_and_keeps_order() {
        let p = Pending::<String>::new();
        assert!(!p.is_active("peer"));
        assert!(p.enqueue("peer", "a".to_string()), "第一条要起建连任务");
        assert!(!p.enqueue("peer", "b".to_string()), "已在建连，不要再起一个");
        assert!(p.is_active("peer"), "有排队消息 → 走慢路径");

        assert_eq!(p.take("peer"), Some(vec!["a".to_string(), "b".to_string()]));
        // 冲完后 take 返回 None，且「建连中」被清掉
        assert_eq!(p.take("peer"), None);
        assert!(!p.is_active("peer"), "冲完就该允许下一次发送重新起连");
    }

    #[test]
    fn put_back_restores_order_and_rearms_connect() {
        let p = Pending::<String>::new();
        p.enqueue("peer", "a".to_string());
        let batch = p.take("peer").unwrap();
        // 取走之后、冲刷完成之前，又来了一条
        assert!(!p.enqueue("peer", "c".to_string()), "还在冲刷，不该再起一个建连");
        // 连接断了：把 a 放回队首
        p.put_back("peer", batch);
        assert!(p.is_active("peer"));
        assert_eq!(
            p.take("peer"),
            Some(vec!["a".to_string(), "c".to_string()]),
            "put_back 必须放回队首，顺序不能乱"
        );
    }

    #[test]
    fn abort_drops_everything() {
        let p = Pending::<String>::new();
        p.enqueue("peer", "a".to_string());
        p.abort("peer");
        assert!(!p.is_active("peer"));
        assert_eq!(p.take("peer"), None);
        // abort 之后再来一条：必须重新要求建连
        assert!(p.enqueue("peer", "b".to_string()));
    }
}
