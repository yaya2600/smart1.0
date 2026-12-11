//! 声音输出（RDPSND）宿主侧桥接。
//!
//! 两条通道并行挂：静态 `RDPSND` 与 `AUDIO_PLAYBACK_DVC`。
//! 为什么必须都挂：Windows 8+ 只有多传输 UDP 隧道建立后才会开音频 DVC；
//! 我们的连接没有 UDP 隧道，服务端会退回静态 `RDPSND`。只挂 DVC 的结果是
//! 协商成功却永远收不到 wave，听感上就是“声音不可用”。
//!
//! 这里只做一件事：把协商好的 PCM 数据块按到达顺序塞进通道，前端用
//! `AudioContext` 排队回放。解码、抖动缓冲、重采样、静音都在前端，本层不碰
//! 音频设备，因此不会因为声卡初始化失败拖住 RDP 会话线程。
//!
//! 转发的是「服务端协商出来的任意 PCM16 组合」：44.1k、单声道照转，每块前面拼
//! 8 字节裸头（采样率 / 声道数 / 位深，全部小端）。旧实现把非 48k 立体声整块
//! 丢掉，正是「协商成功但没声音」的另一半原因。非 16 bit（AAC/OPUS/24bit）本层不转，
//! 协商阶段直接跳过并打日志；Windows 的 RDPSND wave 表默认提供 PCM16。

use std::borrow::Cow;
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use ironrdp_core::impl_as_any;
use ironrdp_pdu::PduResult;
use ironrdp_pdu::gcc::{ChannelName, ChannelOptions};
use ironrdp_rdpsnd::client::{Rdpsnd, RdpsndClientHandler};
use ironrdp_rdpsnd::codec::AudioDecoder;
use ironrdp_rdpsnd::pdu::{AudioFormat, PitchPdu, VolumePdu, WaveFormat};
use ironrdp_svc::{CompressionCondition, SvcClientProcessor, SvcMessage, SvcProcessor};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::remote::REMOTE_LOG_TARGET;

/// 静态 `rdpsnd` 通道包装器：补齐与 Windows mstsc / FreeRDP 一致的通道选项并记录首包到达。
///
/// 上游 `ironrdp_rdpsnd::client::Rdpsnd` 沿用 `SvcProcessor::channel_options` 默认空位；
/// 在 GCC Client Network Data 里补上 `INITIALIZED | ENCRYPT_RDP` 可提高与 Windows RDS
/// 音频重定向的兼容性，同时在首包到达时留一条 INFO 证据便于区分「服务端未推流」与「协商失败」。
#[derive(Debug)]
pub(super) struct AudioSvcChannel {
    /// 上游 RDPSND 协议状态机。
    inner: Rdpsnd,
    /// 首包是否已记过 INFO；避免后续每块音频刷爆日志。
    logged_first_pdu: AtomicBool,
}

impl AudioSvcChannel {
    /// 包装一个已建好的静态 `Rdpsnd` 处理器。
    pub(super) fn new(inner: Rdpsnd) -> Self {
        Self { inner, logged_first_pdu: AtomicBool::new(false) }
    }
}

impl_as_any!(AudioSvcChannel);

impl SvcProcessor for AudioSvcChannel {
    fn channel_name(&self) -> ChannelName {
        self.inner.channel_name()
    }

    fn compression_condition(&self) -> CompressionCondition {
        self.inner.compression_condition()
    }

    fn channel_options(&self) -> ChannelOptions {
        ChannelOptions::INITIALIZED | ChannelOptions::ENCRYPT_RDP
    }

    fn process(&mut self, payload: &[u8]) -> PduResult<Vec<SvcMessage>> {
        if !self.logged_first_pdu.swap(true, Ordering::Relaxed) {
            info!(
                target: REMOTE_LOG_TARGET,
                bytes = payload.len(),
                "RDP 静态 RDPSND 通道已收到服务端首包"
            );
        }
        self.inner.process(payload)
    }
}

impl SvcClientProcessor for AudioSvcChannel {}

/// 通告给服务端的采样率（Hz）。
///
/// 48 kHz 是现代 Windows 的默认混音率，选它可以让服务端少做一次重采样；
/// 前端 `AudioContext` 也按这个值建，避免浏览器再做率转换。
const AUDIO_SAMPLE_RATE_HZ: u32 = 48_000;

