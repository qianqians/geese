use std::sync::Arc;
use std::collections::BTreeMap;

use tokio::task::JoinHandle;
use tokio::sync::Mutex;
use uuid::Uuid;
use thrift::protocol::{TCompactInputProtocol, TSerializable};
use thrift::transport::TBufferChannel;
use redis::{Client, Commands, Connection, RedisError};
use async_trait::async_trait;
use tracing::{trace, error, info};

use net::NetWriter;
use proto::common::RedisMsg;
use close_handle::CloseHandle;

use crate::redis_mq_channel::{RedisMQReader, RedisMQWriter};

pub fn create_lock_key(server_name1:String, server_name2:String) -> String {
    if server_name1 > server_name2 {
        return format!("{}:{}", server_name1, server_name2);
    }
    else {
        return format!("{}:{}", server_name2, server_name1);
    }
}

/// MQ 读循环出错后的退避：从 200ms 起指数翻倍，封顶 5s。
///
/// 为什么必须有：`brpop` 出错（redis 重启 / 连接被断）时原来是 `continue` ——
/// **既不退避也不重建连接**，于是每轮立刻再错一次：100% CPU 空转、日志刷屏，
/// 而这个进程**再也收不到任何 MQ 消息**（db ack / hub 消息全断，直到重启）。
const RETRY_DELAY_MIN: std::time::Duration = std::time::Duration::from_millis(200);
const RETRY_DELAY_MAX: std::time::Duration = std::time::Duration::from_secs(5);

fn next_retry_delay(current: std::time::Duration) -> std::time::Duration {
    std::cmp::min(current * 2, RETRY_DELAY_MAX)
}

/// 读连接坏了以后重建一条（同步 connect，只在错误路径上走）。
fn rebuild_read_conn(host: &str) -> Option<Arc<Mutex<Connection>>> {
    match redis::Client::open(host.to_string()).and_then(|c| c.get_connection()) {
        Ok(c) => {
            info!("RedisService read connection rebuilt");
            Some(Arc::new(Mutex::new(c)))
        }
        Err(e) => {
            error!("RedisService rebuild read connection failed: {}", e);
            None
        }
    }
}

/// 把一条 MQ 消息分发给对应的对端。
///
/// **整个过程中不持 `rds` 锁**：只在①查表、③登记这两个瞬间短暂持有；
/// 用户的 `redis_mq_cb`（建 reader/writer）和 reader 的 `cb`（分发）都在**锁外**调。
///
/// 为什么必须这样：`RedisService::connect` 也要锁 `rds`，而回调链（hub 的
/// `ConnProxyManager::redis_mq_cb`、dbproxy 的 `HubProxyManager`）完全可能间接走到那里 ——
/// 一旦在持 `rds` 时调回调，就是自重入 / ABBA，整个进程永久卡在 MQ 这一环上（H-D）。
async fn dispatch_mq_msg<F>(
    rds: &Arc<Mutex<RdsMap>>,
    f: &Arc<Mutex<Box<dyn RedisMQListenCallback + Send + 'static>>>,
    rname: String,
    msg: Vec<u8>,
    make_writer: F,
) where
    F: FnOnce(String) -> Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
{
    // ① 短锁：查有没有现成的读端
    let existing = {
        let rds_ref = rds.as_ref().lock().await;
        rds_ref.get(&rname).map(|(rd, _)| rd.clone())
    };

    let reader = match existing {
        Some(rd) => rd,
        None => {
            // ② 锁外：建读/写端 + 通知上层（这里可能 await 任意久，绝不能持 rds）
            let rd = Arc::new(Mutex::new(RedisMQReader::new()));
            let wr = make_writer(rname.clone());
            {
                let mut f_handle = f.as_ref().lock().await;
                f_handle.redis_mq_cb(rd.clone(), wr.clone()).await;
            }
            // ③ 短锁：登记（并发时以先登记的那份为准）
            let mut rds_ref = rds.as_ref().lock().await;
            rds_ref.entry(rname.clone()).or_insert((rd.clone(), wr));
            rds_ref.get(&rname).map(|(rd, _)| rd.clone()).unwrap_or(rd)
        }
    };

    // ④ 锁外分发：只持这一条读端的锁
    let mut rd_ref = reader.as_ref().lock().await;
    rd_ref.cb(msg).await;
}

pub fn create_channel_key(name:String) -> String {
    return format!("{}:channel", name);
}

