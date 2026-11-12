//! Operator WebSocket endpoint and connection tracking.

mod command_enc;
mod connection;
mod dispatch;
mod events;
mod handler;
mod lifecycle;
mod screen;
mod snapshot;
mod upload;
pub(crate) mod upload_session;

#[cfg(test)]
use command_enc::{build_job, build_jobs, encode_utf16, write_len_prefixed_bytes, write_u32};

#[cfg(test)]
use connection::{DisconnectKind, OPERATOR_MAX_MESSAGE_SIZE};
pub(crate) use connection::LocalOperator;
pub use connection::{ActiveOperatorInfo, OperatorConnectionManager};
pub(crate) use dispatch::{AgentCommandError, execute_agent_task};
#[cfg(test)]
use events::teamserver_log_event;
pub use handler::{routes, websocket_handler};
pub use screen::screen_ws_handler;
pub use upload_session::{UploadSessionError, UploadSessionStore, UploadSessionView};

#[cfg(test)]
mod tests;