use super::*;

#[tokio::test]
async fn build_payload_compiler_exits_nonzero_returns_command_failed()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let nasm_ok = StubBehaviour::nasm_ok();
    let gcc_fail = StubBehaviour::failing("stub compiler error");
    let (service, listener, request) = setup_build_fixture(&temp, nasm_ok, gcc_fail)?;

    let error = service
        .build_payload(&listener, &request, None, |_| {})
        .await
        .expect_err("a compiler that exits non-zero must produce an error");

    assert!(
        matches!(error, PayloadBuildError::CommandFailed { .. }),
        "expected CommandFailed, got {error:?}"
    );
    Ok(())
}

#[tokio::test]
async fn build_payload_assembler_exits_nonzero_returns_command_failed()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let nasm_fail = StubBehaviour::failing("stub assembler error");
    let gcc_ok = StubBehaviour::gcc_ok();
    let (service, listener, request) = setup_build_fixture(&temp, nasm_fail, gcc_ok)?;

    let error = service
        .build_payload(&listener, &request, None, |_| {})
        .await
        .expect_err("an assembler that exits non-zero must produce an error");

    assert!(
        matches!(error, PayloadBuildError::CommandFailed { .. }),
        "expected CommandFailed, got {error:?}"
    );
    Ok(())
}

#[tokio::test]
async fn build_payload_compiler_failure_populates_diagnostics()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let nasm_ok = StubBehaviour::nasm_ok();
    let gcc_fail = StubBehaviour::failing("src/Demon.c:42:8: error: 'foo' undeclared");
    let (service, listener, request) = setup_build_fixture(&temp, nasm_ok, gcc_fail)?;

    let error = service
        .build_payload(&listener, &request, None, |_| {})
        .await
        .expect_err("compiler failure must yield an error");

    match error {
        PayloadBuildError::CommandFailed { ref diagnostics, ref stderr_tail, .. } => {
            assert_eq!(diagnostics.len(), 1, "one GCC diagnostic should be parsed");
            let d = &diagnostics[0];
            assert_eq!(d.filename, "src/Demon.c");
            assert_eq!(d.line, 42);
            assert_eq!(d.column, Some(8));
            assert_eq!(d.severity, "error");
            assert!(d.message.contains("'foo' undeclared"));
            assert!(
                stderr_tail.iter().any(|line| line.contains("'foo' undeclared")),
                "raw stderr tail should contain the parsed diagnostic line, got {stderr_tail:?}",
            );
        }
        other => panic!("expected CommandFailed, got {other:?}"),
    }
    Ok(())
}

#[tokio::test]
async fn build_payload_compiler_failure_surfaces_unstructured_stderr()
-> Result<(), Box<dyn std::error::Error>> {
    // Real-world regression: the compiler prints a fatal error that does not
    // match the `filename:line:col: severity: message` pattern (e.g. linker
    // output, missing headers, or `cc1: error: ...`). Previously these lines
    // were silently dropped because `parse_compiler_diagnostic` rejected them,
    // leaving operators staring at `exit 1` with no context. The stderr_tail
    // field must capture these lines verbatim.
    let temp = TempDir::new()?;
    let nasm_ok = StubBehaviour::nasm_ok();
    let gcc_fail = StubBehaviour::failing(
        "cc1: fatal error: include/windows.h: No such file or directory\ncompilation terminated.",
    );
    let (service, listener, request) = setup_build_fixture(&temp, nasm_ok, gcc_fail)?;

    let error = service
        .build_payload(&listener, &request, None, |_| {})
        .await
        .expect_err("compiler failure must yield an error");

    match error {
        PayloadBuildError::CommandFailed { diagnostics, stderr_tail, .. } => {
            // Unstructured stderr lines do not produce structured diagnostics
            // under the current parser — that is the scenario this test guards.
            assert!(
                diagnostics.is_empty(),
                "unstructured stderr should not produce diagnostics, got {diagnostics:?}",
            );
            assert!(
                stderr_tail
                    .iter()
                    .any(|line| line.contains("windows.h: No such file or directory")),
                "stderr_tail must preserve raw fatal error, got {stderr_tail:?}",
            );
            assert!(
                stderr_tail.iter().any(|line| line.contains("compilation terminated")),
                "stderr_tail must include all stderr lines in order, got {stderr_tail:?}",
            );
        }
        other => panic!("expected CommandFailed, got {other:?}"),
    }
    Ok(())
}

#[tokio::test]
async fn build_payload_stderr_tail_caps_line_count() -> Result<(), Box<dyn std::error::Error>> {
    // Guard against unbounded memory/audit-log growth: a verbose compiler run
    // can spew thousands of lines; we keep only the first MAX_STDERR_TAIL_LINES
    // because the first fatal error is what the operator needs to see.
    let temp = TempDir::new()?;
    let nasm_ok = StubBehaviour::nasm_ok();
    // Emit 200 stderr lines, then exit 1. The tail must cap at 50.
    let noise = (1..=200).map(|i| format!("noise line {i}")).collect::<Vec<_>>().join("\n");
    let gcc_fail = StubBehaviour::failing(noise);
    let (service, listener, request) = setup_build_fixture(&temp, nasm_ok, gcc_fail)?;

    let error = service
        .build_payload(&listener, &request, None, |_| {})
        .await
        .expect_err("compiler failure must yield an error");

    match error {
        PayloadBuildError::CommandFailed { stderr_tail, .. } => {
            assert_eq!(
                stderr_tail.len(),
                crate::payload_builder::MAX_STDERR_TAIL_LINES,
                "stderr_tail must be capped at MAX_STDERR_TAIL_LINES",
            );
            assert!(
                stderr_tail.first().is_some_and(|l| l.contains("noise line 1")),
                "first captured line should be the earliest stderr output",
            );
        }
        other => panic!("expected CommandFailed, got {other:?}"),
    }
    Ok(())
}

/// Cargo 的根因通常出现在依赖编译日志中间，最后一行只剩
/// “could not compile xxx”。预览必须优先展示 error / note 行，
/// 否则运维会被无关的收尾信息误导。
#[test]
fn stderr_preview_prefers_root_cause_error_lines() {
    let tail = vec![
        "   Compiling cfg-if v1.0.4".to_owned(),
        "error[E0463]: can't find crate for `core`".to_owned(),
        "  = note: the `x86_64-unknown-linux-gnu` target may not be installed".to_owned(),
        "warning: build failed, waiting for other jobs to finish...".to_owned(),
        "error: could not compile `cfg-if` (lib) due to 1 previous error".to_owned(),
    ];

    let preview = crate::payload_builder::format_stderr_preview(&tail);

    assert!(
        preview.contains("can't find crate for `core`"),
        "preview must surface the root-cause error line, got: {preview}",
    );
    assert!(
        preview.contains("target may not be installed"),
        "preview must include the actionable note, got: {preview}",
    );
}
