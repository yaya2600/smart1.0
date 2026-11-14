// 脚本仓库左栏：本机脚本列表。
//
// 只做渲染与选择回调，搜索、选中、过滤状态全部由 useScriptLibrary 持有，
// 这样列表与编辑器不会各自保存一份真实来源。
//
// 列表项显示三行：
// 1. 名称（单行省略，hover 显示全名）；
// 2. 语言 + 最近更新时间；
// 3. 说明（有才显示，同样省略）。
//
// 选中态由 selectedId 决定，但新建模式下强制不高亮：
// 新建时 selectedId 为 null，仍要避免用户误点列表后切回旧记录。

import { IconInbox } from "../../components/icons";
import type { ScriptLanguage, ScriptRecord } from "../../lib/scriptLibrary";
import { formatDateTime } from "../../lib/timeFormat";

/** 语言展示名：只影响界面文案，不参与命令拼装。 */
const LANGUAGE_LABEL: Record<ScriptLanguage, string> = {
  powershell: "PowerShell",
  cmd: "CMD",
};

/**
 * 列表组件的输入。
 *
 * scripts 与 visible 分开传入是为了区分两种空态：
 * - scripts 为空：脚本库确实是空的，提示「新建」；
 * - scripts 非空但 visible 为空：只是搜索没命中，提示换关键字。
 * 只传 visible 会让这两种情况无法区分。
 */
export interface ScriptListProps {
  /** 全量脚本，用于区分「库为空」和「搜索无结果」 */
  scripts: ScriptRecord[];
  /** 过滤后的脚本 */
  visible: ScriptRecord[];
  /** 当前选中的记录 id */
  selectedId: string | null;
  /** 是否处于新建模式：新建时列表不显示选中态 */
  creating: boolean;
  /** 点击一条脚本 */
  onSelect: (record: ScriptRecord) => void;
}

/**
 * 脚本列表。
 *
 * 使用 button 而不是 div：键盘可直接 Tab + Enter 选择，
 * 不需要额外补 tabIndex 与 keydown 处理。
 */
export function ScriptList({ scripts, visible, selectedId, creating, onSelect }: ScriptListProps) {
  // 空态文案按「库空」与「搜索无结果」分流，避免用户以为脚本被删了
  const libraryEmpty = scripts.length === 0;

  return (
    <aside className="scripts-list" aria-label="脚本列表">
      <div className="scripts-list-scroll">
        {visible.length === 0 ? (
          <div className="scripts-list-empty">
            <IconInbox className="i-20" />
            <strong>{libraryEmpty ? "还没有脚本" : "没有匹配的脚本"}</strong>
            <p>
              {libraryEmpty
                ? "点击右上角「新建脚本」开始，内容只写入本机。"
                : "换一个关键字，或清空搜索框。"}
            </p>
          </div>
        ) : (
          visible.map((record) => (
            <button
              key={record.id}
              type="button"
              // 新建模式下不高亮任何一项，避免旧记录看起来仍被选中
              className={
                !creating && record.id === selectedId ? "scripts-item is-active" : "scripts-item"
              }
              onClick={() => onSelect(record)}
            >
              <span className="scripts-item-name" title={record.name}>
                {record.name}
              </span>
              {/* 第二行固定为「语言 · 更新时间」，不随说明是否存在而移动 */}
              <span className="scripts-item-meta">
                {LANGUAGE_LABEL[record.language]} · {formatDateTime(record.updatedAt)}
              </span>
              {/* 说明可留空：为空时不渲染第三行，列表项自然变矮 */}
              {record.description ? (
                <span className="scripts-item-desc">{record.description}</span>
              ) : null}
            </button>
          ))
        )}
      </div>
    </aside>
  );
}