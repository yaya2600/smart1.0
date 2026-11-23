/*
 * proc.c —— CommandProc(0x1010) / CommandProcList(12) 的 BOF 实现（仅 Windows / Specter 加载）
 *
 * 入口：void go(char *args, int len)
 * 入参（小端）：
 *   [selector u32]                    12 = ProcList，4112 = CommandProc 子命令
 *   selector==12 时：[process_ui u32]
 *   selector==4112 时：[subcmd u32][subcmd 参数…]
 * 出参：与原生回执逐字节同格式，emit 种类 = selector。
 *
 * Create(4) 由 Rust 侧短路走原生（要拿 stdout/stderr 两段回执），这里不接管；
 * Download/Upload 同理不属于本 BOF。
 *
 * 刻意不用 CRT：BOF 加载器只解析 ntdll/kernel32 下的导出，内存一律 GlobalAlloc。
 * 所有用到的 API（ToolHelp / OpenProcess / VirtualQueryEx / TerminateProcess）
 * 都在 kernel32，加载器按裸名即可解析。
 */

#include <windows.h>
#include <stdint.h>
#include <tlhelp32.h>

__declspec(dllimport) int32_t SlEmitChunk(uint32_t kind, uint32_t seq, uint32_t total,
                                          const void *buf, uintptr_t len);
__declspec(dllimport) int32_t SlJobStopRequested(void);

#define PROC_SELECTOR_LIST 12u                  /* CommandProcList 命令号 */
#define PROC_SELECTOR_COMMAND 4112u             /* CommandProc 命令号 */
#define PROC_SUBCMD_MODULES 2u                  /* CommandProc / Modules */
#define PROC_SUBCMD_GREP 3u                     /* CommandProc / Grep */
#define PROC_SUBCMD_CREATE 4u                   /* CommandProc / Create：不接管 */
#define PROC_SUBCMD_MEMORY 6u                   /* CommandProc / Memory */
#define PROC_SUBCMD_KILL 7u                     /* CommandProc / Kill */
#define PROC_CHUNK_BYTES (32u * 1024u)          /* 单条回调承载字节数 */
#define PROC_INITIAL_BYTES (64u * 1024u)        /* 结果缓冲初始容量 */
#define PROC_MAX_BYTES (32u * 1024u * 1024u)    /* 结果总量上限，与 core 侧 PROC 预算对齐 */
#define PROC_GREP_NAME_CHARS 512                /* Grep 过滤串最多收的 UTF-16 字符数 */
#define PROC_MODULE_NAME_CHARS 1024             /* 模块名转 UTF-8 的临时缓冲字符数 */

typedef struct {
    unsigned char *data; /* GlobalAlloc 缓冲 */
    size_t cap;
    size_t used;
    int failed;   /* 分配失败：停止写入，已写内容照发 */
    int overflow; /* 超过总量上限：同上 */
} ProcBuffer;

/* 保证还能再写 extra 字节；返回 0 表示写不进去。 */
static int ensure_capacity(ProcBuffer *b, size_t extra)
{
    if (b->failed || b->overflow) {
        return 0;
    }
    if (extra > (size_t)PROC_MAX_BYTES || b->used > (size_t)PROC_MAX_BYTES - extra) {
        b->overflow = 1;
        return 0;
    }
    size_t need = b->used + extra;
    if (need <= b->cap) {
        return 1;
    }
    size_t cap = b->cap == 0 ? (size_t)PROC_INITIAL_BYTES : b->cap;
    while (cap < need) {
        cap *= 2;
    }
    if (cap > (size_t)PROC_MAX_BYTES) {
        cap = (size_t)PROC_MAX_BYTES;
    }
    unsigned char *next = (unsigned char *)GlobalAlloc(GMEM_FIXED, cap);
    if (next == NULL) {
        b->failed = 1;
        return 0;
    }
    for (size_t i = 0; i < b->used; i++) {
        next[i] = b->data[i];
    }
    if (b->data != NULL) {
        GlobalFree(b->data);
    }
    b->data = next;
    b->cap = cap;
    return 1;
}

static void push_bytes(ProcBuffer *b, const void *src, size_t n)
{
    if (!ensure_capacity(b, n)) {
        return;
    }
    const unsigned char *s = (const unsigned char *)src;
    for (size_t i = 0; i < n; i++) {
        b->data[b->used + i] = s[i];
    }
    b->used += n;
}

