# 第三方许可证与出处说明

本文覆盖 Red-Cell / SmartLink 仓库中**来自外部**的代码、参考实现与构建依赖，
逐项说明用途、许可证、是否复制进本仓库、兼容性结论与出处链接。

| 项 | 值 |
|---|---|
| 仓库 | `https://github.com/michel/Red-Cell-C2` |
| 本仓库许可证 | **GPL-3.0-only**（`Cargo.toml` 第 30-34 行，`[workspace.package]` 段：`edition = "2024"`、`license = "GPL-3.0-only"`、`repository = ...`、`rust-version = "1.89"`） |
| 核对日期 | 2026-11-10 |

## 1. 结论表

| 对象 | 用途 | 许可证 | 是否复制代码进本仓库 | 结论 |
|---|---|---|---|---|
| Havoc C2 | 本仓库是 Havoc 的 Rust 重写；Demon agent 原样保留，Archon 由其 fork | GPL-3.0 | 是：`agent/demon/` 冻结副本、`agent/archon/` fork、`payloads/*.bin` 模板 | 兼容；版权与许可全文随仓库保留，明细见 `HAVOC_ATTRIBUTION.md` |
| ToShell（iQingshan/Toshell） | AI 操作员的审批分级、结果外置、上下文预算、golden 评测参考 | MIT | 否，只读参考；未 vendor 任何文件 | 兼容（MIT → GPL-3.0-only 单向兼容）；无附加义务 |
| Virga | 外部参考实现，当前方案不依赖 | MIT（据 `docs/AI-OPERATOR-PLAN.md:1899-1904`） | 否，暂不集成 | 兼容；当前零代码进入 |
| Rust crates（400+ 构建依赖） | 编译期依赖 | 各自（MIT / Apache-2.0 / BSD / ISC / MPL 等） | 否，由 Cargo 从 crates.io 拉取，不 vendor | 见 §6 |

## 2. 本仓库许可证

本仓库整体以 **GPL-3.0-only** 分发。`GPL-3.0-only` 与 `GPL-3.0-or-later` 的区别是前者不接受
“或任何更高版本”，本仓库选择 only，不接受自动升级到 GPL-4。

分发时必须满足（GPL-3.0 §4-§6）：

1. 随二进制或源码提供完整许可证文本；
2. 修改过的文件保留原版权声明，并标注修改事实；
3. 提供对应源码（本仓库本身即源码仓库）；
4. 不附加额外限制。

## 3. Havoc 派生文件

以下文件来自或派生自 Havoc，与上游同为 GPLv3，逐项登记在 `HAVOC_ATTRIBUTION.md`：

| 路径 | 上游来源 | 说明 |
|---|---|---|
| `agent/demon/` | `Havoc/payloads/Demon/` | Demon agent C/ASM 源码，**冻结副本，不修改** |
| `agent/demon/payloads/Shellcode.x64.bin` | `Havoc/payloads/Shellcode.x64.bin` | 预编译 x64 shellcode loader 模板 |
| `agent/demon/payloads/Shellcode.x86.bin` | `Havoc/payloads/Shellcode.x86.bin` | 预编译 x86 shellcode loader 模板 |
| `agent/demon/payloads/DllLdr.x64.bin` | `Havoc/payloads/DllLdr.x64.bin` | Raw Shellcode 格式的 x64 DLL loader |
| `agent/archon/` | `Havoc/payloads/Demon/` 的 fork | Archon agent，起始与 Demon 一致，后续按 ARC-01..09 增强 |

`agent/demon/` 的冻结政策写在本仓库根 `AGENTS.md` 的 Agent Variants 表里：任何修改都必须先停下来问用户，
不允许顺手改动。更新 Demon 的唯一方式是整体替换为上游客本。

## 4. 参考点清单（仅阅读，未复制）

`docs/AI-OPERATOR-PLAN.md` 与 `docs/AI-KNOWLEDGE-PLAN.md` 引用的 ToShell 文件路径如下。
这些路径属于 ToShell 仓库，**本仓库内不存在同名文件**；列出它们只用于标注设计来源，便于复核。