/// 声道数：立体声。单声道会丢掉远端已混好的声像，没必要省这点带宽。
const AUDIO_CHANNELS: u16 = 2;

/// 位深：16 bit PCM。远端默认输出就是 16 bit，直接用可避免解码分支。
const AUDIO_BITS_PER_SAMPLE: u16 = 16;

/// 单帧字节数 = 声道数 × 位深 / 8，PCM 定长帧，供 `WAVEFORMATEX` 填 `nBlockAlign`。
const AUDIO_BLOCK_ALIGN: u16 = AUDIO_CHANNELS * AUDIO_BITS_PER_SAMPLE / 8;

/// 每秒字节数 = 采样率 × 单帧字节数，供 `WAVEFORMATEX` 填 `nAvgBytesPerSec`。
const AUDIO_AVG_BYTES_PER_SEC: u32 = AUDIO_SAMPLE_RATE_HZ * AUDIO_BLOCK_ALIGN as u32;

/// 声音输出后端：一条发往前端的通道 + 本次协商结果 + 取证日志开关。
pub(super) struct AudioBackend {
    /// 已收到的 PCM 数据块；前端按帧消费，满了丢块以保延迟。
    tx: mpsc::Sender<Vec<u8>>,
    /// 本后端挂在哪条通道上，只进日志：`static` 或 `dvc`。
    lane: &'static str,
    /// 客户端偏好格式表；服务端没 offer 时由 `choose_formats` 另行挑选。
    preferred: [AudioFormat; 1],
    /// 本次协商真正通告给服务端的格式表；`wave` 用它做二次校验。
    negotiated: Mutex<Vec<AudioFormat>>,
    /// 首块音频是否已记过 INFO；把“声音通道打通”这条证据限流成一条。
    logged_first_wave: AtomicBool,
}

impl AudioBackend {
    /// 建后端并固定偏好格式。`lane` 只用于日志区分静态通道和动态通道。
    pub(super) fn new(tx: mpsc::Sender<Vec<u8>>, lane: &'static str) -> Self {
        info!(target: REMOTE_LOG_TARGET, lane, "RDPSND 后端已注册");
        Self {
            tx,
            lane,
            preferred: [pcm_format()],
            negotiated: Mutex::new(vec![pcm_format()]),
            logged_first_wave: AtomicBool::new(false),
        }
    }
}

/// 组装 48 kHz / 16 bit / 立体声 PCM 格式项。
fn pcm_format() -> AudioFormat {
    AudioFormat {
        // 用上游常量而不是手写 0x0001：`WaveFormat` 的构造器是私有的，
        // 只有 `wave_formats!` 生成的关联常量能拿到合法值。
        format: WaveFormat::PCM,
        n_channels: AUDIO_CHANNELS,
        n_samples_per_sec: AUDIO_SAMPLE_RATE_HZ,
        n_avg_bytes_per_sec: AUDIO_AVG_BYTES_PER_SEC,
        n_block_align: AUDIO_BLOCK_ALIGN,
        bits_per_sample: AUDIO_BITS_PER_SAMPLE,
        // PCM 不需要 codec 附加数据；带 `Some` 会让协商比对多一个必填项。
        data: None,
    }
}

/// WebAudio 支持的合法采样率下限（Hz）：低于此值前端 `createBuffer` 会抛 `NotSupportedError`。
const MIN_AUDIO_SAMPLE_RATE_HZ: u32 = 8_000;
/// WebAudio 支持的合法采样率上限（Hz）：超出常规声卡上限的异常 offer 一律拒收。
const MAX_AUDIO_SAMPLE_RATE_HZ: u32 = 192_000;
/// 允许协商的最小声道数（单声道）。
const MIN_AUDIO_CHANNELS: u16 = 1;
/// 允许协商的最大声道数（7.1 环绕）；阻断 0 声道或 65535 声道畸形报文撑爆前端缓冲。
const MAX_AUDIO_CHANNELS: u16 = 8;

