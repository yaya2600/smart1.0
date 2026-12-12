//! Payload encoders and subcommand parsers for each Demon command type.

use red_cell_common::demon::{
    DemonFilesystemCommand, DemonInjectWay, DemonKerberosCommand, DemonProcessCommand,
    DemonSocketCommand, DemonTokenCommand, WINDOWS_CMD_EXE_PATH,
};

use super::AgentCommandError;
use super::helpers::{
    arch_to_flag, encode_utf16, ipv4_to_u32, parse_bool_field, parse_hex_u32,
    parse_injection_technique, parse_injection_way, parse_memory_protection, parse_u32_field,
    write_len_prefixed_bytes, write_u32,
};
use super::{
    decode_base64_field, decode_base64_required, extra_bool, flat_info_string_from_extra,
    optional_base64, optional_u32, required_string, required_u32,
};

// ── Payload encoders ────────────────────────────────────────────────────────

pub fn encode_proc_list_payload(info: &red_cell_common::operator::AgentTaskInfo) -> Vec<u8> {
    let from_process_manager = extra_bool(info, &["FromProcessManager"]).unwrap_or(false);
    u32::from(from_process_manager).to_le_bytes().to_vec()
}

pub fn encode_fs_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let subcommand = filesystem_subcommand(info)?;
    let mut payload = Vec::new();
    write_u32(&mut payload, u32::from(subcommand));

    match subcommand {
        DemonFilesystemCommand::Dir => {
            let args = required_string(info, &["Arguments"], "Arguments")?;
            let parts = args.splitn(8, ';').collect::<Vec<_>>();
            if parts.len() != 8 {
                return Err(AgentCommandError::MissingField { field: "Arguments" });
            }
            write_u32(&mut payload, 0);
            write_len_prefixed_bytes(&mut payload, &encode_utf16(parts[0]))?;
            write_u32(&mut payload, u32::from(parse_bool_field("Arguments[1]", parts[1])?));
            write_u32(&mut payload, u32::from(parse_bool_field("Arguments[2]", parts[2])?));
            write_u32(&mut payload, u32::from(parse_bool_field("Arguments[3]", parts[3])?));
            write_u32(&mut payload, u32::from(parse_bool_field("Arguments[4]", parts[4])?));
            write_len_prefixed_bytes(&mut payload, &encode_utf16(parts[5]))?;
            write_len_prefixed_bytes(&mut payload, &encode_utf16(parts[6]))?;
            write_len_prefixed_bytes(&mut payload, &encode_utf16(parts[7]))?;
        }
        DemonFilesystemCommand::Download | DemonFilesystemCommand::Cat => {
            // 优先直取明文 UTF-8 `Path`（零 Base64）；仅在旧调用方未传 `Path` 时回退解析 `Arguments`。
            let path = if let Some(plain) = flat_info_string_from_extra(&info.extra, &["Path"]) {
                plain
            } else {
                let raw = decode_base64_required(info, &["Arguments"], "Arguments")?;
                String::from_utf8_lossy(&raw).into_owned()
            };
            write_len_prefixed_bytes(&mut payload, &encode_utf16(&path))?;
        }
        DemonFilesystemCommand::Upload => {
            let remote_path = super::super::upload::upload_remote_path(info)?;
            let memfile_id = required_u32(info, &["MemFileId"], "MemFileId")?;
            write_len_prefixed_bytes(&mut payload, &encode_utf16(&remote_path))?;
            write_u32(&mut payload, memfile_id);
        }
        DemonFilesystemCommand::Cd
        | DemonFilesystemCommand::Remove
        | DemonFilesystemCommand::Mkdir => {
            let path = required_string(info, &["Arguments"], "Arguments")?;
            write_len_prefixed_bytes(&mut payload, &encode_utf16(&path))?;
        }
        DemonFilesystemCommand::Copy | DemonFilesystemCommand::Move => {
            // 优先直取明文 `From` / `To`（零 Base64），否则兼容旧 `Arguments` 分号拼接形态。
            let (from, to) = if let (Some(from), Some(to)) = (
                flat_info_string_from_extra(&info.extra, &["From"]),
                flat_info_string_from_extra(&info.extra, &["To"]),
            ) {
                (from, to)
            } else {
                let args = required_string(info, &["Arguments"], "Arguments")?;
                let parts = args.splitn(2, ';').collect::<Vec<_>>();
                if parts.len() != 2 {
                    return Err(AgentCommandError::MissingField { field: "Arguments" });
                }
                let from = String::from_utf8_lossy(&decode_base64_field("Arguments[0]", parts[0])?)
                    .into_owned();
                let to = String::from_utf8_lossy(&decode_base64_field("Arguments[1]", parts[1])?)
                    .into_owned();
                (from, to)
            };
            write_len_prefixed_bytes(&mut payload, &encode_utf16(&from))?;
            write_len_prefixed_bytes(&mut payload, &encode_utf16(&to))?;
        }
        DemonFilesystemCommand::GetPwd => {}
    }

    Ok(payload)
}

/// 将明文命令行规整为 `cmd.exe` 的 `/c <inner>` 参数尾巴（零 Base64）。
///
/// 若调用方已带 `cmd.exe /c` 前缀则先剥除避免嵌套 CMD；空命令也保留 `/c ` 以兼容
/// Phantom 侧对 `/c ` 前缀的识别。
fn format_cmd_exe_tail(command_line: &str) -> String {
    const CMD_EXE_C: &[u8] = b"cmd.exe /c";
    let trimmed = command_line.trim_start();
    let inner = if trimmed
        .as_bytes()
        .get(..CMD_EXE_C.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(CMD_EXE_C))
    {
        trimmed.get(CMD_EXE_C.len()..).unwrap_or("").trim_start()
    } else {
        trimmed
    };
    format!("/c {}", inner.trim_end())
}

