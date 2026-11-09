---
name: smartlink-file-ops
description: 文件上传下载与证据归档规范：路径核对、完整性校验、临时目录、不覆盖系统文件
version: 1.0.0
applies_to: [all]
tools: [file_transfer, workspace_read, workspace_write, agent_exec, result_read]
risk: confirm
max_context_tokens: 700
---

# 文件操作手册

## 上传

1. 先确认远端目录存在且可写；不存在时先建目录，再传文件。
2. 统一使用临时目录（Linux `/tmp`、Windows `%TEMP%`），不要直接写系统目录。
3. 传完立刻校验：大小一致，或对两端算哈希（`sha256sum` / `Get-FileHash`）。
4. 可执行文件落地后补执行权限（`chmod +x`），并确认没有被杀软删掉。

## 下载

1. 先确认源路径与文件大小，避免拉取超大文件把通道占满。
2. 下载到操作端工作区时使用清晰命名：`<agent>-<时间>-<原文件名>`。
3. 证据类文件下载后计算哈希并记录，后续报告引用哈希而不是路径。
4. 大文件分块传输时记录块序号与总块数，缺块要重传而不是拼接猜测。

## 工作区读写

- `workspace.read` 先看再改；`workspace.write` 整文件覆盖，`workspace.edit`
  做局部替换。改写前把原文件备份一份。
- 不要用工作区工具去读系统敏感文件；那是宿主机能力，受角色限制。

## 不要做

- 不要覆盖目标上的系统二进制、配置备份或正在被占用的文件。
- 不要把下载到的凭据写进日志或长期留存；用完即删并记录处置动作。
- 不要在未确认路径的情况下递归删除。