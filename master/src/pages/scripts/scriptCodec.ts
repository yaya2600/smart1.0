// 脚本库本机文件编码工具：快照文件名拼装 + UTF-8 与 base64 互转。
//
// 为什么单独成文件：scriptLibrary.ts 会被 node 单测直接 import，
// 这里保持零依赖、零 Tauri 引用，任何环境都能执行。

/** 快照文件名前缀：后面紧跟毫秒时间戳，便于按时间排序取最新。 */
export const SNAPSHOT_PREFIX = "smartlink-scripts-";

/** 快照文件名后缀：纯 JSON 文本，人类可读也便于备份。 */
export const SNAPSHOT_SUFFIX = ".json";

/** base64 分块大小，单位字节；避免一次性展开超长字符串导致栈溢出。 */
const BASE64_CHUNK_BYTES = 0x8000;

/** 快照时间戳最多 13 位，可覆盖到公元 2286 年，超出视为非法文件名。 */
const STAMP_MAX_DIGITS = 13;

/**
 * 生成一次脚本库快照的文件名。
 *
 * @param updatedAtMs 快照生成时刻，单位毫秒
 * @returns 形如 smartlink-scripts-1762992000000.json 的文件名
 */
export function buildSnapshotFileName(updatedAtMs: number): string {
  // 取整并夹到非负，避免负号或小数破坏文件名格式
  const stamp = Math.max(0, Math.floor(updatedAtMs));
  return `${SNAPSHOT_PREFIX}${stamp}${SNAPSHOT_SUFFIX}`;
}

/** 取出文件名中间的时间戳片段；前后缀不匹配或片段非纯数字时返回 null。 */
function stampBody(name: string): string | null {
  if (!name.startsWith(SNAPSHOT_PREFIX) || !name.endsWith(SNAPSHOT_SUFFIX)) return null;
  const body = name.slice(SNAPSHOT_PREFIX.length, name.length - SNAPSHOT_SUFFIX.length);
  if (!/^\d+$/.test(body)) return null;
  return body;
}

/** 判断文件名是否为脚本库快照；目录里其它文件一律忽略。 */
export function isSnapshotFileName(name: string): boolean {
  return stampBody(name) !== null;
}

/**
 * 从快照文件名还原毫秒时间戳。
 *
 * @param name 目录项文件名
 * @returns 毫秒时间戳；名字不合法或位数异常时返回 null
 */
export function parseSnapshotTimestamp(name: string): number | null {
  const body = stampBody(name);
  if (body === null) return null;
  // 位数超过 13 位说明不是本模块生成的文件，宁可忽略也不要解析出错误时间
  if (body.length > STAMP_MAX_DIGITS) return null;
  const value = Number(body);
  return Number.isFinite(value) ? value : null;
}

/**
 * 把 UTF-8 文本编码成 base64。
 *
 * 分块拼接而不是 String.fromCharCode(...bytes) 展开：后者在长脚本上会爆栈。
 *
 * @param text 任意文本（脚本库 JSON）
 * @returns 标准 base64 字符串
 */
export function encodeBase64Utf8(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += BASE64_CHUNK_BYTES) {
    const end = Math.min(offset + BASE64_CHUNK_BYTES, bytes.length);
    let chunk = "";
    for (let index = offset; index < end; index += 1) {
      chunk += String.fromCharCode(bytes[index]);
    }
    binary += chunk;
  }
  return btoa(binary);
}

/**
 * 把 base64 还原成 UTF-8 文本。
 *
 * @param base64 Rust 侧 local_fs_read 返回的 content 字段
 * @returns 解码后的文本；调用方仍需自行解析 JSON
 */
export function decodeBase64Utf8(base64: string): string {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index);
  }
  return new TextDecoder().decode(bytes);
}
