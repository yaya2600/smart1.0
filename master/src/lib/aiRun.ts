//! AI 对话面板的公共出口（v2 单进程版）。
//!
//! 实现已按职责拆到 `./ai/`：
//! - `runNormalize.ts`：会话 ID、供应商、模型的纯解析；
//! - `runEvents.ts`：事件归并、状态文案、工具摘要等纯函数；
//! - `runApi.ts`：经 Tauri command 的数据读写。
//!
//! 本文件只做 re-export，老调用方（页面、弹窗、store）的 import 路径保持不变。
//! 数据通道不再有 REST / SSE：请求走 `commands.ts`，推送走 `ai:token` 与
//! `agent:event` 事件。
export * from "./ai/runNormalize.ts";
export * from "./ai/runEvents.ts";
export * from "./ai/runApi.ts";
