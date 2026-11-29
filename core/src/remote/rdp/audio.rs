//! 声音输出（RDPSND）宿主侧桥接。
//!
//! 为什么走动态通道而不是静态 `RDPSND`：ironrdp 的静态版本依赖 `rdpdr`
//! 设备重定向，我们没接；Windows 8 以后服务端会优先尝试
//! `AUDIO_PLAYBACK_DVC`，正好省掉整条设备重定向链。
//!
//! 这里只做一件事：把协商好的 PCM 数据块按到达顺序塞进通道，前端用
//! `AudioContext` 排队回放。解码、抖动缓冲、静音都在前端，本层不碰音频设备，
//! 因此不会因为声卡初始化失败拖住 RDP 会话线程。

use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use ironrdp_rdpsnd::client::RdpsndClientHandler;
use ironrdp_rdpsnd::pdu::{AudioFormat, PitchPdu, VolumePdu, WaveFormat};
use tokio::sync::mpsc;
use tracing::{debug, info};

use crate::remote::REMOTE_LOG_TARGET;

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

/// 声音输出后端：只保留一条发往前端的通道。
pub(super) struct AudioBackend {
    /// 已收到的 PCM 数据块；前端按帧消费，满了丢块以保延迟。
    tx: mpsc::Sender<Vec<u8>>,
    /// 通告给服务端的格式表；只有一项，握手后服务端按索引回传。
    formats: [AudioFormat; 1],
    /// 首块音频是否已记过 INFO；用来把“声音通道打通”这条证据限流成一条。
    logged_first_wave: AtomicBool,
}

impl AudioBackend {
    /// 建后端并固定唯一格式。
    pub(super) fn new(tx: mpsc::Sender<Vec<u8>>) -> Self {
        Self { tx, formats: [pcm_format()], logged_first_wave: AtomicBool::new(false) }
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

impl RdpsndClientHandler for AudioBackend {
    fn get_formats(&self) -> &[AudioFormat] {
        &self.formats
    }

    fn wave(&mut self, format: &AudioFormat, ts: u32, data: Cow<'_, [u8]>) {
        // 服务端只能从我们通告的表里选，正常不会出现别的格式；真出现说明
        // 协商串了，直接丢块比把错误采样率喂给扬声器更安全。
        if format.format != WaveFormat::PCM
            || format.bits_per_sample != AUDIO_BITS_PER_SAMPLE
            || format.n_channels != AUDIO_CHANNELS
        {
            debug!(
                target: REMOTE_LOG_TARGET,
                ts, bits = format.bits_per_sample, channels = format.n_channels,
                "RDPSND 收到未协商的音频格式，已丢弃"
            );
            return;
        }
        if data.is_empty() {
            return;
        }
        // 只在首块打 INFO：证明服务端确实按 AUDIO_PLAYBACK 开始推流；
        // 每块都打会把会话日志刷爆，后续排障看首块这一条即可。
        if !self.logged_first_wave.swap(true, Ordering::Relaxed) {
            info!(
                target: REMOTE_LOG_TARGET,
                bytes = data.len(),
                "RDPSND 已收到首块音频数据，声音通道打通"
            );
        }
        // 满通道说明前端消费跟不上：丢这一块只会在回放里留一个极短的空洞，
        // 而阻塞会话线程会让画面一起卡，两害相权取轻。
        if self.tx.try_send(data.into_owned()).is_err() {
            debug!(target: REMOTE_LOG_TARGET, ts, "RDPSND 音频通道已满，丢弃当前数据块");
        }
    }

    fn set_volume(&mut self, volume: VolumePdu) {
        // 音量由前端播放器统一控制（系统音量 + 界面静音键）；这里只记录，
        // 不回写设备，避免两套音量互相覆盖。
        debug!(
            target: REMOTE_LOG_TARGET,
            left = volume.volume_left, right = volume.volume_right,
            "RDPSND 服务端音量通告（仅记录）"
        );
    }

    fn set_pitch(&mut self, pitch: PitchPdu) {
        // 音高调整只有老式声卡驱动会用；记录后忽略，不影响正常回放。
        debug!(target: REMOTE_LOG_TARGET, pitch = pitch.pitch, "RDPSND 服务端音高通告（忽略）");
    }

    fn close(&mut self) {
        debug!(target: REMOTE_LOG_TARGET, "RDPSND 通道关闭，前端播放器随会话一起释放");
    }
}

impl fmt::Debug for AudioBackend {
    /// 手写 Debug：`AudioFormat` 的字段够用，通道发送端只打 `Sender` 不带内部状态。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AudioBackend")
            .field("formats", &self.formats)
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
        (AudioBackend::new(tx), rx)
    }

    #[test]
    fn formats_advertise_pcm_stereo_48k() {
        let (backend, _rx) = backend();
        let formats = backend.get_formats();
        assert_eq!(formats.len(), 1, "只通告一种格式，服务端索引才稳定");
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
    fn wave_forwards_negotiated_bytes() {
        let (mut backend, mut rx) = backend();
        let format = pcm_format();
        backend.wave(&format, 0, Cow::Borrowed(&[1, 2, 3, 4]));
        assert_eq!(rx.try_recv().expect("通道应收到一块音频"), vec![1, 2, 3, 4]);
    }

    #[test]
    fn wave_drops_payload_on_unnegotiated_format() {
        let (mut backend, mut rx) = backend();
        let mut format = pcm_format();
        format.bits_per_sample = AUDIO_BITS_PER_SAMPLE * 2;
        backend.wave(&format, 0, Cow::Borrowed(&[9, 9]));
        assert!(rx.try_recv().is_err(), "未协商格式必须丢弃，不能喂给播放器");
    }

    #[test]
    fn wave_drops_block_when_channel_is_full() {
        let (mut backend, mut rx) = backend();
        let format = pcm_format();
        backend.wave(&format, 0, Cow::Borrowed(&[1]));
        backend.wave(&format, 1, Cow::Borrowed(&[2]));
        assert_eq!(rx.try_recv().expect("第一块应入队"), vec![1]);
        assert!(rx.try_recv().is_err(), "第二块应因通道满被丢弃，且不能阻塞调用方");
    }

    #[test]
    fn empty_wave_is_ignored() {
        let (mut backend, mut rx) = backend();
        let format = pcm_format();
        backend.wave(&format, 0, Cow::Borrowed(&[]));
        assert!(rx.try_recv().is_err(), "空数据块不应占用通道容量");
    }
}
