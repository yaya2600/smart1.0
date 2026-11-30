/**
 * RDP 画面推送的二进制协议。
 *
 * 字节布局以 `core/src/remote/rdp/frame.rs` 的 `FrameUpdate::to_wire` 为唯一来源，
 * 这里只做解析、不做任何补位：头 24 字节 + 若干「14 字节矩形头 + 负载」。
 * 所有整数都是小端。
 */

/** 帧消息类型；第一个字节不是它就当未知消息丢弃。 */
export const MSG_TYPE_FRAME = 1;
/** 帧头长度：类型 1 + 保留 1 + 矩形数 2 + 宽 2 + 高 2 + 序号 8 + 脏区 8。 */
export const FRAME_HEADER_LEN = 24;
/** 单块矩形头长度：x 2 + y 2 + w 2 + h 2 + 格式 1 + 保留 1 + 负载长度 4。 */
export const RECT_HEADER_LEN = 14;

/** 单块矩形的像素编码；`Rgba` 是后端目前唯一会产生的格式。 */
export type RectFormat = 0 | 1 | 2 | 3;
/** RGBA8888。 */
export const RECT_FORMAT_RGBA: RectFormat = 0;

/** 脏区包围盒（像素）。 */
export interface DirtyArea {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** 一块矩形更新；`payload` 是原 ArrayBuffer 上的视图，不拷贝。 */
export interface RectPayload {
  x: number;
  y: number;
  w: number;
  h: number;
  format: RectFormat;
  payload: Uint8Array;
}

/** 一次帧更新：整屏尺寸 + 单调序号 + 脏区统计 + 实际变化的矩形。 */
export interface FrameUpdate {
  width: number;
  height: number;
  sequence: number;
  damage: DirtyArea;
  rects: RectPayload[];
}

/**
 * 解析一条帧消息；结构不完整或类型不对时返回 `null`。
 *
 * 为什么逐段校验长度：IPC 通道只保证「整条消息」到达，不保证内容合法；
 * 半截消息直接丢掉，比让 DataView 抛异常打断渲染循环更稳。
 */
export function parseFrameUpdate(buffer: ArrayBuffer): FrameUpdate | null {
  if (buffer.byteLength < FRAME_HEADER_LEN) return null;
  const view = new DataView(buffer);
  if (view.getUint8(0) !== MSG_TYPE_FRAME) return null;

  const rectCount = view.getUint16(2, true);
  const width = view.getUint16(4, true);
  const height = view.getUint16(6, true);
  // 零宽高帧会导致 layoutCanvas 除零与 WebGL/2D 渲染抛异常，直接拒收。
  if (width === 0 || height === 0) return null;
  // 序号是 u64，实际远小于 2^53，转 Number 不丢精度；改 BigInt 只会让热路径更慢。
  const sequence = Number(view.getBigUint64(8, true));
  const damage: DirtyArea = {
    x: view.getUint16(16, true),
    y: view.getUint16(18, true),
    w: view.getUint16(20, true),
    h: view.getUint16(22, true),
  };

  let offset = FRAME_HEADER_LEN;
  const rects: RectPayload[] = [];
  for (let index = 0; index < rectCount; index += 1) {
    if (offset + RECT_HEADER_LEN > buffer.byteLength) return null;
    const x = view.getUint16(offset, true);
    const y = view.getUint16(offset + 2, true);
    const w = view.getUint16(offset + 4, true);
    const h = view.getUint16(offset + 6, true);
    const format = view.getUint8(offset + 8) as RectFormat;
    const payloadLen = view.getUint32(offset + 10, true);
    const payloadStart = offset + RECT_HEADER_LEN;
    if (payloadStart + payloadLen > buffer.byteLength) return null;
    // 零宽高或越界矩形会让 2D ImageData 抛 IndexSizeError 卡死 Tauri Channel，整帧拒收。
    if (w === 0 || h === 0 || x + w > width || y + h > height) return null;
    rects.push({
      x,
      y,
      w,
      h,
      format,
      payload: new Uint8Array(buffer, payloadStart, payloadLen),
    });
    offset = payloadStart + payloadLen;
  }

  return { width, height, sequence, damage, rects };
}