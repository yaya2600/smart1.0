//! Listener-related payload structs for the operator protocol.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Listener create or edit payload.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenerInfo {
    #[serde(rename = "Name", default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "Protocol", default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(rename = "Status", default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(rename = "Hosts", default, skip_serializing_if = "Option::is_none")]
    pub hosts: Option<String>,
    #[serde(rename = "HostBind", default, skip_serializing_if = "Option::is_none")]
    pub host_bind: Option<String>,
    #[serde(rename = "HostRotation", default, skip_serializing_if = "Option::is_none")]
    pub host_rotation: Option<String>,
    #[serde(rename = "PortBind", default, skip_serializing_if = "Option::is_none")]
    pub port_bind: Option<String>,
    #[serde(rename = "PortConn", default, skip_serializing_if = "Option::is_none")]
    pub port_conn: Option<String>,
    #[serde(rename = "Headers", default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<String>,
    #[serde(rename = "Uris", default, skip_serializing_if = "Option::is_none")]
    pub uris: Option<String>,
    #[serde(rename = "UserAgent", default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(rename = "Proxy Enabled", default, skip_serializing_if = "Option::is_none")]
    pub proxy_enabled: Option<String>,
    #[serde(rename = "Proxy Type", default, skip_serializing_if = "Option::is_none")]
    pub proxy_type: Option<String>,
    #[serde(rename = "Proxy Host", default, skip_serializing_if = "Option::is_none")]
    pub proxy_host: Option<String>,
    #[serde(rename = "Proxy Port", default, skip_serializing_if = "Option::is_none")]
    pub proxy_port: Option<String>,
    #[serde(rename = "Proxy Username", default, skip_serializing_if = "Option::is_none")]
    pub proxy_username: Option<String>,
    #[serde(rename = "Proxy Password", default, skip_serializing_if = "Option::is_none")]
    pub proxy_password: Option<String>,
    #[serde(rename = "Secure", default, skip_serializing_if = "Option::is_none")]
    pub secure: Option<String>,
    #[serde(rename = "Response Headers", default, skip_serializing_if = "Option::is_none")]
    pub response_headers: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// Listener mark payload.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenerMarkInfo {
    /// Listener name.
    #[serde(rename = "Name")]
    pub name: String,
    /// Desired mark.
    #[serde(rename = "Mark")]
    pub mark: String,
}

/// Listener error payload.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenerErrorInfo {
    /// Listener creation or start error.
    #[serde(rename = "Error")]
    pub error: String,
    /// Listener name.
    #[serde(rename = "Name")]
    pub name: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// `ListenerInfo` 的扩展字段通过 `#[serde(flatten)]` 与命名字段并列落在顶层。
    #[test]
    fn listener_info_extra_fields_round_trip() {
        let info = ListenerInfo {
            name: Some("smb-pivot".to_owned()),
            protocol: Some("Smb".to_owned()),
            extra: BTreeMap::from([
                ("CustomField".to_owned(), json!("custom_value")),
                ("PipeName".to_owned(), json!("\\\\.\\pipe\\demon")),
            ]),
            ..ListenerInfo::default()
        };

        let value = serde_json::to_value(&info).expect("序列化");
        assert_eq!(value["CustomField"], json!("custom_value"));
        assert_eq!(value["PipeName"], json!("\\\\.\\pipe\\demon"));
        assert_eq!(value["Name"], json!("smb-pivot"));
        assert_eq!(value["Protocol"], json!("Smb"));
        assert!(value.get("Status").is_none(), "None 字段必须省略");

        let decoded: ListenerInfo = serde_json::from_value(value).expect("反序列化");
        assert_eq!(decoded.name, Some("smb-pivot".to_owned()));
        assert_eq!(decoded.protocol, Some("Smb".to_owned()));
        assert_eq!(decoded.extra.get("CustomField"), Some(&json!("custom_value")));
        assert!(!decoded.extra.contains_key("Name"));
        assert!(!decoded.extra.contains_key("Protocol"));
    }
}