/// 按所选原生 Shell 路径格式化明文命令行（零 Base64）：
///
/// - `cmd.exe` → `/c <cmd>`（兼容 Archon / Specter / Phantom 默认路径）；
/// - `powershell.exe` / `pwsh.exe` → `-NoProfile -NonInteractive -Command <cmd>`；
/// - `/bin/sh` / `/bin/bash` → `-c <cmd>`；
/// - 其它可执行路径原样透传参数。
fn format_shell_args_for_program(program: &str, command_line: &str) -> String {
    let lower = program.trim().to_ascii_lowercase();
    if lower == WINDOWS_CMD_EXE_PATH.to_ascii_lowercase()
        || lower == "cmd.exe"
        || lower == "cmd"
        || lower.ends_with("\\cmd.exe")
    {
        return format_cmd_exe_tail(command_line);
    }
    if lower == "powershell.exe"
        || lower == "powershell"
        || lower.ends_with("\\powershell.exe")
        || lower == "pwsh.exe"
        || lower == "pwsh"
        || lower.ends_with("\\pwsh.exe")
    {
        let trimmed = command_line.trim();
        let trimmed_lower = trimmed.to_ascii_lowercase();
        if trimmed_lower.starts_with("-noprofile") || trimmed_lower.starts_with("-command ") {
            return trimmed.to_owned();
        }
        return format!("-NoProfile -NonInteractive -Command {trimmed}");
    }
    if matches!(
        program.trim(),
        "/bin/sh" | "/bin/bash" | "/usr/bin/sh" | "/usr/bin/bash" | "sh" | "bash"
    ) {
        let trimmed = command_line.trim();
        if trimmed.starts_with("-c ") {
            return trimmed.to_owned();
        }
        return format!("-c {trimmed}");
    }
    command_line.to_owned()
}

pub fn encode_proc_command_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let subcommand = proc_subcommand(info)?;
    let mut payload = Vec::new();
    write_u32(&mut payload, subcommand.into());

    match subcommand {
        DemonProcessCommand::Kill => {
            let pid = required_u32(info, &["Args", "Arguments"], "Args")?;
            write_u32(&mut payload, pid);
        }
        DemonProcessCommand::Create => {
            // 优先走明文 UTF-8 `Command` 字段（零 Base64、无分号拼接）；
            // serde 反序列化 JSON 时 `"Command"` 会落入具名字段 `info.command`，
            // 而 Rust 内部直接构造的结构体可能写入 `info.extra["Command"]`，两者都要识别；
            // 仅在都缺省时兼容旧五段式 `Args`。
            let (state, verbose, piped, program, process_args) = if let Some(command) = info
                .command
                .clone()
                .or_else(|| flat_info_string_from_extra(&info.extra, &["Command"]))
            {
                let state = optional_u32(info, &["State"]).unwrap_or(0);
                let verbose = extra_bool(info, &["Verbose"]).unwrap_or(true);
                let piped = extra_bool(info, &["Piped"]).unwrap_or(true);
                let program = flat_info_string_from_extra(&info.extra, &["Program"])
                    .unwrap_or_else(|| WINDOWS_CMD_EXE_PATH.to_owned());
                let process_args = format_shell_args_for_program(&program, &command);
                (state, verbose, piped, program, process_args)
            } else {
                let arguments = required_string(info, &["Args", "Arguments"], "Args")?;
                let parts = arguments.splitn(5, ';').collect::<Vec<_>>();
                if parts.len() != 5 {
                    return Err(AgentCommandError::InvalidProcessCreateArguments);
                }

                let state = parse_u32_field("Args[0]", parts[0])?;
                let verbose = parse_bool_field("Args[1]", parts[1])?;
                let piped = parse_bool_field("Args[2]", parts[2])?;
                let program = parts[3].to_owned();
                let process_args = decode_base64_field("Args[4]", parts[4])?;
                let process_args = String::from_utf8_lossy(&process_args).into_owned();
                (state, verbose, piped, program, process_args)
            };

            write_u32(&mut payload, state);
            // encode_utf16("") 会产出 [0x00,0x00]（长度 2 而非 0）；空程序名直接写空切片。
            let program_encoded = if program.is_empty() { vec![] } else { encode_utf16(&program) };
            write_len_prefixed_bytes(&mut payload, &program_encoded)?;
            write_len_prefixed_bytes(&mut payload, &encode_utf16(&process_args))?;
            write_u32(&mut payload, u32::from(piped));
            write_u32(&mut payload, u32::from(verbose));
        }
        DemonProcessCommand::Modules => {
            let pid = required_u32(info, &["Args", "Arguments"], "Args")?;
            write_u32(&mut payload, pid);
        }
        DemonProcessCommand::Grep => {
            let pattern = required_string(info, &["Args", "Arguments"], "Args")?;
            write_len_prefixed_bytes(&mut payload, &encode_utf16(&pattern))?;
        }
        DemonProcessCommand::Memory => {
            let arguments = required_string(info, &["Args", "Arguments"], "Args")?;
            let parts = arguments.split_whitespace().collect::<Vec<_>>();
            if parts.len() < 2 {
                return Err(AgentCommandError::MissingField { field: "Args" });
            }
            let pid = parse_u32_field("PID", parts[0])?;
            let protection = parse_memory_protection(parts[1])?;
            write_u32(&mut payload, pid);
            write_u32(&mut payload, protection);
        }
    }

    Ok(payload)
}

pub fn encode_inject_shellcode_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let way = required_string(info, &["Way"], "Way")?;
    let technique = required_string(info, &["Technique"], "Technique")?;
    let arch = required_string(info, &["Arch"], "Arch")?;
    let binary = decode_base64_required(info, &["Binary"], "Binary")?;
    let arguments = optional_base64(info, &["Argument", "Arguments"])?.unwrap_or_default();

    let mut payload = Vec::new();
    match parse_injection_way(&way)? {
        DemonInjectWay::Inject => {
            write_u32(&mut payload, u32::from(DemonInjectWay::Inject));
            write_u32(&mut payload, parse_injection_technique(&technique)?);
            write_u32(&mut payload, arch_to_flag(&arch)?);
            write_len_prefixed_bytes(&mut payload, &binary)?;
            write_len_prefixed_bytes(&mut payload, &arguments)?;
            let pid = required_u32(info, &["PID"], "PID")?;
            write_u32(&mut payload, pid);
        }
        DemonInjectWay::Spawn => {
            write_u32(&mut payload, u32::from(DemonInjectWay::Spawn));
            write_u32(&mut payload, parse_injection_technique(&technique)?);
            write_u32(&mut payload, arch_to_flag(&arch)?);
            write_len_prefixed_bytes(&mut payload, &binary)?;
            write_len_prefixed_bytes(&mut payload, &arguments)?;
        }
        other => {
            return Err(AgentCommandError::UnsupportedInjectionWay {
                way: u32::from(other).to_string(),
            });
        }
    }

    Ok(payload)
}

