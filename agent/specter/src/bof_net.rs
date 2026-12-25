//! BOF 可用的最小 TCP 桥接（`SlTcp*` 导出）。
//!
//! BOF 是跑在 agent 线程里的 COFF 片段，摸不到 Rust 的 socket 类型，也没有
//! CRT。这里用线程局部的整数句柄表，把「监听 / 接受 / 连接 / 收发 / 关闭」
//! 包成一组 C ABI 函数，由 `beacon_api::resolve_beacon_api` 按 `__imp_SlTcp*`
//! 解析。句柄只在当前 BOF 线程有效：BOF 结束（线程退出）时句柄表随之析构，
//! socket 自动关闭，不需要 BOF 逐个清理。
//!
//! 返回约定（和 C 侧 `bofs/rportfwd/rportfwd.c` 一一对应）：
//! - 句柄从 1 开始，0 表示无效；负数表示错误。
//! - `SlTcpRecv` 返回 `>0` 字节数、`0` 对端关闭、`-1` 错误、`-2` 超时。
//! - `SlTcpAccept` 返回 `-2` 表示超时（回去查停止标志），`-1` 表示句柄无效。
//!
//! 为什么不用 Winsock 直接给 BOF 用：WSAStartup / 句柄回收 / 阻塞超时三件事
//! 在无 CRT 的 BOF 里都要自己写，而且 BOF 崩溃时泄漏的是 agent 进程的 socket。
//! 放在 agent 侧统一管，C 代码只剩协议本身。

#![allow(unsafe_code)] // 本模块只是对 std::net 的 C ABI 封装，安全性由 BOF 调用方保证

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CStr;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::os::raw::c_char;
use std::time::{Duration, Instant};

use tracing::warn;

/// 默认监听地址：BOF 传空指针时绑回环，避免把 SOCKS 口暴露到公网。
const DEFAULT_LISTEN_IP: &str = "127.0.0.1";
/// `SlTcpOpen` 的 `timeout_ms=0` 时的默认连接超时，防止 BOF 漏传参数挂死线程。
const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 5_000;
/// 发送超时：对端不读时 `write_all` 不能把 BOF 线程永久挂死。
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// 非阻塞 accept 的轮询间隔：10 ms 足够让停止标志及时生效，又不空转 CPU。
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// 句柄表里的一张嘴：监听口或已建立连接。
enum BofSocket {
    /// `SlTcpListen` 建的监听口。
    Listener(TcpListener),
    /// `SlTcpOpen` 或 `SlTcpAccept` 建的连接。
    Stream(TcpStream),
}

/// 当前 BOF 线程私有的句柄表。
#[derive(Default)]
struct SocketTable {
    /// 下一个要发的句柄；从 1 开始，0 永远无效。
    next_handle: i64,
    /// 句柄 → socket。线程结束表析构，socket 自动关闭。
    sockets: HashMap<i64, BofSocket>,
}

impl SocketTable {
    /// 发一个新句柄并把 socket 收进来。
    fn insert(&mut self, socket: BofSocket) -> i64 {
        self.next_handle += 1;
        let handle = self.next_handle;
        self.sockets.insert(handle, socket);
        handle
    }
}

thread_local! {
    /// 每个 BOF 线程一份句柄表：不同 BOF 之间不会串句柄，线程退出即回收。
    static BOF_SOCKETS: RefCell<SocketTable> = RefCell::new(SocketTable::default());
}

/// 把 BOF 传进来的 NUL 结尾字符串拷成 `String`；空指针返回 `None`。
///
/// 用 `to_str()` 而不是 `to_string_lossy()`：路径 / 主机名必须能原样交给
/// 系统解析器，静默替换非法字节只会得到「connect 到某个别的地址」。
unsafe fn read_c_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: 调用方（BOF）保证指针指向 NUL 结尾的可读字符串。
    let cstr = unsafe { CStr::from_ptr(ptr) };
    cstr.to_str().ok().map(str::to_owned)
}