/// 是否落在前端 WebAudio 安全采样率与声道范围内的格式。
fn is_valid_audio_geometry(format: &AudioFormat) -> bool {
    (MIN_AUDIO_CHANNELS..=MAX_AUDIO_CHANNELS).contains(&format.n_channels)
        && (MIN_AUDIO_SAMPLE_RATE_HZ..=MAX_AUDIO_SAMPLE_RATE_HZ).contains(&format.n_samples_per_sec)
}

/// 是否合法的 PCM16 格式；拒收 0 声道、超多声道或越界采样率，防止前端 WebAudio 抛未捕获异常。
fn is_pcm16(format: &AudioFormat) -> bool {
    format.format == WaveFormat::PCM
        && format.bits_per_sample == AUDIO_BITS_PER_SAMPLE
        && is_valid_audio_geometry(format)
}

/// 是否可由上游 `AudioDecoder` 解码成 PCM16 的压缩/降级格式（PCM8 / G.711 / IMA ADPCM / MS ADPCM）。
fn is_decodable_to_pcm16(format: &AudioFormat) -> bool {
    is_valid_audio_geometry(format) && AudioDecoder::supports(format)
}

/// 前端首选的 48 kHz / 立体声 / 16 bit 组合。
///
/// 只用于 `pick_server_format` 的偏好排序，**不再作为丢块条件**：
/// 服务端 offer 降级时同样转发，前端按块头里的真实参数重采样。
fn is_playable_by_front_end(format: &AudioFormat) -> bool {
    is_pcm16(format)
        && format.n_samples_per_sec == AUDIO_SAMPLE_RATE_HZ
        && format.n_channels == AUDIO_CHANNELS
}

/// 按偏好阶梯从服务端 offer 里挑一个可播格式：优先 PCM16，其次可解码的 ADPCM / G.711 / PCM8。
///
/// 为什么不能直接返回自己的固定格式：上游 `retain_offered` 会把服务端没 offer
/// 的格式静默滤掉，滤空后所有 wave 都变成 `out-of-range format_no`，
/// 表现就是“协商成功但没有声音”。这里必须先看服务端给了什么。
fn pick_server_format(server: &[AudioFormat]) -> Option<AudioFormat> {
    let exact = |format: &AudioFormat| {
        is_playable_by_front_end(format) && format.n_samples_per_sec == AUDIO_SAMPLE_RATE_HZ
    };
    let rate =
        |format: &AudioFormat| is_pcm16(format) && format.n_samples_per_sec == AUDIO_SAMPLE_RATE_HZ;
    let channels = |format: &AudioFormat| is_pcm16(format) && format.n_channels == AUDIO_CHANNELS;
    if let Some(pcm) = server
        .iter()
        .find(|format| exact(format))
        .or_else(|| server.iter().find(|format| rate(format)))
        .or_else(|| server.iter().find(|format| channels(format)))
        .or_else(|| server.iter().find(|format| is_pcm16(format)))
    {
        return Some(normalize_format(pcm));
    }
    // 非 PCM 格式必须原样返回服务端 offer：`AudioFormat::matches_for_negotiation`
    // 对非 PCM 会严格比对 n_block_align / n_avg_bytes_per_sec / extra data。
    server.iter().find(|format| is_decodable_to_pcm16(format)).cloned()
}

/// 用服务端的字段重算派生字段，保证通告出去的 `WAVEFORMATEX` 自洽。
///
/// PCM 协商只比格式/声道/采样率/位深，不比较 avg/align；但服务端仍会按我们
/// 通告的派生值理解码流，所以这里统一重算，避免抄到别的声卡配置里的旧值。
fn normalize_format(format: &AudioFormat) -> AudioFormat {
    let block_align = format.n_channels.saturating_mul(format.bits_per_sample / 8);
    AudioFormat {
        format: format.format,
        n_channels: format.n_channels,
        n_samples_per_sec: format.n_samples_per_sec,
        n_avg_bytes_per_sec: format.n_samples_per_sec.saturating_mul(u32::from(block_align)),
        n_block_align: block_align,
        bits_per_sample: format.bits_per_sample,
        data: format.data.clone(),
    }
}

/// 音频块裸头长度：采样率 4 字节 + 声道数 2 字节 + 位深 2 字节。
pub(super) const WAVE_HEADER_LEN: usize = 8;

