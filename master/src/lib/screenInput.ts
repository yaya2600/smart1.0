//! 2600 输入通道（`CommandInput`）的线上编解码。
//!
//! 与 Rust 端 `common/src/input/codec.rs` 一一对应，**所有多字节整数一律大端**：
//!
//! ```text
//! [seq u32][count u8][events...]
//!
//! 1 绝对移动 [x u16][y u16]   坐标 0..65535
//! 2 鼠标按键 [btn u8][down u8]
//! 3 滚轮     [delta i16]      单位 120，正数=上
//! 4 键盘     [vk u16][down u8]
//! 5 文本     [len u16][utf8]  len 为字节数，≤65535
//! ```
//!
//! 本模块只做纯函数转换，不碰 DOM、不发网络请求，便于 node 单测逐字节校验。
//! 坐标/滚轮归一、VK 表与按键记账在 `screenInputKeys.ts`，
//! 事件采集与发送在 `useScreenInput.ts`。
//!
//! 协议契约见 `docs/SCREEN-STREAM-PROTOCOL.md`「输入通道（2600）」。

/** 输入通道命令号：`DemonCommand::CommandInput` = 2600。 */
export const INPUT_COMMAND_ID = "2600";

/** 单批最多事件数。出处：`docs/PLAN-SMARTLINK-V1.md` §5「最多 32 事件 / 批」。 */
export const INPUT_BATCH_MAX_EVENTS = 32;

/** 归一化坐标上限：Windows `MOUSEEVENTF_ABSOLUTE` 使用 0..65535。 */
export const INPUT_COORD_MAX = 65535;

/** 单个文本事件允许的最大 UTF-8 字节数（线上 `len` 是 u16）。 */
export const INPUT_TEXT_MAX_BYTES = 65535;

/** 滚轮一格对应的增量。出处：Windows `WHEEL_DELTA` = 120。 */
export const INPUT_WHEEL_UNIT = 120;

/** 事件标签：鼠标绝对移动。 */
const TAG_MOUSE_MOVE_ABS = 1;
/** 事件标签：鼠标按键按下 / 抬起。 */
const TAG_MOUSE_BUTTON = 2;
/** 事件标签：滚轮。 */
const TAG_WHEEL = 3;
/** 事件标签：键盘按键按下 / 抬起。 */
const TAG_KEY = 4;
/** 事件标签：Unicode 文本。 */
const TAG_TEXT = 5;

/** 批次头长度：`seq u32` + `count u8`，单位字节。 */
const BATCH_HEADER_LEN = 5;

/** 鼠标键线上编号：与 `common/src/input/codec.rs` 的 `INPUT_MOUSE_BUTTON_*` 一致。 */
export type ProtocolButton = 1 | 2 | 3 | 4 | 5;

/** 线上按钮编号：左键。 */
export const PROTOCOL_BUTTON_LEFT: ProtocolButton = 1;
/** 线上按钮编号：右键。 */
export const PROTOCOL_BUTTON_RIGHT: ProtocolButton = 2;
/** 线上按钮编号：中键（滚轮键）。 */
export const PROTOCOL_BUTTON_MIDDLE: ProtocolButton = 3;
/** 线上按钮编号：侧键 X1。 */
export const PROTOCOL_BUTTON_X1: ProtocolButton = 4;
/** 线上按钮编号：侧键 X2。 */
export const PROTOCOL_BUTTON_X2: ProtocolButton = 5;

/**
 * 浏览器 `MouseEvent.button` → 协议编号。
 *
 * 两套编号不同：DOM 是 0=左、1=中、2=右、3=X1、4=X2；
 * 协议是 1=左、2=右、3=中、4=X1、5=X2。必须显式换，
 * 直接把 DOM 值写进线上会让中键和右键互换。
 */
export function protocolButtonFromDom(button: number): ProtocolButton | null {
  switch (button) {
    case 0:
      return PROTOCOL_BUTTON_LEFT;
    case 1:
      return PROTOCOL_BUTTON_MIDDLE;
    case 2:
      return PROTOCOL_BUTTON_RIGHT;
    case 3:
      return PROTOCOL_BUTTON_X1;
    case 4:
      return PROTOCOL_BUTTON_X2;
    default:
      return null;
  }
}

/** 一条待编码的输入事件（坐标已归一化到 0..65535）。 */
export type InputEvent =
  | { kind: "move-abs"; x: number; y: number }
  | { kind: "button"; button: ProtocolButton; down: boolean }
  | { kind: "wheel"; delta: number }
  | { kind: "key"; vk: number; down: boolean }
  | { kind: "text"; text: string };

/** 单字节全 1 掩码。 */
const BYTE_MASK = 0xff;

/** u16 高字节右移位数。 */
const U16_HIGH_SHIFT = 8;

/** 十六进制基数字，仅用于测试断言常量导出。 */
const U16_MASK = BYTE_MASK | (BYTE_MASK << U16_HIGH_SHIFT);

/** 一条事件在线上占用的字节数（文本按 UTF-8 实际长度算）。 */
function wireLength(event: InputEvent): number {
  switch (event.kind) {
    case "move-abs":
      return 1 + 4;
    case "button":
      return 1 + 2;
    case "wheel":
      return 1 + 2;
    case "key":
      return 1 + 3;
    case "text":
      return 1 + 2 + new TextEncoder().encode(event.text).length;
  }
}

