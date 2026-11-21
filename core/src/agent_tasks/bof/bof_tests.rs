use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use red_cell_common::demon::DemonCommand;
use serde_json::Value;

use super::super::command_enc::build_jobs;
use super::*;
use crate::UPLOAD_MEMFILE_CHUNK_BYTES;

/// 造一条 20 号任务；`extra` 覆盖或补充默认字段。
fn bof_task(bof: &[u8], extra: &[(&str, Value)]) -> AgentTaskInfo {
    let mut map = std::collections::BTreeMap::new();
    map.insert(BOF_FILE_FIELD.to_owned(), Value::String(BASE64_STANDARD.encode(bof)));
    for (key, value) in extra {
        map.insert((*key).to_owned(), value.clone());
    }
    AgentTaskInfo {
        task_id: "2F".to_owned(),
        command_line: "inline-execute".to_owned(),
        demon_id: "DEADBEEF".to_owned(),
        command_id: u32::from(DemonCommand::CommandInlineExecute).to_string(),
        extra: map,
        ..AgentTaskInfo::default()
    }
}

/// 从执行 job 的正文里取四段字段。
fn inline_fields(payload: &[u8]) -> (String, u32, u32, u32) {
    let name_len = u32::from_le_bytes(payload[0..4].try_into().unwrap()) as usize;
    let name = String::from_utf8(payload[4..4 + name_len].to_vec()).unwrap();
    let mut offset = 4 + name_len;
    let bof_id = u32::from_le_bytes(payload[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let params_id = u32::from_le_bytes(payload[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let flags = u32::from_le_bytes(payload[offset..offset + 4].try_into().unwrap());
    (name, bof_id, params_id, flags)
}

fn memfile_id(job: &Job) -> u32 {
    u32::from_le_bytes(job.payload[0..4].try_into().unwrap())
}

#[test]
fn bof_is_chunked_then_inline_execute_is_appended() {
    let bof = vec![0x4D; UPLOAD_MEMFILE_CHUNK_BYTES + 16];
    let jobs = build_bof_jobs(&bof_task(&bof, &[]), 0x2F, "2026-11-21T00:00:00Z", "op")
        .expect("bof should encode");

    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[0].command, u32::from(DemonCommand::CommandMemFile));
    assert_eq!(jobs[1].command, u32::from(DemonCommand::CommandMemFile));
    assert_eq!(jobs[2].command, u32::from(DemonCommand::CommandInlineExecute));
    assert_eq!(jobs[2].request_id, 0x2F);
    assert_eq!(memfile_id(&jobs[0]), memfile_id(&jobs[1]));
    assert_eq!(
        u64::from_le_bytes(jobs[0].payload[4..12].try_into().unwrap()),
        u64::try_from(bof.len()).unwrap()
    );

    let (name, bof_id, _params_id, flags) = inline_fields(&jobs[2].payload);
    assert_eq!(name, DEFAULT_BOF_FUNCTION);
    assert_eq!(bof_id, memfile_id(&jobs[0]));
    assert_eq!(flags, BOF_FLAGS_AGENT_DEFAULT);
    assert_eq!(jobs[2].payload.len(), 4 + name.len() + 12);
}

#[test]
fn params_are_uploaded_before_the_execute_job() {
    let extra = [(BOF_PARAMS_FIELD, Value::String(BASE64_STANDARD.encode(b"arg-bytes")))];
    let jobs = build_bof_jobs(&bof_task(b"\x4D\x5A", &extra), 7, "t", "op").unwrap();

    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[1].command, u32::from(DemonCommand::CommandMemFile));
    let params_chunk_id = memfile_id(&jobs[1]);
    assert_ne!(params_chunk_id, memfile_id(&jobs[0]));
    let (_, _, params_id, _) = inline_fields(&jobs[2].payload);
    assert_eq!(params_id, params_chunk_id);
    assert_eq!(
        u64::from_le_bytes(jobs[1].payload[4..12].try_into().unwrap()),
        u64::try_from(b"arg-bytes".len()).unwrap()
    );
}

#[test]
fn empty_params_and_custom_function_are_accepted() {
    let extra = [
        (BOF_PARAMS_FIELD, Value::String(String::new())),
        (BOF_FUNCTION_FIELD, Value::String("  entry  ".to_owned())),
        (BOF_FLAGS_FIELD, Value::String("1".to_owned())),
    ];
    let jobs = build_bof_jobs(&bof_task(b"\x4D\x5A", &extra), 1, "t", "op").unwrap();

    assert_eq!(jobs.len(), 2, "空参数块不应额外发 memfile");
    let (name, _, _, flags) = inline_fields(&jobs[1].payload);
    assert_eq!(name, "entry");
    assert_eq!(flags, 1);
}

#[test]
fn numeric_flags_are_accepted() {
    let extra = [(BOF_FLAGS_FIELD, Value::Number(0.into()))];
    let jobs = build_bof_jobs(&bof_task(b"\x4D\x5A", &extra), 1, "t", "op").unwrap();
    assert_eq!(inline_fields(&jobs[1].payload).3, 0);
}

#[test]
fn build_jobs_routes_command_20_to_the_bof_builder() {
    let jobs = build_jobs(&bof_task(b"\x4D\x5A", &[]), "op").unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[1].command, u32::from(DemonCommand::CommandInlineExecute));
    assert_eq!(jobs[1].request_id, 0x2F);
}

#[test]
fn invalid_requests_are_rejected() {
    let cases: [(&str, Value, &str); 5] = [
        ("", Value::String(String::new()), "empty BOF"),
        ("", Value::String("!!!not-base64!!!".to_owned()), "base64"),
        ("BofFlags", Value::String("3".to_owned()), "flags"),
        ("BofFlags", Value::String("sync".to_owned()), "flags"),
        (BOF_FUNCTION_FIELD, Value::String("   ".to_owned()), "function"),
    ];
    for (key, value, label) in cases {
        let mut info = bof_task(b"\x4D\x5A", &[]);
        if key.is_empty() {
            info.extra.insert(BOF_FILE_FIELD.to_owned(), value);
        } else {
            info.extra.insert(key.to_owned(), value);
        }
        assert!(build_bof_jobs(&info, 1, "t", "op").is_err(), "{label} 应被拒绝");
    }
}

#[test]
fn missing_bof_field_is_rejected() {
    let mut info = bof_task(b"\x4D\x5A", &[]);
    info.extra.remove(BOF_FILE_FIELD);
    assert!(matches!(
        build_bof_jobs(&info, 1, "t", "op"),
        Err(AgentCommandError::MissingField { field: "BofFileBase64" })
    ));
}

#[test]
fn oversized_bof_is_rejected() {
    let bof = vec![0x4D; BOF_MAX_PAYLOAD_BYTES + 1];
    let error = build_bof_jobs(&bof_task(&bof, &[]), 1, "t", "op").unwrap_err();
    assert!(matches!(error, AgentCommandError::InvalidBofRequest { .. }));
}
