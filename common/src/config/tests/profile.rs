//! 配置结构的解析（测试夹具）与 `Profile::validate` 行为测试。

use super::super::profile::is_valid_fqdn;
use super::super::*;

use super::{HAVOC_DATA_PROFILE, HAVOC_PROFILE, HTTP_PROFILE};

#[test]
fn parses_base_havoc_profile() {
    let profile = Profile::parse(HAVOC_PROFILE).expect("sample profile should parse");

    assert_eq!(profile.teamserver.host, "0.0.0.0");
    assert_eq!(profile.teamserver.port, 40056);
    assert_eq!(
        profile.teamserver.build.as_ref().and_then(|build| build.nasm.as_deref()),
        Some("/usr/bin/nasm")
    );
    assert_eq!(profile.demon.sleep, Some(2));
    assert_eq!(profile.demon.jitter, Some(15));
    assert!(!profile.demon.trust_x_forwarded_for);
    assert_eq!(profile.demon.trusted_proxy_peers, vec!["127.0.0.1/32"]);
    assert_eq!(
        profile.demon.injection.as_ref().and_then(|injection| injection.spawn64.as_deref()),
        Some("C:\\Windows\\System32\\notepad.exe")
    );
    assert!(profile.listeners.http.is_empty());
}

#[test]
fn ignores_legacy_operators_block() {
    // 单用户模式已删除 Operators 配置；旧 profile 里残留的块必须被 serde 静默忽略，
    // 不能因为历史夹具仍在写 Operators 就让启动失败。
    let profile = Profile::parse(HAVOC_PROFILE).expect("legacy Operators block must parse");
    assert_eq!(profile.teamserver.port, 40056);
    assert!(profile.validate().is_ok());
}

#[test]
fn parses_from_reader() {
    let profile = Profile::from_reader(HAVOC_DATA_PROFILE.as_bytes())
        .expect("embedded data profile should parse");

    assert_eq!(profile.teamserver.port, 40056);
    assert_eq!(profile.demon.sleep, Some(2));
    assert!(profile.teamserver.build.is_none());
}

#[test]
fn validates_sample_profile() {
    let profile = Profile::parse(HAVOC_PROFILE).expect("sample profile should parse");

    assert!(profile.validate().is_ok());
}

#[test]
fn rejects_invalid_profile_configuration() {
    let profile = Profile::parse(
        r#"
            Teamserver {
              Host = ""
              Port = 0
            }

            Operators {}

            Listeners {
              Http {
                Name = ""
                Hosts = []
                HostBind = ""
                HostRotation = ""
                PortBind = 0
              }
            }

            Demon {}
            "#,
    )
    .expect("invalid profile should still parse");

    let error = profile.validate().expect_err("validation should fail");

    assert!(error.errors.iter().any(|entry| entry.contains("Teamserver.Host")));
    assert!(error.errors.iter().any(|entry| entry.contains("Teamserver.Port")));
    assert!(error.errors.iter().any(|entry| entry.contains("PortBind")));
}

#[test]
fn default_profile_passes_validation() {
    let profile = Profile::default();
    assert!(profile.validate().is_ok(), "内置默认配置必须能通过校验");
    assert_eq!(profile.teamserver.host, "0.0.0.0");
    assert_eq!(profile.demon.sleep, Some(2));
    assert!(profile.demon.heap_enc);
}

#[test]
fn profile_validation_error_display_join_format() {
    let err = ProfileValidationError {
        errors: vec!["error one".to_owned(), "error two".to_owned(), "error three".to_owned()],
    };
    let msg = err.to_string();
    assert!(msg.starts_with("profile validation failed:"), "unexpected Display prefix: {msg}");
    assert!(
        msg.contains("error one; error two; error three"),
        "errors must be joined with \"; \"; got: {msg}"
    );
}

#[test]
fn profile_validation_error_display_single_error_format() {
    let err = ProfileValidationError { errors: vec!["single error".to_owned()] };

    assert_eq!(err.to_string(), "profile validation failed: single error");
}

#[test]
fn profile_validation_error_display_two_error_separator_format() {
    let err = ProfileValidationError {
        errors: vec!["first error".to_owned(), "second error".to_owned()],
    };

    assert_eq!(err.to_string(), "profile validation failed: first error; second error");
}

#[test]
fn profile_validation_error_display_empty_error_format() {
    let err = ProfileValidationError { errors: Vec::new() };

    assert_eq!(err.to_string(), "profile validation failed: ");
}

#[test]
fn is_valid_fqdn_accepts_valid_domains() {
    assert!(is_valid_fqdn("example.com"));
    assert!(is_valid_fqdn("c2.example.com"));
    assert!(is_valid_fqdn("sub.domain.example.com"));
    assert!(is_valid_fqdn("example.com."));
    assert!(is_valid_fqdn("my-domain.example.com"));
}

#[test]
fn is_valid_fqdn_rejects_invalid_domains() {
    assert!(!is_valid_fqdn(""));
    assert!(!is_valid_fqdn("localhost"));
    assert!(!is_valid_fqdn(".example.com"));
    assert!(!is_valid_fqdn("example..com"));
    assert!(!is_valid_fqdn("-example.com"));
    assert!(!is_valid_fqdn("example-.com"));
    assert!(!is_valid_fqdn("exam ple.com"));
    assert!(!is_valid_fqdn("example.com/path"));
}