pub fn encode_token_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let subcommand = token_subcommand(info)?;
    let mut payload = Vec::new();
    write_u32(&mut payload, subcommand.into());

    match subcommand {
        DemonTokenCommand::Impersonate => {
            let token_id = required_u32(info, &["Arguments"], "Arguments")?;
            write_u32(&mut payload, token_id);
        }
        DemonTokenCommand::Steal => {
            let args = required_string(info, &["Arguments"], "Arguments")?;
            let parts: Vec<&str> = args.split(';').collect();
            if parts.len() < 2 {
                return Err(AgentCommandError::MissingField { field: "Arguments" });
            }
            let pid = parse_u32_field("PID", parts[0])?;
            let handle = parse_hex_u32(parts[1])?;
            write_u32(&mut payload, pid);
            write_u32(&mut payload, handle);
        }
        DemonTokenCommand::List
        | DemonTokenCommand::GetUid
        | DemonTokenCommand::Revert
        | DemonTokenCommand::Clear
        | DemonTokenCommand::FindTokens => {}
        DemonTokenCommand::PrivsGetOrList => {
            let sub_from_extra = flat_info_string_from_extra(&info.extra, &["SubCommand"]);
            let sub = info.sub_command.as_deref().or(sub_from_extra.as_deref()).unwrap_or("");
            if sub.eq_ignore_ascii_case("privs-list") || sub == "4" {
                write_u32(&mut payload, 1);
            } else {
                write_u32(&mut payload, 0);
                let priv_name = required_string(info, &["Arguments"], "Arguments")?;
                write_len_prefixed_bytes(&mut payload, priv_name.as_bytes())?;
            }
        }
        DemonTokenCommand::Make => {
            let args = required_string(info, &["Arguments"], "Arguments")?;
            let parts: Vec<&str> = args.split(';').collect();
            if parts.len() < 4 {
                return Err(AgentCommandError::MissingField { field: "Arguments" });
            }
            let domain = decode_base64_field("Domain", parts[0])?;
            let user = decode_base64_field("User", parts[1])?;
            let password = decode_base64_field("Password", parts[2])?;
            let logon_type = parse_u32_field("LogonType", parts[3])?;
            write_len_prefixed_bytes(
                &mut payload,
                &encode_utf16(&String::from_utf8_lossy(&domain)),
            )?;
            write_len_prefixed_bytes(&mut payload, &encode_utf16(&String::from_utf8_lossy(&user)))?;
            write_len_prefixed_bytes(
                &mut payload,
                &encode_utf16(&String::from_utf8_lossy(&password)),
            )?;
            write_u32(&mut payload, logon_type);
        }
        DemonTokenCommand::Remove => {
            let token_id = required_u32(info, &["Arguments"], "Arguments")?;
            write_u32(&mut payload, token_id);
        }
    }

    Ok(payload)
}

pub fn encode_socket_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let command = socket_command(info)?;
    let mut payload = Vec::new();
    write_u32(&mut payload, command.0);

    match command.1.as_str() {
        "rportfwd add" => {
            let params = required_string(info, &["Params", "Arguments"], "Params")?;
            let parts = params.split(';').map(str::trim).collect::<Vec<_>>();
            if parts.len() != 4 {
                return Err(AgentCommandError::MissingField { field: "Params" });
            }
            write_u32(&mut payload, ipv4_to_u32(parts[0])?);
            write_u32(&mut payload, parse_u32_field("Params[1]", parts[1])?);
            write_u32(&mut payload, ipv4_to_u32(parts[2])?);
            write_u32(&mut payload, parse_u32_field("Params[3]", parts[3])?);
        }
        "rportfwd remove" => {
            let socket_id =
                parse_hex_u32(&required_string(info, &["Params", "Arguments"], "Params")?)?;
            write_u32(&mut payload, socket_id);
        }
        "rportfwd list" | "rportfwd clear" => {}
        _ => return Err(AgentCommandError::UnsupportedSocketSubcommand { subcommand: command.1 }),
    }

    Ok(payload)
}

pub fn encode_kerberos_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let subcommand = kerberos_subcommand(info)?;
    let mut payload = Vec::new();
    write_u32(&mut payload, u32::from(subcommand));

    match subcommand {
        DemonKerberosCommand::Luid => {}
        DemonKerberosCommand::Klist => {
            let arg1 = required_string(info, &["Argument1", "Arguments"], "Argument1")?;
            if arg1.eq_ignore_ascii_case("/all") {
                write_u32(&mut payload, 0);
            } else if arg1.eq_ignore_ascii_case("/luid") {
                write_u32(&mut payload, 1);
                let luid = parse_hex_u32(&required_string(info, &["Argument2"], "Argument2")?)?;
                write_u32(&mut payload, luid);
            } else {
                return Err(AgentCommandError::UnsupportedKerberosSubcommand { subcommand: arg1 });
            }
        }
        DemonKerberosCommand::Purge => {
            let luid =
                parse_hex_u32(&required_string(info, &["Argument", "Arguments"], "Argument")?)?;
            write_u32(&mut payload, luid);
        }
        DemonKerberosCommand::Ptt => {
            let ticket = decode_base64_required(info, &["Ticket"], "Ticket")?;
            let luid = parse_hex_u32(&required_string(info, &["Luid"], "Luid")?)?;
            write_len_prefixed_bytes(&mut payload, &ticket)?;
            write_u32(&mut payload, luid);
        }
    }

    Ok(payload)
}

pub fn encode_inject_dll_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let technique = optional_u32(info, &["Technique"]).unwrap_or(0);
    let pid = required_u32(info, &["PID"], "PID")?;
    let loader = decode_base64_required(info, &["DllLoader", "Loader"], "DllLoader")?;
    let binary = decode_base64_required(info, &["Binary"], "Binary")?;
    let arguments = optional_base64(info, &["Arguments", "Argument"])?.unwrap_or_default();

    let mut payload = Vec::new();
    write_u32(&mut payload, technique);
    write_u32(&mut payload, pid);
    write_len_prefixed_bytes(&mut payload, &loader)?;
    write_len_prefixed_bytes(&mut payload, &binary)?;
    write_len_prefixed_bytes(&mut payload, &arguments)?;
    Ok(payload)
}

pub fn encode_spawn_dll_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let loader = decode_base64_required(info, &["DllLoader", "Loader"], "DllLoader")?;
    let binary = decode_base64_required(info, &["Binary"], "Binary")?;
    let arguments = optional_base64(info, &["Arguments", "Argument"])?.unwrap_or_default();

    let mut payload = Vec::new();
    write_len_prefixed_bytes(&mut payload, &loader)?;
    write_len_prefixed_bytes(&mut payload, &binary)?;
    write_len_prefixed_bytes(&mut payload, &arguments)?;
    Ok(payload)
}

// ── Subcommand parsers ──────────────────────────────────────────────────────

