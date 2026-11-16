//! 注册重试与会话恢复的回归测试。
//!
//! 对应缺陷：旧实现只重试 3 次就退出进程，master 重启后 Phantom 永久失联。
//! 现在注册阶段无限重试（kill date 除外），因此这里断言「超过旧预算仍然成功」。
//!
//! 注意：这些用例必须跑真实时钟。HttpTransport 的请求超时由 tokio 定时器实现，
//! 在 start_paused 下 runtime 会把「等待服务端应答」直接判成超时，注册因此永远重试；
//! 代价是最坏约 7 s 的真实指数退避，相对一次可靠的回归验证可以接受。

use std::error::Error;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use red_cell_common::crypto::encrypt_agent_data;

use super::super::PhantomAgent;
use super::super::session_recovery::{
    RECOVERY_BACKOFF_MAX_MS, RECOVERY_BACKOFF_START_MS, SESSION_FAILURE_STREAK_LIMIT,
};
use super::{read_http_request, write_http_response};
use crate::config::PhantomConfig;

/// 连续断开多少个连接之后才放行一次成功注册。
///
/// 取 4：刻意大于旧实现的 3 次重试预算，确保「重试次数被重新加回上限」时会失败。
const TRANSPORT_FAILURES_BEFORE_SUCCESS: usize = 4;

/// 连续返回多少次无效响应之后才放行一次成功注册。
///
/// 取 2：非传输错误（解析/解密失败）同样属于「换新会话才能恢复」的场景。
const INVALID_RESPONSES_BEFORE_SUCCESS: usize = 2;

/// 用监听地址构造一个只连本机测试服务端的代理实例。
fn agent_for(address: std::net::SocketAddr) -> PhantomAgent {
    let config = PhantomConfig {
        callback_url: format!("http://{address}/"),
        sleep_delay_ms: 0,
        ..PhantomConfig::default()
    };
    PhantomAgent::new(config).expect("agent construction")
}

/// 生成服务端应当返回的合法 INIT 应答（加密后的 agent_id）。
fn valid_ack(agent: &PhantomAgent) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>> {
    Ok(encrypt_agent_data(
        &agent.session_crypto.key,
        &agent.session_crypto.iv,
        &agent.agent_id.to_le_bytes(),
    )?)
}

/// 阈值之前仍按普通错误处理，不触发重注册。
#[test]
fn failure_streak_below_limit_keeps_retrying() {
    assert!(!PhantomAgent::session_failure_limit_reached(1));
    assert!(!PhantomAgent::session_failure_limit_reached(SESSION_FAILURE_STREAK_LIMIT - 1));
}

/// 达到阈值即判定会话失效，阈值以上的连击同样成立。
#[test]
fn failure_streak_at_or_above_limit_triggers_reregistration() {
    assert!(PhantomAgent::session_failure_limit_reached(SESSION_FAILURE_STREAK_LIMIT));
    assert!(PhantomAgent::session_failure_limit_reached(SESSION_FAILURE_STREAK_LIMIT + 5));
}

/// 退避上限必须不小于起始值，否则退避会立刻反向收敛。
#[test]
fn backoff_bounds_are_sane() {
    // 先落到局部变量再比较：直接把两个常量写进 assert 会被 clippy 判成
    // 「断言恒为真」（assertions_on_constants），而这正是本用例要守的契约。
    let start = RECOVERY_BACKOFF_START_MS;
    let max = RECOVERY_BACKOFF_MAX_MS;
    assert!(max > start, "退避上限必须大于起始值");
}

/// 第一次就成功：不产生额外连接，CTR 偏移来自 INIT 应答。
#[tokio::test]
async fn registration_succeeds_on_first_attempt() -> Result<(), Box<dyn Error + Send + Sync>> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    let mut agent = agent_for(address);
    let ack = valid_ack(&agent)?;

    let server = thread::spawn(move || -> Result<(), Box<dyn Error + Send + Sync>> {
        let (mut stream, _) = listener.accept()?;
        let _body = read_http_request(&mut stream)?;
        write_http_response(&mut stream, &ack)?;
        Ok(())
    });

    agent.register_with_retry().await;

    assert_eq!(agent.ctr_offset, 1);
    server.join().map_err(|_| "server thread panicked")??;
    Ok(())
}

