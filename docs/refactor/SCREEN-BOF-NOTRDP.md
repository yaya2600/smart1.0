# 屏幕与输入的 BOF 化 · 对照 notRDP

- 立：2026-11-23
- 上游参考：<https://github.com/dagowda/notRDP>（本地取样 `%TEMP%\notrdp_src\` 三个文件：`screenshot.c` / `screeninput.c` / `notrdp_mgr.c`）
- 本仓库对应实现：`agent/specter/bofs/screenshot/screenshot.c`、`agent/specter/bofs/input/input.c`
- 装配点：`agent/specter/src/dispatch/{screenshot,input,clipboard}.rs`（`include_bytes!` 打进 agent，BOF 不可用时回落原生实现）

## 0. 一句话结论

**推流不进 BOF，一次性动作全进 BOF。** 屏幕推流是长驻管线（DXGI 采帧 → Media Foundation NV12 编码 → Reed-Solomon FEC → UDP 2601），它必须在 agent 主循环里活着；2510 单帧截图、2600 输入注入、2610 剪贴板是「来一条命令、做一件事、回一份结果」，已经全部在 BOF 里跑。

notRDP 里真正能抄的是两件事：**黑屏时逐窗 PrintWindow 合成**、**注入被挡时改投窗口消息**。这两件已经抄完落地。notRDP 的 GDI+ JPEG、base64、隐藏桌面、杀 explorer/浏览器一律不抄，理由见 §3。

## 1. 三档分工表

| 档 | 内容 | 在哪 | 为什么在这一档 |
|---|---|---|---|
| **已经在 BOF**（本轮之前） | 2510 截图取图 + BMP 头拼装；2600 输入批次展开成 `INPUT` 并 `SendInput`；2610 剪贴板读/写 | `bofs/screenshot/screenshot.c`、`bofs/input/input.c`、`bofs/clipboard/clipboard.c` | 全部是「跑一次拿一份结果」，GDI / user32 调用可以整支替换，换抓屏或注入策略不用重编 agent |
| **本轮进 BOF**（抄 notRDP） | ① 全黑帧兜底：16×16 抽样判黑 → 枚举可见顶层窗口 → 倒序 `PrintWindow(0x2)` + `BitBlt` 合成；② 注入兜底：`SendInput` 整批返回 0 时按坐标找窗口，改投 `WM_LBUTTON*` / `WM_MOUSEWHEEL` / `WM_KEY*` / `WM_CHAR` | `screenshot.c:70-83,180-274,363-365`；`input.c:100-147,149-248,258-278` | 都是平台 API 组合，纯同步、无状态，天然适合 COFF；不改线格式，core 一行不用动 |
| **绝不进 BOF** | 屏幕推流全链：DXGI Desktop Duplication / MF H.264 NV12 编码器 / FEC 分片 / UDP 2601 收发 / NACK / keepalive / `FrameSink` | `agent/specter/src/screen/*`、`common/src/screen/*`、`core/src/screen_udp.rs` | BOF 是一次执行、结束即卸载的对象；推流要长驻、要跨命令持有编码器与套接字状态。硬塞进 BOF 只会变成「每次执行重建 DXGI+编码器」，帧率归零 |
| **绝不进 BOF**（对照 notRDP 后确认） | GDI+ JPEG 编码、base64 文本回传、隐藏桌面 `CreateDesktopW` / `SwitchDesktop`、杀 explorer / Edge / Chrome | 无对应实现 | 见 §3 |

## 2. 抄了什么（逐条对齐）

### 2.1 黑屏合成（`screenshot.c`）

| notRDP | 本仓库 | 差异与原因 |
|---|---|---|
| `screenshot.c:143` `PW_RENDERFULLCONTENT 0x2` | `screenshot.c:70` `PW_RENDERFULLCONTENT_FLAG 0x2u` | 照抄常量。不带这个标志 `PrintWindow` 常返回空白 |
| `screenshot.c:145` `MAX_ENUM_WINDOWS 256` | `screenshot.c:78` `COMPOSITE_MAX_WINDOWS 256` | 照抄上限。BOF 没有堆管理器，静态数组最省事 |
| `screenshot.c:248` `PatBlt(BLACKNESS)` 打底 | `screenshot.c:220-274` `composite_visible_windows()` 首行 | 照抄。先清黑，没画上的窗口保持黑 |
| `screenshot.c:264` 逐窗 `PrintWindow` + `BitBlt` | `screenshot.c:220-274` 循环体 | 照抄倒序（EnumWindows 从上到下返回 Z 序，倒着画才是先底后顶） |
| `screenshot.c:185` `OpenDesktopW(隐藏桌面名)` 触发合成 | **不抄**，改成 `screenshot.c:180` `screen_is_black()` 抽样判黑 | notRDP 靠操作员传桌面名；我们没有桌面名参数，也不该为兜底去开隐藏桌面。改成「先 256 点抽样，全黑才合成」：正常桌面零行为变化 |
| — | `screenshot.c:363-365` 调用点：BitBlt 成功后、`GlobalAlloc(bmp_size)` 之前 | 合成写在内存 DC 上，后续 BMP 头拼装与分片逻辑一个字节不动 |