fn proc_subcommand(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<DemonProcessCommand, AgentCommandError> {
    let raw = flat_info_string_from_extra(&info.extra, &["ProcCommand"])
        .or_else(|| info.sub_command.clone())
        .ok_or(AgentCommandError::MissingField { field: "ProcCommand" })?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "2" | "modules" => Ok(DemonProcessCommand::Modules),
        "3" | "grep" => Ok(DemonProcessCommand::Grep),
        "4" | "create" => Ok(DemonProcessCommand::Create),
        "6" | "memory" => Ok(DemonProcessCommand::Memory),
        "7" | "kill" => Ok(DemonProcessCommand::Kill),
        _ => Err(AgentCommandError::UnsupportedProcessSubcommand { subcommand: raw }),
    }
}

pub fn filesystem_subcommand(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<DemonFilesystemCommand, AgentCommandError> {
    let raw = info
        .sub_command
        .clone()
        .or_else(|| flat_info_string_from_extra(&info.extra, &["SubCommand"]))
        .ok_or(AgentCommandError::MissingField { field: "SubCommand" })?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "dir" | "ls" => Ok(DemonFilesystemCommand::Dir),
        "2" | "download" => Ok(DemonFilesystemCommand::Download),
        "3" | "upload" => Ok(DemonFilesystemCommand::Upload),
        "4" | "cd" => Ok(DemonFilesystemCommand::Cd),
        "5" | "remove" | "rm" | "del" => Ok(DemonFilesystemCommand::Remove),
        "6" | "mkdir" => Ok(DemonFilesystemCommand::Mkdir),
        "7" | "cp" | "copy" => Ok(DemonFilesystemCommand::Copy),
        "8" | "mv" | "move" => Ok(DemonFilesystemCommand::Move),
        "9" | "pwd" => Ok(DemonFilesystemCommand::GetPwd),
        "10" | "cat" | "type" => Ok(DemonFilesystemCommand::Cat),
        _ => Err(AgentCommandError::UnsupportedFilesystemSubcommand { subcommand: raw }),
    }
}

fn token_subcommand(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<DemonTokenCommand, AgentCommandError> {
    let raw = info
        .sub_command
        .clone()
        .or_else(|| flat_info_string_from_extra(&info.extra, &["SubCommand"]))
        .ok_or(AgentCommandError::MissingField { field: "SubCommand" })?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "impersonate" => Ok(DemonTokenCommand::Impersonate),
        "2" | "steal" => Ok(DemonTokenCommand::Steal),
        "3" | "list" => Ok(DemonTokenCommand::List),
        "4" | "privs-list" | "privs-get" | "privs" => Ok(DemonTokenCommand::PrivsGetOrList),
        "5" | "make" => Ok(DemonTokenCommand::Make),
        "6" | "getuid" => Ok(DemonTokenCommand::GetUid),
        "7" | "revert" => Ok(DemonTokenCommand::Revert),
        "8" | "remove" => Ok(DemonTokenCommand::Remove),
        "9" | "clear" => Ok(DemonTokenCommand::Clear),
        "10" | "find" => Ok(DemonTokenCommand::FindTokens),
        _ => Err(AgentCommandError::UnsupportedTokenSubcommand { subcommand: raw }),
    }
}

