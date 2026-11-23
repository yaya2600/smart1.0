# Fs / Proc / Inject 命令层 BOF 契约

本文件记录 Specter 命令层第三批下沉 BOF 的线格式与边界，覆盖三组命令：

| 组 | 命令号 | 分片种类（kind） | 备注 |
|---|---|---|---|
| 文件系统 | `CommandFs` = **15** | 15 | Download(2) / Upload(3) 不接管 |
| 进程 | `CommandProcList` = **12**、`CommandProc` = **4112** | 12 / 4112 | Create(4) 不接管 |
| 注入 | `CommandInjectDll` = **22**、`CommandInjectShellcode` = **24**、`CommandSpawnDll` = **26** | 22 / 24 / 26 | 三兄弟共用一份 `.o` |

实现分三层：

| 层 | 文件 | 职责 |
|---|---|---|
| BOF | `agent/specter/bofs/fs/fs.c`、`proc/proc.c`、`inject/inject.c` | 解析入参、调 Win32、按原生格式编码、切片发送 |
| Agent | `agent/specter/src/dispatch/{filesystem,process,inject}.rs` | 前置 selector、跑 BOF、零分片时回落原生 |
| Core | `core/src/dispatch/bof_chunks.rs` + `assembly.rs` + `dispatcher_registration*.rs` | 按 kind 重组，`is_chunk_frame` 嗅探后交原生回调 |

## 0. 共同约定

- 所有 BOF 入参、出参均小端。
- 单条分片承载 **32 KiB**（`*_CHUNK_BYTES`），`total = ceil(len / 32 KiB)`。
- **空结果也必须发 1 片**（`total = 1`，零字节载荷），否则 core 永远凑不齐。
- 每片发送前查 `SlJobStopRequested()`；`SlEmitChunk` 返回非 0 立即停发，不补尾。
- 分片线格式（`core/src/dispatch/bof_chunks.rs::parse_chunk`）：
  `[0x53 u32][kind u32][seq u32][total u32][len u32][data]`，帧头 20 字节。
- core 侧重组完一律先 `PAYLOAD_ENDIAN.scope(PayloadEndian::Le, …)` 再交原生回调；
  Archon 分支的回调作用域是 Be，不切回会把长度字段读成天文数字。
- 分片种类写错不会报错，只会被 core 的 `other => warn!` 丢弃并等 30 s 超时，
  所以 agent 侧 `Response::new(command, chunk)` 的命令号必须与 kind 一致。

## 1. 文件系统 BOF（15）

### 1.1 命令语义

- 入参：与原生 `handle_fs` 完全一致，`[subcmd u32][subcmd 参数…]`，不需要额外前置 selector。
- 接管子命令：
  `Dir(1)`、`Cd(4)`、`Remove(5)`、`Mkdir(6)`、`Copy(7)`、`Move(8)`、`GetPwd(9)`、`Cat(10)`。
- 不接管：
  `Download(2)`、`Upload(3)` —— 依赖 `DownloadTracker` / `MemFileStore` 的 Rust 内存状态，
  在 `handle_fs` 里短路走原生。
- 出参：与原生回执逐字节同格式（目录项、`FILETIME` 秒、错误文本均沿用原生编码）。
- 分片种类：固定 **15**（`SL_CHUNK_KIND_FS`）。

### 1.2 常量与上限

| 常量 | 值 | 说明 |
|---|---|---|
| `FS_CHUNK_BYTES` | 32 KiB | 单条分片载荷 |
| `FS_INITIAL_BYTES` | 64 KiB | 结果缓冲初始容量 |
| `FS_MAX_BYTES` | 32 MiB | 结果总量上限，与 core 预算对齐 |
| `FS_EMIT_LIMIT` | 32 MiB − 8 KiB | 留头部余量，超过直接不发片 |
| `FS_CAT_READ_LIMIT` | `FS_EMIT_LIMIT` − 72 KiB | Cat 实际读取上限，给路径字段与截断提示留位 |
| `FS_MAX_PATH_CHARS` | 8192 | 路径缓冲（UTF-16 字符），`do_dir` 同时开三只约 48 KiB |
| `FS_FILTER_CHARS` | 1024 | 名称过滤串上限 |
| `FS_FILETIME_EPOCH_100NS` | 116444736000000000 | FILETIME → UNIX 秒的纪元差 |

### 1.3 失败与回落

任何一步解析失败、路径超长、缓冲溢出都**一个字节都不发**。Rust 侧看到零分片即回落原生实现，
由原生产出统一错误文本，避免 BOF 与原生两套错误格式并存。

