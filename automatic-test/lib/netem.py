"""
lib/netem.py — 靶机 tc netem 网络损伤夹具。

场景 33 要在“像真实网络”的链路上验证 Phantom 回连：单向 200 ms 延迟 +
3% 丢包。本模块只负责靶机侧 iproute2 操作与 TCP 建连测速，不碰本机进程、
不读 SQLite，便于单独复核与复用。

关键设计：损伤只挂在 listener 端口上。prio 根 qdisc 把流量分成三个波段，
u32 过滤器把 dport=listener 的包送进 netem 波段，SSH（dport 22）走默认
波段，因此管理通道不会被自己的损伤拖死。
"""

from __future__ import annotations

import re
import socket
import statistics

from .deploy import DeployError, run_remote
from .wait import ScenarioFailed

# 注入参数：单向延迟 200 ms、丢包 3%（与 docs/test-plan.md §8 验收口径同量级）。
IMPAIR_DELAY_MS = 200
IMPAIR_LOSS_PCT = 3
# 实测建连延迟下限（毫秒）：低于此值视为过滤器没打中，不宣称损伤生效。
IMPAIR_MIN_DELTA_MS = 150
# 净链路 / 损伤链路各测几次建连；取中位数抗单次抖动。
BASELINE_ATTEMPTS = 3
IMPAIRED_ATTEMPTS = 3
# 单次建连测速上限（秒）；超时样本丢弃，避免把“连不上”记成 0 ms 污染中位数。
CONNECT_PROBE_TIMEOUT_SECS = 5
# tc / ip 命令超时（秒）；靶机本地执行，不需要很长。
TC_TIMEOUT_SECS = 20
# 远端通用命令超时（秒）。
REMOTE_CMD_TIMEOUT_SECS = 15
# 看门狗兜底删除 qdisc 的秒数：harness 被强杀时 finally 不执行，靠它恢复网络。
WATCHDOG_SECS = 240
# 看门狗进程回显的 PID 标记。
WATCHDOG_MARKER = "RCTEST_WATCHDOG_PID:"
# prio 根 qdisc 句柄、netem 子 qdisc 句柄、netem 所在波段、过滤器优先级。
PRIO_HANDLE = "1:"
NETEM_HANDLE = "30:"
NETEM_BAND = "1:3"
FILTER_PRIO = 3
# u32 掩码：完整匹配 16 位目的端口。
PORT_MASK = "0xffff"


def detect_local_ip(remote_host: str) -> str | None:
    """探测面朝靶机的本机地址。

    UDP connect 只让内核按路由表选源地址，不发包；比枚举网卡更可靠。
    """
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
            probe.settimeout(2.0)
            probe.connect((remote_host, 22))
            return probe.getsockname()[0]
    except OSError:
        return None


def resolve_remote_bin(target, candidates: tuple[str, ...]) -> str | None:
    """在靶机上按候选顺序找可执行文件，返回可直接调用的路径或命令名。

    SSH 非登录 shell 的 PATH 可能不含 /usr/sbin，所以先试绝对路径再退回 PATH。
    """
    script = (
        "for c in " + " ".join(candidates) + "; do "
        'if [ -x "$c" ] || command -v "$c" >/dev/null 2>&1; then echo "$c"; break; fi; '
        "done"
    )
    try:
        output = run_remote(target, script, timeout=REMOTE_CMD_TIMEOUT_SECS)
    except DeployError:
        return None
    stripped = output.strip()
    if not stripped:
        return None
    return stripped.splitlines()[0].strip() or None


def resolve_iface(target, ip_bin: str, peer_host: str) -> str | None:
    """取靶机通往回连地址的出口网卡名，例如 eth0 / ens33。"""
    command = (
        f"{ip_bin} route get {peer_host} 2>/dev/null | "
        "awk '{for(i=1;i<=NF;i++) if($i==\"dev\") print $(i+1)}'"
    )
    try:
        output = run_remote(target, command, timeout=REMOTE_CMD_TIMEOUT_SECS)
    except DeployError:
        return None
    stripped = output.strip()
    if not stripped:
        return None
    name = stripped.splitlines()[0].strip()
    # 只接受网卡名合法字符，避免把报错文本当设备名拼进后续命令。
    return name if re.fullmatch(r"[A-Za-z0-9_.:-]+", name) else None


def show_qdisc(target, tc_bin: str, iface: str, *, stats: bool) -> str:
    """读靶机网卡当前根 qdisc 文本；stats=True 时带计数器。"""
    flag = "-s " if stats else ""
    return run_remote(
        target,
        f"{tc_bin} {flag}qdisc show dev {iface} 2>/dev/null || true",
        timeout=TC_TIMEOUT_SECS,
    )


def median(samples: list[int]) -> int:
    """样本中位数（毫秒）；调用点已保证列表非空，空列表按 0 兜底。"""
    return int(statistics.median(samples)) if samples else 0


