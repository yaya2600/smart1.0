# Specter BOF 源码目录

这里放**本项目自己的 BOF（Beacon Object File）源码**，每个功能一个子目录：

```
bofs/
  clipboard/
    clipboard.c
  input/
    input.c
  screenshot/
    screenshot.c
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