## 2. 进程 BOF（12 / 4112）

### 2.1 入参

`run_proc_bof(selector, payload)` 在 payload 前追加 4 字节 selector：

```
[selector u32]
selector == 12   → [process_ui u32]
selector == 4112 → [subcmd u32][subcmd 参数…]
```

- `12` = `CommandProcList`；`4112` = `CommandProc`。
- 接管子命令：`Modules(2)`、`Grep(3)`、`Memory(6)`、`Kill(7)`。
- 不接管：`Create(4)` —— 需要拿 stdout/stderr 两段回执，保留原生。

### 2.2 出参与原生对齐

**List（12）**：

```
[process_ui u32]
每进程重复：
  [name utf16le len-prefixed 含 NUL]
  [pid u32][is_wow64 u32][ppid u32][session_id u32 = 0][threads u32]
  [user utf16le len-prefixed = 空串]
```

`session_id` 与 `user` 原生就是常量 0 / 空串，BOF 照抄，避免 core 解析器分叉。

**Modules（2）**：`[subcmd u32][pid u32]` + 每模块 `[name utf8 len-prefixed][base u64]`。
模块名按原生 `String::from_utf16_lossy(..).as_bytes()` 转 UTF-8，不带 NUL。

**Grep（3）**：入参 `[name utf16 len-prefixed]`；出参 `[subcmd u32]` + 每命中进程
`[name utf16][pid][ppid][user utf16 空串][arch u32]`（`is_wow64 ? 86 : 64`）。

**Memory（6）**：入参 `[pid u32][protection_filter u32]`；出参
`[subcmd][pid][filter]` + 每区域 `[base u64][size u32][protect u32][state u32][type u32]`
（`RegionSize` 与原生一样直接截到 u32）。`pid` 缺失即零分片回落。

**Kill（7）**：入参 `[pid u32]`；出参 `[subcmd][success u32][pid u32]`。
注意 success 在 pid 之前，与原生字段顺序一致。

### 2.3 常量与上限

| 常量 | 值 | 说明 |
|---|---|---|
| `PROC_CHUNK_BYTES` | 32 KiB | 单条分片载荷 |
| `PROC_INITIAL_BYTES` | 64 KiB | 结果缓冲初始容量 |
| `PROC_MAX_BYTES` | 32 MiB | 结果总量上限 |
| `PROC_GREP_NAME_CHARS` | 512 | Grep 过滤串上限 |
| `PROC_MODULE_NAME_CHARS` | 1024 | 模块名转 UTF-8 的临时缓冲 |

### 2.4 回落语义

`run_proc_bof` 返回 `None` 时按 selector 回到原生 `handle_proc_list` / `handle_proc`。
分片回包按 selector 挂回 `CommandProcList` 或 `CommandProc`，不能统一塞 `InlineExecute`，
否则 core 按外层命令选错解析器，分片静默超时。

## 3. 注入 BOF（22 / 24 / 26）

### 3.1 一份 `.o` 三种命令

`run_inject_bof(selector, payload, request_id, command)` 前置 selector，正文保持原生入参：

```
selector == 24（Shellcode）：
  [way u32][method u32][x64 u32][shellcode: bytes][args: bytes]
  way == 1（Inject）追加 [pid u32]
selector == 22（InjectDll）：
  [technique u32][pid u32][loader: bytes][dll: bytes][params: bytes]
selector == 26（SpawnDll）：
  [loader: bytes][dll: bytes][args: bytes]
```

字节串统一 `[len u32][bytes]`。`method` / `x64` / 24 的 `args` 原生只解析不使用，
BOF 照样读掉对齐游标，行为与原生一致。

### 3.2 出参与状态码

出参恒为单分片 `[status u32]`，kind = selector。状态码与 `DemonInjectError` 同值：

| 值 | 含义 |
|---|---|
| 0 | `Success` |
| 1 | `Failed` |
| 2 | `InvalidParam` |
| 3 | `ProcessArchMismatch`（本 BOF 不产生，原生路径仍可能） |

注入失败不释放远程内存，与原生实现一致：失败即停，不做额外清理。

### 3.3 分片种类

`22` / `24` / `26` 各自作为 kind，core 侧分别接回
`handle_inject_dll_callback` / `handle_inject_shellcode_callback` / `handle_spawn_dll_callback`。
注入类回执很小，走 core 默认 4 MiB 预算（`MAX_PENDING_CHUNK_BYTES`），不单开档位。

