//! 极简 D-Bus 会话总线客户端。
//!
//! 只覆盖 Wayland 截图兜底需要的那几条调用，所以刻意不引入 zbus / dbus crate：
//! 载荷体积敏感，而这里只需要「连接 → 认证 → 发方法调用 → 读应答」四步。
//!
//! 线路格式依据 D-Bus 规范的消息格式一节：固定头部 16 字节，随后是
//! `a(yv)` 形式的头部字段数组，数组结束后补到 8 字节边界，再接消息体。
//! 本实现只支持小端序（x86_64 / aarch64 桌面全部满足），大端序直接报错。

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// 固定头部长度：字节序 1 + 类型 1 + 标志 1 + 版本 1 + 体长 4 + 序号 4 + 字段数组长 4。
const HEADER_FIXED_LEN: usize = 16;
/// D-Bus 协议版本，规范当前唯一取值。
const PROTOCOL_VERSION: u8 = 1;
/// 字节序标记：小端序（ASCII 小写 L）。
const ENDIAN_LITTLE: u8 = b'l';
/// 字节序标记：大端序（ASCII 大写 B）。本实现不支持。
const ENDIAN_BIG: u8 = b'B';
/// 消息类型：方法调用。
const MESSAGE_TYPE_METHOD_CALL: u8 = 1;
/// 消息类型：方法返回。
const MESSAGE_TYPE_METHOD_RETURN: u8 = 2;
/// 消息类型：错误返回。
const MESSAGE_TYPE_ERROR: u8 = 3;
/// 头部字段码：对象路径。
const FIELD_PATH: u8 = 1;
/// 头部字段码：接口名。
const FIELD_INTERFACE: u8 = 2;
/// 头部字段码：成员（方法）名。
const FIELD_MEMBER: u8 = 3;
/// 头部字段码：错误名，只有错误消息才带。
const FIELD_ERROR_NAME: u8 = 4;
/// 头部字段码：应答序号，用来把返回和请求对上。
const FIELD_REPLY_SERIAL: u8 = 5;
/// 头部字段码：目标总线名。
const FIELD_DESTINATION: u8 = 6;
/// 头部字段码：消息体签名。
const FIELD_SIGNATURE: u8 = 8;
/// 单条总线消息长度上限（1 MiB），防止畸形长度字段把内存吃光。
const MAX_MESSAGE_LEN: usize = 1 << 20;
/// 读应答的超时时间。截图调用由合成器执行，给足余量。
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// 写请求的超时时间。
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// 认证握手单行长度上限，正常不超过 64 字节。
const AUTH_LINE_LIMIT: usize = 1024;
/// 头部字段里字符串值的对齐要求。
const STRING_ALIGNMENT: usize = 4;
/// 头部字段元素与消息体起点的对齐要求。
const STRUCT_ALIGNMENT: usize = 8;

/// 一条已连上并完成认证的会话总线连接。
pub(super) struct SessionBus {
    /// 已经完成 AUTH/BEGIN 握手的 Unix 流。
    stream: UnixStream,
    /// 下一条消息使用的序号，D-Bus 要求单调递增且非 0。
    next_serial: u32,
}

impl SessionBus {
    /// 连接到 `unix:path=...` 形式的会话总线地址，并用 `uid` 完成 EXTERNAL 认证。
    ///
    /// `uid` 必须是总线属主的 uid：dbus-daemon 会拒绝其它 uid 的 EXTERNAL 认证，
    /// 这正是 root 进程直接连用户总线失败的原因。
    pub(super) fn connect(address: &str, uid: u32) -> Result<Self, String> {
        let socket_path =
            parse_bus_path(address).ok_or_else(|| format!("无法解析会话总线地址: {address}"))?;
        let stream = UnixStream::connect(&socket_path)
            .map_err(|error| format!("连接会话总线 {} 失败: {error}", socket_path.display()))?;
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .map_err(|error| format!("设置会话总线读超时失败: {error}"))?;
        stream
            .set_write_timeout(Some(WRITE_TIMEOUT))
            .map_err(|error| format!("设置会话总线写超时失败: {error}"))?;

        let mut bus = Self { stream, next_serial: 1 };
        bus.authenticate(uid)?;
        Ok(bus)
    }

