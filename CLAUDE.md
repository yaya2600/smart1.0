# CLAUDE.md

本仓库的完整规范在 [AGENTS.md](./AGENTS.md)。本文件只保留 Claude 侧最容易踩的三件事。

## 单进程口径

`SmartLink.exe` = Tauri WebView + `smartlink-core` + `smartlink-edge`，同进程、同 Tokio runtime。
内部零 HTTP、零 WebSocket：Tauri command 直接调 `Arc<Core>`，前端只订阅 `app.emit`。
单机单用户：不要引入登录、operator、RBAC、团队审计、限流、Python 插件或独立 CLI。

## Large Task Policy

**单个会话不要搬超过 ~300 行的重构或拆文件。**

拆 5k–11k 行的文件需要 100–150 轮，而会话上限约 150 轮。上限撞在拆到一半，仓库会停在
不可编译的中间态，下一个会话只能先考古。规则：

1. 先量再动。Windows 上统一按非空行计：
   ```powershell
   (Get-Content <file> | Where-Object { $_ -match '\S' }).Count
   ```
   超过 300 行就拆任务，不要直接开编辑器。
2. 按逻辑模块拆成子任务，写清「搬哪些函数/结构体、为什么、拆完多少行」，落到 `docs/` 或
   commit message，不依赖外部 issue tracker。
3. 一个会话只搬一个模块。搬完必须能编译、测试通过，再进下一个。

## 验证与收尾

- 改完先跑：`cargo fmt` → `cargo clippy` → 裸 `cargo check` → `cargo test -p <crate> --lib -- --test-threads=1`。
- 禁止 `cargo check --workspace`：显式 workspace 绕过 `default-members`，会强制编译 Linux-only 的
  `phantom` 而失败。
- Windows 测试必须 `--test-threads=1`，并行会耗尽测试线程并报 os error 193 假失败。
- 注释中文、比例 ≥30%，禁止魔数，`pub` 字段与 enum 每个值都有注释。

## Landing the Plane

会话结束前必须完成：

1. 未完成的工作写进 `docs/` 或代码 TODO（不引入外部 issue 系统）。
2. 改了代码就跑上面的验证链；只改文档至少确认没有断链和过期命令。
3. `git status` 确认没有意外的构建产物或密钥文件。
4. `git add` → `git commit` → `git pull --rebase` → `git push`。
5. `git status` 必须显示与 origin 同步；push 失败就解决后重试，不能把工作留在本地。
6. 给下一会话留一段上下文：改了什么、卡在哪、下一步做什么。