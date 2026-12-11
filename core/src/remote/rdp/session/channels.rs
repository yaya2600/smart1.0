//! RDP 虚拟通道（CLIPRDR 剪贴板与 DisplayControl 缩放）的意图刷写与超时驱动。
//!
//! 为什么从会话主循环拆出来：通道状态机有各自独立的协议门控（例如 MS-RDPECLIP 1.3.2.1
//! 要求 `Ready` 前不能主动发本地文本通告、DisplayControl 能力包到达后需要间隔重试），
//! 拆出来便于单独阅读与单测。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use ironrdp_cliprdr::CliprdrClient;
use ironrdp_session::ActiveStage;

use super::super::clipboard::{ClipboardBackend, TEXT_FORMATS};
use super::PendingResize;
use crate::remote::REMOTE_LOG_TARGET;

/// 缩放请求在服务端能力包到达后允许重发的最短间隔。
///
/// 真机上 DisplayControl 能力包会先到，但桌面还没完全接管；立刻下发 `MonitorLayout`
/// 会被服务端静默丢弃（实测收不到 `Deactivate All`），隔约 2 秒再发即生效。
const RESIZE_RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// 缩放请求最多下发次数：按 `RESIZE_RETRY_INTERVAL` 约覆盖 10 秒。
/// 超过仍无响应就放弃并记 warn，避免服务端始终不理时请求永久挂着。
const RESIZE_MAX_ATTEMPTS: u32 = 6;

/// 判断此刻是否应当触发 `initiate_copy`。
///
/// 遵循 `[MS-RDPECLIP] 1.3.2.1`：
/// - 初始化阶段服务端发来 `MonitorReady`（`want_format_list == true`）时，客户端必须发
///   `Capabilities + TemporaryDirectory + FormatList` 才能进入 `Ready`；
/// - 非 `MonitorReady` 的本地文本通告（`need_announce == true`）必须在 `ready == true`
///   后才允许下发，避免在握手完成前过早 `initiate_copy` 违反协议顺序。
pub(super) fn should_initiate_copy(
    want_format_list: bool,
    need_announce: bool,
    ready: bool,
) -> bool {
    want_format_list || (need_announce && ready)
}

/// 推进 CLIPRDR 内部超时状态机，把产出的 SVC 消息排进 `outbox`。
pub(super) fn drive_cliprdr_timeouts(
    stage: &mut ActiveStage,
    outbox: &mut VecDeque<Vec<u8>>,
    host: &str,
) {
    let timed_out =
        stage.get_svc_processor_mut::<CliprdrClient>().map(|client| client.drive_timeouts());
    match timed_out {
        Some(Ok(batch)) => match stage.process_svc_processor_messages(batch) {
            Ok(bytes) if !bytes.is_empty() => outbox.push_back(bytes),
            Ok(_) => {}
            Err(error) => debug!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 剪贴板超时消息编码失败"
            ),
        },
        Some(Err(error)) => debug!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            %error,
            "RDP 剪贴板超时驱动失败（不影响文本收发）"
        ),
        None => {}
    }
}