### 2.2 注入兜底（`input.c`）

| notRDP | 本仓库 | 差异与原因 |
|---|---|---|
| `screeninput.c:124-142` `find_target_window()`：`WindowFromPoint` → `ScreenToClient` → `ChildWindowFromPointEx(CWP_SKIPINVISIBLE\|DISABLED\|TRANSPARENT)` | `input.c:117-147` `window_at_point()` | 照抄并加层数上限 3。理由：浏览器/Electron 都是一层容器套渲染子窗，只投容器收不到点击；限 3 层防环形父子死循环 |
| `screeninput.c:197-199` 滚轮：`WM_MOUSEWHEEL`，wParam `MAKEWPARAM(0,(short)delta)`，lParam 用 **屏幕坐标** | `input.c:149-248` `post_message_replay()` 滚轮分支 | 照抄。滚轮 lParam 是屏幕坐标不是客户区，这一点错投了目标窗口会当成别处滚 |
| `screeninput.c:214-249` 键盘 lParam：bit16 scan / bit24 extended / keyup 再置 bit30+bit31 | `input.c:149-248` 键盘分支 | 照抄 lParam 拼法 |
| `screeninput.c` 键盘投给「鼠标坐标下窗口」 | 本仓库投给 `GetForegroundWindow()` | 有意差异：2600 批次里没有「操作员当时在哪个窗口」的信息，前台窗口是唯一合理近似；鼠标仍按坐标自己找窗口，不依赖前台 |
| — | `input.c:149-248` `WM_CHAR` 分支 | notRDP 只有 VK 路径；我们 2600 有标签 5「文本」事件，Unicode 必须投 `WM_CHAR` 才能绕开键盘布局 |
| — | `input.c:258-278` `flush_inputs()` 判定：`injected==0` 才兜底 | **比 notRDP 更严**：`0 < injected < count` 绝不全量兜底，否则已注入的前几条会重复执行 |

## 3. 明确不抄的清单与理由

| notRDP 的做法 | 为什么不抄 |
|---|---|
| **GDI+ JPEG 编码**（`screenshot.c:8-9,299-380`） | 要 `gdiplus.dll`。本仓库 BOF 加载器只解析 `ntdll/kernel32/gdi32/user32` 四支（`agent/specter/src/coffeeldr.rs:530`），`gdiplus` 不在白名单，引用即 `missing_symbols` 整支加载失败。而且 2510 的线上格式是 BMP，core 侧 `image_format::sniff` 按字节嗅探、落 loot 后前端自己转，换 JPEG 会把格式契约改掉 |
| **base64 回传**（`screenshot.c:102-133,426`） | notRDP 走 `BeaconPrintf` 文本通道，必须 base64；我们走 `SlEmitChunk` 二进制分片，没有 33% 膨胀，也不需要 `VirtualAlloc` 拼大缓冲 |
| **隐藏桌面 `CreateDesktopW` / `OpenDesktopW` / `EnumDesktopWindows`**（`notrdp_mgr.c:16-20`） | 一是需要 `ADVAPI32`（`notrdp_mgr.c:32-34` 设 DACL）才能把桌面权限放开，同样不在白名单；二是「建一个隐藏桌面把程序跑进去」是操作手法，不是屏幕采集技术，跟本项目「单机单用户、操作员自己看自己」的模型冲突 |
| **`SwitchDesktop` 两次切桌面**（`notrdp_mgr.c:43,288-303`） | 会把操作员的真实桌面切走 4 秒；服务进程下还可能把输入桌面切到不可恢复的状态。我们只在锁屏/断连时**读**帧，不动桌面 |
| **杀 explorer / Edge / Chrome**（`notrdp_mgr.c:262-286`） | 破坏性不可逆。截图兜底不值得让操作员的桌面和浏览器全关一遍 |
| **`SetThreadDesktop` / `AttachThreadInput` / `SetFocus` 组合**（`screeninput.c:41-45,60-61`） | 需要线程级桌面绑定与跨线程焦点抢夺，副作用大（抢焦点会打断操作员正在做的事）。我们的兜底只在锁屏态触发，投消息失败就报错，不抢焦点 |

## 4. 线上格式没变（这是本轮最重要的约束）

### 4.1 2510 出参

小端，与原生 `handle_screenshot_callback`（`core/src/dispatch/screenshot.rs:25-90`）完全一致：

```
成功: [success=1 u32][len u32][BMP 全文件]
失败: [success=0 u32][reason_len u32][reason utf8][error_code u32]
```

