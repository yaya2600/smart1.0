/*
 * rportfwd.c —— 2520/2540 端口转发 BOF（仅 Windows / Specter 加载）
 *
 * 干什么：在 agent 上监听一个端口，每来一个连接就连到指定目标，然后把两个
 * 方向上的字节原样互相搬运。Linux 侧对应 `ssh -L` 的「监听在远端」那种用法，
 * 也可以当成一次性的反向端口转发：把内网服务临时暴露到 agent 所在机器的
 * 某个端口上。
 *
 * 为什么用 BOF 而不是原生命令：这是「一次性、无状态」的转发——监听、连出、
 * 泵数据、断开，全部在一个可替换的 .o 里完成。agent 只提供 SlTcp* 桥接，
 * 不参与转发逻辑；换策略不用重编 agent。
 *
 * 注意：2520 SOCKS5 没有做成 BOF。core 侧的 SOCKS 是由操作端发起
 * `CommandSocket` 子命令（SocksProxyAdd / Connect / Write / Read / Close）
 * 驱动的长连接状态机，BOF 收不到这类后续子命令；它只能一次把活干完。
 * SOCKS5 继续由 agent 原生 socket 模块承担，详见 bofs/README.md。
 *
 * 入口：void go(char *args, int len)
 *   args（大端，字段顺序固定）：
 *     [bind_len u8][bind_ip utf8]        bind_len=0 表示绑 127.0.0.1
 *     [bind_port u16]                    0 表示让系统分配，结果会打印出来
 *     [target_len u8][target utf8]       目标主机名或 IP 文本
 *     [target_port u16]
 *     [connect_timeout_ms u32]           可选；缺省或 0 用 5000 ms
 *   尾部多余字节视为参数错误，整条命令不执行——宁可报错，不要按错位的
 *   字段去连一个莫名其妙的目标。
 *
 * 输出：全部走 BeaconOutput 普通文本（成功监听、每个连接、错误、退出），
 * 不做分片。转发本身不产生回执，避免把控制通道刷满。
 *
 * 生命周期：监听到的每个连接串行处理（处理完一个再 accept 下一个）。这样
 * 不需要多线程，也不会把 agent 的线程池占满。要并发就起多个 BOF 监听不同
 * 端口。每轮 accept / recv 都查 SlJobStopRequested()，操作员点停止后
 * 最多约 250 ms 退出。
 *
 * 不用 CRT：加载器只解析 ntdll/kernel32/gdi32/user32，malloc/memcpy 会变成
 * missing symbol。缓冲区一律 static，拷贝手写循环。
 */
#include <windows.h>
#include <stdint.h>

/* 本项目桥接导出，由 Specter 的 coffeeldr 按 __imp_ 前缀解析。 */
__declspec(dllimport) void BeaconOutput(int32_t type, const char *data, int32_t len);
__declspec(dllimport) int32_t SlJobStopRequested(void);
__declspec(dllimport) int64_t SlTcpListen(const char *bind_ip, uint16_t port);
__declspec(dllimport) uint16_t SlTcpPort(int64_t sock);
__declspec(dllimport) int64_t SlTcpAccept(int64_t listener, uint32_t timeout_ms);
__declspec(dllimport) int64_t SlTcpOpen(const char *host, uint16_t port, uint32_t timeout_ms);
__declspec(dllimport) int32_t SlTcpSend(int64_t sock, const void *buf, uint32_t len);
__declspec(dllimport) int32_t SlTcpRecv(int64_t sock, void *buf, uint32_t max_len, uint32_t timeout_ms);
__declspec(dllimport) int32_t SlTcpShutdown(int64_t sock, int32_t how);
__declspec(dllimport) int32_t SlTcpClose(int64_t sock);

/* 主机名 / IP 文本上限：线上长度字段是 u8，255 已经覆盖所有现实用法。 */
#define MAX_HOST 255u
/* accept 轮询上限，单位毫秒；决定停止操作的响应速度。 */
#define ACCEPT_TIMEOUT_MS 250u
/* 单方向 recv 等待上限；两个方向轮流等，空闲时一轮约 40 ms。 */
#define PUMP_TIMEOUT_MS 20u
/* 转发缓冲区：一次搬 64 KiB，减少往返次数。 */
#define BUF_CAP (64u * 1024u)
/* 连接超时缺省值，与 bof_net.rs 的 DEFAULT_CONNECT_TIMEOUT_MS 一致。 */
#define DEFAULT_CONNECT_TIMEOUT_MS 5000u
/* 关闭写方向（FIN）的 how 值，与 std::net::Shutdown::Write 对应。 */
#define SHUT_WR 2

