//! `CommandUninstall`（3010）的行为测试。
//!
//! 所有用例都把持久化路径重定向到临时目录（`TestPersistGuard`），
//! 并且测试构建里的自删除只记录意图、不启动 cmd，绝不会删除测试可执行文件。

use std::collections::HashMap;

use red_cell_common::demon::{DemonCommand, DemonPackage, PhantomPersistOp};

use super::super::persist::{
    DEFAULT_PS_MARKER, DEFAULT_RUN_VALUE_NAME, DEFAULT_SCT_NAME, DEFAULT_STARTUP_FILE_NAME,
    DEFAULT_STUB_DLL_NAME, DEFAULT_STUB_INI_NAME, ScheduledTaskScope, TestPersistGuard,
    persist_com_hijack, persist_powershell_profile, persist_registry_run_key,
    persist_scheduled_task, persist_service, persist_startup_folder,
};
use super::super::uninstall::{
    DEFAULT_DELETE_DELAY_SECONDS, DEFAULT_UNINSTALL_FLAGS, FLAG_DELETE_SELF, FLAG_EXIT_AFTER,
    FLAG_REMOVE_PERSISTENCE, UninstallOptions, build_self_delete_command, parse_uninstall_options,
};
use super::super::{DispatchResult, Response, dispatch};
use super::{
    decode_command_output_text, decode_error_text, default_persist_spec, make_test_persist_dir,
};
use crate::config::SpecterConfig;
use crate::download::DownloadTracker;
use crate::job::JobStore;
use crate::token::TokenVault;

/// 下发一条 `CommandUninstall`，复用真实 dispatch 路由。
fn dispatch_uninstall(payload: Vec<u8>) -> DispatchResult {
    let mut config = SpecterConfig::default();
    let package = DemonPackage::new(DemonCommand::CommandUninstall, 301, payload);
    dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    )
}

/// 构造 `[flags][delay]` 小端固定头（不含名称 spec）。
fn uninstall_header(flags: u32, delay_seconds: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8);
    payload.extend_from_slice(&flags.to_le_bytes());
    payload.extend_from_slice(&delay_seconds.to_le_bytes());
    payload
}

/// 构造带缺省名称 spec 的 3010 载荷：`[flags][delay][len][spec]`。
fn uninstall_payload(flags: u32, delay_seconds: u32) -> Vec<u8> {
    let mut payload = uninstall_header(flags, delay_seconds);
    let spec = default_persist_spec();
    payload.extend_from_slice(&(spec.len() as u32).to_le_bytes());
    payload.extend_from_slice(&spec);
    payload
}

/// 把 `DispatchResult` 拆成响应，断言必须带回包。
fn expect_response(result: DispatchResult) -> Response {
    match result {
        DispatchResult::Respond(response) => response,
        other => panic!("expected Respond, got {other:?}"),
    }
}

// ── 载荷解析 ─────────────────────────────────────────────────────────────

#[test]
fn parse_options_uses_defaults_for_empty_payload() {
    let options = parse_uninstall_options(&[]);
    assert_eq!(
        options,
        UninstallOptions {
            flags: DEFAULT_UNINSTALL_FLAGS,
            delay_seconds: DEFAULT_DELETE_DELAY_SECONDS,
        }
    );
}

#[test]
fn parse_options_reads_flags_and_delay() {
    let options = parse_uninstall_options(&uninstall_payload(5, 9));
    assert_eq!(options.flags, 5);
    assert_eq!(options.delay_seconds, 9);
}

#[test]
fn parse_options_clamps_delay_to_maximum() {
    let options = parse_uninstall_options(&uninstall_payload(1, 999));
    assert_eq!(options.delay_seconds, super::super::uninstall::MAX_DELETE_DELAY_SECONDS);
}

#[test]
fn parse_options_keeps_default_delay_when_second_field_missing() {
    // 只给 flags：老前端可能只发 4 字节，延迟应回退默认值而不是 0。
    let options = parse_uninstall_options(&1u32.to_le_bytes());
    assert_eq!(options.flags, 1);
    assert_eq!(options.delay_seconds, DEFAULT_DELETE_DELAY_SECONDS);
}

