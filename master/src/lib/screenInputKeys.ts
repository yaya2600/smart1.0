//! 2600 输入通道的「语义层」：坐标归一、滚轮折算、VK 映射与按键记账。
//!
//! 与 `screenInput.ts` 的分工：那边只管字节布局，这边管「浏览器事件值
//! 怎么变成协议值」以及「哪些键还按着」。这样编码器可以单独逐字节校验，
//! 键位表也能单独用测试锁定。
//!
//! 释放顺序与 Rust 端 `common/src/input/state.rs` 的 `InputTracker`
//! 完全一致：先 VK 升序、再鼠标按钮升序。两侧对拍时顺序必须相同。

import {
  INPUT_BATCH_MAX_EVENTS,
  INPUT_COORD_MAX,
  INPUT_WHEEL_UNIT,
  encodeInputBatch,
  type InputEvent,
  type ProtocolButton,
} from "./screenInput.ts";

/** 单次滚轮最多折算的格数：防止触控板长滑把一条事件推成上千格。 */
export const INPUT_WHEEL_MAX_STEPS = 20;

/** 浏览器一个滚轮「格」的典型像素增量；用于把 DOM deltaY 折算成格数。 */
const WHEEL_PIXEL_PER_NOTCH = 100;

/**
 * 把画布坐标折算成协议归一化坐标。
 *
 * 用 `size - 1` 做分母：最后一列/行像素映射到 65535，不能溢出到画布外。
 *
 * @param value 画布内的像素坐标（0 起）
 * @param size 画布显示尺寸（像素）
 * @returns 0..65535；画布尺寸 ≤1 时返回 0，避免除零
 */
export function normalizeCoord(value: number, size: number): number {
  if (!Number.isFinite(value) || !Number.isFinite(size) || size <= 1) return 0;
  const clamped = Math.min(Math.max(value, 0), size - 1);
  return Math.round((clamped / (size - 1)) * INPUT_COORD_MAX);
}

/**
 * 把 DOM 的 `deltaY` 折算成协议滚轮增量。
 *
 * DOM 正值表示向下，协议正值表示向上，因此符号取反。
 * 不足一格按一格算，超过上限截断——留一格比丢掉一次滚动更符合直觉。
 *
 * @param deltaY 浏览器 WheelEvent.deltaY（像素口径）
 */
export function normalizeWheel(deltaY: number): number {
  if (!Number.isFinite(deltaY) || deltaY === 0) return 0;
  const direction = deltaY > 0 ? -1 : 1;
  const steps = Math.min(
    INPUT_WHEEL_MAX_STEPS,
    Math.max(1, Math.round(Math.abs(deltaY) / WHEEL_PIXEL_PER_NOTCH)),
  );
  return direction * steps * INPUT_WHEEL_UNIT;
}

/** 字母键 VK 起点：`KeyA` → 0x41（Windows VK_A）。 */
const VK_LETTER_A = 0x41;
/** 数字键 VK 起点：`Digit0` → 0x30（Windows VK_0）。 */
const VK_DIGIT_0 = 0x30;
/** 小键盘数字 VK 起点：`Numpad0` → 0x60（Windows VK_NUMPAD0）。 */
const VK_NUMPAD_0 = 0x60;
/** 字母表长度，用于批量生成 KeyA..KeyZ。 */
const LETTER_COUNT = 26;
/** 数字个数，用于批量生成 Digit0..Digit9。 */
const DIGIT_COUNT = 10;
/** F1 的 VK；F1..F12 连续。 */
const VK_F1 = 0x70;
/** 功能键个数。 */
const FUNCTION_KEY_COUNT = 12;
/** 方向键 VK 起点：ArrowLeft = 0x25。 */
const VK_ARROW_LEFT = 0x25;

