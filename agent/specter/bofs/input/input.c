/*
 * input.c —— 2600 输入注入 BOF（仅 Windows / Specter 加载器）
 *
 * 2600 是每秒几十批的高频命令，把「批次字节 -> SendInput 事件」的展开逻辑
 * 放进可替换的 .o，改注入策略不用重编 agent。
 * 入口 void go(char *args, int len)，args 为 2600 原生请求（大端）：
 *   [seq u32][count u8][事件...]
 * 事件标签（必须与 common/src/input/codec.rs 的 decode 逐值一致）：
 *   1 绝对移动 [x u16][y u16]   2 鼠标键 [btn u8(1..5)][down u8(0/1)]
 *   3 滚轮 [delta i16]          4 键盘 [vk u16][down u8(0/1)]
 *   5 文本 [len u16][utf8]      6 相对移动 [dx i16][dy i16]
 *
 * 成功时一个字都不输出（62.5 批/秒全回执会刷满控制通道），只有参数不合法
 * 或 SendInput 注入条数不符时才 BeaconOutput 一条错误文本。
 * 边解析边注入：一条文本最多 65535 字节，展开成 UTF-16 是十几万条 INPUT，
 * 按 64 条一片边填边发，切分边界与顺序同 Rust 原生实现一致。
 * 不用 CRT（malloc/memcpy/memset）：加载器只解析 ntdll/kernel32/gdi32/user32。
 */
#include <windows.h>
#include <stdint.h>

/* 本项目桥接导出，由 Specter 的 coffeeldr 按 __imp_ 前缀解析。 */
__declspec(dllimport) void BeaconOutput(int32_t type, const char *data, int32_t len);
__declspec(dllimport) int32_t SlJobStopRequested(void);

#define HEADER_LEN 5u        /* seq u32 + count u8 */
#define MAX_EVENTS 32u       /* 同 codec.rs INPUT_BATCH_MAX_EVENTS */
#define CHUNK_EVENTS 64u     /* 同 Rust SEND_INPUT_CHUNK_EVENTS */
#define ERROR_CAP 192u       /* 最长错误文本不到 128 字节 */

/* 鼠标键线上编号 1..5 对应左/右/中/X1/X2，下标 0..4。 */
static const DWORD g_button_down[5] = {
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XDOWN,
};
static const DWORD g_button_up[5] = {
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_XUP, MOUSEEVENTF_XUP,
};
static const uint32_t g_button_data[5] = { 0u, 0u, 0u, 1u, 2u }; /* XBUTTON1/2 */

/* .bss 由加载器零初始化，每次执行都是干净状态。 */
static INPUT g_inputs[CHUNK_EVENTS];
static size_t g_count;
static int g_failed;
static int g_stopped;
static char g_error[ERROR_CAP];

static size_t text_length(const char *text)
{
    size_t n = 0;
    while (text[n] != '\0') { n++; }
    return n;
}

static uint16_t read_be_u16(const unsigned char *p)
{
    return (uint16_t)(((uint16_t)p[0] << 8) | (uint16_t)p[1]);
}

/* 错误缓冲统一写入口：只用 g_error，省掉到处传 dst。 */
static size_t put(size_t pos, const char *src)
{
    while (*src != '\0' && pos + 1u < ERROR_CAP) { g_error[pos] = *src; pos++; src++; }
    g_error[pos] = '\0';
    return pos;
}

static size_t put_u32(size_t pos, uint32_t value)
{
    char digits[10];
    size_t n = 0;
    do { digits[n++] = (char)('0' + (value % 10u)); value /= 10u; } while (value > 0);
    while (n > 0 && pos + 1u < ERROR_CAP) { g_error[pos] = digits[--n]; pos++; }
    g_error[pos] = '\0';
    return pos;
}

/* 只记第一条错误：后续分支都在同一根因上，覆盖反而丢失定位信息。 */
static void fail(const char *text)
{
    if (g_failed) { return; }
    put(0, text);
    g_failed = 1;
}