static void push_u32_le(ProcBuffer *b, uint32_t v)
{
    unsigned char raw[4];
    raw[0] = (unsigned char)v;
    raw[1] = (unsigned char)(v >> 8);
    raw[2] = (unsigned char)(v >> 16);
    raw[3] = (unsigned char)(v >> 24);
    push_bytes(b, raw, 4);
}

static void push_u64_le(ProcBuffer *b, uint64_t v)
{
    unsigned char raw[8];
    for (int i = 0; i < 8; i++) {
        raw[i] = (unsigned char)(v >> (8 * i));
    }
    push_bytes(b, raw, 8);
}

/* 与 native write_utf16le 同格式：[len u32][UTF-16LE][含尾部 NUL]。 */
static void push_utf16(ProcBuffer *b, const wchar_t *s)
{
    size_t n = 0;
    while (s[n] != 0) {
        n++;
    }
    uint32_t byte_len = (uint32_t)((n + 1) * 2);
    push_u32_le(b, byte_len);
    for (size_t i = 0; i < n; i++) {
        unsigned char raw[2];
        raw[0] = (unsigned char)s[i];
        raw[1] = (unsigned char)((uint16_t)s[i] >> 8);
        push_bytes(b, raw, 2);
    }
    unsigned char nul[2] = {0, 0};
    push_bytes(b, nul, 2);
}

/* 模块名：native 用 String::from_utf16_lossy(..).as_bytes()，即 UTF-8 且不带 NUL。 */
static void push_utf8_from_wide(ProcBuffer *b, const wchar_t *s)
{
    char tmp[PROC_MODULE_NAME_CHARS * 3];
    int n = WideCharToMultiByte(CP_UTF8, 0, s, -1, tmp, (int)sizeof(tmp), NULL, NULL);
    if (n <= 0) {
        push_u32_le(b, 0);
        return;
    }
    /* n 含结尾 NUL；native 拼的是不含 NUL 的字节数。 */
    push_u32_le(b, (uint32_t)(n - 1));
    push_bytes(b, tmp, (size_t)(n - 1));
}

static int read_u32_le(const unsigned char *buf, size_t len, size_t *off, uint32_t *out)
{
    if (*off + 4 > len) {
        return 0;
    }
    *out = (uint32_t)buf[*off] | ((uint32_t)buf[*off + 1] << 8) | ((uint32_t)buf[*off + 2] << 16) |
           ((uint32_t)buf[*off + 3] << 24);
    *off += 4;
    return 1;
}

static wchar_t wide_lower(wchar_t c)
{
    return (c >= L'A' && c <= L'Z') ? (wchar_t)(c + 32) : c;
}

/* ASCII 大小写不敏感的子串匹配；过滤串为空视为全命中。 */
static int wide_contains_ci(const wchar_t *hay, const wchar_t *needle)
{
    if (needle[0] == 0) {
        return 1;
    }
    for (size_t i = 0; hay[i] != 0; i++) {
        size_t j = 0;
        while (needle[j] != 0 && hay[i + j] != 0 && wide_lower(hay[i + j]) == wide_lower(needle[j])) {
            j++;
        }
        if (needle[j] == 0) {
            return 1;
        }
    }
    return 0;
}

/* 查一次进程是不是 WOW64；拿不到句柄按非 WOW64 处理（与 native 一致）。 */
static uint32_t process_wow64(uint32_t pid)
{
    HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, (DWORD)pid);
    if (h == NULL) {
        return 0;
    }
    BOOL wow = FALSE;
    if (!IsWow64Process(h, &wow)) {
        wow = FALSE;
    }
    CloseHandle(h);
    return wow ? 1u : 0u;
}

/* selector==12：List。入参 [process_ui u32]。 */
static void do_list(ProcBuffer *b, const unsigned char *args, size_t len)
{
    size_t off = 0;
    uint32_t process_ui = 0;
    if (!read_u32_le(args, len, &off, &process_ui)) {
        process_ui = 0;
    }
    push_u32_le(b, process_ui);

    HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snap == INVALID_HANDLE_VALUE) {
        return;
    }
    PROCESSENTRY32W entry;
    for (size_t i = 0; i < sizeof(entry); i++) {
        ((unsigned char *)&entry)[i] = 0;
    }
    entry.dwSize = (DWORD)sizeof(PROCESSENTRY32W);
    if (!Process32FirstW(snap, &entry)) {
        CloseHandle(snap);
        return;
    }
    do {
        entry.szExeFile[sizeof(entry.szExeFile) / sizeof(wchar_t) - 1] = 0;
        push_utf16(b, entry.szExeFile);
        push_u32_le(b, (uint32_t)entry.th32ProcessID);
        push_u32_le(b, process_wow64((uint32_t)entry.th32ProcessID));
        push_u32_le(b, (uint32_t)entry.th32ParentProcessID);
        push_u32_le(b, 0); /* session_id：native 恒填 0 */
        push_u32_le(b, (uint32_t)entry.cntThreads);
        push_utf16(b, L""); /* user：native 恒填空串 */
    } while (Process32NextW(snap, &entry));
    CloseHandle(snap);
}

