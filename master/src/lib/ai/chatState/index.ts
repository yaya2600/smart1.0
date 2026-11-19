//! AI 对话持久化层的统一出口；原 `aiChatState.ts` 只做 re-export。
//!
//! 拆分后调用方仍从 `aiChatState` 导入，内部实现可以独立演进。
//! 常量、类型、标题、解析、序列化五块互不依赖 Tauri。

export * from "./constants.ts";
export * from "./types.ts";
export * from "./title.ts";
export * from "./parse.ts";
export * from "./serialize.ts";
