use std::sync::Arc;
use std::time::Duration;

use tokio::io::{self};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio::sync::Mutex;
use async_trait::async_trait;
use tracing::{trace, info, error};

use close_handle::CloseHandle;
use crate::tcp_socket::{TcpReader, TcpWriter};

pub struct TcpServer{
    join: JoinHandle<()>
}

#[async_trait]
pub trait TcpListenCallback {
    async fn cb(&mut self, rd: TcpReader, wr: TcpWriter);
}

/// `CloseHandle` 只有 AtomicBool，没有 Notify 通道；100ms 轮询足够让退出不被 accept 拖住。
async fn wait_close(close: Arc<Mutex<CloseHandle>>) {
    loop {
        {
            let c_ref = close.as_ref().lock().await;
            if c_ref.is_closed() {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

impl TcpServer {
    pub async fn listen(
        host:String, 
        close: Arc<Mutex<CloseHandle>>,
        f:Arc<Mutex<Box<dyn TcpListenCallback + Send + 'static>>>) -> Result<TcpServer, Box<dyn std::error::Error>> 
    {
        trace!("tcp accept start:{}!", host);
        let _listener = TcpListener::bind(host.clone()).await?;
        trace!("TcpListener bind:{} complete", host);

        let _f_clone = f.clone();
        let _join = tokio::spawn(async move {
            loop {
                {
                    let _c_ref = close.as_ref().lock().await;
                    if _c_ref.is_closed() {
                        break;
                    }
                }
                
                let _s_listen = tokio::select! {
                    biased;
                    _ = wait_close(close.clone()) => break,
                    _r = _listener.accept() => _r,
                };
                let (socket, addr) = match _s_listen {
                    Err(e) => {
                        error!("TcpServer listener loop err:{}!", e);
                        continue;
                    },
                    Ok(_s) => _s
                };

                info!("New TCP connection from: {}", addr);

                if let Err(e) = socket.set_nodelay(true) {
                    // 对端 RST / 适配层偶发失败不应该 panic 杀掉整个 accept 循环（P2-7）。
                    error!("TcpServer set_nodelay failed addr:{} err:{}", addr, e);
                }
                let (rd, wr) = io::split(socket);
                {
                    let mut f_handle = _f_clone.as_ref().lock().await;
                    f_handle.cb(TcpReader::new(rd), TcpWriter::new(wr)).await;
                };          
            }
        });

        Ok(TcpServer {
            join: _join
        })
    }

    pub async fn join(self) {
        let _ = self.join.await;
    }

}