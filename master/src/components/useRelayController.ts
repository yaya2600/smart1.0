// 中继弹窗的状态机与命令调用：列表加载、表单校验、行内操作与全部关闭。
//
// 从弹窗组件里抽出来，弹窗本身只负责布局；这里的每个分支都能单独阅读，
// 也便于后续把 SOCKS5 / rportfwd 两条链路的差异继续细化。
import { useEffect, useState } from "react";
import {
  DEFAULT_SOCKS_BIND,
  parsePort,
  socketErrorText,
  type PortFwdRow,
  type SocksServerRow,
  type SocketRelayGateway,
} from "../lib/socketsApi";
import {
  DEFAULT_BIND_IP,
  hasFieldErrors,
  RPORT_BUSY_PREFIX,
  SOCKS_BUSY_PREFIX,
  validateRportfwd,
  validateSocks,
  type RelayFieldErrors,
  type RportfwdFormValues,
} from "../lib/socketRelayForm";
import { useToast } from "./ui/toast";

/** 页签类型：SOCKS5 本地监听 / agent 侧反向端口转发。 */
export type RelayTab = "socks" | "rport";

/** 「全部关闭」的忙碌键；和两张表的行内键区分开。 */
const CLEAR_BUSY_KEY = "clear";

/** 控制器对外暴露的状态与动作。 */
export interface RelayController {
  /** 当前页签 */
  tab: RelayTab;
  /** 切换页签并清掉上一页的校验残留 */
  switchTab: (next: RelayTab) => void;
  /** SOCKS5 监听地址输入，默认 127.0.0.1 */
  socksBindAddr: string;
  /** 修改 SOCKS5 监听地址输入 */
  setSocksBindAddr: (value: string) => void;
  /** SOCKS5 端口输入 */
  socksPort: string;
  /** 修改 SOCKS5 端口输入 */
  setSocksPort: (value: string) => void;
  /** rportfwd 四个网络参数 */
  rport: RportfwdFormValues;
  /** 修改 rportfwd 单个字段 */
  changeRport: (field: keyof RportfwdFormValues, value: string) => void;
  /** 字段级错误 */
  errors: RelayFieldErrors;
  /** 命令整体错误 */
  formError: string | null;
  /** SOCKS5 监听器列表 */
  socksRows: SocksServerRow[];
  /** 反向端口转发列表 */
  rportRows: PortFwdRow[];
  /** 列表是否加载中 */
  loading: boolean;
  /** 列表加载错误 */
  listError: string | null;
  /** 表单提交是否进行中 */
  busy: boolean;
  /** 行内操作忙碌键；null 表示空闲 */
  busyKey: string | null;
  /** 「全部关闭」是否正在执行 */
  clearing: boolean;
  /** 「全部关闭」是否禁用 */
  clearDisabled: boolean;
  /** 提交当前页签表单 */
  handleSubmit: () => Promise<void>;
  /** 关闭单个 SOCKS5 监听器 */
  handleKillSocks: (row: SocksServerRow) => Promise<void>;
  /** 移除单条反向端口转发 */
  handleRemoveRport: (row: PortFwdRow) => Promise<void>;
  /** 关闭当前页签的全部条目 */
  handleClear: () => Promise<void>;
  /** 重新读取两张列表 */
  refresh: () => void;
}

