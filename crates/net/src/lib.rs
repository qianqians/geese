pub mod vec_transport;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use async_trait::async_trait;
use tracing::error;

/// 一次 `send` 的上限。超时就当这条连接**坏了**（返回 false 并关掉写半边）。
///
/// 为什么必须有：hub 的两个发路径（`HubServer::send_gate_msg` / `send_hub_msg`）是
/// **Python 主线程持 GIL + 持 `HubServer` 锁**调进来的，而 `TcpWriter::send` 原来是裸
/// `write_all` —— 对端不读包（弱网 / 卡死 / 半开连接）就永远不返回，整个 hub 进程连
/// tick、asyncio、DB 线程一起冻住，consul /health 超时后被摘服务（H-B）。
/// 2s 与 gate 每连接 writer 任务里那个超时同口径。
pub const SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// 每个对端的发送队列容量（与 gate 的每连接队列同口径：1024 帧）。
pub const SEND_QUEUE_CAPACITY: usize = 1024;

/// 每对端的发送队列句柄。
pub type SendQueue = tokio::sync::mpsc::Sender<Arc<Vec<u8>>>;

pub fn new_send_channel() -> (SendQueue, tokio::sync::mpsc::Receiver<Arc<Vec<u8>>>) {
    tokio::sync::mpsc::channel(SEND_QUEUE_CAPACITY)
}

/// 起一个"写这条连接"的任务：从队列取帧 → 写 socket。
///
/// 这是 H-B 的正面修法：调用方（`send_gate_msg` / `send_hub_msg` / `send_db_msg`）只
/// **序列化 + `try_send`**，真正的 `write_all` 在这里做。于是 Python 主线程持 GIL +
/// 持 `HubServer` 锁进来的那段时间里**没有任何 socket I/O**，一个不读包的对端最多是
/// 把队塞满（`try_send` 返回 Full → 调用方把这条连接当死的），不会冻住整个进程。
///
/// 写失败就退出：队列随之关闭，后续 `try_send` 立刻 `Closed` → false。
///
/// ⚠ 必须在 tokio runtime 里调（内部 `tokio::spawn`）；hub 的 proxy 都是在
/// `rt.block_on` / 异步函数里构造的，满足这个前提。
pub fn spawn_writer_task(
    wr: Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
    mut rx: tokio::sync::mpsc::Receiver<Arc<Vec<u8>>>,
    what: String,
) {
    tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            // 只在这一帧写期间持 wr 锁：close 要拿这把锁
            let mut _w = wr.as_ref().lock().await;
            if !_w.send(bytes.as_slice()).await {
                error!("{} writer exit: send failed (queue closed)", what);
                break;
            }
        }
    });
}

/// 序列化 + 入队（**不等 socket**）。队列满 / 已关闭都返回 `false` = 这条连接废了。
pub fn send_bytes<F>(tx: &SendQueue, buf: &Arc<std::sync::Mutex<Vec<u8>>>, serialize: F) -> bool
where
    F: FnOnce(vec_transport::TVecTransport) -> bool,
{
    let bytes = match vec_transport::serialize_to_bytes(buf, serialize) {
        Some(v) => v,
        None => return false,
    };
    match tx.try_send(Arc::new(bytes)) {
        Ok(()) => true,
        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
            error!("send queue full ({}) — treat peer as dead", SEND_QUEUE_CAPACITY);
            false
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
    }
}

#[async_trait]
pub trait NetWriter {
    async fn send(&mut self, buf: &[u8]) -> bool;

    async fn close(&mut self);
}

#[async_trait]
pub trait NetReaderCallback {
    async fn cb(&mut self, data:Vec<u8>);
}

/// 连接关闭回调：读循环因失败/对端关闭而退出时触发，
/// 由 socket 持有者回收 writer 并注销上层 proxy。
#[async_trait]
pub trait NetReaderCloseCallback {
    async fn on_close(&mut self);
}

