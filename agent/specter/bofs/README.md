# Specter BOF 源码目录

这里放**本项目自己的 BOF（Beacon Object File）源码**，每个功能一个子目录：

```
bofs/
  clipboard/   clipboard.c   2610 剪贴板
  fs/          fs.c          15 文件系统（Pwd/Cd/Dir/Cat/Remove/Mkdir/Copy/Move）
  harvest/     harvest.c     2580 凭据采集
  inject/      inject.c      22/24/26 注入三件
  input/       input.c       2600 键鼠注入
  proc/        proc.c        12/4112 进程列表与子命令
  rportfwd/    rportfwd.c    2540 端口转发
  screenshot/  screenshot.c  2510 截图
```

## 为什么是 .c 而不是 .rs

BOF 的本质是一块 **x86-64 COFF 目标文件**：智能体把 `.o` 的字节直接映射进内存、
修好重定位、再调入口函数。Rust 编不出「不带标准库、只依赖 Beacon API、
没有 CRT 依赖」的 COFF，所以这里统一用 C。

## 怎么编译

在仓库根目录：

```powershell
pwsh -File agent\specter\bofs\build-bof.ps1
```

脚本按顺序选工具链：

1. `x86_64-w64-mingw32-gcc`（mingw-w64，在 PATH 里就用它）；
2. 本机已安装的 Visual Studio：用 `vswhere.exe` 找到安装路径，
   走 `VC\Auxiliary\Build\vcvars64.bat` + `cl.exe`；
3. 都没有才报错退出（退出码 1）。

**没有 mingw-w64 也能编。** `cl /c` 产出的同样是 x86-64 COFF 目标文件，
正是 BOF 加载器要的格式。想强制走 MSVC 就加 `-Msvc`：

```powershell
pwsh -File agent\specter\bofs\build-bof.ps1 -Msvc
```

手动单编：

```bash
# mingw-w64
x86_64-w64-mingw32-gcc -c -O2 -o bofs\clipboard\clipboard.o bofs\clipboard\clipboard.c

# MSVC（先 call vcvars64.bat）
cl /nologo /c /utf-8 /O2 /GS- /Zl /favor:AMD64 /Fo:bofs\clipboard\clipboard.o bofs\clipboard\clipboard.c
```

MSVC 那几个开关不能省：

- `/utf-8`：源码是 UTF-8。不加会按系统代码页（中文 Windows 是 936/GBK）读，
  中文字符串会把结尾引号吞掉，报 `C2001: 字符串字面量中的换行符`。
- `/GS-`：BOF 没有 CRT 初始化，留着栈保护会引 `__security_cookie` 外部符号，
  加载器解析不到。
- `/Zl`：不往 `.drectve` 写默认库名。

**不要加 `-shared`**：那会产出 DLL；BOF 要的是可重定位的 `.o`（COFF object）。

## 怎么用

`.o` 的原始字节就是 `CommandInlineExecute` 的 `bof_file_id` 内容：

- 界面「脚本」页上传 `.o`；
- 或者把 `.o` 上传成 memfile，再用 `inline-execute <name> <args>`。

导出函数必须用 `__declspec(dllexport)` 吗？不需要——COFF 的入口由
`.o` 里的符号名指定，命令行里写的函数名就是符号名。

## 可以调用的 API

- Beacon 原生：`BeaconDataParse` / `BeaconDataInt` / `BeaconOutput` /
  `BeaconPrintf` / `BeaconIsAdmin` / `BeaconUseToken` / `BeaconRevertToken` …
- 本项目桥接：`SlJobStopRequested()` —— 长循环 BOF 每轮调用，返回 1 表示
  操作员要求停止，应立即保存现场后返回。
- 本项目桥接：`SlEmitChunk(kind, seq, total, buf, len)` —— 大块结果分片回传，
  见下一节。

链接器把 C 里的 `BeaconOutput(...)` 变成 `__imp_BeaconOutput` 重定位，
加载器按 `__imp_` 前缀查本项目的函数指针表。
## 分片回传：`SlEmitChunk`

「一次要回一大块结果」的 BOF（剪贴板、截图、文件下载）不能一次塞进回调：
单条回调有长度上限，而且大包会把 agent 的收发循环堵住。约定改成**分片回传**：

```c
// kind：命令号（2610 剪贴板 / 2510 截图 …），core 按它选解码器
// seq：片序号，从 0 开始
// total：总片数，>= 1
// buf/len：本片字节
__declspec(dllimport) int32_t SlEmitChunk(uint32_t kind, uint32_t seq, uint32_t total,
                                          const void *buf, uintptr_t len);
```

返回 0 表示已入队，非 0 表示没有可用的回传上下文（例如 BOF 不在任务线程里），
应当停止继续发片。

