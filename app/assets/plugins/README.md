# app/assets/plugins

本目录存放 master 通过 `CommandAsset` 下发给 Specter 的原生插件 DLL。
插件 ABI 定义在 `agent/specter/plugin-api/`，宿主在
`agent/specter/src/plugin.rs`。

## kerberos.dll

- 源码：`agent/specter/plugins/kerberos-plugin/`
- 导出：`specter_plugin_init` / `specter_plugin_handle` /
  `specter_plugin_manifest` / `specter_plugin_shutdown`
- 目标：x86-64 Windows，静态 CRT，避免目标机缺运行库
- **不要在任何地方写死 hash**：master 在发送时按实际字节计算 SHA-256，
  由 `CommandAsset` 一起下发并被 agent 校验。

重建（GNU 工具链示例；MSVC 同理）：

```powershell
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo build -p specter-kerberos-plugin --release --target x86_64-pc-windows-gnu
Copy-Item target\x86_64-pc-windows-gnu\release\specter_kerberos_plugin.dll `
  app\assets\plugins\kerberos.dll -Force
```

重建后重新构建 `smartlink-app`，新的 DLL 会被 `asset_library.rs` 通过
`include_bytes!` 嵌进 master。

## 运行流程

1. master 在给 Specter 发 `CommandKerberos` 前，先经 `CommandAsset` 下发
   `kerberos` 槽位的 DLL。
2. agent 校验姓名、SHA-256、manifest ABI/架构和 `register_command` 结果。
3. 首次 `CommandKerberos` 懒加载插件；退出命令触发 `shutdown` + `FreeLibrary`。
4. 当前 pilot 使用系统加载器 + 临时文件（加载后尽量立即删除），
   纯反射映射留待后续硬化。

## token.dll

- 源码：`agent/specter/plugins/token-plugin/`（token 模块与 dispatch 逻辑随插件走，
  token vault 状态保存在插件进程内）
- 导出/ABI 同上；宿主按 `token` 槽位懒加载
- 重建（GNU 工具链示例）：

```powershell
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo build -p specter-token-plugin --release --target x86_64-pc-windows-gnu
Copy-Item target\x86_64-pc-windows-gnu\release\specter_token_plugin.dll `
  app\assets\plugins\token.dll -Force
```

生产 Windows 的 `CommandToken` 会先由 master 下发 `token` 资产，再进入插件；
agent 中只保留 `TokenVault`/类型给单测与非 Windows 构建的旧路径。

## net.dll

- 源码：`agent/specter/plugins/net-plugin/`（信息收集插件，内部资产名 `recon`）
- 生产 Windows 的 `CommandNet` 由 master 预下发 `recon` 资产并路由到插件
- 线协议：保留 1–9 网络枚举子命令；10=安全产品、11=代理/过滤、12=系统信息、13=已安装软件，
  均为只读收集，输出 `confirmed` / `suspected` / `not_detected` 与来源
- 重建：

```powershell
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo build -p specter-net-plugin --release --target x86_64-pc-windows-gnu
Copy-Item target\x86_64-pc-windows-gnu\release\specter_net_plugin.dll `
  app\assets\plugins\net.dll -Force
```

插件侧 WTS 用户名测试因短用户名/UPN 差异标记为 ignored；agent 宿主侧原有环境测试
仍按原样保留。

## clip-rt.dll

- 源码：`agent/specter/plugins/clipboard-plugin/`（KCP 2610 实时剪贴板插件）
- 导出：`specter_plugin_init` / `specter_plugin_handle` /
  `specter_plugin_manifest` / `specter_plugin_shutdown`，以及可选的
  `specter_plugin_realtime`（实时通道回调，ABI 版本仍为 1）
- 触发：master 在屏幕流启动命令（2590 `CommandScreenStream`）入队前经
  `CommandAsset` 预下发 `clip-rt`；agent 收到 KCP 2610 下行时懒加载插件并调用实时入口
- agent 内已删除原生实时剪贴板实现；插件缺失时该实时请求被丢弃（HTTP
  `CommandClipboard` 仍走 BOF `clipboard.o`，不受影响）
- 重建（GNU 工具链示例，必须静态 CRT）：

```powershell
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo build -p specter-clipboard-plugin --release --target x86_64-pc-windows-gnu
Copy-Item target\x86_64-pc-windows-gnu\release\specter_clipboard_plugin.dll `
  app\assets\plugins\clip-rt.dll -Force
```

## input-rt.dll

- 源码：`agent/specter/plugins/input-plugin/`（KCP 2600 实时键鼠输入插件）
- 导出：同上，`specter_plugin_realtime` 只受理通道 2600
- 输入包络：宿主在 2600 批次前加 17 字节
  `[has_rect u8][left/top/right/bottom i32 LE]`（当前采集显示器矩形），插件据此把画布
  归一化坐标换算到虚拟桌面后调用 `SendInput`
- 触发：与 `clip-rt` 一样由 master 在 2590 `CommandScreenStream` 前经 `CommandAsset`
  预下发；agent 收到 KCP 2600 下行时懒加载插件
- 与 `clip-rt` 的差异：依赖 `windows` crate（静态 CRT），DLL 约 236 KB；agent 内已删除
  Windows 原生 `SendInput` 实现
- 重建：

```powershell
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo build -p specter-input-plugin --release --target x86_64-pc-windows-gnu
Copy-Item target\x86_64-pc-windows-gnu\release\specter_input_plugin.dll `
  app\assets\plugins\input-rt.dll -Force
```

## persist.dll

- 源码：`agent/specter/plugins/persist-plugin/`（持久化安装/移除 + 卸载命令）
- 命令：`CommandPersist`（3000）与 `CommandUninstall`（3010）
- 结果协议（插件 → agent 宿主）：`[kind u8][UTF-8 text]`，`0`=成功文本（宿主包成
  `CommandOutput`）、`1`=错误文本（`BeaconOutput`）、`2`=成功且回包后退出
  （`RespondThenExit`）。这是插件内部约定，不改动 ABI 版本。
- 触发：master 在发送 3000/3010 前经 `CommandAsset` 预下发 `persist`；agent 生产 Windows
  构建不再编译原生 persist/uninstall 实现（单元测试与非 Windows 仍用树内实现）
- 重建：

```powershell
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo build -p specter-persist-plugin --release --target x86_64-pc-windows-gnu
Copy-Item target\x86_64-pc-windows-gnu\release\specter_persist_plugin.dll `
  app\assets\plugins\persist.dll -Force
```
