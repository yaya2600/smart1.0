//! Upload-chunking logic: splits large file uploads into MemFile chunks
//! followed by a final filesystem upload job.

use red_cell_common::demon::{DemonCommand, DemonFilesystemCommand};

use super::AgentCommandError;
use super::command_enc::{
    encode_utf16, random_u32, required_string, write_len_prefixed_bytes, write_u32, write_u64,
};
use crate::{Job, UPLOAD_MEMFILE_CHUNK_BYTES};

/// 直接按原始字节序列构造 MemFile 分块 + `CommandFs/Upload` 任务序列（零 Base64）。
pub fn build_upload_jobs_from_bytes(
    remote_path: &str,
    content: &[u8],
    task_id: &str,
    created_at: &str,
    operator: &str,
    command_line: &str,
) -> Result<Vec<Job>, AgentCommandError> {
    let memfile_id = random_u32();
    let request_id = random_u32();
    let mut jobs = Vec::new();
    for chunk in content.chunks(UPLOAD_MEMFILE_CHUNK_BYTES) {
        jobs.push(build_memfile_chunk_job(
            memfile_id,
            content.len() as u64,
            chunk,
            task_id,
            created_at,
            operator,
            command_line,
        )?);
    }
    jobs.push(build_upload_final_job(
        memfile_id,
        remote_path,
        request_id,
        task_id,
        created_at,
        operator,
        command_line,
    )?);
    Ok(jobs)
}

/// Build the sequence of jobs needed to upload a file to an agent.
///
/// Large uploads are split into `UPLOAD_MEMFILE_CHUNK_BYTES`-sized MemFile
/// chunks, followed by a final filesystem-upload job that references the same
/// `memfile_id`.
pub fn build_upload_jobs(
    info: &red_cell_common::operator::AgentTaskInfo,
    request_id: u32,
    created_at: &str,
    operator: &str,
) -> Result<Vec<Job>, AgentCommandError> {
    let remote_path = upload_remote_path(info)?;
    let content = upload_content(info)?;
    let memfile_id = random_u32();
    let mut jobs = Vec::new();

    for chunk in content.chunks(UPLOAD_MEMFILE_CHUNK_BYTES) {
        jobs.push(build_memfile_chunk_job(
            memfile_id,
            content.len() as u64,
            chunk,
            &info.task_id,
            created_at,
            operator,
            &info.command_line,
        )?);
    }

    jobs.push(build_upload_final_job(
        memfile_id,
        &remote_path,
        request_id,
        &info.task_id,
        created_at,
        operator,
        &info.command_line,
    )?);

    Ok(jobs)
}

/// 构造一个 MemFile 分块任务。
///
/// 流式上传（`POST /upload/init` 系列端点）按块调用本函数，因此这里不持有
/// 整份文件内容，只借用当前 4 MiB 切片。`total_size` 必须始终是文件总长，
/// agent 依赖它校验分块是否收齐。
#[allow(clippy::too_many_arguments)]
pub fn build_memfile_chunk_job(
    memfile_id: u32,
    total_size: u64,
    chunk: &[u8],
    task_id: &str,
    created_at: &str,
    operator: &str,
    command_line: &str,
) -> Result<Job, AgentCommandError> {
    let mut payload = Vec::with_capacity(chunk.len() + 16);
    write_u32(&mut payload, memfile_id);
    write_u64(&mut payload, total_size);
    write_len_prefixed_bytes(&mut payload, chunk)?;
    Ok(Job {
        command: u32::from(DemonCommand::CommandMemFile),
        request_id: random_u32(),
        payload,
        command_line: command_line.to_owned(),
        task_id: task_id.to_owned(),
        created_at: created_at.to_owned(),
        operator: operator.to_owned(),
    })
}

/// 构造收尾的 `CommandFs / Upload` 任务。
///
/// 该任务必须排在所有 MemFile 分块之后，agent 收到后才会把内存中的
/// MemFile 落盘到 `remote_path`。
#[allow(clippy::too_many_arguments)]
pub fn build_upload_final_job(
    memfile_id: u32,
    remote_path: &str,
    request_id: u32,
    task_id: &str,
    created_at: &str,
    operator: &str,
    command_line: &str,
) -> Result<Job, AgentCommandError> {
    let mut payload = Vec::new();
    write_u32(&mut payload, u32::from(DemonFilesystemCommand::Upload));
    write_len_prefixed_bytes(&mut payload, &encode_utf16(remote_path))?;
    write_u32(&mut payload, memfile_id);
    Ok(Job {
        command: u32::from(DemonCommand::CommandFs),
        request_id,
        payload,
        command_line: command_line.to_owned(),
        task_id: task_id.to_owned(),
        created_at: created_at.to_owned(),
        operator: operator.to_owned(),
    })
}

