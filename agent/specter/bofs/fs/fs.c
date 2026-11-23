/*
 * fs.c —— CommandFs(15) 的 BOF 实现（仅 Windows / Specter 加载）
 *
 * 入口：void go(char *args, int len)
 * 入参（小端）：与原生 handle_fs 完全一致：[subcmd u32][subcmd 参数…]
 * 出参：与原生回执逐字节同格式，emit 种类固定 15（core 侧 SL_CHUNK_KIND_FS）。
 *
 * Download(2) / Upload(3) 依赖 DownloadTracker / MemFileStore 的内存状态，
 * 由 Rust 侧短路走原生，这里不接管。
 *
 * 任何一步失败都不发片：Rust 看到零分片会回落原生实现，由原生产出
 * 原有错误文本。BOF 内不另造错误格式，避免两套回执不一致。
 *
 * 刻意不用 CRT：BOF 加载器只解析 ntdll/kernel32 下的导出，内存一律
 * GlobalAlloc，字符串处理全部手写循环。
 */

#include <windows.h>
#include <stdint.h>

__declspec(dllimport) int32_t SlEmitChunk(uint32_t kind, uint32_t seq, uint32_t total,
                                          const void *buf, uintptr_t len);
__declspec(dllimport) int32_t SlJobStopRequested(void);

#define FS_SELECTOR_DIR 1u                       /* CommandFs / Dir */
#define FS_SELECTOR_DOWNLOAD 2u                  /* CommandFs / Download：不接管 */
#define FS_SELECTOR_UPLOAD 3u                    /* CommandFs / Upload：不接管 */
#define FS_SELECTOR_CD 4u                        /* CommandFs / Cd */
#define FS_SELECTOR_REMOVE 5u                    /* CommandFs / Remove */
#define FS_SELECTOR_MKDIR 6u                     /* CommandFs / Mkdir */
#define FS_SELECTOR_COPY 7u                      /* CommandFs / Copy */
#define FS_SELECTOR_MOVE 8u                      /* CommandFs / Move */
#define FS_SELECTOR_PWD 9u                       /* CommandFs / GetPwd */
#define FS_SELECTOR_CAT 10u                      /* CommandFs / Cat */

#define FS_CHUNK_KIND 15u                        /* core 侧分类号，必须是 15 */
#define FS_CHUNK_BYTES (32u * 1024u)             /* 单条回调承载字节数 */
#define FS_INITIAL_BYTES (64u * 1024u)           /* 结果缓冲初始容量 */
#define FS_MAX_BYTES (32u * 1024u * 1024u)       /* 结果总量上限，与 core 侧 FS 预算对齐 */
/* 预留头部与路径余量；超过此值直接回落原生，避免撞上 core 的 32 MiB 预算。 */
#define FS_EMIT_LIMIT (FS_MAX_BYTES - 8192u)
#define FS_CAT_SIZE_LIMIT (32u * 1024u * 1024u)  /* 原生 CAT_SIZE_LIMIT，仅作对照说明 */
/* Cat 实际读取上限：core 侧 FS 分片预算 32 MiB，先扣掉 8 KiB 头部余量，
 * 再留 72 KiB 给路径字段和截断提示，保证最终缓冲不会撞上 ensure_capacity 上限。 */
#define FS_CAT_READ_LIMIT (FS_EMIT_LIMIT - (72u * 1024u))
/* 路径缓冲上限（UTF-16 字符数）。BOF 跑在 agent 工作线程的栈上，
 * do_dir 一次就开三只这种缓冲；取 8192 让它们合计约 48 KiB，避免顶爆线程栈。
 * 超过此长度的入参直接解析失败，回落原生实现交给 std::fs 处理。 */
#define FS_MAX_PATH_CHARS 8192
#define FS_FILTER_CHARS 1024                     /* 名称过滤串最多收的 UTF-16 字符数 */
/* FILETIME 的 100ns 计数在 1970-01-01 的值；换算 UNIX 秒要先减它。 */
#define FS_FILETIME_EPOCH_100NS 116444736000000000ULL

typedef struct {
    unsigned char *data; /* GlobalAlloc 缓冲 */
    size_t cap;
    size_t used;
    int failed;   /* 分配失败：停止写入 */
    int overflow; /* 超过总量上限：停止写入 */
} FsBuffer;