/// `int64_t SlTcpListen(const char *bind_ip, uint16_t port)`
///
/// `bind_ip` 为 NULL 时绑 `127.0.0.1`；`port=0` 表示让系统分配，之后用
/// `SlTcpPort` 取实际端口。返回监听句柄，失败返回 -1。
pub(crate) unsafe extern "C" fn sl_tcp_listen(bind_ip: *const c_char, port: u16) -> i64 {
    // SAFETY: 空指针有默认值兜底，非空指针按 read_c_string 的契约读取。
    let ip = unsafe { read_c_string(bind_ip) }.unwrap_or_else(|| DEFAULT_LISTEN_IP.to_string());
    let addr = red_cell_common::net::format_host_port(&ip, port);
    let listener = match TcpListener::bind(&addr) {
        Ok(listener) => listener,
        Err(e) => {
            warn!(%addr, error = %e, "SlTcpListen: bind failed");
            return -1;
        }
    };
    // 非阻塞是 SlTcpAccept 轮询停止标志的前提；设不上就别发句柄。
    if let Err(e) = listener.set_nonblocking(true) {
        warn!(%addr, error = %e, "SlTcpListen: set_nonblocking failed");
        return -1;
    }
    BOF_SOCKETS.with(|cell| cell.borrow_mut().insert(BofSocket::Listener(listener)))
}

/// `uint16_t SlTcpPort(int64_t sock)`
///
/// 取句柄对应的本地端口；监听口 `port=0` 时用它拿系统分配的端口。失败返回 0。
pub(crate) unsafe extern "C" fn sl_tcp_port(sock: i64) -> u16 {
    BOF_SOCKETS.with(|cell| {
        let table = cell.borrow();
        match table.sockets.get(&sock) {
            Some(BofSocket::Listener(listener)) => {
                listener.local_addr().map(|addr| addr.port()).unwrap_or(0)
            }
            Some(BofSocket::Stream(stream)) => {
                stream.local_addr().map(|addr| addr.port()).unwrap_or(0)
            }
            None => 0,
        }
    })
}

/// `int64_t SlTcpAccept(int64_t listener, uint32_t timeout_ms)`
///
/// 等待一个新连接。`timeout_ms=0` 表示只试一次；超时返回 -2，句柄无效或
/// accept 出错返回 -1，成功返回连接句柄。
pub(crate) unsafe extern "C" fn sl_tcp_accept(listener: i64, timeout_ms: u32) -> i64 {
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    loop {
        // 先在借用里完成 accept，再离开借用去插表：RefCell 不能在借用期间重入。
        let attempt = BOF_SOCKETS.with(|cell| {
            let table = cell.borrow();
            match table.sockets.get(&listener) {
                Some(BofSocket::Listener(listener)) => Some(listener.accept()),
                _ => None,
            }
        });
        match attempt {
            // 句柄不存在，或者拿一个连接句柄来 accept。
            None => return -1,
            Some(Ok((stream, _peer))) => {
                if let Err(e) = stream.set_nonblocking(false) {
                    warn!(error = %e, "SlTcpAccept: set_nonblocking(false) failed");
                    return -1;
                }
                // SOCKS 握手是多次往返的小包，Nagle 会让每步多等 40 ms。
                let _ = stream.set_nodelay(true);
                return BOF_SOCKETS
                    .with(|cell| cell.borrow_mut().insert(BofSocket::Stream(stream)));
            }
            Some(Err(e)) if e.kind() == ErrorKind::WouldBlock => {
                if timeout_ms == 0 || Instant::now() >= deadline {
                    return -2;
                }
                std::thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Some(Err(e)) => {
                warn!(error = %e, "SlTcpAccept: accept failed");
                return -1;
            }
        }
    }
}

/// `int64_t SlTcpOpen(const char *host, uint16_t port, uint32_t timeout_ms)`
///
/// 连目标主机，成功返回连接句柄。`host` 可以是域名或 IP 文本；`timeout_ms=0`
/// 用 5 秒默认值。域名解析出多个地址时逐个试，全失败返回 -1。
pub(crate) unsafe extern "C" fn sl_tcp_open(
    host: *const c_char,
    port: u16,
    timeout_ms: u32,
) -> i64 {
    // SAFETY: 空指针直接判失败，非空指针按 read_c_string 的契约读取。
    let host = match unsafe { read_c_string(host) } {
        Some(host) if !host.is_empty() => host,
        _ => return -1,
    };
    let timeout = if timeout_ms == 0 {
        Duration::from_millis(DEFAULT_CONNECT_TIMEOUT_MS)
    } else {
        Duration::from_millis(u64::from(timeout_ms))
    };
    let address = red_cell_common::net::format_host_port(&host, port);
    let addrs = match address.to_socket_addrs() {
        Ok(addrs) => addrs,
        Err(e) => {
            warn!(host = %host, port, error = %e, "SlTcpOpen: resolve failed");
            return -1;
        }
    };
    let mut last_error = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                if let Err(e) = stream.set_nonblocking(false) {
                    warn!(error = %e, "SlTcpOpen: set_nonblocking(false) failed");
                    return -1;
                }
                let _ = stream.set_nodelay(true);
                return BOF_SOCKETS
                    .with(|cell| cell.borrow_mut().insert(BofSocket::Stream(stream)));
            }
            Err(e) => last_error = Some(e),
        }
    }
    warn!(host = %host, port, error = ?last_error, "SlTcpOpen: connect failed");
    -1
}

