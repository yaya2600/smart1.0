# app/assets（master 侧资产）

## com_stub.dll 是什么

COM 劫持用的极薄 in-proc 服务器。源在 `agent/specter/com-stub/`，产物拷到本目录，
由 master（`app/src/core/dispatch/agents.rs::agent_send_raw`）在安装 COM 劫持时追加到
`CommandPersist` payload 尾部下发给 agent；**agent 不再内嵌这个 DLL**。

为什么需要它：COM 劫持的注册表项 `InprocServer32` 只能指向 DLL，而 Specter 的编译产物是
exe（`[[bin]]`），导出表里没有 `DllGetClassObject`，系统加载时会直接拒绝。这个 DLL 不含
任何业务逻辑，只做两件事：

1. 被 Explorer 加载后，读同目录 `winstub.cfg` 的第一条命令行，把真正的载荷拉起来；
2. 把 `DllGetClassObject` 转发给 HKLM 下同一 CLSID 的系统原实现，让被劫持的组件功能不退化。

启动动作放在 `DllGetClassObject` 而不是 `DllMain`：`DllMain` 持有加载器锁，在里面
`CreateProcessW` 可能死锁。一个宿主进程只拉一次载荷（`Once`），避免出现重复会话。

## 重新生成

必须在 Windows 本机编（`cdylib` + Win32 FFI，交叉编译没有意义）：

```powershell
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo build --release -p specter-com-stub --target x86_64-pc-windows-msvc
Copy-Item target\x86_64-pc-windows-msvc\release\winstub.dll app\assets\com_stub.dll -Force
```

要点：

- **必须静态 CRT**（`+crt-static`）。否则目标机没装 VC++ 运行库就加载失败，劫持等于没装。
- `CreateProcessW` 在 windows-sys 0.59 里被 `#[cfg(feature = "Win32_Security")]` 门控，
  `com-stub/Cargo.toml` 的 features 里漏了它就会 `unresolved import`。
- 产物名是 `winstub.dll`（`[lib] name`），拷进来要改名成 `com_stub.dll`。
- 重建后文件大小会变（当前 226,304 字节），**不要在任何地方写死 hash**。

## 必须与 Specter 保持一致

`com-stub/src/lib.rs` 的 `HIJACKED_CLSID` 必须等于
`agent/specter/src/dispatch/persist.rs` 的 `COM_HIJACK_CLSID`
（当前 `{42aedc87-2188-41fd-b9a3-0c966feabec1}`）。转发时用这个 GUID 去 HKLM 找系统
原实现，两边不一致就会转发到空，被劫持的组件功能直接坏掉。

## 运行期布局

Specter 安装 COM 劫持时自己释放文件，操作员不需要手工拷贝：

- `%LOCALAPPDATA%\WinSync\winstub.dll`（agent 从 master 下发的字节写出）
- `%LOCALAPPDATA%\<data_dir>\winstub.cfg`（第一行是载荷 exe 的**绝对路径**，可带参数；
  `data_dir` 由 master 的持久化 spec 决定）
- 注册表 `HKCU\Software\Classes\CLSID\<CLSID>\InprocServer32`

换载荷路径只改 `winstub.cfg`，不用重编、不用重注册。

## 已知边界

- 只在 64 位 Explorer 生效。32 位进程要另在 `Wow6432Node` 注册一份，当前未覆盖。
- 只影响当前用户（HKCU），不需要管理员。