static void fail_send_input(UINT injected, size_t expected)
{
    if (g_failed) { return; }
    size_t pos = put(0, "CommandInput: SendInput 仅注入 ");
    pos = put_u32(pos, (uint32_t)injected);
    pos = put(pos, "/");
    pos = put_u32(pos, (uint32_t)expected);
    put(pos, " 条（桌面被锁或 UIPI 拦截？）");
    g_failed = 1;
}

/* 绝对坐标上限：SendInput 的 MOUSEEVENTF_ABSOLUTE 把坐标归一化到
 * 0..65535，Windows 侧再按虚拟屏宽度换算回像素。 */
#define ABS_COORD_MAX 65535

/* 把 0..65535 的归一化坐标换算成屏幕像素。
 * span 是虚拟屏在该轴上的像素数；减 1 是因为最大值对应最后一个像素。 */
static int absolute_to_screen(int value, int origin, int span)
{
    if (span <= 1) { return origin; }
    int64_t scaled = (int64_t)value * (int64_t)(span - 1);
    return origin + (int)((scaled + ABS_COORD_MAX / 2) / ABS_COORD_MAX);
}

/* 找到屏幕坐标 (x,y) 下最内层的可见子窗口，并顺带返回客户区坐标。
 *
 * 为什么要下钻：WindowFromPoint 常常只返回顶层容器（浏览器、Electron 应用
 * 都是一个大窗口套一层渲染子窗），把鼠标消息投给容器，页面收不到点击。
 * 最多下钻 3 层：深到第 4 层的窗口树在真实桌面里几乎不存在，限制层数也
 * 顺便防住环形父子关系造成的死循环。 */
static HWND window_at_point(int x, int y, POINT *client)
{
    POINT probe;
    probe.x = x; probe.y = y;
    HWND hwnd = WindowFromPoint(probe);
    if (hwnd == NULL) { return NULL; }

    for (int depth = 0; depth < 3; depth++) {
        POINT local;
        local.x = x; local.y = y;
        if (ScreenToClient(hwnd, &local) == 0) { break; }
        HWND child = ChildWindowFromPointEx(hwnd, local,
            CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT);
        if (child == NULL || child == hwnd) { break; }
        hwnd = child;
    }

    if (client != NULL) {
        client->x = x; client->y = y;
        ScreenToClient(hwnd, client);
    }
    return hwnd;
}

/* 把一片 INPUT 事件改投窗口消息，返回成功投递的条数。
 *
 * 只在 SendInput 一条都没注入成功时调用（锁屏 / 会话断开 / 前台进程完整性
 * 更高）。此时注入不会重复，因为系统一条都没收到。
 *
 * 为什么键盘投给前台窗口：BOF 拿不到「操作员当时在哪个窗口打字」的信息，
 * 前台窗口是唯一的合理近似；GetForegroundWindow 在锁屏时返回 NULL，那就
 * 只能放弃并报错。鼠标则按坐标自己找窗口，不依赖前台。 */
