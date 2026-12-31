# 剩余工作总方案（2026-12-31）

> 目标：把 agent 收敛为「最小内核 + 资产/插件运行时」，持久化参数与资产由 master 决定并下发；
> 同时收尾行为层强化与静态指纹残留。本文按依赖顺序列出所有未完成事项，作为后续开工依据。

## 0. 已完成基线（截至本文件）

- BOF 加固：Beacon/Sl API 名字哈希、`Nt*` 名字哈希、release tracing off、VEH 静默/单次注册、
  `.o` 掩码打包、无 RWX、BOF 强制不回退。
- 间接 syscall 统一出口 `nativecall`（BOF 加载器 / shellcode 注入内存路径接入）；`OpenProcess` 调用栈伪造。
- 睡眠遮蔽 `SLEEP_TECHNIQUE_HARDENED`（堆加密 + PE 头页 NOACCESS），已设为默认。
- AMSI/ETW 高信号模块（`bypass.rs` / `hwbp.rs`）已删除，默认模式改为 `none`。
- 五个 dispatch 模块的原生实现 `cfg` 排除出 Windows 非测试构建；保留 fs Download/Upload、proc Create、KCP 实时 input/clipboard。
- com-stub 外置（阶段 A）：资产从 `agent/specter/assets/` 移到 `app/assets/com_stub.dll`，
  master 在 `CommandPersist` COM 劫持安装时把 `[len u32][dll bytes]` 追加到 payload 尾部；agent 从 payload 解析。
- 静态清理：`SPECTER_*` 环境变量名 / CLI 参数 / `Nt*` 名字哈希化；panic 路径已 remap；KCP 域分隔常量已更换；
  持久化/服务名去品牌化（WinSync 系列）。

## 1. P1 · 持久化 spec（master 决定名称与随机化）

### 线格式（`CommandPersist(3000)`，向后兼容）

```
[method u32][op u32]
  install: [cmd_len u32][command utf8]
  (install 且 method=7 时：COM stub DLL 追加在最后 [stub_len u32][stub bytes])
[spec_len u32][spec bytes]     ← 新增，install/remove 都带

spec := [version u8 = 1] { [tag u8][len u16 LE][utf8] }*
```

TLV tags（缺失字段 = agent 默认值，作为首版兼容）：

| tag | 字段 | 当前默认 |
|---:|---|---|
| 1 | run_value | `WinSync` |
| 2 | startup_file | `WinSync.cmd` |
| 3 | ps_marker | `# win-sync:managed` |
| 4 | task_user | `WinSync` |
| 5 | task_system | `WinSyncSystem` |
| 6 | service_name | `WinSync` |
| 7 | service_display | `Windows Sync Service` |
| 8 | data_dir | `WinSync` |
| 9 | sct_name | `WinSync.sct` |
| 10 | stub_dll_name | `winstub.dll` |
| 11 | stub_ini_name | `com_stub.ini` |
| 12 | com_clsid | `{42aedc87-2188-41fd-b9a3-0c966feabec1}` |

### 步骤

1. **agent 解析 + 使用**：`PersistSpec` 结构 + TLV 解析；`persist_paths()` 与各 `persist_*` 函数改用 spec 字段
   （缺省兜底保留）；单测覆盖 TLV 解析/往返/缺省。涉及 `dispatch/persist.rs`、`tests/persist.rs`。
2. **master 生成/保存/下发**：`app::agent_send_raw` 的 COM-stub 注入点扩展为「追加 spec +（method=7）追加 stub」；
   安装时为各名称生成随机后缀并写入 `ts_agents.persistence`（或新字段），卸载读取同一 spec 重发；
   `master/src/lib/persistenceAgent.ts` 的 `buildPersistPayload` 支持 spec。
3. **卸载 3010**：`uninstall.rs` 解析尾部可选 spec，清理逻辑使用 spec（不再依赖常量）。
4. **删除默认兜底**：所有 master 路径都发送 spec 后，移除 agent 中的 `WinSync*` 等常量与默认值。

### 验收

- 同一 `install_id` 的安装/卸载使用同一名称；随机名安装后 agent 产物的 `WinSync` 字符串为 0；
- `fmt / clippy / check / test` 全绿；持久化单测覆盖安装/卸载/幂等/相对路径拒绝。

## 2. P2（阶段 B）· 所有 BOF 资产外置

- 新增资产通道：`CommandAsset`（命令号在 `DemonCommand` 预留，新增子命令 `Put`/`Ack`/`Get`），
  或复用 `CommandMemFile` 约定；资产以 `sha256` 标识。
- master 资产库：`bofs/*/*.o`（clipboard/fs/harvest/inject/input/proc/screenshot）作为资源；
  发送 `CommandFs/Proc/Inject/Screenshot/Harvest/Clipboard/Input` 前确保对应资产已写入 agent 缓存。
- agent：新增 `AssetStore`（内存 + 可选磁盘 LRU，按 hash 索引）；`dispatch/*.rs` 的 `include_bytes!` 常量改为
  `asset_store.get(hash)`，缺失直接报错（不回退，延续 BOF 优先原则）。
- 删除：`build.rs` 的 `.o` 掩码循环、`agent/specter/bofs` 内嵌构建路径；`bof_blob.rs` 如无其他用途一并清理。
- 改动面：`common`（枚举/编码）、`core`/`app`/`master`（发送前下发资产）、`agent/specter/src/dispatch/*`、
  `automatic-test` 配置与断言。

