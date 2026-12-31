use std::collections::HashMap;

use red_cell_common::demon::{DemonCommand, DemonPackage, PhantomPersistOp};

use super::super::persist::{
    DEFAULT_PS_MARKER, DEFAULT_RUN_VALUE_NAME, DEFAULT_SCT_NAME, DEFAULT_STARTUP_FILE_NAME,
    DEFAULT_STUB_DLL_NAME, DEFAULT_STUB_INI_NAME, PERSIST_TAG_COM_CLSID, PERSIST_TAG_DATA_DIR,
    PERSIST_TAG_PS_MARKER, PERSIST_TAG_RUN_VALUE, PERSIST_TAG_SCT_NAME,
    PERSIST_TAG_SERVICE_DISPLAY, PERSIST_TAG_SERVICE_NAME, PERSIST_TAG_STARTUP_FILE,
    PERSIST_TAG_STUB_DLL_NAME, PERSIST_TAG_STUB_INI_NAME, PERSIST_TAG_TASK_SYSTEM,
    PERSIST_TAG_TASK_USER, TestPersistGuard, install_persist_names, parse_persist_names,
    write_text_file,
};
use super::super::uninstall::FLAG_REMOVE_PERSISTENCE;
use super::super::{DispatchResult, dispatch};
use super::{
    TEST_COM_STUB_DLL, decode_command_output_text, decode_error_text, make_test_persist_dir,
    persist_payload, persist_payload_with_spec, persist_spec_bytes,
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
        std::fs::read_to_string(persist_dir.join("registry").join(DEFAULT_RUN_VALUE_NAME))
            .expect("read persisted registry stub");
    assert_eq!(persisted, "cmd.exe /c whoami");
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_startup_remove_deletes_script_and_reports_success() {
    let persist_dir = make_test_persist_dir("specter_persist_startup");
    let _guard = TestPersistGuard::install(&persist_dir);
    let startup_path = persist_dir.join("startup").join(DEFAULT_STARTUP_FILE_NAME);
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
        profile.matches(DEFAULT_PS_MARKER).count(),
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
        profile.matches(DEFAULT_PS_MARKER).count(),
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
    assert!(text.contains("unknown persist method 99"), "unexpected text: {text}");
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
    assert!(stub.contains("\nWinSync\n"), "stub missing user task name: {stub}");
    assert!(!stub.contains("WinSyncSystem"), "user task must not use system name: {stub}");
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
    assert!(stub.contains("WinSyncSystem"), "stub missing system task name: {stub}");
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
    // 服务名必须真插值：曾经写成双大括号，落盘是字面量 {DEFAULT_SERVICE_NAME}。
    assert!(
        record.lines().any(|line| line.trim() == "WinSync"),
        "stub missing service name: {record}"
    );
    assert!(
        !record.contains("{DEFAULT_SERVICE_NAME}"),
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
    let dll_path = com_dir.join(DEFAULT_STUB_DLL_NAME);
    let ini_path = com_dir.join(DEFAULT_STUB_INI_NAME);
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
    assert_eq!(dll, TEST_COM_STUB_DLL, "stub dll must be the blob sent by master");

    // ini 必须保留完整命令；stub 读它来拉起载荷。
    let ini = std::fs::read_to_string(&ini_path).expect("read stub ini");
    assert!(ini.contains(payload_path), "ini missing payload path: {ini}");

    // 注册记录指向 DLL，且不再出现 scriptlet 时代的 ScriptletURL。
    let stub =
        std::fs::read_to_string(persist_dir.join("com_hijack.stub")).expect("read com hijack stub");
    assert!(stub.contains("InprocServer32="), "stub missing InprocServer32: {stub}");
    assert!(stub.contains("ThreadingModel=Both"), "stub missing threading model: {stub}");
    assert!(stub.contains(DEFAULT_STUB_DLL_NAME), "stub record should point at dll: {stub}");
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
    let dll_path = com_dir.join(DEFAULT_STUB_DLL_NAME);
    let ini_path = com_dir.join(DEFAULT_STUB_INI_NAME);
    let scriptlet_path = com_dir.join(DEFAULT_SCT_NAME);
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

/// 把任意命令交给真实 dispatch 路由（测试内复用）。
fn dispatch_command(command: DemonCommand, payload: Vec<u8>) -> DispatchResult {
    let mut config = SpecterConfig::default();
    let package = DemonPackage::new(command, 404, payload);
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

#[test]
fn command_persist_without_name_spec_is_rejected() {
    let persist_dir = make_test_persist_dir("specter_persist_missing_spec");
    let _guard = TestPersistGuard::install(&persist_dir);
    let command = "cmd.exe /c whoami";
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_le_bytes());
    payload.extend_from_slice(&u32::from(PhantomPersistOp::Install).to_le_bytes());
    payload.extend_from_slice(&(command.len() as u32).to_le_bytes());
    payload.extend_from_slice(command.as_bytes());

    let result = dispatch_command(DemonCommand::CommandPersist, payload);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::BeaconOutput));
    let text = decode_error_text(&resp.payload);
    assert!(text.contains("missing persistence name spec"), "unexpected error: {text}");
    assert!(
        !persist_dir.join("registry").join(DEFAULT_RUN_VALUE_NAME).exists(),
        "missing spec must not fall back to writing a default-name persistence entry"
    );
    let _ = std::fs::remove_dir_all(&persist_dir);
}

#[test]
fn command_persist_install_and_uninstall_use_master_supplied_names() {
    let persist_dir = make_test_persist_dir("specter_persist_custom_names");
    let spec = persist_spec_bytes(&[
        (PERSIST_TAG_RUN_VALUE, "CustomRun"),
        (PERSIST_TAG_STARTUP_FILE, "CustomStartup.cmd"),
        (PERSIST_TAG_PS_MARKER, "# custom:managed"),
        (PERSIST_TAG_TASK_USER, "CustomTaskUser"),
        (PERSIST_TAG_TASK_SYSTEM, "CustomTaskSystem"),
        (PERSIST_TAG_SERVICE_NAME, "CustomService"),
        (PERSIST_TAG_SERVICE_DISPLAY, "Custom Sync Service"),
        (PERSIST_TAG_DATA_DIR, "CustomData"),
        (PERSIST_TAG_SCT_NAME, "CustomOld.sct"),
        (PERSIST_TAG_STUB_DLL_NAME, "customstub.dll"),
        (PERSIST_TAG_STUB_INI_NAME, "customstub.ini"),
        (PERSIST_TAG_COM_CLSID, "{11111111-2222-3333-4444-555555555555}"),
    ]);
    // 测试替身按安装时的名称生成落盘路径，因此先安装名称上下文，再进入测试路径守卫。
    let parsed = parse_persist_names(&spec).expect("parse custom names");
    let _outer_names = install_persist_names(parsed);
    let _guard = TestPersistGuard::install(&persist_dir);
    let command = r"C:\ProgramData\CustomPayload.exe";

    for method in 1..=7u32 {
        let payload =
            persist_payload_with_spec(method, u32::from(PhantomPersistOp::Install), command, &spec);
        let result = dispatch_command(DemonCommand::CommandPersist, payload);
        let DispatchResult::Respond(resp) = result else {
            panic!("expected Respond for method {method}, got {result:?}");
        };
        assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
        if method == 4 {
            let task = std::fs::read_to_string(persist_dir.join("schtasks.stub"))
                .expect("read current-user task stub");
            assert!(
                task.contains("CustomTaskUser"),
                "task stub missing custom user task name: {task}"
            );
        }
        if method == 5 {
            let task = std::fs::read_to_string(persist_dir.join("schtasks.stub"))
                .expect("read SYSTEM task stub");
            assert!(
                task.contains("CustomTaskSystem"),
                "task stub missing custom SYSTEM task name: {task}"
            );
        }
    }

    assert_eq!(
        std::fs::read_to_string(persist_dir.join("registry").join("CustomRun"))
            .expect("read custom registry stub"),
        command
    );
    assert!(persist_dir.join("startup").join("CustomStartup.cmd").exists());
    let profile = std::fs::read_to_string(
        persist_dir.join("powershell").join("Microsoft.PowerShell_profile.ps1"),
    )
    .expect("read profile");
    assert!(
        profile.contains("# BEGIN # custom:managed"),
        "profile missing custom marker: {profile}"
    );
    let service =
        std::fs::read_to_string(persist_dir.join("service.stub")).expect("read service stub");
    assert!(service.contains("CustomService"), "service stub missing custom name: {service}");
    let com_dll =
        std::fs::read(persist_dir.join("com").join("customstub.dll")).expect("read custom COM dll");
    assert_eq!(com_dll, TEST_COM_STUB_DLL);
    assert!(persist_dir.join("com").join("customstub.ini").exists());
    let com_record =
        std::fs::read_to_string(persist_dir.join("com_hijack.stub")).expect("read COM record");
    assert!(
        com_record.contains("{11111111-2222-3333-4444-555555555555}"),
        "COM record missing custom CLSID: {com_record}"
    );
    // 历史残留文件：卸载必须按 spec 里的 sct_name 清理。
    write_text_file(&persist_dir.join("com").join("CustomOld.sct"), "legacy")
        .expect("seed custom sct");
    // 默认名字的残留不属于本次卸载目标，不能被误删。
    let default_marker = persist_dir.join("registry").join(DEFAULT_RUN_VALUE_NAME);
    write_text_file(&default_marker, "keep").expect("seed default marker");

    let mut payload = Vec::new();
    payload.extend_from_slice(&FLAG_REMOVE_PERSISTENCE.to_le_bytes());
    payload.extend_from_slice(&3u32.to_le_bytes());
    payload.extend_from_slice(&(spec.len() as u32).to_le_bytes());
    payload.extend_from_slice(&spec);
    let result = dispatch_command(DemonCommand::CommandUninstall, payload);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandOutput));
    let text = decode_command_output_text(&resp.payload);
    assert!(text.contains("registry run key persistence removed"), "text: {text}");

    for path in [
        persist_dir.join("registry").join("CustomRun"),
        persist_dir.join("startup").join("CustomStartup.cmd"),
        persist_dir.join("com").join("customstub.dll"),
        persist_dir.join("com").join("customstub.ini"),
        persist_dir.join("com").join("CustomOld.sct"),
        persist_dir.join("service.stub"),
        persist_dir.join("schtasks.stub"),
        persist_dir.join("com_hijack.stub"),
    ] {
        assert!(!path.exists(), "custom persistence path should be removed: {}", path.display());
    }
    let profile = std::fs::read_to_string(
        persist_dir.join("powershell").join("Microsoft.PowerShell_profile.ps1"),
    )
    .expect("read profile after uninstall");
    assert!(!profile.contains("# custom:managed"), "custom profile marker should be removed");
    assert!(default_marker.exists(), "unrelated default-name persistence must be preserved");

    let _ = std::fs::remove_dir_all(&persist_dir);
}
