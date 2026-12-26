//! 进程内事件载荷与旧线协议兼容编码所需的强类型定义。
//!
//! 运行期事件总线使用 [`crate::app_event::AppEvent`]；本模块只保留已被业务
//! 或事件序列化实际引用的强类型 `info` 结构与事件编码。

mod agents;
mod build;
mod codes;
mod listeners;

pub use agents::*;
pub use build::*;
pub use codes::*;
pub use listeners::*;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 无固定字段的事件载荷，保留协议字段原样透传。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlatInfo {
    /// 原样保留并透传到 `Info` 顶层的字段。
    #[serde(flatten)]
    pub fields: BTreeMap<String, Value>,
}

/// `{ "Name": ... }` 载荷，用于监听器删除等按名称标识对象的事件。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameInfo {
    /// 目标对象名称。
    #[serde(rename = "Name")]
    pub name: String,
}

/// 团队服务端日志事件载荷。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamserverLogInfo {
    /// 日志文本内容。
    #[serde(rename = "Text")]
    pub text: String,
}

/// 数据库健康状态变更载荷。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseStatusInfo {
    /// 描述本次健康状态变化的可读消息。
    #[serde(rename = "Message")]
    pub message: String,
    /// 触发降级状态的连续失败次数；恢复事件为 0。
    #[serde(rename = "ConsecutiveFailures")]
    pub consecutive_failures: u32,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn flat_info_preserves_named_fields_at_top_level() {
        let info = FlatInfo { fields: BTreeMap::from([("AgentID".to_owned(), json!("ABCD1234"))]) };
        let value = serde_json::to_value(&info).expect("序列化");
        assert_eq!(value, json!({ "AgentID": "ABCD1234" }));
        let decoded: FlatInfo = serde_json::from_value(value).expect("反序列化");
        assert_eq!(decoded, info);
    }

    #[test]
    fn database_status_info_uses_legacy_field_names() {
        let info = DatabaseStatusInfo { message: "failed".to_owned(), consecutive_failures: 3 };
        let value = serde_json::to_value(&info).expect("序列化");
        assert_eq!(value, json!({ "Message": "failed", "ConsecutiveFailures": 3 }));
    }
}
