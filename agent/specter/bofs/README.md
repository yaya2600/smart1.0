# Specter BOF 源码目录

这里放**本项目自己的 BOF（Beacon Object File）源码**，每个功能一个子目录：

```
bofs/
  clipboard/
    clipboard.c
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

脚本会：

1. 找 `x86_64-w64-mingw32-gcc`（mingw-w64 工具链）；
2. 扫 `bofs/*/*.c`，每个编成同目录下的 `.o`；
3. 任何一条编译失败都以非零退出码退出，并打印原始错误。

手动单编：

```bash
x86_64-w64-mingw32-gcc -c -O2 -o bofs\clipboard\clipboard.o bofs\clipboard\clipboard.c
```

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

产物是 `clipboard/clipboard.o`。本机没有 mingw-w64 时脚本会以退出码 1 报错，
需要在装了 mingw-w64 的 Windows 构建机上跑一次，再把 `.o` 拷回来。
