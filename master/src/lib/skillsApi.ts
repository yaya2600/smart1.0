/**
 * 技能读写的 Tauri 桥。
 *
 * 只用 `commands.ts` 的 `call`，页面里禁止 fetch / XHR。
 * 返回形状与 Rust 侧 `commands::skills` 一一对应。
 */

import { CMD, call } from "./commands";

/** 技能摘要：设置页列表用。 */
export interface SkillView {
  /** 技能目录名，也是唯一标识。 */
  name: string;
  /** SKILL.md frontmatter 里的 description。 */
  description: string;
  /** 风险级别（low / medium / high 等，由 Rust 侧枚举序列化）。 */
  risk: string;
  /** SKILL.md 字节数。 */
  sizeBytes: number;
  /** 最后修改时间（ISO 8601），未知时为 null。 */
  updatedAt: string | null;
}

/** 技能详情：编辑器用。 */
export interface SkillDetail extends SkillView {
  /** SKILL.md 绝对路径。 */
  path: string;
  /** SKILL.md 全文。 */
  content: string;
}

/** 列出 skills/ 下所有可加载技能。 */
export function skillList(): Promise<SkillView[]> {
  return call<SkillView[]>(CMD.skillList);
}

/** 读一个技能全文。 */
export function skillRead(name: string): Promise<SkillDetail> {
  return call<SkillDetail>(CMD.skillRead, { name });
}

/** 写一个技能；同名覆盖前 Rust 侧自动存历史版本。 */
export function skillWrite(name: string, content: string): Promise<SkillDetail> {
  return call<SkillDetail>(CMD.skillWrite, { name, content });
}

/** 软删一个技能；返回是否真的删掉。 */
export function skillDelete(name: string): Promise<boolean> {
  return call<boolean>(CMD.skillDelete, { name });
}