    /// 发送 `org.freedesktop.DBus.Hello`。
    ///
    /// 总线规定：未完成 Hello 的连接发任何其它消息都会被直接断开，
    /// 因此这一步必须在所有业务调用之前。
    pub(super) fn hello(&mut self) -> Result<(), String> {
        self.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        )
        .map(|_body| ())
    }

    /// 发一条方法调用并等待序号匹配的返回，返回消息体字节。
    ///
    /// 等待期间收到的信号（例如 Hello 之后的 NameAcquired）会被跳过。
    pub(super) fn call(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, String> {
        let serial = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1);

        let message =
            build_method_call(serial, destination, path, interface, member, signature, body);
        self.stream.write_all(&message).map_err(|error| format!("写会话总线请求失败: {error}"))?;

        loop {
            let incoming = read_message(&mut self.stream)?;
            match incoming.kind {
                MESSAGE_TYPE_METHOD_RETURN => {
                    if incoming.reply_serial == Some(serial) {
                        return Ok(incoming.body);
                    }
                }
                MESSAGE_TYPE_ERROR => {
                    if incoming.reply_serial == Some(serial) {
                        let name = incoming.error_name.as_deref().unwrap_or("(未命名错误)");
                        return Err(format!(
                            "总线返回错误 {name}: {}",
                            describe_error(&incoming.body)
                        ));
                    }
                }
                // 信号（NameAcquired / NameLost 等）与业务无关，继续等。
                _ => {}
            }
        }
    }

    /// 完成 D-Bus 的 Unix 套接字认证：NUL 前缀 + `AUTH EXTERNAL` + `BEGIN`。
    fn authenticate(&mut self, uid: u32) -> Result<(), String> {
        // 首字节 NUL 表示后续是文本形式的认证对话。
        self.stream.write_all(&[0u8]).map_err(|error| format!("发送认证前缀失败: {error}"))?;

        // EXTERNAL 的初始应答是「uid 的十进制字符串」再做十六进制编码。
        let uid_text = uid.to_string();
        let credentials = hex_encode(uid_text.as_bytes());
        let line = format!("AUTH EXTERNAL {credentials}\r\n");
        self.stream
            .write_all(line.as_bytes())
            .map_err(|error| format!("发送 EXTERNAL 认证失败: {error}"))?;

        let reply = read_auth_line(&mut self.stream)?;
        if !reply.starts_with("OK") {
            return Err(format!("会话总线拒绝认证: {reply}"));
        }

        self.stream.write_all(b"BEGIN\r\n").map_err(|error| format!("发送 BEGIN 失败: {error}"))?;
        Ok(())
    }
}

/// 一条从总线读出的消息，只保留调用方需要的字段。
struct IncomingMessage {
    /// 消息类型：1 方法调用 / 2 方法返回 / 3 错误 / 4 信号。
    kind: u8,
    /// 返回消息对应的请求序号；信号没有这个字段。
    reply_serial: Option<u32>,
    /// 错误消息的错误名，例如 `org.freedesktop.DBus.Error.AccessDenied`。
    error_name: Option<String>,
    /// 消息体原始字节，按调用方约定的签名自行解释。
    body: Vec<u8>,
}

/// 把 `unix:path=/run/user/1000/bus,guid=xxx` 形式的地址解析成 socket 路径。
fn parse_bus_path(address: &str) -> Option<PathBuf> {
    let rest = address.trim().strip_prefix("unix:")?;
    for part in rest.split(',') {
        if let Some(value) = part.strip_prefix("path=") {
            let decoded = percent_decode(value)?;
            if decoded.is_empty() {
                return None;
            }
            return Some(PathBuf::from(decoded));
        }
    }
    None
}

/// 解码 D-Bus 地址里的 `%XX` 转义；出现非法转义时返回 `None`。
fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// 单个十六进制字符转数值。
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 把字节编码成大写十六进制，用于 EXTERNAL 认证的 uid 凭证。
fn hex_encode(bytes: &[u8]) -> String {
    const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX_DIGITS[(byte >> 4) as usize] as char);
        encoded.push(HEX_DIGITS[(byte & 0x0F) as usize] as char);
    }
    encoded
}

/// 读一行认证应答（到 `\n` 为止），去掉行尾 `\r\n`。
fn read_auth_line(stream: &mut UnixStream) -> Result<String, String> {
    let mut line = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    while line.len() < AUTH_LINE_LIMIT {
        let read = stream.read(&mut byte).map_err(|error| format!("读认证应答失败: {error}"))?;
        if read == 0 {
            return Err("认证应答在中途断开".to_string());
        }
        if byte[0] == b'\n' {
            while matches!(line.last(), Some(b'\r')) {
                line.pop();
            }
            return String::from_utf8(line).map_err(|error| format!("认证应答不是 UTF-8: {error}"));
        }
        line.push(byte[0]);
    }
    Err(format!("认证应答超过 {AUTH_LINE_LIMIT} 字节上限"))
}

