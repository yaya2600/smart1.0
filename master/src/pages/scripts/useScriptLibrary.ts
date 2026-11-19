// 脚本库页面状态：加载、选中、编辑草稿、保存与删除。
//
// 分层：
// - 纯逻辑（草稿构造、过滤、保存结果拼装）在 scriptDraft.ts，便于单测；
// - 本文件只做 React 状态迁移与事件编排；
// - 持久化走 localScriptStore（本机文件快照），组件不直接碰文件接口。

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  SCRIPT_CHANGED_EVENT,
  loadScripts,
  type ScriptDraft,
  type ScriptRecord,
} from "../../lib/scriptLibrary";
import { loadScriptLibrary, saveScriptLibrary } from "./localScriptStore";
import {
  buildSaveOutcome,
  describeError,
  draftFromRecord,
  emptyDraft,
  filterScripts,
  removeRecordById,
} from "./scriptDraft";

// —— 对外接口 ——

/** 脚本库 hook 的返回值。 */
export interface ScriptLibraryController {
  /** 全部脚本（按保存顺序） */
  scripts: ScriptRecord[];
  /** 按搜索词过滤后的脚本 */
  visible: ScriptRecord[];
  /** 当前编辑的记录 id；新建模式为 null */
  selectedId: string | null;
  /** 当前记录对应的已保存版本 */
  currentRecord: ScriptRecord | null;
  /** 是否处于新建模式 */
  creating: boolean;
  /** 编辑器是否需要显示（选中已有记录或新建） */
  editorOpen: boolean;
  /** 编辑器草稿 */
  draft: ScriptDraft;
  /** 是否存在未保存修改 */
  dirty: boolean;
  /** 表单级校验错误 */
  formError: string | null;
  /** 搜索关键字 */
  query: string;
  /** 首次加载是否进行中 */
  loading: boolean;
  /** 加载失败原因；已回落到 localStorage 镜像 */
  loadError: string | null;
  /** 保存请求是否在飞 */
  saving: boolean;
  /** 待删除脚本；null 表示确认弹窗关闭 */
  deleteTarget: ScriptRecord | null;
  /** 保存按钮可用条件 */
  canSave: boolean;
  /** 修改搜索词 */
  setQuery: (value: string) => void;
  /** 修改草稿任一字段 */
  updateDraft: (patch: Partial<ScriptDraft>) => void;
  /** 载入一条已有记录 */
  selectRecord: (record: ScriptRecord) => void;
  /** 进入新建模式 */
  startCreate: () => void;
  /** 放弃修改，回到已保存版本或空草稿 */
  discard: () => void;
  /** 保存当前草稿 */
  save: () => Promise<void>;
  /** 打开删除确认弹窗 */
  requestDelete: (record: ScriptRecord) => void;
  /** 关闭删除确认弹窗 */
  cancelDelete: () => void;
  /** 确认删除待删记录 */
  confirmDelete: () => Promise<void>;
  /** 重新从本机文件加载 */
  reload: () => Promise<void>;
}

// —— hook 主体 ——

/**
 * 脚本库状态 hook。
 *
 * 状态分三类：
 * 1. 列表与来源：scripts / loading / loadError；
 * 2. 编辑器：selectedId / creating / draft / dirty / formError；
 * 3. 异步写：saving 与 deleteTarget。
 *
 * @returns 状态与操作方法，供页面壳与子组件消费
 */
