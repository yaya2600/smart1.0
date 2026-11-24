//! 对话页入口：整页壳 + 可嵌入主体。
//!
//! - `AiChat`：整页态，保留 `.panel` 外壳与常驻侧栏（原页面调用方不变）；
//! - 默认导出：右侧面板使用的嵌入态，去掉页级 header/footer。
//!
//! 两者共用 ChatBody，仓库能力（会话列表、草稿、模型、流式 token、工具卡片）
//! 完全一致，不存在两套状态。

import type { AttachedContextItem } from "../../../components/AiPanel/ContextChips.tsx";
import { ChatBody } from "./ChatBody.tsx";

/** 整页对话面板（保留原命名导出，兼容 pages/AiChat.tsx）。 */
export function AiChat() {
  return (
    <section className="panel" aria-label="AI 对话">
      <ChatBody showSidebar />
    </section>
  );
}

/** 右侧面板嵌入态；标题由面板 Dock 提供。 */
export default function AiChatEmbedded(props: { attachedContext?: AttachedContextItem[] }) {
  return <ChatBody embedded attachedContext={props.attachedContext} />;
}