/// 用真实采样率与声道数打包 16-bit PCM 音频块（8 字节小端头 + PCM16 负载）。
///
/// 前端只认识「头 + PCM16」这一种块格式；用裸头而不是 WAV 头，是因为每条
/// 消息都带 44 字节 RIFF 太浪费，而且前端也不需要长度字段（消息边界就是长度）。
fn encode_pcm16_block(sample_rate_hz: u32, channels: u16, pcm16: &[u8]) -> Vec<u8> {
    let mut block = Vec::with_capacity(WAVE_HEADER_LEN + pcm16.len());
    block.extend_from_slice(&sample_rate_hz.to_le_bytes());
    block.extend_from_slice(&channels.to_le_bytes());
    block.extend_from_slice(&AUDIO_BITS_PER_SAMPLE.to_le_bytes());
    block.extend_from_slice(pcm16);
    block
}

/// 将任意已协商格式的一块音频转为 16-bit PCM 字节流（PCM16 走零拷贝快路径，其它格式走 `AudioDecoder`）。
fn decode_wave_to_pcm16<'a>(format: &AudioFormat, data: &'a [u8]) -> Option<Cow<'a, [u8]>> {
    if is_pcm16(format) {
        return Some(Cow::Borrowed(data));
    }
    let mut decoder = AudioDecoder::new(format).ok()?;
    let mut samples = Vec::new();
    decoder.decode(data, &mut samples).ok()?;
    if samples.is_empty() {
        return None;
    }
    let mut pcm16 = Vec::with_capacity(samples.len() * usize::from(AUDIO_BITS_PER_SAMPLE / 8));
    for sample in samples {
        pcm16.extend_from_slice(&sample.to_le_bytes());
    }
    Some(Cow::Owned(pcm16))
}

impl RdpsndClientHandler for AudioBackend {
    fn get_formats(&self) -> &[AudioFormat] {
        // 服务端询问格式说明 RDPSND 协商真正走到这一步；没有这条日志就意味着
        // 服务端连 WaveInfo 都没发，排障应往外层通道挂载查，而不是前端播放器。
        info!(target: REMOTE_LOG_TARGET, lane = self.lane, "RDPSND 服务端询问客户端格式表");
        &self.preferred
    }

