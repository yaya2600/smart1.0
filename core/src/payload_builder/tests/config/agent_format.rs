use super::*;

/// 构造最小 HTTP 监听器，供配置尾部布局断言使用。
///
/// P2 精简后 `ListenerConfig` 只剩 HTTP 变体，原来拿 SMB 当"尾部填充"的用例
/// 统一改用该构造函数。
fn http_listener_for_tail() -> ListenerConfig {
    ListenerConfig::Http(Box::new(HttpListenerConfig {
        name: "http".to_owned(),
        kill_date: None,
        working_hours: None,
        hosts: vec!["listener.local".to_owned()],
        host_bind: "0.0.0.0".to_owned(),
        host_rotation: "round-robin".to_owned(),
        port_bind: 80,
        port_conn: None,
        method: None,
        behind_redirector: false,
        trusted_proxy_peers: Vec::new(),
        user_agent: None,
        headers: Vec::new(),
        uris: Vec::new(),
        host_header: None,
        secure: false,
        cert: None,
        response: None,
        proxy: None,
        ja3_randomize: None,
        doh_domain: None,
        doh_provider: None,
        suppress_opsec_warnings: true,
    }))
}

// ── Archon binary config layout assertions ───────────────────────────

#[test]
fn pack_config_heap_enc_false_is_packed_as_zero() -> Result<(), Box<dyn std::error::Error>> {
    let config = serde_json::from_value::<Map<String, Value>>(json!({
        "Sleep": "5",
        "Jitter": "0",
        "Sleep Technique": "WaitForSingleObjectEx",
        "HeapEnc": false,
        "Injection": {
            "Alloc": "Win32",
            "Execute": "Win32",
            "Spawn64": "a",
            "Spawn32": "b"
        }
    }))?;
    let listener = http_listener_for_tail();

    // HeapEnc is Archon-only — use "archon" to verify the explicit-false case.
    let bytes = pack_config(&listener, &config)?;
    let mut cursor = bytes.as_slice();
    assert_eq!(read_u32(&mut cursor)?, 5);
    assert_eq!(read_u32(&mut cursor)?, 0);
    assert_eq!(read_u32(&mut cursor)?, 1);
    assert_eq!(read_u32(&mut cursor)?, 1);
    assert_eq!(read_wstring(&mut cursor)?, "a");
    assert_eq!(read_wstring(&mut cursor)?, "b");
    assert_eq!(read_u32(&mut cursor)?, 0);
    assert_eq!(read_u32(&mut cursor)?, 0);
    assert_eq!(read_u32(&mut cursor)?, 0);
    assert_eq!(read_u32(&mut cursor)?, 0);
    assert_eq!(read_u32(&mut cursor)?, 0);
    assert_eq!(read_u32(&mut cursor)?, 0);
    assert_eq!(read_u32(&mut cursor)?, 0); // HeapEnc (explicit false)
    read_u32(&mut cursor)?; // JobExecution (Archon-only)
    read_wstring(&mut cursor)?; // StompDll (Archon-only)
    // Archon-only 字段之后紧跟 HTTP 监听器的 KillDate/WorkingHours。
    assert_eq!(read_u64(&mut cursor)?, 0); // KillDate
    assert_eq!(read_u32(&mut cursor)?, 0); // WorkingHours
    Ok(())
}

#[test]
fn pack_config_job_execution_threadpool_is_packed_as_one() -> Result<(), Box<dyn std::error::Error>>
{
    let config = serde_json::from_value::<Map<String, Value>>(json!({
        "Sleep": "5",
        "Jitter": "0",
        "Sleep Technique": "WaitForSingleObjectEx",
        "JobExecution": "threadpool",
        "Injection": {
            "Alloc": "Win32",
            "Execute": "Win32",
            "Spawn64": "a",
            "Spawn32": "b"
        }
    }))?;
    let listener = http_listener_for_tail();
    let bytes = pack_config(&listener, &config)?;
    let mut cursor = bytes.as_slice();
    // skip sleep, jitter, alloc, execute, spawn64, spawn32, technique, bypass, stackspoof,
    // proxyloading, syscall, amsi, heapenc
    read_u32(&mut cursor)?; // sleep
    read_u32(&mut cursor)?; // jitter
    read_u32(&mut cursor)?; // alloc
    read_u32(&mut cursor)?; // execute
    read_wstring(&mut cursor)?; // spawn64
    read_wstring(&mut cursor)?; // spawn32
    read_u32(&mut cursor)?; // SleepTechnique
    read_u32(&mut cursor)?; // SleepJmpBypass
    read_u32(&mut cursor)?; // StackSpoof
    read_u32(&mut cursor)?; // ProxyLoading
    read_u32(&mut cursor)?; // SysIndirect
    read_u32(&mut cursor)?; // AmsiEtwPatch
    read_u32(&mut cursor)?; // HeapEnc
    assert_eq!(read_u32(&mut cursor)?, 1); // JobExecution: threadpool (Archon-only)
    assert_eq!(read_wstring(&mut cursor)?, ""); // StompDll: auto-select (Archon-only)
    Ok(())
}

