//! Spike A：编码输出 → HTTP 回调的端到端延迟与背压模型。
//!
//! 要回答的问题（文档 §2.5.5 未验证项）：
//! 1. Specter 现有 `HttpTransport` 每帧新建 TCP、带 `Connection: close`，
//!    在回环与局域网下每帧到底要花多少时间？
//! 2. HTTPS 每帧做一次完整 TLS 握手要花多少时间？这决定了实现阶段是否必须做连接复用。
//! 3. 编码线程应该按什么节拍出帧、队列多深、什么时候丢帧？
//!
//! 运行：`cargo run --offline --bin spike_a`
//!
//! 说明：所有时间都是本机回环实测。广域网的额外开销按「每多一个 RTT 加多少」
//! 单独给公式，不把回环数字冒充真实公网延迟。

use std::error::Error;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rcgen::{BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use specter::config::SpecterConfig;
use specter::transport::HttpTransport;

/// 编码一帧 1080p 的实测总耗时（Spike H：9.53 ms/帧，含 GPU 转换 + 硬件编码）。
const ENCODE_FRAME_MS: f64 = 9.53;
/// 30 fps 的单帧总预算（毫秒）。
const BUDGET_30FPS_MS: f64 = 1000.0 / 30.0;
/// 60 fps 的单帧总预算（毫秒）。
const BUDGET_60FPS_MS: f64 = 1000.0 / 60.0;
/// 常规体积的采样次数；次数越多抖动越小，40 次约 1 秒/档。
const ITERATIONS: usize = 40;
/// 大体积采样次数，降低总耗时。
const ITERATIONS_LARGE: usize = 20;
/// 预热次数，排除首次连接、证书解析、DNS 缓存等冷启动开销。
const WARMUP: usize = 3;
/// 单次请求头允许的最大字节数，仅用于防止探针被异常输入卡死。
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// 模拟「慢回调」时服务端延迟写响应的毫秒数。
const SLOW_CALLBACK_MS: u64 = 20;

/// 一组同体积样本的耗时统计。
struct Timing {
    /// 场景标签，用于打印表头。
    label: String,
    /// 单帧字节数。
    size: usize,
    /// 每次发送的墙钟耗时（毫秒）。
    samples_ms: Vec<f64>,
}

impl Timing {
    /// 平均值。
    fn mean(&self) -> f64 {
        if self.samples_ms.is_empty() {
            return f64::NAN;
        }
        self.samples_ms.iter().sum::<f64>() / self.samples_ms.len() as f64
    }

    /// 分位数，`p` 取 0.0–1.0；样本已排序后再调用。
    fn percentile(&self, p: f64) -> f64 {
        if self.samples_ms.is_empty() {
            return f64::NAN;
        }
        let mut sorted = self.samples_ms.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let idx = (((sorted.len() - 1) as f64) * p).round() as usize;
        sorted[idx]
    }

    /// 最大值。
    fn max(&self) -> f64 {
        self.samples_ms.iter().copied().fold(f64::NAN, f64::max)
    }

    /// 以 p50 估算的单连接吞吐（MiB/s）。
    fn throughput_mib(&self) -> f64 {
        let seconds = self.percentile(0.50) / 1000.0;
        if seconds <= 0.0 {
            return f64::NAN;
        }
        (self.size as f64 / (1024.0 * 1024.0)) / seconds
    }
}

/// 打印一行统计。
fn print_timing(t: &Timing) {
    println!(
        "{:<26} {:>7} KiB {:>8.2} {:>8.2} {:>8.2} {:>8.2} {:>9.1}",
        t.label,
        t.size / 1024,
        t.mean(),
        t.percentile(0.50),
        t.percentile(0.95),
        t.max(),
        t.throughput_mib()
    );
}

/// 生成一帧伪随机内容，避免全零数据被链路层特殊处理导致数字失真。
fn make_body(size: usize) -> Vec<u8> {
    let mut body = vec![0u8; size];
    let mut state: u32 = 0x1234_5678;
    for byte in &mut body {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *byte = (state >> 24) as u8;
    }
    body
}

/// 在缓冲区里找 HTTP 头结束位置（`\r\n\r\n` 的起始下标）。
fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// 从请求头里解析 `Content-Length`。
fn parse_content_length(headers: &[u8]) -> io::Result<usize> {
    let text = String::from_utf8_lossy(headers);
    for line in text.lines() {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                return value.trim().parse::<usize>().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "content-length 不是数字")
                });
            }
        }
    }
    Ok(0)
}