static int post_message_replay(void)
{
    POINT start;
    if (GetCursorPos(&start) == 0) { start.x = 0; start.y = 0; }
    int cursor_x = start.x;
    int cursor_y = start.y;

    int origin_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
    int origin_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
    int span_x = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    int span_y = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    int posted = 0;

    for (size_t i = 0; i < g_count; i++) {
        const INPUT *entry = &g_inputs[i];

        if (entry->type == INPUT_MOUSE) {
            DWORD flags = entry->mi.dwFlags;

            if ((flags & MOUSEEVENTF_MOVE) != 0u) {
                if ((flags & MOUSEEVENTF_ABSOLUTE) != 0u) {
                    cursor_x = absolute_to_screen(entry->mi.dx, origin_x, span_x);
                    cursor_y = absolute_to_screen(entry->mi.dy, origin_y, span_y);
                } else {
                    cursor_x += entry->mi.dx;
                    cursor_y += entry->mi.dy;
                }
                /* 不投 WM_MOUSEMOVE：锁屏兜底的目的是让点击落到位，
                 * 逐条移动消息只会给目标窗口增加无意义负载。 */
                continue;
            }

            if ((flags & MOUSEEVENTF_WHEEL) != 0u) {
                HWND hwnd = window_at_point(cursor_x, cursor_y, NULL);
                if (hwnd == NULL) { continue; }
                /* WM_MOUSEWHEEL 的 wParam 高字是带符号的滚动量，
                 * lParam 用屏幕坐标（不是客户区），与 SendInput 语义对齐。 */
                WPARAM wp = MAKEWPARAM(0, (WORD)(short)(int32_t)entry->mi.mouseData);
                LPARAM lp = MAKELPARAM((short)cursor_x, (short)cursor_y);
                if (PostMessageW(hwnd, WM_MOUSEWHEEL, wp, lp) != 0) { posted++; }
                continue;
            }

            UINT message = 0;
            WPARAM button_word = 0;
            if ((flags & MOUSEEVENTF_LEFTDOWN) != 0u) { message = WM_LBUTTONDOWN; }
            else if ((flags & MOUSEEVENTF_LEFTUP) != 0u) { message = WM_LBUTTONUP; }
            else if ((flags & MOUSEEVENTF_RIGHTDOWN) != 0u) { message = WM_RBUTTONDOWN; }
            else if ((flags & MOUSEEVENTF_RIGHTUP) != 0u) { message = WM_RBUTTONUP; }
            else if ((flags & MOUSEEVENTF_MIDDLEDOWN) != 0u) { message = WM_MBUTTONDOWN; }
            else if ((flags & MOUSEEVENTF_MIDDLEUP) != 0u) { message = WM_MBUTTONUP; }
            else if ((flags & MOUSEEVENTF_XDOWN) != 0u) {
                message = WM_XBUTTONDOWN;
                button_word = MAKEWPARAM(0, (WORD)entry->mi.mouseData);
            } else if ((flags & MOUSEEVENTF_XUP) != 0u) {
                message = WM_XBUTTONUP;
                button_word = MAKEWPARAM(0, (WORD)entry->mi.mouseData);
            }
            if (message == 0) { continue; }

            POINT client;
            HWND hwnd = window_at_point(cursor_x, cursor_y, &client);
            if (hwnd == NULL) { continue; }
            LPARAM lp = MAKELPARAM((short)client.x, (short)client.y);
            if (PostMessageW(hwnd, message, button_word, lp) != 0) { posted++; }
            continue;
        }

        if (entry->type == INPUT_KEYBOARD) {
            HWND hwnd = GetForegroundWindow();
            if (hwnd == NULL) { continue; }

            if ((entry->ki.dwFlags & KEYEVENTF_UNICODE) != 0u) {
                /* Unicode 直接投 WM_CHAR，绕开键盘布局；代理对按单个
                 * UTF-16 码元投递，与 SendInput 的行为一致。 */
                if (PostMessageW(hwnd, WM_CHAR, (WPARAM)(WORD)entry->ki.wScan, 1) != 0) {
                    posted++;
                }
                continue;
            }

            UINT scan = MapVirtualKeyA((UINT)entry->ki.wVk, 0u);
            LPARAM lp = 1;
            lp |= (LPARAM)(scan & 0xFFu) << 16;
            if ((entry->ki.dwFlags & KEYEVENTF_EXTENDEDKEY) != 0u) {
                lp |= (LPARAM)1 << 24;
            }
            UINT message = WM_KEYDOWN;
            if ((entry->ki.dwFlags & KEYEVENTF_KEYUP) != 0u) {
                message = WM_KEYUP;
                lp |= (LPARAM)1 << 30;
                lp |= (LPARAM)1 << 31;
            }
            if (PostMessageW(hwnd, message, (WPARAM)entry->ki.wVk, lp) != 0) { posted++; }
        }
    }
    return posted;
}