### 验收

- agent release 中无原始 `.o` 指纹与其独有字符串；
- 无资产时对应命令确定性报错；资产下发后 BOF 命令与现状一致（E2E 场景通过）。

## 3. P3（阶段 C）· 插件宿主（native plugin）

- `agent/specter/src/plugin/`：manifest（name/version/arch/sha256/entry/commands）、
  版本化 `HostApi` C 表（alloc/free、emit/chunk、register_command、log、sleep、memfile）、
  入口 `specter_plugin_init / specter_plugin_handle / specter_plugin_shutdown`。
- 加载链：master 经资产通道（P2）下发 DLL → agent 校验 sha256 → `NtCreateSection`/`NtMapViewOfSection`
  （或反射映射）→ 调用 init 注册命令；支持 unload。
- 试点插件：**token** 或 **kerberos**（多步状态、Win32 调用多）；屏幕流拆成后续「大插件」。

### 验收

- 插件 DLL 仅经 master 下发，agent 无内嵌插件资产；命令与现状等价；退出/卸载可回收；
- 插件 ABI 有版本号与至少 2 个兼容性单测；`fmt/clippy/check/test` 全绿。

## 4. P4（阶段 D）· 瘦身收尾

- 按优先级迁移：token、kerberos、network 枚举、持久化细节、KCP 实时 input/clipboard、屏幕流（最大模块，单独里程碑）。
- 迁移完成后删除 agent 内对应原生模块、依赖与开关；仅保留最小内核（传输/会话/调度/资产/加载器/基础 host info）。
- 重建并跑全量测试与 E2E（场景 30/31/37/38/39 等）。

### 验收

- release 体积、模块清单、依赖树均收缩；无功能回归；文档同步。

## 5. P5 · 行为层强化（挂起项）

| 项 | 说明 | 验收 |
|---|---|---|
| 全量调用栈伪造 | 将所有间接 syscall 的返回栈套用 Unwinder/SilentMoonwalk 式模板（现在仅 `OpenProcess`）；`.pdata`/`RtlAddFunctionTable` 辅助栈展开 | 目标 EDR 下敏感调用栈全程模块背书 |
| Shelter 类睡眠 | ROP 解密链、无 timer/APC/HWBP、睡眠期去执行权限、整区/整 PE 加密；或接 `hypnus` crate 过渡 | Moneta/pe-sieve 无明文；soak 稳定 |
| fresh ntdll / KnownDlls | 使用前取干净 ntdll 副本（或从 KnownDlls 映射）做 unhook | 钩子检测工具不报 user-mode hook |
| module-backed 执行 | BOF/插件代码页从私有内存改为合法模块背书（module stomping/overloading + `.pdata`） | 内存扫描不报无背书可执行页 |
| 注入后端 | 线程池/APC 回调 + 调用栈清理（若保留注入功能） | 目标 EDR 实测对比记录 |
| ETW-TI 感知 | 不追求 patch ETW-TI；改为 OPSEC profile + 行为降噪 | 真实 EDR 遥测矩阵 |

## 6. P6 · 静态残留与配置卫生

- 删除 no-op 的 `AmsiEtwMode` / `--amsi-etw` 与 `pe_stomp.rs` 死代码；
- 重编 com-stub（改名 INI、去掉 `specter_com_stub.pdb` 内部名）并同步 master 资产；
- 默认 UA / 默认回连地址改为必须配置（或中性值）；
- 清理过时文档（execute-assembly/dotnet/hwbp 描述）；
- 复查 `SPECTER_`/`agent\specter\src`/`specter_com_stub` 等残留为 0；
- 更新 `verify-bof-hardening.ps1` 覆盖新增约束（无内嵌 BOF、无 com-stub 原始字节、无原生实现符号等）。

## 7. 交付顺序与门禁

1. P1（持久化 spec，1–2 天）
2. P2（BOF 资产外置，2–3 天）
3. P6 快赢（死代码/配置/文档，半天）
4. P3（插件宿主 + 试点，3–5 天）
5. P4（迁移 + 瘦身，按模块滚动）
6. P5（行为层强化 + 真实 EDR 验证）

每一步：`cargo fmt --all -- --check` → `cargo clippy -p <crate> --lib` → `cargo check -p <crate> --all-targets` →
`cargo test -p <crate> --lib -- --test-threads=1`（Windows 必须单线程）→ 相关 E2E → 文档更新 → 独立提交。

## 8. 已确认未完成（清单）

- [ ] P1 持久化 spec 全链（agent/master/uninstall/默认值删除）
- [ ] P2 七个 BOF `.o` 资产外置 + 资产通道
- [ ] P3 插件宿主 ABI/loader + 试点插件
- [ ] P4 非 BOF 能力迁移与 agent 瘦身
- [ ] P5 全量栈伪造、Shelter 类睡眠、fresh ntdll、module-backed 执行、注入后端、ETW-TI 验证
- [ ] P6 no-op 配置/死代码/文档/默认 UA/回连地址/com-stub 重编
- [ ] 验证门扩展（`verify-bof-hardening.ps1`）与 E2E
- [ ] `git push origin main`（本机无 GitHub 凭据，待解决）