export function useScriptLibrary(): ScriptLibraryController {
  // 首屏先用 localStorage 镜像，避免文件读取期间闪空态
  const [scripts, setScripts] = useState<ScriptRecord[]>(() => loadScripts());
  // 当前编辑的记录 id；新建模式显式置 null
  const [selectedId, setSelectedId] = useState<string | null>(null);
  // 新建模式与「选中已有记录」互斥，用独立标记避免 id 为空的歧义
  const [creating, setCreating] = useState(false);
  // 编辑器草稿；所有输入先落到这里，保存时才写文件
  const [draft, setDraft] = useState<ScriptDraft>(emptyDraft);
  // 是否有未保存修改：任何字段变更置 true，保存/放弃后置 false
  const [dirty, setDirty] = useState(false);
  // 表单级错误：校验失败与写盘失败共用同一个展示位
  const [formError, setFormError] = useState<string | null>(null);
  // 搜索词：只影响左栏过滤，不写文件
  const [query, setQuery] = useState("");
  // 首次文件读取是否进行中；镜像已渲染，加载态只用于避免误判「空库」
  const [loading, setLoading] = useState(true);
  // 文件读取失败原因；此时列表退回 localStorage 镜像
  const [loadError, setLoadError] = useState<string | null>(null);
  // 保存/删除请求是否在飞；同时用于禁用按钮与提示去重
  const [saving, setSaving] = useState(false);
  // 删除确认弹窗的目标；null 表示弹窗关闭
  const [deleteTarget, setDeleteTarget] = useState<ScriptRecord | null>(null);
  // 首次自动选中只执行一次，之后不覆盖用户选择
  const initializedRef = useRef(false);

  /** 把一条已有记录载入编辑器，并清除脏标记与上一次错误。 */
  const selectRecord = useCallback((record: ScriptRecord) => {
    setSelectedId(record.id);
    setCreating(false);
    setDraft(draftFromRecord(record));
    setDirty(false);
    setFormError(null);
  }, []);

  /**
   * 从本机文件重新加载。
   *
   * 失败时回落到 localStorage 镜像并保留错误提示：
   * 页面上仍可编辑与查看上次成功的数据，只是写回可能继续失败。
   */
  const reload = useCallback(async () => {
    setLoading(true);
    try {
      const records = await loadScriptLibrary();
      setScripts(records);
      setLoadError(null);
    } catch (error) {
      setScripts(loadScripts());
      setLoadError(describeError(error));
    } finally {
      setLoading(false);
    }
  }, []);

  // 挂载时读本机文件；镜像已经先行渲染，不会白屏
  useEffect(() => {
    void reload();
  }, [reload]);

  // 同窗口事件 + 多窗口 storage 事件都同步镜像，保证列表与徽章一致
  useEffect(() => {
    const sync = () => setScripts(loadScripts());
    window.addEventListener(SCRIPT_CHANGED_EVENT, sync);
    window.addEventListener("storage", sync);
    return () => {
      window.removeEventListener(SCRIPT_CHANGED_EVENT, sync);
      window.removeEventListener("storage", sync);
    };
  }, []);

  // 首次加载完成后自动选中第一条，减少一次点击；
  // 用 ref 守卫，后续刷新列表不再抢走用户当前选择
  useEffect(() => {
    if (initializedRef.current || loading) return;
    initializedRef.current = true;
    const first = scripts[0];
    if (first) selectRecord(first);
  }, [loading, scripts, selectRecord]);

  /** 当前记录的已保存版本；新建模式为 null。 */
  const currentRecord = useMemo(
    () => scripts.find((record) => record.id === selectedId) ?? null,
    [scripts, selectedId],
  );

  // 左栏可见列表：按名称/说明过滤，纯函数在 scriptDraft.ts
  const visible = useMemo(() => filterScripts(scripts, query), [query, scripts]);

  // 保存条件：有改动、名称与正文非空、没有正在写入的请求。
  // 名称只做 trim 判空，真正的 trim 在保存时统一处理
  const canSave = dirty && !saving && draft.name.trim() !== "" && draft.content.trim() !== "";
  // 选中已有记录或处于新建模式时都要显示编辑器
  const editorOpen = creating || selectedId !== null;

  /** 修改草稿任一字段：统一置脏并清除上一次校验错误。 */
  const updateDraft = useCallback((patch: Partial<ScriptDraft>) => {
    setDraft((previous) => ({ ...previous, ...patch }));
    setDirty(true);
    setFormError(null);
  }, []);

  /** 新建：清空编辑器并进入新建模式，列表不再显示选中态。 */
  const startCreate = useCallback(() => {
    setCreating(true);
    setSelectedId(null);
    setDraft(emptyDraft());
    setDirty(false);
    setFormError(null);
  }, []);

  /** 放弃修改：已有记录回到保存版本，新建则清空。 */
  const discard = useCallback(() => {
    if (currentRecord) {
      selectRecord(currentRecord);
      return;
    }
    setDraft(emptyDraft());
    setDirty(false);
    setFormError(null);
  }, [currentRecord, selectRecord]);

  /**
   * 保存当前草稿。
   *
   * 顺序固定：先本地校验 → 拼装新列表 → 写文件 → 写成功后更新界面。
   * 写盘失败时保留草稿与脏标记，用户可以直接重试或复制正文。
   */
  const save = useCallback(async () => {
    const name = draft.name.trim();
    if (!name) {
      setFormError("请填写脚本名称");
      return;
    }
    if (!draft.content.trim()) {
      setFormError("脚本正文不能为空");
      return;
    }
    const now = new Date();
    // 名称先 trim 再交给纯函数，避免出现首尾带空格的快照
    const { next, savedId } = buildSaveOutcome({
      scripts,
      currentRecord,
      draft: { ...draft, name },
      now,
    });
    setSaving(true);
    try {
      await saveScriptLibrary(next, now);
      setScripts(next);
      setSelectedId(savedId);
      setCreating(false);
      setDirty(false);
      setFormError(null);
    } catch (error) {
      // 写入失败保留草稿，让用户可以直接重试或复制正文
      setFormError(describeError(error));
    } finally {
      setSaving(false);
    }
  }, [currentRecord, draft, scripts]);

  /** 打开删除确认弹窗；真正的删除要用户再点一次确认。 */
  const requestDelete = useCallback((record: ScriptRecord) => setDeleteTarget(record), []);
  /** 关闭删除确认弹窗，不修改任何数据。 */
  const cancelDelete = useCallback(() => setDeleteTarget(null), []);

  /**
   * 删除确认：先写文件，成功后再更新界面。
   *
   * 写入失败时保留弹窗并把错误写进表单错误位，
   * 避免出现「列表已消失、文件还在」的假成功。
   */
  const confirmDelete = useCallback(async () => {
    if (!deleteTarget) return;
    const next = removeRecordById(scripts, deleteTarget.id);
    setSaving(true);
    try {
      await saveScriptLibrary(next);
      setScripts(next);
      // 删掉的正好是当前编辑记录：清空编辑器，避免编辑已不存在的 id
      if (selectedId === deleteTarget.id) {
        setSelectedId(null);
        setCreating(false);
        setDraft(emptyDraft());
        setDirty(false);
        setFormError(null);
      }
      setDeleteTarget(null);
    } catch (error) {
      setFormError(describeError(error));
    } finally {
      setSaving(false);
    }
  }, [deleteTarget, scripts, selectedId]);

  // 对外字段按「状态 → 派生值 → 动作」排列，便于对照上面的接口注释
  return {
    scripts,
    visible,
    selectedId,
    currentRecord,
    creating,
    editorOpen,
    draft,
    dirty,
    formError,
    query,
    loading,
    loadError,
    saving,
    deleteTarget,
    canSave,
    setQuery,
    updateDraft,
    selectRecord,
    startCreate,
    discard,
    save,
    requestDelete,
    cancelDelete,
    confirmDelete,
    reload,
  };
}
