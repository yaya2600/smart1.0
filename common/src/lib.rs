//! Shared types and protocol primitives for SmartLink.

pub mod agent_protocol;
#[cfg(feature = "operator")]
pub mod app_event;
pub mod callback_seq;
pub mod clipboard;
#[cfg(feature = "config")]
pub mod config;
#[cfg(feature = "corpus")]
pub mod corpus;
pub mod crypto;
pub mod demon;
#[cfg(feature = "domain")]
pub mod domain;
pub mod error;
pub mod input;
pub mod linux_distro;
pub mod net;
#[cfg(feature = "operator")]
pub mod operator;
#[cfg(feature = "payload-manifest")]
pub mod payload_manifest;
pub mod screen;
#[cfg(feature = "tls")]
pub mod tls;
pub mod tool_error;
pub mod transport;
pub mod wire;

// 领域模型只在服务端编译；agent 侧用 default-features = false 关掉这些模块，
// 避免把 HCL 配置解析、证书签发（aws-lc）等只在 teamserver 用到的代码链进载荷。
#[cfg(feature = "domain")]
pub use domain::{
    AgentEncryptionInfo, AgentRecord, HttpListenerConfig, HttpListenerProxyConfig,
    HttpListenerResponseConfig, ListenerConfig, ListenerProtocol, ListenerTlsConfig, OperatorInfo,
    parse_kill_date_to_epoch, validate_kill_date,
};
pub use error::CommonError;

#[cfg(all(test, feature = "domain"))]
mod tests {
    use super::*;

    // ── Happy-path: key re-exports compile and behave as expected ───

    #[test]
    fn listener_protocol_round_trips_from_crate_root() {
        let proto = ListenerProtocol::try_from_str("http").expect("unwrap");
        assert_eq!(proto, ListenerProtocol::Http);
    }

    #[test]
    fn parse_kill_date_epoch_from_crate_root() {
        let epoch = parse_kill_date_to_epoch("2030-01-01 00:00:00").expect("unwrap");
        assert!(epoch > 0, "kill-date epoch should be positive");
    }

    #[test]
    fn validate_kill_date_none_from_crate_root() {
        let result = validate_kill_date(None).expect("unwrap");
        assert!(result.is_none());
    }

    #[test]
    fn common_error_reexported_from_crate_root() {
        let err = CommonError::InvalidAgentId { value: "bad".into() };
        assert!(format!("{err}").contains("bad"));
    }

    // ── Regression: assert listener config types remain crate-root reachable ───

    #[test]
    fn http_listener_config_accessible() {
        fn _assert_type(_: &HttpListenerConfig) {}
    }

    #[test]
    fn listener_config_enum_accessible() {
        fn _assert_type(_: &ListenerConfig) {}
    }

    #[test]
    fn listener_tls_config_accessible() {
        fn _assert_type(_: &ListenerTlsConfig) {}
    }

    #[test]
    fn http_listener_proxy_config_accessible() {
        fn _assert_type(_: &HttpListenerProxyConfig) {}
    }

    #[test]
    fn http_listener_response_config_accessible() {
        fn _assert_type(_: &HttpListenerResponseConfig) {}
    }

    // ── Regression: agent and operator types reachable ───

    #[test]
    fn agent_record_accessible() {
        fn _assert_type(_: &AgentRecord) {}
    }

    #[test]
    fn agent_encryption_info_accessible() {
        fn _assert_type(_: &AgentEncryptionInfo) {}
    }

    #[test]
    fn operator_info_accessible() {
        fn _assert_type(_: &OperatorInfo) {}
    }

    // ── Edge case: compile-fail guard via static assertions ───

    /// This test ensures all re-exported items are usable as type parameters.
    /// If a future refactor removes or renames a re-export, this will fail to
    /// compile, catching the regression at the source.
    #[test]
    fn all_reexports_usable_as_type_params() {
        fn assert_sized<T: Sized>() {}
        assert_sized::<ListenerProtocol>();
        assert_sized::<ListenerConfig>();
        assert_sized::<ListenerTlsConfig>();
        assert_sized::<HttpListenerConfig>();
        assert_sized::<HttpListenerProxyConfig>();
        assert_sized::<HttpListenerResponseConfig>();
        assert_sized::<AgentRecord>();
        assert_sized::<AgentEncryptionInfo>();
        assert_sized::<OperatorInfo>();
        assert_sized::<CommonError>();
    }
}