/// `int32_t SlTcpSend(int64_t sock, const void *buf, uint32_t len)`
///
/// 整段写完才算成功：返回 0 成功，-1 失败。`len=0` 是合法的空写。
pub(crate) unsafe extern "C" fn sl_tcp_send(sock: i64, buf: *const u8, len: u32) -> i32 {
    if buf.is_null() && len > 0 {
        return -1;
    }
    BOF_SOCKETS.with(|cell| {
        let table = cell.borrow();
        let Some(BofSocket::Stream(stream)) = table.sockets.get(&sock) else {
            return -1;
        };
        if let Err(e) = stream.set_write_timeout(Some(SEND_TIMEOUT)) {
            warn!(error = %e, "SlTcpSend: set_write_timeout failed");
            return -1;
        }
        let data: &[u8] = if len == 0 {
            &[]
        } else {
            // SAFETY: 调用方保证 buf 指向至少 len 字节可读内存。
            unsafe { std::slice::from_raw_parts(buf, len as usize) }
        };
        // `impl Write for &TcpStream` 让我们在共享借用上写，不必把表里的值取出去。
        let mut writer: &TcpStream = stream;
        match writer.write_all(data) {
            Ok(()) => 0,
            Err(e) => {
                warn!(error = %e, "SlTcpSend: write failed");
                -1
            }
        }
    })
}

/// `int32_t SlTcpRecv(int64_t sock, void *buf, uint32_t max_len, uint32_t timeout_ms)`
///
/// `timeout_ms=0` 表示非阻塞，没数据立刻返回 -2。返回字节数 / 0(EOF) /
/// -1(错误) / -2(超时或暂时没数据)。
pub(crate) unsafe extern "C" fn sl_tcp_recv(
    sock: i64,
    buf: *mut u8,
    max_len: u32,
    timeout_ms: u32,
) -> i32 {
    if buf.is_null() || max_len == 0 {
        return -1;
    }
    BOF_SOCKETS.with(|cell| {
        // 阻塞读期间一直握着这张表的不可变借用：同一线程不会重入本模块，
        // 而别的 BOF 线程有自己的表，互不影响。
        let table = cell.borrow();
        let Some(BofSocket::Stream(stream)) = table.sockets.get(&sock) else {
            return -1;
        };
        let nonblocking = timeout_ms == 0;
        if let Err(e) = stream.set_nonblocking(nonblocking) {
            warn!(error = %e, "SlTcpRecv: set_nonblocking failed");
            return -1;
        }
        if !nonblocking
            && let Err(e) =
                stream.set_read_timeout(Some(Duration::from_millis(u64::from(timeout_ms))))
        {
            warn!(error = %e, "SlTcpRecv: set_read_timeout failed");
            return -1;
        }
        // SAFETY: 调用方保证 buf 可写 max_len 字节。
        let out = unsafe { std::slice::from_raw_parts_mut(buf, max_len as usize) };
        let mut reader: &TcpStream = stream;
        match reader.read(out) {
            Ok(0) => 0,
            Ok(n) => n as i32,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => -2,
            Err(e) => {
                warn!(error = %e, "SlTcpRecv: read failed");
                -1
            }
        }
    })
}

