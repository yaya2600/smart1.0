//! 多供应商 AI 配置的解析与校验测试。
//!
//! 这里只验证 profile 层：供应商目录必须完整、ID 唯一、默认模型必须属于
//! 自己的模型列表。真正读取环境变量和发起请求由 teamserver 侧负责。

use super::super::*;

/// 生成一个仅包含必填块的最小 profile，尾部的 `Ai` 块由调用方拼接。
fn profile_with_ai(ai_block: &str) -> String {
    format!(
        r#"
        Teamserver {{
          Host = "127.0.0.1"
          Port = 40056
        }}

        Operators {{
          user "admin" {{
            Password = "password1234"
          }}
        }}

        Demon {{}}

        {ai_block}
        "#
    )
}

#[test]
fn parses_multi_provider_catalog() {
    let profile = Profile::parse(&profile_with_ai(
        r#"
        Ai {
          Required = false
          DefaultProvider = "deepseek"
          Providers = [
            {
              Id = "deepseek"
              Label = "DeepSeek"
              Kind = "openai"
              BaseUrl = "https://api.deepseek.com/v1"
              ApiKeyEnv = "RC_AI_KEY_DEEPSEEK"
              Models = ["deepseek-chat", "deepseek-reasoner"]
              DefaultModel = "deepseek-chat"
              MaxTokens = 4096
            },
            {
              Id = "claude"
              Label = "Claude"
              Kind = "anthropic"
              BaseUrl = "https://api.anthropic.com"
              ApiKeyEnv = "RC_AI_KEY_CLAUDE"
              Models = ["claude-sonnet-4-5"]
              DefaultModel = "claude-sonnet-4-5"
            }
          ]
          MaxToolRounds = 12
          RunTimeoutSec = 600
        }
        "#,
    ))
    .expect("多供应商 profile 应能解析");
    profile.validate().expect("多供应商 profile 应通过校验");

    let ai = profile.ai.expect("应存在 Ai 配置");
    assert_eq!(ai.default_provider, "deepseek");
    assert_eq!(ai.providers.len(), 2);

    let deepseek = &ai.providers[0];
    assert_eq!(deepseek.id, "deepseek");
    assert_eq!(deepseek.label, "DeepSeek");
    assert_eq!(deepseek.kind, "openai");
    assert_eq!(deepseek.api_key_env, "RC_AI_KEY_DEEPSEEK");
    assert_eq!(deepseek.models, vec!["deepseek-chat", "deepseek-reasoner"]);
    assert_eq!(deepseek.default_model, "deepseek-chat");
    assert_eq!(deepseek.max_tokens, 4096);

    let claude = &ai.providers[1];
    assert_eq!(claude.kind, "anthropic");
    // 未写 MaxTokens 时应回落到 8192，避免把 0 传给上游。
    assert_eq!(claude.max_tokens, 8192);
}

#[test]
fn rejects_duplicate_provider_ids_and_unknown_default_provider() {
    let profile = Profile::parse(&profile_with_ai(
        r#"
        Ai {
          DefaultProvider = "missing"
          Providers = [
            {
              Id = "same"
              Kind = "openai"
              BaseUrl = "https://example.invalid/v1"
              ApiKeyEnv = "RC_AI_KEY_A"
              Models = ["m1"]
              DefaultModel = "m1"
            },
            {
              Id = "same"
              Kind = "openai"
              BaseUrl = "https://example.invalid/v1"
              ApiKeyEnv = "RC_AI_KEY_B"
              Models = ["m2"]
              DefaultModel = "m2"
            }
          ]
        }
        "#,
    ))
    .expect("结构合法的 profile 应能解析");
    let error = profile.validate().expect_err("重复 ID 与未知默认供应商应被拒绝");
    let joined = error.errors.join("; ");
    assert!(joined.contains("duplicated"), "实际错误：{joined}");
    assert!(joined.contains("DefaultProvider"), "实际错误：{joined}");
}

#[test]
fn rejects_default_model_outside_provider_models() {
    let profile = Profile::parse(&profile_with_ai(
        r#"
        Ai {
          Providers = [
            {
              Id = "deepseek"
              Kind = "openai"
              BaseUrl = "https://api.deepseek.com/v1"
              ApiKeyEnv = "RC_AI_KEY_DEEPSEEK"
              Models = ["deepseek-chat"]
              DefaultModel = "not-in-list"
            }
          ]
        }
        "#,
    ))
    .expect("结构合法的 profile 应能解析");
    let error = profile.validate().expect_err("默认模型不在列表内应被拒绝");
    assert!(
        error.errors.iter().any(|message| message.contains("DefaultModel")),
        "实际错误：{:?}",
        error.errors
    );
}

#[test]
fn legacy_single_provider_still_validates() {
    let profile = Profile::parse(&profile_with_ai(
        r#"
        Ai {
          Required = false
          Provider = "openai"
          BaseUrl = "https://api.deepseek.com/v1"
          Model = "deepseek-chat"
          ApiKeyEnv = "RC_AI_API_KEY"
        }
        "#,
    ))
    .expect("旧版单供应商 profile 应能解析");
    profile.validate().expect("旧版单供应商 profile 应通过校验");
    let ai = profile.ai.expect("应存在 Ai 配置");
    assert!(ai.providers.is_empty());
    assert_eq!(ai.model, "deepseek-chat");
}

#[test]
fn shipped_ai_example_parses_and_validates() {
    // 示例文件就是用户复制进 profile 的片段，必须与解析器保持同步。
    let example = include_str!("../../../../profiles/ai.example.yaotl");
    let profile = Profile::parse(&profile_with_ai(example)).expect("示例 Ai 块应能解析");
    profile.validate().expect("示例 Ai 块应通过校验");
    let ai = profile.ai.expect("应存在 Ai 配置");
    assert_eq!(ai.providers.len(), 2);
    assert_eq!(ai.default_provider, "deepseek");
}
#[test]
fn remote_index_defaults_are_off_and_bounded() {
    // 目标主机文件列表属于敏感信息，缺省必须关闭；上限与 teamserver 的
    // REMOTE_MAX_ENTRIES 保持一致（20 万条）。
    let profile = Profile::parse(&profile_with_ai("Ai {}")).expect("空 Ai 块应能解析");
    let ai = profile.ai.expect("应存在 Ai 配置");
    assert!(!ai.remote_index_enabled, "缺省必须关闭远端文件索引");
    assert_eq!(ai.remote_index_max_entries, 200_000);
}

#[test]
fn parses_remote_index_overrides() {
    let profile = Profile::parse(&profile_with_ai(
        r#"
        Ai {
          RemoteIndexEnabled = true
          RemoteIndexMaxEntries = 1000
        }
        "#,
    ))
    .expect("显式开启远端索引的 profile 应能解析");
    let ai = profile.ai.expect("应存在 Ai 配置");
    assert!(ai.remote_index_enabled);
    assert_eq!(ai.remote_index_max_entries, 1000);
}
