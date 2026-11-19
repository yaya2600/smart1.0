// 脚本仓库右栏：编辑器表单与底部操作条。
//
// 组件本身不持有业务状态：字段值、脏标记、校验错误都由 useScriptLibrary 提供，
// 这里只把「输入」翻译成 updateDraft 补丁，把「按钮」翻译成回调。
// 执行区通过 children 注入，避免编辑器与下发逻辑互相引用。
//
// 为什么把表单拆成独立组件：
// 1. 页面壳只关心「谁被选中」，不关心输入事件；
// 2. 空态、编辑态、错误态三种渲染集中在一个文件，改文案不用翻两个文件；
// 3. 执行区由外部注入，编辑器可以在没有会话时独立渲染。
//
// 本组件是纯展示层：不读文件、不调 Tauri 命令、不持有延时器，
// 所有副作用都通过 props 里的回调交回 useScriptLibrary。
// 这样单测可以直接渲染它并传入假草稿，不需要启动整个页面。

import type { ReactNode } from "react";
import { Input } from "../../components/ui/input";
import { Textarea } from "../../components/ui/textarea";
import { Button } from "../../components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../components/ui/select";
import { IconCheck, IconCode } from "../../components/icons";
import {
  MAX_EXECUTION_COMMAND_CHARS,
  type ScriptDraft,
  type ScriptLanguage,
  type ScriptRecord,
} from "../../lib/scriptLibrary";

/** 编辑器组件的输入。 */
export interface ScriptEditorProps {
  /** 是否需要显示编辑器；false 时显示空态 */
  editorOpen: boolean;
  /** 当前记录对应的已保存版本；新建模式为 null */
  currentRecord: ScriptRecord | null;
  /** 编辑器草稿 */
  draft: ScriptDraft;
  /** 是否存在未保存修改 */
  dirty: boolean;
  /** 表单级校验错误 */
  formError: string | null;
  /** 保存按钮是否可用 */
  canSave: boolean;
  /** 保存请求是否在飞 */
  saving: boolean;
  /** 修改草稿任一字段 */
  onUpdate: (patch: Partial<ScriptDraft>) => void;
  /** 进入新建模式 */
  onCreate: () => void;
  /** 放弃修改 */
  onDiscard: () => void;
  /** 打开删除确认弹窗 */
  onDelete: (record: ScriptRecord) => void;
  /** 保存当前草稿 */
  onSave: () => void;
  /** 执行区，挂在编辑器下方 */
  children?: ReactNode;
}

/**
 * 脚本编辑器与底部操作条。
 *
 * 渲染分三段：
 * - 空态：没有选中记录也没有新建时，只给一个新建入口；
 * - 表单：名称 / 语言 / 说明 / 正文，顺序与 ScriptDraft 字段一致；
 * - 底栏：错误 > 脏标记 > 已保存 三选一，加上放弃 / 删除 / 保存。
 *
 * 底栏状态优先级说明：错误必须压过「有未保存修改」，
 * 否则写盘失败后用户只能看到「有未保存修改」，误以为只是没点保存。
 */