/** `KeyboardEvent.code` → Windows 虚拟键码；未收录的键返回 undefined。 */
const VK_TABLE: Readonly<Record<string, number>> = (() => {
  const table: Record<string, number> = {
    // 编辑与导航
    Backspace: 0x08,
    Tab: 0x09,
    Enter: 0x0d,
    NumpadEnter: 0x0d,
    Escape: 0x1b,
    Space: 0x20,
    PageUp: 0x21,
    PageDown: 0x22,
    End: 0x23,
    Home: 0x24,
    ArrowLeft: VK_ARROW_LEFT,
    ArrowUp: 0x26,
    ArrowRight: 0x27,
    ArrowDown: 0x28,
    Insert: 0x2d,
    Delete: 0x2e,
    // 修饰键：左右分开，对应 Windows 的 VK_L* / VK_R*
    ShiftLeft: 0xa0,
    ShiftRight: 0xa1,
    ControlLeft: 0xa2,
    ControlRight: 0xa3,
    AltLeft: 0xa4,
    AltRight: 0xa5,
    MetaLeft: 0x5b,
    MetaRight: 0x5c,
    // 锁定键与系统键
    CapsLock: 0x14,
    NumLock: 0x90,
    ScrollLock: 0x91,
    PrintScreen: 0x2c,
    Pause: 0x13,
    ContextMenu: 0x5d,
    // 符号键按美式布局；中文输入主要走 Text 事件，这里只服务组合键
    Semicolon: 0xba,
    Equal: 0xbb,
    Comma: 0xbc,
    Minus: 0xbd,
    Period: 0xbe,
    Slash: 0xbf,
    Backquote: 0xc0,
    BracketLeft: 0xdb,
    Backslash: 0xdc,
    BracketRight: 0xdd,
    Quote: 0xde,
  };
  for (let index = 0; index < LETTER_COUNT; index += 1) {
    table[`Key${String.fromCharCode(VK_LETTER_A + index)}`] = VK_LETTER_A + index;
  }
  for (let index = 0; index < DIGIT_COUNT; index += 1) {
    table[`Digit${String(index)}`] = VK_DIGIT_0 + index;
    table[`Numpad${String(index)}`] = VK_NUMPAD_0 + index;
  }
  for (let index = 0; index < FUNCTION_KEY_COUNT; index += 1) {
    table[`F${String(index + 1)}`] = VK_F1 + index;
  }
  return table;
})();

/**
 * `KeyboardEvent.code` → 虚拟键码。
 *
 * @returns 未收录的键返回 null（例如输入法组合键、厂商自定义键）
 */
export function codeToVk(code: string): number | null {
  return VK_TABLE[code] ?? null;
}

/**
 * 按键状态记账：记录当前按下的键盘键与鼠标键。
 *
 * 作用有二：
 * 1. 对 DOM 的重复事件再做一层去重，避免同一次按下被发送多次；
 * 2. 失焦 / 断开 / 关闭控制时把残留按键全部抬起，杜绝目标端粘键。
 */
export class InputTracker {
  /** 当前按下的虚拟键码集合。 */
  private readonly keys = new Set<number>();
  /** 当前按下的鼠标键集合。 */
  private readonly buttons = new Set<ProtocolButton>();

  /** 记录一次键盘按下；返回 true 表示这是新按下（此前未记录）。 */
  keyDown(vk: number): boolean {
    if (vk === 0) return false;
    if (this.keys.has(vk)) return false;
    this.keys.add(vk);
    return true;
  }

  /** 记录一次键盘抬起；返回 true 表示此前确实处于按下状态。 */
  keyUp(vk: number): boolean {
    return this.keys.delete(vk);
  }

  /** 记录一次鼠标键按下；返回 true 表示这是新按下。 */
  buttonDown(button: ProtocolButton): boolean {
    if (this.buttons.has(button)) return false;
    this.buttons.add(button);
    return true;
  }

  /** 记录一次鼠标键抬起；返回 true 表示此前确实处于按下状态。 */
  buttonUp(button: ProtocolButton): boolean {
    return this.buttons.delete(button);
  }

  /** 是否还有任何按键处于按下状态。 */
  hasPressed(): boolean {
    return this.keys.size > 0 || this.buttons.size > 0;
  }

  /**
   * 生成「全部抬起」事件序列并清空状态。
   *
   * 顺序固定：先按 VK 升序释放键盘，再按按钮升序释放鼠标，
   * 与 Rust 端 `release_all()` 一致，便于两侧单测互相印证。
   */
  releaseAllEvents(): InputEvent[] {
    const events: InputEvent[] = [];
    for (const vk of [...this.keys].sort((left, right) => left - right)) {
      events.push({ kind: "key", vk, down: false });
    }
    for (const button of [...this.buttons].sort((left, right) => left - right)) {
      events.push({ kind: "button", button, down: false });
    }
    this.clear();
    return events;
  }

  /** 清空记账（不产生事件）。 */
  clear(): void {
    this.keys.clear();
    this.buttons.clear();
  }
}

/**
 * 生成「全部抬起」的批次序列；没有按下键时返回空数组。
 *
 * 超过 32 条时按批切开，由调用方逐批发送——只发前 32 条会让后面的键粘住。
 *
 * @param seq 首个批次序号；后续批次依次 +1
 * @param tracker 按键记账（调用后已清空）
 */
export function releaseAllBatches(
  seq: number,
  tracker: InputTracker,
): { seq: number; bytes: Uint8Array }[] {
  const events = tracker.releaseAllEvents();
  if (events.length === 0) return [];
  const batches: { seq: number; bytes: Uint8Array }[] = [];
  for (let index = 0; index < events.length; index += INPUT_BATCH_MAX_EVENTS) {
    batches.push({
      seq: seq + batches.length,
      bytes: encodeInputBatch(seq + batches.length, events.slice(index, index + INPUT_BATCH_MAX_EVENTS)),
    });
  }
  return batches;
}