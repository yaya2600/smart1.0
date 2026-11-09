//! SmartLink 屏幕传输共用模块。
//!
//! 这里只放「纯数据」层：数据报头编解码、载荷加密、分片重组、FEC 编解码、
//! 重传环形缓冲、保活计时、通道状态机，以及不持有运行时的传输辅助（时钟换算、
//! 单拍推进）。不碰 socket、不碰渲染，agent 与 teamserver 两侧引用同一份实现，
//! 避免协议理解分叉。
//!
//! 设计文档：`docs/PLAN-SMARTLINK-V1.md`。

pub mod channel;
pub mod crypto;
pub mod fec;
pub mod keepalive;
pub mod reassembly;
pub mod ring_buffer;
pub mod transport;
pub mod udp_header;
