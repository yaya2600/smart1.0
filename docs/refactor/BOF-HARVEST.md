# Harvest（2580）BOF 契约

本文件记录 Specter 侧 `CommandHarvest`（命令号 **2580**）搬进 BOF 后的线格式与边界。
实现分三处：

| 层 | 文件 | 职责 |
|---|---|---|
| BOF | `agent/specter/bofs/harvest/harvest.c` | 枚举路径、读文件、编码、切片发送 |
| Agent | `agent/specter/src/dispatch/harvest.rs` | 跑 BOF；不可用时回落原生 `collect_credentials()` |
| Core | `core/src/dispatch/bof_chunks.rs` + `core/src/dispatch/assembly.rs` | 按 kind=2580 重组，交给原生 `handle_harvest_callback` |

## 1. 命令语义

- 入参：无。`go(args, len)` 明确忽略两者；agent 路由仍把 `package.payload` 传进来只为签名统一。
- 出参：与原生 2580 回执**逐字节同格式**，小端：

```
[count u32 LE]
重复 count 次：
  [kind_len u32 LE][kind UTF-8 bytes]
  [path_len u32 LE][path UTF-8 bytes]
  [data_len u32 LE][data bytes]
```

`kind` 只有三种取值：`ssh_key` / `cookie_db` / `credentials`。

## 2. 分片传输

- 分片种类：`SL_CHUNK_KIND_HARVEST = 2580`（与命令号一致）。
- 单条分片承载 **32 KiB**（`HARVEST_CHUNK_BYTES`），`total = ceil(len / 32 KiB)`。
- **空结果也必须发 1 片**（`total = 1`，载荷为零字节），否则 core 永远等不到完整包。
- 每片发送前查 `SlJobStopRequested()`；任务被取消即停止，已发分片留在 core 侧等 30 秒超时丢弃。
- 任一片 `SlEmitChunk` 返回非 0 立即停止，不补发尾部。

core 侧（`bof_chunks.rs`）：

| 参数 | 值 | 说明 |
|---|---|---|
| 单请求分片数上限 | 4096 | `MAX_CHUNKS_PER_REQUEST`，防 `total` 被滥用 |
| 累计字节上限 | 32 MiB | `MAX_PENDING_HARVEST_BYTES`，与 agent 侧 `HARVEST_MAX_BYTES` 对齐 |
| 等待超时 | 30 s | `BOF_CHUNK_TIMEOUT`，超时整请求丢弃 |

重组完成后 `assembly.rs` 把作用域显式切回 `PayloadEndian::Le`，再交给原生
`core/src/dispatch/harvest.rs::handle_harvest_callback` 解析、落库、发 `HarvestCount` 事件。

## 3. 采集清单与顺序

顺序与原生实现一致：

1. **SSH 私钥**（kind=`ssh_key`）：`%USERPROFILE%\.ssh\*`（回退 `%HOME%`）。跳过目录与 `.`/`..`；
   内容必须像私钥才收：`openssh-key-v1\0` 裸私钥，或 `-----BEGIN` 头且首行不含 `PUBLIC KEY`。
2. **浏览器 Cookie**（kind=`cookie_db`）：
   - `%LOCALAPPDATA%` 下 Chrome / Edge / Chromium / Brave 各两条（`Default\Network\Cookies` 与 `Default\Cookies`），共 8 条；
   - `%APPDATA%\Mozilla\Firefox\Profiles\*\cookies.sqlite`（每个 profile 一条）。
3. **已知云凭据**（kind=`credentials`）：`%USERPROFILE%` 下
   `.aws\credentials`、`.docker\config.json`、`.kube\config`。

## 4. 内存与大小边界

- 结果缓冲初始 64 KiB，倍增扩容，硬上限 **32 MiB**；超限置 `overflow`，停止写入但已收内容照发。
- 刻意**不用 `GlobalReAlloc`**：新块 `GlobalAlloc(GMEM_FIXED)` + 手抄 + `GlobalFree` 旧块，避开固定块重分配语义差异。
- 单文件上限 **8 MiB**（`HARVEST_PER_FILE_MAX`）：Chrome/Edge 的 Cookies 常到几 MB；原生实现不设限，这里放宽到 8 MiB 以免丢大库。
- 单条 entry 在读完并校验通过前不推进 `used`；读失败、长度不符、私钥校验失败都整条回滚。
- 路径缓冲 1024 个宽字符；`CreateFileW` 用 `FILE_SHARE_READ|WRITE|DELETE`，允许浏览器占用时读取。
- 路径统一 `WideCharToMultiByte(CP_UTF8)`；Rust 侧按 UTF-8 解。

## 5. 回落语义

`run_harvest_bof()` 返回 `None` 时，`handle_harvest()` 走原生 `collect_credentials()`：

| 情况 | 行为 |
|---|---|
| 加载器不可用 / 符号缺失（`BOF_COULD_NOT_RUN` / `BOF_SYMBOL_NOT_FOUND`） | 记 `debug!`，回落原生 |
| BOF 异常（`BOF_EXCEPTION`） | 记 `warn!`，回落原生 |
| BOF 跑完但零分片 | 记 `warn!`，回落原生（正常路径必发 1 片） |
| 正常产出分片 | 每片包成 `CommandInlineExecute` 回包，不再走原生 |

原生实现与其单测（`agent/specter/src/dispatch/tests/harvest.rs`）未改动，回落路径行为不变。

## 6. 导入白名单

`harvest.o` 的 `__imp_` 符号全部落在加载器四支白名单（`ntdll/kernel32/gdi32/user32`）内的 kernel32，加两个桥接符号：

```
CloseHandle, CreateFileW, FindClose, FindFirstFileW, FindNextFileW,
GetEnvironmentVariableW, GetFileSizeEx, GlobalAlloc, GlobalFree, ReadFile,
WideCharToMultiByte, SlEmitChunk, SlJobStopRequested
```

无 CRT 依赖。

## 7. 失败模式（已知）

- 单文件超过 8 MiB 直接跳过（不截断）；若某 Cookie 库确实更大，需要上调 `HARVEST_PER_FILE_MAX`，同时评估 32 MiB 总上限。
- 总量超 32 MiB 时，超出部分静默丢弃；`count` 字段按实际写入条数回填，不会虚报。
- 路径超过 1023 个宽字符的文件跳过（极端长路径）。

## 8. 质量门

```
pwsh -File agent\specter\bofs\build-bof.ps1
cargo test -p smartlink-specter --lib -- --test-threads=1
cargo test -p smartlink-core --lib -- --test-threads=1
```

- agent 侧 `bof_tests::harvest_bof_is_x64_coff` 校验 COFF 机种 `0x8664` 与节数 > 0。
- core 侧 `chunk_tests::harvest_kind_uses_harvest_byte_budget` 校验 2580 走 32 MiB 档位、
  同字节按剪贴板种类会被 4 MiB 上限拒绝；`registered_kinds_are_distinct` 覆盖 2580 不与他人重复。