/* 参数解析结果。.bss 由加载器零初始化，每次执行都是干净状态。 */
static char g_bind_ip[MAX_HOST + 1u];
static char g_target[MAX_HOST + 1u];
static uint16_t g_bind_port;
static uint16_t g_target_port;
static uint32_t g_connect_timeout_ms;
/* 输出拼装缓冲；一条消息不到 512 字节。 */
static char g_msg[512];
/* 转发数据缓冲。 */
static unsigned char g_buf[BUF_CAP];

static size_t text_len(const char *text)
{
    size_t n = 0;
    while (text[n] != '\0') { n++; }
    return n;
}

static uint16_t read_be_u16(const char *p)
{
    return (uint16_t)(((uint16_t)(unsigned char)p[0] << 8) | (uint16_t)(unsigned char)p[1]);
}

static uint32_t read_be_u32(const char *p)
{
    return ((uint32_t)(unsigned char)p[0] << 24) | ((uint32_t)(unsigned char)p[1] << 16)
         | ((uint32_t)(unsigned char)p[2] << 8) | (uint32_t)(unsigned char)p[3];
}

/* 追加字符串，返回新的写入位置；越界就停在末尾。 */
static size_t append(size_t pos, const char *text)
{
    while (*text != '\0' && pos + 1u < sizeof(g_msg)) {
        g_msg[pos++] = *text++;
    }
    g_msg[pos] = '\0';
    return pos;
}

/* 追加十进制整数。 */
static size_t append_u32(size_t pos, uint32_t value)
{
    char digits[10];
    size_t n = 0;
    do {
        digits[n++] = (char)('0' + (value % 10u));
        value /= 10u;
    } while (value > 0);
    while (n > 0 && pos + 1u < sizeof(g_msg)) {
        g_msg[pos++] = digits[--n];
    }
    g_msg[pos] = '\0';
    return pos;
}

/* 发一条文本回执；用实际长度而不是 strlen，避免缓冲区末尾状态影响输出。 */
static void say(size_t len)
{
    BeaconOutput(0, g_msg, (int32_t)len);
}

/* 把参数里的 [len u8][字节] 段拷进 NUL 结尾的静态缓冲。 */
static int copy_field(const char *args, int len, size_t *pos, char *dst)
{
    if (*pos + 1u > (size_t)len) { return 0; }
    unsigned int n = (unsigned char)args[*pos];
    (*pos)++;
    if (n > MAX_HOST || *pos + n > (size_t)len) { return 0; }
    for (unsigned int i = 0; i < n; i++) {
        dst[i] = args[*pos + i];
    }
    dst[n] = '\0';
    *pos += n;
    return 1;
}

/* 解析全部参数；成功返回 1，任何错位 / 截断 / 尾部多余都返回 0。 */
static int parse_args(char *args, int len)
{
    if (args == NULL || len < 6) { return 0; }
    size_t pos = 0;
    if (!copy_field(args, len, &pos, g_bind_ip)) { return 0; }
    if (pos + 2u > (size_t)len) { return 0; }
    g_bind_port = read_be_u16(args + pos);
    pos += 2u;
    if (!copy_field(args, len, &pos, g_target)) { return 0; }
    if (g_target[0] == '\0') { return 0; }
    if (pos + 2u > (size_t)len) { return 0; }
    g_target_port = read_be_u16(args + pos);
    pos += 2u;
    g_connect_timeout_ms = DEFAULT_CONNECT_TIMEOUT_MS;
    if (pos + 4u <= (size_t)len) {
        uint32_t value = read_be_u32(args + pos);
        pos += 4u;
        if (value != 0) { g_connect_timeout_ms = value; }
    }
    /* 尾部还有字节说明字段顺序对不上，拒绝执行。 */
    if (pos != (size_t)len) { return 0; }
    return 1;
}

