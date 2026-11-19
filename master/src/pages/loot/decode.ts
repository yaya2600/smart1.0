//! loot 附件解码：把 Tauri 命令 `loot_get_base64` 返回的裸 base64 还原成字节。
//!
//! 为什么不直接用 `atob`：WebView2 的 `atob` 遇到空白、缺失 padding 或脏字符会抛
//! `InvalidCharacterError`，而服务端缓存来自分块写入 / 截断，边界字符并不总是干净。
//! 这里做宽进严出的清洗：`=` 之后不再读、空白与字母表外字符直接跳过，
//! 再按每 4 个 6 位值换 3 字节，产出与 Node `Buffer.from(text, "base64")` 一致的字节。

/** base64 字母表：索引即 6 位值，顺序由 RFC 4648 固定，不能重排。 */
const BASE64_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/** `=` 填充字符；出现即表示有效载荷结束，后续字符一律忽略。 */
const PAD_CHAR = "=";

/** 字母表查询表的条目数：覆盖全部 ASCII 码位。 */
const LOOKUP_SIZE = 128;

/** 非字母表字符的查询结果；空白与脏字符都落到这个值上按跳过处理。 */
const LOOKUP_MISS = -1;

/** 6 位值右移 4 位得到首个字节的高 2 位，见 RFC 4648 解码公式。 */
const FIRST_BYTE_SHIFT = 4;

/** 第二字节右移 2 位，承接前两个 6 位值的低 4 位。 */
const SECOND_BYTE_SHIFT = 2;

/** 单个 base64 分组包含的字符数。 */
const GROUP_CHARS = 4;

/** 每个 6 位值占据的位数。 */
const BITS_PER_CHAR = 6;

/** 每个字节的位数。 */
const BITS_PER_BYTE = 8;

/** 单字节掩码，保证写进 `Uint8Array` 的值落在 0..255。 */
const BYTE_MASK = 0xff;

/** 字符 → 6 位值查表；表项为 `LOOKUP_MISS` 时按非法字符跳过。 */
const BASE64_LOOKUP: Int16Array = (() => {
  // 初始化全部为 miss，再把字母表里的字符逐个写回索引。
  const table = new Int16Array(LOOKUP_SIZE).fill(LOOKUP_MISS);
  for (let index = 0; index < BASE64_ALPHABET.length; index += 1) {
    table[BASE64_ALPHABET.charCodeAt(index)] = index;
  }
  return table;
})();

/**
 * 把 base64 文本还原成字节。
 *
 * 输入为空或全是脏字符时返回空数组；残余 1 个字符属于结构性错误，
 * 按丢弃处理——预览场景宁可少一个字节，也不能让抽屉整块崩掉。
 */
export function base64ToBytes(base64: string): Uint8Array {
  if (!base64) {
    return new Uint8Array(0);
  }

  // 第一步：清洗成纯 6 位值序列。
  const values: number[] = [];
  for (let index = 0; index < base64.length; index += 1) {
    const code = base64.charCodeAt(index);
    // `=` 之后没有有效载荷，直接收尾。
    if (code === PAD_CHAR.charCodeAt(0)) {
      break;
    }
    // 非 ASCII 字符（例如用户误粘贴的中文）不可能命中字母表。
    if (code >= LOOKUP_SIZE) {
      continue;
    }
    const value = BASE64_LOOKUP[code];
    if (value !== LOOKUP_MISS) {
      values.push(value);
    }
  }

  // 第二步：每 4 个 6 位值换 3 字节；不足 4 个的尾巴按 2/3 个字符产出 1/2 字节。
  const byteCount = Math.floor((values.length * BITS_PER_CHAR) / BITS_PER_BYTE);
  const bytes = new Uint8Array(byteCount);
  let output = 0;
  for (let index = 0; index + 1 < values.length; index += GROUP_CHARS) {
    const first = values[index];
    const second = values[index + 1];
    // 尾部缺位按 0 补齐，只影响末组的多余位，不影响已完整读到的字节。
    const third = index + 2 < values.length ? values[index + 2] : 0;
    const fourth = index + 3 < values.length ? values[index + 3] : 0;

    // 第 1 字节：first 的高 6 位 + second 的高 2 位。
    bytes[output] = ((first << 2) | (second >> FIRST_BYTE_SHIFT)) & BYTE_MASK;
    output += 1;

    if (index + 2 < values.length) {
      // 第 2 字节：second 的低 4 位 + third 的高 4 位。
      bytes[output] = ((second << 4) | (third >> SECOND_BYTE_SHIFT)) & BYTE_MASK;
      output += 1;
    }

    if (index + 3 < values.length) {
      // 第 3 字节：third 的低 2 位 + fourth 的全部 6 位。
      bytes[output] = ((third << 6) | fourth) & BYTE_MASK;
      output += 1;
    }
  }

  // 正常路径 output === byteCount；异常输入用 subarray 收口，避免返回带尾零的数组。
  return output === byteCount ? bytes : bytes.subarray(0, output);
}
