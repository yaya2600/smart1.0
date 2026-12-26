use super::*;

/// 写入最小 Archon 源码树，供 Archon 构建/缓存用例复用。
fn write_archon_source_tree(temp: &TempDir) -> Result<(), Box<dyn std::error::Error>> {
    let archon_root = temp.path().join("agent/archon");
    for dir in ["src/core", "src/crypt", "src/inject", "src/asm", "src/main", "include"] {
        std::fs::create_dir_all(archon_root.join(dir))?;
    }
    std::fs::write(archon_root.join("src/core/a.c"), "int x = 1;")?;
    std::fs::write(archon_root.join("src/asm/test.x64.asm"), "bits 64")?;
    std::fs::write(archon_root.join("src/main/MainExe.c"), "int main(void){return 0;}")?;
    std::fs::write(archon_root.join("src/main/MainSvc.c"), "int main(void){return 0;}")?;
    std::fs::write(archon_root.join("src/main/MainDll.c"), "int main(void){return 0;}")?;
    std::fs::write(archon_root.join("src/Demon.c"), "int demo = 1;")?;
    Ok(())
}

#[tokio::test]
async fn build_payload_returns_cached_artifact_on_second_request()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let nasm_ok = StubBehaviour::nasm_ok();
    let gcc_ok = StubBehaviour::gcc_ok();
    let (service, listener, request) = setup_build_fixture(&temp, nasm_ok, gcc_ok)?;

    let first = service.build_payload(&listener, &request, None, |_| {}).await?;
    assert!(first.bytes.starts_with(b"payload"), "artifact must start with compiled payload");

    let mut hit_messages = Vec::new();
    let second = service
        .build_payload(&listener, &request, None, |m| hit_messages.push(m.message.clone()))
        .await?;
    assert!(
        second.bytes.starts_with(b"payload"),
        "cached artifact must start with compiled payload"
    );
    assert!(
        hit_messages.iter().any(|m| m.contains("cache hit")),
        "expected a cache-hit progress message, got: {hit_messages:?}"
    );
    Ok(())
}

#[tokio::test]
async fn build_payload_cache_miss_on_different_architecture()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let nasm_ok = StubBehaviour::nasm_ok();
    let gcc_ok = StubBehaviour::gcc_ok();
    let (service, listener, request_x64) = setup_build_fixture(&temp, nasm_ok, gcc_ok)?;
    let request_x86 = BuildPayloadRequestInfo { arch: "x86".to_owned(), ..request_x64.clone() };

    let first = service.build_payload(&listener, &request_x64, None, |_| {}).await?;
    assert!(first.bytes.starts_with(b"payload"), "artifact must start with compiled payload");

    let mut hit_messages = Vec::new();
    service
        .build_payload(&listener, &request_x86, None, |m| hit_messages.push(m.message.clone()))
        .await
        .ok();
    assert!(
        !hit_messages.iter().any(|m| m.contains("cache hit")),
        "x86 build should not hit the x64 cache entry, got: {hit_messages:?}"
    );
    Ok(())
}

#[tokio::test]
async fn build_payload_rejects_legacy_demon_agent_type_instead_of_cache_hit()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let nasm_ok = StubBehaviour::nasm_ok();
    let gcc_ok = StubBehaviour::args_capture(std::path::Path::new(""), "archon-bytes");

    let (service, listener, archon_request) = setup_build_fixture(&temp, nasm_ok, gcc_ok)?;

    let archon_artifact = service.build_payload(&listener, &archon_request, None, |_| {}).await?;
    assert!(
        archon_artifact.bytes.starts_with(b"archon-bytes"),
        "artifact must start with compiled payload"
    );

    let legacy_request =
        BuildPayloadRequestInfo { agent_type: "Demon".to_owned(), ..archon_request.clone() };
    let error = service
        .build_payload(&listener, &legacy_request, None, |_| {})
        .await
        .expect_err("Demon must no longer be a supported agent type");
    assert!(
        matches!(
            &error,
            PayloadBuildError::InvalidRequest { message }
                if message.contains("unsupported agent type `Demon`")
        ),
        "expected unsupported agent type rejection, got {error:?}"
    );
    Ok(())
}

