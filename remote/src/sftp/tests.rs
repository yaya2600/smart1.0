//! SFTP 协议层的纯逻辑单测：不建连、不碰网络，只钉字段映射与入参校验。

use super::*;
use std::path::PathBuf;
use zeroize::Zeroizing;

/// 秒级 mtime 必须换成毫秒；size 缺省按 0 处理。
#[test]
fn entry_maps_mtime_to_millis_and_size() {
    let attributes =
        FileAttributes { mtime: Some(1_700_000_000), size: Some(42), ..FileAttributes::default() };
    let entry = entry_from_attrs("a.txt".to_owned(), "/tmp/a.txt".to_owned(), &attributes, false);
    assert_eq!(entry.modified_unix_ms, 1_700_000_000_000);
    assert_eq!(entry.size, 42);
    assert_eq!(entry.name, "a.txt");
    assert_eq!(entry.path, "/tmp/a.txt");
    assert!(!entry.is_dir);
}

/// 对端不给 size 时不能编大小，按 0。
#[test]
fn entry_defaults_missing_size_to_zero() {
    let attributes = FileAttributes { mtime: None, ..FileAttributes::default() };
    let entry = entry_from_attrs("d".to_owned(), "/tmp/d".to_owned(), &attributes, true);
    assert_eq!(entry.size, 0);
    assert_eq!(entry.modified_unix_ms, 0);
    assert!(entry.is_dir);
}

/// 0 字节读无意义；超上限必须拒绝，防止把大文件整块拉进内存。
#[test]
fn read_len_rejects_zero_and_oversize() {
    assert!(matches!(check_read_len(0), Err(SftpError::TooLarge { size: 0, .. })));
    assert!(matches!(check_read_len(SFTP_CHUNK_MAX_BYTES + 1), Err(SftpError::TooLarge { .. })));
    assert!(check_read_len(1).is_ok());
    assert!(check_read_len(SFTP_CHUNK_MAX_BYTES).is_ok());
}

/// 空路径、NUL、超长都挡在协议层之前。
#[test]
fn path_rejects_empty_nul_and_oversize() {
    assert!(matches!(validate_path(""), Err(SftpError::BadPath(_))));
    assert!(matches!(validate_path("/tmp/a\0b"), Err(SftpError::BadPath(_))));
    let too_long = "a".repeat(SFTP_PATH_MAX_CHARS + 1);
    assert!(matches!(validate_path(&too_long), Err(SftpError::BadPath(_))));
    assert!(validate_path("/tmp/ok").is_ok());
}

/// 日志短名必须稳定，别把凭据带出去。
#[test]
fn auth_kind_names_both_variants() {
    let password = SshAuth::Password(Zeroizing::new("secret".to_owned()));
    assert_eq!(auth_kind(&password), "password");
    let key = SshAuth::KeyFile { path: PathBuf::from("id_ed25519"), passphrase: None };
    assert_eq!(auth_kind(&key), "keyfile");
}

/// 错误文案是上层唯一能看到的原因，必须带出实际请求量与上限。
#[test]
fn too_large_message_is_chinese_and_quantified() {
    let message = SftpError::TooLarge { size: 300, limit: 256 }.to_string();
    assert!(message.contains("SFTP 数据超限"), "{message}");
    assert!(message.contains("300"), "{message}");
    assert!(message.contains("256"), "{message}");
}

/// T2：只使用 SSH 终端从未 open 过 SFTP 时，close 也必须清掉 pending 里的凭据。
#[tokio::test]
async fn close_clears_pending_credentials_even_without_open() {
    let manager = SftpManager::new();
    let id = RemoteSessionId(42);
    manager.register_connection(
        id,
        "127.0.0.1".to_owned(),
        22,
        "root".to_owned(),
        SshAuth::Password(Zeroizing::new("top-secret".to_owned())),
    );
    assert!(lock(&manager.pending).contains_key(&id.get()));

    manager.close(id).await.expect("未打开会话的 close 应幂等成功");
    assert!(!lock(&manager.pending).contains_key(&id.get()), "close 必须清掉 pending 凭据");
    assert!(matches!(manager.open(id).await, Err(SftpError::NotOpen(_))));
}

/// T2：open 建连失败后 pending 凭据必须保留，允许后续重试而不是永久返回 NotOpen。
#[tokio::test]
async fn failed_open_preserves_pending_for_retry() {
    let manager = SftpManager::new();
    let id = RemoteSessionId(99);
    // 端口 1 在本机拒绝连接，会快速触发 SftpError::Connect 而非 NotOpen。
    manager.register_connection(
        id,
        "127.0.0.1".to_owned(),
        1,
        "root".to_owned(),
        SshAuth::Password(Zeroizing::new("retry-secret".to_owned())),
    );

    let first = manager.open(id).await;
    assert!(matches!(first, Err(SftpError::Connect(_))), "首次应报连接错误而非 NotOpen：{first:?}");
    assert!(lock(&manager.pending).contains_key(&id.get()), "失败后应保留 pending 以允许重试");

    let second = manager.open(id).await;
    assert!(
        matches!(second, Err(SftpError::Connect(_))),
        "二次重试仍应进入建连而非 NotOpen：{second:?}"
    );
}

/// P2-6：sync_all 返回 OpUnsupported 应静默忽略，真实 I/O 错误必须继续上抛。
#[test]
fn ignore_sync_unsupported_swallows_only_unsupported() {
    let id = RemoteSessionId(7);
    assert!(ignore_sync_unsupported(Ok(()), id, "/tmp/a").is_ok());
    assert!(
        ignore_sync_unsupported(
            Err(SftpError::Unsupported("op unsupported".to_owned())),
            id,
            "/tmp/a"
        )
        .is_ok()
    );
    assert!(matches!(
        ignore_sync_unsupported(Err(SftpError::Io("broken pipe".to_owned())), id, "/tmp/a"),
        Err(SftpError::Io(_))
    ));
}

/// 根目录保护：禁止递归删除 `/` 或多斜杠根路径。
#[test]
fn root_path_guard_blocks_root_deletion() {
    assert!(is_root_path("/"));
    assert!(is_root_path("///"));
    assert!(is_root_path(" / "));
    assert!(!is_root_path("/tmp"));
    assert!(!is_root_path("/home/kali/test"));
}
