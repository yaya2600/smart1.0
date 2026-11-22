"""
lib/phantom_remote.py — 靶机 Phantom 的最小远端控制夹具。

只做三件事：探活、清残留、取 stdout 尾部；外加把失败现场拼成一段可复制文本。
启动命令留在场景里，因为回调地址、睡眠参数都属于场景语义。
"""

from __future__ import annotations

from .agent_checkin import tail_text
from .app_boot import find_new_log_files
from .deploy import DeployError, run_remote

# 靶机上 Phantom 的绝对路径；场景只验证，不负责构建。
PHANTOM_BIN = "/root/smartlink-src/target/release/phantom"
# 靶机侧工作目录与 stdout 落盘位置。
REMOTE_DIR = "/tmp/rc-test"
REMOTE_LOG = f"{REMOTE_DIR}/phantom-stdout.log"
# 远端启动命令回显的 Phantom PID 标记。
PID_MARKER = "RCTEST_PHANTOM_PID:"
# 清理靶机残留 Phantom 的 pkill 模式；[p] 避免匹配 pkill 自己的命令行。
STALE_PATTERN = "target/release/[p]hantom"
# 远端通用命令超时（秒）。
REMOTE_CMD_TIMEOUT_SECS = 15

# 启动命令默认的睡眠参数；场景可覆盖，但默认值保证三处一致。
DEFAULT_SLEEP_DELAY_MS = 1000
DEFAULT_SLEEP_JITTER = 0


def build_phantom_start_command(
    callback_url: str,
    *,
    binary: str = PHANTOM_BIN,
    remote_dir: str = REMOTE_DIR,
    remote_log: str = REMOTE_LOG,
    sleep_delay_ms: int = DEFAULT_SLEEP_DELAY_MS,
    sleep_jitter: int = DEFAULT_SLEEP_JITTER,
) -> str:
    """拼「靶机后台拉起 Phantom 并回显 PID」的一条远端命令。

    为什么 mkdir 必须留在同步段：`( mkdir -p DIR && ... ) > DIR/out.log`
    的重定向由外壳在进入子 shell 之前打开；DIR 不存在时重定向直接失败，
    后台子 shell 立刻退出，回显的 `$!` 就成了死 PID，场景会误报
    「Phantom 提前退出」。改成 `mkdir -p ...;` 先建目录，再让
    `cd ... && { ...; }` 整组挂重定向与 `&`，语义才稳。

    setsid 让 Phantom 自建会话，SSH 断开时不再被 SIGHUP 带走；`{ exec ...; }`
    让后台子 shell 被 Phantom 顶替，所以 `$!` 就是 Phantom 的 PID。
    """
    return (
        f"mkdir -p {remote_dir}; "
        f"cd {remote_dir} && {{ exec setsid env RUST_LOG=info nohup {binary} "
        f"--callback-url {callback_url} "
        f"--sleep-delay-ms {int(sleep_delay_ms)} --sleep-jitter {int(sleep_jitter)} ; }} "
        f"> {remote_log} 2>&1 < /dev/null & echo {PID_MARKER}$!"
    )
# 失败诊断时抓取的 stdout 尾部行数：够看握手 / 报错，又不刷屏。
_TAIL_LINES = 80


def remote_alive(target, pid: int) -> bool:
    """看远端 Phantom 是否还活着。

    if/echo 让命令自身永远返回 0，避免 DeployError 与“进程已死”混淆；
    SSH 抖动时按存活处理，让主超时给出更完整的现场。
    """
    command = (
        f"if kill -0 {pid} 2>/dev/null; then echo RCTEST_ALIVE; "
        "else echo RCTEST_DEAD; fi"
    )
    try:
        output = run_remote(target, command, timeout=REMOTE_CMD_TIMEOUT_SECS)
    except DeployError:
        return True
    return "RCTEST_DEAD" not in output


def kill_stale_phantom(target) -> None:
    """best-effort 清掉靶机残留 Phantom，避免旧会话干扰本轮计数。"""
    try:
        run_remote(
            target,
            f"pkill -9 -f '{STALE_PATTERN}' 2>/dev/null || true",
            timeout=REMOTE_CMD_TIMEOUT_SECS,
        )
    except DeployError as exc:
        print(f"  [warn] 清理靶机残留 Phantom 失败（忽略）: {exc}")


def fetch_stdout_tail(target) -> str:
    """取远端 stdout 尾部；SSH 已断时返回空串，诊断不能再抛错。"""
    try:
        return run_remote(
            target,
            f"tail -n {_TAIL_LINES} {REMOTE_LOG} 2>/dev/null || true",
            timeout=REMOTE_CMD_TIMEOUT_SECS,
        )
    except DeployError:
        return ""


def describe_failure(
    exc: Exception,
    *,
    target,
    remote_pid: int | None,
    app_proc,
    app_logs,
) -> str:
    """把异常、远端存活状态与两侧日志拼成可复制的失败信息。

    app_logs 由场景按自己的日志目录与时间窗筛选后传入，本函数只负责排版。
    """
    app_exit = app_proc.poll() if app_proc is not None else "未启动"
    if remote_pid is None:
        remote_state = "未拉起"
    else:
        remote_state = "存活" if remote_alive(target, remote_pid) else "已退出"
    lines = [
        str(exc),
        f"应用退出码: {app_exit}",
        f"靶机 Phantom: PID {remote_pid}（{remote_state}）",
    ]
    remote_tail = fetch_stdout_tail(target)
    if remote_tail:
        lines += ["--- 靶机 Phantom stdout 尾部 ---", remote_tail]
    if app_logs:
        app_tail = tail_text(app_logs[-1])
        if app_tail:
            lines += [f"--- {app_logs[-1].name} 尾部 ---", app_tail]
    return "\n".join(lines)