## 4. 分片预算一览

| kind | 命令 | core 预算 |
|---|---|---|
| 12 | ProcList | 32 MiB（`MAX_PENDING_PROC_BYTES`） |
| 4112 | CommandProc | 32 MiB |
| 15 | CommandFs | 32 MiB |
| 22 / 24 / 26 | 注入三兄弟 | 4 MiB（默认档） |

单请求分片数上限 `MAX_CHUNKS_PER_REQUEST = 4096`，等待超时 `BOF_CHUNK_TIMEOUT = 30 s`。

## 5. 回落语义（三组统一）

`run_fs_bof` / `run_proc_bof` / `run_inject_bof` 共用同一套判定：

| 情况 | 行为 |
|---|---|
| 加载器不可用 / 符号缺失（`Unavailable`） | 记 `debug!`，回落原生 |
| BOF 异常（`Failed`） | 记 `warn!`，回落原生 |
| BOF 跑完但零分片 | 记 `warn!`，回落原生 |
| 正常产出分片 | `DispatchResult::MultiRespond`，不再走原生 |

原生实现与其单测全部保留，回落路径行为不变。

## 6. 导入白名单

三份 `.o` 的 `__imp_` 符号全部落在加载器四支白名单（`ntdll/kernel32/gdi32/user32`）内，无 CRT 依赖。

**fs**：

```
CloseHandle, CopyFileW, CreateDirectoryW, CreateFileW, DeleteFileW, FindClose,
FindFirstFileW, FindNextFileW, GetCurrentDirectoryW, GetFileAttributesW,
GetFileSizeEx, GetLastError, GlobalAlloc, GlobalFree, MoveFileW, ReadFile,
RemoveDirectoryW, SetCurrentDirectoryW, SlEmitChunk, SlJobStopRequested
```

**proc**：

```
CloseHandle, CreateToolhelp32Snapshot, GlobalAlloc, GlobalFree, IsWow64Process,
Module32FirstW, Module32NextW, OpenProcess, Process32FirstW, Process32NextW,
TerminateProcess, VirtualQueryEx, WideCharToMultiByte, SlEmitChunk, SlJobStopRequested
```

**inject**：

```
CloseHandle, CreateProcessW, CreateRemoteThread, GetCurrentProcess, OpenProcess,
ResumeThread, TerminateProcess, VirtualAllocEx, VirtualProtectEx,
WriteProcessMemory, SlEmitChunk, SlJobStopRequested
```

## 7. 失败模式（已知）

- **MSVC 裸符号**：`__chkstk` / `memcpy` 等由 MSVC 直接写成外部符号，`TlHelp32.h` 的
  ToolHelp 系列没有 `WINBASEAPI` 修饰，加载器会把它们当普通符号重定位。若目标落在
  ntdll 高地址（`0x7FFE…`），与 BOF 节相距超过 2 GB，`call rel32` 截断后直接 AV。
  处理：`coffeeldr.rs` 增加近地址页（±1.75 GB、1 MB 步长双向扫、64 KiB 粒度）+
  `jmp [rip+0]` 跳板 + `__imp_*` 指针槽，并把 14 个裸符号加入 `DIRECT_BARE_SYMBOLS`。
- **COFF 符号表项 18 字节**：不是直觉的 20 字节；按 20 解会把符号名读飞。
- **路径超长**：超过 `FS_MAX_PATH_CHARS` 的入参零分片回落，由 `std::fs` 处理。
- **结果超限**：超过 `FS_MAX_BYTES` / `PROC_MAX_BYTES` 后停止追加，已收内容照发，
  不补发、不虚报条数。
- **地址回绕**：`VirtualQueryEx` 遍历到 `next == 0` 即收手，防死循环。

## 8. 质量门

```
pwsh -File agent\specter\bofs\build-bof.ps1
cargo test -p specter --lib -- --test-threads=1
cargo test -p smartlink-core --lib -- --test-threads=1
cargo fmt --check
cargo clippy
cargo check
```

- agent 侧 `bof_tests` 校验三份 `.o` 为 x64 COFF（machine `0x8664`、节数 > 0）。
- core 侧 `chunk_tests::proc_kind_uses_proc_byte_budget` 校验 12 / 4112 / 15 走 32 MiB 档，
  `inject_kinds_use_default_budget` 校验 22 / 24 / 26 走 4 MiB 档，
  `registered_kinds_are_distinct` 覆盖 13 个种类互不重复。