/* SendInput 与窗口消息都没投进去时才报的错：说明操作员看到的「没反应」
 * 不是输入事件展开错了，而是整条注入通道被系统挡住。 */
static void fail_inject_blocked(void)
{
    if (g_failed) { return; }
    put(0, "CommandInput: SendInput 与 PostMessage 都无法注入（桌面被锁或 UIPI 拦截）");
    g_failed = 1;
}

/* 片间查停止标志：操作员主动停止是正常流程，静默放弃，不报错。 */
static void flush_inputs(void)
{
    if (g_failed || g_stopped || g_count == 0) { return; }
    if (SlJobStopRequested() != 0) { g_stopped = 1; g_count = 0; return; }

    UINT injected = SendInput((UINT)g_count, g_inputs, (int)sizeof(INPUT));
    if ((size_t)injected == g_count) { g_count = 0; return; }

    if (injected == 0u) {
        /* 一条都没进去才改投窗口消息。部分成功（0 < injected < count）
         * 绝不兜底：那会把已经注入的前 injected 条重复执行一遍。 */
        int posted = post_message_replay();
        if (posted > 0) { g_count = 0; return; }
        fail_inject_blocked();
        g_count = 0;
        return;
    }

    fail_send_input(injected, g_count);
    g_count = 0;
}

static void push_input(const INPUT *entry)
{
    if (g_failed || g_stopped) { return; }
    g_inputs[g_count] = *entry;
    g_count++;
    if (g_count == (size_t)CHUNK_EVENTS) { flush_inputs(); }
}

/* time / dwExtraInfo 固定 0；不用 ZeroMemory（它展开成 memset，加载器不解析 CRT）。 */
static void push_mouse(int32_t dx, int32_t dy, uint32_t mouse_data, DWORD flags)
{
    INPUT e;
    e.type = INPUT_MOUSE; e.mi.dx = dx; e.mi.dy = dy; e.mi.mouseData = mouse_data;
    e.mi.dwFlags = flags; e.mi.time = 0; e.mi.dwExtraInfo = 0;
    push_input(&e);
}

/* 普通按键填 vk、scan=0；Unicode 文本填 scan、vk=0。 */
static void push_key(uint16_t vk, uint16_t scan, DWORD flags)
{
    INPUT e;
    e.type = INPUT_KEYBOARD; e.ki.wVk = vk; e.ki.wScan = scan;
    e.ki.dwFlags = flags; e.ki.time = 0; e.ki.dwExtraInfo = 0;
    push_input(&e);
}

/* 整串先全部按下、再整串抬起：逐字符 down/up 会把 UTF-16 代理对（emoji）
 * 拆开，输入法收到半个代理对只能丢弃。 */
static void push_text(const char *text, size_t text_len)
{
    if (text_len == 0) { return; }
    int wide_len = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, (int)text_len, NULL, 0);
    if (wide_len <= 0) { fail("CommandInput: 文本事件不是合法 UTF-8"); return; }
    wchar_t *wide = (wchar_t *)GlobalAlloc(GMEM_FIXED, (SIZE_T)wide_len * sizeof(wchar_t));
    if (wide == NULL) { fail("CommandInput: 分配文本缓冲区失败"); return; }
    MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, (int)text_len, wide, wide_len);
    for (int i = 0; i < wide_len; i++) {
        if (g_failed || g_stopped) { break; }
        push_key(0, (uint16_t)wide[i], KEYEVENTF_UNICODE);
    }
    for (int i = 0; i < wide_len; i++) {
        if (g_failed || g_stopped) { break; }
        push_key(0, (uint16_t)wide[i], KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
    }
    GlobalFree(wide);
}

/* 事件体不够长就整批中止，绝不跳过坏事件继续，否则字节错位会把下一条命令
 * 当输入注入（与 codec.rs 严格解码一致）。 */
static int need_bytes(size_t remaining, size_t wanted)
{
    if (remaining < wanted) { fail("CommandInput: 事件体被截断"); return 0; }
    return 1;
}

