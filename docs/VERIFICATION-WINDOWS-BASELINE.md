# Windows 基线验证记录 — 2026-10-19

## 结论

**SmartLink v0.3 基座在 Windows 全链路验证通过**：teamserver（Windows 原生）→ egui 操作员界面
→ 载荷生成（真实 mingw 交叉编译 Demon）→ 载荷回连 → agent 上线注册，全部打通。

## 测试基线

| 套件 | 结果 |
|---|---|
| `cargo test -p red-cell --lib`（全量） | 2813 通过 / 0 失败 |
| `cargo test -p red-cell-client --lib` | 90 通过 / 0 失败 |
| `cargo test -p red-cell-cli`（9 目标） | 714 通过 / 0 失败 |
| 端到端（人工） | teamserver + client + Demon 载荷上线 ✅ |

## 本阶段修复清单（全部有实证）

### A. Windows 移植（上游从未验证的路径）
1. payload_builder 测试的 `#!/bin/sh` 伪工具链 → 原生 rustc stub + sidecar（build.rs）
2. sidecar 多行 stderr 断行丢失 → 写入转义/读取还原
3. `canonicalize()` 的 `\\?\` verbatim 前缀传给 gcc → cc1 找不到 → 剥前缀
4. `find_in_path` 不补 `.exe` → Windows PATH 回退失效 → 自动补全
5. C replay harness 缺 gcc 时静默跳过（后续需修复 harness 编译）

### B. 新编译器语义（gcc 16 vs 上游老 gcc）
6. C23 默认：`SysInvoke()` 无原型 → 全部 syscall 报错 → `-std=gnu11`
7. GCC14 起"不兼容指针/隐式声明"升级为硬错误（Demon 的宽字符 `MemSet`）→ `-Wno-error=*` 四项
8. 工具链安装：WinLibs x64 + i686（镜像站并行下载，`D:\tools\winlibs`），profile 指向真实路径

### C. 客户端/服务端契约漂移（egui UI 无上游测试覆盖）
9. 载荷对话框 config_json 与 `pack_config` 格式不符（Injection 未嵌套、键名缺空格）
10. 监听器对话框缺 `HostRotation` → 创建即被拒
11. 监听器对话框缺 `hosts`（回连主机）→ 载荷无回连目标，静默不上线
12. 载荷对话框 Listener 默认选中项未写入请求字段 → 空 listener 名

### D. 运行时状态
13. 强杀 teamserver 残留 `running` 监听器状态 → 启动失败（SQLite 直改 status）
14. profile 无 `InitSecret` → 监听器每次 Start 随机生成 → 旧载荷握手解密失败 → 固定 InitSecret
15. profile 监听器缺 `LegacyMode` → Demon（legacy 头布局）解析错位 → `LegacyMode = true`

## 遗留（R1 处理，非阻塞）
- egui 界面 `WaitForSingleObjectEx` 睡眠技术服务端不识别（应映射 Foliage/Ekko/Zilean）
- UI 创建的监听器不写入 profile，teamserver 重启后需手动重启该监听器（profile 为唯一事实源的设计）
- teamserver 进程 PATH 需含 cargo（Specter 载荷构建）
- Defender 对 Demon 载荷的查杀（测试环境需排除项）

## 复现入口

```powershell
# 服务端（PATH 需含 cargo 与 mingw）
D:\claude\smart1.0\target\debug\red-cell.exe --profile D:\claude\smart1.0\profiles\havoc.yaotl
# 界面
D:\claude\smart1.0\target\debug\red-cell-client.exe
# 登录 5pider / password1234 → Listeners Start → Attack→Payload → Generate → Save → 运行
```