    fn choose_formats(&self, server_formats: &[AudioFormat]) -> Vec<AudioFormat> {
        let chosen = match pick_server_format(server_formats) {
            Some(format) => format,
            None => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    lane = self.lane,
                    offered = server_formats.len(),
                    "RDPSND 服务端未提供受支持的 PCM/ADPCM/G.711 格式，声音不可用"
                );
                self.negotiated.lock().unwrap_or_else(|error| error.into_inner()).clear();
                return Vec::new();
            }
        };

        // 服务端 offer 的格式决定实际码流；这里把选择结果留档，wave 用它校验。
        let playable = is_playable_by_front_end(&chosen);
        if playable {
            info!(
                target: REMOTE_LOG_TARGET,
                lane = self.lane,
                rate = chosen.n_samples_per_sec,
                channels = chosen.n_channels,
                bits = chosen.bits_per_sample,
                offered = server_formats.len(),
                "RDPSND 协商选中服务端格式"
            );
        } else {
            // 不再丢块：按服务端真实参数转发，块头携带采样率/声道数，
            // 前端用 AudioBuffer 按真实参数重建并交给 AudioContext 重采样。
            warn!(
                target: REMOTE_LOG_TARGET,
                lane = self.lane,
                rate = chosen.n_samples_per_sec,
                channels = chosen.n_channels,
                bits = chosen.bits_per_sample,
                offered = server_formats.len(),
                "RDPSND 服务端未提供 48kHz 立体声 PCM，已降级协商；将按真实采样率/声道数转发，由前端重采样"
            );
        }

        let list = vec![chosen];
        *self.negotiated.lock().unwrap_or_else(|error| error.into_inner()) = list.clone();
        list
    }

    fn wave(&mut self, format: &AudioFormat, ts: u32, data: Cow<'_, [u8]>) {
        if data.is_empty() {
            return;
        }
        // 只接受本次协商通告过的格式：服务端索引错位时直接丢，别把噪声送出去。
        let negotiated = {
            let guard = self.negotiated.lock().unwrap_or_else(|error| error.into_inner());
            guard.iter().any(|candidate| candidate.matches_for_negotiation(format))
        };
        if !negotiated {
            debug!(
                target: REMOTE_LOG_TARGET,
                lane = self.lane,
                ts,
                bits = format.bits_per_sample,
                channels = format.n_channels,
                "RDPSND 收到未协商的音频格式，已丢弃"
            );
            return;
        }
        let Some(pcm16) = decode_wave_to_pcm16(format, data.as_ref()) else {
            debug!(
                target: REMOTE_LOG_TARGET,
                lane = self.lane,
                ts,
                format = ?format.format,
                bits = format.bits_per_sample,
                channels = format.n_channels,
                "RDPSND 音频解码失败或结果为空，已丢弃"
            );
            return;
        };
        // 只在首块打 INFO：证明服务端确实按 RDPSND 开始推流；
        // 每块都打会把会话日志刷爆，后续排障看首块这一条即可。
        if !self.logged_first_wave.swap(true, Ordering::Relaxed) {
            info!(
                target: REMOTE_LOG_TARGET,
                lane = self.lane,
                format = ?format.format,
                rate = format.n_samples_per_sec,
                channels = format.n_channels,
                bits = format.bits_per_sample,
                bytes = pcm16.len(),
                "RDPSND 已收到首块音频数据，声音通道打通"
            );
        }
        // 全格式统一转为 PCM16 后转发：块前拼 8 字节裸头，前端按真实采样率/声道数重建 AudioBuffer 并重采样。
        let block = encode_pcm16_block(format.n_samples_per_sec, format.n_channels, pcm16.as_ref());
        // 满通道说明前端消费跟不上：丢这一块只会在回放里留一个极短的空洞，
        // 而阻塞会话线程会让画面一起卡，两害相权取轻。
        if self.tx.try_send(block).is_err() {
            debug!(target: REMOTE_LOG_TARGET, lane = self.lane, ts, "RDPSND 音频通道已满，丢弃当前数据块");
        }
    }

    fn set_volume(&mut self, volume: VolumePdu) {
        // 音量由前端播放器统一控制（系统音量 + 界面静音键）；这里只记录，
        // 不回写设备，避免两套音量互相覆盖。
        debug!(
            target: REMOTE_LOG_TARGET,
            lane = self.lane,
            left = volume.volume_left, right = volume.volume_right,
            "RDPSND 服务端音量通告（仅记录）"
        );
    }

    fn set_pitch(&mut self, pitch: PitchPdu) {
        // 音高调整只有老式声卡驱动会用；记录后忽略，不影响正常回放。
        debug!(target: REMOTE_LOG_TARGET, lane = self.lane, pitch = pitch.pitch, "RDPSND 服务端音高通告（忽略）");
    }

    fn close(&mut self) {
        // 上游在重协商前会先调 close；首块记账必须复位，否则重建激活后没证据。
        self.logged_first_wave.store(false, Ordering::Relaxed);
        info!(target: REMOTE_LOG_TARGET, lane = self.lane, "RDPSND 通道关闭，前端播放器随会话一起释放");
    }
}

impl fmt::Debug for AudioBackend {
    /// 手写 Debug：只打格式表与通道名，通道发送端不带内部状态。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AudioBackend")
            .field("lane", &self.lane)
            .field("preferred", &self.preferred)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用通道容量：够放一块即可，便于验证满/不满两种分支。
    const TEST_CAPACITY: usize = 1;

    fn backend() -> (AudioBackend, mpsc::Receiver<Vec<u8>>) {
        let (tx, rx) = mpsc::channel(TEST_CAPACITY);
        (AudioBackend::new(tx, "test"), rx)
    }

    /// 服务端 offer 里最常见的一项：48 kHz / 立体声 / 16 bit。
    fn server_48k_stereo() -> AudioFormat {
        pcm_format()
    }

    /// 按 `encode_wave_block` 的约定拼出期望块，避免测试里散落魔数。
    fn expected_block(format: &AudioFormat, pcm: &[u8]) -> Vec<u8> {
        let mut block = Vec::with_capacity(WAVE_HEADER_LEN + pcm.len());
        block.extend_from_slice(&format.n_samples_per_sec.to_le_bytes());
        block.extend_from_slice(&format.n_channels.to_le_bytes());
        block.extend_from_slice(&format.bits_per_sample.to_le_bytes());
        block.extend_from_slice(pcm);
        block
    }

