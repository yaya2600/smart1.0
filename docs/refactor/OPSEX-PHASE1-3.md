# Specter OPSEC Phase 1–3 落地记录（2026-12-31）

> 范围：`agent/specter/`。目标是把「行为层高信号」和「静态品牌指纹」从默认路径上拿掉，
> 同时保留可回退的安全阀（syscall 表不可用时回落 Win32）。
> 对应上一轮评审中的 Phase 1（统一原生调用层）→ Phase 2（睡眠遮蔽）→ Phase 3（负收益项清理）。

## Phase 1 — 统一原生调用层（间接 syscall + 栈伪造）

新增 `agent/specter/src/nativecall.rs`：

| 导出 | 行为 |
|---|---|
| `init()` | 调用 `syscall::init()` 解析 ntdll SSN/间接跳转地址；解析 kernel32 的 `jmp [rbx]` gadget 并缓存，供栈伪造使用 |
| `virtual_alloc` / `virtual_alloc_hint` / `virtual_free` / `virtual_protect` | 本进程内存操作：优先间接 syscall（`NtAllocateVirtualMemory` / `NtFreeVirtualMemory` / `NtProtectVirtualMemory`），失败或表未初始化时回落 Win32 |
| `virtual_alloc_ex` / `write_process_memory` / `virtual_protect_ex` | 跨进程内存操作：优先 `NtAllocateVirtualMemory` / `NtWriteVirtualMemory` / `NtProtectVirtualMemory`，失败回落 `VirtualAllocEx` / `WriteProcessMemory` / `VirtualProtectEx` |
| `open_process` | 经 `spoof_call_4`（`gadget_addr` + `OpenProcess`）调用，失败回落直接 `OpenProcess` |

接线点：

- `main.rs`：`SpecterAgent::new` 之后调用 `specter::nativecall::init()`（失败只降级，不阻断启动）。
- `coffeeldr.rs`：BOF 节映像 / 近地址页的分配、保护位修改与释放改走 `nativecall`（原先 win32 直接调用）。
- `dispatch/inject.rs`（shellcode 路径）：`OpenProcess`、`VirtualAllocEx`、`WriteProcessMemory`、`VirtualProtectEx` 改走 `nativecall`。

边界（本轮未做）：

- 调用栈伪造目前只接在 `OpenProcess` 上；间接 syscall 路径的栈帧仍会看到 `specter` 模块内的 `sys_invoke` 返回地址。
  要把栈伪造接到 syscall 层，需要改动 `syscall/invoke.rs` 的 r11 配置传递（与现有 `spoof_trampoline` 的 r11/rbx 使用冲突），
  属于后续独立任务。
- `dispatch/inject.rs` 的反射 DLL 注入路径仍直接使用 Win32 内存 API；`CreateRemoteThread` 仍为直接调用。

## Phase 2 — 睡眠遮蔽（hardened Cronos）

- 新增技术编号 `SLEEP_TECHNIQUE_HARDENED = 3`（`sleep_obf/mod.rs`）：
  - 复用 Cronos 定时器队列 + `.rdata` XOR 加密；
  - 请求堆加密（多线程 Tokio runtime 时沿用现有自动降级逻辑）；
  - **PE 头页清零后 `VirtualProtect` 成 `PAGE_NOACCESS`**，解密回调先把头页改回 `PAGE_READWRITE` 再写回备份，最后恢复原保护位（`sleep_obf/cronos.rs`）。
- `SpecterConfig::default().sleep_technique` 由 0 改为 `SLEEP_TECHNIQUE_HARDENED`。
- 新增单测：`hardened_sleep_restores_pe_header_magic`（Windows）。

边界：没有实现 Shelter 式的 ROP 解密器 / 睡眠期撤销 `.text` 执行权限 / 整 PE 加密——这些需要把解密桩放进
模块外的执行内存或 ROP 链，工作量与风险都显著更高，留作 Phase 5+ 的独立项。

## Phase 3 — 负收益默认项与品牌指纹

- `amsi_etw_mode` 默认值由 `Hwbp` 改为 `None`（`config.rs`）：.NET execute-assembly 删除后 `hwbp` 路径已没有调用点，
  内联补丁（`bypass.rs`）属于高信号行为，改为显式配置才启用；对应单测更新为 `amsi_etw_defaults_to_none`。
- `pe_stomp` 保持在 `main.rs` 中注释关闭（上一轮已如此）。
- 静态命名去品牌化：
  - 单例互斥体：`Local\SmartLink-Specter` → `Local\{6F1D2C3A-9B4E-4F7A-8C1D-2E5B7A9F0C31}`（测试名加 `-test` 后缀）。
  - 持久化名：`SmartLink` → `WinSync`；`SmartLinkSystem` → `WinSyncSystem`；`SmartLink.cmd` → `WinSync.cmd`；
    `SmartLink.sct` → `WinSync.sct`；服务显示名 `Red Cell` → `Windows Sync Service`；
    PowerShell profile 标记 `# smartlink:specter` → `# win-sync:managed`；COM stub 落盘名 `com_stub.dll` → `winstub.dll`，
    `%LOCALAPPDATA%\SmartLink` → `%LOCALAPPDATA%\WinSync`。
  - `com_stub.ini` 文件名：**2027-01-01 G2 已改名为 `winstub.cfg` 并重编 DLL**（本行保留为当时记录）。
  - 相关单测（`dispatch/tests/persist.rs`）的期望字面量同步更新。

## 验证记录

```powershell
cargo fmt --all -- --check
cargo clippy -p specter --lib
cargo check  -p specter --all-targets
cargo test   -p specter --lib -- --test-threads=1
cargo build  -p specter --release --bin specter
powershell -ExecutionPolicy Bypass -File scripts\verify-bof-hardening.ps1 -Exe target\release\specter.exe
```

- fmt / clippy / check：0 警告。
- 单测：655 passed / 1 failed / 5 ignored；唯一失败仍是 `dispatch::network::tests::platform_logged_on_users_contains_current_user`
  （本机 WTS 会话枚举不含当前用户，环境性失败，未改动该模块）。
- release `specter.exe` 2,493,440 字节（GNU 工具链构建）。字符串复查（ASCII）：
  `Local\SmartLink-Specter`、`SmartLink-Specter`、`Red Cell`、`SmartLinkSystem`、`SmartLink.cmd`、`SmartLink.sct`、
  `# smartlink:specter` 均为 0 命中；`# win-sync:managed`、`WinSyncSystem`、`WinSync.cmd`、`winstub.dll` 各 1 命中；
  `PAGE_EXECUTE_READWRITE` 在 exe 中 0 命中。
- `verify-bof-hardening.ps1`：PASS（0 findings）。

## 仍未处理的静态指纹（下一轮候选）

- `SPECTER_*` 环境变量名与 CLI 参数串（17+ 处）。
- Rust panic 路径 `agent\specter\src\...`（40 处）。
- 内嵌 COM stub DLL 内的 `H# SmartLink COM stub` 等字符串（需要重编 `com-stub`）。
- 各 dispatch 错误文本中仍含 `Specter`/`CommandPersist` 等词（部分已随本次命名调整，但未全量清理）。
- 默认 UA（Chrome/136）、默认回连地址等常量。