C 侧只需要手写上面这一行声明；链接器会把它变成 `__imp_SlEmitChunk` 重定位，
加载器按 `__imp_` 前缀查到 Specter 桥接的实现。`SlJobStopRequested()` 同理。

为什么不用 `BeaconOutput` 拼大字符串：它把整块内容一次性复制进单条回调，
256 KiB 的剪贴板会直接顶到回调上限，还会多一次内存拷贝。分片是最省事的一条路。

## 2610 剪贴板 BOF

源码 `clipboard/clipboard.c`，入口 `void go(char *args, int len)`。

入参（与 2610 原生请求字节完全一致，**大端**）：

```
[op u8][len u32 BE][utf8 文本，len 字节]
op = 0 读取；op = 1 写入
```

出参（与 2610 原生响应字节完全一致，**大端**）：

```
[status u8][len u32 BE][utf8 文本，len 字节]
status = 0 成功 / 2 文本过大 / 3 失败
```

整个响应按 32 KiB 切片，用 `SlEmitChunk(2610, seq, total, ...)` 回传；
core 侧的 `BofChunkTracker` 按 `(agent, request, kind)` 重组，
凑齐后交给 2610 的解码器落库——和跑原生命令的结果一模一样。

这样做的好处：core 不需要为 BOF 再写一套参数/结果编解码，
直接复用 `common/src/clipboard/codec.rs`。

编译：

```powershell
pwsh -File agent\specter\bofs\build-bof.ps1
```

产物是 `clipboard/clipboard.o`，已随仓库提交（16 KB）。改了 `.c` 就重跑一次脚本；
不要手改 `.o`。

本机构建实测（VS 18 / MSVC 14.51）：

- COFF 头 `machine (x64) = 0x8664`；
- 重定位只出现 `ADDR32NB(3)` 与 `REL32(4)`，都在加载器支持列表内；
- 外部符号全是 `__imp_*`，其中 `__imp_SlEmitChunk` / `__imp_SlJobStopRequested`
  走专用桥接分支，其余走 `kernel32.dll` / `user32.dll` 的通用解析。

## 2600 输入 BOF

源码 `input/input.c`，入口 `void go(char *args, int len)`。

入参就是 2600 原生请求字节（**大端**），与 `common/src/input/codec.rs` 的
`decode()` 一一对应：

```
[seq u32][count u8][事件...]
1 绝对移动 [x u16][y u16]          2 相对移动 [dx i16][dy i16]
3 鼠标按键 [btn u8(1..5)][down u8]  4 滚轮     [delta i16]
5 键盘     [vk u16][down u8]        6 文本     [len u16][utf8 文本]
```

**成功时一个字都不输出。** 输入事件最高约 62.5 批/秒，每批都回执会把控制
通道刷满。只有参数不合法、或 `SendInput` 实际注入条数与预期不符时，才用
`BeaconOutput(0, …)` 写一条错误文本，由 Specter 转成 `BeaconOutput/ErrorMessage`
显示给操作员。

为什么不走 `SlEmitChunk`：输入没有「结果」可回传，硬塞一条空回执只是浪费
带宽。想确认是否生效，看屏幕就行。

事件边解析边注入：一条文本事件最多 65535 字节，展开成 UTF-16 是十几万条
`INPUT`，不可能整批放进固定数组。BOF 按 64 条一片边填边发，切分边界和顺序
与 Rust 原生实现完全一致；每片 `SendInput` 前查一次 `SlJobStopRequested()`，
操作员点停止就静默放弃（停止不是错误）。

加载器不可用（`BOF_COULD_NOT_RUN` / 符号缺失 / 运行异常）时，Specter 会自动
回落原生 `SendInput` 实现，行为与旧版本完全一致。

编译：

```powershell
pwsh -File agent\specter\bofs\build-bof.ps1
```

产物是 `input/input.o`（约 18 KB），已随仓库提交。改了 `.c` 就重跑脚本。

本机构建实测（VS 18 / MSVC 14.51）：

- COFF 头 `machine (x64) = 0x8664`，4 个节；
- 外部符号全是 `__imp_*`：`SendInput`（user32）、`MultiByteToWideChar` /
  `GlobalAlloc` / `GlobalFree`（kernel32）、`BeaconOutput` / `SlJobStopRequested`
  （本项目桥接）。

## 2520 / 2540 端口转发 BOF（`rportfwd`）

源码 `rportfwd/rportfwd.c`，入口 `void go(char *args, int len)`。

先说清楚分工，别把两件事混在一起：

| 命令 | 谁做 | 为什么 |
|---|---|---|
| 2520 SOCKS5 | **agent 原生 socket**（`dispatch/network` 的状态机） | 一条 SOCKS 连接是「握手 → 多次读写 → 关闭」的长会话，core 会持续下发子命令。BOF 是「进去一次、跑完返回」，收不到后续子命令，做不了。 |
| 2540 端口转发（含反向） | **本 BOF** | 一次性：监听 → 接受 → 双向搬运 → 断开，全程自己闭环，不需要操作员再干预。 |