/* 保证还能再写 extra 字节；返回 0 表示写不进去。 */
static int ensure_capacity(FsBuffer *b, size_t extra)
{
    if (b->failed || b->overflow) {
        return 0;
    }
    if (extra > (size_t)FS_MAX_BYTES || b->used > (size_t)FS_MAX_BYTES - extra) {
        b->overflow = 1;
        return 0;
    }
    size_t need = b->used + extra;
    if (need <= b->cap) {
        return 1;
    }
    size_t cap = b->cap == 0 ? (size_t)FS_INITIAL_BYTES : b->cap;
    while (cap < need) {
        cap *= 2;
    }
    if (cap > (size_t)FS_MAX_BYTES) {
        cap = (size_t)FS_MAX_BYTES;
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

static void push_bytes(FsBuffer *b, const void *src, size_t n)
{
    if (!ensure_capacity(b, n)) {
        return;
    }
    const unsigned char *s = (const unsigned char *)src;
    size_t at = b->used;
    for (size_t i = 0; i < n; i++) {
        b->data[at + i] = s[i];
    }
    b->used = at + n;
}

static void push_u32_le(FsBuffer *b, uint32_t v)
{
    unsigned char raw[4];
    raw[0] = (unsigned char)v;
    raw[1] = (unsigned char)(v >> 8);
    raw[2] = (unsigned char)(v >> 16);
    raw[3] = (unsigned char)(v >> 24);
    push_bytes(b, raw, 4);
}

static void push_u64_le(FsBuffer *b, uint64_t v)
{
    unsigned char raw[8];
    for (int i = 0; i < 8; i++) {
        raw[i] = (unsigned char)(v >> (8 * i));
    }
    push_bytes(b, raw, 8);
}

/* 与 native write_bytes_le 同格式：[len u32][bytes]。 */
static void push_bytes_le(FsBuffer *b, const void *src, size_t n)
{
    push_u32_le(b, (uint32_t)n);
    push_bytes(b, src, n);
}

/* 与 native write_utf16le 同格式：[len u32 含尾 NUL][UTF-16LE][NUL]。 */
static void push_utf16(FsBuffer *b, const wchar_t *s)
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

/* 读一个 [len u32][UTF-16LE] 字段并转成本地宽字符串；长度含尾 NUL。 */
static int read_utf16(const unsigned char *buf, size_t len, size_t *off, wchar_t *out, size_t cap)
{
    uint32_t byte_len = 0;
    if (!read_u32_le(buf, len, off, &byte_len)) {
        return 0;
    }
    if ((size_t)byte_len > len - *off) {
        return 0;
    }
    size_t chars = (size_t)byte_len / 2;
    /* 长度含尾 NUL：内容字符数 = chars - 1。超容量一律判失败——
     * 截断路径会操作到错误的文件，宁可回落原生实现。 */
    size_t content = chars > 0 ? chars - 1 : 0;
    if (cap == 0 || content > cap - 1) {
        return 0;
    }
    size_t n = 0;
    while (n < content) {
        uint16_t w = (uint16_t)buf[*off + n * 2] | ((uint16_t)buf[*off + n * 2 + 1] << 8);
        if (w == 0) {
            break;
        }
        out[n] = (wchar_t)w;
        n++;
    }
    out[n] = 0;
    *off += (size_t)byte_len;
    return 1;
}

static size_t wcs_len(const wchar_t *s)
{
    size_t n = 0;
    while (s[n] != 0) {
        n++;
    }
    return n;
}

static wchar_t fs_lower(wchar_t c)
{
    return (c >= L'A' && c <= L'Z') ? (wchar_t)(c + 32) : c;
}

/* ASCII 大小写不敏感的相等/前缀/子串/后缀判断，语义与 Rust to_ascii_lowercase 对齐。 */
static int ci_starts(const wchar_t *hay, const wchar_t *needle)
{
    for (size_t i = 0; needle[i] != 0; i++) {
        if (hay[i] == 0 || fs_lower(hay[i]) != fs_lower(needle[i])) {
            return 0;
        }
    }
    return 1;
}

static int ci_contains(const wchar_t *hay, const wchar_t *needle)
{
    if (needle[0] == 0) {
        return 1;
    }
    for (size_t i = 0; hay[i] != 0; i++) {
        size_t j = 0;
        while (needle[j] != 0 && hay[i + j] != 0 && fs_lower(hay[i + j]) == fs_lower(needle[j])) {
            j++;
        }
        if (needle[j] == 0) {
            return 1;
        }
    }
    return 0;
}

static int ci_ends(const wchar_t *hay, const wchar_t *needle)
{
    size_t hl = wcs_len(hay);
    size_t nl = wcs_len(needle);
    if (nl > hl) {
        return 0;
    }
    for (size_t i = 0; i < nl; i++) {
        if (fs_lower(hay[hl - nl + i]) != fs_lower(needle[i])) {
            return 0;
        }
    }
    return 1;
}

/* FILETIME → (day, month, year, minute, hour)；早于 UNIX 纪元按原生默认值。 */
static void filetime_parts(const FILETIME *ft, uint32_t *day, uint32_t *month, uint32_t *year,
                           uint32_t *minute, uint32_t *hour)
{
    *day = 1;
    *month = 1;
    *year = 1970;
    *minute = 0;
    *hour = 0;
    uint64_t t = ((uint64_t)ft->dwHighDateTime << 32) | (uint64_t)ft->dwLowDateTime;
    if (t <= FS_FILETIME_EPOCH_100NS) {
        return;
    }
    uint64_t secs = (t - FS_FILETIME_EPOCH_100NS) / 10000000ULL;
    /* Howard Hinnant civil-from-days；与 filesystem.rs 的 unix_secs_to_ymd_hm 同源。 */
    uint64_t z = secs / 86400ULL + 719468ULL;
    uint64_t era = z / 146097ULL;
    uint64_t doe = z - era * 146097ULL;
    uint64_t yoe = (doe - doe / 1460ULL + doe / 36524ULL - doe / 146096ULL) / 365ULL;
    uint64_t y = yoe + era * 400ULL;
    uint64_t doy = doe - (365ULL * yoe + yoe / 4ULL - yoe / 100ULL);
    uint64_t mp = (5ULL * doy + 2ULL) / 153ULL;
    uint64_t d = doy - (153ULL * mp + 2ULL) / 5ULL + 1ULL;
    uint64_t m = mp < 10ULL ? mp + 3ULL : mp - 9ULL;
    if (m <= 2ULL) {
        y += 1ULL;
    }
    *day = (uint32_t)d;
    *month = (uint32_t)m;
    *year = (uint32_t)y;
    *hour = (uint32_t)((secs % 86400ULL) / 3600ULL);
    *minute = (uint32_t)((secs % 3600ULL) / 60ULL);
}

/* Cat 截断提示用的十进制拼接，避免 CRT 的 sprintf。 */
static size_t append_u64_decimal(unsigned char *dst, size_t at, uint64_t v)
{
    unsigned char tmp[20];
    size_t n = 0;
    if (v == 0) {
        tmp[n++] = (unsigned char)'0';
    }
    while (v > 0) {
        tmp[n++] = (unsigned char)('0' + (unsigned char)(v % 10ULL));
        v /= 10ULL;
    }
    for (size_t i = 0; i < n; i++) {
        dst[at + i] = tmp[n - 1 - i];
    }
    return at + n;
}

static size_t append_literal(unsigned char *dst, size_t at, const char *s)
{
    size_t i = 0;
    while (s[i] != 0) {
        dst[at + i] = (unsigned char)s[i];
        i++;
    }
    return at + i;
}

/* selector==9：GetPwd。入参无字段，出参 [9][cwd utf16]。 */
static int do_pwd(FsBuffer *b, uint32_t subcmd)
{
    wchar_t cwd[FS_MAX_PATH_CHARS];
    DWORD n = GetCurrentDirectoryW(FS_MAX_PATH_CHARS, cwd);
    if (n == 0 || n >= FS_MAX_PATH_CHARS) {
        return 0;
    }
    push_u32_le(b, subcmd);
    push_utf16(b, cwd);
    return 1;
}

/* selector==4：Cd。入参 [path utf16]，出参 [4][path utf16]，回填请求原样路径。 */
static int do_cd(FsBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    size_t off = 0;
    wchar_t path[FS_MAX_PATH_CHARS];
    if (!read_utf16(args, len, &off, path, FS_MAX_PATH_CHARS)) {
        return 0;
    }
    if (!SetCurrentDirectoryW(path)) {
        return 0;
    }
    push_u32_le(b, subcmd);
    push_utf16(b, path);
    return 1;
}

/* Dir 的名称筛选：files_only / dirs_only / starts / contains / ends。 */
static int dir_entry_included(const WIN32_FIND_DATAW *fd, uint32_t files_only, uint32_t dirs_only,
                              const wchar_t *starts, const wchar_t *contains, const wchar_t *ends)
{
    if (fd->cFileName[0] == L'.' && fd->cFileName[1] == 0) {
        return 0; /* read_dir 不返回 "." */
    }
    if (fd->cFileName[0] == L'.' && fd->cFileName[1] == L'.' && fd->cFileName[2] == 0) {
        return 0; /* read_dir 不返回 ".." */
    }
    int is_dir = (fd->dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
    if (files_only && is_dir) {
        return 0;
    }
    if (dirs_only && !is_dir) {
        return 0;
    }
    if (starts[0] != 0 && !ci_starts(fd->cFileName, starts)) {
        return 0;
    }
    if (contains[0] != 0 && !ci_contains(fd->cFileName, contains)) {
        return 0;
    }
    if (ends[0] != 0 && !ci_ends(fd->cFileName, ends)) {
        return 0;
    }
    return 1;
}

/* 把目录路径改成 FindFirstFileW 用的 "path\\*" 模式。 */
static int build_dir_pattern(const wchar_t *dir_path, wchar_t *pattern)
{
    size_t n = wcs_len(dir_path);
    if (n + 3 > FS_MAX_PATH_CHARS) {
        return 0;
    }
    for (size_t i = 0; i < n; i++) {
        pattern[i] = dir_path[i];
    }
    size_t at = n;
    if (at == 0 || (pattern[at - 1] != L'\\' && pattern[at - 1] != L'/')) {
        pattern[at++] = L'\\';
    }
    pattern[at++] = L'*';
    pattern[at] = 0;
    return 1;
}

/* 去掉尾部通配符与分隔符，规则与原生 Dir 一致。 */
static void trim_dir_path(wchar_t *s)
{
    size_t n = wcs_len(s);
    while (n > 0 && s[n - 1] == L'*') {
        n--;
    }
    while (n > 0 && s[n - 1] == L'/') {
        n--;
    }
    while (n > 0 && s[n - 1] == L'\\') {
        n--;
    }
    s[n] = 0;
}

/* selector==1：Dir。入参/出参布局见 filesystem.rs handle_fs_dir。 */
static int do_dir(FsBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    size_t off = 0;
    uint32_t file_explorer = 0;
    if (!read_u32_le(args, len, &off, &file_explorer)) {
        file_explorer = 0;
    }
    wchar_t raw_path[FS_MAX_PATH_CHARS];
    if (!read_utf16(args, len, &off, raw_path, FS_MAX_PATH_CHARS)) {
        return 0;
    }
    uint32_t subdirs = 0;
    uint32_t files_only = 0;
    uint32_t dirs_only = 0;
    uint32_t list_only = 0;
    if (!read_u32_le(args, len, &off, &subdirs)) {
        subdirs = 0;
    }
    if (!read_u32_le(args, len, &off, &files_only)) {
        files_only = 0;
    }
    if (!read_u32_le(args, len, &off, &dirs_only)) {
        dirs_only = 0;
    }
    if (!read_u32_le(args, len, &off, &list_only)) {
        list_only = 0;
    }
    wchar_t starts[FS_FILTER_CHARS];
    wchar_t contains[FS_FILTER_CHARS];
    wchar_t ends[FS_FILTER_CHARS];
    starts[0] = 0;
    contains[0] = 0;
    ends[0] = 0;
    /* 过滤串是可选的：解析失败就当作不过滤，并把游标推到末尾，
     * 避免后面把同一段字节误读成另一个字段。 */
    if (!read_utf16(args, len, &off, starts, FS_FILTER_CHARS)) {
        starts[0] = 0;
        contains[0] = 0;
        ends[0] = 0;
        off = len;
    } else if (!read_utf16(args, len, &off, contains, FS_FILTER_CHARS)) {
        contains[0] = 0;
        ends[0] = 0;
        off = len;
    } else if (!read_utf16(args, len, &off, ends, FS_FILTER_CHARS)) {
        ends[0] = 0;
    }
    (void)subdirs; /* subdirs 在原生命中解析但未参与结果组装 */

    wchar_t dir_path[FS_MAX_PATH_CHARS];
    if (raw_path[0] == 0 || (raw_path[0] == L'.' && raw_path[1] == 0) ||
        (raw_path[0] == L'.' && raw_path[1] == L'\\')) {
        DWORD n = GetCurrentDirectoryW(FS_MAX_PATH_CHARS, dir_path);
        if (n == 0 || n >= FS_MAX_PATH_CHARS) {
            return 0;
        }
    } else {
        size_t i = 0;
        while (raw_path[i] != 0 && i + 1 < FS_MAX_PATH_CHARS) {
            dir_path[i] = raw_path[i];
            i++;
        }
        dir_path[i] = 0;
        trim_dir_path(dir_path);
    }

    wchar_t pattern[FS_MAX_PATH_CHARS];
    if (!build_dir_pattern(dir_path, pattern)) {
        return 0;
    }

    WIN32_FIND_DATAW fd;
    for (size_t i = 0; i < sizeof(fd); i++) {
        ((unsigned char *)&fd)[i] = 0;
    }
    HANDLE h = FindFirstFileW(pattern, &fd);
    if (h == INVALID_HANDLE_VALUE) {
        return 0;
    }

    /* 第一遍：数文件/目录并累计文件总大小（结果头要放在条目前面）。 */
    uint32_t num_files = 0;
    uint32_t num_dirs = 0;
    uint64_t total_size = 0;
    do {
        if (!dir_entry_included(&fd, files_only, dirs_only, starts, contains, ends)) {
            continue;
        }
        if ((fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) {
            num_dirs++;
        } else {
            num_files++;
            total_size += ((uint64_t)fd.nFileSizeHigh << 32) | (uint64_t)fd.nFileSizeLow;
        }
    } while (FindNextFileW(h, &fd));
    FindClose(h);

    push_u32_le(b, subcmd);
    push_u32_le(b, file_explorer);
    push_u32_le(b, list_only);
    push_utf16(b, dir_path);
    push_u32_le(b, 1); /* success */
    push_utf16(b, dir_path);
    push_u32_le(b, num_files);
    push_u32_le(b, num_dirs);
    if (!list_only) {
        push_u64_le(b, total_size);
    }

    /* 第二遍：逐条输出名称与元数据。 */
    h = FindFirstFileW(pattern, &fd);
    if (h == INVALID_HANDLE_VALUE) {
        return 1;
    }
    do {
        if (!dir_entry_included(&fd, files_only, dirs_only, starts, contains, ends)) {
            continue;
        }
        int is_dir = (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        uint64_t size = ((uint64_t)fd.nFileSizeHigh << 32) | (uint64_t)fd.nFileSizeLow;
        push_utf16(b, fd.cFileName);
        if (!list_only) {
            uint32_t day = 1;
            uint32_t month = 1;
            uint32_t year = 1970;
            uint32_t minute = 0;
            uint32_t hour = 0;
            filetime_parts(&fd.ftLastWriteTime, &day, &month, &year, &minute, &hour);
            push_u32_le(b, (uint32_t)(is_dir ? 1 : 0));
            push_u64_le(b, size);
            push_u32_le(b, day);
            push_u32_le(b, month);
            push_u32_le(b, year);
            push_u32_le(b, minute);
            push_u32_le(b, hour);
        }
        if (b->failed || b->overflow) {
            break;
        }
    } while (FindNextFileW(h, &fd));
    FindClose(h);
    return 1;
}

/* selector==10：Cat。入参 [path utf16]，出参 [10][path][success=1][contents bytes_le]。 */
static int do_cat(FsBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    size_t off = 0;
    wchar_t path[FS_MAX_PATH_CHARS];
    if (!read_utf16(args, len, &off, path, FS_MAX_PATH_CHARS)) {
        return 0;
    }
    HANDLE h = CreateFileW(path, GENERIC_READ,
                           FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL,
                           OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h == INVALID_HANDLE_VALUE) {
        return 0;
    }
    LARGE_INTEGER file_size;
    if (!GetFileSizeEx(h, &file_size)) {
        CloseHandle(h);
        return 0;
    }
    uint64_t file_len = (uint64_t)file_size.QuadPart;
    /* 读取量受 core 分片预算约束；超出部分不读，尾部补一条截断提示。 */
    uint64_t want = file_len > (uint64_t)FS_CAT_READ_LIMIT ? (uint64_t)FS_CAT_READ_LIMIT : file_len;
    unsigned char *contents = (unsigned char *)GlobalAlloc(GMEM_FIXED, (size_t)want + 256);
    if (contents == NULL) {
        CloseHandle(h);
        return 0;
    }
    size_t total = 0;
    int ok = 1;
    while ((uint64_t)total < want) {
        uint64_t remain = want - (uint64_t)total;
        DWORD chunk = (DWORD)(remain > 1048576ULL ? 1048576ULL : remain);
        DWORD got = 0;
        if (!ReadFile(h, contents + total, chunk, &got, NULL) || got == 0) {
            ok = 0;
            break;
        }
        total += (size_t)got;
    }
    CloseHandle(h);
    if (!ok) {
        GlobalFree(contents);
        return 0;
    }
    if (file_len > want) {
        size_t at = total;
        at = append_literal(contents, at, "\n[truncated: file is ");
        at = append_u64_decimal(contents, at, file_len);
        at = append_literal(contents, at, " bytes, only first ");
        at = append_u64_decimal(contents, at, want);
        at = append_literal(contents, at, " bytes shown]");
        total = at;
    }
    push_u32_le(b, subcmd);
    push_utf16(b, path);
    push_u32_le(b, 1); /* success */
    push_bytes_le(b, contents, total);
    GlobalFree(contents);
    return 1;
}

/* selector==5：Remove。入参 [path utf16]，出参 [5][is_dir][path]。 */
static int do_remove(FsBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    size_t off = 0;
    wchar_t path[FS_MAX_PATH_CHARS];
    if (!read_utf16(args, len, &off, path, FS_MAX_PATH_CHARS)) {
        return 0;
    }
    DWORD attr = GetFileAttributesW(path);
    if (attr == INVALID_FILE_ATTRIBUTES) {
        return 0;
    }
    int is_dir = (attr & FILE_ATTRIBUTE_DIRECTORY) != 0;
    BOOL removed = is_dir ? RemoveDirectoryW(path) : DeleteFileW(path);
    if (!removed) {
        return 0;
    }
    push_u32_le(b, subcmd);
    push_u32_le(b, (uint32_t)(is_dir ? 1 : 0));
    push_utf16(b, path);
    return 1;
}

/* 逐级创建目录；返回 1 成功（含已存在），0 失败。 */
static int create_dir_all(const wchar_t *path)
{
    if (CreateDirectoryW(path, NULL)) {
        return 1;
    }
    if (GetLastError() == ERROR_ALREADY_EXISTS) {
        return 1;
    }
    wchar_t tmp[FS_MAX_PATH_CHARS];
    size_t n = wcs_len(path);
    if (n + 1 > FS_MAX_PATH_CHARS) {
        return 0;
    }
    for (size_t i = 0; i <= n; i++) {
        tmp[i] = path[i];
    }
    size_t start = 0;
    if (tmp[0] != 0 && tmp[1] == L':') {
        start = 2;
        while (tmp[start] == L'\\' || tmp[start] == L'/') {
            start++;
        }
    } else if (tmp[0] == L'\\' && tmp[1] == L'\\') {
        /* UNC：跳过 \\server\share，从共享根之后的分隔符开始逐级建。 */
        start = 2;
        int seen = 0;
        while (tmp[start] != 0 && seen < 2) {
            if (tmp[start] == L'\\' || tmp[start] == L'/') {
                seen++;
            }
            start++;
        }
    }
    for (size_t i = start; i < n; i++) {
        if (tmp[i] != L'\\' && tmp[i] != L'/') {
            continue;
        }
        wchar_t saved = tmp[i];
        tmp[i] = 0;
        if (tmp[0] != 0) {
            if (!CreateDirectoryW(tmp, NULL) && GetLastError() != ERROR_ALREADY_EXISTS) {
                tmp[i] = saved;
                return 0;
            }
        }
        tmp[i] = saved;
    }
    if (CreateDirectoryW(tmp, NULL) || GetLastError() == ERROR_ALREADY_EXISTS) {
        return 1;
    }
    return 0;
}

/* selector==6：Mkdir。入参 [path utf16]，出参 [6][path]。 */
static int do_mkdir(FsBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    size_t off = 0;
    wchar_t path[FS_MAX_PATH_CHARS];
    if (!read_utf16(args, len, &off, path, FS_MAX_PATH_CHARS)) {
        return 0;
    }
    if (!create_dir_all(path)) {
        return 0;
    }
    push_u32_le(b, subcmd);
    push_utf16(b, path);
    return 1;
}

/* selector==7：Copy。入参 [from utf16][to utf16]，出参 [7][1][from][to]。 */
static int do_copy(FsBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    size_t off = 0;
    wchar_t from[FS_MAX_PATH_CHARS];
    wchar_t to[FS_MAX_PATH_CHARS];
    if (!read_utf16(args, len, &off, from, FS_MAX_PATH_CHARS)) {
        return 0;
    }
    if (!read_utf16(args, len, &off, to, FS_MAX_PATH_CHARS)) {
        return 0;
    }
    if (!CopyFileW(from, to, FALSE)) {
        return 0;
    }
    push_u32_le(b, subcmd);
    push_u32_le(b, 1); /* success */
    push_utf16(b, from);
    push_utf16(b, to);
    return 1;
}

/* selector==8：Move。入参 [from utf16][to utf16]，出参 [8][1][from][to]。 */
static int do_move(FsBuffer *b, uint32_t subcmd, const unsigned char *args, size_t len)
{
    size_t off = 0;
    wchar_t from[FS_MAX_PATH_CHARS];
    wchar_t to[FS_MAX_PATH_CHARS];
    if (!read_utf16(args, len, &off, from, FS_MAX_PATH_CHARS)) {
        return 0;
    }
    if (!read_utf16(args, len, &off, to, FS_MAX_PATH_CHARS)) {
        return 0;
    }
    if (!MoveFileW(from, to)) {
        return 0;
    }
    push_u32_le(b, subcmd);
    push_u32_le(b, 1); /* success */
    push_utf16(b, from);
    push_utf16(b, to);
    return 1;
}

static void emit_chunks(const unsigned char *buf, size_t total_len)
{
    size_t chunk = (size_t)FS_CHUNK_BYTES;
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
        if (SlEmitChunk(FS_CHUNK_KIND, seq, total, buf + offset, (uintptr_t)piece) != 0) {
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
    uint32_t subcmd = 0;
    if (!read_u32_le(p, total_len, &off, &subcmd)) {
        return;
    }

    FsBuffer b;
    b.data = NULL;
    b.cap = 0;
    b.used = 0;
    b.failed = 0;
    b.overflow = 0;

    const unsigned char *rest = p + off;
    size_t rest_len = total_len - off;
    int ok = 0;
    switch (subcmd) {
        case FS_SELECTOR_PWD:
            ok = do_pwd(&b, subcmd);
            break;
        case FS_SELECTOR_CD:
            ok = do_cd(&b, subcmd, rest, rest_len);
            break;
        case FS_SELECTOR_DIR:
            ok = do_dir(&b, subcmd, rest, rest_len);
            break;
        case FS_SELECTOR_CAT:
            ok = do_cat(&b, subcmd, rest, rest_len);
            break;
        case FS_SELECTOR_REMOVE:
            ok = do_remove(&b, subcmd, rest, rest_len);
            break;
        case FS_SELECTOR_MKDIR:
            ok = do_mkdir(&b, subcmd, rest, rest_len);
            break;
        case FS_SELECTOR_COPY:
            ok = do_copy(&b, subcmd, rest, rest_len);
            break;
        case FS_SELECTOR_MOVE:
            ok = do_move(&b, subcmd, rest, rest_len);
            break;
        case FS_SELECTOR_DOWNLOAD:
        case FS_SELECTOR_UPLOAD:
            return; /* 由 Rust 侧短路走原生，BOF 不接管 */
        default:
            return;
    }

    if (ok && !b.failed && !b.overflow && b.used > 0) {
        emit_chunks(b.data, b.used);
    }
    if (b.data != NULL) {
        GlobalFree(b.data);
    }
}