/// 读一个完整 HTTP 请求（头 + 体），返回体长度。
fn read_one_request<R: Read>(reader: &mut R) -> io::Result<usize> {
    let mut buf = Vec::with_capacity(16 * 1024);
    let mut tmp = [0u8; 16 * 1024];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        let n = reader.read(&mut tmp)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "请求头未收全对端就关闭"));
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX_HEADER_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "请求头超过上限"));
        }
    };

    let content_length = parse_content_length(&buf[..header_end])?;
    // 读头时可能已经顺带读进了部分请求体，先扣掉。
    let already = buf.len().saturating_sub(header_end + 4);
    let mut remaining = content_length.saturating_sub(already);
    while remaining > 0 {
        let n = reader.read(&mut tmp)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "请求体未收全对端就关闭"));
        }
        remaining = remaining.saturating_sub(n);
    }
    Ok(content_length)
}

/// 读一个 HTTP 响应，返回状态码与响应体。
fn read_one_response<R: Read>(reader: &mut R) -> io::Result<(u16, Vec<u8>)> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        let n = reader.read(&mut tmp)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "响应头未收全连接就关闭"));
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let status =
        header_text.split_whitespace().nth(1).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
    let content_length = header_text
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);

    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = reader.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);
    Ok((status, body))
}

/// 处理一条连接上的请求；`keep_alive` 为真时循环处理多条。
fn serve_requests<S: Read + Write>(
    stream: &mut S,
    delay: Duration,
    keep_alive: bool,
) -> io::Result<()> {
    loop {
        let body_len = match read_one_request(stream) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        };
        let _ = body_len;

        // 模拟慢回调：服务端在读完请求后延迟写响应。
        if !delay.is_zero() {
            thread::sleep(delay);
        }

        let response = if keep_alive {
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n"
        } else {
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        };
        stream.write_all(response.as_bytes())?;
        stream.flush()?;

        if !keep_alive {
            return Ok(());
        }
    }
}

/// 回环模拟服务端：可选明文/TLS、可选 keep-alive、可选响应延迟。
struct MockServer {
    /// 监听地址。
    addr: SocketAddr,
    /// 停止标志；置位后由一个唤醒连接打断阻塞的 accept。
    stop: Arc<AtomicBool>,
    /// 服务线程句柄。
    join: Option<thread::JoinHandle<()>>,
}

impl MockServer {
    /// 启动明文 HTTP 模拟服务端。
    fn plain(delay: Duration, keep_alive: bool) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let join = thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                if stop_thread.load(Ordering::SeqCst) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                let _ = serve_requests(&mut stream, delay, keep_alive);
            }
        });
        Ok(Self { addr, stop, join: Some(join) })
    }

    /// 启动 TLS 模拟服务端。
    fn tls(
        certs: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        delay: Duration,
        keep_alive: bool,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let config = Arc::new(config);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let join = thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                if stop_thread.load(Ordering::SeqCst) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                let conn = match rustls::ServerConnection::new(Arc::clone(&config)) {
                    Ok(conn) => conn,
                    Err(_) => continue,
                };
                let mut tls = rustls::StreamOwned::new(conn, stream);
                let _ = serve_requests(&mut tls, delay, keep_alive);
                // rustls 0.23 的客户端把「没有 close_notify 的 EOF」当成错误；
                // 模拟服务端必须显式发 close_notify，才等价于正常的 HTTPS 服务端。
                if !keep_alive {
                    tls.conn.send_close_notify();
                    let _ = tls.conn.complete_io(&mut tls.sock);
                }
            }
        });
        Ok(Self { addr, stop, join: Some(join) })
    }

    /// 返回监听端口。
    fn port(&self) -> u16 {
        self.addr.port()
    }

    /// 停止服务并回收线程。
    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // 自连一次，打断阻塞在 accept 上的线程。
        let _ = TcpStream::connect(self.addr);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if self.join.is_some() {
            self.stop();
        }
    }
}

