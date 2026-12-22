use std::collections::BTreeMap;
use proto::hub::HubService;

#[derive(Clone)]
pub struct Entity {
    entity_id: String,
    hub_name: String,
    main_conn_id: Option<String>,
    conn_ids: Vec<String>,
    is_migrate: bool,
    /// 迁移期间收到的调用，落地后由 `ConnManager::migrate_entity_complete` 补发给新 hub。
    ///
    /// 以前这里存的是 `CacheMigrateMsg { conn_mgr, msg }` —— 那个 `conn_mgr` 就是调用方手里
    /// 那把锁的 clone，flush 时再 `lock()` 一次就是"永远等自己"（tokio Mutex 不可重入），
    /// 整个 gate 主循环卡死。现在不带任何锁句柄，flush 用的是调用方已有的 `&mut ConnManager`。
    cache_migrate_msg: Vec<HubService>
}

impl Entity {
    pub fn new(_is_migrate: bool, _entity_id: String, _hub_name: String) -> Entity {
        Entity {
            entity_id: _entity_id,
            hub_name: _hub_name,
            main_conn_id: None,
            conn_ids: vec![],
            is_migrate: _is_migrate,
            cache_migrate_msg: vec![]
        }
    }

    pub fn set_main_conn_id(&mut self, id: Option<String>) {
        self.main_conn_id = id
    }

    pub fn get_main_conn_id(&self) -> Option<String> {
        self.main_conn_id.clone()
    }

    /// 这条连接是否是实体的**归属连接**（主连接）。
    ///
    /// 只有 main_conn_id 可以代表实体向 hub 发送 RPC / Rsp / Err / Ntf。
    /// `conn_ids` 只是订阅该实体广播的连接集合（同场景其他玩家、怪物观察者等），
    /// 不代表身份，不能用来授权上行 —— 否则任何旁观者连接都能拿别人的 entity_id 串号。
    pub fn is_main_conn(&self, conn_id: &str) -> bool {
        self.main_conn_id.as_deref() == Some(conn_id)
    }

    pub fn add_conn_id(&mut self, id: String) {
        self.conn_ids.push(id)
    }

    pub fn delete_conn_id(&mut self, conn_id: &String) {
        for (index, item) in self.conn_ids.iter().enumerate() {
            if *item == *conn_id {
                self.conn_ids.remove(index);
                break;
            }
        }
    }

    pub fn get_conn_ids(&self) -> &Vec<String> {
        &self.conn_ids
    }

    pub fn get_hub_name(&self) -> &String {
        &self.hub_name
    }

    pub fn set_hub_name(&mut self, hub_name: String) {
        self.hub_name = hub_name;
    }

    pub  fn set_is_migrate(&mut self, is_migrate: bool) {
        self.is_migrate = is_migrate;
    }

    pub fn is_migrate(&self) -> bool {
        self.is_migrate
    }

    pub fn cache_migrate_msg(&mut self, msg: HubService) {
        self.cache_migrate_msg.push(msg)
    }

    /// 取走迁移期间缓存的调用。flush 不在这里做：flush 要发 hub 消息、需要 `&mut ConnManager`，
    /// 而实体本身是从 `conn_mgr` 里借出来的 —— 二者只能由持有 conn_mgr 的调用方依次拿。
    /// （以前 flush 在这里 `lock()` 一次 conn_mgr，那就是上面的"永远等自己"。）
    pub fn take_cache_msg(&mut self) -> Vec<HubService> {
        std::mem::take(&mut self.cache_migrate_msg)
    }

}

pub struct EntityManager {
    entities: BTreeMap<String, Entity>
}

impl EntityManager {
    pub fn new() -> EntityManager {
        EntityManager {
            entities: BTreeMap::new()
        }
    }

    pub fn update_entity(&mut self, e: Entity) {
        // 连接 → hub 的索引不再单独维护（调用方都是 update_entity 之后再 set_main_conn_id / add_conn_id，
        // 单独缓存必然漏记）。断开时由 delete_client 直接扫实体表得到要通知的 hub。
        self.entities.insert(e.entity_id.clone(), e);
    }

    pub fn get_entity_mut(&mut self, entity_id: &String) -> Option<&mut Entity> {
        self.entities.get_mut(entity_id)
    }

    pub fn get_entity(&self, entity_id: &String) -> Option<&Entity> {
        self.entities.get(entity_id)
    }

    pub fn delete_entity(&mut self, entity_id: &String) -> Option<Entity> {
        self.entities.remove(entity_id)
    }

    /// 连接关闭：返回与该连接有绑定（main_conn_id 或 conn_ids）的所有实体所属 hub，
    /// 同时解绑 main_conn_id / 移除 conn_ids，避免残留死连接引用。
    ///
    /// 以前这里查 `client_hub_map`，但各创建路径都是 `update_entity`（main=None）之后
    /// 才 `set_main_conn_id(Some(conn))`，索引永远为空 → `ClientDisconnnect` 从不发送。
    pub fn delete_client(&mut self, conn_id: &String) -> Option<Vec<String>> {
        let mut hubs: Vec<String> = Vec::new();
        for e in self.entities.values_mut() {
            let mut touched = false;
            if e.main_conn_id.as_ref() == Some(conn_id) {
                e.main_conn_id = None;
                touched = true;
            }
            if e.conn_ids.iter().any(|c| c == conn_id) {
                e.conn_ids.retain(|c| c != conn_id);
                touched = true;
            }
            if touched && !hubs.contains(&e.hub_name) {
                hubs.push(e.hub_name.clone());
            }
        }
        if hubs.is_empty() { None } else { Some(hubs) }
    }
}
/// 广播 ntf 清理时，"快照里的主连接"现在还能不能解绑。
///
/// `do_call_client_ntf` 是"一次锁快照 → 锁外发送 → 再一次锁清理"，两把锁之间 hub 可能
/// 已经把主连接换成新的（顶号 / 重连都走 `do_create_remote_entity` / `do_refresh_entity`
/// 的 is_main 分支）。只有当实体**当前**的主连接仍然是当初快照的那一条时才允许清，
/// 否则就是在抹掉刚绑上的新连接 —— 之后所有广播都发不出去，客户端看着连着、世界不动。
pub fn should_clear_main(snapshot_mid: Option<&String>, current_main: Option<&String>) -> bool {
    match (snapshot_mid, current_main) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::should_clear_main;

    fn s(v: &str) -> String {
        v.to_string()
    }

    #[test]
    fn clears_when_main_is_unchanged() {
        let snap = s("conn-x");
        let cur = s("conn-x");
        assert!(should_clear_main(Some(&snap), Some(&cur)));
    }

    #[test]
    fn keeps_new_main_bound_by_transfer() {
        // 顶号：快照时还是旧连接 X，清理时已经被换成新连接 Y → 绝不能清。
        let snap = s("conn-x");
        let cur = s("conn-y");
        assert!(!should_clear_main(Some(&snap), Some(&cur)));
    }

    #[test]
    fn noop_when_already_unbound_or_absent() {
        let snap = s("conn-x");
        assert!(!should_clear_main(Some(&snap), None));
        assert!(!should_clear_main(None, Some(&snap)));
        assert!(!should_clear_main(None, None));
    }
}
