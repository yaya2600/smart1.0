//! `red-cell-cli ai` 子命令的 Clap 定义。
//!
//! 审批命令只读写本机审批库，不连接 teamserver，因此在 dispatch 里
//! 早于配置解析处理：没有 `--server` / `--token` 也能用。

use clap::Subcommand;

/// AI 操作员相关命令。
#[derive(Debug, Clone, Subcommand)]
pub enum AiCommands {
    /// 人工审批：查看、批准或拒绝模型发起的写操作。
    ///
    /// 写工具第一次调用只会创建待审批记录，不会执行。人在这里批准后，
    /// 把打印出来的一次性 consent_token 交回模型，模型才能带 token 重试。
    /// 模型无法自行批准，审批记录与审计都落在本机。
    ///
    /// Examples:
    ///   red-cell-cli ai approvals list
    ///   red-cell-cli ai approvals show 3f2a9c...
    ///   red-cell-cli ai approvals approve 3f2a9c... --ttl 120
    ///   red-cell-cli ai approvals approve 3f2a9c... --confirm abc123
    ///   red-cell-cli ai approvals deny 3f2a9c... --reason "wrong target"
    #[command(verbatim_doc_comment)]
    Approvals {
        /// 子命令：list / show / approve / deny。
        #[command(subcommand)]
        action: ApprovalCommands,
    },
}

/// `ai approvals` 的子命令。
#[derive(Debug, Clone, Subcommand)]
pub enum ApprovalCommands {
    /// 列出审批记录（最新在前）。
    ///
    /// Examples:
    ///   red-cell-cli ai approvals list
    ///   red-cell-cli ai approvals list --limit 10
    #[command(verbatim_doc_comment)]
    List {
        /// 最多返回多少条（1-500，默认 50）。
        #[arg(long)]
        limit: Option<usize>,
    },

    /// 显示一条审批记录的完整内容与参数（不含 token 摘要）。
    ///
    /// Examples:
    ///   red-cell-cli ai approvals show 3f2a9c...
    #[command(verbatim_doc_comment)]
    Show {
        /// 审批 ID。
        approval_id: String,
    },

    /// 批准一条待审批记录，并打印一次性 consent_token。
    ///
    /// `danger` 级操作必须用 `--confirm` 精确输入记录里的 target，
    /// 否则服务端（本机审批库）拒绝签发 token。
    ///
    /// Examples:
    ///   red-cell-cli ai approvals approve 3f2a9c...
    ///   red-cell-cli ai approvals approve 3f2a9c... --ttl 300 --reason "approved change window"
    ///   red-cell-cli ai approvals approve 3f2a9c... --confirm abc123
    #[command(verbatim_doc_comment)]
    Approve {
        /// 审批 ID。
        approval_id: String,

        /// token 有效期（秒，1-600，默认 120）。
        #[arg(long)]
        ttl: Option<u64>,

        /// 高危操作（danger）必须精确输入审批记录里的 target。
        #[arg(long)]
        confirm: Option<String>,

        /// 批准备注（写入审计）。
        #[arg(long)]
        reason: Option<String>,
    },

    /// 拒绝一条待审批记录；必须说明原因。
    ///
    /// Examples:
    ///   red-cell-cli ai approvals deny 3f2a9c... --reason "unexpected target"
    #[command(verbatim_doc_comment)]
    Deny {
        /// 审批 ID。
        approval_id: String,

        /// 拒绝原因（必填，写入审计）。
        #[arg(long)]
        reason: String,
    },
}