/// 一次传输失败后成功：注册必须自动重试，而不是把错误抛给调用方。
#[tokio::test]
async fn registration_retries_transport_failure() -> Result<(), Box<dyn Error + Send + Sync>> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    let mut agent = agent_for(address);
    let ack = valid_ack(&agent)?;

    let server = thread::spawn(move || -> Result<(), Box<dyn Error + Send + Sync>> {
        // 第一个连接立刻关闭 → 客户端读到连接重置，映射为 Transport 错误。
        let (stream, _) = listener.accept()?;
        drop(stream);
        let (mut stream, _) = listener.accept()?;
        let _body = read_http_request(&mut stream)?;
        write_http_response(&mut stream, &ack)?;
        Ok(())
    });

    agent.register_with_retry().await;

    assert_eq!(agent.ctr_offset, 1);
    server.join().map_err(|_| "server thread panicked")??;
    Ok(())
}

/// 连续失败超过旧实现的 3 次预算后仍能注册成功（master 重启后的核心场景）。
#[tokio::test]
async fn registration_retries_past_former_attempt_budget()
-> Result<(), Box<dyn Error + Send + Sync>> {
    let connection_count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&connection_count);

    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    let mut agent = agent_for(address);
    let ack = valid_ack(&agent)?;

    let server = thread::spawn(move || -> Result<(), Box<dyn Error + Send + Sync>> {
        for _ in 0..TRANSPORT_FAILURES_BEFORE_SUCCESS {
            let (stream, _) = listener.accept()?;
            counter.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
        let (mut stream, _) = listener.accept()?;
        counter.fetch_add(1, Ordering::SeqCst);
        let _body = read_http_request(&mut stream)?;
        write_http_response(&mut stream, &ack)?;
        Ok(())
    });

    agent.register_with_retry().await;

    // 退避在暂停时钟下瞬时推进，这里只验证「重试次数不受上限约束」。
    assert_eq!(connection_count.load(Ordering::SeqCst), TRANSPORT_FAILURES_BEFORE_SUCCESS + 1);
    assert_eq!(agent.ctr_offset, 1);
    server.join().map_err(|_| "server thread panicked")??;
    Ok(())
}

/// 非传输错误（无效应答）同样重试：换新会话后服务端才会返回合法应答。
#[tokio::test]
async fn registration_retries_invalid_response() -> Result<(), Box<dyn Error + Send + Sync>> {
    let connection_count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&connection_count);

    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    let mut agent = agent_for(address);
    let ack = valid_ack(&agent)?;

    let server = thread::spawn(move || -> Result<(), Box<dyn Error + Send + Sync>> {
        for _ in 0..INVALID_RESPONSES_BEFORE_SUCCESS {
            let (mut stream, _) = listener.accept()?;
            counter.fetch_add(1, Ordering::SeqCst);
            let _body = read_http_request(&mut stream)?;
            // 垃圾应答 → parse_init_ack 返回 Crypto/InvalidResponse，都不属于 Transport。
            write_http_response(&mut stream, b"not-a-valid-ack")?;
        }
        let (mut stream, _) = listener.accept()?;
        counter.fetch_add(1, Ordering::SeqCst);
        let _body = read_http_request(&mut stream)?;
        write_http_response(&mut stream, &ack)?;
        Ok(())
    });

    agent.register_with_retry().await;

    assert_eq!(connection_count.load(Ordering::SeqCst), INVALID_RESPONSES_BEFORE_SUCCESS + 1);
    assert_eq!(agent.ctr_offset, 1);
    server.join().map_err(|_| "server thread panicked")??;
    Ok(())
}
