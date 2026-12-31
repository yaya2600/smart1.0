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