/// Extract the remote file path from a filesystem-upload task's arguments.
///
/// The `Arguments` field is expected to contain two base64-encoded values
/// separated by `;` — the first is the remote path.
pub fn upload_remote_path(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<String, AgentCommandError> {
    let args = required_string(info, &["Arguments"], "Arguments")?;
    let remote =
        args.split(';').next().ok_or(AgentCommandError::MissingField { field: "Arguments" })?;
    let remote = decode_base64_field("Arguments[0]", remote)?;
    Ok(String::from_utf8_lossy(&remote).into_owned())
}

/// Extract the file content from a filesystem-upload task's arguments.
///
/// The `Arguments` field is expected to contain two base64-encoded values
/// separated by `;` — the second is the file content.
pub fn upload_content(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let args = required_string(info, &["Arguments"], "Arguments")?;
    let mut parts = args.splitn(2, ';');
    let _remote = parts.next().ok_or(AgentCommandError::MissingField { field: "Arguments" })?;
    let content = parts.next().ok_or(AgentCommandError::MissingField { field: "Arguments" })?;
    decode_base64_field("Arguments[1]", content)
}

/// Decode a base64-encoded field value.
fn decode_base64_field(field: &str, value: &str) -> Result<Vec<u8>, AgentCommandError> {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

    BASE64_STANDARD.decode(value.trim()).map_err(|error| AgentCommandError::InvalidBase64Field {
        field: field.to_owned(),
        message: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
    use red_cell_common::demon::{DemonCommand, DemonFilesystemCommand};
    use red_cell_common::operator::AgentTaskInfo;

    use super::super::command_enc::build_jobs;
    use crate::UPLOAD_MEMFILE_CHUNK_BYTES;

    #[test]
    fn build_jobs_splits_upload_into_memfile_chunks_and_final_fs_job() {
        let content = vec![0x41; UPLOAD_MEMFILE_CHUNK_BYTES + 16];
        let jobs = build_jobs(
            &AgentTaskInfo {
                task_id: "2F".to_owned(),
                command_line: "upload local.bin remote.bin".to_owned(),
                demon_id: "DEADBEEF".to_owned(),
                command_id: u32::from(DemonCommand::CommandFs).to_string(),
                sub_command: Some("upload".to_owned()),
                arguments: Some(format!(
                    "{};{}",
                    BASE64_STANDARD.encode("C:\\Temp\\remote.bin"),
                    BASE64_STANDARD.encode(&content)
                )),
                ..AgentTaskInfo::default()
            },
            "",
        )
        .expect("filesystem upload should encode");

        assert_eq!(jobs.len(), 3);
        assert_eq!(jobs[0].command, u32::from(DemonCommand::CommandMemFile));
        assert_eq!(jobs[1].command, u32::from(DemonCommand::CommandMemFile));
        assert_eq!(jobs[2].command, u32::from(DemonCommand::CommandFs));
        assert_eq!(jobs[2].request_id, 0x2F);

        let memfile_id =
            u32::from_le_bytes(jobs[0].payload[0..4].try_into().expect("memfile id should exist"));
        assert_eq!(
            u64::from_le_bytes(
                jobs[0].payload[4..12].try_into().expect("memfile size should exist")
            ),
            u64::try_from(content.len()).expect("content length should fit"),
        );
        assert_eq!(
            u32::from_le_bytes(
                jobs[2].payload[0..4].try_into().expect("upload command should exist")
            ),
            u32::from(DemonFilesystemCommand::Upload)
        );
        let final_memfile_id = u32::from_le_bytes(
            jobs[2].payload[jobs[2].payload.len() - 4..]
                .try_into()
                .expect("final memfile id should exist"),
        );
        assert_eq!(memfile_id, final_memfile_id);
    }

    #[test]
    fn upload_remote_path_extracts_first_argument() {
        let info = AgentTaskInfo {
            arguments: Some(format!(
                "{};{}",
                BASE64_STANDARD.encode("C:\\Windows\\remote.txt"),
                BASE64_STANDARD.encode("file-content")
            )),
            ..AgentTaskInfo::default()
        };
        let path = super::upload_remote_path(&info).expect("should extract remote path");
        assert_eq!(path, "C:\\Windows\\remote.txt");
    }

    #[test]
    fn upload_content_extracts_second_argument() {
        let info = AgentTaskInfo {
            arguments: Some(format!(
                "{};{}",
                BASE64_STANDARD.encode("C:\\remote.bin"),
                BASE64_STANDARD.encode(b"\xDE\xAD\xBE\xEF")
            )),
            ..AgentTaskInfo::default()
        };
        let content = super::upload_content(&info).expect("should extract content");
        assert_eq!(content, b"\xDE\xAD\xBE\xEF");
    }

    #[test]
    fn build_upload_jobs_single_chunk() {
        let content = vec![0x42; 100]; // small enough for one chunk
        let jobs = super::build_upload_jobs(
            &AgentTaskInfo {
                task_id: "10".to_owned(),
                command_line: "upload small.bin remote.bin".to_owned(),
                demon_id: "DEADBEEF".to_owned(),
                command_id: u32::from(DemonCommand::CommandFs).to_string(),
                sub_command: Some("upload".to_owned()),
                arguments: Some(format!(
                    "{};{}",
                    BASE64_STANDARD.encode("C:\\remote.bin"),
                    BASE64_STANDARD.encode(&content)
                )),
                ..AgentTaskInfo::default()
            },
            0x10,
            "2026-01-01T00:00:00Z",
            "operator1",
        )
        .expect("small upload should encode");

        // One memfile chunk + one fs command
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].command, u32::from(DemonCommand::CommandMemFile));
        assert_eq!(jobs[1].command, u32::from(DemonCommand::CommandFs));
        assert_eq!(jobs[1].request_id, 0x10);
        assert_eq!(jobs[1].operator, "operator1");
    }

    #[test]
    fn upload_remote_path_missing_arguments_fails() {
        let info = AgentTaskInfo::default();
        assert!(super::upload_remote_path(&info).is_err());
    }

    #[test]
    fn upload_content_missing_second_part_fails() {
        let info = AgentTaskInfo {
            arguments: Some(BASE64_STANDARD.encode("only-one-part")),
            ..AgentTaskInfo::default()
        };
        assert!(super::upload_content(&info).is_err());
    }
}
