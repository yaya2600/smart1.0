//! DisplayControl（MS-RDPEDISP）动态通道的客户端注册。
//!
//! 为什么单独成文件：`config.rs` 只负责 42 字段的协商配置，动态通道是握手阶段的
//! 另一件事；混进去会让 `build_config` 的职责变模糊。这里只造 `DrdynvcClient`
//! 并挂上 DisplayControl 客户端，交付给 `session::handshake` 用。
//!
//! 关键点：DRDYNVC 必须在握手前用 `ClientConnector::with_static_channel` 挂上，
//! DisplayControl 再作为它的 dynamic channel 注册；否则 `ActiveStage::encode_resize`
//! 拿不到 `DisplayControlClient`，缩放请求永远返回 `None`（只会改本地视口）。

use std::sync::atomic::{AtomicBool, Ordering};

use ironrdp_core::impl_as_any;
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_dvc::{DrdynvcClient, DvcClientProcessor, DvcMessage, DvcProcessor};
use ironrdp_pdu::PduResult;
use ironrdp_rdpsnd::client::{RdpsndDvc, RdpsndDvcState};
use tracing::info;

use crate::remote::REMOTE_LOG_TARGET;

/// 音频 DVC 通道包装器：在服务端打开通道与收到首包时打 INFO 证据日志。
#[derive(Debug)]
struct AudioDvcChannel {
    /// 上游 `RdpsndDvc` 状态机（`AUDIO_PLAYBACK_DVC` 或 `AUDIO_PLAYBACK_LOSSY_DVC`）。
    inner: RdpsndDvc,
    /// 首包是否已记过 INFO；避免后续每块 wave 刷屏。
    logged_first_pdu: AtomicBool,
}

impl AudioDvcChannel {
    fn new(inner: RdpsndDvc) -> Self {
        Self { inner, logged_first_pdu: AtomicBool::new(false) }
    }
}

impl_as_any!(AudioDvcChannel);

impl DvcProcessor for AudioDvcChannel {
    fn channel_name(&self) -> &str {
        self.inner.channel_name()
    }

    fn start(&mut self, channel_id: u32) -> PduResult<Vec<DvcMessage>> {
        info!(
            target: REMOTE_LOG_TARGET,
            channel_id,
            channel_name = self.inner.channel_name(),
            "RDP 音频 DVC 通道已由服务端打开"
        );
        self.inner.start(channel_id)
    }

    fn process(&mut self, channel_id: u32, payload: &[u8]) -> PduResult<Vec<DvcMessage>> {
        if !self.logged_first_pdu.swap(true, Ordering::Relaxed) {
            info!(
                target: REMOTE_LOG_TARGET,
                channel_id,
                channel_name = self.inner.channel_name(),
                bytes = payload.len(),
                "RDP 音频 DVC 通道已收到服务端首包"
            );
        }
        self.inner.process(channel_id, payload)
    }

    fn close(&mut self, channel_id: u32) {
        self.inner.close(channel_id);
    }
}

impl DvcClientProcessor for AudioDvcChannel {}

/// 造一个已注册 DisplayControl 与音频 DVC 的 DRDYNVC 静态通道。
///
/// 这里挂 `AUDIO_PLAYBACK_DVC` 与 `AUDIO_PLAYBACK_LOSSY_DVC` 两条动态通道；
/// 静态 `RDPSND` 由 `session::handshake` 另挂一条。原因：Windows 8+ 只有在多传输
/// UDP 隧道建立后才开音频 DVC，我们没有隧道，服务端会退回静态通道。三条并行挂，
/// 哪条协商成功就走哪条，不会再出现「DVC 协商成功但一块 wave 都收不到」的空转。
///
/// 回调里只记录服务端能力、不主动改尺寸：缩放由用户在界面上拖动触发
/// `SessionCommand::Resize` 统一下发，回调里再抢着设尺寸会和服务端布局打架。
/// 两条音频 DVC 必须共享同一个 `RdpsndDvcState`：格式在 `AUDIO_PLAYBACK_DVC`
/// 上协商，服务端也可能打开 `AUDIO_PLAYBACK_LOSSY_DVC` 复用同一份格式表；
/// 两者共用状态可避免服务端创建 lossy 通道时回 `NO_LISTENER`，而音频桥接层只转发
/// 协商出的音频负载（自动解码为 PCM16）。
pub(super) fn build_drdynvc(audio: RdpsndDvcState) -> DrdynvcClient {
    // 为什么这里用工厂注册而不是 `with_dynamic_channel`：
    // 后者内部注册的是 `OnceListener`，它的 `create()` 一进来就 `self.inner.take()`，
    // 同一个通道名第二次收到 DYNVC_CREATE_REQ 时已经没有实例可取，直接回 `NO_LISTENER`。
    // 真机表现：首次建连能收到通道创建，服务端重开音频 DVC（音频设备变化、会话恢复）
    // 之后声音永久哑掉。工厂每次 Create 都新造一个实例，重开多少次都能应答。
    DrdynvcClient::new()
        .with_dynamic_channel_factory(ironrdp_rdpsnd::client::DVC_CHANNEL_NAME, {
            let state = audio.clone();
            move || AudioDvcChannel::new(state.channel())
        })
        .with_dynamic_channel_factory(ironrdp_rdpsnd::client::LOSSY_DVC_CHANNEL_NAME, {
            let state = audio.clone();
            move || AudioDvcChannel::new(state.lossy_channel())
        })
        .with_dynamic_channel_factory(ironrdp_displaycontrol::CHANNEL_NAME, display_control_client)
}