/* selector==4112 / Modules(2)：入参 [pid u32]。 */
static void do_modules(ProcBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    size_t off = 0;
    uint32_t pid = 0;
    if (!read_u32_le(args, len, &off, &pid)) {
        pid = 0;
    }
    push_u32_le(b, subcmd);
    push_u32_le(b, pid);

    HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, (DWORD)pid);
    if (snap == INVALID_HANDLE_VALUE) {
        return;
    }
    MODULEENTRY32W entry;
    for (size_t i = 0; i < sizeof(entry); i++) {
        ((unsigned char *)&entry)[i] = 0;
    }
    entry.dwSize = (DWORD)sizeof(MODULEENTRY32W);
    if (!Module32FirstW(snap, &entry)) {
        CloseHandle(snap);
        return;
    }
    do {
        entry.szModule[sizeof(entry.szModule) / sizeof(wchar_t) - 1] = 0;
        push_utf8_from_wide(b, entry.szModule);
        push_u64_le(b, (uint64_t)(uintptr_t)entry.modBaseAddr);
    } while (Module32NextW(snap, &entry));
    CloseHandle(snap);
}

/* selector==4112 / Grep(3)：入参 [name utf16 长度前缀]。 */
static void do_grep(ProcBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    wchar_t filter[PROC_GREP_NAME_CHARS];
    filter[0] = 0;
    size_t off = 0;
    uint32_t name_len = 0;
    /* 解析失败就一个字节都不写：零分片让 Rust 回落原生，由原生给出统一错误回执。 */
    if (!read_u32_le(args, len, &off, &name_len) || off + name_len > len) {
        return;
    }
    size_t chars = name_len / 2;
    if (chars >= (size_t)PROC_GREP_NAME_CHARS) {
        chars = (size_t)PROC_GREP_NAME_CHARS - 1;
    }
    for (size_t i = 0; i < chars; i++) {
        filter[i] = (wchar_t)((uint16_t)args[off + i * 2] | ((uint16_t)args[off + i * 2 + 1] << 8));
    }
    filter[chars] = 0;

    push_u32_le(b, subcmd);

    HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snap == INVALID_HANDLE_VALUE) {
        return;
    }
    PROCESSENTRY32W entry;
    for (size_t i = 0; i < sizeof(entry); i++) {
        ((unsigned char *)&entry)[i] = 0;
    }
    entry.dwSize = (DWORD)sizeof(PROCESSENTRY32W);
    if (!Process32FirstW(snap, &entry)) {
        CloseHandle(snap);
        return;
    }
    do {
        entry.szExeFile[sizeof(entry.szExeFile) / sizeof(wchar_t) - 1] = 0;
        if (!wide_contains_ci(entry.szExeFile, filter)) {
            continue;
        }
        uint32_t pid = (uint32_t)entry.th32ProcessID;
        push_utf16(b, entry.szExeFile);
        push_u32_le(b, pid);
        push_u32_le(b, (uint32_t)entry.th32ParentProcessID);
        push_utf16(b, L"");
        push_u32_le(b, process_wow64(pid) ? 86u : 64u);
    } while (Process32NextW(snap, &entry));
    CloseHandle(snap);
}

