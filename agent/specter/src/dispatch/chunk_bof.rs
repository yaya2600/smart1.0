//! 「跑一次、结果分片回传」类 BOF 的公共执行封装。
//!
//! 2510 截图、2610 剪贴板这类命令把平台调用搬进 BOF 后，结果要经
//! `SlEmitChunk` 切成多条回调送回。分片只会落到线程局部的
//! [`BofChunkSink`] 上；没有安装落点时 `SlEmitChunk` 直接返回 -1，整支 BOF
//! 会以为发送失败而提前退出。
//!
//! 这里刻意走「同步执行 + 本地队列」而不是 `coffee_execute_threaded`：
//! 这两条命令本来就是请求-响应式，一次只跑一份结果，没必要把结果甩给主循环
//! 的下一个 tick；同步执行也让分片顺序和请求生命周期完全对齐，失败时可以
//! 干净地回落原生实现。

/// BOF 入口函数名。所有本项目自带 BOF 都导出 `void go(char *args, int len)`。
#[cfg(windows)]
const BOF_ENTRY_FUNCTION: &str = "go";

/// 分片回调载荷里 `seq` 字段的偏移：`[kind u32][seq u32][total u32][len u32]`。
#[cfg(windows)]
const CHUNK_SEQ_OFFSET: usize = 4;

/// 一次性分片 BOF 的执行结果。
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) enum ChunkedBofOutcome {
    /// 加载器不可用（COULD_NOT_RUN / 符号缺失）：调用方回落原生实现。
    Unavailable,
    /// BOF 跑完并产出分片；每片已补上 `0x53` 外层子类型前缀，可直接当
    /// `CommandInlineExecute` 回包正文。
    Chunks(Vec<Vec<u8>>),
    /// BOF 自身异常，携带可读原因。
    Failed(String),
}

/// 同步跑一支「结果走 `SlEmitChunk`」的 BOF，收集全部分片。
///
/// `request_id` 只写进分片回调的元数据，用于和任务号对齐；回包本身沿用
/// agent 主循环的请求号回填，不在正文里重复。
#[cfg(windows)]
pub(super) fn run_once(object: &[u8], args: &[u8], request_id: u32) -> ChunkedBofOutcome {
    use crate::bof_context::{BofChunkSink, clear_bof_chunk_sink, set_bof_chunk_sink};
    use crate::coffeeldr::{
        BOF_COULD_NOT_RUN, BOF_EXCEPTION, BOF_RAN_OK, BOF_SYMBOL_NOT_FOUND, coffee_execute,
        new_bof_output_queue,
    };

    let queue = new_bof_output_queue();
    let sink = BofChunkSink { queue: &queue, request_id };
    set_bof_chunk_sink(&sink);
    let result = coffee_execute(BOF_ENTRY_FUNCTION, object, args, false);
    clear_bof_chunk_sink();

    for callback in &result.callbacks {
        match callback.callback_type {
            // 加载器或符号解析失败：换原生实现还有救，交给调用方决定。
            BOF_COULD_NOT_RUN | BOF_SYMBOL_NOT_FOUND => return ChunkedBofOutcome::Unavailable,
            BOF_EXCEPTION => return ChunkedBofOutcome::Failed(describe_exception(callback)),
            // 分片由 BOF 自己发出，RAN_OK 只是「跑完了」，不需要再转文本。
            BOF_RAN_OK => {}
            _ => {}
        }
    }

    let mut chunks = match queue.lock() {
        Ok(mut queued) => std::mem::take(&mut *queued),
        // 锁中毒说明上一次 BOF 在持锁时 panic 了，本请求直接判失败更安全。
        Err(_) => return ChunkedBofOutcome::Failed("BOF 分片队列锁中毒".to_owned()),
    };
    // BOF 按 seq 递增发送，但队列只保证入队顺序；排序一次让上层重组表
    // 永远先看到 0 号片，省得依赖网络到达顺序。
    chunks.sort_by_key(chunk_seq);
    let chunks = chunks.into_iter().map(encode_chunk_callback).collect();
    ChunkedBofOutcome::Chunks(chunks)
}

/// 非 Windows 平台没有 BOF 加载器，一律视为「不可用」，让调用方走原生分支。
#[cfg(not(windows))]
pub(super) fn run_once(_object: &[u8], _args: &[u8], _request_id: u32) -> ChunkedBofOutcome {
    ChunkedBofOutcome::Unavailable
}

/// 取分片回调里的 `seq`；长度不足时排到最后，避免 panic。
#[cfg(windows)]
fn chunk_seq(callback: &crate::coffeeldr::BofCallback) -> u32 {
    let end = CHUNK_SEQ_OFFSET + 4;
    if callback.payload.len() < end {
        return u32::MAX;
    }
    u32::from_le_bytes([
        callback.payload[CHUNK_SEQ_OFFSET],
        callback.payload[CHUNK_SEQ_OFFSET + 1],
        callback.payload[CHUNK_SEQ_OFFSET + 2],
        callback.payload[CHUNK_SEQ_OFFSET + 3],
    ])
}

/// 把一条分片回调编成回包正文：`[callback_type u32 LE][kind][seq][total][len][bytes]`。
///
/// core 侧的 `parse_chunk` 要求外层子类型也按小端写在正文里，这里补上；
/// `sl_emit_chunk` 产出的是从 `kind` 开始的载荷。
#[cfg(windows)]
fn encode_chunk_callback(callback: crate::coffeeldr::BofCallback) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + callback.payload.len());
    out.extend_from_slice(&callback.callback_type.to_le_bytes());
    out.extend_from_slice(&callback.payload);
    out
}

/// 把 `BOF_EXCEPTION` 回调翻成可读文本。
///
/// 载荷格式（小端）：`[exception_code u32][fault_address u64]`。
#[cfg(windows)]
fn describe_exception(callback: &crate::coffeeldr::BofCallback) -> String {
    const CODE_LEN: usize = 4;
    const ADDR_LEN: usize = 8;
    if callback.payload.len() < CODE_LEN + ADDR_LEN {
        return "BOF 异常：载荷截断".to_owned();
    }
    let code = u32::from_le_bytes([
        callback.payload[0],
        callback.payload[1],
        callback.payload[2],
        callback.payload[3],
    ]);
    let mut addr_bytes = [0u8; ADDR_LEN];
    addr_bytes.copy_from_slice(&callback.payload[CODE_LEN..CODE_LEN + ADDR_LEN]);
    let address = u64::from_le_bytes(addr_bytes);
    format!("BOF 异常：code=0x{code:08X} addr=0x{address:016X}")
}