/** 写一条事件到输出缓冲区，返回写入后的偏移。 */
function writeEvent(view: DataView, bytes: Uint8Array, offset: number, event: InputEvent): number {
  switch (event.kind) {
    case "move-abs":
      view.setUint8(offset, TAG_MOUSE_MOVE_ABS);
      view.setUint16(offset + 1, event.x);
      view.setUint16(offset + 3, event.y);
      return offset + 5;
    case "button":
      view.setUint8(offset, TAG_MOUSE_BUTTON);
      view.setUint8(offset + 1, event.button);
      view.setUint8(offset + 2, event.down ? 1 : 0);
      return offset + 3;
    case "wheel":
      view.setUint8(offset, TAG_WHEEL);
      view.setInt16(offset + 1, event.delta);
      return offset + 3;
    case "key":
      view.setUint8(offset, TAG_KEY);
      view.setUint16(offset + 1, event.vk);
      view.setUint8(offset + 3, event.down ? 1 : 0);
      return offset + 4;
    case "text": {
      const encoded = new TextEncoder().encode(event.text);
      view.setUint8(offset, TAG_TEXT);
      view.setUint16(offset + 1, encoded.length);
      bytes.set(encoded, offset + 3);
      return offset + 3 + encoded.length;
    }
  }
}

/**
 * 编码一批输入事件。
 *
 * @param seq 批次序号（u32，调用方自增；只用于日志与调试，不参与重放去重）
 * @param events 1..=32 条事件
 * @throws RangeError 序号越界、批为空、超过 32 条、或文本超长
 */
export function encodeInputBatch(seq: number, events: readonly InputEvent[]): Uint8Array {
  if (!Number.isInteger(seq) || seq < 0 || seq > 0xffffffff) {
    throw new RangeError(`输入批次序号非法：${String(seq)}，要求 0..=4294967295 的整数`);
  }
  if (events.length === 0) {
    throw new RangeError("输入批次不能为空");
  }
  if (events.length > INPUT_BATCH_MAX_EVENTS) {
    throw new RangeError(
      `输入批次事件数 ${String(events.length)} 超过上限 ${String(INPUT_BATCH_MAX_EVENTS)}`,
    );
  }

  let total = BATCH_HEADER_LEN;
  for (const event of events) {
    if (event.kind === "text") {
      const size = new TextEncoder().encode(event.text).length;
      if (size === 0) {
        throw new RangeError("文本事件不能为空串");
      }
      if (size > INPUT_TEXT_MAX_BYTES) {
        throw new RangeError(
          `文本事件 ${String(size)} 字节超过上限 ${String(INPUT_TEXT_MAX_BYTES)}`,
        );
      }
    }
    total += wireLength(event);
  }

  const out = new Uint8Array(total);
  const view = new DataView(out.buffer);
  view.setUint32(0, seq);
  view.setUint8(4, events.length);
  let offset = BATCH_HEADER_LEN;
  for (const event of events) {
    offset = writeEvent(view, out, offset, event);
  }
  return out;
}

/**
 * 按 UTF-8 字节上限把长文本切成多条文本事件。
 *
 * 按**码点**遍历，绝不在多字节字符中间下刀；单个码点超过上限时
 * 直接抛错（UTF-8 单码点最多 4 字节，正常不会触发）。
 *
 * @param text 用户输入的一整段文本
 * @returns 至少一条文本事件；空串返回空数组
 */
export function splitTextEvents(text: string): InputEvent[] {
  if (text === "") return [];
  const events: InputEvent[] = [];
  let buffer = "";
  let used = 0;
  for (const char of text) {
    // for..of 按码点迭代，代理对不会被拆开
    const size = new TextEncoder().encode(char).length;
    if (size > INPUT_TEXT_MAX_BYTES) {
      throw new RangeError(`单个字符 ${String(size)} 字节超过文本事件上限`);
    }
    if (used + size > INPUT_TEXT_MAX_BYTES) {
      events.push({ kind: "text", text: buffer });
      buffer = "";
      used = 0;
    }
    buffer += char;
    used += size;
  }
  if (buffer !== "") events.push({ kind: "text", text: buffer });
  return events;
}

/** 按 32 条上限把事件序列切成多批（保持原顺序）。 */
export function chunkInputEvents(events: readonly InputEvent[]): InputEvent[][] {
  const chunks: InputEvent[][] = [];
  for (let index = 0; index < events.length; index += INPUT_BATCH_MAX_EVENTS) {
    chunks.push(events.slice(index, index + INPUT_BATCH_MAX_EVENTS));
  }
  return chunks;
}

/** 把字节数组编码成 base64（与 screenStreamCommand 的既有范式一致）。 */
export function base64FromBytes(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary);
}

/** 事件标签与批次头长度导出，供单测断言（避免测试里重复写魔数）。 */
export const INPUT_WIRE = {
  tagMouseMoveAbs: TAG_MOUSE_MOVE_ABS,
  tagMouseButton: TAG_MOUSE_BUTTON,
  tagWheel: TAG_WHEEL,
  tagKey: TAG_KEY,
  tagText: TAG_TEXT,
  headerBytes: BATCH_HEADER_LEN,
  u16Mask: U16_MASK,
} as const;