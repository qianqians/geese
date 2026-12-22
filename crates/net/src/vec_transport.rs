use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::rc::Rc;
use std::sync::{Arc, Mutex as StdMutex};

use tokio::sync::Mutex;

use crate::NetWriter;

/// 一个"写进 Vec<u8>"的 thrift 写传输：**空间不够自动扩容**。
///
/// 为什么需要它（踩过的坑）：
///   thrift 0.17 的 `TBufferChannel::write()` 写满是**短写** ——
///   `let nwrite = min(buf.len(), cap - pos)`，而 `TCompactOutputProtocol` 不会重试，
///   所以**超过容量的消息会被静默截断**（对端解析失败 → "发不出去/客户端卡住"）。
///   而各服务原来都是 `TBufferChannel::with_capacity(0, 容量)`：
///     · gate → 客户端        16 KB
///     · hub  → dbproxy       16 MB  ← 每条消息一次 16MB 分配
///     · hub  → gate、redis MQ  1 MB
///   既浪费分配，又有"超过容量就截断"的隐患。这个实现按需扩容，没有长度上限。
///
/// ⚠ 内部用 `Rc<RefCell<Vec<u8>>>` 而不是 `Arc<Mutex<Vec<u8>>>`：
///   每条消息 thrift 会调 10~50 次 `write()`，以前**每次都要锁一次 std Mutex**；
///   序列化本身是单线程同步完成的，用 RefCell 就够，省掉这些锁。
pub struct TVecTransport {
    buf: Rc<RefCell<Vec<u8>>>,
}

impl TVecTransport {
    fn new(buf: Rc<RefCell<Vec<u8>>>) -> TVecTransport {
        TVecTransport { buf }
    }
}

impl Read for TVecTransport {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Ok(0) // 只写不读
    }
}

impl Write for TVecTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // extend_from_slice 会自动扩容，永远不会短写
        self.buf.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 建一块新缓冲（每个 writer 一块即可）
pub fn new_buf() -> Arc<StdMutex<Vec<u8>>> {
    Arc::new(StdMutex::new(Vec::with_capacity(256)))
}

/// 用一块**可复用**的缓冲做"序列化 + 发送"。
///
/// * `serialize` 里用拿到的 `TVecTransport` 构造 thrift 协议把消息写进去
///   （net 不依赖 thrift，所以协议在调用方构造）
/// * 缓冲自动扩容 → 任意大小的消息都不会被截断
/// * 序列化完 `mem::take` 取出 Vec（只搬指针，零拷贝），发完把容量还回去，下一条不再分配
pub async fn send_via_buffer<F>(
    wr: &Arc<Mutex<Box<dyn NetWriter + Send + 'static>>>,
    buf: &Arc<StdMutex<Vec<u8>>>,
    serialize: F,
) -> bool
where
    F: FnOnce(TVecTransport) -> bool,
{
    let mut bytes = match serialize_to_bytes(buf, serialize) {
        Some(v) => v,
        None => return false,
    };

    let mut p_send = wr.as_ref().lock().await;
    let ok = p_send.send(&bytes).await;
    drop(p_send);

    bytes.clear();
    restore(buf, bytes);
    ok
}

/// 只序列化（不发），把字节交给调用方。
///
/// 给"需要 owned Vec 才能继续"的场景用（例如 redis MQ 要把 Vec 交给 lpush）。
pub fn serialize_to_bytes<F>(buf: &Arc<StdMutex<Vec<u8>>>, serialize: F) -> Option<Vec<u8>>
where
    F: FnOnce(TVecTransport) -> bool,
{
    // 把缓冲从共享槽里**取走**（只搬指针）：序列化全程不再碰 std Mutex。
    let owned = {
        let mut g = buf.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    };
    let cell = Rc::new(RefCell::new(owned));

    if !serialize(TVecTransport::new(cell.clone())) {
        // 序列化失败：把（可能已经写了一半的）缓冲还回去，调用方不能发半个包
        if let Ok(c) = Rc::try_unwrap(cell) {
            restore(buf, c.into_inner());
        }
        return None;
    }

    let bytes = match Rc::try_unwrap(cell) {
        Ok(c) => c.into_inner(),
        // 理论上不会发生（协议在 serialize 里就 drop 了）；真发生就退化成空包
        Err(_) => return None,
    };
    if bytes.is_empty() {
        restore(buf, bytes);
        return None; // 序列化失败（协议不完整）就不要发半个包
    }
    Some(bytes)
}

fn restore(buf: &Arc<StdMutex<Vec<u8>>>, mut bytes: Vec<u8>) {
    // 失败/发送完毕后归还的只是“容量”，绝不能把本次写入的半截内容一起带回去：
    // 旧实现只在 g.capacity() < bytes.capacity() 时直接 `*g = bytes`（len 可能 >0），
    // 下一次 mem::take 拿到的就是带脏前缀的 Vec，新包被拼坏（P2-4）。
    bytes.clear();
    let mut g = buf.lock().unwrap_or_else(|e| e.into_inner());
    if g.capacity() < bytes.capacity() {
        *g = bytes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_serialization_does_not_leave_dirty_buffer() {
        let buf = new_buf();
        let first = serialize_to_bytes(&buf, |mut t| {
            std::io::Write::write_all(&mut t, b"hello").is_ok()
        });
        assert_eq!(first.as_deref(), Some(&b"hello"[..]));

        let failed = serialize_to_bytes(&buf, |mut t| {
            let _ = std::io::Write::write_all(&mut t, b"garbage");
            false
        });
        assert!(failed.is_none());

        let next = serialize_to_bytes(&buf, |mut t| {
            std::io::Write::write_all(&mut t, b"ok").is_ok()
        });
        assert_eq!(next.as_deref(), Some(&b"ok"[..]));
    }
}
