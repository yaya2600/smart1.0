//! 屏幕帧拉取端点测试：meta / frame / keyframe 三条 REST 路径。
//!
//! 注意：`FrameSink::global()` 是进程级共享槽，用例之间必须使用不同 agent id，
//! 并在结束时调用 `forget_agent` 清空，避免互相污染。

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use tower::ServiceExt;

use red_cell_common::demon::{ScreenFrame, ScreenFrameFlags};

use super::helpers::{read_json, test_router};
use crate::frame_sink::FrameSink;

/// 用例专用 agent id：取一个不太可能与其它用例碰撞的值。
const TEST_AGENT_ID: u32 = 0x5C12_3456;

/// 第二个用例专用 agent id（避免与 `TEST_AGENT_ID` 共用状态）。
const SECOND_AGENT_ID: u32 = 0x5C12_3457;

/// 构造一帧完整的关键帧，负载是任意可辨识字节。
fn sample_frame(frame_seq: u32) -> ScreenFrame {
    ScreenFrame {
        frame_seq,
        capture_ts_us: 1_700_000_000_000_000,
        flags: ScreenFrameFlags::keyframe(),
        fragment_index: 0,
        fragment_total: 1,
        payload: vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x4D, 0x00, 0x28],
    }
}

/// 清掉用例写入的全局槽状态。
fn forget(agent_id: u32) {
    FrameSink::global().forget_agent(agent_id);
}

#[tokio::test]
async fn screen_meta_without_frame_reports_empty_slot() {
    let agent_id = TEST_AGENT_ID;
    forget(agent_id);

    let app = test_router().await;
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/screen/{agent_id:08X}/meta"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;

    assert_eq!(body["codec"], "h264");
    assert_eq!(body["format"], "annexb");
    assert_eq!(body["frame_prefix_bytes"], 1);
    assert_eq!(body["keyframe_flag"], 1);
    assert_eq!(body["has_frame"], false);
    assert_eq!(body["stats"]["received_frames"], 0);
    assert_eq!(body["stats"]["stored_frames"], 0);
    assert_eq!(body["stats"]["malformed_frames"], 0);

    forget(agent_id);
}

#[tokio::test]
async fn screen_frame_without_frame_returns_204() {
    let agent_id = SECOND_AGENT_ID;
    forget(agent_id);

    let app = test_router().await;
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/screen/{agent_id:08X}/frame"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.expect("body bytes");
    assert!(bytes.is_empty(), "204 响应体必须为空");

    forget(agent_id);
}

#[tokio::test]
async fn screen_frame_returns_flags_prefix_and_payload() {
    let agent_id = TEST_AGENT_ID;
    forget(agent_id);

    let frame = sample_frame(7);
    FrameSink::global().ingest(agent_id, frame.clone());

    let app = test_router().await;
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/screen/{agent_id:08X}/frame"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
    assert_eq!(
        response.headers().get("x-screen-frame-seq").and_then(|v| v.to_str().ok()),
        Some("7")
    );
    assert_eq!(
        response.headers().get("x-screen-capture-ts-us").and_then(|v| v.to_str().ok()),
        Some("1700000000000000")
    );

    let bytes = to_bytes(response.into_body(), usize::MAX).await.expect("body bytes");

    // 线上格式：[1 字节 flags][Annex-B 负载]
    assert_eq!(bytes.len(), 1 + frame.payload.len());
    assert_eq!(bytes[0], frame.flags.bits());
    assert_eq!(&bytes[1..], frame.payload.as_slice());

    forget(agent_id);
}

#[tokio::test]
async fn screen_keyframe_registers_request() {
    let agent_id = SECOND_AGENT_ID;
    forget(agent_id);
    // 先消费掉可能残留的请求，保证断言只看本次 POST 的结果。
    let _ = FrameSink::global().take_keyframe_request(agent_id);

    let app = test_router().await;
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/screen/{agent_id:08X}/keyframe"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"reason":"render-freeze"}"#))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["requested"], true);
    assert!(FrameSink::global().take_keyframe_request(agent_id));
    // 请求是「一次性的」：取走后必须复位。
    assert!(!FrameSink::global().take_keyframe_request(agent_id));

    forget(agent_id);
}

#[tokio::test]
async fn screen_keyframe_accepts_missing_body() {
    let agent_id = TEST_AGENT_ID;
    forget(agent_id);

    let app = test_router().await;
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/screen/{agent_id:08X}/keyframe"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = read_json(response).await;
    assert_eq!(body["requested"], true);

    forget(agent_id);
}

#[tokio::test]
async fn screen_meta_rejects_invalid_agent_id() {
    let app = test_router().await;
    let response = app
        .oneshot(
            Request::builder()
                .uri("/screen/not-a-hex-id/meta")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
