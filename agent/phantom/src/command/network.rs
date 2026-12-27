//! Network, memfile, and transfer commands.

use red_cell_common::demon::{DemonCommand, DemonNetCommand, DemonTransferCommand};

use crate::error::PhantomError;
use crate::parser::TaskParser;

use super::PhantomState;
use super::encode::*;
use super::sysinfo::{
    compatible_computer_list, compatible_dc_list, compatible_share_list, default_net_target,
    enumerate_groups, enumerate_users, linux_domain_name, logged_on_sessions, logged_on_users,
};
use super::types::{DownloadTransferState, MemFile, PendingCallback};

/// Handle `CommandNet`: domain, logons, sessions, computers, shares, groups, users.
pub(super) fn execute_network(
    request_id: u32,
    payload: &[u8],
    state: &mut PhantomState,
) -> Result<(), PhantomError> {
    let mut parser = TaskParser::new(payload);
    let subcommand = parser.uint32()?;
    let subcommand = DemonNetCommand::try_from(subcommand)?;

    match subcommand {
        DemonNetCommand::Domain => state.queue_callback(PendingCallback::Structured {
            command_id: u32::from(DemonCommand::CommandNet),
            request_id,
            payload: encode_net_domain(&linux_domain_name())?,
        }),
        DemonNetCommand::Logons => {
            let target = default_net_target(&parser.wstring()?);
            let users = logged_on_users();
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandNet),
                request_id,
                payload: encode_net_logons(&target, &users)?,
            });
        }
        DemonNetCommand::Sessions => {
            let target = default_net_target(&parser.wstring()?);
            let sessions = logged_on_sessions();
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandNet),
                request_id,
                payload: encode_net_sessions(&target, &sessions)?,
            });
        }
        DemonNetCommand::Computer => {
            let target = default_net_target(&parser.wstring()?);
            let computers = compatible_computer_list(&target);
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandNet),
                request_id,
                payload: encode_net_name_list(DemonNetCommand::Computer, &target, &computers)?,
            });
        }
        DemonNetCommand::DcList => {
            let target = default_net_target(&parser.wstring()?);
            let controllers = compatible_dc_list(&target);
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandNet),
                request_id,
                payload: encode_net_name_list(DemonNetCommand::DcList, &target, &controllers)?,
            });
        }
        DemonNetCommand::Share => {
            let target = default_net_target(&parser.wstring()?);
            let shares = compatible_share_list();
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandNet),
                request_id,
                payload: encode_net_shares(&target, &shares)?,
            });
        }
        DemonNetCommand::LocalGroup => {
            let target = default_net_target(&parser.wstring()?);
            let groups = enumerate_groups()?;
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandNet),
                request_id,
                payload: encode_net_groups(DemonNetCommand::LocalGroup, &target, &groups)?,
            });
        }
        DemonNetCommand::Group => {
            let target = default_net_target(&parser.wstring()?);
            let groups = enumerate_groups()?;
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandNet),
                request_id,
                payload: encode_net_groups(DemonNetCommand::Group, &target, &groups)?,
            });
        }
        DemonNetCommand::Users => {
            let target = default_net_target(&parser.wstring()?);
            let users = enumerate_users()?;
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandNet),
                request_id,
                payload: encode_net_users(&target, &users)?,
            });
        }
    }

    Ok(())
}

/// Handle `CommandMemFile`: in-memory file chunks.
pub(super) fn execute_memfile(
    request_id: u32,
    payload: &[u8],
    state: &mut PhantomState,
) -> Result<(), PhantomError> {
    let mut parser = TaskParser::new(payload);
    let mem_file_id = parser.uint32()?;
    let total_size = usize::try_from(parser.int64()?)
        .map_err(|_| PhantomError::TaskParse("negative memfile size"))?;
    let chunk = parser.bytes()?;

    // 首包建条目：内部按 expected_size 选择内存或磁盘后端，超过阈值的大文件
    // 直接流式写临时文件，不再常驻内存。
    let entry = state.mem_files.entry(mem_file_id).or_insert_with(|| MemFile::new(total_size));

    if entry.expected_size != total_size || entry.len() > total_size {
        state.queue_callback(PendingCallback::MemFileAck {
            request_id,
            mem_file_id,
            success: false,
        });
        return Ok(());
    }

    // 磁盘后端写盘失败（磁盘满、句柄失效）时回 nack 并丢弃条目，避免继续往
    // 已损坏的句柄上写。
    if let Err(error) = entry.append(chunk) {
        tracing::error!(
            error = %error,
            mem_file_id,
            "CommandMemFile: 追加分块写盘失败，丢弃暂存条目"
        );
        state.mem_files.remove(&mem_file_id);
        state.queue_callback(PendingCallback::MemFileAck {
            request_id,
            mem_file_id,
            success: false,
        });
        return Ok(());
    }

    state.queue_callback(PendingCallback::MemFileAck { request_id, mem_file_id, success: true });

    Ok(())
}

/// Handle `CommandTransfer` (2530): list, stop, resume, remove active downloads.
pub(super) fn execute_transfer(
    request_id: u32,
    payload: &[u8],
    state: &mut PhantomState,
) -> Result<(), PhantomError> {
    let mut parser = TaskParser::new(payload);
    let subcommand = parser.uint32()?;
    let subcommand = DemonTransferCommand::try_from(subcommand)?;

    match subcommand {
        DemonTransferCommand::List => {
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandTransfer),
                request_id,
                payload: encode_transfer_list(&state.downloads),
            });
        }
        DemonTransferCommand::Stop => {
            let file_id = parser.uint32()?;
            let found = if let Some(dl) = state.downloads.iter_mut().find(|d| d.file_id == file_id)
            {
                dl.state = DownloadTransferState::Stopped;
                true
            } else {
                false
            };
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandTransfer),
                request_id,
                payload: encode_transfer_action(DemonTransferCommand::Stop, found, file_id),
            });
        }
        DemonTransferCommand::Resume => {
            let file_id = parser.uint32()?;
            let found = if let Some(dl) = state.downloads.iter_mut().find(|d| d.file_id == file_id)
            {
                dl.state = DownloadTransferState::Running;
                true
            } else {
                false
            };
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandTransfer),
                request_id,
                payload: encode_transfer_action(DemonTransferCommand::Resume, found, file_id),
            });
        }
        DemonTransferCommand::Remove => {
            let file_id = parser.uint32()?;
            let found = if let Some(dl) = state.downloads.iter_mut().find(|d| d.file_id == file_id)
            {
                dl.state = DownloadTransferState::Remove;
                true
            } else {
                false
            };
            state.queue_callback(PendingCallback::Structured {
                command_id: u32::from(DemonCommand::CommandTransfer),
                request_id,
                payload: encode_transfer_action(DemonTransferCommand::Remove, found, file_id),
            });
            // Send a close callback for the removed download, matching Demon behaviour.
            if found {
                state.queue_callback(PendingCallback::Structured {
                    command_id: u32::from(DemonCommand::CommandTransfer),
                    request_id,
                    payload: encode_transfer_remove_close(file_id),
                });
            }
        }
    }

    Ok(())
}
