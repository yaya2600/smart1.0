// 脚本仓库页：本机脚本管理 + 下发到真实 Windows agent 执行。
//
// 数据边界（重要）：
// - 脚本正文保存在本机文件快照，localStorage 只做镜像；界面必须标注「不同步到服务端」；
// - 脚本库读写走 local_fs_*，会话列表走 agent_list，下发走 agent_exec（wait=true 一次取回输出）；
// - 页面只做组合：状态在 hooks，列表/编辑器/执行区/删除弹窗各自成文件。
//
// 依赖方向：
//   Scripts（本文件）
//     ├─ useScriptLibrary：脚本库读写、草稿、保存/删除
//     ├─ useAgentSessions：agent_list 轮询，产出可下发目标
//     └─ useScriptRun：目标选择、agent_exec 下发、输出与错误
//   展示组件只接收 props，不直接调用 hooks 或命令。
//
// 这样拆的原因：
// 1. 三个数据源互不依赖，任何一条出错只影响自己的区域；
// 2. 页面壳保持在 300 非空行以内，方便一次读完组合关系；
// 3. 保存成功的 toast 需要跨 hook 观察 saving 的下降沿，集中放在本文件。
//
// 失败路径约定：
// - 脚本读取失败：列表回落到 localStorage 镜像，顶部显示黄色「脚本读取失败」徽章；
// - 会话读取失败：下拉框保留上一次结果，顶部显示黄色「会话同步失败」徽章；
// - 保存/删除失败：错误写进编辑器底栏，草稿不丢，用户可直接重试；
// - 下发失败：错误浮层出现在输出区中央，同时追加一条 error 输出行留档。
// 三类失败互不覆盖：任一数据源故障都不会让另外两个区域变成空白。
//
// 已知边界：脚本库写入失败时，错误显示在编辑器底栏，不会弹 toast；
// 这是刻意的——写盘错误通常需要用户保留草稿重试，模态提示反而挡住正文。

import { useEffect, useRef } from "react";
import { Input } from "../components/ui/input";
import { Button } from "../components/ui/button";
import { IconCode, IconSearch } from "../components/icons";
import { useToast } from "../components/ui/toast";
import { isWindowsSession } from "../lib/scriptLibrary";
import { DeleteScriptDialog } from "./scripts/DeleteScriptDialog";
import { ScriptEditor } from "./scripts/ScriptEditor";
import { ScriptList } from "./scripts/ScriptList";
import { ScriptRunPanel } from "./scripts/ScriptRunPanel";
import { useAgentSessions } from "./scripts/useAgentSessions";
import { useScriptLibrary } from "./scripts/useScriptLibrary";
import { useScriptRun } from "./scripts/useScriptRun";

/** 保存/删除成功提示要等写入落盘后再发，这里记录正在执行的动作类型。 */
type PendingAction = "save" | "delete";

