//! 内置配置校验与日志子系统初始化。
//!
//! v2 不再读取 `.yaotl`：运行配置以数据库表 `ts_settings` / `ts_listeners`
//! 为准。这里只负责校验内置默认值、初始化 tracing，并把已废弃的
//! `AllowLegacyCtr` 以告警形式暴露出来。

use red_cell_common::config::Profile;
use smartlink_core::logging::{LoggingGuard, init_tracing_with_filter_override};
use tracing::warn;

use super::{BootError, BootOptions};

/// 装配第一阶段的结果：后续步骤只读的配置与必须活到进程退出的日志守卫。
pub(super) struct LoadedProfile {
    /// 已通过语义校验的内置配置。
    pub profile: Profile,
    /// 日志后台刷盘守卫；提前 drop 会丢掉尾部日志。
    pub logging: LoggingGuard,
}

/// 校验内置配置并初始化 tracing。
///
/// 顺序：取默认值 → 语义校验 → 初始化日志 → 废弃项告警。
/// 日志初始化成功之后才打告警，保证告警一定能落盘。
pub(super) fn load(options: &BootOptions) -> Result<LoadedProfile, BootError> {
    let profile = Profile::default();
    profile.validate()?;
    // 不传 profile：v2 的日志级别与格式来自内置默认值，不再由配置文件覆盖。
    // 级别在这里显式钉死：外部环境若带 `RUST_LOG=warn`，默认 INFO 会被整体压掉，
    // 现场只剩几百字节日志，看起来像没启动。
    // 默认级别：`--debug` 时 debug，否则 info。
    let default_level = if options.debug { "debug" } else { "info" };
    // 取证开关：`SMARTLINK_LOG` 非空时整串当 tracing filter 用，可单独放大
    // `ironrdp_rdpsnd` / `ironrdp_cliprdr` 这类上游依赖的日志，定位“通道协商成功
    // 但服务端零包”一类问题。为空时行为与发布默认完全一致。
    let filter = std::env::var("SMARTLINK_LOG")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let level = filter.as_deref().unwrap_or(default_level);
    let logging = init_tracing_with_filter_override(None, options.debug, Some(level))?;

    if profile.demon.allow_legacy_ctr {
        warn!(
            "DEPRECATION WARNING: AllowLegacyCtr = true is set in the built-in config. \
             Legacy CTR mode resets the AES-CTR keystream to block offset 0 for every \
             packet, creating a two-time-pad vulnerability (P1 ⊕ P2 = C1 ⊕ C2). \
             Support for AllowLegacyCtr will be REMOVED on 2027-01-01. \
             Migrate Demon/Archon agents to Specter (Windows) or Phantom (Linux) before \
             that date — recompile with the new stager pointing to the same listener URL. \
             See docs/refactor/PLAN-V2-COMPLETE.md §0 for the crypto profile."
        );
    }

    Ok(LoadedProfile { profile, logging })
}
