//! AI 对话仓库（v2 单进程版）。
//!
//! 实现已按职责拆到 `./ai/chatStore/`：状态、写入通道、事件桥、生命周期、
//! 会话动作、列表动作与持久化各自成文件。本文件只做 re-export，页面与弹窗
//! 的 import 路径保持不变。
//!
//! 数据通道不再有 REST / SSE：请求走 Tauri command，推送走 `ai:token` 与
//! `agent:event` 事件。
export * from "./ai/chatStore/index.ts";