pub fn create_host_cache_key(name:String) -> String {
    return format!("{}:host", name);
}

// ⚠ 重建 redis 连接的错误分支**只能**用 `try_lock()` / `lock().await`。
//
// 这里曾经用 `tokio::sync::Mutex::blocking_lock()`：它在 async 上下文里必然 panic
// （"Cannot block the current thread from within a runtime"），而这条分支只有 redis
// 命令失败时才会走到 —— 一次瞬时 redis 错误（redis 重启 / 连接被断）就把整个 hub 的
// Rust redis 客户端永久搞死：之后每次 redis 操作都 panic，直到重启进程。
//
// 线上表现：`entry_gate_service` 报 `rust future panicked: unknown error`，
// 场景服永远建不起到 gate 的连接，客户端 select 回 ok 却永远拿不到自己的实体。
/// 一个 MQ 对端：(读端, 写端)。
pub type RedisMQPeer = (
    Arc<Mutex<RedisMQReader>>,
    Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
);
/// `rds`：对端名字 → (读端, 写端)。只在**查表 / 登记**这两个瞬间短暂持锁，
/// 任何回调都必须在锁外调（见 [`dispatch_mq_msg`]）。
pub type RdsMap = BTreeMap<String, RedisMQPeer>;

pub struct RedisService{
    lname: String,
    client: Arc<Mutex<Client>>,
    conn: Arc<Mutex<Connection>>,
    join: Option<JoinHandle<()>>,
    rds: Arc<Mutex<RdsMap>>
}

#[async_trait]
pub trait RedisMQListenCallback {
    async fn redis_mq_cb(&mut self, rd: Arc<Mutex<RedisMQReader>>, wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>);
}

impl RedisService {
    pub async fn new(host:String, lname:String) -> Result<RedisService, Box<dyn std::error::Error>> {
        let client = redis::Client::open(host)?;
        let conn = Arc::new(Mutex::new(client.get_connection()?));

        let rds: Arc<Mutex<RdsMap>> = Arc::new(Mutex::new(BTreeMap::new()));

        Ok(RedisService {
            lname: lname,
            client: Arc::new(Mutex::new(client)),
            conn: conn,
            join: None,
            rds: rds,
        })
    }