    /// 44.1 kHz 版本，用来验证降级选择。
    fn server_44k_stereo() -> AudioFormat {
        let mut format = pcm_format();
        format.n_samples_per_sec = 44_100;
        format.n_avg_bytes_per_sec = 44_100 * u32::from(AUDIO_BLOCK_ALIGN);
        format
    }

    #[test]
    fn formats_advertise_pcm_stereo_48k() {
        let (backend, _rx) = backend();
        let formats = backend.get_formats();
        assert_eq!(formats.len(), 1, "只通告一种偏好格式，服务端索引才稳定");
        let format = &formats[0];
        assert_eq!(format.format, WaveFormat::PCM);
        assert_eq!(format.n_channels, AUDIO_CHANNELS);
        assert_eq!(format.n_samples_per_sec, AUDIO_SAMPLE_RATE_HZ);
        assert_eq!(format.bits_per_sample, AUDIO_BITS_PER_SAMPLE);
        assert_eq!(format.n_block_align, AUDIO_BLOCK_ALIGN);
        assert_eq!(format.n_avg_bytes_per_sec, AUDIO_AVG_BYTES_PER_SEC);
        assert!(format.data.is_none(), "PCM 不带 codec 附加数据");
    }

    #[test]
    fn choose_formats_prefers_exact_48k_stereo() {
        let (backend, _rx) = backend();
        let chosen = backend.choose_formats(&[server_44k_stereo(), server_48k_stereo()]);
        assert_eq!(chosen.len(), 1, "只通告一项，wave 索引才稳定");
        assert!(is_playable_by_front_end(&chosen[0]), "必须优先选中 48k 立体声");
    }

    #[test]
    fn choose_formats_keeps_server_offered_format_when_degraded() {
        let (backend, _rx) = backend();
        let offer = server_44k_stereo();
        let chosen = backend.choose_formats(std::slice::from_ref(&offer));
        assert_eq!(chosen.len(), 1, "服务端只给 44.1k 也要选一项，不能通告空表");
        assert!(
            chosen[0].matches_for_negotiation(&offer),
            "选中的格式必须能通过上游 retain_offered 过滤"
        );
        assert_eq!(
            chosen[0].n_samples_per_sec, offer.n_samples_per_sec,
            "降级只取消偏好，wave 仍按真实采样率转发"
        );
        assert!(!is_playable_by_front_end(&chosen[0]), "44.1k 不在首选组合里，但不再因此丢块");
    }

    #[test]
    fn choose_formats_without_pcm16_yields_empty_table() {
        let (backend, _rx) = backend();
        let mut opus = pcm_format();
        opus.format = WaveFormat::OPUS;
        assert!(backend.choose_formats(&[opus]).is_empty(), "非 PCM16 不能通告");
    }

    #[test]
    fn wave_forwards_negotiated_bytes() {
        let (mut backend, mut rx) = backend();
        let chosen = backend.choose_formats(&[server_48k_stereo()]);
        backend.wave(&chosen[0], 0, Cow::Borrowed(&[1, 2, 3, 4]));
        assert_eq!(
            rx.try_recv().expect("通道应收到一块音频"),
            expected_block(&chosen[0], &[1, 2, 3, 4]),
            "块 = 8 字节头 + 原始 PCM"
        );
    }

    #[test]
    fn wave_forwards_degraded_format_with_real_header() {
        let (mut backend, mut rx) = backend();
        let chosen = backend.choose_formats(&[server_44k_stereo()]);
        backend.wave(&chosen[0], 0, Cow::Borrowed(&[5, 6]));
        let block = rx.try_recv().expect("降级格式也必须转发");
        assert_eq!(
            block,
            expected_block(&chosen[0], &[5, 6]),
            "头里必须是 44.1k 真实采样率，而不是被改写成 48k"
        );
    }

    #[test]
    fn wave_drops_payload_on_unnegotiated_format() {
        let (mut backend, mut rx) = backend();
        backend.choose_formats(&[server_48k_stereo()]);
        let mut format = pcm_format();
        format.bits_per_sample = AUDIO_BITS_PER_SAMPLE * 2;
        backend.wave(&format, 0, Cow::Borrowed(&[9, 9]));
        assert!(rx.try_recv().is_err(), "未协商格式必须丢弃，不能喂给播放器");
    }