pub fn socket_command(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<(u32, String), AgentCommandError> {
    let raw = info
        .command
        .clone()
        .or_else(|| flat_info_string_from_extra(&info.extra, &["Command"]))
        .ok_or(AgentCommandError::MissingField { field: "Command" })?;
    let normalized = raw.trim().to_ascii_lowercase();
    let command = match normalized.as_str() {
        "rportfwd add" => u32::from(DemonSocketCommand::ReversePortForwardAdd),
        "rportfwd list" => u32::from(DemonSocketCommand::ReversePortForwardList),
        "rportfwd remove" => u32::from(DemonSocketCommand::ReversePortForwardRemove),
        "rportfwd clear" => u32::from(DemonSocketCommand::ReversePortForwardClear),
        "socks add" | "socks list" | "socks kill" | "socks clear" => {
            u32::from(DemonSocketCommand::SocksProxyAdd)
        }
        _ => {
            return Err(AgentCommandError::UnsupportedSocketSubcommand { subcommand: raw });
        }
    };
    Ok((command, normalized))
}

fn kerberos_subcommand(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<DemonKerberosCommand, AgentCommandError> {
    let raw = info
        .command
        .clone()
        .or_else(|| flat_info_string_from_extra(&info.extra, &["Command"]))
        .ok_or(AgentCommandError::MissingField { field: "Command" })?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "luid" => Ok(DemonKerberosCommand::Luid),
        "klist" => Ok(DemonKerberosCommand::Klist),
        "purge" => Ok(DemonKerberosCommand::Purge),
        "ptt" => Ok(DemonKerberosCommand::Ptt),
        _ => Err(AgentCommandError::UnsupportedKerberosSubcommand { subcommand: raw }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
    use red_cell_common::operator::AgentTaskInfo;

    fn task_info(command: Option<&str>, sub_command: Option<&str>) -> AgentTaskInfo {
        AgentTaskInfo {
            command: command.map(str::to_owned),
            sub_command: sub_command.map(str::to_owned),
            ..AgentTaskInfo::default()
        }
    }

    #[test]
    fn filesystem_subcommand_accepts_string_alias() {
        let command = filesystem_subcommand(&task_info(None, Some("dir")))
            .expect("dir should map to filesystem dir");
        assert_eq!(command, DemonFilesystemCommand::Dir);
    }

    #[test]
    fn filesystem_subcommand_accepts_numeric_alias() {
        let command = filesystem_subcommand(&task_info(None, Some("1")))
            .expect("1 should map to filesystem dir");
        assert_eq!(command, DemonFilesystemCommand::Dir);
    }

    #[test]
    fn filesystem_subcommand_rejects_unknown_subcommand() {
        let err = filesystem_subcommand(&task_info(None, Some("bogus")))
            .expect_err("unknown filesystem subcommand should fail");
        assert!(matches!(
            err,
            AgentCommandError::UnsupportedFilesystemSubcommand { subcommand }
            if subcommand == "bogus"
        ));
    }

    #[test]
    fn proc_subcommand_accepts_string_alias() {
        let command =
            proc_subcommand(&task_info(None, Some("modules"))).expect("modules should parse");
        assert_eq!(command, DemonProcessCommand::Modules);
    }

    #[test]
    fn proc_subcommand_accepts_numeric_alias() {
        let command = proc_subcommand(&task_info(None, Some("2"))).expect("2 should parse");
        assert_eq!(command, DemonProcessCommand::Modules);
    }

    #[test]
    fn proc_subcommand_rejects_unknown_subcommand() {
        let err =
            proc_subcommand(&task_info(None, Some("bogus"))).expect_err("unknown proc should fail");
        assert!(matches!(
            err,
            AgentCommandError::UnsupportedProcessSubcommand { subcommand }
            if subcommand == "bogus"
        ));
    }

    #[test]
    fn token_subcommand_accepts_string_alias() {
        let command = token_subcommand(&task_info(None, Some("impersonate")))
            .expect("impersonate should parse");
        assert_eq!(command, DemonTokenCommand::Impersonate);
    }

    #[test]
    fn token_subcommand_accepts_numeric_alias() {
        let command = token_subcommand(&task_info(None, Some("1"))).expect("1 should parse");
        assert_eq!(command, DemonTokenCommand::Impersonate);
    }

    #[test]
    fn token_subcommand_rejects_unknown_subcommand() {
        let err = token_subcommand(&task_info(None, Some("bogus")))
            .expect_err("unknown token subcommand should fail");
        assert!(matches!(
            err,
            AgentCommandError::UnsupportedTokenSubcommand { subcommand }
            if subcommand == "bogus"
        ));
    }

    #[test]
    fn socket_command_accepts_reverse_port_forward_alias() {
        let (command, normalized) =
            socket_command(&task_info(Some("rportfwd add"), None)).expect("rportfwd add parses");
        assert_eq!(command, u32::from(DemonSocketCommand::ReversePortForwardAdd));
        assert_eq!(normalized, "rportfwd add");
    }

    #[test]
    fn socket_command_accepts_socks_alias() {
        let (command, normalized) =
            socket_command(&task_info(Some("socks list"), None)).expect("socks list parses");
        assert_eq!(command, u32::from(DemonSocketCommand::SocksProxyAdd));
        assert_eq!(normalized, "socks list");
    }

    #[test]
    fn socket_command_rejects_unknown_subcommand() {
        let err = socket_command(&task_info(Some("bogus"), None))
            .expect_err("unknown socket subcommand should fail");
        assert!(matches!(
            err,
            AgentCommandError::UnsupportedSocketSubcommand { subcommand }
            if subcommand == "bogus"
        ));
    }

    #[test]
    fn kerberos_subcommand_accepts_string_alias() {
        let command =
            kerberos_subcommand(&task_info(Some("luid"), None)).expect("luid should parse");
        assert_eq!(command, DemonKerberosCommand::Luid);
    }

    #[test]
    fn kerberos_subcommand_rejects_unknown_subcommand() {
        let err = kerberos_subcommand(&task_info(Some("bogus"), None))
            .expect_err("unknown kerberos subcommand should fail");
        assert!(matches!(
            err,
            AgentCommandError::UnsupportedKerberosSubcommand { subcommand }
            if subcommand == "bogus"
        ));
    }
    // ── 字节布局断言辅助 ─────────────────────────────────────────────────────
    //
    // 下面四个函数是独立于生产代码的“参照实现”：只按协议定义拼字节，
    // 不复用 payload.rs / helpers.rs 的写函数，避免测试与实现同错。

    fn le32(value: u32) -> Vec<u8> {
        value.to_le_bytes().to_vec()
    }

    fn utf16z(value: &str) -> Vec<u8> {
        let mut bytes: Vec<u8> = value.encode_utf16().flat_map(u16::to_le_bytes).collect();
        // Demon 侧按 C 字符串读取，长度字段包含结尾两个零字节。
        bytes.extend_from_slice(&[0, 0]);
        bytes
    }

    fn len_prefixed(value: &[u8]) -> Vec<u8> {
        let mut bytes = (value.len() as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(value);
        bytes
    }

    fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }

    fn b64(value: impl AsRef<[u8]>) -> String {
        BASE64_STANDARD.encode(value)
    }

    fn with_extras(pairs: &[(&str, &str)]) -> AgentTaskInfo {
        let mut info = AgentTaskInfo::default();
        for (key, value) in pairs {
            info.extra.insert((*key).to_owned(), serde_json::Value::String((*value).to_owned()));
        }
        info
    }

    fn fs_task(sub_command: &str, arguments: &str) -> AgentTaskInfo {
        AgentTaskInfo {
            sub_command: Some(sub_command.to_owned()),
            arguments: Some(arguments.to_owned()),
            ..AgentTaskInfo::default()
        }
    }

    fn proc_task(sub_command: &str, arguments: &str) -> AgentTaskInfo {
        AgentTaskInfo {
            sub_command: Some(sub_command.to_owned()),
            arguments: Some(arguments.to_owned()),
            ..AgentTaskInfo::default()
        }
    }

    fn token_task(sub_command: &str, arguments: Option<&str>) -> AgentTaskInfo {
        AgentTaskInfo {
            sub_command: Some(sub_command.to_owned()),
            arguments: arguments.map(str::to_owned),
            ..AgentTaskInfo::default()
        }
    }

    fn socket_task(command: &str, pairs: &[(&str, &str)]) -> AgentTaskInfo {
        let mut info = with_extras(pairs);
        info.command = Some(command.to_owned());
        info
    }

    fn kerberos_task(command: &str, pairs: &[(&str, &str)]) -> AgentTaskInfo {
        let mut info = with_extras(pairs);
        info.command = Some(command.to_owned());
        info
    }

    // ── 进程列表 ─────────────────────────────────────────────────────────────

    #[test]
    fn proc_list_payload_defaults_to_zero() {
        // 缺省不是“进程管理器发起的枚举”，第一个 u32 为 0。
        let payload = encode_proc_list_payload(&task_info(None, None));
        assert_eq!(payload, le32(0));
    }

    #[test]
    fn proc_list_payload_sets_from_process_manager_flag() {
        let info = with_extras(&[("FromProcessManager", "true")]);
        assert_eq!(encode_proc_list_payload(&info), le32(1));

        // 字符串 "0" 与数字 0 都应归零。
        let info = with_extras(&[("FromProcessManager", "0")]);
        assert_eq!(encode_proc_list_payload(&info), le32(0));
    }

    // ── 文件系统 ─────────────────────────────────────────────────────────────

    #[test]
    fn fs_cd_payload_encodes_path_as_utf16le_with_terminator() {
        // 纯 ASCII 小样本用字面量钉死布局：长度字段是“字节数”且包含结尾 0x0000。
        let payload = encode_fs_payload(&fs_task("cd", "abc")).expect("cd payload");
        assert_eq!(
            payload,
            vec![
                4, 0, 0, 0, // 子命令 Cd
                8, 0, 0, 0, // UTF-16LE 字节长度：3 个字符 × 2 + 终止符 2
                0x61, 0, // 'a'
                0x62, 0, // 'b'
                0x63, 0, // 'c'
                0, 0, // 终止符
            ]
        );
    }

    #[test]
    fn fs_dir_payload_encodes_eight_field_layout() {
        // Arguments 固定 8 段：路径;递归;子目录;显示隐藏;过滤开关;通配;输出路径;附加过滤
        let args = r"C:\Windows;1;0;1;0;*.dll;D:\dump;skip";
        let payload = encode_fs_payload(&fs_task("dir", args)).expect("dir payload");
        let expected = cat(&[
            le32(1),
            le32(0),
            len_prefixed(&utf16z(r"C:\Windows")),
            le32(1),
            le32(0),
            le32(1),
            le32(0),
            len_prefixed(&utf16z("*.dll")),
            len_prefixed(&utf16z(r"D:\dump")),
            len_prefixed(&utf16z("skip")),
        ]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn fs_dir_rejects_wrong_segment_count() {
        let err = encode_fs_payload(&fs_task("dir", "only;three;parts")).expect_err("must reject");
        assert!(matches!(err, AgentCommandError::MissingField { field: "Arguments" }));
    }

    #[test]
    fn fs_download_and_cat_share_base64_utf16_path_layout() {
        let path = r"C:\中文.txt";
        let encoded = b64(path);
        let expected = cat(&[le32(2), len_prefixed(&utf16z(path))]);
        assert_eq!(encode_fs_payload(&fs_task("download", &encoded)).expect("download"), expected);

        let expected = cat(&[le32(10), len_prefixed(&utf16z(path))]);
        assert_eq!(encode_fs_payload(&fs_task("cat", &encoded)).expect("cat"), expected);
    }

    #[test]
    fn fs_download_and_copy_accept_plain_utf8_fields_without_base64() {
        let mut dl = with_extras(&[("Path", r"C:\中文\a.bin")]);
        dl.sub_command = Some("download".to_owned());
        assert_eq!(
            encode_fs_payload(&dl).expect("plain download"),
            cat(&[le32(2), len_prefixed(&utf16z(r"C:\中文\a.bin"))])
        );

        let mut cp = with_extras(&[("From", r"C:\src.txt"), ("To", r"D:\dst.txt")]);
        cp.sub_command = Some("copy".to_owned());
        assert_eq!(
            encode_fs_payload(&cp).expect("plain copy"),
            cat(&[
                le32(7),
                len_prefixed(&utf16z(r"C:\src.txt")),
                len_prefixed(&utf16z(r"D:\dst.txt"))
            ])
        );
    }

    #[test]
    fn proc_create_accepts_plain_command_without_base64() {
        let mut info = with_extras(&[("Command", "cmd.exe /c echo 你好")]);
        info.sub_command = Some("create".to_owned());
        info.extra.insert("Piped".to_owned(), serde_json::Value::Bool(false));
        let payload = encode_proc_command_payload(&info).expect("plain proc create");
        let expected = cat(&[
            le32(4),
            le32(0),
            len_prefixed(&utf16z(WINDOWS_CMD_EXE_PATH)),
            len_prefixed(&utf16z("/c echo 你好")),
            le32(0),
            le32(1),
        ]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn proc_create_accepts_deserialized_json_command_field() {
        // 复现前端 `agent_task` JSON 反序列化路径：`"Command"` 会落到 `info.command`，
        // 而不是 `info.extra["Command"]`，同时命令名恰好是 `kill` 时绝不能误判成停机。
        let info: red_cell_common::operator::AgentTaskInfo =
            serde_json::from_value(serde_json::json!({
                "TaskID": "00000001",
                "CommandID": "4112",
                "CommandLine": "kill",
                "DemonID": "11223344",
                "SubCommand": "create",
                "Command": "kill",
                "Program": WINDOWS_CMD_EXE_PATH,
                "Piped": true,
            }))
            .expect("deserialize frontend agent_task json");
        assert_eq!(info.command.as_deref(), Some("kill"));
        assert!(!super::super::is_exit_command(&info));

        let payload = encode_proc_command_payload(&info).expect("deserialized proc create");
        let expected = cat(&[
            le32(4),
            le32(0),
            len_prefixed(&utf16z(WINDOWS_CMD_EXE_PATH)),
            len_prefixed(&utf16z("/c kill")),
            le32(1),
            le32(1),
        ]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn fs_cd_remove_mkdir_encode_plain_path() {
        // 这三个子命令的 Arguments 是明文路径，不做 base64。
        for (subcommand, id) in [("cd", 4u32), ("remove", 5), ("mkdir", 6)] {
            let payload =
                encode_fs_payload(&fs_task(subcommand, r"C:\tmp")).expect("plain path payload");
            assert_eq!(payload, cat(&[le32(id), len_prefixed(&utf16z(r"C:\tmp"))]));
        }
    }

    #[test]
    fn fs_copy_and_move_encode_two_base64_paths() {
        let from = r"C:\from.txt";
        let to = r"D:\to.txt";
        let args = format!("{};{}", b64(from), b64(to));
        let expected_tail = cat(&[len_prefixed(&utf16z(from)), len_prefixed(&utf16z(to))]);

        let expected = cat(&[le32(7), expected_tail.clone()]);
        assert_eq!(encode_fs_payload(&fs_task("copy", &args)).expect("copy"), expected);

        let expected = cat(&[le32(8), expected_tail]);
        assert_eq!(encode_fs_payload(&fs_task("move", &args)).expect("move"), expected);
    }

    #[test]
    fn fs_upload_encodes_remote_path_and_memfile_id() {
        // 上传的 Arguments 是“远端路径;文件内容”，编码器只取第一段；
        // 文件内容另走分块任务，这里断言载荷尾部是 MemFileId。
        let remote = r"C:\remote.bin";
        let args = format!("{};{}", b64(remote), b64("ignored"));
        // 上传分支先解析子命令，必须显式给 upload，否则会先报 MissingField{SubCommand}。
        let mut info = with_extras(&[("MemFileId", "42")]);
        info.sub_command = Some("upload".to_owned());
        info.arguments = Some(args);

        let payload = encode_fs_payload(&info).expect("upload payload");
        assert_eq!(payload, cat(&[le32(3), len_prefixed(&utf16z(remote)), le32(42)]));
    }

    #[test]
    fn fs_getpwd_payload_is_subcommand_only() {
        let payload = encode_fs_payload(&fs_task("pwd", "")).expect("pwd payload");
        assert_eq!(payload, le32(9));
    }

    // ── 进程操作 ─────────────────────────────────────────────────────────────

    #[test]
    fn proc_kill_and_modules_encode_pid() {
        for (subcommand, id) in [("kill", 7u32), ("modules", 2)] {
            let payload =
                encode_proc_command_payload(&proc_task(subcommand, "4242")).expect("pid payload");
            assert_eq!(payload, cat(&[le32(id), le32(4242)]));
        }
    }

    #[test]
    fn proc_create_encodes_state_program_args_and_flags() {
        // 第 4 段是明文程序名，只有第 5 段参数列表走 base64。
        let args = format!("1;true;0;cmd.exe;{}", b64("/c whoami"));
        let payload = encode_proc_command_payload(&proc_task("create", &args)).expect("create");
        let expected = cat(&[
            le32(4),
            le32(1),
            len_prefixed(&utf16z("cmd.exe")),
            len_prefixed(&utf16z("/c whoami")),
            le32(0),
            le32(1),
        ]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn proc_create_empty_program_uses_zero_length_not_terminator() {
        // 空程序名必须写 0 长度，Demon 才会把 Process 置空；
        // 若误写成 encode_utf16("") 的 [0x00,0x00]，长度会变成 2。
        let args = "0;0;0;;";
        let payload = encode_proc_command_payload(&proc_task("create", args)).expect("create");
        let expected = cat(&[le32(4), le32(0), le32(0), le32(2), vec![0, 0], le32(0), le32(0)]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn proc_grep_encodes_utf16_pattern() {
        let payload = encode_proc_command_payload(&proc_task("grep", "lsass")).expect("grep");
        assert_eq!(payload, cat(&[le32(3), len_prefixed(&utf16z("lsass"))]));
    }

    #[test]
    fn proc_memory_encodes_pid_and_protection_flag() {
        // PAGE_EXECUTE_READWRITE = 0x40，见 WinNT.h 内存保护常量。
        let payload =
            encode_proc_command_payload(&proc_task("memory", "4242 PAGE_EXECUTE_READWRITE"))
                .expect("memory");
        assert_eq!(payload, cat(&[le32(6), le32(4242), le32(0x40)]));
    }
    // ── 令牌操作 ─────────────────────────────────────────────────────────────

    #[test]
    fn token_impersonate_and_remove_encode_token_id() {
        for (subcommand, id) in [("impersonate", 1u32), ("remove", 8)] {
            let payload =
                encode_token_payload(&token_task(subcommand, Some("7"))).expect("token id");
            assert_eq!(payload, cat(&[le32(id), le32(7)]));
        }
    }

    #[test]
    fn token_steal_encodes_pid_and_hex_handle() {
        let payload =
            encode_token_payload(&token_task("steal", Some("4242;0x1A2B"))).expect("steal payload");
        assert_eq!(payload, cat(&[le32(2), le32(4242), le32(0x1A2B)]));
    }

    #[test]
    fn token_stateless_subcommands_are_subcommand_only() {
        // 这五个子命令只带一个 u32 子命令号，后面没有参数段。
        for (subcommand, id) in
            [("list", 3u32), ("getuid", 6), ("revert", 7), ("clear", 9), ("find", 10)]
        {
            let payload =
                encode_token_payload(&token_task(subcommand, None)).expect("stateless token");
            assert_eq!(payload, le32(id));
        }
    }

    #[test]
    fn token_privs_list_sets_list_flag() {
        // privs-list 走“列表”分支：子命令 4，后跟标志 1，不带特权名。
        let payload = encode_token_payload(&token_task("privs-list", None)).expect("privs list");
        assert_eq!(payload, cat(&[le32(4), le32(1)]));

        // 数字别名 "4" 同样按列表处理。
        let payload = encode_token_payload(&token_task("4", None)).expect("numeric alias");
        assert_eq!(payload, cat(&[le32(4), le32(1)]));
    }

    #[test]
    fn token_privs_get_writes_raw_utf8_privilege_name() {
        // 现状钉死：privs-get 的特权名是原始 UTF-8，不是 UTF-16。
        // Demon 侧按单字节字符串读取这一段，改成 UTF-16 会破坏协议兼容。
        let name = "SeDebugPrivilege";
        let payload =
            encode_token_payload(&token_task("privs-get", Some(name))).expect("privs get");
        assert_eq!(payload, cat(&[le32(4), le32(0), len_prefixed(name.as_bytes())]));
    }

    #[test]
    fn token_make_encodes_utf16_credentials_and_logon_type() {
        let args = format!("{};{};{};2", b64("CONTOSO"), b64("alice"), b64("P@ssw0rd"));
        let payload = encode_token_payload(&token_task("make", Some(&args))).expect("make");
        let expected = cat(&[
            le32(5),
            len_prefixed(&utf16z("CONTOSO")),
            len_prefixed(&utf16z("alice")),
            len_prefixed(&utf16z("P@ssw0rd")),
            le32(2),
        ]);
        assert_eq!(payload, expected);
    }

    // ── 套接字 / 反向端口转发 ────────────────────────────────────────────────

    #[test]
    fn socket_rportfwd_add_encodes_both_endpoints() {
        // Params 固定四段：监听地址;监听端口;回连地址;回连端口
        let info = socket_task("rportfwd add", &[("Params", "127.0.0.1;4444;10.0.0.5;5555")]);
        let payload = encode_socket_payload(&info).expect("rportfwd add");
        let expected = cat(&[
            le32(0),
            le32(0x0100_007F), // 127.0.0.1 按地址字节序打包
            le32(4444),
            le32(0x0500_000A), // 10.0.0.5
            le32(5555),
        ]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn socket_rportfwd_remove_encodes_hex_socket_id() {
        let info = socket_task("rportfwd remove", &[("Params", "0x1A2B")]);
        let payload = encode_socket_payload(&info).expect("rportfwd remove");
        assert_eq!(payload, cat(&[le32(4), le32(0x1A2B)]));
    }

    #[test]
    fn socket_list_and_clear_are_subcommand_only() {
        let payload =
            encode_socket_payload(&socket_task("rportfwd list", &[])).expect("rportfwd list");
        assert_eq!(payload, le32(2));

        let payload =
            encode_socket_payload(&socket_task("rportfwd clear", &[])).expect("rportfwd clear");
        assert_eq!(payload, le32(3));
    }

    #[test]
    fn socket_socks_aliases_all_map_to_socks_proxy_add() {
        // 四个 socks 别名在解析层都归一到 SOCKS 代理新增（0x05），
        // 并保留归一化后的原字符串，交由上层分流。
        for alias in ["socks add", "socks list", "socks kill", "socks clear"] {
            let (command, normalized) =
                socket_command(&task_info(Some(alias), None)).expect("socks alias parses");
            assert_eq!(command, 5);
            assert_eq!(normalized, alias);
        }
    }

    #[test]
    fn encode_socket_payload_rejects_socks_aliases() {
        // 现状钉死：socks 四个别名由 agents.rs 的 handle_teamserver_socket_task
        // 提前拦截，不会流到编码器；编码器本身只认反向端口转发。
        let info = socket_task("socks add", &[("Params", "127.0.0.1;1080")]);
        let err = encode_socket_payload(&info).expect_err("socks must be rejected here");
        assert!(matches!(
            err,
            AgentCommandError::UnsupportedSocketSubcommand { subcommand }
            if subcommand == "socks add"
        ));
    }

    // ── Kerberos ────────────────────────────────────────────────────────────

    #[test]
    fn kerberos_luid_is_subcommand_only() {
        let payload = encode_kerberos_payload(&kerberos_task("luid", &[])).expect("kerberos luid");
        assert_eq!(payload, le32(0));
    }

    #[test]
    fn kerberos_klist_all_uses_zero_luid_flag() {
        let info = kerberos_task("klist", &[("Argument1", "/all")]);
        let payload = encode_kerberos_payload(&info).expect("klist all");
        assert_eq!(payload, cat(&[le32(1), le32(0)]));
    }

    #[test]
    fn kerberos_klist_luid_appends_luid() {
        let info = kerberos_task("klist", &[("Argument1", "/luid"), ("Argument2", "0x1234")]);
        let payload = encode_kerberos_payload(&info).expect("klist luid");
        assert_eq!(payload, cat(&[le32(1), le32(1), le32(0x1234)]));
    }

    #[test]
    fn kerberos_purge_encodes_luid() {
        let info = kerberos_task("purge", &[("Argument", "0x00010002")]);
        let payload = encode_kerberos_payload(&info).expect("purge");
        assert_eq!(payload, cat(&[le32(2), le32(0x0001_0002)]));
    }

    #[test]
    fn kerberos_ptt_encodes_ticket_and_luid() {
        let ticket: &[u8] = b"\x76\x82\x01\x00kirbi";
        let ticket_b64 = b64(ticket);
        let info = kerberos_task("ptt", &[("Ticket", &ticket_b64), ("Luid", "0x99")]);
        let payload = encode_kerberos_payload(&info).expect("ptt");
        assert_eq!(payload, cat(&[le32(3), len_prefixed(ticket), le32(0x99)]));
    }

    // ── Shellcode 注入 ──────────────────────────────────────────────────────

    #[test]
    fn inject_shellcode_inject_encodes_pid() {
        let shellcode: &[u8] = b"\x90\x90\xc3";
        let argument: &[u8] = b"\x01\x02";
        let binary_b64 = b64(shellcode);
        let argument_b64 = b64(argument);
        let info = with_extras(&[
            ("Way", "inject"),
            ("Technique", "createremotethread"),
            ("Arch", "x64"),
            ("Binary", &binary_b64),
            ("Argument", &argument_b64),
            ("PID", "4242"),
        ]);
        let payload = encode_inject_shellcode_payload(&info).expect("inject shellcode");
        let expected = cat(&[
            le32(1),
            le32(1),
            le32(1),
            len_prefixed(shellcode),
            len_prefixed(argument),
            le32(4242),
        ]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn inject_shellcode_spawn_omits_pid() {
        let shellcode: &[u8] = b"\xcc";
        let binary_b64 = b64(shellcode);
        let info = with_extras(&[
            ("Way", "spawn"),
            ("Technique", "default"),
            ("Arch", "x86"),
            ("Binary", &binary_b64),
        ]);
        let payload = encode_inject_shellcode_payload(&info).expect("spawn shellcode");
        // Spawn 分支不写 PID；Argument 缺省为空，长度字段为 0。
        let expected = cat(&[le32(0), le32(0), le32(0), len_prefixed(shellcode), le32(0)]);
        assert_eq!(payload, expected);
    }

    // ── DLL 注入 ────────────────────────────────────────────────────────────

    #[test]
    fn inject_dll_defaults_technique_to_zero() {
        let loader: &[u8] = b"MZ-loader";
        let binary: &[u8] = b"MZ-payload";
        let loader_b64 = b64(loader);
        let binary_b64 = b64(binary);
        let info =
            with_extras(&[("PID", "4242"), ("DllLoader", &loader_b64), ("Binary", &binary_b64)]);
        let payload = encode_inject_dll_payload(&info).expect("inject dll");
        let expected =
            cat(&[le32(0), le32(4242), len_prefixed(loader), len_prefixed(binary), le32(0)]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn inject_dll_honours_explicit_technique_and_arguments() {
        let loader_b64 = b64(b"loader");
        let binary_b64 = b64(b"payload");
        let argument_b64 = b64(b"--flag");
        let info = with_extras(&[
            ("Technique", "2"),
            ("PID", "7"),
            ("Loader", &loader_b64),
            ("Binary", &binary_b64),
            ("Arguments", &argument_b64),
        ]);
        let payload = encode_inject_dll_payload(&info).expect("inject dll");
        let expected = cat(&[
            le32(2),
            le32(7),
            len_prefixed(b"loader"),
            len_prefixed(b"payload"),
            len_prefixed(b"--flag"),
        ]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn spawn_dll_omits_technique_and_pid() {
        let loader_b64 = b64(b"loader");
        let binary_b64 = b64(b"payload");
        let info = with_extras(&[("DllLoader", &loader_b64), ("Binary", &binary_b64)]);
        let payload = encode_spawn_dll_payload(&info).expect("spawn dll");
        let expected = cat(&[len_prefixed(b"loader"), len_prefixed(b"payload"), le32(0)]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn format_shell_args_supports_cmd_powershell_and_posix_shells() {
        assert_eq!(
            format_shell_args_for_program(WINDOWS_CMD_EXE_PATH, "whoami /all"),
            "/c whoami /all"
        );
        assert_eq!(
            format_shell_args_for_program(
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                "Get-Process | Select-Object -First 3",
            ),
            "-NoProfile -NonInteractive -Command Get-Process | Select-Object -First 3"
        );
        assert_eq!(
            format_shell_args_for_program("pwsh.exe", "-NoProfile -Command $PSVersionTable"),
            "-NoProfile -Command $PSVersionTable"
        );
        assert_eq!(
            format_shell_args_for_program("/bin/bash", "id && uname -a"),
            "-c id && uname -a"
        );
        assert_eq!(format_shell_args_for_program("/bin/sh", "-c id"), "-c id");
        assert_eq!(format_shell_args_for_program("notepad.exe", "notes.txt"), "notes.txt");
    }
}