`core/src/dispatch/bof_chunks.rs` 目前只登记 2610 / 2510 两种分片 kind，
2520 的分片会被归到 `other` 并静默丢弃——这也是 2520 不做 BOF 的直接原因。

入参（大端，字段顺序固定）：

```
[bind_len u8][bind_ip utf8]     bind_len=0 → 绑 127.0.0.1
[bind_port u16]                0 → 系统分配，实际端口会打印出来
[target_len u8][target utf8]
[target_port u16]
[connect_timeout_ms u32]       可选；缺省或 0 用 5000 ms
```

尾部多出字节一律判参数错误、整条不执行：宁可报错，也不要按错位的字段
去连一个莫名其妙的目标。

出参全是 `BeaconOutput` 普通文本（开始监听、每条连接、错误、退出），
不做分片——转发数据本身不产生回执，避免把控制通道刷满。

生命周期：串行处理连接（处理完一个再 accept 下一个），不需要多线程，
也不会占满 agent 线程池。要并发就起多个 BOF 监听不同端口。每轮
accept / recv 都查 `SlJobStopRequested()`，点停止后最多约 250 ms 退出。
对端 EOF 时用 `SlTcpShutdown(other, 2)` 把 FIN 传给另一侧，而不是直接
`close` 把反方向也掐断。

用到的桥接（都在 `src/bof_net.rs`，线程局部句柄表，BOF 线程退出自动回收）：

```c
__declspec(dllimport) void    BeaconOutput(int32_t type, const char *data, int32_t len);
__declspec(dllimport) int32_t SlJobStopRequested(void);
__declspec(dllimport) int64_t SlTcpListen(const char *bind_ip, uint16_t port);
__declspec(dllimport) uint16_t SlTcpPort(int64_t sock);
__declspec(dllimport) int64_t SlTcpAccept(int64_t listener, uint32_t timeout_ms);
__declspec(dllimport) int64_t SlTcpOpen(const char *host, uint16_t port, uint32_t timeout_ms);
__declspec(dllimport) int32_t SlTcpSend(int64_t sock, const void *buf, uint32_t len);
__declspec(dllimport) int32_t SlTcpRecv(int64_t sock, void *buf, uint32_t max_len, uint32_t timeout_ms);
__declspec(dllimport) int32_t SlTcpShutdown(int64_t sock, int32_t how);
__declspec(dllimport) int32_t SlTcpClose(int64_t sock);
```

返回约定：`SlTcpRecv` 返回 `>0` 字节数 / `0` 对端关闭 / `-1` 错误 / `-2` 超时；
`SlTcpAccept` 的 `-2` 是超时（回去查停止标志）。句柄只在创建它的那个
BOF 线程有效，跨线程传句柄会拿到 -1，这是设计如此。

编译：

```powershell
pwsh -File agent\specter\bofs\build-bof.ps1
```

产物 `rportfwd/rportfwd.o`（12656 字节）已随仓库提交。

本机构建实测（VS 18 / MSVC 14.51）：

- `machine (x64) = 0x8664`；
- 重定位：`REL32(4)` / `REL32_1..5` / `ADDR32NB(3)`，全在加载器支持列表内；
- 外部符号 11 条：8 个 `__imp_SlTcp*` + `__imp_SlJobStopRequested` + `__imp_BeaconOutput`，
  另有 2 条 `__ImageBase`（不是 `__imp_` 前缀，见下节）。

## 15 文件系统 BOF（`fs`）

源码 `fs/fs.c`，入口 `void go(char *args, int len)`。

入参小端 `[subcmd u32][子命令参数…]`，与原生 `handle_fs` 完全一致。接管的子命令：

| subcmd | 名称 | 备注 |
|---|---|---|
| 9 | Pwd | |
| 4 | Cd | |
| 1 | Dir | |
| 10 | Cat | 单文件读取上限 = 32 MiB 总预算 − 8 KiB 头部 − 72 KiB 路径余量 |
| 5 | Remove | |
| 6 | Mkdir | |
| 7 | Copy | |
| 8 | Move | |

`Download(2)` / `Upload(3)` **不进来**：它们依赖 `DownloadTracker` / `MemFileStore`
的内存状态，由 Rust 侧短路走原生。

出参与原生回执逐字节同格式，分片种类固定 **15**（`SL_CHUNK_KIND_FS`），
单片 32 KiB，总量上限 32 MiB（`FS_MAX_BYTES`），路径缓冲 8192 个 UTF-16 字符
（`FS_MAX_PATH_CHARS`，一次开三只合计约 48 KiB，避免顶爆工作线程栈）。