/*
 * 双向泵：a / b 都是已连接的句柄。
 * 任一方向读到 EOF 就把另一侧的写方向关掉（传 FIN），反方向继续；
 * 两个方向都 EOF、任一侧写失败、或操作员点停止时结束。
 */
static void pump(int64_t a, int64_t b)
{
    int a_read_open = 1;
    int b_read_open = 1;
    while (a_read_open || b_read_open) {
        if (SlJobStopRequested()) { return; }
        int progress = 0;

        if (a_read_open) {
            int32_t n = SlTcpRecv(a, g_buf, BUF_CAP, PUMP_TIMEOUT_MS);
            if (n > 0) {
                progress = 1;
                if (SlTcpSend(b, g_buf, (uint32_t)n) != 0) { return; }
                /* 一次抽干 a 上已到的数据，减少方向切换。 */
                while ((n = SlTcpRecv(a, g_buf, BUF_CAP, 0)) > 0) {
                    if (SlTcpSend(b, g_buf, (uint32_t)n) != 0) { return; }
                }
            }
            if (n == 0 || n == -1) {
                a_read_open = 0;
                SlTcpShutdown(b, SHUT_WR);
            }
        }

        if (b_read_open) {
            int32_t n = SlTcpRecv(b, g_buf, BUF_CAP, PUMP_TIMEOUT_MS);
            if (n > 0) {
                progress = 1;
                if (SlTcpSend(a, g_buf, (uint32_t)n) != 0) { return; }
                while ((n = SlTcpRecv(b, g_buf, BUF_CAP, 0)) > 0) {
                    if (SlTcpSend(a, g_buf, (uint32_t)n) != 0) { return; }
                }
            }
            if (n == 0 || n == -1) {
                b_read_open = 0;
                SlTcpShutdown(a, SHUT_WR);
            }
        }

        /* 两个方向这一轮都没数据：让出 CPU，避免空转。 */
        if (!progress) { Sleep(1); }
    }
}

void go(char *args, int len)
{
    if (!parse_args(args, len)) {
        size_t p = append(0, "rportfwd: bad args; want [bind_len u8][bind][port u16]"
                             " + [target_len u8][target][port u16] + optional [timeout u32]");
        say(p);
        return;
    }

    const char *bind_text = g_bind_ip[0] == '\0' ? NULL : g_bind_ip;
    int64_t listener = SlTcpListen(bind_text, g_bind_port);
    if (listener <= 0) {
        size_t p = append(0, "rportfwd: listen failed on ");
        p = append(p, g_bind_ip[0] == '\0' ? "127.0.0.1" : g_bind_ip);
        p = append(p, ":");
        p = append_u32(p, g_bind_port);
        say(p);
        return;
    }

    uint16_t actual_port = SlTcpPort(listener);
    {
        size_t p = append(0, "rportfwd: listening ");
        p = append(p, g_bind_ip[0] == '\0' ? "127.0.0.1" : g_bind_ip);
        p = append(p, ":");
        p = append_u32(p, actual_port);
        p = append(p, " -> ");
        p = append(p, g_target);
        p = append(p, ":");
        p = append_u32(p, g_target_port);
        p = append(p, " (stop the job to exit)");
        say(p);
    }

    while (!SlJobStopRequested()) {
        int64_t client = SlTcpAccept(listener, ACCEPT_TIMEOUT_MS);
        if (client == -2) { continue; }        /* 本轮没人连，回去查停止标志 */
        if (client <= 0) {
            size_t p = append(0, "rportfwd: accept failed; listener closed");
            say(p);
            break;
        }

        int64_t upstream = SlTcpOpen(g_target, g_target_port, g_connect_timeout_ms);
        if (upstream <= 0) {
            size_t p = append(0, "rportfwd: connect ");
            p = append(p, g_target);
            p = append(p, ":");
            p = append_u32(p, g_target_port);
            p = append(p, " failed; connection dropped");
            say(p);
            SlTcpClose(client);
            continue;                          /* 监听口留着，等下一个连接 */
        }

        pump(client, upstream);

        SlTcpClose(upstream);
        SlTcpClose(client);
    }

    SlTcpClose(listener);
    {
        size_t p = append(0, "rportfwd: stopped");
        say(p);
    }
}