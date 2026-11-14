// 脚本库的纯函数层：草稿构造、列表过滤与保存结果的拼装。
//
// 这一层刻意不引用 React、不引用文件接口：
// - hook 只负责把输入接到这些函数上，状态迁移更容易读；
// - 纯函数可以直接单测，不需要渲染组件或桩掉 Tauri 命令；
// - 保存时的「新建还是覆盖」判断集中在一处，避免和界面逻辑漂移。

import { createScript, type ScriptDraft, type ScriptRecord } from "../../lib/scriptLibrary";

/** 新建草稿的默认语言：PowerShell 能力最完整，也是脚本页的默认选项。 */
export const DEFAULT_LANGUAGE = "powershell" as const;

/** 正文换行归一化模式：Windows 编辑器的 CRLF 统一存成 LF，避免快照里混用。 */
const CRLF_PATTERN = /\r\n/g;

/** 保存结果的形状：写回列表的完整数组 + 本次保存记录的 id。 */
export interface SaveOutcome {
  /** 合并后的完整脚本数组，交给存储层整份写入 */
  next: ScriptRecord[];
  /** 本次保存的记录 id；新建时即新生成的 id */
  savedId: string;
}

/** 返回一份全新的空草稿，避免多处共享同一个对象引用。 */
export function emptyDraft(): ScriptDraft {
  return {
    name: "",
    description: "",
    language: DEFAULT_LANGUAGE,
    content: "",
  };
}

/**
 * 把已保存记录转成编辑器草稿。
 *
 * 只挑编辑器可编辑的四个字段，id / createdAt / updatedAt 属于存储层，
 * 不进入草稿，防止表单误改元数据。
 *
 * @param record 已保存的脚本记录
 * @returns 可直接放入编辑器的草稿
 */
export function draftFromRecord(record: ScriptRecord): ScriptDraft {
  return {
    name: record.name,
    description: record.description,
    language: record.language,
    content: record.content,
  };
}

/** 把任意抛出值收敛成一句可读文本，供表单错误位直接展示。 */
export function describeError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * 按关键字过滤脚本。
 *
 * 匹配范围是「名称 + 说明」，统一转小写做包含判断：
 * 脚本内容可能很长，不参与搜索，避免大正文拖慢每次按键。
 *
 * @param records 全量脚本
 * @param query 用户输入的关键字；空串表示不过滤
 * @returns 过滤后的脚本数组，顺序保持不变
 */
export function filterScripts(records: ScriptRecord[], query: string): ScriptQueryResult {
  const keyword = query.trim().toLowerCase();
  if (!keyword) return records;
  return records.filter((record) =>
    `${record.name}\n${record.description}`.toLowerCase().includes(keyword),
  );
}

/** 过滤结果的别名：写出来是为了让调用点读起来是「脚本数组」。 */
export type ScriptQueryResult = ScriptRecord[];

/**
 * 拼装一次保存的结果。
 *
 * 覆盖已有记录时保留 id、createdAt 等元数据，只改可编辑字段与 updatedAt；
 * 新建时走 scriptLibrary 的 createScript，保证 id 与时间戳生成规则一致。
 *
 * @param params.scripts 保存前的全量列表
 * @param params.currentRecord 当前编辑的已保存记录；新建模式为 null
 * @param params.draft 编辑器草稿（调用方已做名称 trim）
 * @param params.now 本次保存时刻，测试可注入固定值
 * @returns 合并后的完整数组与本次保存的 id
 */
export function buildSaveOutcome(params: {
  scripts: ScriptRecord[];
  currentRecord: ScriptRecord | null;
  draft: ScriptDraft;
  now: Date;
}): SaveOutcome {
  const { scripts, currentRecord, draft, now } = params;
  const content = draft.content.replace(CRLF_PATTERN, "\n");

  // 覆盖：逐条比对 id，命中的记录替换可编辑字段并刷新 updatedAt
  if (currentRecord) {
    const next = scripts.map((record) =>
      record.id === currentRecord.id
        ? {
            ...record,
            name: draft.name,
            description: draft.description.trim(),
            language: draft.language,
            content,
            updatedAt: now.toISOString(),
          }
        : record,
    );
    return { next, savedId: currentRecord.id };
  }

  // 新建：createScript 统一生成 id / createdAt / updatedAt，新脚本排在列表最前
  const record = createScript({ ...draft, content }, now);
  return { next: [record, ...scripts], savedId: record.id };
}

/**
 * 从列表中移除一条记录。
 *
 * 返回新数组而不是原地 splice，保证 React 能通过引用变化感知更新。
 *
 * @param records 保存前的全量列表
 * @param id 要删除的记录 id
 * @returns 删除后的新数组
 */
export function removeRecordById(records: ScriptRecord[], id: string): ScriptRecord[] {
  return records.filter((record) => record.id !== id);
}