/// 在消息体里追加一个 u32 参数（调用方负责保证参数顺序与签名一致）。
pub(super) fn append_u32(body: &mut Vec<u8>, value: u32) {
    pad_to(body, STRING_ALIGNMENT);
    body.extend_from_slice(&value.to_le_bytes());
}

/// 在消息体里追加一个字符串参数：u32 长度（不含结尾 NUL）+ 字节 + NUL。
///
/// D-Bus 的字符串按 4 字节对齐，这里按「相对消息体起点」对齐；
/// 因为消息体本身从 8 字节边界开始，所以相对对齐等价于绝对对齐。
pub(super) fn append_string(body: &mut Vec<u8>, value: &str) {
    pad_to(body, STRING_ALIGNMENT);
    body.extend_from_slice(&(value.len() as u32).to_le_bytes());
    body.extend_from_slice(value.as_bytes());
    body.push(0);
}

/// 从消息体里读一个 u32（小端序）；越界返回 `None`。
pub(super) fn read_body_u32(body: &[u8], offset: usize) -> Option<u32> {
    let raw = body.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

/// 把缓冲区补齐到 `alignment` 字节边界（只补 0）。
fn pad_to(buffer: &mut Vec<u8>, alignment: usize) {
    while buffer.len() % alignment != 0 {
        buffer.push(0);
    }
}

/// 把 `index` 向上取整到 `alignment` 的整数倍。
fn align_up(index: usize, alignment: usize) -> usize {
    index.div_ceil(alignment) * alignment
}

/// 拼一条方法调用消息。
///
/// `fields_len` 只统计 `a(yv)` 数组本身的字节，不含固定头部；
/// 数组结束后还要把「固定头 + 字段数组」补到 8 字节边界，再拼消息体。
fn build_method_call(
    serial: u32,
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
    signature: &str,
    body: &[u8],
) -> Vec<u8> {
    let mut fields = Vec::with_capacity(128);
    // 头部的 PATH 字段类型是 OBJECT_PATH（签名 `o`），不是普通字符串 `s`；
    // dbus-broker 会校验变体签名，签名不对会直接断开连接（表现为读到 EOF）。
    push_object_path_field(&mut fields, FIELD_PATH, path);
    push_string_field(&mut fields, FIELD_INTERFACE, interface);
    push_string_field(&mut fields, FIELD_MEMBER, member);
    push_string_field(&mut fields, FIELD_DESTINATION, destination);
    if !signature.is_empty() {
        push_signature_field(&mut fields, FIELD_SIGNATURE, signature);
    }

    let mut message =
        Vec::with_capacity(HEADER_FIXED_LEN + fields.len() + STRUCT_ALIGNMENT + body.len());
    message.push(ENDIAN_LITTLE);
    message.push(MESSAGE_TYPE_METHOD_CALL);
    // 标志位 0：不需要 NO_REPLY，也不需要自动启动服务。
    message.push(0);
    message.push(PROTOCOL_VERSION);
    message.extend_from_slice(&(body.len() as u32).to_le_bytes());
    message.extend_from_slice(&serial.to_le_bytes());
    message.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    message.extend_from_slice(&fields);
    pad_to(&mut message, STRUCT_ALIGNMENT);
    message.extend_from_slice(body);
    message
}

/// 追加一个 OBJECT_PATH（签名 `o`）类型的头部字段。
fn push_object_path_field(fields: &mut Vec<u8>, code: u8, value: &str) {
    pad_to(fields, STRUCT_ALIGNMENT);
    fields.push(code);
    // 变体签名：长度 1 + 'o' + NUL。
    fields.push(1);
    fields.push(b'o');
    fields.push(0);
    append_string(fields, value);
}

/// 追加一个值为字符串（签名 `s`）的头部字段。
fn push_string_field(fields: &mut Vec<u8>, code: u8, value: &str) {
    // 每个字段元素（结构体）都从 8 字节边界开始。
    pad_to(fields, STRUCT_ALIGNMENT);
    fields.push(code);
    // 变体签名：长度 1 + 's' + NUL。
    fields.push(1);
    fields.push(b's');
    fields.push(0);
    append_string(fields, value);
}

/// 追加一个值为签名字符串（签名 `g`）的头部字段。
fn push_signature_field(fields: &mut Vec<u8>, code: u8, value: &str) {
    let Ok(length) = u8::try_from(value.len()) else {
        // 调用方传入的签名都是我们自己写的常量，长度不会超过 255。
        return;
    };
    pad_to(fields, STRUCT_ALIGNMENT);
    fields.push(code);
    // 变体签名：长度 1 + 'g' + NUL。
    fields.push(1);
    fields.push(b'g');
    fields.push(0);
    // 签名类型本身按 1 字节对齐，不需要额外留白。
    fields.push(length);
    fields.extend_from_slice(value.as_bytes());
    fields.push(0);
}

/// 从流里读一条完整消息。
fn read_message<R: Read>(reader: &mut R) -> Result<IncomingMessage, String> {
    let mut fixed = [0u8; HEADER_FIXED_LEN];
    reader.read_exact(&mut fixed).map_err(|error| format!("读总线消息头失败: {error}"))?;

    if fixed[0] == ENDIAN_BIG {
        return Err("总线返回大端序消息，本实现只支持小端序".to_string());
    }
    if fixed[0] != ENDIAN_LITTLE {
        return Err(format!("总线消息字节序标记非法: 0x{:02X}", fixed[0]));
    }

    let kind = fixed[1];
    let body_len = u32::from_le_bytes([fixed[4], fixed[5], fixed[6], fixed[7]]) as usize;
    let fields_len = u32::from_le_bytes([fixed[12], fixed[13], fixed[14], fixed[15]]) as usize;
    if body_len > MAX_MESSAGE_LEN || fields_len > MAX_MESSAGE_LEN {
        return Err(format!("总线消息长度越界: body={body_len} fields={fields_len}"));
    }

    let mut fields = vec![0u8; fields_len];
    reader.read_exact(&mut fields).map_err(|error| format!("读总线头部字段失败: {error}"))?;

    // 头部（固定 16 字节 + 字段数组）补齐到 8 字节后才是消息体。
    let padding =
        align_up(HEADER_FIXED_LEN + fields_len, STRUCT_ALIGNMENT) - (HEADER_FIXED_LEN + fields_len);
    if padding > 0 {
        let mut skipped = vec![0u8; padding];
        reader
            .read_exact(&mut skipped)
            .map_err(|error| format!("跳过头部分隔填充失败: {error}"))?;
    }

    let mut body = vec![0u8; body_len];
    reader.read_exact(&mut body).map_err(|error| format!("读总线消息体失败: {error}"))?;

    let (reply_serial, error_name) = parse_header_fields(&fields)?;
    Ok(IncomingMessage { kind, reply_serial, error_name, body })
}

/// 解析头部字段数组，取出应答序号与错误名；其余字段直接跳过。
fn parse_header_fields(fields: &[u8]) -> Result<(Option<u32>, Option<String>), String> {
    let mut reply_serial = None;
    let mut error_name = None;
    let mut index = 0usize;

    while index < fields.len() {
        index = align_up(index, STRUCT_ALIGNMENT);
        if index >= fields.len() {
            break;
        }

        let code = fields[index];
        index += 1;

        let signature_len = usize::from(*fields.get(index).ok_or("头部字段缺少签名长度")?);
        index += 1;
        let signature_end = index + signature_len;
        if signature_end >= fields.len() {
            return Err("头部字段签名越界".to_string());
        }
        let signature = &fields[index..signature_end];
        // 签名后面紧跟一个 NUL。
        index = signature_end + 1;

        match signature {
            b"u" => {
                index = align_up(index, STRING_ALIGNMENT);
                let raw = fields.get(index..index + 4).ok_or("头部字段 u32 越界")?;
                let value = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                if code == FIELD_REPLY_SERIAL {
                    reply_serial = Some(value);
                }
                index += 4;
            }
            b"s" | b"o" => {
                index = align_up(index, STRING_ALIGNMENT);
                let (text, next) = read_string_at(fields, index)?;
                if code == FIELD_ERROR_NAME {
                    error_name = Some(text);
                }
                index = next;
            }
            b"g" => {
                let length = usize::from(*fields.get(index).ok_or("头部签名字段越界")?);
                index += 1 + length + 1;
            }
            other => {
                return Err(format!("不支持的头部字段签名: {}", String::from_utf8_lossy(other)));
            }
        }
    }

    Ok((reply_serial, error_name))
}

/// 从 `bytes[index..]` 读一个 D-Bus 字符串，返回文本和下一个读取位置。
fn read_string_at(bytes: &[u8], index: usize) -> Result<(String, usize), String> {
    let raw = bytes.get(index..index + 4).ok_or("字符串长度前缀越界")?;
    let length = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    let start = index + 4;
    let end = start + length;
    let text_bytes = bytes.get(start..end).ok_or("字符串内容越界")?;
    // 字符串结尾有一个 NUL。
    let next = end + 1;
    if next > bytes.len() {
        return Err("字符串缺少结尾 NUL".to_string());
    }
    let text = String::from_utf8(text_bytes.to_vec())
        .map_err(|error| format!("字符串不是 UTF-8: {error}"))?;
    Ok((text, next))
}

/// 把错误消息体（签名通常是 `s`）变成人能读的文本。
fn describe_error(body: &[u8]) -> String {
    match read_string_at(body, 0) {
        Ok((text, _)) => text,
        Err(_) => format!("(无法解析的错误消息体, {} 字节)", body.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hello 调用是最小的黄金样本：无消息体、无签名、四个字符串头部字段。
    #[test]
    fn build_hello_call_has_valid_header() {
        let message = build_method_call(
            1,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        );

        assert_eq!(message[0], ENDIAN_LITTLE);
        assert_eq!(message[1], MESSAGE_TYPE_METHOD_CALL);
        assert_eq!(message[3], PROTOCOL_VERSION);

        let body_len = u32::from_le_bytes([message[4], message[5], message[6], message[7]]);
        let serial = u32::from_le_bytes([message[8], message[9], message[10], message[11]]);
        let fields_len = u32::from_le_bytes([message[12], message[13], message[14], message[15]]);
        assert_eq!(body_len, 0);
        assert_eq!(serial, 1);

        // 字段数组长度不含消息体之前的对齐填充；整条消息必须 8 字节对齐。
        let padding = align_up(HEADER_FIXED_LEN + fields_len as usize, STRUCT_ALIGNMENT)
            - (HEADER_FIXED_LEN + fields_len as usize);
        assert!(padding < STRUCT_ALIGNMENT);
        assert_eq!(message.len(), HEADER_FIXED_LEN + fields_len as usize + padding);
        assert_eq!(message.len() % STRUCT_ALIGNMENT, 0);
        // PATH 字段必须是 OBJECT_PATH（`o`），与 libdbus 的线上格式一致。
        assert_eq!(&message[HEADER_FIXED_LEN..HEADER_FIXED_LEN + 4], &[FIELD_PATH, 1, b'o', 0]);

        let text = String::from_utf8_lossy(&message);
        assert!(text.contains("/org/freedesktop/DBus"));
        assert!(text.contains("org.freedesktop.DBus"));
        assert!(text.contains("Hello"));
    }

    /// 自拼的消息必须能被自己的解析器读回来。
    #[test]
    fn build_and_read_round_trip() {
        let message = build_method_call(
            7,
            "org.gnome.Shell.Screenshot",
            "/org/gnome/Shell/Screenshot",
            "org.gnome.Shell.Screenshot",
            "Screenshot",
            "bbs",
            &[1, 0, 0, 0, 0, 0, 0, 0],
        );

        let mut cursor = std::io::Cursor::new(message);
        let incoming = read_message(&mut cursor).expect("read_message 应成功");

        assert_eq!(incoming.kind, MESSAGE_TYPE_METHOD_CALL);
        assert_eq!(incoming.reply_serial, None);
        assert_eq!(incoming.error_name, None);
        assert_eq!(incoming.body, vec![1, 0, 0, 0, 0, 0, 0, 0]);
        // 消息正好读完，没有多余字节。
        assert_eq!(cursor.position() as usize, cursor.get_ref().len());
    }

    /// 用一个手工构造的方法返回消息验证 reply_serial 与消息体解析。
    #[test]
    fn read_method_return_matches_serial() {
        let mut fields = Vec::new();
        push_string_field(&mut fields, FIELD_DESTINATION, ":1.5");
        // reply_serial = 42
        pad_to(&mut fields, STRUCT_ALIGNMENT);
        fields.push(FIELD_REPLY_SERIAL);
        fields.push(1);
        fields.push(b'u');
        fields.push(0);
        fields.extend_from_slice(&42u32.to_le_bytes());
        push_signature_field(&mut fields, FIELD_SIGNATURE, "u");

        let body = 1u32.to_le_bytes();
        let mut message = Vec::new();
        message.push(ENDIAN_LITTLE);
        message.push(MESSAGE_TYPE_METHOD_RETURN);
        message.push(0);
        message.push(PROTOCOL_VERSION);
        message.extend_from_slice(&(body.len() as u32).to_le_bytes());
        message.extend_from_slice(&9u32.to_le_bytes());
        message.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        message.extend_from_slice(&fields);
        pad_to(&mut message, STRUCT_ALIGNMENT);
        message.extend_from_slice(&body);

        let mut cursor = std::io::Cursor::new(message);
        let incoming = read_message(&mut cursor).expect("read_message 应成功");
        assert_eq!(incoming.kind, MESSAGE_TYPE_METHOD_RETURN);
        assert_eq!(incoming.reply_serial, Some(42));
        assert_eq!(read_body_u32(&incoming.body, 0), Some(1));
    }

    /// 错误消息要能同时取出错误名和人类可读文本。
    #[test]
    fn read_error_message_extracts_name_and_text() {
        let mut fields = Vec::new();
        push_string_field(&mut fields, FIELD_ERROR_NAME, "org.freedesktop.DBus.Error.AccessDenied");
        pad_to(&mut fields, STRUCT_ALIGNMENT);
        fields.push(FIELD_REPLY_SERIAL);
        fields.push(1);
        fields.push(b'u');
        fields.push(0);
        fields.extend_from_slice(&11u32.to_le_bytes());

        let mut body = Vec::new();
        append_string(&mut body, "拒绝访问");

        let mut message = Vec::new();
        message.push(ENDIAN_LITTLE);
        message.push(MESSAGE_TYPE_ERROR);
        message.push(0);
        message.push(PROTOCOL_VERSION);
        message.extend_from_slice(&(body.len() as u32).to_le_bytes());
        message.extend_from_slice(&12u32.to_le_bytes());
        message.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        message.extend_from_slice(&fields);
        pad_to(&mut message, STRUCT_ALIGNMENT);
        message.extend_from_slice(&body);

        let mut cursor = std::io::Cursor::new(message);
        let incoming = read_message(&mut cursor).expect("read_message 应成功");
        assert_eq!(incoming.kind, MESSAGE_TYPE_ERROR);
        assert_eq!(incoming.reply_serial, Some(11));
        assert_eq!(incoming.error_name.as_deref(), Some("org.freedesktop.DBus.Error.AccessDenied"));
        assert_eq!(describe_error(&incoming.body), "拒绝访问");
    }

    #[test]
    fn parse_bus_path_accepts_common_addresses() {
        assert_eq!(
            parse_bus_path("unix:path=/run/user/1000/bus,guid=abc123"),
            Some(PathBuf::from("/run/user/1000/bus"))
        );
        assert_eq!(parse_bus_path("unix:guid=abc,path=/tmp/bus"), Some(PathBuf::from("/tmp/bus")));
        // %2F 是 `/` 的转义，D-Bus 地址允许这种写法。
        assert_eq!(
            parse_bus_path("unix:path=%2Frun%2Fuser%2F0%2Fbus"),
            Some(PathBuf::from("/run/user/0/bus"))
        );
        assert_eq!(parse_bus_path("tcp:host=127.0.0.1,port=5555"), None);
        assert_eq!(parse_bus_path("unix:abstract=/tmp/bus"), None);
        assert_eq!(parse_bus_path("unix:path="), None);
    }

    #[test]
    fn hex_encode_is_uppercase() {
        assert_eq!(hex_encode(b"1000"), "31303030");
        assert_eq!(hex_encode(&[0x0A, 0xFF]), "0AFF");
    }

    #[test]
    fn append_string_pads_to_four_bytes() {
        let mut body = vec![1u8];
        append_string(&mut body, "abc");
        // 1 字节前缀 + 3 字节留白 + u32 长度 + 内容 + NUL
        assert_eq!(&body[0..4], &[1, 0, 0, 0]);
        assert_eq!(read_body_u32(&body, 4), Some(3));
        assert_eq!(&body[8..12], b"abc\0");
    }

    /// Screenshot 的 `bbs` 消息体：两个 bool 各占 4 字节，然后才是路径字符串。
    #[test]
    fn screenshot_body_layout_matches_bbs_signature() {
        let mut body = Vec::new();
        append_u32(&mut body, 1);
        append_u32(&mut body, 0);
        append_string(&mut body, "/tmp/x.png");

        assert_eq!(&body[0..8], &[1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(read_body_u32(&body, 8), Some(10));
        assert_eq!(&body[12..22], b"/tmp/x.png");
    }
}