/* selector==4112 / Memory(6)：入参 [pid u32][protection_filter u32]。 */
static void do_memory(ProcBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    size_t off = 0;
    uint32_t pid = 0;
    uint32_t filter = 0;
    /* pid 必填；缺失就零分片回落原生，别拿 pid=0 去查当前进程。 */
    if (!read_u32_le(args, len, &off, &pid)) {
        return;
    }
    if (!read_u32_le(args, len, &off, &filter)) {
        filter = 0;
    }
    push_u32_le(b, subcmd);
    push_u32_le(b, pid);
    push_u32_le(b, filter);

    HANDLE h = OpenProcess(PROCESS_ALL_ACCESS, FALSE, (DWORD)pid);
    if (h == NULL) {
        return;
    }
    size_t offset = 0;
    for (;;) {
        MEMORY_BASIC_INFORMATION info;
        SIZE_T got = VirtualQueryEx(h, (LPCVOID)offset, &info, sizeof(info));
        if (got == 0) {
            break;
        }
        size_t next = (size_t)((uintptr_t)info.BaseAddress + info.RegionSize);
        offset = next;

        if (info.Type != MEM_FREE && (uintptr_t)info.AllocationBase != 0) {
            if (filter == 0 || filter == (uint32_t)info.AllocationProtect) {
                push_u64_le(b, (uint64_t)(uintptr_t)info.BaseAddress);
                push_u32_le(b, (uint32_t)info.RegionSize); /* native 直接截到 u32 */
                push_u32_le(b, (uint32_t)info.AllocationProtect);
                push_u32_le(b, (uint32_t)info.State);
                push_u32_le(b, (uint32_t)info.Type);
            }
        }
        if (next == 0) {
            break; /* 地址回绕：本次查询已覆盖到顶，收手防死循环 */
        }
    }
    CloseHandle(h);
}

/* selector==4112 / Kill(7)：入参 [pid u32]。 */
static void do_kill(ProcBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    size_t off = 0;
    uint32_t pid = 0;
    /* 与 Memory 同理：pid 缺失就零分片回落原生。 */
    if (!read_u32_le(args, len, &off, &pid)) {
        return;
    }
    uint32_t success = 0;
    HANDLE h = OpenProcess(PROCESS_TERMINATE, FALSE, (DWORD)pid);
    if (h != NULL) {
        success = TerminateProcess(h, 0) ? 1u : 0u;
        CloseHandle(h);
    }
    push_u32_le(b, subcmd);
    push_u32_le(b, success); /* native 顺序：success 在 pid 之前 */
    push_u32_le(b, pid);
}

static void emit_bytes(uint32_t kind, const unsigned char *buf, size_t total_len)
{
    size_t chunk = (size_t)PROC_CHUNK_BYTES;
    uint32_t total = (uint32_t)((total_len + chunk - 1) / chunk);
    if (total == 0) {
        total = 1; /* 空结果也发 1 片，否则 core 永远凑不齐 */
    }
    for (uint32_t seq = 0; seq < total; seq++) {
        if (SlJobStopRequested() != 0) {
            return;
        }
        size_t offset = (size_t)seq * chunk;
        size_t remain = total_len > offset ? total_len - offset : 0;
        size_t piece = remain > chunk ? chunk : remain;
        if (SlEmitChunk(kind, seq, total, buf + offset, (uintptr_t)piece) != 0) {
            return;
        }
    }
}

void go(char *args, int len)
{
    if (len < 4 || args == NULL) {
        return; /* 入参过短：不发片，Rust 侧看到零分片会回落原生 */
    }
    const unsigned char *p = (const unsigned char *)args;
    size_t total_len = (size_t)len;
    size_t off = 0;
    uint32_t selector = 0;
    if (!read_u32_le(p, total_len, &off, &selector)) {
        return;
    }

    ProcBuffer b;
    b.data = NULL;
    b.cap = 0;
    b.used = 0;
    b.failed = 0;
    b.overflow = 0;

    if (selector == PROC_SELECTOR_LIST) {
        do_list(&b, p + off, total_len - off);
        if (b.used > 0) {
            emit_bytes(PROC_SELECTOR_LIST, b.data, b.used);
            GlobalFree(b.data);
        }
        return;
    }

    if (selector != PROC_SELECTOR_COMMAND) {
        return;
    }
    uint32_t subcmd = 0;
    if (!read_u32_le(p, total_len, &off, &subcmd)) {
        return;
    }
    const unsigned char *rest = p + off;
    size_t rest_len = total_len - off;

    switch (subcmd) {
    case PROC_SUBCMD_CREATE:
        return; /* 理论到不了这里（Rust 已短路），兜底也不接管 */
    case PROC_SUBCMD_MODULES:
        do_modules(&b, subcmd, rest, rest_len);
        break;
    case PROC_SUBCMD_GREP:
        do_grep(&b, subcmd, rest, rest_len);
        break;
    case PROC_SUBCMD_MEMORY:
        do_memory(&b, subcmd, rest, rest_len);
        break;
    case PROC_SUBCMD_KILL:
        do_kill(&b, subcmd, rest, rest_len);
        break;
    default:
        return; /* 未知子命令：不发片，回落原生给出统一的错误回执 */
    }

    if (b.used > 0) {
        emit_bytes(PROC_SELECTOR_COMMAND, b.data, b.used);
        GlobalFree(b.data);
    }
}