#[test]
fn pack_config_stomp_dll_is_packed_as_wstring() -> Result<(), Box<dyn std::error::Error>> {
    let config = serde_json::from_value::<Map<String, Value>>(json!({
        "Sleep": "5",
        "Jitter": "0",
        "Sleep Technique": "WaitForSingleObjectEx",
        "StompDll": "WINMM.DLL",
        "Injection": {
            "Alloc": "Win32",
            "Execute": "Win32",
            "Spawn64": "a",
            "Spawn32": "b"
        }
    }))?;
    let listener = http_listener_for_tail();
    let bytes = pack_config(&listener, &config)?;
    let mut cursor = bytes.as_slice();
    read_u32(&mut cursor)?; // sleep
    read_u32(&mut cursor)?; // jitter
    read_u32(&mut cursor)?; // alloc
    read_u32(&mut cursor)?; // execute
    read_wstring(&mut cursor)?; // spawn64
    read_wstring(&mut cursor)?; // spawn32
    read_u32(&mut cursor)?; // SleepTechnique
    read_u32(&mut cursor)?; // SleepJmpBypass
    read_u32(&mut cursor)?; // StackSpoof
    read_u32(&mut cursor)?; // ProxyLoading
    read_u32(&mut cursor)?; // SysIndirect
    read_u32(&mut cursor)?; // AmsiEtwPatch
    read_u32(&mut cursor)?; // HeapEnc
    assert_eq!(read_u32(&mut cursor)?, 0); // JobExecution: thread (default, Archon-only)
    assert_eq!(read_wstring(&mut cursor)?, "WINMM.DLL"); // StompDll (Archon-only)
    Ok(())
}

#[test]
fn pack_config_writes_explicit_archon_only_field_values() -> Result<(), Box<dyn std::error::Error>>
{
    // The C/ASM pipeline only serves Archon, so HeapEnc, JobExecution, and
    // StompDll are always part of the binary layout.  Explicit request values
    // must be serialised at the positions right after AmsiEtwPatch, followed
    // by the HTTP listener kill date.
    let config = serde_json::from_value::<Map<String, Value>>(json!({
        "Sleep": "5",
        "Jitter": "0",
        "Sleep Technique": "WaitForSingleObjectEx",
        "HeapEnc": true,
        "JobExecution": "threadpool",
        "StompDll": "WINMM.DLL",
        "Injection": {
            "Alloc": "Win32",
            "Execute": "Win32",
            "Spawn64": "a",
            "Spawn32": "b"
        }
    }))?;
    let listener = http_listener_for_tail();
    let bytes = pack_config(&listener, &config)?;
    let mut cursor = bytes.as_slice();
    read_u32(&mut cursor)?; // sleep
    read_u32(&mut cursor)?; // jitter
    read_u32(&mut cursor)?; // alloc
    read_u32(&mut cursor)?; // execute
    read_wstring(&mut cursor)?; // spawn64
    read_wstring(&mut cursor)?; // spawn32
    read_u32(&mut cursor)?; // SleepTechnique
    read_u32(&mut cursor)?; // SleepJmpBypass
    read_u32(&mut cursor)?; // StackSpoof
    read_u32(&mut cursor)?; // ProxyLoading
    read_u32(&mut cursor)?; // SysIndirect
    read_u32(&mut cursor)?; // AmsiEtwPatch
    assert_eq!(read_u32(&mut cursor)?, 1, "HeapEnc=true must be packed as 1");
    assert_eq!(read_u32(&mut cursor)?, 1, "JobExecution=threadpool must be packed as 1");
    assert_eq!(read_wstring(&mut cursor)?, "WINMM.DLL");
    assert_eq!(read_u64(&mut cursor)?, 0); // KillDate
    assert_eq!(read_u32(&mut cursor)?, 0); // WorkingHours
    Ok(())
}
