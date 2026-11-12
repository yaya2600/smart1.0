use red_cell_common::operator::{FlatInfo, Message};

use crate::websocket::command_enc::flat_info_string;
use crate::websocket::events::chat_message_event;
use crate::EventBus;

/// 操作员聊天消息处理：广播到事件总线，供所有在线操作员界面显示。
///
/// 审计与 webhook 投递已随审计层移除（D29），此处理器只负责广播。
pub(super) async fn handle_chat_message(
    events: &EventBus,
    session: &crate::websocket::LocalOperator,
    message: Message<FlatInfo>,
) {
    let text = flat_info_string(&message.info, &["Message", "Text"]).unwrap_or_default();
    if !text.trim().is_empty() {
        let trimmed = text.trim();
        events.broadcast(chat_message_event(&session.username, trimmed));
    }
}
