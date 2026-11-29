//! RDP 文本剪贴板双向探针：不带界面，验证「本地 → 远端粘贴」与「远端 → 本地回传」。
//!
//! 用法（账号只走环境变量，不写进仓库）：
//!   SMARTLINK_RDP_HOST / SMARTLINK_RDP_PORT / SMARTLINK_RDP_USER / SMARTLINK_RDP_PASS
//!   SMARTLINK_RDP_DOMAIN（可选）
//!
//! 流程：
//! 1. 把标记文本写进本机系统剪贴板，并调 `set_clipboard` 让协议层向远端通告格式；
//! 2. 用 RDP 输入 Win+R 打开运行框，输入 notepad 回车；
//! 3. 在记事本里 Ctrl+V：服务端会向客户端取剪贴板数据，走
//!    `on_format_data_request` → 按需读系统剪贴板；
//! 4. 再 Ctrl+A、Ctrl+C：远端文本回流，客户端 `next_clipboard` 应拿到同一段标记；
//! 5. 打印 PASS / FAIL，最后用 Alt+F4 关掉记事本（不保存）。
//!
//! 这个探针只做手工排障与回归，不参与产品构建；删掉也不影响主程序。

use std::env;
use std::time::{Duration, Instant};

use smartlink_core::remote::input::RdpInputEvent;
use smartlink_core::remote::rdp::{RdpConnectOptions, RdpConnection};

/// 打开记事本后等待窗口就绪的时间：太快发 Ctrl+V 会打到桌面上。
const NOTEPAD_READY_WAIT: Duration = Duration::from_secs(3);
/// 每一步按键之间的间隔：RDP 输入是异步的，连发太快远端会合并或丢事件。
const KEY_STEP_WAIT: Duration = Duration::from_millis(120);
/// 等远端回流剪贴板文本的超时。
const CLIPBOARD_WAIT: Duration = Duration::from_secs(8);

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("smartlink_remote=info")),
        )
        .with_target(true)
        .init();

    let host = env::var("SMARTLINK_RDP_HOST")?;
    let port = env::var("SMARTLINK_RDP_PORT").map_or(Ok(3389_u16), |v| v.parse())?;
    let username = env::var("SMARTLINK_RDP_USER")?;
    let password = env::var("SMARTLINK_RDP_PASS")?;
    let domain = env::var("SMARTLINK_RDP_DOMAIN").ok().filter(|v| !v.is_empty());

    // 带时间戳的标记：保证远端回流的一定是本次内容，而不是上一次残留。
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let marker = format!("SMARTLINK-CLIP-{stamp}");

    // ① 本机系统剪贴板先写入标记：协议回调按需读取时会拿到同一份内容。
    {
        let mut clipboard = arboard::Clipboard::new()?;
        clipboard.set_text(marker.clone())?;
    }
    println!("probe: local clipboard={marker}");

    let options = RdpConnectOptions {
        host: host.clone(),
        port,
        username,
        password,
        domain,
        width: 1280,
        height: 720,
    };
    let connection = RdpConnection::connect(0, options).await?;

    // ② 等第一帧，确认桌面已经接管，否则输入会打空。
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if connection.next_frame(Duration::from_millis(300)).await?.is_some() {
            break;
        }
    }
    println!("probe: desktop ready");

    // ③ 通告本地剪贴板格式；远端之后按 Ctrl+V 时才会来取数据。
    connection.set_clipboard(marker.clone()).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;

    // ④ Win+R → notepad → 回车。
    send_combo(&connection, "MetaLeft", "KeyR").await?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    connection
        .send_input(&[RdpInputEvent::Text { text: "notepad".to_owned() }])
        .await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    send_key(&connection, "Enter").await?;
    tokio::time::sleep(NOTEPAD_READY_WAIT).await;

    // ⑤ 远端粘贴：这一步会触发服务端向客户端请求剪贴板数据。
    send_combo(&connection, "ControlLeft", "KeyV").await?;
    tokio::time::sleep(Duration::from_secs(2)).await;

    // ⑥ 远端全选复制：文本经 CLIPRDR 回流到客户端。
    send_combo(&connection, "ControlLeft", "KeyA").await?;
    send_combo(&connection, "ControlLeft", "KeyC").await?;

    let mut received: Option<String> = None;
    let wait_deadline = Instant::now() + CLIPBOARD_WAIT;
    while Instant::now() < wait_deadline {
        if let Some(text) = connection.next_clipboard(Duration::from_millis(300)).await? {
            println!("probe: remote clipboard text={text:?}");
            received = Some(text);
            break;
        }
    }

    // ⑦ 关掉记事本：Alt+F4；内容未保存会弹确认，探针不处理，留给人工或 SSH 清理。
    send_combo(&connection, "AltLeft", "F4").await?;

    match received {
        Some(text) if text.trim_end_matches('\0') == marker => {
            println!("probe: PASS 双向剪贴板一致");
        }
        Some(text) => {
            println!("probe: FAIL 回流文本不一致：期望 {marker:?} 实际 {text:?}");
        }
        None => {
            println!("probe: FAIL 没有收到远端回流文本");
        }
    }

    let _ = connection.close().await;
    Ok(())
}

/// 发一个修饰键组合：修饰键按下 → 主键按下/抬起 → 修饰键抬起。
async fn send_combo(
    connection: &RdpConnection,
    modifier: &str,
    key: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    connection
        .send_input(&[
            RdpInputEvent::Key { code: modifier.to_owned(), pressed: true },
            RdpInputEvent::Key { code: key.to_owned(), pressed: true },
            RdpInputEvent::Key { code: key.to_owned(), pressed: false },
            RdpInputEvent::Key { code: modifier.to_owned(), pressed: false },
        ])
        .await?;
    tokio::time::sleep(KEY_STEP_WAIT).await;
    Ok(())
}

/// 发一次单键按下/抬起。
async fn send_key(
    connection: &RdpConnection,
    key: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    connection
        .send_input(&[
            RdpInputEvent::Key { code: key.to_owned(), pressed: true },
            RdpInputEvent::Key { code: key.to_owned(), pressed: false },
        ])
        .await?;
    tokio::time::sleep(KEY_STEP_WAIT).await;
    Ok(())
}