def measure_connect_ms(target, host: str, port: int, attempts: int) -> list[int]:
    """在靶机上测 TCP 建连耗时（毫秒）并返回样本。

    /dev/tcp 是 bash 内建，只做三次握手不发数据；失败样本直接丢弃，
    避免把“连不上”记成 0 ms 污染中位数。
    """
    script = (
        f"for i in $(seq 1 {attempts}); do "
        "s=$(date +%s%N); "
        f"if timeout {CONNECT_PROBE_TIMEOUT_SECS} bash -c "
        f"'exec 3<>/dev/tcp/{host}/{port}' 2>/dev/null; "
        "then e=$(date +%s%N); echo $(( (e - s) / 1000000 )); fi; done"
    )
    output = run_remote(target, script, timeout=TC_TIMEOUT_SECS)
    return [int(value) for value in re.findall(r"^\d+$", output, re.MULTILINE)]


def arm_watchdog(target, tc_bin: str, iface: str) -> int | None:
    """在靶机挂一个定时删 qdisc 的看门狗，返回其 PID。

    harness 被强杀时 finally 不执行，看门狗保证最迟 WATCHDOG_SECS 后网络恢复；
    正常收尾会把它 kill 掉，避免误删下一轮新装的 qdisc。
    """
    command = (
        f"( sleep {WATCHDOG_SECS}; {tc_bin} qdisc del dev {iface} root 2>/dev/null ) "
        f">/dev/null 2>&1 < /dev/null & echo {WATCHDOG_MARKER}$!"
    )
    try:
        output = run_remote(target, command, timeout=REMOTE_CMD_TIMEOUT_SECS)
    except DeployError as exc:
        print(f"  [warn] 看门狗未挂上（仅依赖 finally 清理）: {exc}")
        return None
    match = re.search(rf"{WATCHDOG_MARKER}(\d+)", output)
    return int(match.group(1)) if match else None


def kill_watchdog(target, pid: int) -> None:
    """best-effort 结束看门狗；失败只告警，不影响场景判定。"""
    try:
        run_remote(
            target, f"kill {pid} 2>/dev/null || true", timeout=REMOTE_CMD_TIMEOUT_SECS
        )
    except DeployError as exc:
        print(f"  [warn] 结束看门狗 {pid} 失败（忽略）: {exc}")


def apply_impairment(target, tc_bin: str, iface: str, listener_port: int) -> None:
    """只对回连端口注入单向 netem。

    prio 根 qdisc 把包分三条波段，u32 过滤器只把 dport=listener 的包送进 netem
    波段；SSH（dport 22）走默认波段，所以损伤不会反噬管理通道。
    """
    command = (
        "set -e; "
        f"{tc_bin} qdisc add dev {iface} root handle {PRIO_HANDLE} prio; "
        f"{tc_bin} qdisc add dev {iface} parent {NETEM_BAND} handle {NETEM_HANDLE} "
        f"netem delay {IMPAIR_DELAY_MS}ms loss {IMPAIR_LOSS_PCT}%; "
        f"{tc_bin} filter add dev {iface} protocol ip parent {PRIO_HANDLE}0 "
        f"prio {FILTER_PRIO} u32 match ip dport {listener_port} {PORT_MASK} "
        f"flowid {NETEM_BAND}"
    )
    run_remote(target, command, timeout=TC_TIMEOUT_SECS)


def assert_impairment(target, tc_bin: str, iface: str, listener_port: int) -> None:
    """核对 netem 与 u32 过滤器真的落在网卡上，避免“以为注入了”。"""
    qdisc = show_qdisc(target, tc_bin, iface, stats=False)
    filters = run_remote(
        target,
        f"{tc_bin} filter show dev {iface} 2>/dev/null || true",
        timeout=TC_TIMEOUT_SECS,
    )
    if (
        "netem" not in qdisc
        or f"delay {IMPAIR_DELAY_MS}ms" not in qdisc
        or f"loss {IMPAIR_LOSS_PCT}%" not in qdisc
    ):
        raise ScenarioFailed(f"网卡 {iface} 的 netem 未按预期安装: {qdisc.strip()!r}")
    # tc 打印 u32 匹配时用 8 位十六进制（例如 19200 -> 00004b00），
    # 所以十进制与十六进制两种写法都认，避免“明明命中却判失败”。
    port_text = str(listener_port)
    port_hex = f"{listener_port:08x}"
    if port_text not in filters and port_hex not in filters.lower():
        raise ScenarioFailed(
            f"网卡 {iface} 的 u32 过滤器未命中端口 {listener_port}: {filters.strip()!r}"
        )


def remove_impairment(target, tc_bin: str, iface: str) -> None:
    """删除 netem 并复核；失败只告警，不掩盖真正的失败原因。"""
    try:
        output = run_remote(
            target,
            f"{tc_bin} qdisc del dev {iface} root 2>/dev/null || true; "
            f"{tc_bin} qdisc show dev {iface} 2>/dev/null || true",
            timeout=TC_TIMEOUT_SECS,
        )
    except DeployError as exc:
        print(f"  [warn] 删除 {iface} 上的 netem 失败（忽略，看门狗会兜底）: {exc}")
        return
    if "netem" in output:
        print(f"  [warn] {iface} 上仍能看到 netem: {output.strip()}")
    else:
        print(f"  [tc] {iface} 根 qdisc 已恢复: {output.strip()}")