static void parse_and_inject(const unsigned char *data, size_t len)
{
    uint32_t count = (uint32_t)data[4];
    size_t pos = HEADER_LEN;

    for (uint32_t index = 0; index < count; index++) {
        if (pos >= len) { fail("CommandInput: 事件数与实际字节数不符"); return; }
        unsigned char tag = data[pos];
        pos++;
        size_t remaining = len - pos;

        if (tag == 1u) {                                        /* 绝对移动 */
            if (!need_bytes(remaining, 4u)) { return; }
            uint16_t x = read_be_u16(data + pos);
            uint16_t y = read_be_u16(data + pos + 2u);
            pos += 4u;
            push_mouse((int32_t)x, (int32_t)y, 0,
                       MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
        } else if (tag == 2u) {                                 /* 鼠标按键 */
            if (!need_bytes(remaining, 2u)) { return; }
            unsigned char button = data[pos];
            unsigned char down = data[pos + 1u];
            pos += 2u;
            if (button < 1u || button > 5u) { fail("CommandInput: 未知鼠标键编号"); return; }
            if (down > 1u) { fail("CommandInput: 鼠标键按下标志不是 0 或 1"); return; }
            push_mouse(0, 0, g_button_data[button - 1u],
                       down == 1u ? g_button_down[button - 1u] : g_button_up[button - 1u]);
        } else if (tag == 3u) {                                 /* 滚轮 */
            if (!need_bytes(remaining, 2u)) { return; }
            int16_t delta = (int16_t)read_be_u16(data + pos);
            pos += 2u;
            /* mouseData 是 DWORD，负数按二进制补码写入，系统内部按 int32 解释。 */
            push_mouse(0, 0, (uint32_t)(int32_t)delta, MOUSEEVENTF_WHEEL);
        } else if (tag == 4u) {                                 /* 键盘 */
            if (!need_bytes(remaining, 3u)) { return; }
            uint16_t vk = read_be_u16(data + pos);
            unsigned char down = data[pos + 2u];
            pos += 3u;
            if (vk == 0u) { fail("CommandInput: 键盘事件的虚拟键码为 0"); return; }
            if (down > 1u) { fail("CommandInput: 键盘按下标志不是 0 或 1"); return; }
            push_key(vk, 0, down == 1u ? 0u : KEYEVENTF_KEYUP);
        } else if (tag == 5u) {                                 /* 文本 */
            if (!need_bytes(remaining, 2u)) { return; }
            uint16_t text_len = read_be_u16(data + pos);
            pos += 2u;
            if (len - pos < (size_t)text_len) { fail("CommandInput: 文本事件正文被截断"); return; }
            push_text((const char *)(data + pos), (size_t)text_len);
            pos += (size_t)text_len;
        } else if (tag == 6u) {                                 /* 相对移动 */
            if (!need_bytes(remaining, 4u)) { return; }
            int16_t dx = (int16_t)read_be_u16(data + pos);
            int16_t dy = (int16_t)read_be_u16(data + pos + 2u);
            pos += 4u;
            push_mouse((int32_t)dx, (int32_t)dy, 0, MOUSEEVENTF_MOVE);
        } else {
            fail("CommandInput: 未知事件标签");
            return;
        }

        if (g_failed || g_stopped) { return; }
    }

    if (pos != len) { fail("CommandInput: 批次末尾有多余字节"); return; }
    flush_inputs();
}

void go(char *args, int len)
{
    const unsigned char *data = (const unsigned char *)args;

    if (args == NULL || len < (int)HEADER_LEN) {
        fail("CommandInput: 批次头不足 5 字节");
    } else if (data[4] == 0u) {
        fail("CommandInput: 输入批次不能为空");
    } else if ((uint32_t)data[4] > MAX_EVENTS) {
        fail("CommandInput: 单批事件数超过上限 32");
    } else {
        parse_and_inject(data, (size_t)len);
    }

    if (g_failed) { BeaconOutput(0, g_error, (int32_t)text_length(g_error)); }
}