    #[test]
    fn wave_drops_block_when_channel_is_full() {
        let (mut backend, mut rx) = backend();
        let chosen = backend.choose_formats(&[server_48k_stereo()]);
        backend.wave(&chosen[0], 0, Cow::Borrowed(&[1]));
        backend.wave(&chosen[0], 1, Cow::Borrowed(&[2]));
        assert_eq!(rx.try_recv().expect("第一块应入队"), expected_block(&chosen[0], &[1]));
        assert!(rx.try_recv().is_err(), "第二块应因通道满被丢弃，且不能阻塞调用方");
    }

    #[test]
    fn empty_wave_is_ignored() {
        let (mut backend, mut rx) = backend();
        let chosen = backend.choose_formats(&[server_48k_stereo()]);
        backend.wave(&chosen[0], 0, Cow::Borrowed(&[]));
        assert!(rx.try_recv().is_err(), "空数据块不应占用通道容量");
    }

    #[test]
    fn choose_formats_rejects_out_of_range_rate_and_channels() {
        let (backend, _rx) = backend();
        let mut zero_ch = server_48k_stereo();
        zero_ch.n_channels = 0;
        let mut too_many_ch = server_48k_stereo();
        too_many_ch.n_channels = MAX_AUDIO_CHANNELS + 1;
        let mut too_low_rate = server_48k_stereo();
        too_low_rate.n_samples_per_sec = MIN_AUDIO_SAMPLE_RATE_HZ - 1;
        let mut too_high_rate = server_48k_stereo();
        too_high_rate.n_samples_per_sec = MAX_AUDIO_SAMPLE_RATE_HZ + 1;

        let chosen = backend.choose_formats(&[zero_ch, too_many_ch, too_low_rate, too_high_rate]);
        assert!(chosen.is_empty(), "越界声道或采样率必须全部拒收，防止前端 WebAudio 抛异常");
    }

    #[test]
    fn static_audio_channel_advertises_initialized_and_encrypted_options() {
        let (tx, _rx) = mpsc::channel(TEST_CAPACITY);
        let channel = AudioSvcChannel::new(Rdpsnd::new(Box::new(AudioBackend::new(tx, "static"))));
        let options = channel.channel_options();
        assert!(
            options.contains(ChannelOptions::INITIALIZED),
            "静态 rdpsnd 通道必须声明 INITIALIZED 标志以兼容 Windows RDS"
        );
        assert!(
            options.contains(ChannelOptions::ENCRYPT_RDP),
            "静态 rdpsnd 通道必须声明 ENCRYPT_RDP 标志"
        );
        assert_eq!(channel.channel_name(), Rdpsnd::NAME);
    }

    #[test]
    fn choose_formats_falls_back_to_g711_alaw_and_decodes_to_pcm16() {
        let (mut backend, mut rx) = backend();
        let alaw = AudioFormat {
            format: WaveFormat::ALAW,
            n_channels: 1,
            n_samples_per_sec: 8_000,
            n_avg_bytes_per_sec: 8_000,
            n_block_align: 1,
            bits_per_sample: 8,
            data: None,
        };
        let chosen = backend.choose_formats(std::slice::from_ref(&alaw));
        assert_eq!(chosen.len(), 1, "服务端仅提供 G.711 A-law 时应回退协商");
        assert!(chosen[0].matches_for_negotiation(&alaw));

        backend.wave(&chosen[0], 0, Cow::Borrowed(&[0xD5, 0x55]));
        let block = rx.try_recv().expect("解码后的 G.711 应转为 PCM16 块转发");
        // 8 字节头（8000 Hz, 1 ch, 16 bit）+ 2 个 i16 采样（4 字节）。
        assert_eq!(block.len(), WAVE_HEADER_LEN + 4);
        assert_eq!(u32::from_le_bytes(block[0..4].try_into().unwrap()), 8_000);
        assert_eq!(u16::from_le_bytes(block[4..6].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(block[6..8].try_into().unwrap()), AUDIO_BITS_PER_SAMPLE);
    }
}