/** 脚本仓库页。 */
export function Scripts() {
  // 全局提示：只在保存/删除成功、复制结果时使用
  const toast = useToast();
  // 脚本库：列表、草稿、保存与删除
  const library = useScriptLibrary();
  // 会话列表：脚本页只关心「谁能收脚本」，错误单独展示，不阻塞脚本库
  const { sessions, error: sessionsError } = useAgentSessions();
  // 下发状态：目标选择、执行输出、错误视图；草稿只读传入用于判定可执行
  const run = useScriptRun(sessions, library.draft);

  // 提示去重的实现说明（改这段前先读）：
  // saving 是 useScriptLibrary 里唯一的「写入在飞」标记，保存与删除共用。
  // 这里保存上一次的 saving 值，只在 true → false 的下降沿发 toast；
  // 如果直接依赖 saving === false，组件每次重渲染都会重复提示。
  // pendingRef 用来区分这次下降沿是保存还是删除，读完即清空，避免复用旧动作。
  //
  // 正在等待落盘的动作；写入成功后据此决定提示文案
  const pendingRef = useRef<PendingAction | null>(null);
  // 上一次的 saving 值，用于捕捉 true → false 的落盘完成时刻
  const wasSavingRef = useRef(false);

  // 写入结束：只在成功（formError 为空）时提示，失败留给编辑器内的错误位。
  // 必须比较前后两次 saving：saving 变 false 也可能来自删除，
  // 具体文案由 pendingRef 记录的动作决定。
  useEffect(() => {
    const wasSaving = wasSavingRef.current;
    wasSavingRef.current = library.saving;
    if (!wasSaving || library.saving) return;
    const action = pendingRef.current;
    pendingRef.current = null;
    if (!action || library.formError) return;
    toast(action === "save" ? "脚本已保存到本机" : "脚本已从本机删除", "success");
  }, [library.formError, library.saving, toast]);

  /**
   * 保存当前草稿。
   *
   * 先登记动作再调用 save：save 内部是异步的，
   * 只有登记过动作，saving 的下降沿才知道该提示「保存」还是「删除」。
   */
  const handleSave = () => {
    pendingRef.current = "save";
    void library.save();
  };

  /** 确认删除待删记录；动作登记与保存共用同一套下降沿提示。 */
  const handleDelete = () => {
    pendingRef.current = "delete";
    void library.confirmDelete();
  };

  /** 执行当前编辑器内容（含未保存修改），结果由 useScriptRun 写入输出区。 */
  const handleRun = () => {
    void run.run(library.draft);
  };

  /**
   * 复制输出并提示结果。
   *
   * 剪贴板 API 可能被浏览器策略拒绝，copyOutput 返回 false 时
   * 必须给红色错误提示，不能静默失败。
   */
  const handleCopy = async () => {
    const ok = await run.copyOutput();
    toast(ok ? "输出已复制" : "复制失败：浏览器拒绝访问剪贴板", ok ? "success" : "error");
  };

  // 页脚统计的口径：
  // - 可下发：agent 家族为 Windows（Demon / Archon / Specter），命令经 cmd.exe 执行；
  // - 不可下发：Phantom（Linux）等，数量只用于提示，不阻止用户查看脚本；
  // - 统计与执行按钮的可用性无关，后者由 useScriptRun 按当前选中目标计算。
  //
  // 可下发 / 不可下发的会话数量，只按 agent 家族判定。
  // 数量只用于页脚图例，不参与执行按钮的可用性（那个由 useScriptRun 判定）。
  const runnableCount = sessions.filter(isWindowsSession).length;
  const blockedCount = sessions.length - runnableCount;

  // 页面结构：
  // - panel-head：标题、本机存储警示、数据源错误徽章、搜索与新建；
  // - scripts-body：左栏列表 + 右栏编辑器（编辑器内部再挂执行区）；
  // - panel-foot：脚本数量与可下发/不可下发图例；
  // - DeleteScriptDialog：受控弹窗，放在最后避免被列表滚动容器裁切。
  return (
    <section className="panel scripts-panel" aria-label="脚本仓库">
      {/* 顶部：标题 + 三个状态徽章 + 搜索/新建 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconCode className="i-16" />
            脚本仓库
          </span>
          {/* 常驻警示：脚本正文只在本机，用户不能误以为会跟随账号同步 */}
          <span className="term-badge is-warn">仅保存在本机，不同步到服务端</span>
          {/* 会话同步失败：只影响目标下拉框，脚本库仍可正常编辑 */}
          {sessionsError ? (
            <span className="term-badge is-warn" title={sessionsError}>
              会话同步失败
            </span>
          ) : null}
          {/* 脚本读取失败：此时列表来自 localStorage 镜像，写回可能继续失败 */}
          {library.loadError ? (
            <span className="term-badge is-warn" title={library.loadError}>
              脚本读取失败
            </span>
          ) : null}
        </div>
        <div className="panel-actions">
          <div className="search-box is-compact">
            <IconSearch className="i-14" />
            <Input
              type="search"
              placeholder="搜索脚本名称或说明"
              aria-label="搜索脚本"
              autoComplete="off"
              value={library.query}
              onChange={(event) => library.setQuery(event.target.value)}
            />
          </div>
          <Button variant="primary" type="button" onClick={library.startCreate}>
            新建脚本
          </Button>
        </div>
      </div>

      <div className="scripts-body">
        {/* 左栏：本机脚本列表。数据与选中态都由 hook 提供，列表自身无状态 */}
        <ScriptList
          scripts={library.scripts}
          visible={library.visible}
          selectedId={library.selectedId}
          creating={library.creating}
          onSelect={library.selectRecord}
        />

        {/* 右栏：编辑器 + 执行区。执行区作为 children 注入，保证底栏贴底 */}
        <ScriptEditor
          editorOpen={library.editorOpen}
          currentRecord={library.currentRecord}
          draft={library.draft}
          dirty={library.dirty}
          formError={library.formError}
          canSave={library.canSave}
          saving={library.saving}
          onUpdate={library.updateDraft}
          onCreate={library.startCreate}
          onDiscard={library.discard}
          onDelete={library.requestDelete}
          onSave={handleSave}
        >
          <ScriptRunPanel
            sessions={sessions}
            agentId={run.agentId}
            target={run.selectedTarget}
            windowsTarget={run.windowsTarget}
            running={run.running}
            canRun={run.canRun}
            outputs={run.outputs}
            errorView={run.errorView}
            onSelectAgent={run.selectAgent}
            onRun={handleRun}
            onCopy={() => void handleCopy()}
            onClear={run.clearOutput}
            onDismissError={run.dismissError}
          />
        </ScriptEditor>
      </div>

      {/* 页脚：总数与过滤后数量分开，避免用户以为脚本丢了 */}
      <footer className="panel-foot">
        <span>
          共 {library.scripts.length} 个脚本 · 显示 {library.visible.length} 个 · 内容保存在本机文件
        </span>
        <span className="foot-meta">
          <span className="legend-item is-active">
            <i className="legend-dot" aria-hidden="true" />
            可下发 {runnableCount}
          </span>
          <span className="legend-item is-sleep">
            <i className="legend-dot is-sleep" aria-hidden="true" />
            不可下发 {blockedCount}
          </span>
          <span className="foot-sep" aria-hidden="true" />
          <span>不同步到服务端</span>
        </span>
      </footer>

      {/* 删除确认：受控组件，target 为 null 时直接返回 null */}
      <DeleteScriptDialog
        target={library.deleteTarget}
        saving={library.saving}
        onCancel={library.cancelDelete}
        onConfirm={handleDelete}
      />
    </section>
  );
}