#[tokio::test]
async fn build_payload_archon_exe_hits_cache_on_second_request()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let nasm_ok = StubBehaviour::nasm_ok();
    let gcc_ok = StubBehaviour::gcc_ok();
    let (service, listener, request) = setup_build_fixture(&temp, nasm_ok, gcc_ok)?;
    write_archon_source_tree(&temp)?;
    let archon_request = BuildPayloadRequestInfo { agent_type: "Archon".to_owned(), ..request };

    let first = service.build_payload(&listener, &archon_request, None, |_| {}).await?;
    assert!(!first.bytes.is_empty(), "Archon EXE 产物不能为空");
    assert!(first.export_name.is_none(), "Archon EXE 不需要导出名");

    let mut messages = Vec::new();
    let second = service
        .build_payload(&listener, &archon_request, None, |m| messages.push(m.message.clone()))
        .await?;
    assert!(
        messages.iter().any(|m| m.contains("cache hit")),
        "Archon EXE 第二次构建必须命中缓存；messages: {messages:?}"
    );
    assert_eq!(first.bytes, second.bytes, "缓存命中必须返回完全相同的字节");
    assert!(second.export_name.is_none(), "缓存命中路径不得凭空返回导出名");
    Ok(())
}

#[tokio::test]
async fn build_payload_archon_magic_is_deterministic_across_compiles()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let args_file = temp.path().join("gcc-args.txt");
    let nasm_ok = StubBehaviour::nasm_ok();
    let gcc = StubBehaviour::args_capture(&args_file, "archon-bytes");
    let (service, listener, request) = setup_build_fixture(&temp, nasm_ok, gcc)?;
    write_archon_source_tree(&temp)?;
    let archon_request = BuildPayloadRequestInfo { agent_type: "Archon".to_owned(), ..request };

    service.build_payload(&listener, &archon_request, None, |_| {}).await?;

    // 清空缓存后强制第二次真实编译：只有 magic 由构建输入派生，两次的 -D 才会一致。
    let removed = service.cache().flush().await?;
    assert!(removed > 0, "第一次构建应写入至少一条缓存");

    service.build_payload(&listener, &archon_request, None, |_| {}).await?;

    let captured = std::fs::read_to_string(&args_file)?;
    // 编译器把每个宏作为单独参数传入，实际记录形如
    // ``-DARCHON_MAGIC_VALUE=0x1234ABCD``，因此过滤时要把 ``-D`` 前缀算进去。
    let magics: Vec<&str> =
        captured.lines().filter_map(|line| line.strip_prefix("-DARCHON_MAGIC_VALUE=")).collect();
    assert_eq!(magics.len(), 2, "两次编译都应记录 magic define；实际: {magics:?}");
    assert_eq!(magics[0], magics[1], "相同配置两次编译必须得到相同 magic");
    assert_ne!(magics[0], "0xDEADBEEF", "不得使用 Demon 魔数");
    Ok(())
}

#[tokio::test]
async fn build_payload_archon_dll_is_never_cached() -> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let nasm_ok = StubBehaviour::nasm_ok();
    let gcc_ok = StubBehaviour::gcc_ok();
    let (service, listener, request) = setup_build_fixture(&temp, nasm_ok, gcc_ok)?;
    write_archon_source_tree(&temp)?;
    let archon_request = BuildPayloadRequestInfo {
        agent_type: "Archon".to_owned(),
        format: "Windows Dll".to_owned(),
        ..request
    };

    let first = service.build_payload(&listener, &archon_request, None, |_| {}).await?;
    let first_export = first.export_name.clone().expect("Archon DLL 必须返回随机导出名");

    let mut messages = Vec::new();
    let second = service
        .build_payload(&listener, &archon_request, None, |m| messages.push(m.message.clone()))
        .await?;
    assert!(
        !messages.iter().any(|m| m.contains("cache hit")),
        "Archon DLL 每次构建都要随机导出名，绝不能命中缓存；messages: {messages:?}"
    );
    let second_export = second.export_name.expect("Archon DLL 必须返回随机导出名");
    assert_ne!(first_export, second_export, "两次构建的导出名必须不同");
    Ok(())
}