/// 把剪贴板后端累积的意图转成 SVC 消息塞进 `outbox`。
///
/// 为什么必须在会话循环里做：CLIPRDR 回调只拿得到 `&mut backend`，拿不到
/// `&mut Cliprdr`，发包只能回到持有 `ActiveStage` 的这一侧。每轮循环顶部调用一次，
/// 上一轮读包/输入产生的意图就在这一轮写出，延迟不超过一次循环。
pub(super) fn flush_cliprdr_actions(
    stage: &mut ActiveStage,
    outbox: &mut VecDeque<Vec<u8>>,
    host: &str,
) {
    let mut batches = Vec::new();

    let Some(client) = stage.get_svc_processor_mut::<CliprdrClient>() else {
        return;
    };

    let ready = client.is_ready();

    // ① 读一次状态。所有排队的文本应答、文件应答与文件拉取请求一次性按 FIFO 取走，
    //    避免连续请求覆盖丢失。
    let Some((
        want_format_list,
        has_pending_text,
        pending_files,
        supports_file_clip,
        need_announce,
        responses,
        file_responses,
        file_requests,
        want_paste_format,
    )) = client.downcast_backend_mut::<ClipboardBackend>().map(|backend| {
        let responses =
            if ready { std::mem::take(&mut backend.pending_responses) } else { VecDeque::new() };
        let file_responses = if ready {
            std::mem::take(&mut backend.pending_file_responses)
        } else {
            VecDeque::new()
        };
        let file_requests = if ready {
            std::mem::take(&mut backend.pending_file_requests)
        } else {
            VecDeque::new()
        };
        (
            backend.want_format_list,
            backend.pending_text_chars().is_some(),
            backend.pending_file_descriptors(),
            backend.supports_file_clipboard(),
            backend.pending_local.is_some() && !backend.announced,
            responses,
            file_responses,
            file_requests,
            backend.want_paste_format,
        )
    })
    else {
        return;
    };

    // 进 Ready 是剪贴板能收发的前提；只在第一次打印，避免每次 flush 刷屏。
    if ready
        && let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>()
        && !backend.ready_logged
    {
        backend.ready_logged = true;
        info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 剪贴板通道已就绪（Ready）");
    }

    // ② 通告本地格式表。
    //    - 握手阶段（`!ready && want_format_list`）：`initiate_file_copy` 要求先 Ready，
    //      因此握手先发文本或空格式表，文件留到 Ready 后下一轮立刻 `initiate_file_copy`；
    //    - Ready 后：本地内容为文件时走 `initiate_file_copy`，为文本时走 `initiate_copy`。
    if should_initiate_copy(want_format_list, need_announce, ready) {
        if ready && let Some(descriptors) = pending_files {
            if !supports_file_clip {
                if let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>() {
                    backend.want_format_list = false;
                    backend.announced = true;
                }
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    files = descriptors.len(),
                    "RDP 远端未协商 STREAM_FILECLIP_ENABLED，无法通告本地文件剪贴板"
                );
            } else {
                let count = descriptors.len();
                match client.initiate_file_copy(descriptors) {
                    Ok(messages) => {
                        if let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>() {
                            backend.want_format_list = false;
                            backend.announced = true;
                        }
                        info!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            entries = count,
                            "RDP 剪贴板已向远端通告本地文件列表"
                        );
                        batches.push(messages);
                    }
                    Err(error) => warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        %error,
                        "RDP 文件剪贴板通告失败"
                    ),
                }
            }
        } else {
            let formats: &[_] = if has_pending_text { &TEXT_FORMATS } else { &[] };
            match client.initiate_copy(formats) {
                Ok(messages) => {
                    let mut announced_chars = 0usize;
                    if let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>() {
                        backend.want_format_list = false;
                        if let Some(chars) = backend.pending_text_chars() {
                            backend.announced = true;
                            announced_chars = chars;
                        }
                    }
                    if need_announce && ready && has_pending_text {
                        info!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            chars = announced_chars,
                            "RDP 剪贴板已向远端通告本地文本"
                        );
                    }
                    batches.push(messages);
                }
                Err(error) => warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    %error,
                    "RDP 剪贴板格式表发送失败"
                ),
            }
        }
    }

    // ③ 顺序回应所有排队的远端文本取数请求与文件内容请求（仅在 Ready 后取出）。
    for response in responses {
        match client.submit_format_data(response) {
            Ok(messages) => batches.push(messages),
            Err(error) => warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 剪贴板应答发送失败"
            ),
        }
    }
    for file_response in file_responses {
        match client.submit_file_contents(file_response) {
            Ok(messages) => batches.push(messages),
            Err(error) => warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 文件剪贴板内容应答发送失败"
            ),
        }
    }

    // ④ 拉取远端文本或文件列表（FileGroupDescriptorW）。没 Ready 就保留 `want_paste_format`。
    if let Some(format_id) = want_paste_format
        && ready
    {
        match client.initiate_paste(format_id) {
            Ok(messages) => {
                if let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>() {
                    backend.want_paste_format = None;
                    backend.pending_paste_formats.push_back(format_id);
                }
                info!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    format_id = format_id.value(),
                    "RDP 剪贴板已向远端请求剪贴板数据"
                );
                batches.push(messages);
            }
            Err(error) => warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                format_id = format_id.value(),
                %error,
                "RDP 剪贴板拉取远端数据失败"
            ),
        }
    }

    // ⑤ 下发远端文件分块拉取请求（SIZE / RANGE），每轮循环零延迟流水推进。
    for file_request in file_requests {
        match client.request_file_contents(file_request) {
            Ok(messages) => batches.push(messages),
            Err(error) => warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 文件剪贴板发送文件内容请求失败"
            ),
        }
    }

    for batch in batches {
        match stage.process_svc_processor_messages(batch) {
            Ok(bytes) if !bytes.is_empty() => outbox.push_back(bytes),
            Ok(_) => {}
            Err(error) => warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 剪贴板消息编码失败"
            ),
        }
    }
}