export function ScriptEditor({
  editorOpen,
  currentRecord,
  draft,
  dirty,
  formError,
  canSave,
  saving,
  onUpdate,
  onCreate,
  onDiscard,
  onDelete,
  onSave,
  children,
}: ScriptEditorProps) {
  // 空态分支：editorOpen=false 表示既没有选中记录，也不在新建模式。
  // 此时只渲染说明与新建入口，不渲染任何可编辑控件，
  // 避免用户误以为输入内容会自动保存。
  //
  // 未选中任何记录时不渲染表单，避免用户对着空输入框操作。
  // 这里的「新建」按钮与底栏的保存不同：它只切换模式，不写文件。
  if (!editorOpen) {
    return (
      <div className="scripts-editor">
        <div className="scripts-placeholder">
          <div className="empty">
            <div className="empty-icon">
              <IconCode className="i-20" />
            </div>
            <h3>选择左侧脚本或新建一条</h3>
            <p>脚本正文只保存在本机文件中，不会同步到服务端。</p>
            <Button variant="soft" type="button" onClick={onCreate}>
              新建脚本
            </Button>
          </div>
        </div>
      </div>
    );
  }

  // 表单布局与交互约定（改样式或改文案前先读这一段）：
  // 1. 第一行是「名称 + 语言」两列：名称必填，语言决定下发时的命令拼装方式；
  // 2. 第二行是说明：可留空，只参与左栏展示与关键字搜索，不进入执行命令；
  // 3. 第三行是正文：占满剩余高度，保留用户输入的换行与缩进；
  // 4. 正文下方提示单条命令行上限，数值直接引用 scriptLibrary 的常量，
  //    不允许在组件内另写一份，避免两处数值漂移；
  // 5. 执行区作为 children 插在表单与底栏之间，保证底栏始终贴在视口底部。
  //
  // 底栏状态优先级（从高到低，互斥只显示一个）：
  // - 表单错误：来自本地校验或写盘失败，压过其它状态；
  // - 有未保存修改：任何字段变更后出现，保存或放弃后消失；
  // - 已保存到本机 / 新脚本尚未保存：静止态，用图标区分两种来源。
  //
  // 按钮规则：
  // - 放弃修改：仅在有脏标记时可用，点击后回到已保存版本或清空新建草稿；
  // - 删除：仅对已保存记录显示，点击只打开确认弹窗，不直接删除；
  // - 保存：canSave 由上层计算（脏、非空、非写入中），写入时显示「保存中…」。
  //
  // 字段 id 固定为 scriptName / scriptLanguage / scriptDescription / scriptContent，
  // label 的 htmlFor 依赖它们，重命名时要成对修改。
  // 表单区：四个字段共用 onUpdate 补丁接口。
  // 名称与语言并排，说明单独一行，正文独占剩余高度，方便长时间编辑。
  return (
    <div className="scripts-editor">
      {/* 表单容器：所有字段值直接来自 draft，组件内部不另存一份 */}
      <div className="scripts-fields">
        {/* 第一行：名称必填，语言决定下发时的命令拼装方式 */}
        <div className="scripts-field-row">
          <div className="field">
            <label htmlFor="scriptName">
              脚本名称<span className="req">必填</span>
            </label>
            <Input
              id="scriptName"
              value={draft.name}
              placeholder="例如：主机信息采集"
              autoComplete="off"
              onChange={(event) => onUpdate({ name: event.target.value })}
            />
          </div>
          <div className="field">
            <label htmlFor="scriptLanguage">语言</label>
            <Select
              value={draft.language}
              onValueChange={(value) => onUpdate({ language: value as ScriptLanguage })}
            >
              <SelectTrigger id="scriptLanguage" aria-label="选择脚本语言">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="powershell">PowerShell</SelectItem>
                <SelectItem value="cmd">CMD</SelectItem>
              </SelectContent>
            </Select>
          </div>
        </div>

        {/* 说明可留空：只用于列表展示与搜索，不进入执行命令 */}
        <div className="field">
          <label htmlFor="scriptDescription">说明</label>
          <Input
            id="scriptDescription"
            value={draft.description}
            placeholder="一句话说明用途，可留空"
            autoComplete="off"
            onChange={(event) => onUpdate({ description: event.target.value })}
          />
        </div>

        {/* 正文：保留原始换行与缩进；spellCheck 关闭，避免脚本标识被标红 */}
        <div className="field">
          <label htmlFor="scriptContent">
            正文<span className="req">必填</span>
          </label>
          <Textarea
            id="scriptContent"
            className="scripts-content"
            spellCheck={false}
            placeholder={"# 在这里编写脚本\nGet-Process | Select-Object -First 5"}
            value={draft.content}
            onChange={(event) => onUpdate({ content: event.target.value })}
          />
          <p className="scripts-note">
            PowerShell 会用 -EncodedCommand 下发；CMD 会按行用 &amp; 连接。 单条命令行上限{" "}
            {MAX_EXECUTION_COMMAND_CHARS} 字符，超限会在下发前拦截。
          </p>
        </div>
      </div>

      {/* 执行区由页面壳注入：编辑器不知道会话与下发细节 */}
      {children}

      {/* 底栏：状态位 + 三个动作。按钮禁用条件全部来自外部状态，组件不自行推断 */}
      <div className="scripts-editor-foot">
        {formError ? (
          <span className="scripts-error" role="alert">
            {formError}
          </span>
        ) : dirty ? (
          <span className="scripts-dirty">有未保存修改</span>
        ) : (
          <span className="scripts-saved">
            <IconCheck className="i-12" />
            {currentRecord ? "已保存到本机" : "新脚本尚未保存"}
          </span>
        )}
        {/* 放弃修改：没有脏标记时禁用，避免无意义的点击 */}
        <Button variant="ghost" type="button" disabled={!dirty} onClick={onDiscard}>
          放弃修改
        </Button>
        {/* 删除只对已保存记录开放；新建中的草稿直接放弃即可 */}
        {currentRecord ? (
          <Button variant="danger-soft" type="button" onClick={() => onDelete(currentRecord)}>
            删除
          </Button>
        ) : null}
        {/* 保存：写入中显示进度文案，避免重复提交 */}
        <Button variant="primary" type="button" disabled={!canSave} onClick={onSave}>
          {saving ? "保存中…" : "保存到本机"}
        </Button>
      </div>
    </div>
  );
}
