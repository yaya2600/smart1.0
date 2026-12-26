//! AI 子系统共用的时间函数。
//!
//! 单机运行不依赖外部时钟服务，只读系统时钟；时钟回拨或早于 Unix 纪元时
//! 返回 0，让持久化记录保留可读的“未知时间”而不是 panic。

/// 当前 Unix 秒。
#[must_use]
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// 当前 Unix 毫秒。
#[must_use]
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