/// 生成一套自签 CA + 服务器叶证书，返回（服务端证书链、私钥、CA PEM）。
fn make_certificates()
-> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>, String), Box<dyn Error>> {
    // CA：必须标成 CA 且允许签发证书，否则 rustls 不认它作信任锚。
    let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(DnType::CommonName, "Spike A Local CA");
    let ca_key = KeyPair::generate()?;
    let ca_cert = ca_params.self_signed(&ca_key)?;

    // 叶证书：SAN 用 127.0.0.1，客户端按 IP 连接时才能通过主机名校验。
    let mut leaf_params = CertificateParams::new(vec!["127.0.0.1".to_string()])?;
    leaf_params.distinguished_name.push(DnType::CommonName, "127.0.0.1");
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_key = KeyPair::generate()?;
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_cert, &ca_key)?;

    let chain = vec![leaf_cert.der().clone(), ca_cert.der().clone()];
    let key = PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into());
    Ok((chain, key, ca_cert.pem()))
}

/// 构造指向回环服务的 Specter 配置。
fn make_config(port: u16, scheme: &str, ca_pem: Option<String>) -> SpecterConfig {
    let mut config = SpecterConfig::default();
    config.callback_url = format!("{scheme}://127.0.0.1:{port}/agent");
    config.pinned_cert_pem = ca_pem;
    config
}

/// 用真实 `HttpTransport` 测一组样本。
fn bench_transport(
    label: &str,
    cfg: &SpecterConfig,
    size: usize,
    iters: usize,
) -> Result<Timing, Box<dyn Error>> {
    let transport = HttpTransport::new(cfg)?;
    let body = make_body(size);

    // 预热：排除首次连接、rustls 根证书解析等冷启动开销。
    for _ in 0..WARMUP {
        futures::executor::block_on(transport.send(&body))?;
    }

    let mut samples_ms = Vec::with_capacity(iters);
    for _ in 0..iters {
        let started = Instant::now();
        let response = futures::executor::block_on(transport.send(&body))?;
        samples_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        // 响应体固定为空；只做一次断言式检查，避免编译器把调用优化掉。
        if !response.is_empty() {
            return Err(format!("模拟服务端返回了非空响应：{} 字节", response.len()).into());
        }
    }

    Ok(Timing { label: label.to_string(), size, samples_ms })
}

/// TLS 连接复用客户端（只在探针里实现，用来量化「复用能省多少」）。
struct KeepAliveTls {
    stream: rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
    host: String,
    path: String,
}

impl KeepAliveTls {
    /// 建立一条持久 TLS 连接。
    fn connect(port: u16, ca_pem: &str) -> Result<Self, Box<dyn Error>> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut roots = rustls::RootCertStore::empty();
        for cert in rustls_pemfile::certs(&mut ca_pem.as_bytes()) {
            roots.add(cert?)?;
        }
        let config =
            rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
        let tcp = TcpStream::connect(("127.0.0.1", port))?;
        tcp.set_read_timeout(Some(Duration::from_secs(10)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(10)))?;
        let server_name = ServerName::try_from("127.0.0.1").map_err(|e| e.to_string())?;
        let conn = rustls::ClientConnection::new(Arc::new(config), server_name)?;
        let mut stream = rustls::StreamOwned::new(conn, tcp);
        // 先握手一次，后续请求复用同一条连接。
        while stream.conn.is_handshaking() {
            stream.conn.complete_io(&mut stream.sock)?;
        }
        Ok(Self { stream, host: "127.0.0.1".to_string(), path: "/agent".to_string() })
    }

    /// 在同一条连接上发一帧。
    fn post(&mut self, body: &[u8]) -> io::Result<()> {
        let request = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: SpikeA\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
            self.path,
            self.host,
            body.len()
        );
        self.stream.write_all(request.as_bytes())?;
        self.stream.write_all(body)?;
        self.stream.flush()?;
        let (status, _) = read_one_response(&mut self.stream)?;
        if status != 200 {
            return Err(io::Error::new(io::ErrorKind::Other, format!("非 200 响应：{status}")));
        }
        Ok(())
    }
}