/** 中继弹窗控制器。网关由调用方注入，默认值在弹窗组件里解析。 */
export function useRelayController(
  agentId: string,
  gateway: SocketRelayGateway,
): RelayController {
  // Toast 通道：成功绿、失败红
  const show = useToast();

  // 当前页签
  const [tab, setTab] = useState<RelayTab>("socks");
  // SOCKS5 监听地址输入：默认只绑回环，用户可显式改成 0.0.0.0。
  const [socksBindAddr, setSocksBindAddr] = useState(DEFAULT_SOCKS_BIND);
  // SOCKS5 端口输入
  const [socksPort, setSocksPort] = useState("");
  // rportfwd 四个网络参数，绑定地址给一个可用的默认值
  const [rport, setRport] = useState<RportfwdFormValues>({
    bindIp: DEFAULT_BIND_IP,
    bindPort: "",
    forwardIp: "",
    forwardPort: "",
  });

  // 字段级错误
  const [errors, setErrors] = useState<RelayFieldErrors>({});
  // 后端返回的整体错误（校验通过但命令失败）
  const [formError, setFormError] = useState<string | null>(null);

  // 两张表的展示数据
  const [socksRows, setSocksRows] = useState<SocksServerRow[]>([]);
  const [rportRows, setRportRows] = useState<PortFwdRow[]>([]);
  // 列表加载态与加载错误
  const [loading, setLoading] = useState(true);
  const [listError, setListError] = useState<string | null>(null);

  // 表单提交是否进行中
  const [busy, setBusy] = useState(false);
  // 行内操作 / 全部关闭是否进行中；null 表示空闲
  const [busyKey, setBusyKey] = useState<string | null>(null);
  // 重试计数：递增一次就重新拉两张表
  const [reloadToken, setReloadToken] = useState(0);

  // 挂载与刷新时并卡拉两张列表；卸载后忽略迟到的响应。
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setListError(null);

    void Promise.all([gateway.socksList(agentId), gateway.rportfwdList(agentId)])
      .then(([socks, rport]) => {
        if (cancelled) return;
        setSocksRows(socks);
        setRportRows(rport);
      })
      .catch((reason: unknown) => {
        if (!cancelled) setListError(socketErrorText(reason));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [agentId, gateway, reloadToken]);

  // 操作成功后重新拉列表：服务端账本是唯一真相。
  const refresh = () => setReloadToken((value) => value + 1);

  // 切换页签时清掉上一页的校验残留，避免错误文案串页。
  const switchTab = (next: RelayTab) => {
    setTab(next);
    setErrors({});
    setFormError(null);
  };

  // rportfwd 单字段变化：保持其余三个字段不变。
  const changeRport = (field: keyof RportfwdFormValues, value: string) =>
    setRport((prev) => ({ ...prev, [field]: value }));

  // SOCKS5 提交：地址与端口一次校验，通过后直接调命令。
  async function submitSocks() {
    const check = validateSocks({ bindAddr: socksBindAddr, port: socksPort });
    if (hasFieldErrors(check)) {
      setErrors(check);
      return;
    }
    const parsed = parsePort(socksPort);
    if (!parsed.ok) return; // 校验已通过，理论不可达
    const bind = socksBindAddr.trim();
    setErrors({});
    setBusy(true);
    try {
      await gateway.socksAdd(agentId, String(parsed.value), bind);
      show(`SOCKS5 监听已启动：${bind}:${parsed.value}`, "success");
      setSocksPort("");
      refresh();
    } catch (reason: unknown) {
      const text = socketErrorText(reason);
      setFormError(text);
      show(text, "error");
    } finally {
      setBusy(false);
    }
  }

  // rportfwd 提交：四字段一次校验，通过后下发 agent 任务。
  async function submitRport() {
    const check = validateRportfwd(rport);
    if (hasFieldErrors(check)) {
      setErrors(check);
      return;
    }
    const bindPort = parsePort(rport.bindPort);
    const forwardPort = parsePort(rport.forwardPort);
    if (!bindPort.ok || !forwardPort.ok) return; // 校验已通过，理论不可达
    setErrors({});
    setBusy(true);
    try {
      const bindIp = rport.bindIp.trim();
      const forwardIp = rport.forwardIp.trim();
      await gateway.rportfwdAdd(
        agentId,
        bindIp,
        String(bindPort.value),
        forwardIp,
        String(forwardPort.value),
      );
      show(
        `已下发反向端口转发：${bindIp}:${bindPort.value} → ${forwardIp}:${forwardPort.value}`,
        "success",
      );
      setRport({ bindIp: DEFAULT_BIND_IP, bindPort: "", forwardIp: "", forwardPort: "" });
      refresh();
    } catch (reason: unknown) {
      const text = socketErrorText(reason);
      setFormError(text);
      show(text, "error");
    } finally {
      setBusy(false);
    }
  }

  // 提交当前页签的表单。
  async function handleSubmit() {
    if (busy) return;
    setFormError(null);
    if (tab === "socks") await submitSocks();
    else await submitRport();
  }

  // 关闭单个 SOCKS5 监听器。
  async function handleKillSocks(row: SocksServerRow) {
    if (busyKey !== null) return;
    const key = `${SOCKS_BUSY_PREFIX}${row.port}`;
    setBusyKey(key);
    try {
      await gateway.socksKill(agentId, String(row.port));
      show(`已关闭 SOCKS5 监听：${row.localAddr}`, "success");
      refresh();
    } catch (reason: unknown) {
      show(socketErrorText(reason), "error");
    } finally {
      setBusyKey(null);
    }
  }

  // 移除单条反向端口转发。
  async function handleRemoveRport(row: PortFwdRow) {
    if (busyKey !== null) return;
    const key = `${RPORT_BUSY_PREFIX}${row.socketId}`;
    setBusyKey(key);
    try {
      await gateway.rportfwdRemove(agentId, row.socketId);
      show(`已移除反向端口转发：${row.display}`, "success");
      refresh();
    } catch (reason: unknown) {
      show(socketErrorText(reason), "error");
    } finally {
      setBusyKey(null);
    }
  }

  // 全部关闭：带一次原生确认，避免误点清空。
  async function handleClear() {
    if (busyKey !== null) return;
    const isSocks = tab === "socks";
    const count = isSocks ? socksRows.length : rportRows.length;
    if (count === 0) return;
    const what = isSocks ? `${count} 个 SOCKS5 监听器` : `${count} 条反向端口转发`;
    if (!window.confirm(`确定关闭该会话的全部${what}？`)) return;

    setBusyKey(CLEAR_BUSY_KEY);
    try {
      if (isSocks) {
        await gateway.socksClear(agentId);
        show("SOCKS5 监听器已全部关闭", "success");
      } else {
        await gateway.rportfwdClear(agentId);
        show("反向端口转发已全部清除", "success");
      }
      refresh();
    } catch (reason: unknown) {
      show(socketErrorText(reason), "error");
    } finally {
      setBusyKey(null);
    }
  }

  // 当前页签对应的条数，用于「全部关闭」按钮禁用判断。
  const currentCount = tab === "socks" ? socksRows.length : rportRows.length;
  const clearDisabled = loading || busyKey !== null || currentCount === 0;

  return {
    tab,
    switchTab,
    socksBindAddr,
    setSocksBindAddr,
    socksPort,
    setSocksPort,
    rport,
    changeRport,
    errors,
    formError,
    socksRows,
    rportRows,
    loading,
    listError,
    busy,
    busyKey,
    clearing: busyKey === CLEAR_BUSY_KEY,
    clearDisabled,
    handleSubmit,
    handleKillSocks,
    handleRemoveRport,
    handleClear,
    refresh,
  };
}