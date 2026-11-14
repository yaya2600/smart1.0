//! profile 读取、语义校验与日志子系统初始化。
//!
//! 这一步必须最先执行：后面的每一步都要写日志，日志没有落点就丢失了启动失败的现场。
//! 同时这里也负责把已废弃的 `AllowLegacyCtr` 配置以告警形式暴露出来。

use std::path::PathBuf;

use red_cell_common::config::Profile;
use smartlink_core::logging::{LoggingGuard, init_tracing};
use tracing::warn;

use super::{BootError, BootOptions};

/// 装配第一阶段的结果：后续步骤只读的 profile 与必须活到进程退出的日志守卫。
pub(super) struct LoadedProfile {
    /// profile 文件路径（原样保留，供日志与 `profile` 命令回显）。
    pub profile_path: PathBuf,
    /// 已通过语义校验的 profile。
    pub profile: Profile,
    /// 日志后台刷盘守卫；提前 drop 会丢掉尾部日志。
    pub logging: LoggingGuard,
}

/// 读取 profile、校验语义并初始化 tracing。
///
/// 顺序与原装配序列一致：解析 → 语义校验 → 初始化日志 → 废弃项告警。
/// 日志初始化成功之后才打告警，保证告警一定能落盘。
pub(super) fn load(options: &BootOptions) -> Result<LoadedProfile, BootError> {
    let profile_path = options.profile_path.clone();
    let profile = Profile::from_file(&profile_path)?;
    profile.validate()?;
    let logging = init_tracing(Some(&profile), options.debug)?;

    if profile.demon.allow_legacy_ctr {
        warn!(
            "DEPRECATION WARNING: AllowLegacyCtr = true is set in your profile. \
             Legacy CTR mode resets the AES-CTR keystream to block offset 0 for every \
             packet, creating a two-time-pad vulnerability (P1 ⊕ P2 = C1 ⊕ C2). \
             Support for AllowLegacyCtr will be REMOVED on 2027-01-01. \
             Migrate Demon/Archon agents to Specter (Windows) or Phantom (Linux) before \
             that date — recompile with the new stager pointing to the same listener URL. \
             See docs/refactor/PLAN-V2-COMPLETE.md §0 for the crypto profile."
        );
    }

    Ok(LoadedProfile { profile_path, profile, logging })
}
