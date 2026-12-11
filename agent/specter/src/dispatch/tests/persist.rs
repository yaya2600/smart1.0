use std::collections::HashMap;

use red_cell_common::demon::{DemonCommand, DemonPackage, PhantomPersistOp};

use super::super::persist::{
    COM_STUB_DLL_BYTES, COM_STUB_DLL_FILE_NAME, COM_STUB_INI_FILE_NAME,
    SPECTER_COM_SCRIPTLET_FILE_NAME, SPECTER_PERSIST_MARKER, SPECTER_RUN_VALUE_NAME,
    SPECTER_STARTUP_FILE_NAME, TestPersistGuard, write_text_file,
};
use super::super::{DispatchResult, dispatch};
use super::{
    decode_command_output_text, decode_error_text, make_test_persist_dir, persist_payload,
};
use crate::config::SpecterConfig;
use crate::download::DownloadTracker;
use crate::job::JobStore;
use crate::token::TokenVault;

// ── CommandPersist ───────────────────────────────────────────────────────

#[test]
fn command_persist_registry_install_routes_to_command_output() {
    let persist_dir = make_test_persist_dir("specter_persist_registry");
    let _guard = TestPersistGuard::install(&persist_dir);

    let mut config = SpecterConfig::default();
    let payload = persist_payload(1, u32::from(PhantomPersistOp::Install), "cmd.exe /c whoami");
    let package = DemonPackage::new(DemonCommand::CommandPersist, 77, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );

    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("registry run key persistence installed"), "unexpected text: {text}");

    let persisted =
        std::fs::read_to_string(persist_dir.join("registry").join(SPECTER_RUN_VALUE_NAME))
            .expect("read persisted registry stub");
    assert_eq!(persisted, "cmd.exe /c whoami");
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_startup_remove_deletes_script_and_reports_success() {
    let persist_dir = make_test_persist_dir("specter_persist_startup");
    let _guard = TestPersistGuard::install(&persist_dir);
    let startup_path = persist_dir.join("startup").join(SPECTER_STARTUP_FILE_NAME);
    write_text_file(&startup_path, "@echo off\r\ncalc.exe\r\n").expect("seed startup script");

    let mut config = SpecterConfig::default();
    let payload = persist_payload(2, u32::from(PhantomPersistOp::Remove), "");
    let package = DemonPackage::new(DemonCommand::CommandPersist, 78, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );

    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("startup folder persistence removed"), "unexpected text: {text}");
    assert!(!startup_path.exists(), "startup script should be removed");
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_powershell_profile_install_is_idempotent() {
    let persist_dir = make_test_persist_dir("specter_persist_psprofile");
    let _guard = TestPersistGuard::install(&persist_dir);

    let mut config = SpecterConfig::default();
    let payload =
        persist_payload(3, u32::from(PhantomPersistOp::Install), "Start-Process notepad.exe");
    let package = DemonPackage::new(DemonCommand::CommandPersist, 79, payload.clone());

    let first = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    let DispatchResult::Respond(resp) = first else {
        panic!("expected Respond, got {first:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));

    let second_package = DemonPackage::new(DemonCommand::CommandPersist, 80, payload);
    let second = dispatch(
        &second_package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    let DispatchResult::Respond(resp) = second else {
        panic!("expected Respond, got {second:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("already present"), "unexpected text: {text}");

    let profile_path = persist_dir.join("powershell").join("Microsoft.PowerShell_profile.ps1");
    let profile = std::fs::read_to_string(&profile_path).expect("read powershell profile");
    assert_eq!(
        profile.matches(SPECTER_PERSIST_MARKER).count(),
        2,
        "profile should contain exactly one BEGIN/END marker pair"
    );
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_powershell_profile_install_updates_changed_command() {
    let persist_dir = make_test_persist_dir("specter_persist_psprofile_update");
    let _guard = TestPersistGuard::install(&persist_dir);

    let mut config = SpecterConfig::default();

    let payload_a =
        persist_payload(3, u32::from(PhantomPersistOp::Install), "Start-Process notepad.exe");
    let pkg_a = DemonPackage::new(DemonCommand::CommandPersist, 82, payload_a);
    let first = dispatch(
        &pkg_a,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    let DispatchResult::Respond(resp) = first else {
        panic!("expected Respond, got {first:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));

    let payload_b =
        persist_payload(3, u32::from(PhantomPersistOp::Install), "Start-Process calc.exe");
    let pkg_b = DemonPackage::new(DemonCommand::CommandPersist, 83, payload_b);
    let second = dispatch(
        &pkg_b,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    let DispatchResult::Respond(resp) = second else {
        panic!("expected Respond, got {second:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("updated"), "expected 'updated' in response, got: {text}");

    let profile_path = persist_dir.join("powershell").join("Microsoft.PowerShell_profile.ps1");
    let profile = std::fs::read_to_string(&profile_path).expect("read powershell profile");
    assert_eq!(
        profile.matches(SPECTER_PERSIST_MARKER).count(),
        2,
        "profile should contain exactly one BEGIN/END marker pair after update"
    );
    assert!(profile.contains("Start-Process calc.exe"), "new command not found in profile");
    assert!(
        !profile.contains("Start-Process notepad.exe"),
        "old command still present in profile after update"
    );

    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_unknown_method_returns_error_callback() {
    let mut config = SpecterConfig::default();
    let payload = persist_payload(99, u32::from(PhantomPersistOp::Install), "cmd.exe /c exit 0");
    let package = DemonPackage::new(DemonCommand::CommandPersist, 81, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );

    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::BeaconOutput));
    let text = decode_error_text(&resp.payload);
    assert!(text.contains("unknown Specter persist method 99"), "unexpected text: {text}");
}

#[test]
fn command_persist_scheduled_task_user_install_records_onlogon() {
    let persist_dir = make_test_persist_dir("specter_persist_schtasks_user");
    let _guard = TestPersistGuard::install(&persist_dir);

    let mut config = SpecterConfig::default();
    let payload = persist_payload(
        4,
        u32::from(PhantomPersistOp::Install),
        "C:\\Users\\Public\\SmartLink.exe",
    );
    let package = DemonPackage::new(DemonCommand::CommandPersist, 90, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );

    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("scheduled task persistence installed"), "unexpected text: {text}");

    // 替身把本该交给 schtasks 的参数逐行落盘：当前用户登录触发 + 原命令都在。
    let stub = std::fs::read_to_string(persist_dir.join("schtasks.stub"))
        .expect("read scheduled task stub");
    assert!(stub.contains("/create"), "stub missing /create: {stub}");
    assert!(stub.contains("onlogon"), "stub missing onlogon: {stub}");
    assert!(stub.contains("SmartLink.exe"), "stub missing command: {stub}");
    // 当前用户任务用不带后缀的名字；SYSTEM 任务另有名字，两者互不覆盖。
    assert!(stub.contains("\nSmartLink\n"), "stub missing user task name: {stub}");
    assert!(!stub.contains("SmartLinkSystem"), "user task must not use system name: {stub}");
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_scheduled_task_system_install_uses_system_account() {
    let persist_dir = make_test_persist_dir("specter_persist_schtasks_system");
    let _guard = TestPersistGuard::install(&persist_dir);

    let mut config = SpecterConfig::default();
    let payload = persist_payload(
        5,
        u32::from(PhantomPersistOp::Install),
        "C:\\Windows\\Temp\\SmartLink.exe",
    );
    let package = DemonPackage::new(DemonCommand::CommandPersist, 91, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );

    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("SYSTEM startup"), "unexpected text: {text}");

    // SYSTEM 任务必须显式指定 /ru SYSTEM，否则 schtasks 会落到当前用户域。
    let stub = std::fs::read_to_string(persist_dir.join("schtasks.stub"))
        .expect("read scheduled task stub");
    assert!(stub.contains("onstart"), "stub missing onstart: {stub}");
    assert!(stub.contains("/ru"), "stub missing /ru: {stub}");
    assert!(stub.contains("SYSTEM"), "stub missing SYSTEM account: {stub}");
    // 同名会覆盖当前用户任务，SYSTEM 任务必须用带后缀的独立名字。
    assert!(stub.contains("SmartLinkSystem"), "stub missing system task name: {stub}");
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_service_install_and_remove_stub() {
    let persist_dir = make_test_persist_dir("specter_persist_service");
    let _guard = TestPersistGuard::install(&persist_dir);
    let stub_path = persist_dir.join("service.stub");

    let mut config = SpecterConfig::default();
    let install_payload = persist_payload(
        6,
        u32::from(PhantomPersistOp::Install),
        "C:\\Users\\Public\\SmartLink.exe",
    );
    let install_package = DemonPackage::new(DemonCommand::CommandPersist, 92, install_payload);
    let installed = dispatch(
        &install_package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    let DispatchResult::Respond(resp) = installed else {
        panic!("expected Respond, got {installed:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("service persistence installed"), "unexpected text: {text}");

    let record = std::fs::read_to_string(&stub_path).expect("read service stub");
    assert!(record.starts_with("install"), "stub missing install verb: {record}");
    assert!(record.contains("SmartLink.exe"), "stub missing command: {record}");
    // 服务名必须真插值：曾经写成双大括号，落盘是字面量 {SPECTER_SERVICE_NAME}。
    assert!(
        record.lines().any(|line| line.trim() == "SmartLink"),
        "stub missing service name: {record}"
    );
    assert!(
        !record.contains("{SPECTER_SERVICE_NAME}"),
        "stub leaked literal placeholder: {record}"
    );

    let remove_payload = persist_payload(6, u32::from(PhantomPersistOp::Remove), "");
    let remove_package = DemonPackage::new(DemonCommand::CommandPersist, 93, remove_payload);
    let removed = dispatch(
        &remove_package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    let DispatchResult::Respond(resp) = removed else {
        panic!("expected Respond, got {removed:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("service persistence removed"), "unexpected text: {text}");

    // 删除成功后替身状态清空：文件不存在才代表服务真的被摘掉。
    assert!(!stub_path.exists(), "service stub should be removed");
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_com_hijack_install_writes_stub_dll() {
    let persist_dir = make_test_persist_dir("specter_persist_com");
    let _guard = TestPersistGuard::install(&persist_dir);
    let com_dir = persist_dir.join("com");
    let dll_path = com_dir.join(COM_STUB_DLL_FILE_NAME);
    let ini_path = com_dir.join(COM_STUB_INI_FILE_NAME);
    let payload_path = r"C:\Windows\System32\notepad.exe";

    let mut config = SpecterConfig::default();
    let payload = persist_payload(7, u32::from(PhantomPersistOp::Install), payload_path);
    let package = DemonPackage::new(DemonCommand::CommandPersist, 94, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );

    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("COM hijack persistence installed"), "unexpected text: {text}");

    // DLL 必须是嵌进二进制的那个 stub：长度一致，说明没有写空文件。
    let dll = std::fs::read(&dll_path).expect("read stub dll");
    assert_eq!(dll.len(), COM_STUB_DLL_BYTES.len(), "stub dll size mismatch");

    // ini 必须保留完整命令；stub 读它来拉起载荷。
    let ini = std::fs::read_to_string(&ini_path).expect("read stub ini");
    assert!(ini.contains(payload_path), "ini missing payload path: {ini}");

    // 注册记录指向 DLL，且不再出现 scriptlet 时代的 ScriptletURL。
    let stub =
        std::fs::read_to_string(persist_dir.join("com_hijack.stub")).expect("read com hijack stub");
    assert!(stub.contains("InprocServer32="), "stub missing InprocServer32: {stub}");
    assert!(stub.contains("ThreadingModel=Both"), "stub missing threading model: {stub}");
    assert!(stub.contains(COM_STUB_DLL_FILE_NAME), "stub record should point at dll: {stub}");
    assert!(!stub.contains("ScriptletURL"), "stub record still has legacy URL: {stub}");
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_com_hijack_rejects_relative_payload_path() {
    let persist_dir = make_test_persist_dir("specter_persist_com_relative");
    let _guard = TestPersistGuard::install(&persist_dir);

    let mut config = SpecterConfig::default();
    let payload = persist_payload(7, u32::from(PhantomPersistOp::Install), "notepad.exe");
    let package = DemonPackage::new(DemonCommand::CommandPersist, 96, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );

    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    let text = decode_error_text(&resp.payload);
    assert!(text.contains("absolute payload path"), "unexpected error text: {text}");
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_com_hijack_remove_deletes_all_files() {
    let persist_dir = make_test_persist_dir("specter_persist_com_remove");
    let _guard = TestPersistGuard::install(&persist_dir);
    let com_dir = persist_dir.join("com");
    let dll_path = com_dir.join(COM_STUB_DLL_FILE_NAME);
    let ini_path = com_dir.join(COM_STUB_INI_FILE_NAME);
    let scriptlet_path = com_dir.join(SPECTER_COM_SCRIPTLET_FILE_NAME);
    write_text_file(&dll_path, "stub").expect("seed dll");
    write_text_file(&ini_path, "stub").expect("seed ini");
    write_text_file(&scriptlet_path, "<scriptlet/>").expect("seed legacy scriptlet");

    let mut config = SpecterConfig::default();
    let payload = persist_payload(7, u32::from(PhantomPersistOp::Remove), "");
    let package = DemonPackage::new(DemonCommand::CommandPersist, 95, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );

    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("COM hijack persistence removed"), "unexpected text: {text}");
    assert!(!dll_path.exists(), "stub dll should be deleted on remove");
    assert!(!ini_path.exists(), "stub ini should be deleted on remove");
    assert!(!scriptlet_path.exists(), "legacy .sct should be deleted on remove");
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_com_hijack_remove_is_idempotent() {
    let persist_dir = make_test_persist_dir("specter_persist_com_remove_twice");
    let _guard = TestPersistGuard::install(&persist_dir);

    let mut config = SpecterConfig::default();
    let payload = persist_payload(7, u32::from(PhantomPersistOp::Remove), "");
    let package = DemonPackage::new(DemonCommand::CommandPersist, 97, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );

    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("not found"), "unexpected text: {text}");
    let _ = std::fs::remove_dir_all(&persist_dir);
}
