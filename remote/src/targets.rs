//! 远程目标簿（M1）：SSH / RDP 目标的增删改查。
//!
//! 只负责 `remote_targets` 一张表的读写，不碰网络、不碰 Tauri、不碰凭据明文。
//! 凭据本体在 [`super::vault`]，这里只保存一个不透明的 `credential_ref` 指针，
//! 这样列表查询永远不需要解密，也不会因为解密失败拖垮整个目标列表。

use sqlx::{FromRow, SqlitePool};

use smartlink_database::TeamserverError;

use super::session::RemoteProtocol;

/// 协议列的持久化取值：SSH。
const PROTOCOL_SSH: &str = "ssh";
/// 协议列的持久化取值：RDP。
const PROTOCOL_RDP: &str = "rdp";

/// 目标簿对外快照。
///
/// 每次查询都新建一份副本，不暴露内部可变状态；`protocol` 用强类型而不是
/// 字符串，调用方不必自己记住合法取值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTarget {
    /// 自增主键，前端增删改查的句柄。
    pub id: i64,
    /// 走 SSH 还是 RDP。
    pub protocol: RemoteProtocol,
    /// 目标主机（域名或 IP 原文，不做解析与规范化）。
    pub host: String,
    /// 目标端口。
    pub port: u16,
    /// 登录用户名；允许空串。
    pub username: String,
    /// 展示标题；允许空串，前端回落到 `username@host`。
    pub title: String,
    /// 凭据保险箱里的引用；`None` 表示尚未保存密码。
    pub credential_ref: Option<String>,
    /// 创建时刻（Unix 毫秒）。
    pub created_at_ms: i64,
    /// 最近一次修改时刻（Unix 毫秒）。
    pub updated_at_ms: i64,
    /// 最近一次成功使用时刻（Unix 毫秒）；`None` 表示从未用过。
    pub last_used_at_ms: Option<i64>,
}

/// 新建 / 修改目标时的输入。
///
/// 与 [`RemoteTarget`] 分开：`id`、时间戳与 `credential_ref` 由仓储管理，
/// 调用方不应该也无法通过 draft 伪造它们。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTargetDraft {
    /// 走 SSH 还是 RDP。
    pub protocol: RemoteProtocol,
    /// 目标主机。
    pub host: String,
    /// 目标端口。
    pub port: u16,
    /// 登录用户名。
    pub username: String,
    /// 展示标题。
    pub title: String,
}

/// `remote_targets` 的数据库行形状。
///
/// 单独一层的原因：库里协议与端口都是宽松的整数 / 文本，读出来必须先校验
/// 才能变成 [`RemoteTarget`]；把转换集中在这里，列表和单条查询共用一条路径。
#[derive(Debug, FromRow)]
struct TargetRow {
    id: i64,
    protocol: String,
    host: String,
    port: i64,
    username: String,
    title: String,
    credential_ref: Option<String>,
    created_at_ms: i64,
    updated_at_ms: i64,
    last_used_at_ms: Option<i64>,
}

/// 把持久化文本还原成协议枚举。
///
/// 非法值不静默降级成 SSH：那会把一条 RDP 目标悄悄变成 SSH 目标，
/// 出错时宁可让调用方看到明确的持久化错误。
pub fn parse_protocol(raw: &str) -> Result<RemoteProtocol, TeamserverError> {
    match raw {
        PROTOCOL_SSH => Ok(RemoteProtocol::Ssh),
        PROTOCOL_RDP => Ok(RemoteProtocol::Rdp),
        other => Err(TeamserverError::InvalidPersistedValue {
            field: "protocol",
            message: format!("未知协议 `{other}`，只接受 `ssh` 或 `rdp`"),
        }),
    }
}

/// 协议枚举 → 持久化文本，供写入与前端回显共用。
#[must_use]
pub fn protocol_as_str(protocol: RemoteProtocol) -> &'static str {
    match protocol {
        RemoteProtocol::Ssh => PROTOCOL_SSH,
        RemoteProtocol::Rdp => PROTOCOL_RDP,
    }
}

impl TargetRow {
    /// 行 → 领域对象；端口越界同样视为持久化损坏。
    fn into_target(self) -> Result<RemoteTarget, TeamserverError> {
        let protocol = parse_protocol(&self.protocol)?;
        let port =
            u16::try_from(self.port).map_err(|_| TeamserverError::InvalidPersistedValue {
                field: "port",
                message: format!("端口 {} 超出 1..=65535", self.port),
            })?;
        Ok(RemoteTarget {
            id: self.id,
            protocol,
            host: self.host,
            port,
            username: self.username,
            title: self.title,
            credential_ref: self.credential_ref,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            last_used_at_ms: self.last_used_at_ms,
        })
    }
}

