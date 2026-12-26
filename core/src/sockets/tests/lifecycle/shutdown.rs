use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::oneshot;

use super::super::super::{SocketRelayError, SocksServerHandle};
use super::super::{sample_agent, test_manager};

#[tokio::test]
async fn socks_server_handle_shutdown_signals_graceful_exit() {
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let graceful_exit = Arc::new(AtomicBool::new(false));
    let graceful_exit_task = Arc::clone(&graceful_exit);
    let task = tokio::spawn(async move {
        tokio::select! {
            _ = shutdown_rx => graceful_exit_task.store(true, Ordering::SeqCst),
            _ = std::future::pending::<()>() => {}
        }
    });
    let mut handle = SocksServerHandle {
        local_addr: "127.0.0.1:0".to_owned(),
        shutdown: Some(shutdown_tx),
        task,
    };

    handle.shutdown();

    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !handle.task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("shutdown task should finish");
    assert!(graceful_exit.load(Ordering::SeqCst));
    assert!(handle.shutdown.is_none());
}

#[tokio::test]
async fn socks_server_handle_port_returns_error_for_invalid_local_addr() {
    let task = tokio::spawn(async move {
        std::future::pending::<()>().await;
    });
    let handle =
        SocksServerHandle { local_addr: "invalid-address".to_owned(), shutdown: None, task };

    assert!(matches!(
        handle.port(),
        Err(SocketRelayError::InvalidLocalAddress { local_addr }) if local_addr == "invalid-address"
    ));
}

/// 停在 SOCKS5 握手阶段的客户端连接任务必须随 listener shutdown 一起被中止，
/// 不能留下没有人回收的半握手任务继续持有 socket。
#[tokio::test]
async fn listener_shutdown_aborts_in_flight_client_handshake() -> std::io::Result<()> {
    let (_database, registry, manager) =
        test_manager().await.map_err(|error| std::io::Error::other(error.to_string()))?;
    registry
        .insert(sample_agent(0xDEAD_BEEF))
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;

    let start = manager
        .add_socks_server(0xDEAD_BEEF, "0")
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let addr = start
        .rsplit(" on ")
        .next()
        .ok_or_else(|| std::io::Error::other(format!("缺少监听地址：{start}")))?
        .to_owned();

    // 连上后不发送任何 SOCKS5 握手数据，让服务端子任务停在协商读取上。
    let mut client = TcpStream::connect(&addr).await?;
    tokio::time::sleep(Duration::from_millis(20)).await;

    manager
        .remove_socks_server(0xDEAD_BEEF, "0")
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;

    let mut buf = [0_u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(1), client.read(&mut buf))
        .await
        .map_err(|_| std::io::Error::other("listener 停机后半握手连接仍未被关闭"))?;
    match read {
        Ok(0) | Err(_) => {}
        Ok(read) => {
            return Err(std::io::Error::other(format!(
                "半握手连接不应收到数据，实际读到 {read} 字节"
            )));
        }
    }

    Ok(())
}