/// 用持久 TLS 连接测一组样本。
fn bench_keepalive(
    label: &str,
    port: u16,
    ca_pem: &str,
    size: usize,
    iters: usize,
) -> Result<Timing, Box<dyn Error>> {
    let mut client = KeepAliveTls::connect(port, ca_pem)?;
    let body = make_body(size);
    for _ in 0..WARMUP {
        client.post(&body)?;
    }
    let mut samples_ms = Vec::with_capacity(iters);
    for _ in 0..iters {
        let started = Instant::now();
        client.post(&body)?;
        samples_ms.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(Timing { label: label.to_string(), size, samples_ms })
}

/// 打印流水线模型：编码 9.53 ms + 发送 p50。
fn model_row(label: &str, send_ms: f64) {
    let serial_ms = ENCODE_FRAME_MS + send_ms;
    let fps = 1000.0 / serial_ms;
    let slack30 = BUDGET_30FPS_MS - serial_ms;
    let slack60 = BUDGET_60FPS_MS - serial_ms;
    let verdict = if slack60 >= 0.0 {
        "可跑 60 fps"
    } else if slack30 >= 0.0 {
        "可跑 30 fps，跑不了 60 fps"
    } else {
        "连 30 fps 都保不住，必须丢帧或换通道"
    };
    println!(
        "{:<26} {:>9.2} {:>9.1} {:>12.1} {:>12.1}  {}",
        label, send_ms, fps, slack30, slack60, verdict
    );
}

/// 脚本入口。
fn main() -> Result<(), Box<dyn Error>> {
    // rustls 0.23 要求进程级显式安装 CryptoProvider；本探针在服务端建配置之前就要用到。
    let _ = rustls::crypto::ring::default_provider().install_default();
    println!("Spike A：编码输出 → HTTP 回调端到端延迟 / 背压模型");
    println!("编码基准：Spike H 实测 {ENCODE_FRAME_MS:.2} ms/帧（1080p，GPU 转换 + 硬件编码）");
    println!("每档采样 {ITERATIONS} 次（大帧 {ITERATIONS_LARGE} 次），预热 {WARMUP} 次\n");

    let sizes = [8 * 1024usize, 30 * 1024, 80 * 1024, 200 * 1024, 512 * 1024];
    let iters_for = |size: usize| if size >= 512 * 1024 { ITERATIONS_LARGE } else { ITERATIONS };

    // ---------- A1：现有明文 HTTP 路径 ----------
    println!("== A1. 现有 HTTP 路径（每帧新建 TCP + Connection: close，回环）==");
    println!(
        "{:<26} {:>10} {:>8} {:>8} {:>8} {:>8} {:>9}",
        "场景", "体积", "均值ms", "p50", "p95", "最大", "MiB/s"
    );
    let mut http_80k = 0.0f64;
    for &size in &sizes {
        let mut server = MockServer::plain(Duration::ZERO, false)?;
        let cfg = make_config(server.port(), "http", None);
        let timing = bench_transport("HTTP close（现有路径）", &cfg, size, iters_for(size))?;
        if size == 80 * 1024 {
            http_80k = timing.percentile(0.50);
        }
        print_timing(&timing);
        server.stop();
    }
    println!();

    // ---------- A2：现有 HTTPS 路径（每帧完整握手） ----------
    println!("== A2. 现有 HTTPS 路径（每帧完整 TCP + TLS 握手，回环）==");
    println!(
        "{:<26} {:>10} {:>8} {:>8} {:>8} {:>8} {:>9}",
        "场景", "体积", "均值ms", "p50", "p95", "最大", "MiB/s"
    );
    let (chain, key, ca_pem) = make_certificates()?;
    let mut https_80k = 0.0f64;
    for &size in &sizes {
        let mut server = MockServer::tls(chain.clone(), key.clone_key(), Duration::ZERO, false)?;
        let cfg = make_config(server.port(), "https", Some(ca_pem.clone()));
        let timing = bench_transport("HTTPS 每帧握手", &cfg, size, iters_for(size))?;
        if size == 80 * 1024 {
            https_80k = timing.percentile(0.50);
        }
        print_timing(&timing);
        server.stop();
    }
    println!();

    // ---------- A3：TLS 连接复用（探针内原型） ----------
    println!("== A3. TLS 连接复用（探针内原型，单连接 keep-alive）==");
    println!(
        "{:<26} {:>10} {:>8} {:>8} {:>8} {:>8} {:>9}",
        "场景", "体积", "均值ms", "p50", "p95", "最大", "MiB/s"
    );
    let mut keepalive_80k = 0.0f64;
    for &size in &sizes {
        let mut server = MockServer::tls(chain.clone(), key.clone_key(), Duration::ZERO, true)?;
        let timing =
            bench_keepalive("HTTPS keep-alive", server.port(), &ca_pem, size, iters_for(size))?;
        if size == 80 * 1024 {
            keepalive_80k = timing.percentile(0.50);
        }
        print_timing(&timing);
        server.stop();
    }
    println!();

    // ---------- A4：慢回调（服务端延迟 20 ms 写响应） ----------
    println!("== A4. 慢回调：服务端延迟 {SLOW_CALLBACK_MS} ms 写响应（80 KiB，明文）==");
    println!(
        "{:<26} {:>10} {:>8} {:>8} {:>8} {:>8} {:>9}",
        "场景", "体积", "均值ms", "p50", "p95", "最大", "MiB/s"
    );
    let slow_80k = {
        let mut server = MockServer::plain(Duration::from_millis(SLOW_CALLBACK_MS), false)?;
        let cfg = make_config(server.port(), "http", None);
        let timing = bench_transport("HTTP 慢回调", &cfg, 80 * 1024, ITERATIONS)?;
        print_timing(&timing);
        server.stop();
        timing.percentile(0.50)
    };
    println!();

    // ---------- A5：流水线模型 ----------
    println!("== A5. 流水线模型（串行：编码 {ENCODE_FRAME_MS:.2} ms + 发送 p50）==");
    println!(
        "{:<26} {:>9} {:>9} {:>12} {:>12}  {}",
        "传输", "发送p50", "串行fps", "30fps余量ms", "60fps余量ms", "结论"
    );
    model_row("HTTP close（现有）", http_80k);
    model_row("HTTPS 每帧握手", https_80k);
    model_row("HTTPS keep-alive", keepalive_80k);
    model_row("HTTP 慢回调 20ms", slow_80k);
    println!();

    // ---------- A6：带宽与握手增量 ----------
    let frame_kib = 80.0f64;
    let bitrate_30 = frame_kib * 1024.0 * 8.0 * 30.0 / 1_000_000.0;
    let handshake_extra = https_80k - http_80k;
    let keepalive_saving = https_80k - keepalive_80k;
    println!("== A6. 关键差值 ==");
    println!("80 KiB/帧 @30 fps ≈ {bitrate_30:.1} Mbps（纯码流，不含协议头）");
    println!("TLS 每帧握手相对明文多花：{handshake_extra:.2} ms/帧");
    println!("TLS 连接复用相对每帧握手省：{keepalive_saving:.2} ms/帧");
    println!("慢回调 20 ms 相对回环多花：{:.2} ms/帧", slow_80k - http_80k);
    println!();

    // ---------- A7：结论（数值来自上面的实测，不硬编码结论） ----------
    println!("== A7. 结论与实现约束 ==");
    println!(
        "1. 现有 HTTP 路径 80 KiB 单帧 p50 = {http_80k:.2} ms；串行上限 = {:.1} fps。",
        1000.0 / (ENCODE_FRAME_MS + http_80k)
    );
    println!(
        "2. 现有 HTTPS 路径每帧握手 p50 = {https_80k:.2} ms；串行上限 = {:.1} fps。",
        1000.0 / (ENCODE_FRAME_MS + https_80k)
    );
    println!(
        "3. TLS 复用后 p50 = {keepalive_80k:.2} ms；串行上限 = {:.1} fps。",
        1000.0 / (ENCODE_FRAME_MS + keepalive_80k)
    );
    println!(
        "4. 慢回调 20 ms 时 p50 = {slow_80k:.2} ms；串行上限 = {:.1} fps。",
        1000.0 / (ENCODE_FRAME_MS + slow_80k)
    );
    println!("5. 广域网估算：每帧若新建连接，至少多付 1 个 TCP RTT + 1–2 个 TLS RTT；");
    println!("   公网 RTT 40 ms 时，每帧光握手就 ≥ 80–120 ms，30 fps 不可能成立。");
    println!("   因此实现阶段：明文 HTTP 可沿用现有路径；HTTPS 必须复用连接，或改走已有长连接。");
    println!("6. 背压策略：编码线程与发送线程解耦，中间放容量 2 的有界队列；");
    println!("   发送线程跟不上时丢最旧帧（drop-oldest），绝不无限堆积；");
    println!("   编码线程不按固定 33 ms 死等，而是按「本帧已耗时」补足到 33.3 ms。");
    Ok(())
}