/// `int32_t SlTcpShutdown(int64_t sock, int32_t how)`
///
/// 关闭一个方向，用来把 FIN 传给对端：`how` 1=读方向、2=写方向、3=双向。
/// 端口转发 BOF 在对端 EOF 时调用 `SlTcpShutdown(other, 2)`，让另一侧也收到
/// 结束信号；直接用 `SlTcpClose` 会把反方向也一起掐断。返回 0 成功 / -1 失败。
pub(crate) unsafe extern "C" fn sl_tcp_shutdown(sock: i64, how: i32) -> i32 {
    let mode = match how {
        1 => Shutdown::Read,
        2 => Shutdown::Write,
        3 => Shutdown::Both,
        _ => return -1,
    };
    BOF_SOCKETS.with(|cell| {
        let table = cell.borrow();
        match table.sockets.get(&sock) {
            Some(BofSocket::Stream(stream)) => match stream.shutdown(mode) {
                Ok(()) => 0,
                Err(e) => {
                    warn!(error = %e, how, "SlTcpShutdown: shutdown failed");
                    -1
                }
            },
            // 监听口没有方向可关，未知句柄同理。
            _ => -1,
        }
    })
}

/// `int32_t SlTcpClose(int64_t sock)`
///
/// 关闭并释放句柄，返回 0；句柄不存在返回 -1（重复关闭不算错误灾难，
/// 但要让 BOF 能看出自己写错了）。
pub(crate) unsafe extern "C" fn sl_tcp_close(sock: i64) -> i32 {
    let removed = BOF_SOCKETS.with(|cell| cell.borrow_mut().sockets.remove(&sock));
    match removed {
        Some(_) => 0,
        None => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    /// 测试用 C 字符串（内容不含 NUL）。
    fn cstr(text: &str) -> CString {
        CString::new(text).expect("测试字符串不应包含 NUL 字节")
    }

    #[test]
    fn listen_accept_send_recv_roundtrip() {
        let ip = cstr("127.0.0.1");
        // SAFETY: 传入的是有效的 NUL 结尾字符串指针。
        let listener = unsafe { sl_tcp_listen(ip.as_ptr(), 0) };
        assert!(listener > 0, "listen 应返回正句柄，实际 {listener}");
        // SAFETY: 句柄来自上面的 listen。
        let port = unsafe { sl_tcp_port(listener) };
        assert!(port > 0, "端口 0 应由系统分配，实际 {port}");

        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("连本地监听口失败");
            stream.write_all(b"ping").expect("写 ping 失败");
            let mut buf = [0u8; 4];
            stream.read_exact(&mut buf).expect("读 pong 失败");
            assert_eq!(&buf, b"pong");
        });

        // SAFETY: 句柄有效，2 秒足够本机握手。
        let server = unsafe { sl_tcp_accept(listener, 2_000) };
        assert!(server > 0, "accept 应返回正句柄，实际 {server}");

        let mut buf = [0u8; 16];
        let mut got = 0usize;
        while got < 4 {
            // SAFETY: buf 有 16 字节，句柄有效。
            let n =
                unsafe { sl_tcp_recv(server, buf.as_mut_ptr().add(got), (4 - got) as u32, 2_000) };
            assert!(n > 0, "recv 应收到数据，实际 {n}");
            got += n as usize;
        }
        assert_eq!(&buf[..4], b"ping");

        // SAFETY: buf 有效，句柄有效。
        assert_eq!(unsafe { sl_tcp_send(server, b"pong".as_ptr(), 4) }, 0);
        client.join().expect("客户端线程 panic");

        // SAFETY: 句柄有效；第二次关闭必须报 -1。
        assert_eq!(unsafe { sl_tcp_close(server) }, 0);
        assert_eq!(unsafe { sl_tcp_close(server) }, -1);
        assert_eq!(unsafe { sl_tcp_close(listener) }, 0);
    }

    #[test]
    fn recv_timeout_returns_minus_two() {
        let ip = cstr("127.0.0.1");
        // SAFETY: 有效字符串指针。
        let listener = unsafe { sl_tcp_listen(ip.as_ptr(), 0) };
        assert!(listener > 0);
        // SAFETY: 句柄来自上面的 listen。
        let port = unsafe { sl_tcp_port(listener) };
        assert!(port > 0);

        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("连接失败");
            std::thread::sleep(Duration::from_millis(300));
            stream.write_all(b"x").expect("写失败");
        });

        // SAFETY: 句柄有效。
        let server = unsafe { sl_tcp_accept(listener, 2_000) };
        assert!(server > 0);
        let mut buf = [0u8; 8];
        // SAFETY: buf 有效，100 ms 内对端故意不发数据。
        let timed_out = unsafe { sl_tcp_recv(server, buf.as_mut_ptr(), 8, 100) };
        assert_eq!(timed_out, -2, "100 ms 内无数据应返回超时");

        client.join().expect("客户端线程 panic");
        // SAFETY: 句柄有效。
        unsafe { sl_tcp_close(server) };
        unsafe { sl_tcp_close(listener) };
    }

    #[test]
    fn open_connects_and_reports_bad_handle() {
        let ip = cstr("127.0.0.1");
        // SAFETY: 有效字符串指针。
        let listener = unsafe { sl_tcp_listen(ip.as_ptr(), 0) };
        assert!(listener > 0);
        // SAFETY: 句柄有效。
        let port = unsafe { sl_tcp_port(listener) };
        assert!(port > 0);

        // 句柄表是线程局部的（一个 BOF = 一个线程），所以客户端必须在自己的
        // 线程里 listen/open：跨线程传句柄本来就该失效，那不是 bug。
        let client = std::thread::spawn(move || {
            let host = cstr("127.0.0.1");
            // SAFETY: 有效字符串指针。
            let handle = unsafe { sl_tcp_open(host.as_ptr(), port, 2_000) };
            assert!(handle > 0, "open 应成功，实际 {handle}");
            // SAFETY: buf 有效。
            assert_eq!(unsafe { sl_tcp_send(handle, b"abc".as_ptr(), 3) }, 0);
            let mut buf = [0u8; 4];
            // SAFETY: buf 有效；对端读完后关闭，拿 EOF(0) 或超时(-2) 都算正常。
            let after = unsafe { sl_tcp_recv(handle, buf.as_mut_ptr(), 4, 500) };
            assert!(after == 0 || after == -2, "对端关闭后应返回 EOF 或超时，实际 {after}");
            // SAFETY: 句柄有效。
            unsafe { sl_tcp_close(handle) };
        });

        // SAFETY: 句柄有效。
        let accepted = unsafe { sl_tcp_accept(listener, 2_000) };
        assert!(accepted > 0, "accept 应成功");
        let mut buf = [0u8; 8];
        let mut got = 0usize;
        while got < 3 {
            // SAFETY: buf 有 8 字节，句柄有效。
            let n = unsafe {
                sl_tcp_recv(accepted, buf.as_mut_ptr().add(got), (3 - got) as u32, 2_000)
            };
            assert!(n > 0, "recv 应收到数据，实际 {n}");
            got += n as usize;
        }
        assert_eq!(&buf[..3], b"abc");
        // SAFETY: 句柄有效。
        unsafe { sl_tcp_close(accepted) };
        unsafe { sl_tcp_close(listener) };
        client.join().expect("客户端线程 panic");

        // SAFETY: 空指针走「无主机名」分支，必然失败。
        assert_eq!(unsafe { sl_tcp_open(std::ptr::null(), 1, 100) }, -1);
        // SAFETY: 不存在的句柄。
        assert_eq!(unsafe { sl_tcp_close(9_999) }, -1);
    }
    #[test]
    fn shutdown_write_propagates_eof() {
        let ip = cstr("127.0.0.1");
        // SAFETY: 有效字符串指针。
        let listener = unsafe { sl_tcp_listen(ip.as_ptr(), 0) };
        assert!(listener > 0);
        // SAFETY: 句柄来自上面的 listen。
        let port = unsafe { sl_tcp_port(listener) };
        assert!(port > 0);

        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("连接失败");
            let mut buf = [0u8; 4];
            // 对端 shutdown(write) 之后，本端 read 必须拿到 0（EOF），
            // 这样端口转发才能把 FIN 原样传给目标。
            let n = stream.read(&mut buf).expect("读失败");
            assert_eq!(n, 0, "shutdown(write) 后应读到 EOF");
        });

        // SAFETY: 句柄有效。
        let server = unsafe { sl_tcp_accept(listener, 2_000) };
        assert!(server > 0);
        // SAFETY: 句柄有效，2 = 关闭写方向。
        assert_eq!(unsafe { sl_tcp_shutdown(server, 2) }, 0);
        // SAFETY: 监听口没有方向可关。
        assert_eq!(unsafe { sl_tcp_shutdown(listener, 2) }, -1);
        // SAFETY: 未知 how。
        assert_eq!(unsafe { sl_tcp_shutdown(server, 9) }, -1);
        // SAFETY: 句柄有效。
        unsafe { sl_tcp_close(server) };
        unsafe { sl_tcp_close(listener) };
        client.join().expect("客户端线程 panic");
    }
}
