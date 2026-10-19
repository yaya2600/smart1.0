//! 纯 TypeScript 的 SHA3-256 摘要实现。
//!
//! 为什么不用 npm 包：teamserver 的 `POST /auth/login` 只接受 SHA3-256
//! 十六进制摘要（`red_cell_common::crypto::hash_password_sha3`），而 Tauri 的
//! WebView 在非安全上下文下可能缺失 `crypto.subtle`。为避免为一行摘要引入
//! Rust 侧命令或额外依赖，这里按 FIPS 202 直接实现，并用一组已知测试向量锁定
//! 正确性（见同目录 crypto.test.ts）。

/** Keccak-f[1600] 的 24 个轮常量（FIPS 202 表 2）。 */
const ROUND_CONSTANTS: readonly bigint[] = [
  0x0000_0000_0000_0001n, 0x0000_0000_0000_8082n, 0x8000_0000_0000_808an, 0x8000_0000_8000_8000n,
  0x0000_0000_0000_808bn, 0x0000_0000_8000_0001n, 0x8000_0000_8000_8081n, 0x8000_0000_0000_8009n,
  0x0000_0000_0000_008an, 0x0000_0000_0000_0088n, 0x0000_0000_8000_8009n, 0x0000_0000_8000_000an,
  0x0000_0000_8000_808bn, 0x8000_0000_0000_008bn, 0x8000_0000_0000_8089n, 0x8000_0000_0000_8003n,
  0x8000_0000_0000_8002n, 0x8000_0000_0000_0080n, 0x0000_0000_0000_800an, 0x8000_0000_8000_000an,
  0x8000_0000_8000_8081n, 0x8000_0000_0000_8080n, 0x0000_0000_8000_0001n, 0x8000_0000_8000_8008n,
];

/**
 * ρ 步骤的旋转偏移表 R[x][y]（FIPS 202 表 2），按 lane 索引 x + 5*y 展平存放。
 *
 * 二维原表（行 = y，列 = x）：
 * ```text
 * y\\x | x=0  x=1  x=2  x=3  x=4
 * ----+--------------------------
 * y=0 |   0    1   62   28   27
 * y=1 |  36   44    6   55   20
 * y=2 |   3   10   43   25   39
 * y=3 |  41   45   15   21    8
 * y=4 |  18    2   61   56   14
 * ```
 * 下标必须与状态数组的索引约定（`x + GRID_SIZE * y`）严格一致；
 * 表按列主序读取，错一位整表摘要就全错。
 */
const ROTATION_OFFSETS: readonly number[] = [
  0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56, 14,
];

/** Keccak-f[1600] 的状态规模：5x5 个 64 位 lane。 */
const STATE_LANES = 25;

/** 状态边长：θ / ρ / π / χ 都在 5x5 网格上运算。 */
const GRID_SIZE = 5;

/** SHA3-256 的速率（rate）字节数：1600 - 2*256 = 1088 位 = 136 字节。 */
const RATE_BYTES = 136;

/** SHA3-256 输出长度：256 位 = 32 字节。 */
const OUTPUT_BYTES = 32;

/** 8 位宽：单字节掩码。 */
const BYTE_MASK = 0xff;

/** 64 位掩码：BigInt 运算后截回 lane 宽度。 */
const LANE_MASK = (1n << 64n) - 1n;

/** 每个 lane 的字节数（小端存放）。 */
const LANE_BYTES = 8;