pub trait NetReader {
    fn start(self, 
        f: Arc<Mutex<Box<dyn NetReaderCallback + Send + 'static>>>,
        close: Option<Arc<Mutex<Box<dyn NetReaderCloseCallback + Send + 'static>>>>) -> JoinHandle<()>;
}

/// 触发连接关闭回调。读循环在所有退出路径上调用，保证 socket 与上层资源被回收。
pub async fn notify_close(close: &Option<Arc<Mutex<Box<dyn NetReaderCloseCallback + Send + 'static>>>>) {
    if let Some(cb) = close {
        let mut c = cb.lock().await;
        c.on_close().await;
    }
}

pub struct NetPack {
    buf: Vec<u8>,
    /// 已消费到的位置。以前每取一个包就 `buf.drain(0..n)`，一次 read 里有 n 个包时
    /// 就是 O(n²) 的 memmove；改成游标后只在攒够一轮后才压缩一次。
    pos: usize,
}

#[derive(Debug)]
pub enum NetPackError {
    /// 帧头声明的长度超过允许上限，连接应被丢弃。
    MessageTooLarge { size: usize },
}

impl NetPack {
    pub fn new() -> NetPack {
        NetPack {
            buf: Vec::new(),
            pos: 0,
        }
    }

    pub fn input(&mut self, data: &[u8]) {
        // 上一轮的字节已经全部消费掉：直接复用/清空，避免无限增长
        if self.pos >= self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos > 0 {
            // 还有半包没凑齐：先把已消费的前缀移掉，再追加新数据
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(data)
    }

    pub fn try_get_pack(&mut self) -> Result<Option<Vec<u8>>, NetPackError> {
        let avail = &self.buf[self.pos..];
        if avail.len() < 4 {
            return Ok(None);
        }

        let len0 = avail[0] as usize;
        let len1 = avail[1] as usize;
        let len2 = avail[2] as usize;
        let len3 = avail[3] as usize;
        let new_pack_len: usize = len0 | len1 << 8 | len2 << 16 | len3 << 24;

        const MAX_MESSAGE_SIZE: usize = 16 * 1024 * 1024; // 16MB
        if new_pack_len > MAX_MESSAGE_SIZE {
            error!(
                "Message size {} exceeds maximum allowed size {} bytes, closing connection",
                new_pack_len, MAX_MESSAGE_SIZE
            );
            return Err(NetPackError::MessageTooLarge { size: new_pack_len });
        }

        if avail.len() < 4 + new_pack_len {
            return Ok(None);
        }

        let start = self.pos + 4;
        let end = start + new_pack_len;
        let out = self.buf[start..end].to_vec();
        self.pos = end;
        Ok(Some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut v = (payload.len() as u32).to_le_bytes().to_vec();
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn net_pack_parses_multiple_frames_in_one_read() {
        let mut pack = NetPack::new();
        let mut stream = frame(b"aaa");
        stream.extend_from_slice(&frame(b"bb"));
        stream.extend_from_slice(&frame(b"c"));
        pack.input(&stream);

        assert_eq!(pack.try_get_pack().unwrap(), Some(b"aaa".to_vec()));
        assert_eq!(pack.try_get_pack().unwrap(), Some(b"bb".to_vec()));
        assert_eq!(pack.try_get_pack().unwrap(), Some(b"c".to_vec()));
        assert_eq!(pack.try_get_pack().unwrap(), None);
    }

    #[test]
    fn net_pack_handles_frame_split_across_reads() {
        let mut pack = NetPack::new();
        let whole = frame(b"hello");
        pack.input(&whole[..2]);
        assert_eq!(pack.try_get_pack().unwrap(), None);
        pack.input(&whole[2..5]);
        assert_eq!(pack.try_get_pack().unwrap(), None);
        pack.input(&whole[5..]);
        assert_eq!(pack.try_get_pack().unwrap(), Some(b"hello".to_vec()));
        assert_eq!(pack.try_get_pack().unwrap(), None);
    }

    #[test]
    fn net_pack_keeps_half_frame_when_new_data_arrives() {
        let mut pack = NetPack::new();
        let mut stream = frame(b"one");
        let second = frame(b"two");
        stream.extend_from_slice(&second[..3]);
        pack.input(&stream);
        assert_eq!(pack.try_get_pack().unwrap(), Some(b"one".to_vec()));
        assert_eq!(pack.try_get_pack().unwrap(), None);
        pack.input(&second[3..]);
        assert_eq!(pack.try_get_pack().unwrap(), Some(b"two".to_vec()));
    }

    #[test]
    fn net_pack_rejects_oversize_frame() {
        let mut pack = NetPack::new();
        pack.input(&(17 * 1024 * 1024u32).to_le_bytes());
        assert!(matches!(
            pack.try_get_pack(),
            Err(NetPackError::MessageTooLarge { .. })
        ));
    }
}