- BMP 头 14 + 40 字节手写，24bpp，**高度为正**（自下而上）。notRDP 用负高度（自上而下），我们不改，否则 core 侧嗅探与前端解码都要跟着动。
- 分片：`SlEmitChunk(2510, seq, total, buf, len)`，每片 32 KiB（`screenshot.c:45`），4K 全屏 BMP 约 25 MB → 约 800 片；每片前查 `SlJobStopRequested()`。
- 正常桌面路径**字节级不变**：新增的只有 `screen_is_black()` 那 256 次内存读。

### 4.2 2600 入参（大端）

`input.c:1-20` 头注释即契约，必须与 `common/src/input/codec.rs:89-104` 逐值一致：

```
[seq u32][count u8][事件...]
1 绝对移动 [x u16][y u16]   2 鼠标键 [btn u8(1..5)][down u8]
3 滚轮 [delta i16]          4 键盘 [vk u16][down u8]
5 文本 [len u16][utf8]      6 相对移动 [dx i16][dy i16]
```

- 成功时**零输出**（62.5 批/秒全回执会刷满控制通道）。
- 失败才 `BeaconOutput` 一条中文错误。新增文案：`SendInput 与 PostMessage 都无法注入（桌面被锁或 UIPI 拦截）`（`input.c:250-256`）。
- 兜底**不追加任何尾部字节**，Rust 侧 `decode` 的严格校验不受影响。

## 5. 触发条件与代价

| 兜底 | 触发条件 | 代价 | 做不到什么 |
|---|---|---|---|
| 黑屏合成 | `BitBlt` 成功，但 16×16 抽样 256 点**全为 0** | 正常路径 256 次内存读（微秒级）；真黑屏时 N 个可见顶层窗口 × (`CreateCompatibleDC` + `CreateCompatibleBitmap` + `PrintWindow` + `BitBlt`)，锁屏典型 10–40 个窗 | 受保护进程（DRM 播放器、部分安全软件界面）`PrintWindow` 返回 0，那块保持黑；跨会话窗口拿不到 |
| PostMessage 兜底 | 一批（≤64 条）`SendInput` **全部**返回 0 | 一次 `GetCursorPos` + 逐事件 `WindowFromPoint` / `PostMessageW`；鼠标移动只更新内部光标坐标，不投 `WM_MOUSEMOVE` | 无法越过 UIPI 投给更高完整性进程；驱动不了 DirectInput / Raw Input 的游戏；锁屏时 `GetForegroundWindow()` 返回 NULL，键盘直接放弃并报错 |

**为什么不在部分成功时兜底**：`SendInput` 返回 `0 < n < count` 说明前 n 条已经真实注入，此时再整批 `PostMessage` 会把前 n 条重复执行一遍（比如多点一次鼠标）。宁可报错也不重复注入。

## 6. 加载器白名单（所有「能不能进 BOF」的最终判据）

`agent/specter/src/coffeeldr.rs:524-530`：BOF 导入只从 `ntdll.dll` / `kernel32.dll` / `gdi32.dll` / `user32.dll` 按名字解析。

- 本轮新增导入全部在这四支里：`PrintWindow` / `IsWindowVisible` / `GetWindowRect` / `EnumWindows` / `WindowFromPoint` / `ChildWindowFromPointEx` / `ScreenToClient` / `GetForegroundWindow` / `GetCursorPos` / `PostMessageW` / `PatBlt`。
- `dumpbin /symbols` 实核：`screenshot.o` 与 `input.o` 的 `__imp_` 符号无一支在这四支 DLL 之外。
- 结论：**任何需要 `gdiplus` / `advapi32` / `ole32` / `msvcrt` 的写法，先过白名单再说**；这也是 §3 里几条「看起来能用」的写法被否掉的直接原因。

## 7. 验证记录（2026-11-23 本轮实测）

- `pwsh -File agent\specter\bofs\build-bof.ps1` → 4 个 BOF 全绿：
  - `clipboard.o` 16,097 B
  - `input.o` 23,421 B（+5,195，PostMessage 兜底）
  - `rportfwd.o` 12,656 B
  - `screenshot.o` 14,411 B（+2,619，黑屏合成）
- `cargo test -p specter --lib -- --test-threads=1` → **757 passed / 0 failed / 4 ignored**（50.23 s）
- 导入表：`dumpbin /symbols` 核对通过（见 §6）
- 手测建议（未跑）：锁屏后 `agent exec screenshot`，期望拿到最后一次可见画面而不是全黑；锁屏后 `agent exec input --move ... --click`，期望报「都无法注入」而不是静默成功。

## 8. 已知限制

1. 黑屏合成只覆盖**可见顶层窗口**。最小化窗口、虚拟桌面里没激活的窗口不会出现在结果里。
2. `PrintWindow` 对硬件加速渲染的子窗（部分游戏、WPF 的 DirectX 层）常常只给一块黑。
3. PostMessage 兜底是「尽力而为」：不少现代应用（UWP、Electron 的高 DPI 缩放）对合成消息不响应，仍会表现为点击无效果。它解决的是「通道被挡」，不是「目标不认消息」。
4. 兜底全部只在 Windows / Specter 生效；Phantom（Linux）走各自原生实现。
