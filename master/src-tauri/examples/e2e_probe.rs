//! 端到端联调探针（不作为交付代码，仅本地验证用）。
//!
//! 目的：用与 master/src-tauri/src/api.rs 完全相同的 reqwest 配置和请求体
//! 组装方式，向真实 teamserver 下发任务并取回输出，从而证明
//! 「UI 请求体 -> Rust 代理 -> teamserver -> agent -> output」这条链路是通的。
//!
//! 运行：
//!   $env:MASTER_TLS_TEST_FINGERPRINT="<64位十六进制>"
//!   cargo run -p master --example e2e_probe
//!
//! 不设置指纹时按系统 CA 校验，自签证书会被拒绝（这是预期行为）。
use std::time::Duration;

const BASE_URL: &str = "https://127.0.0.1:40056";
const API_KEY: &str = "changeme-api-key";
const AGENT_ID: &str = "FF3D341F";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 与交付代码走同一条 TLS 策略：配置了指纹就只信该叶子证书，
    // 未配置时按系统 CA 校验。这里刻意不提供“无条件信任”的开关。
    let fingerprint = std::env::var("MASTER_TLS_TEST_FINGERPRINT").unwrap_or_default();
    let fingerprint = fingerprint.trim();
    let mut builder = reqwest::Client::builder().timeout(Duration::from_millis(10_000));
    if !fingerprint.is_empty() {
        let tls_config = master_lib::tls::build_pinned_client_config(fingerprint)?;
        builder = builder.use_preconfigured_tls(tls_config);
        println!("[0] TLS 策略: 固定指纹 {fingerprint}");
    } else {
        println!("[0] TLS 策略: 系统 CA（未设置 MASTER_TLS_TEST_FINGERPRINT）");
    }
    let client = builder.build()?;

    let agents =
        client.get(format!("{BASE_URL}/api/v1/agents")).header("x-api-key", API_KEY).send().await?;
    let agents_body = agents.text().await?;
    let list: Vec<serde_json::Value> = serde_json::from_str(&agents_body)?;
    println!("[1] GET /api/v1/agents -> {} agents", list.len());
    let active: Vec<&serde_json::Value> =
        list.iter().filter(|a| a["Active"].as_bool() == Some(true)).collect();
    println!("[1b] active agents -> {}", active.len());
    for a in &active {
        println!("     AgentID={} proc={} host={}", a["AgentID"], a["ProcessName"], a["Hostname"]);
    }

    let cmd_tail = "/c whoami";
    let args = format!(
        "0;TRUE;TRUE;C:\\Windows\\System32\\cmd.exe;{}",
        base64_encode(cmd_tail.as_bytes())
    );
    let body = serde_json::json!({
        "TaskID": "",
        "CommandID": "4112",
        "CommandLine": "whoami",
        "DemonID": AGENT_ID,
        "SubCommand": "create",
        "Args": args,
    });
    println!("[2] POST /api/v1/agents/{AGENT_ID}/task");
    println!("    body = {body}");

    let resp = client
        .post(format!("{BASE_URL}/api/v1/agents/{AGENT_ID}/task"))
        .header("x-api-key", API_KEY)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await?;
    println!("[3] POST /task -> HTTP {status}");
    println!("    resp = {text}");
    if !status.is_success() {
        return Err(format!("task rejected: {status} {text}").into());
    }

    for attempt in 1..=10u32 {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let out = client
            .get(format!("{BASE_URL}/api/v1/agents/{AGENT_ID}/output"))
            .header("x-api-key", API_KEY)
            .send()
            .await?;
        let out_text = out.text().await?;
        let page: serde_json::Value = serde_json::from_str(&out_text)?;
        let entries = page["entries"].as_array().cloned().unwrap_or_default();
        println!("[4] poll {attempt} -> {} entries", entries.len());
        if !entries.is_empty() {
            for e in entries.iter().rev().take(3).rev() {
                println!(
                    "    id={} type={} cmd={} exit={} out={:?}",
                    e["id"], e["response_type"], e["command_line"], e["exit_code"], e["output"]
                );
            }
            println!("[OK] UI body -> Rust proxy config -> teamserver -> agent -> output: PASS");
            return Ok(());
        }
    }
    Err("agent did not respond within 15s".into())
}

/// 标准 base64（带填充），与 agentApi.ts 的 base64FromUtf8 输出逐字节一致。
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}