/// 尝试把排队中的缩放请求编码进 `outbox`。
///
/// 返回 `true` 表示这条请求已有结论（重试耗尽，或通道根本不存在 / 参数非法），
/// 调用方可以清空 `pending`；返回 `false` 表示请求还要留在队列里继续等。
pub(super) fn flush_pending_resize(
    stage: &mut ActiveStage,
    pending: &mut Option<PendingResize>,
    outbox: &mut VecDeque<Vec<u8>>,
    host: &str,
) -> bool {
    let Some(request) = pending.as_mut() else {
        return true;
    };
    match stage.display_control_ready() {
        // 通道压根没挂：重试也不会变好，直接放弃并说明原因。
        None => {
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                width = request.width,
                height = request.height,
                "RDP 未注册 DisplayControl 通道，本次缩放请求已忽略"
            );
            return true;
        }
        // 通道在等能力包：保留请求，下一轮收包或节拍到期后再试。
        Some(false) => {
            debug!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                width = request.width,
                height = request.height,
                "RDP DisplayControl 能力包未到，缩放请求已排队"
            );
            return false;
        }
        Some(true) => {}
    }
    // 能力包到了也要给服务端留接管桌面的时间：未到重发点就继续等。
    if Instant::now() < request.next_attempt {
        return false;
    }
    match stage.encode_resize(u32::from(request.width), u32::from(request.height), None, None) {
        Some(Ok(bytes)) if bytes.is_empty() => true,
        Some(Ok(bytes)) => {
            info!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                width = request.width,
                height = request.height,
                bytes = bytes.len(),
                attempt = request.attempts + 1,
                "RDP 缩放请求已下发，等待服务端重建激活"
            );
            outbox.push_back(bytes);
            request.attempts += 1;
            request.next_attempt = Instant::now() + RESIZE_RETRY_INTERVAL;
            if request.attempts >= RESIZE_MAX_ATTEMPTS {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    width = request.width,
                    height = request.height,
                    attempts = request.attempts,
                    "RDP 缩放多次下发后仍未收到重建激活，放弃本次请求"
                );
                true
            } else {
                false
            }
        }
        Some(Err(error)) => {
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                %error,
                "RDP 编码缩放请求失败"
            );
            true
        }
        None => {
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                width = request.width,
                height = request.height,
                "RDP DisplayControl 已就绪但缩放编码返回空"
            );
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cliprdr_announce_requires_ready_unless_monitor_ready_requested() {
        assert!(!should_initiate_copy(false, true, false), "未 Ready 前不得主动通告本地剪贴板");
        assert!(should_initiate_copy(false, true, true), "Ready 后应允许通告本地剪贴板");
        assert!(should_initiate_copy(true, false, false), "MonitorReady 握手阶段必须允许发格式表");
        assert!(should_initiate_copy(true, true, false));
        assert!(!should_initiate_copy(false, false, true));
    }
}
