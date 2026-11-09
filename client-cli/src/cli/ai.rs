use clap::Subcommand;

/// `ai` subcommands: operate the built-in AI runtime over REST.
///
/// The teamserver runs the model loop itself; the CLI only starts runs,
/// reads snapshots, and confirms/cancels dangerous actions.  There is no
/// interactive prompt: confirmation always requires `--token`, so scripts
/// stay non-blocking.
#[derive(Debug, Subcommand)]
pub enum AiCommands {
    /// Show AI runtime status: configured providers, default provider, model list.
    ///
    /// Example:
    ///   red-cell-cli ai status
    #[command(verbatim_doc_comment)]
    Status,

    /// Start a natural-language run and print the initial snapshot.
    ///
    /// The run continues on the teamserver; use `ai show <run-id>` to poll.
    /// When the snapshot status is `waiting_confirm`, approve with
    /// `ai confirm <run-id> --token <pending.token>`.
    ///
    /// Examples:
    ///   red-cell-cli ai run "列出所有在线 agent"
    ///   red-cell-cli ai run "在 agent abc 上执行 whoami" --provider deepseek --model deepseek-chat
    ///   red-cell-cli ai run "..." --session sess-1
    #[command(verbatim_doc_comment)]
    Run {
        /// Natural-language instruction.
        instruction: String,
        /// Reuse the recent message window of an existing session.
        #[arg(long)]
        session: Option<String>,
        /// Provider ID from `ai status` (defaults to the profile default).
        #[arg(long)]
        provider: Option<String>,
        /// Model name belonging to the selected provider.
        #[arg(long)]
        model: Option<String>,
    },

    /// Print a run snapshot (status, events, pending confirmation).
    ///
    /// Examples:
    ///   red-cell-cli ai show run-123
    ///   red-cell-cli ai show run-123 --after 17
    #[command(verbatim_doc_comment)]
    Show {
        /// Run ID returned by `ai run`.
        run_id: String,
        /// Only return events with seq greater than this value.
        #[arg(long)]
        after: Option<u64>,
    },

    /// Approve the pending dangerous action of a run.
    ///
    /// The token is single-use and is bound to the exact action batch; it is
    /// never shown to the model.  `--scope run` grants the same action class
    /// for the rest of the run, `--scope once` (default) grants this batch only.
    ///
    /// Examples:
    ///   red-cell-cli ai confirm run-123 --token 9f2c...
    ///   red-cell-cli ai confirm run-123 --token 9f2c... --scope run
    #[command(verbatim_doc_comment)]
    Confirm {
        /// Run ID.
        run_id: String,
        /// Single-use confirmation token from the snapshot's `pending.token`.
        #[arg(long)]
        token: String,
        /// Approval scope: `once` or `run`.
        #[arg(long, default_value = "once")]
        scope: String,
    },

    /// Cancel a running or waiting run.
    ///
    /// Example:
    ///   red-cell-cli ai cancel run-123
    #[command(verbatim_doc_comment)]
    Cancel {
        /// Run ID.
        run_id: String,
    },

    /// Reject the pending dangerous action of a run.
    ///
    /// Nothing executes.  The run ends with `stop_reason=confirm_denied`,
    /// which is distinct from `cancel` in the audit log.
    ///
    /// Example:
    ///   red-cell-cli ai deny run-123
    #[command(verbatim_doc_comment)]
    Deny {
        /// Run ID.
        run_id: String,
    },

    /// List every pending confirmation batch owned by this operator.
    ///
    /// Each entry carries the run ID, instruction, and the same redacted
    /// action view as `ai show`, so a supervisor can triage without opening
    /// every run.
    ///
    /// Example:
    ///   red-cell-cli ai approvals
    #[command(verbatim_doc_comment)]
    Approvals,
}