任何一步失败（入参解析失败 / `GlobalAlloc` 失败 / 结果超限）都**不发片**：
Rust 看到零分片回落原生实现，由原生产出原有错误文本。BOF 里不另造错误格式，
避免两套回执不一致。

## 12 / 4112 进程 BOF（`proc`）

源码 `proc/proc.c`。入参小端：

```
selector = 12   ：[process_ui u32]
selector = 4112 ：[subcmd u32][子命令参数…]
```

接管的子命令：`Modules(2)` / `Grep(3)` / `Memory(6)` / `Kill(7)`。
`Create(4)` **不接管**：要同时回 stdout 与 stderr 两段，由 Rust 侧短路走原生。

出参与原生回执逐字节同格式，分片种类就取 selector 本身（**12 / 4112**），
core 不必为 BOF 另建种类号。上限同 fs：32 KiB/片、32 MiB 总量。

所有进程/模块枚举都走 ToolHelp32（`CreateToolhelp32Snapshot` /
`Process32FirstW` / `Module32FirstW` 等）。这些在 `TlHelp32.h` 里是
**裸外部符号**而不是 `__imp_` 导入槽，解析路径见文末第 3 条坑。

## 22 / 24 / 26 注入 BOF（`inject`）

源码 `inject/inject.c`，同一份 `.o` 接三个命令号。入参小端：

```
selector 24（shellcode）：[way u32][method u32][x64 u32][shellcode bytes][args bytes]
                          way == 1（Inject）时末尾再跟 [pid u32]
selector 22（DLL）      ：[technique u32][pid u32][loader bytes][dll bytes][params bytes]
selector 26（spawn dll） ：[loader bytes][dll bytes][args bytes]
```

字节串统一 `[len u32][bytes]`，与 `dispatch/wire.rs::parse_bytes_le` 同格式。

出参恒为 `[status u32]`，**固定 1 片**，分片种类 = selector（22 / 24 / 26）。
状态码沿用 `DemonInjectError`：`0` Success / `1` Failed / `2` InvalidParam /
`3` ProcessArchMismatch。

算法与 `dispatch/inject.rs` 的 Windows 原生实现逐条对齐；唯一差别是错误只回状态码，
不再打 `tracing` 日志——BOF 里没有 tracing，日志留在 Rust 侧按返回值补。
失败分支不释放已分配的远程内存，与原生保持一致。

## MSVC 2022+ 产物的两个坑（加载器已处理）

1. **`__ImageBase` 外部符号**：MSVC 会把 `__ImageBase` 写成未定义符号，供
   `.pdata/.xdata` 的 unwind 描述表和 image-relative 寻址使用。它不是导入函数，
   不能进函数指针槽；`coffeeldr` 直接把它解析成「本次分配的所有节基址的最小值」。
2. **`ADDR32NB` 是 image-relative**：x64 上 `IMAGE_REL_AMD64_ADDR32NB(3)` 写的是
   `目标地址 - __ImageBase` 的 32 位 RVA，不是绝对 VA。按绝对 VA 截断会得到一个
   完全不沾边的位移，`.pdata` 一用就崩。`rportfwd.o` 里这类重定位有 30 多条，
   `coffeeldr_tests::rportfwd_object_resolves_imports_and_runs` 就是这条路径的回归测试。

3. **ToolHelp32 一族是裸外部符号**：`TlHelp32.h` 的函数声明没有 `WINBASEAPI`，
   `cl /c` 编出来是裸外部符号（调用点直接 `call rel32`），不是 `__imp_` 导入槽。
   加载器按裸名从 `kernel32.dll` 解析，并写成紧贴 BOF 的跳板
   （`jmp qword ptr [rip+0]`）。白名单在
   `coffeeldr.rs::resolve_direct_runtime_symbol` 的 `DIRECT_BARE_SYMBOLS`
   （14 项，含 `__chkstk` / `memcpy` / `Process32FirstW` 等）。漏掉一项，
   整个 proc BOF 会在解析阶段 missing symbol，命令静默回落原生。
4. **COFF 符号表项是 18 字节，不是 20**：`IMAGE_SYMBOL` 为 8 字节短名 + 4 字节值 +
   2 字节节号 + 2 字节类型 + 1 字节存储类 + 1 字节辅助计数。按 20 字节步长遍历会
   一路错位，把符号名读成垃圾。`coffeeldr.rs` 的 `SYMBOL_SIZE = 18`。

另外 MSVC 2022+ 会生成 `.chks64` 节（校验和），以及 `.drectve` 里的
`/DEFAULTLIB:uuid.lib`。前者是普通可分配节，照常映射；后者加载器不读，
不会去链 `uuid.lib`。