/// 造 DisplayControl 客户端；单独成函数是为了单测能直接检查 `ready()` 状态。
fn display_control_client() -> DisplayControlClient {
    DisplayControlClient::new(|capabilities| {
        info!(
            target: REMOTE_LOG_TARGET,
            max_num_monitors = capabilities.max_num_monitors(),
            max_monitor_area = capabilities.max_monitor_area(),
            "RDP DisplayControl 能力已收到，远端缩放通道可用"
        );
        // 不回任何 PDU：客户端能力已经在通道启动时发过，这里只等布局请求。
        Ok(Vec::new())
    })
}

#[cfg(test)]
mod tests {
    use ironrdp_core::encode_vec;
    use ironrdp_displaycontrol::pdu::{DisplayControlCapabilities, DisplayControlPdu};
    use ironrdp_dvc::DvcProcessor;

    use super::*;

    /// 测试用通道 id；只要非零，具体值不影响解析。
    const TEST_CHANNEL_ID: u32 = 1;
    /// 测试能力里的显示器数量：单显示器布局。
    const TEST_MAX_MONITORS: u32 = 1;
    /// 测试能力：单显示器、3840x2400 的 4K 面积（上游默认值同源）。
    const TEST_MONITOR_FACTOR_A: u32 = 3840;
    /// 同上，纵向系数。
    const TEST_MONITOR_FACTOR_B: u32 = 2400;
    /// 测试声音通道容量：只验证注册，不需要真实回放。
    const TEST_AUDIO_CAPACITY: usize = 1;

    /// 造一个可注册的声音状态；接收端立即丢弃，测试里不看数据。
    fn test_audio_client() -> RdpsndDvcState {
        let (tx, _rx) = tokio::sync::mpsc::channel(TEST_AUDIO_CAPACITY);
        RdpsndDvcState::new(Box::new(super::super::audio::AudioBackend::new(tx, "test")))
    }

    #[test]
    fn drdynvc_carries_display_control_client() {
        let drdynvc = build_drdynvc(test_audio_client());
        assert!(
            drdynvc.has_registered_dvc::<DisplayControlClient>(),
            "DRDYNVC 必须已挂 DisplayControl，否则缩放请求不会下发"
        );
    }

    #[test]
    fn drdynvc_carries_audio_client() {
        let drdynvc = build_drdynvc(test_audio_client());
        assert!(
            drdynvc.has_registered_dvc::<AudioDvcChannel>(),
            "DRDYNVC 必须已挂声音客户端，否则远端不会开 AUDIO_PLAYBACK_DVC"
        );
    }

    #[test]
    fn display_control_not_ready_before_capabilities() {
        let client = display_control_client();
        assert!(!client.ready(), "没收到服务端能力前通道不可用");
    }

    #[test]
    fn display_control_ready_after_capabilities() {
        let mut client = display_control_client();
        let capabilities = DisplayControlCapabilities::new(
            TEST_MAX_MONITORS,
            TEST_MONITOR_FACTOR_A,
            TEST_MONITOR_FACTOR_B,
        )
        .expect("单显示器能力值应合法");
        let bytes =
            encode_vec(&DisplayControlPdu::from(capabilities)).expect("能力 PDU 应编码成功");
        client.process(TEST_CHANNEL_ID, &bytes).expect("能力 PDU 应解析成功");
        assert!(client.ready(), "收到能力后通道应就绪");
    }
}