/** Keccak-f[1600] 置换：θ、ρ、π、χ、ι 五步，共 24 轮。 */
function keccakF1600(state: bigint[]): void {
  // 中间数组：ρ/π 重排后、χ 之前的 lane 快照。
  const permuted = new Array<bigint>(STATE_LANES).fill(0n);
  // θ 的列奇偶性缓存。
  const column = new Array<bigint>(GRID_SIZE).fill(0n);

  for (let round = 0; round < ROUND_CONSTANTS.length; round += 1) {
    // θ：按列求奇偶性，再把相邻两列的影响扩散到整列。
    for (let x = 0; x < GRID_SIZE; x += 1) {
      column[x] = state[x] ^ state[x + GRID_SIZE] ^ state[x + 2 * GRID_SIZE]
        ^ state[x + 3 * GRID_SIZE] ^ state[x + 4 * GRID_SIZE];
    }
    for (let x = 0; x < GRID_SIZE; x += 1) {
      const delta = column[(x + 4) % GRID_SIZE] ^ rotateLeft(column[(x + 1) % GRID_SIZE], 1);
      for (let y = 0; y < STATE_LANES; y += GRID_SIZE) {
        state[y + x] = (state[y + x] ^ delta) & LANE_MASK;
      }
    }

    // ρ + π：先按 R 表旋转每个 lane，再按 π 的 (x, y) -> (y, 2x+3y) 规则重排。
    for (let x = 0; x < GRID_SIZE; x += 1) {
      for (let y = 0; y < GRID_SIZE; y += 1) {
        const source = x + GRID_SIZE * y;
        const target = y + GRID_SIZE * ((2 * x + 3 * y) % GRID_SIZE);
        permuted[target] = rotateLeft(state[source], ROTATION_OFFSETS[source]);
      }
    }

    // χ：逐行非线性混合，只与同一行的三个 lane 有关。
    for (let y = 0; y < STATE_LANES; y += GRID_SIZE) {
      for (let x = 0; x < GRID_SIZE; x += 1) {
        state[y + x] =
          (permuted[y + x] ^ (~permuted[y + ((x + 1) % GRID_SIZE)] & permuted[y + ((x + 2) % GRID_SIZE)]))
          & LANE_MASK;
      }
    }

    // ι：把本轮轮常量异或进第一个 lane，打破轮间对称性。
    state[0] = (state[0] ^ ROUND_CONSTANTS[round]) & LANE_MASK;
  }
}

/** 把 64 位值循环左移 `offset` 位。 */
function rotateLeft(value: bigint, offset: number): bigint {
  if (offset === 0) return value & LANE_MASK;
  const shift = BigInt(offset);
  return ((value << shift) | (value >> (64n - shift))) & LANE_MASK;
}

/** UTF-8 编码输入字符串。 */
function toUtf8Bytes(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

/** 把 8 字节小端 lane 异或进状态指定位置。 */
function xorLane(state: bigint[], laneIndex: number, lane: bigint): void {
  state[laneIndex] = (state[laneIndex] ^ lane) & LANE_MASK;
}

/** 从缓冲区指定偏移读取一个 8 字节小端 lane。 */
function readLane(block: Uint8Array, offset: number): bigint {
  let lane = 0n;
  for (let index = LANE_BYTES - 1; index >= 0; index -= 1) {
    lane = (lane << 8n) | BigInt(block[offset + index] ?? 0);
  }
  return lane;
}

/** 计算输入的 SHA3-256 摘要，返回 32 字节。 */
export function sha3_256(input: Uint8Array): Uint8Array {
  const state = new Array<bigint>(STATE_LANES).fill(0n);

  // SHA-3 填充（FIPS 202 §5.1）：先追加一个 0x06（域分隔位 01 + 首位 1），
  // 再用 0x00 填满当前 rate 块，末字节置 0x80 作为结束位。
  //
  // 边界：输入末尾在 rate 块中只剩 1 个空字节时，0x06 与 0x80 必须合并在同一
  // 字节（0x86），此时总长仍为一个 rate 块；若该位已被 0x06 占满，才需要再追加
  // 一整个 rate 块承载 0x80。
  const blockCount = Math.floor(input.length / RATE_BYTES) + 1;
  const paddedLength = blockCount * RATE_BYTES;
  const padded = new Uint8Array(paddedLength);
  padded.set(input);
  padded[input.length] = 0x06;
  padded[paddedLength - 1] = (padded[paddedLength - 1] ?? 0) | 0x80;

  for (let block = 0; block < blockCount; block += 1) {
    const base = block * RATE_BYTES;
    for (let offset = 0; offset < RATE_BYTES; offset += LANE_BYTES) {
      xorLane(state, offset / LANE_BYTES, readLane(padded, base + offset));
    }
    keccakF1600(state);
  }

  const output = new Uint8Array(OUTPUT_BYTES);
  for (let offset = 0; offset < OUTPUT_BYTES; offset += LANE_BYTES) {
    let lane = state[offset / LANE_BYTES];
    for (let index = 0; index < LANE_BYTES; index += 1) {
      output[offset + index] = Number(lane & BigInt(BYTE_MASK));
      lane >>= 8n;
    }
  }
  return output;
}

/** 字节数组转小写十六进制字符串。 */
export function toHex(bytes: Uint8Array): string {
  let hex = "";
  for (const byte of bytes) {
    hex += byte.toString(16).padStart(2, "0");
  }
  return hex;
}

/**
 * 计算明文字符串的 SHA3-256 十六进制摘要。
 *
 * 与 Rust 侧 `hash_password_sha3` 逐字节一致：同一密码必须得到同一摘要，
 * 否则 teamserver 会判为认证失败。
 */
export async function hashPasswordSha3(password: string): Promise<string> {
  return toHex(sha3_256(toUtf8Bytes(password)));
}
