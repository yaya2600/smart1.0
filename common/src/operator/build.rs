//! Payload-build request, console message, and diagnostic structs for the operator protocol.

use serde::{Deserialize, Serialize};

/// Build payload request payload.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildPayloadRequestInfo {
    /// Requested agent type.
    #[serde(rename = "AgentType")]
    pub agent_type: String,
    /// Listener name.
    #[serde(rename = "Listener")]
    pub listener: String,
    /// Target architecture.
    #[serde(rename = "Arch")]
    pub arch: String,
    /// Output format.
    #[serde(rename = "Format")]
    pub format: String,
    /// Serialized build configuration document.
    #[serde(rename = "Config")]
    pub config: String,
}

/// Build payload console/log message payload.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildPayloadMessageInfo {
    /// Message severity.
    #[serde(rename = "MessageType")]
    pub message_type: String,
    /// Human-readable build message.
    #[serde(rename = "Message")]
    pub message: String,
}

/// A single structured diagnostic extracted from compiler (GCC or NASM) output.
///
/// Used to return machine-readable build errors to the operator client so they
/// can be displayed with file/line source context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompilerDiagnostic {
    /// Source file name as reported by the compiler.
    pub filename: String,
    /// 1-based line number.
    pub line: u32,
    /// 1-based column number, if reported by the compiler.
    pub column: Option<u32>,
    /// Severity label: `error`, `fatal error`, `warning`, or `note`.
    pub severity: String,
    /// Optional flag or code associated with the diagnostic (e.g. `-Wunused-variable`).
    pub error_code: Option<String>,
    /// Diagnostic message text.
    pub message: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn build_payload_request_rejects_wrong_type_for_required_field() {
        let value = json!({
            "AgentType": 42,
            "Listener": "http",
            "Arch": "x64",
            "Format": "Windows Exe",
            "Config": "{}"
        });

        let result = serde_json::from_value::<BuildPayloadRequestInfo>(value);
        assert!(result.is_err(), "BuildPayloadRequestInfo 必须拒绝非字符串 AgentType");
    }

    #[test]
    fn build_payload_request_renamed_fields_round_trip() {
        let info = BuildPayloadRequestInfo {
            agent_type: "Demon".to_owned(),
            listener: "http-listener".to_owned(),
            arch: "x64".to_owned(),
            format: "Windows Exe".to_owned(),
            config: r#"{"Sleep":5,"Jitter":10}"#.to_owned(),
        };
        let encoded = serde_json::to_value(&info).expect("序列化");
        assert_eq!(
            encoded,
            json!({
                "AgentType": "Demon",
                "Listener": "http-listener",
                "Arch": "x64",
                "Format": "Windows Exe",
                "Config": "{\"Sleep\":5,\"Jitter\":10}"
            })
        );
        let decoded: BuildPayloadRequestInfo = serde_json::from_value(encoded).expect("反序列化");
        assert_eq!(decoded, info);
    }

    #[test]
    fn build_payload_message_uses_legacy_field_names() {
        let info = BuildPayloadMessageInfo {
            message_type: "done".to_owned(),
            message: "job-1".to_owned(),
        };
        let encoded = serde_json::to_value(&info).expect("序列化");
        assert_eq!(encoded, json!({ "MessageType": "done", "Message": "job-1" }));
    }
}
