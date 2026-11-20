---
name: smartlink-triage
description: 会话排障与状态巡检：先看全局状态，再决定是否动手，避免盲目执行命令
version: 1.0.0
applies_to: [all]
tools: [smartlink_api, agent_exec, result_read, listener_control]
risk: read
max_context_tokens: 700
---

# 会话排障手册

## 什么时候用

用户说“这个会话不对劲”“为什么没回显”“先看一下现在什么情况”，
或者你在执行任何有副作用的动作之前需要确认环境。只读巡检优先用这份手册。

## 固定顺序

1. `smartlink_api` 调 `status` 之类的只读命令，确认 SmartLink 服务本身活着。
2. `agent.list` 看会话：ID、主机名、用户名、最后心跳、休眠状态。
3. `listener.list` 看监听器是否处于 running；没起监听器时新会话不可能上线。
4. 审计日志按时间倒序看最近动作，确认上一步是谁做的、结果如何。
5. 需要目标侧事实时，才用 `agent.exec` 发只读命令（`whoami`、`hostname`、
   `ipconfig` / `ip addr`、`tasklist` / `ps aux`）。
6. 输出较长时用 `result.read` 翻页，不要反复重跑同一条命令。

## 判定要点

- 心跳停止但进程还在：先怀疑网络与监听器，不要急着重启 agent。
- 命令返回空但 exit code 为 0：可能是输出走了 stderr，或结果尚未回填，
  等一轮再读，不要立刻判定失败。
- 权限错误：AI 与本机用户同权，没有额外限制；先核对命令本身是否被目标系统拒绝。

## 不要做

- 不要在巡检阶段执行写操作、提权、持久化。
- 不要为了“确认一下”重复投递同一个二进制。
- 不要把猜测写成结论；没有证据时明确说“据推测”，并给出验证命令。