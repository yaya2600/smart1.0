//! Each mode runs in its own standalone process so the upstream library is
//! not exercised on the Rust test harness worker thread.

use std::process::Command;

fn run_mode(mode: &str, worker_thread: bool) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hypnus-spike"));
    command.arg(mode);
    if worker_thread {
        command.arg("thread");
    }
    let output = command.output().expect("spawn hypnus-spike");
    assert!(
        output.status.success(),
        "mode {mode} thread={worker_thread} failed: status={:?} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("restored=true"),
        "mode {mode} thread={worker_thread} did not restore the buffer: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn upstream_timer_restores_buffer_in_process() {
    run_mode("timer", false);
    run_mode("timer", true);
}

#[test]
fn upstream_wait_restores_buffer_in_process() {
    run_mode("wait", false);
    run_mode("wait", true);
}

#[test]
fn upstream_foliage_restores_buffer_in_process() {
    run_mode("foliage", false);
    run_mode("foliage", true);
}
