//! 极简 SSE 解码器。
//!
//! 只做一件事：把字节流切成一个个 `data:` 负载。事件名、注释行、`[DONE]`
//! 全部丢弃，因为两个 provider 的增量信息都在 JSON 的 `type`/`delta` 字段里。

/// 跨 chunk 的 SSE 帧缓冲。
#[derive(Debug, Default)]
pub struct SseDecoder {
    /// 尚未凑满一帧的原始字节。
    buffer: Vec<u8>,
}

impl SseDecoder {
    /// 新建空解码器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一段字节，返回本次凑出的所有 `data:` 负载。
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);
        let mut payloads = Vec::new();
        while let Some((position, separator_len)) = self.find_boundary() {
            let frame: Vec<u8> = self.buffer.drain(..position + separator_len).collect();
            let body_len = frame.len().saturating_sub(separator_len);
            if let Some(payload) = parse_frame(&frame[..body_len]) {
                payloads.push(payload);
            }
        }
        payloads
    }

    /// 流结束时处理残留字节（末帧可能没有空行结尾）。
    pub fn finish(&mut self) -> Vec<String> {
        if self.buffer.is_empty() {
            return Vec::new();
        }
        let trailing = std::mem::take(&mut self.buffer);
        parse_frame(&trailing).into_iter().collect()
    }

    /// 找到最近的帧分隔符：`\n\n` 或 `\r\n\r\n`。
    fn find_boundary(&self) -> Option<(usize, usize)> {
        let lf = self.buffer.windows(2).position(|window| window == b"\n\n");
        let crlf = self.buffer.windows(4).position(|window| window == b"\r\n\r\n");
        match (lf, crlf) {
            (Some(a), Some(b)) => {
                // 取更靠前的分隔符；等长时优先 CRLF，避免把 `\r` 留在帧尾。
                if b <= a { Some((b, 4)) } else { Some((a, 2)) }
            }
            (Some(a), None) => Some((a, 2)),
            (None, Some(b)) => Some((b, 4)),
            (None, None) => None,
        }
    }
}

/// 从一帧里提取 `data:` 内容；注释行与空行忽略。
fn parse_frame(frame: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(frame);
    let mut data_lines: Vec<&str> = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with(':') {
            continue;
        }
        if let Some(data) = line.strip_prefix("data:") {
            data_lines.push(data.trim_start());
        }
    }
    if data_lines.is_empty() {
        return None;
    }
    let payload = data_lines.join("\n");
    if payload.trim().is_empty() || payload.trim() == "[DONE]" {
        return None;
    }
    Some(payload)
}

#[cfg(test)]
mod tests {
    use super::SseDecoder;

    /// 一帧被拆成两个 chunk 也能正确拼回。
    #[test]
    fn splits_chunked_frames() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(b"data: {\"a\":1}").is_empty());
        let payloads = decoder.push(b"\n\ndata: {\"b\":2}\n\n");
        assert_eq!(payloads, vec!["{\"a\":1}".to_owned(), "{\"b\":2}".to_owned()]);
    }

    /// CRLF 分隔与 `[DONE]` 都要正确处理。
    #[test]
    fn handles_crlf_and_done() {
        let mut decoder = SseDecoder::new();
        let payloads = decoder.push(b"data: {\"a\":1}\r\n\r\ndata: [DONE]\n\n");
        assert_eq!(payloads, vec!["{\"a\":1}".to_owned()]);
    }

    /// 末帧没有空行结尾时，finish 要兜底。
    #[test]
    fn finish_returns_trailing_frame() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(b"data: {\"a\":1}").is_empty());
        assert_eq!(decoder.finish(), vec!["{\"a\":1}".to_owned()]);
    }
}
