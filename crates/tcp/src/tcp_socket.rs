use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::io::{ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::sync::Mutex;
use async_trait::async_trait;
use tracing::{trace, error};

use net::{NetReaderCallback, NetReaderCloseCallback, NetWriter, NetReader, NetPack, notify_close};

pub struct TcpReader {
    rd: ReadHalf<TcpStream>
}

impl TcpReader {
    pub fn new(_rd: ReadHalf<TcpStream>) -> TcpReader {
        TcpReader { 
            rd: _rd
        }
    }
}

impl NetReader for TcpReader {
    fn start(self, f: Arc<Mutex<Box<dyn NetReaderCallback + Send + 'static>>>, close: Option<Arc<Mutex<Box<dyn NetReaderCloseCallback + Send + 'static>>>>) -> JoinHandle<()>
    {
        trace!("TcpReader NetReader start!");

        let mut _p = self;
        let f_clone = f.clone();
        tokio::spawn(async move {
            let mut buf = vec![0; 65536];
            let mut net_pack = NetPack::new();

            loop {
                match _p.rd.read(&mut buf).await {
                    Ok(0) => {
                        error!("network recv 0!");
                        notify_close(&close).await;
                        return;
                    },
                    Ok(n) => {
                        net_pack.input(&buf[..n]);
                        loop {
                            match net_pack.try_get_pack() {
                                Ok(Some(data)) => {
                                    let mut f_handle = f_clone.as_ref().lock().await;
                                    f_handle.cb(data).await;
                                    trace!("process data end!");
                                },
                                Ok(None) => break,
                                Err(err) => {
                                    error!("network pack error:{:?}!", err);
                                    notify_close(&close).await;
                                    return;
                                }
                            }
                        }
                    },
                    Err(err) => {
                        error!("network err:{}!", err);
                        notify_close(&close).await;
                        return;
                    }
                }
            }
        })
    }
}

/// 带超时的 `write_all`。
///
/// ⚠ 必须有超时：调用方（hub 的 `send_gate_msg` / `send_hub_msg`）是 **Python 主线程持 GIL +
/// 持 `HubServer` 锁**进来的，`write_all` 一旦卡住就是整个 hub 进程冻死（H-B）。
///
/// 超时后**直接 shutdown 写半边**：这一帧可能已经写出去一半，再往同一条流里写就会串帧，
/// 上层拿到 `false` 必须把连接当死连接。
async fn write_all_with_timeout<W>(wr: &mut W, buf: &[u8], limit: std::time::Duration) -> bool
where
    W: tokio::io::AsyncWrite + Unpin,
{
    match tokio::time::timeout(limit, tokio::io::AsyncWriteExt::write_all(wr, buf)).await {
        Ok(Ok(())) => true,
        Ok(Err(err)) => {
            error!("tcp write failed: {}", err);
            false
        }
        Err(_) => {
            error!("tcp write timeout after {:?}, shutdown", limit);
            let _ = tokio::io::AsyncWriteExt::shutdown(wr).await;
            false
        }
    }
}

pub struct TcpWriter {
    wr: WriteHalf<TcpStream>,
    /// 复用发送缓冲：以前每条消息都 `vec![0;4]` 再整包拷一份，
    /// 现在长度头和数据都写进同一块缓冲，一次 `write_all` 发出去。
    buf: Vec<u8>,
}

impl TcpWriter {
    pub fn new(_wr: WriteHalf<TcpStream>) -> TcpWriter {
        TcpWriter {
            wr: _wr,
            buf: Vec::with_capacity(256),
        }
    }
}

#[async_trait]
impl NetWriter for TcpWriter {
    async fn send(&mut self, buf: &[u8]) -> bool {
        let len = buf.len() as u32;
        self.buf.clear();
        self.buf.reserve(4 + buf.len());
        self.buf.extend_from_slice(&len.to_le_bytes());
        self.buf.extend_from_slice(buf);

        write_all_with_timeout(&mut self.wr, &self.buf, net::SEND_TIMEOUT).await
    }

    async fn close(&mut self) {
        let _ = self.wr.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWrite;

    /// "永远写不进去"的流：`poll_write` 一直 `Pending` —— 等价于对端不读包、socket 缓冲塞满。
    struct StuckWriter;

    impl AsyncWrite for StuckWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Pending
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// H-B 的最小复现：写不进去时必须在超时后返回 `false`，不能把调用方（持 GIL + 持
    /// `HubServer` 锁的 Python 主线程）永远挂住。
    #[tokio::test]
    async fn write_all_with_timeout_gives_up_on_stuck_peer() {
        let limit = std::time::Duration::from_millis(50);
        let started = std::time::Instant::now();
        let ok = write_all_with_timeout(&mut StuckWriter, b"hello", limit).await;
        let elapsed = started.elapsed();

        assert!(!ok, "写不进去时必须返回 false");
        assert!(elapsed >= limit, "应当等满 timeout 才放弃，实际 {:?}", elapsed);
        assert!(elapsed < limit + std::time::Duration::from_secs(1), "不能比 timeout 多等太多");
    }

    /// 对端正常时不能误伤。
    #[tokio::test]
    async fn write_all_with_timeout_succeeds_normally() {
        let mut buf: Vec<u8> = Vec::new();
        let ok = write_all_with_timeout(&mut buf, b"hello", net::SEND_TIMEOUT).await;
        assert!(ok);
        assert_eq!(buf, b"hello");
    }
}