    pub async fn listen(
        host:String, 
        lname:String,
        close: Arc<Mutex<CloseHandle>>,
        f:Arc<Mutex<Box<dyn RedisMQListenCallback + Send + 'static>>>) -> Result<RedisService, Box<dyn std::error::Error>> 
    {
        trace!("redis mq listen:{}", lname);

        // 读连接坏了要能自己重建，所以先把 host 留一份（`Client::open` 会把 host 吃掉）
        let host_for_read = host.clone();
        let client = redis::Client::open(host)?;
        // 读写分开两条连接：BRPOP 是阻塞调用，空闲时最长持连接 1 秒。
        // 以前写（LPUSH/SET/锁）和它共用同一条连接 + 同一把 tokio Mutex，
        // DB 请求/续期会排在 BRPOP 的 1 秒超时后面；拆开后写路径不再被读阻塞。
        let conn = Arc::new(Mutex::new(client.get_connection()?));
        let read_conn = Arc::new(Mutex::new(client.get_connection()?));

        let rds: Arc<Mutex<RdsMap>> = Arc::new(Mutex::new(BTreeMap::new()));

        let service_lname = lname.clone();
        let service_conn = conn.clone();
        let service_rds = rds.clone();

        let _f_clone = f.clone();

        let _join = tokio::spawn(async move {
            // 读连接要能在错误路径上被替换，所以这里得是 mut
            let mut read_conn = read_conn;
            let mut retry_delay = RETRY_DELAY_MIN;
            loop {
                {
                    let _c_ref = close.as_ref().lock().await;
                    if _c_ref.is_closed() {
                        break;
                    }
                }

                let vec_data: Vec<Vec<u8>>;
                {
                    let pop_lname = lname.clone();
                    // 锁只护住这一次 brpop（它自己最长阻塞 1s）；出错要先放锁才能换连接
                    let pop_result = {
                        let mut _c = read_conn.as_ref().lock().await;
                        _c.brpop(pop_lname, 1.0)
                    };
                    match pop_result {
                        Err(e) => {
                            // ⚠ 这里以前是裸 `continue`：不退避、也不重建连接 ——
                            //   redis 一抖就变成 100% CPU 紧循环，而且这个进程永久失聪。
                            error!("RedisService brpop err:{}! rebuild + retry in {:?}", e, retry_delay);
                            // 重建是**同步 connect**（redis 不可达时能卡到 OS 超时），
                            // 丢到 blocking 池里做，别把这个 worker 也钉住
                            let rebuild_host = host_for_read.clone();
                            match tokio::task::spawn_blocking(move || rebuild_read_conn(&rebuild_host)).await {
                                Ok(Some(new_conn)) => read_conn = new_conn,
                                _ => { /* 重建失败：保留旧连接，下一轮再试 */ }
                            }
                            tokio::time::sleep(retry_delay).await;
                            retry_delay = next_retry_delay(retry_delay);
                            continue;
                        }
                        Ok(_d) => {
                            vec_data = _d;
                            // 成功一次就把退避复位，别让偶发错误把后续重试拖到 5s
                            retry_delay = RETRY_DELAY_MIN;
                        }
                    }
                    if vec_data.len() < 2 {
                        continue;
                    }
                }

                trace!("RedisService brpop vec_data:{:?}", vec_data);
                let data = vec_data[1].clone();
                let mut t = TBufferChannel::with_capacity(data.len(), 0);
                let _ = t.set_readable_bytes(&data);
                let mut i_prot = TCompactInputProtocol::new(t);
                let ev_data = match RedisMsg::read_from_in_protocol(&mut i_prot) {
                    Err(e) => {
                        error!("RedisMsg read_from_in_protocol loop err:{}!", e);
                        continue;
                    },
                    Ok(_d) => _d
                };

                trace!("RedisService brpop lname:{:?}", lname);

                let rname = match ev_data.server_name {
                    Some(v) => v,
                    None => {
                        error!("RedisMsg missing server_name, drop message");
                        continue;
                    }
                };
                let msg = match ev_data.msg {
                    Some(v) => v,
                    None => {
                        error!("RedisMsg missing msg, drop message");
                        continue;
                    }
                };
                dispatch_mq_msg(&rds, &_f_clone, rname, msg, |rname| {
                    let wr_lname = lname.clone();
                    Arc::new(Mutex::new(Box::new(RedisMQWriter::new(
                        conn.clone(),
                        wr_lname,
                        rname,
                    ))))
                })
                .await;
            }
        });

        Ok(RedisService {
            lname: service_lname,
            client: Arc::new(Mutex::new(client)),
            conn: service_conn,
            join: Some(_join),
            rds: service_rds
        })
    }

    pub async fn join(self) {
        if let Some(_join) = self.join {
            let _ = _join.await;
        }
    }

    pub async fn connect(&mut self, rname: String) -> Result<(Arc<Mutex<RedisMQReader>>, Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>), Box<dyn std::error::Error>> {
        trace!("redis mq connect:{}", rname);

        let mut rds_ref = self.rds.as_ref().lock().await;
        if let Some((arc_rmqrd, arc_rmqwr)) = rds_ref.get(&rname) {
            Ok((arc_rmqrd.clone(), arc_rmqwr.clone()))
        }
        else {
            let rd = Arc::new(Mutex::new(RedisMQReader::new()));
            let wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> = 
                Arc::new(Mutex::new(Box::new(RedisMQWriter::new(self.conn.clone(), self.lname.clone(), rname.clone()))));
    
            rds_ref.insert(rname, (rd.clone(), wr.clone()));
    
            Ok((rd, wr))
        }
    }

    /// 失败恢复：在当前 Arc 内部原地替换 Connection，让已经克隆了同一 Arc 的
    /// RedisMQWriter / 其它持有者都自动看到新连接（以前 `self.conn = Arc::new(...)`
    /// 只换掉 RedisService 自己那份，所有 writer 永久绑在坏连接上）。
    async fn reconnect_connection(conn: &Arc<Mutex<Connection>>, client: &Arc<Mutex<Client>>) {
        let new_conn = match client.try_lock() {
            Ok(c) => c.get_connection().ok(),
            Err(_) => None,
        };
        if let Some(new_conn) = new_conn {
            let mut guard = conn.as_ref().lock().await;
            *guard = new_conn;
        }
    }

    pub async fn acquire_lock(&mut self, lock_key: String, timeout: usize, max_retries: Option<usize>) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let value = Uuid::new_v4().to_string();
        let max = max_retries.unwrap_or(100);
        let mut attempts = 0;
        loop {
            // Atomic SET key value EX timeout NX
            let result: Result<Option<String>, RedisError> = {
                let mut conn_ref = self.conn.as_ref().lock().await;
                redis::cmd("SET")
                    .arg(&lock_key)
                    .arg(&value)
                    .arg("EX")
                    .arg(timeout)
                    .arg("NX")
                    .query(&mut *conn_ref)
            };
            let failed = match result {
                Ok(Some(_)) => return Ok(value),
                Ok(None) => false, // 锁被别人持有，稍后重试（不是连接错误，不重建）
                Err(_) => true,
            };
            attempts += 1;
            if attempts >= max {
                return Err("Redis acquire_lock timed out after max retries".into());
            }
            if failed {
                Self::reconnect_connection(&self.conn, &self.client).await;
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
        }
    }

    pub async fn release_lock(&mut self, lock_key: String, value: String, max_retries: Option<usize>) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let max = max_retries.unwrap_or(100);
        let mut attempts = 0;
        let script = redis::Script::new(
            "if redis.call('get',KEYS[1]) == ARGV[1] then return redis.call('del',KEYS[1]) else return 0 end"
        );
        loop {
            let result: Result<i32, RedisError> = {
                let mut conn_ref = self.conn.as_ref().lock().await;
                script.key(&lock_key).arg(&value).invoke(&mut *conn_ref)
            };
            match result {
                Ok(_) => return Ok(()),
                Err(_) => {
                    Self::reconnect_connection(&self.conn, &self.client).await;
                }
            }
            attempts += 1;
            if attempts >= max {
                return Err("Redis release_lock timed out after max retries".into());
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
        }
    }

    pub async fn set(&mut self, key: String, value: String, timeout: usize, max_retries: Option<usize>) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let max = max_retries.unwrap_or(100);
        let mut attempts = 0;
        loop {
            let ret: Result<(), RedisError> = {
                let mut conn_ref = self.conn.as_ref().lock().await;
                conn_ref.set_ex(key.clone(), value.clone(), timeout as u64)
            };
            match ret {
                Ok(_) => return Ok(()),
                Err(_) => {
                    Self::reconnect_connection(&self.conn, &self.client).await;
                }
            }
            attempts += 1;
            if attempts >= max {
                return Err("Redis set timed out after max retries".into());
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
        }
    }

    pub async fn get(&mut self, key: String, max_retries: Option<usize>) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let max = max_retries.unwrap_or(100);
        let mut attempts = 0;
        loop {
            // 注意用 Option<String>：key 不存在（Nil）是正常 miss，不能走错误分支去重建
            // 连接（旧代码把 Nil 当错误，100 次重试里反复新建 TCP 连接 + sleep，阻塞 500ms）。
            let ret: Result<Option<String>, RedisError> = {
                let mut conn_ref = self.conn.as_ref().lock().await;
                conn_ref.get(key.clone())
            };
            match ret {
                Ok(Some(v)) => return Ok(v),
                Ok(None) => return Ok(String::new()),
                Err(_) => {
                    Self::reconnect_connection(&self.conn, &self.client).await;
                }
            }
            attempts += 1;
            if attempts >= max {
                return Err("Redis get timed out after max retries".into());
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
        }
    }

    pub async fn expire(&mut self, key: String, timeout: usize, max_retries: Option<usize>) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let max = max_retries.unwrap_or(100);
        let mut attempts = 0;
        loop {
            let ret: Result<(), RedisError> = {
                let mut conn_ref = self.conn.as_ref().lock().await;
                conn_ref.expire(key.clone(), timeout as i64)
            };
            match ret {
                Ok(_) => return Ok(()),
                Err(_) => {
                    Self::reconnect_connection(&self.conn, &self.client).await;
                }
            }
            attempts += 1;
            if attempts >= max {
                return Err("Redis expire timed out after max retries".into());
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use async_trait::async_trait;
    use net::{NetReaderCallback, NetWriter};
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    struct DummyWriter;

    #[async_trait]
    impl NetWriter for DummyWriter {
        async fn send(&mut self, _buf: &[u8]) -> bool {
            true
        }
        async fn close(&mut self) {}
    }

    fn dummy_writer() -> Arc<Mutex<Box<dyn NetWriter + Send + 'static>>> {
        Arc::new(Mutex::new(Box::new(DummyWriter)))
    }

    /// 回调里**反向去锁 `rds`** —— 如果 `dispatch_mq_msg` 是持着 `rds` 调回调的，
    /// 这里就会永远等自己（tokio Mutex 不可重入）。
    struct ReentrantListenCallback {
        rds: Arc<Mutex<RdsMap>>,
    }

    #[async_trait]
    impl RedisMQListenCallback for ReentrantListenCallback {
        async fn redis_mq_cb(
            &mut self,
            _rd: Arc<Mutex<RedisMQReader>>,
            _wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
        ) {
            // 真实回调链会走到 `RedisService::connect`（它也锁 rds）
            let _ = self.rds.as_ref().lock().await;
        }
    }

    struct ReentrantReaderCallback {
        rds: Arc<Mutex<RdsMap>>,
    }

    #[async_trait]
    impl NetReaderCallback for ReentrantReaderCallback {
        async fn cb(&mut self, _data: Vec<u8>) {
            let _ = self.rds.as_ref().lock().await;
        }
    }

    /// H-D：分发新对端的消息时，用户的 `redis_mq_cb` 必须在**锁外**调。
    #[tokio::test]
    async fn dispatch_does_not_hold_rds_lock_during_user_callback() {
        let rds: Arc<Mutex<RdsMap>> = Arc::new(Mutex::new(BTreeMap::new()));
        let f: Arc<Mutex<Box<dyn RedisMQListenCallback + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(ReentrantListenCallback { rds: rds.clone() })));

        let r = tokio::time::timeout(
            Duration::from_millis(500),
            dispatch_mq_msg(&rds, &f, "peer_a".to_string(), vec![1u8], |_| dummy_writer()),
        )
        .await;
        assert!(
            r.is_ok(),
            "H-D: 回调里能拿到 rds 锁 → 说明 dispatch 是持锁调回调的（自重入）"
        );
        // 分发完应该已经登记进表
        assert!(rds.as_ref().lock().await.contains_key("peer_a"));
    }

