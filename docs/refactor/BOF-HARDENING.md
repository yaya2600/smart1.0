# BOF 专项加固记录（2026-12-31）

范围：Specter 的 BOF 加载器、Beacon/Sl 兼容 API 解析、内嵌 BOF 目标文件、内建命令的 BOF 调用链。
目标：BOF 优先且**不回退**；去掉静态明文指纹；消除 RWX 窗口；降低行为可观测面；提供本地回归门。

## 1. 已落地改动

| 项 | 改动 | 位置 |
|---|---|---|
| 符号解析哈希化 | `resolve_beacon_api` 的 `match bare` 改编译期 FNV-1a 64 位哈希查表；`DIRECT_BARE_HASHES` 同样只存哈希；未实现但属于 `Beacon`/`Sl` 命名段的符号仍解析为空槽（前缀常量 XOR 0x5A 存放，产物无明文） | `agent/specter/src/beacon_api.rs`、`agent/specter/src/coffeeldr.rs` |
| release 无日志字符串 | Specter 的 tracing 特性由 `release_max_level_info` 改为 `release_max_level_off`（release 全部宏编译为空；debug/test 仍保留 INFO） | `agent/specter/Cargo.toml` |
| 崩溃诊断静默化 | VEH handler 删除 `eprintln!("BOF_CRASH_VEH: ...")` 两处文本输出，只保留 `EXCEPTION_CODE/ADDR/OP/FAULT_VA` 原子量 | `agent/specter/src/coffeeldr.rs` |
| 内嵌 `.o` 打包 | `build.rs` 把 7 个运行时 BOF 目标文件逐字节 XOR 流掩码写入 `OUT_DIR/<name>.o.obf`；`bof_blob::unpack` 运行时还原；`dispatch/*.rs` 用 `LazyLock<Vec<u8>>` 首次执行时解包缓存。掩码仅是静态签名混淆，不是加密 | `agent/specter/build.rs`、`agent/specter/src/bof_blob.rs`、`agent/specter/src/dispatch/{clipboard,filesystem,harvest,inject,input,process,screenshot}.rs` |
| 无 RWX | 节映像与近地址跳板页装配期只申请 `PAGE_READWRITE`，执行前统一 `VirtualProtect` 成 RX；`(is_exec,is_write)` 的节也降为 RX（不允许 W+X） | `agent/specter/src/coffeeldr.rs` |
| VEH 一次注册 | 进程内首次 BOF 执行时 `AddVectoredExceptionHandler` 一次、永不反注册；新增 `ACTIVE` 窗口标记，窗口外访问违例一律放行（`EXCEPTION_CONTINUE_SEARCH`） | `agent/specter/src/coffeeldr.rs` |
| BOF 优先不回退 | `chunk_bof::run_once` 返回 `Result<Vec<Vec<u8>>, String>`；fs/proc/inject/screenshot/clipboard/harvest/input 的 Windows 路径只走 BOF，失败直接 `error_output_response`（可读错误），原生实现只在非 Windows 构建/单测保留 | `agent/specter/src/dispatch/*.rs`、`agent/specter/src/dispatch/chunk_bof.rs` |

## 2. 不做的项及原因

- **不取消 threaded BOF 的新线程**：`bof_thread_entry` 是模块内函数，`CreateThread` 的起点地址在模块内（非私有内存）。BOF 私有内存只出现在调用栈下层，换线程模型不会改变这一点，反而会失去 JobStore 的挂起/终止能力。线程入口与 JobStore 语义保持原样。
- **不保证任意第三方 BOF 在内存中匿名**：标准 BOF 的 `.o` 必须带 `__imp_Beacon*` 等导入名才能链接，公开 BOF 二进制层面就有这些字符串。哈希化只能去掉 agent 自身的明文表；运行时加载的 `.o` 仍会在内存里出现名字。要根除只能换自定义 BOF SDK（破坏生态兼容）。

## 3. 验证

```powershell
# 工具链（本机示例，无管理员权限：w64devkit + Rust GNU 工具链）
cargo check -p specter --lib
cargo test  -p specter --lib -- --test-threads=1
cargo clippy -p specter --lib
cargo build -p specter --release --bin specter

# 静态回归门（对 release 产物）
pwsh -File scripts\verify-bof-hardening.ps1 -Exe target\release\specter.exe

# 活动进程内存扫描：列出私有可执行页并搜索旧明文标记（只读；需可读目标进程）
powershell -ExecutionPolicy Bypass -File scripts\scan-bof-memory.ps1 -ProcessName specter
```

`scripts/yara/smartlink_bof_legacy.yar` 是加固前的特征参考，加固后的 release `specter.exe` 应为 0 命中。

测试基线（2026-12-31，本机 GNU 工具链）：`cargo test -p specter --lib -- --test-threads=1`
= 653 passed / 1 failed（`dispatch::network::tests::platform_logged_on_users_contains_current_user`，
WTS 会话枚举在本机测试会话中不含当前用户，与本次改动无关，核对后单列为环境问题）/ 5 ignored。

## 4. 已知遗留

- 原生回落实现仍在源码中（Windows 非测试构建为 dead code，以 `#![cfg_attr(windows, allow(dead_code))]` 显式标注）；后续可单独清理删除。
- 错误响应体（`error_output_response`）里的文本是新写的，不含 `BOF`/`Beacon` 字样；如果后续新增提示语，注意不要重新引入明文标记。
- `scripts/verify-bof-hardening.ps1` 是静态门，`scripts/scan-bof-memory.ps1` 是活动进程内存扫描门；ETW/hook 级的时序行为验证仍需在实验环境另行进行。