| ToShell 路径 | 本仓库引用处 | 参考内容 |
|---|---|---|
| `internal/server/mcp/registry_tools.go:11-13` | `docs/AI-OPERATOR-PLAN.md:83`、`:1891` | 工具风险分级（审批档位） |
| `internal/server/ai/copilot.go:1031` | `docs/AI-OPERATOR-PLAN.md:83`、`:1892` | 大结果外置为句柄 |
| `internal/server/ai/copilot.go:2227-2243` | `docs/AI-OPERATOR-PLAN.md:1892` | 结果分页读取 |
| `internal/server/ai/copilot.go:2328-2330` | `docs/AI-OPERATOR-PLAN.md:1892` | 结果句柄解析 |
| `configs/server.yaml.example:179-199` | `docs/AI-OPERATOR-PLAN.md:83`、`:1894` | 上下文预算配置样例 |
| `internal/server/ai/context.go:82-111` | `docs/AI-OPERATOR-PLAN.md:534`、`:1894` | token 估算与 1.3 系数 |
| `internal/server/ai/context.go:162-214` | `docs/AI-OPERATOR-PLAN.md:534` | usage 回填校准 |
| `internal/server/ai/context.go:229-266` | `docs/AI-OPERATOR-PLAN.md:534` | 单次 run 的 token 统计 |
| `internal/server/ai/context.go:313` | `docs/AI-OPERATOR-PLAN.md:534` | 可用上下文计算 |
| `internal/server/ai/eval_golden_test.go` | `docs/AI-OPERATOR-PLAN.md:83`、`:1895` | golden 评测集结构 |

对应实现全部是 Rust 重写，不是逐行翻译。对照关系写在 `docs/AI-OPERATOR-PLAN.md` 各章节与
`docs/AI-KNOWLEDGE-PLAN.md` 的模块表里。

## 5. 未复制声明

- 本仓库不含 ToShell 的任何源码、配置或测试文件。
- 本仓库不含 Virga 的任何源码。
- `docs/` 中出现的外部仓库路径只作出处标注，不代表本仓库存在该文件。
- 仓库内没有 `vendor/` 目录；构建依赖全部由 Cargo 按 `Cargo.lock` 从 crates.io 获取。
- `agent/demon/` 是唯一一处“整目录来自上游”的代码，性质与许可证已在 §3 登记。

## 6. 构建依赖与许可证

- 依赖版本锁定在 `Cargo.lock`，不手工编辑。
- 查看依赖树：`cargo tree`。
- 查看许可证元数据：`cargo metadata --format-version 1`，读每个包的 `license` / `license_file` 字段。
  该命令只读取本地 `Cargo.toml` / `Cargo.lock`，不联网。
- **没有内置 MCP SDK**：`/mcp` 端点（`teamserver/src/mcp/mod.rs:37-59`）与 `mcp-stdio` 桥都是自实现，
  只依赖已有的 HTTP / JSON 基础库，未引入第三方 MCP 框架。这条决定了供应链面很小。
- `pyo3`（Python 插件宿主）为 MIT / Apache-2.0 双许可；它链接的 Python 解释器为 PSF-2.0。
  构建版本由 `.cargo/config.toml` 的 `PYO3_PYTHON` 指定。
- 本项目**不使用 GitHub Actions 或任何托管 CI**；构建、测试、lint 全部在本地 VM 执行。
  这条同时是供应链安全策略：没有 CI 令牌、没有第三方构建脚本执行权。

## 7. MIT → GPL-3.0-only 兼容说明

MIT 是宽松许可证，允许被并入更严格的许可证项目，并整体按 GPL-3.0-only 分发。
这是**单向兼容**：GPL 代码不能反向并入 MIT 项目。

若将来复制 MIT 代码进本仓库，必须在同一个 PR 内完成三件事：

1. 保留原始版权声明与 MIT 许可全文（放在该文件头部，或放 `docs/third-party/<项目名>-LICENSE`）；
2. 在本文 §1 结论表新增一行，并在 §8 补链接；
3. 记录来源版本（tag 或 commit hash），确保可追溯。

只参考设计、自己用 Rust 重写，不产生代码复制，也就不触发上述义务。当前 ToShell 与 Virga
都属于这一类。

## 8. 出处链接

| 项目 | 链接 | 许可证 |
|---|---|---|
| Havoc C2 | https://github.com/HavocFramework/Havoc | GPL-3.0 |
| ToShell | https://github.com/iQingshan/Toshell | MIT |
| Virga | 未记录公开仓库地址；仅 `docs/AI-OPERATOR-PLAN.md:1899-1904` 给出名称、许可证与集成结论 | MIT |
| GNU GPL-3.0 全文 | https://www.gnu.org/licenses/gpl-3.0.html | GPL-3.0 |

## 9. 维护约定

- 新增任何第三方代码（复制、vendor、子模块）时，同一 PR 内更新本文 §1 与 §8。
- 只增加构建依赖时，不需要改本文；`Cargo.lock` 是版本事实来源。
- 升级 Demon / Archon 上游副本时，同步更新 `HAVOC_ATTRIBUTION.md` 与本文 §3。
- 本文不列具体 crate 名称：依赖规模在 400 个以上，逐条抄写会立刻过期；以 `Cargo.lock` 与
  `cargo metadata` 为准。