    /// H-D：分发给**已有**对端时，reader 的 `cb` 也必须在锁外调。
    #[tokio::test]
    async fn dispatch_does_not_hold_rds_lock_during_reader_callback() {
        let rds: Arc<Mutex<RdsMap>> = Arc::new(Mutex::new(BTreeMap::new()));
        let f: Arc<Mutex<Box<dyn RedisMQListenCallback + Send + 'static>>> =
            Arc::new(Mutex::new(Box::new(ReentrantListenCallback { rds: rds.clone() })));

        let rd = Arc::new(Mutex::new(RedisMQReader::new()));
        rd.as_ref()
            .lock()
            .await
            .start(Arc::new(Mutex::new(Box::new(ReentrantReaderCallback {
                rds: rds.clone(),
            }))));
        {
            let mut m = rds.as_ref().lock().await;
            m.insert("peer_b".to_string(), (rd, dummy_writer()));
        }

        let r = tokio::time::timeout(
            Duration::from_millis(500),
            dispatch_mq_msg(&rds, &f, "peer_b".to_string(), vec![2u8], |_| dummy_writer()),
        )
        .await;
        assert!(
            r.is_ok(),
            "H-D: reader 回调里能拿到 rds 锁 → 说明 dispatch 是持锁调回调的"
        );
    }

    /// 退避序列：200ms 起翻倍，封顶 5s。不要退化成"原地空转"或"一退就 5s"。
    #[test]
    fn retry_delay_doubles_and_caps() {
        let mut d = RETRY_DELAY_MIN;
        let seq: Vec<u128> = (0..7)
            .map(|_| {
                let cur = d.as_millis();
                d = next_retry_delay(d);
                cur
            })
            .collect();
        assert_eq!(seq, vec![200, 400, 800, 1600, 3200, 5000, 5000]);
    }

    /// 连接重建：redis 不可达时必须**直接返回 None**（不 panic、不挂住），
    /// 让循环去打退避 —— 这是"redis 重启后能自愈"的那一半。
    #[tokio::test]
    async fn rebuild_read_conn_returns_none_when_unreachable() {
        let out = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(|| rebuild_read_conn("redis://127.0.0.1:1/")),
        )
        .await
        .expect("rebuild 不能挂住")
        .expect("blocking 任务不能 panic");
        assert!(out.is_none(), "连不上时必须返回 None");
    }
}