#[test]
fn invalid_name_spec_aborts_uninstall_without_touching_default_persistence() {
    let persist_dir = make_test_persist_dir("specter_uninstall_bad_spec");
    let _guard = TestPersistGuard::install(&persist_dir);
    persist_registry_run_key(
        red_cell_common::demon::PhantomPersistOp::Install,
        "cmd.exe /c whoami",
    )
    .expect("install registry persistence");

    let mut payload = uninstall_header(FLAG_REMOVE_PERSISTENCE, 3);
    let bad_spec = b"PSP1\x02";
    payload.extend_from_slice(&(bad_spec.len() as u32).to_le_bytes());
    payload.extend_from_slice(bad_spec);
    let result = dispatch_uninstall(payload);
    let response = expect_response(result);
    assert_eq!(response.command_id, u32::from(DemonCommand::BeaconOutput));
    let text = decode_error_text(&response.payload);
    assert!(text.contains("invalid persistence name spec"), "text: {text}");
    assert!(
        persist_dir.join("registry").join(DEFAULT_RUN_VALUE_NAME).exists(),
        "invalid spec must not fall back to deleting default-name persistence"
    );

    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn missing_name_spec_aborts_uninstall() {
    let persist_dir = make_test_persist_dir("specter_uninstall_missing_spec");
    let _guard = TestPersistGuard::install(&persist_dir);
    persist_registry_run_key(
        red_cell_common::demon::PhantomPersistOp::Install,
        "cmd.exe /c whoami",
    )
    .expect("install registry persistence");

    let result = dispatch_uninstall(uninstall_header(FLAG_REMOVE_PERSISTENCE, 3));
    let response = expect_response(result);
    assert_eq!(response.command_id, u32::from(DemonCommand::BeaconOutput));
    let text = decode_error_text(&response.payload);
    assert!(text.contains("missing persistence name spec"), "text: {text}");
    assert!(
        persist_dir.join("registry").join(DEFAULT_RUN_VALUE_NAME).exists(),
        "missing spec must not delete default-name persistence"
    );

    let _ = std::fs::remove_dir_all(&persist_dir);
}

// ── 自删除命令行 ─────────────────────────────────────────────────────────

#[test]
fn self_delete_command_waits_and_quotes_exe_path() {
    let command = build_self_delete_command(std::path::Path::new(r"C:\Temp\specter.exe"), 3);
    assert!(command.contains("ping -n 4 127.0.0.1"), "unexpected command: {command}");
    assert!(
        command.contains(r#"del /f /q "C:\Temp\specter.exe""#),
        "unexpected command: {command}"
    );
}

// ── 完整卸载流程 ─────────────────────────────────────────────────────────

#[test]
fn uninstall_removes_all_mechanisms_and_exits_after_response() {
    let persist_dir = make_test_persist_dir("specter_uninstall_all");
    let _guard = TestPersistGuard::install(&persist_dir);

    // 先装齐七种持久化，确认卸载能把七条都清掉。
    let install = PhantomPersistOp::Install;
    persist_registry_run_key(install, "cmd.exe /c whoami").expect("install registry persistence");
    persist_startup_folder(install, "cmd.exe /c whoami").expect("install startup persistence");
    persist_powershell_profile(install, "cmd.exe /c whoami").expect("install profile persistence");
    persist_scheduled_task(
        install,
        "C:\\Users\\Public\\SmartLink.exe",
        ScheduledTaskScope::CurrentUser,
    )
    .expect("install current-user scheduled task");
    persist_scheduled_task(install, "C:\\Windows\\Temp\\SmartLink.exe", ScheduledTaskScope::System)
        .expect("install SYSTEM scheduled task");
    persist_service(install, "C:\\Users\\Public\\SmartLink.exe").expect("install service");
    // stub 要求绝对路径：Explorer 的工作目录不可控。
    persist_com_hijack(
        install,
        r"C:\Windows\System32\cmd.exe /c whoami",
        b"MZ\x90\x00TEST-COM-STUB",
    )
    .expect("install COM hijack");

    let result = dispatch_uninstall(uninstall_payload(
        FLAG_REMOVE_PERSISTENCE | FLAG_DELETE_SELF | FLAG_EXIT_AFTER,
        3,
    ));
    let DispatchResult::RespondThenExit(response) = result else {
        panic!("expected RespondThenExit, got {result:?}");
    };
    assert_eq!(response.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&response.payload);
    assert!(text.contains("注册表 Run 键"), "text: {text}");
    assert!(text.contains("启动目录脚本"), "text: {text}");
    assert!(text.contains("PowerShell profile"), "text: {text}");
    assert!(text.contains("计划任务（当前用户登录）"), "text: {text}");
    assert!(text.contains("计划任务（SYSTEM 开机）"), "text: {text}");
    assert!(text.contains("Windows 服务"), "text: {text}");
    assert!(text.contains("COM 劫持"), "text: {text}");
    assert!(text.contains("自删除：已安排 3 秒后删除"), "text: {text}");

    assert!(
        !persist_dir.join("registry").join(DEFAULT_RUN_VALUE_NAME).exists(),
        "registry stub should be removed"
    );
    assert!(
        !persist_dir.join("startup").join(DEFAULT_STARTUP_FILE_NAME).exists(),
        "startup script should be removed"
    );
    let profile = std::fs::read_to_string(
        persist_dir.join("powershell").join("Microsoft.PowerShell_profile.ps1"),
    )
    .expect("read profile");
    assert!(!profile.contains(DEFAULT_PS_MARKER), "profile marker should be removed");

    // 新加的四种：任务、服务、COM 的落地点也必须清空。
    assert!(!persist_dir.join("schtasks.stub").exists(), "scheduled task stub should be removed");
    assert!(!persist_dir.join("service.stub").exists(), "service stub should be removed");
    assert!(!persist_dir.join("com_hijack.stub").exists(), "COM hijack stub should be removed");
    assert!(
        !persist_dir.join("com").join(DEFAULT_STUB_DLL_NAME).exists(),
        "COM stub dll should be removed"
    );
    assert!(
        !persist_dir.join("com").join(DEFAULT_STUB_INI_NAME).exists(),
        "COM stub ini should be removed"
    );
    // 老机器上的 .sct 残留也必须在卸载时清掉。
    assert!(
        !persist_dir.join("com").join(DEFAULT_SCT_NAME).exists(),
        "legacy COM scriptlet should be removed"
    );

    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn uninstall_is_idempotent_when_no_persistence_exists() {
    let persist_dir = make_test_persist_dir("specter_uninstall_absent");
    let _guard = TestPersistGuard::install(&persist_dir);

    let response =
        expect_response(dispatch_uninstall(uninstall_payload(FLAG_REMOVE_PERSISTENCE, 3)));
    assert_eq!(response.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&response.payload);
    assert_eq!(
        text.matches("persistence not found").count(),
        7,
        "all seven mechanisms should report not found: {text}"
    );

    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn uninstall_continues_after_one_mechanism_fails_and_cancels_exit() {
    let persist_dir = make_test_persist_dir("specter_uninstall_partial");
    let _guard = TestPersistGuard::install(&persist_dir);

    persist_registry_run_key(
        red_cell_common::demon::PhantomPersistOp::Install,
        "cmd.exe /c whoami",
    )
    .expect("install registry persistence");
    // 把启动脚本路径建成目录：remove_file 必然失败，用来验证「单项失败不中断」。
    std::fs::create_dir_all(persist_dir.join("startup").join(DEFAULT_STARTUP_FILE_NAME))
        .expect("create blocking directory");

    let result =
        dispatch_uninstall(uninstall_payload(FLAG_REMOVE_PERSISTENCE | FLAG_EXIT_AFTER, 3));
    // 有失败项时不能退出，否则操作员失去重试的机会。
    let response = expect_response(result);
    assert_eq!(response.command_id, u32::from(DemonCommand::BeaconOutput));
    let text = decode_error_text(&response.payload);
    assert!(text.contains("卸载未完全成功"), "text: {text}");
    assert!(text.contains("启动目录脚本"), "text: {text}");
    assert!(text.contains("退出：已取消"), "text: {text}");

    // 注册表这一项在失败项之前执行，必须已经删掉。
    assert!(
        !persist_dir.join("registry").join(DEFAULT_RUN_VALUE_NAME).exists(),
        "registry removal must run before the failing startup step"
    );

    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn uninstall_skips_persistence_when_flag_clear() {
    let persist_dir = make_test_persist_dir("specter_uninstall_skip");
    let _guard = TestPersistGuard::install(&persist_dir);

    persist_startup_folder(red_cell_common::demon::PhantomPersistOp::Install, "cmd.exe /c whoami")
        .expect("install startup persistence");

    let response = expect_response(dispatch_uninstall(uninstall_payload(FLAG_DELETE_SELF, 0)));
    assert_eq!(response.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&response.payload);
    assert!(text.contains("持久化清理：已跳过"), "text: {text}");
    assert!(text.contains("自删除：已安排 0 秒后删除"), "text: {text}");
    assert!(
        persist_dir.join("startup").join(DEFAULT_STARTUP_FILE_NAME).exists(),
        "persistence must stay untouched when the flag is clear"
    );

    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn uninstall_with_zero_flags_reports_nothing_to_do_without_exiting() {
    let response = expect_response(dispatch_uninstall(uninstall_payload(0, 3)));
    assert_eq!(response.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&response.payload);
    assert!(text.contains("已跳过"), "text: {text}");
    assert!(!text.contains("退出："), "zero flags must not exit: {text}");
}

#[test]
fn uninstall_rejects_empty_payload_without_name_spec() {
    // A4 之后名称 spec 必填：空载荷不能再回退默认名称去清持久化。
    let result = dispatch_uninstall(Vec::new());
    let response = expect_response(result);
    assert_eq!(response.command_id, u32::from(DemonCommand::BeaconOutput));
    let text = decode_error_text(&response.payload);
    assert!(text.contains("missing persistence name spec"), "text: {text}");
}
