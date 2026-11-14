//! 进程内统一时钟与任务 ID 生成。
//!
//! 原先这两个小工具是 teamserver REST 层的 `pub(super)` 私有函数，只有 HTTP
//! handler 能用。单进程架构下核心与装配层都要发任务、写审计时间戳，若各写一份
//! 就会出现两种格式、两种随机源。这里上收到 core，作为唯一定义点。

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

/// 任务 ID 的十六进制字符位数（8 位 = 一个 u32 的完整宽度）。
///
/// 任务 ID 会原样写进 Demon 协议的 `task_id` 字段，并被 REST 时代遗留的
/// `parse_task_id_as_request_id` 按十六进制解析，位数不能变。
const TASK_ID_HEX_WIDTH: usize = 8;

/// 需要读取 UUID 前 4 个字节拼成 32 位任务 ID。
const TASK_ID_TAKE_BYTES: usize = 4;

/// 生成一个短任务 ID：8 位大写十六进制。
///
/// 取 UUID v4 的前 4 字节按小端拼成 u32，再格式化。碰撞概率对单机单用户
/// （同时在途任务数远小于 2^16）可以忽略；保留与旧 REST 实现一致的形状，
/// 是为了让历史数据库里的任务 ID 与 AI 工具解析逻辑无需迁移。
pub fn next_task_id() -> String {
    let bytes = *Uuid::new_v4().as_bytes();
    let head: [u8; TASK_ID_TAKE_BYTES] =
        bytes[..TASK_ID_TAKE_BYTES].try_into().unwrap_or([0u8; TASK_ID_TAKE_BYTES]);
    format!("{:0width$X}", u32::from_le_bytes(head), width = TASK_ID_HEX_WIDTH)
}

/// 当前 UTC 时间的 RFC 3339 文本。
///
/// 数据库里所有 `created_at` / `last_call_in` / `captured_at` 列都用这个格式，
/// 统一走同一函数可保证字符串排序等价于时间排序。格式化失败理论上不可能
/// （Rfc3339 对任意合法日期都成立），这里退回固定占位串而不是 panic：
/// 单进程核心不能因为一个时间戳格式问题崩掉整个进程。
pub fn now_rfc3339() -> String {
    OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_else(|_| "unknown".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 任务 ID 必须是 8 位大写十六进制，才能被旧解析器按 radix16 读回。
    #[test]
    fn task_id_is_eight_uppercase_hex_digits() {
        let id = next_task_id();
        assert_eq!(id.len(), TASK_ID_HEX_WIDTH);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
        assert!(u32::from_str_radix(&id, 16).is_ok());
    }

    /// 连续生成的任务 ID 不应退化成常量。
    #[test]
    fn task_ids_differ_between_calls() {
        assert_ne!(next_task_id(), next_task_id());
    }

    /// 时间戳必须是 RFC 3339，且以 `Z` 结尾（UTC 时区）。
    #[test]
    fn timestamp_is_rfc3339_utc() {
        let now = now_rfc3339();
        assert!(now.ends_with('Z'), "时间戳应为 UTC: {now}");
        assert!(now.contains('T'), "时间戳应含日期时间分隔符: {now}");
    }
}
