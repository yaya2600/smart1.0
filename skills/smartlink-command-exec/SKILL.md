---
name: smartlink-command-exec
description: 在远端会话上执行命令与脚本的规范：单目的、非交互、可回读、可超时
version: 1.0.0
applies_to: [all]
tools: [agent_exec, result_read, workspace_write, file_transfer]
risk: confirm
max_context_tokens: 800
---

# 命令执行手册

## 执行前

1. 说清楚这条命令要证明什么、预期输出是什么。
2. 一条命令只做一件事；需要多步时拆成多次调用，便于失败定位。
3. 确认目标平台：Windows 用 `cmd /c` 或 PowerShell，Linux 用 `sh -c`。
4. 预估耗时；超过十几秒的命令要显式设置超时，不要占着会话。

## 写法规范

- 一律非交互：`apt-get -y`、`DEBIAN_FRONTEND=noninteractive`、
  `powershell -NonInteractive -NoProfile`。
- 不要在前台起长驻进程；需要后台时用系统服务或 `start /b`、`nohup`，
  并把日志重定向到文件。
- 路径带空格时正确加引号；不要依赖当前工作目录。
- 需要脚本时先用 `workspace.write` 在操作端落盘，再 `file.transfer` 上传，
  避免在命令行里拼超长单行。
- 中文与特殊字符优先走脚本文件，不要在 shell 里裸传。

## 执行后

1. 先看 exit code，再看输出；两者冲突时以输出证据为准并说明。
2. 输出被截断时用 `result.read` 续读，不要重跑。
3. 把关键回显原样摘录进结论，不要改写命令输出。
4. 失败时记录错误原文，再决定换命令而不是换目标。

## 风险边界

- 删除、改配置、停服务、凭据操作属于高危动作：按系统规则逐次确认。
- 不要在没有明确任务时“顺手”清理痕迹或改系统设置。