/// 远程目标仓储；`Clone` 只是克隆连接池句柄。
#[derive(Clone)]
pub struct RemoteTargets {
    /// SQLite 连接池，全进程共享。
    pool: SqlitePool,
}

impl RemoteTargets {
    /// 绑定一个连接池。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 列出全部目标。
    ///
    /// 排序口径：用过的排前面（最近使用优先），从没用过的沉底；同组内新 id 优先。
    /// 界面默认打开就是“最近连过的在顶上”，不需要前端再排序。
    pub async fn list(&self) -> Result<Vec<RemoteTarget>, TeamserverError> {
        let rows = sqlx::query_as::<_, TargetRow>(
            "SELECT id, protocol, host, port, username, title, credential_ref, \
             created_at_ms, updated_at_ms, last_used_at_ms \
             FROM remote_targets \
             ORDER BY (last_used_at_ms IS NULL) ASC, last_used_at_ms DESC, id DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TargetRow::into_target).collect()
    }

    /// 按 id 查一条；不存在返回 `None`，而不是错误。
    pub async fn get(&self, id: i64) -> Result<Option<RemoteTarget>, TeamserverError> {
        let row = sqlx::query_as::<_, TargetRow>(
            "SELECT id, protocol, host, port, username, title, credential_ref, \
             created_at_ms, updated_at_ms, last_used_at_ms \
             FROM remote_targets WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(TargetRow::into_target).transpose()
    }

    /// 新建一条目标，返回自增 id。
    ///
    /// `credential_ref` 由调用方（命令层）先在保险箱里落库再传进来；
    /// 目标簿不生成引用，避免两处各自随机导致对不上。
    pub async fn create(
        &self,
        draft: &RemoteTargetDraft,
        credential_ref: Option<&str>,
    ) -> Result<i64, TeamserverError> {
        let now = now_ms();
        let result = sqlx::query(
            "INSERT INTO remote_targets \
             (protocol, host, port, username, title, credential_ref, created_at_ms, updated_at_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(protocol_as_str(draft.protocol))
        .bind(&draft.host)
        .bind(i64::from(draft.port))
        .bind(&draft.username)
        .bind(&draft.title)
        .bind(credential_ref)
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(result.last_insert_rowid())
    }

    /// 覆盖目标的可编辑字段；不动 `credential_ref` 与 `last_used_at_ms`。
    ///
    /// 密码更新走独立的 [`Self::set_credential_ref`]，这样“改标题”不会顺带
    /// 把凭据写作废或把“最近使用”时间刷成现在。
    pub async fn update(&self, id: i64, draft: &RemoteTargetDraft) -> Result<(), TeamserverError> {
        let result = sqlx::query(
            "UPDATE remote_targets SET protocol = ?, host = ?, port = ?, username = ?, \
             title = ?, updated_at_ms = ? WHERE id = ?",
        )
        .bind(protocol_as_str(draft.protocol))
        .bind(&draft.host)
        .bind(i64::from(draft.port))
        .bind(&draft.username)
        .bind(&draft.title)
        .bind(now_ms())
        .bind(id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(TeamserverError::Internal(format!("远程目标 {id} 不存在")));
        }
        Ok(())
    }

    /// 删除目标；幂等，重复删除不报错。
    pub async fn delete(&self, id: i64) -> Result<(), TeamserverError> {
        sqlx::query("DELETE FROM remote_targets WHERE id = ?").bind(id).execute(&self.pool).await?;
        Ok(())
    }

    /// 记录一次“刚用过”，只刷新 `last_used_at_ms`。
    pub async fn touch(&self, id: i64) -> Result<(), TeamserverError> {
        sqlx::query("UPDATE remote_targets SET last_used_at_ms = ? WHERE id = ?")
            .bind(now_ms())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 替换或清空凭据引用；同时刷新 `updated_at_ms` 反映配置变更。
    pub async fn set_credential_ref(
        &self,
        id: i64,
        credential_ref: Option<&str>,
    ) -> Result<(), TeamserverError> {
        sqlx::query("UPDATE remote_targets SET credential_ref = ?, updated_at_ms = ? WHERE id = ?")
            .bind(credential_ref)
            .bind(now_ms())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

/// 当前 Unix 毫秒时间戳。
///
/// 系统时钟早于 1970 时按 0 处理：时间戳只用于排序与展示，不该让写库失败。
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
