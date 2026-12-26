"""lib/screen_view_control.py — 通过 WebView2 CDP 打开 / 关闭 / 探测屏幕视图。

场景 38 用 ``screen_webview_cdp.mjs`` 做完整渲染断言；长跑场景只需要轻量的
「打开桌面管理 -> 关闭标签 -> 再次打开」循环，因此这里复用 ``invoke_cdp.py``
的纯标准库 WebSocket 客户端，不引入 Node 依赖。

命令示例（通常由场景 40 以子进程调用）：
    python automatic-test/lib/screen_view_control.py \
        --action open --agent-id 1A2B3C4D --cdp-port 9333 --timeout 25
输出一行 JSON：``{"ok": true, "action": "...", "detail": ..., "state": {...}}``。
退出码：0 = 成功；3 = 动作未成功；2 = 参数 / 连接错误。
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

# 允许以脚本方式运行（cwd 不在仓库根）以及以包模块导入两种方式复用 CDP 客户端。
try:  # pragma: no cover - 取决于导入方式
    from .invoke_cdp import _CdpSession, _find_page_ws_url
except ImportError:  # pragma: no cover
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
    from lib.invoke_cdp import _CdpSession, _find_page_ws_url

#: 打开视图时等待 Agent 行 / 菜单 / 画布状态各阶段的默认轮询间隔（秒）。
_ROW_POLL_SECS = 0.5
_MENU_POLL_SECS = 0.15
_STATE_POLL_SECS = 0.3
#: 关闭视图后等待面板卸载的上限（秒）。
_CLOSE_SETTLE_TIMEOUT_SECS = 6.0
#: 菜单项文案（master/src/lib/rowMenuItems.ts）。
DESKTOP_MENU_LABEL = "桌面管理"
#: 允许的动作。
VALID_ACTIONS = ("open", "close", "status", "toggle")


def build_find_row_expression(agent_id: str) -> str:
    """返回查找 Agent 行的 JS：优先匹配 agent_id，找不到时退回第一行。"""
    target = json.dumps(str(agent_id).upper(), ensure_ascii=False)
    return (
        "(() => {"
        "const rows = [...document.querySelectorAll('tr.session-row')];"
        f"const match = rows.find(r => (r.textContent || '').toUpperCase().includes({target})) || rows[0];"
        "return { count: rows.length, found: !!match,"
        " text: match ? match.textContent.replace(/\\s+/g, ' ').slice(0, 120) : '' };"
        "})()"
    )


def build_context_menu_expression(agent_id: str) -> str:
    """返回在目标 Agent 行上派发右键 contextmenu 的 JS。"""
    target = json.dumps(str(agent_id).upper(), ensure_ascii=False)
    return (
        "(() => {"
        "const rows = [...document.querySelectorAll('tr.session-row')];"
        f"const row = rows.find(r => (r.textContent || '').toUpperCase().includes({target})) || rows[0];"
        "if (!row) return { ok: false, reason: 'no row' };"
        "const rect = row.getBoundingClientRect();"
        "row.dispatchEvent(new MouseEvent('contextmenu', {"
        " bubbles: true, cancelable: true, button: 2,"
        " clientX: rect.left + 60, clientY: rect.top + 20 }));"
        "return { ok: true };"
        "})()"
    )


def build_menu_items_expression() -> str:
    """返回读取行右键菜单项文案列表的 JS。"""
    return (
        "(() => [...document.querySelectorAll('.row-menu [role=menuitem]')]"
        ".map(b => b.textContent.trim()))()"
    )


def build_click_menu_expression(label: str = DESKTOP_MENU_LABEL) -> str:
    """返回点击指定菜单项（「桌面管理」）的 JS。"""
    wanted = json.dumps(label, ensure_ascii=False)
    return (
        "(() => {"
        "const b = [...document.querySelectorAll('.row-menu [role=menuitem]')]"
        f".find(x => x.textContent.includes({wanted}));"
        "if (!b) return { ok: false };"
        "b.click(); return { ok: true };"
        "})()"
    )


def build_close_expression() -> str:
    """返回点击当前选中工作台标签关闭按钮的 JS（与场景 38 一致）。"""
    return (
        "(() => {"
        "const btn = document.querySelector('.workbench-tab.is-selected .workbench-tab-close')"
        " || document.querySelector('.workbench-tab-close');"
        "if (!btn) return { ok: false };"
        "btn.click(); return { ok: true };"
        "})()"
    )


def build_state_expression() -> str:
    """返回读取屏幕面板 / canvas / 状态栏文案的 JS。"""
    return (
        "(() => {"
        "const canvas = document.querySelector('.screen-canvas');"
        "const status = document.querySelector('.workbench-status');"
        "const panel = document.querySelector('.screen-panel');"
        "const err = document.querySelector('.term-error-pop');"
        "return {"
        " hasPanel: !!panel, hasCanvas: !!canvas,"
        " canvas: canvas ? { w: canvas.width, h: canvas.height } : null,"
        " statusText: status ? status.innerText.replace(/\\s+/g, ' ').trim() : '',"
        " errorText: err ? err.innerText.replace(/\\s+/g, ' ').trim() : ''"
        "};"
        "})()"
    )


def parse_control_output(text: str) -> dict[str, Any] | None:
    """解析子进程输出里的最后一行 JSON；没有合法对象返回 None。"""
    for line in reversed((text or "").splitlines()):
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            payload = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(payload, dict):
            return payload
    return None


def _wait_until(session: Any, probe, timeout: float, interval: float) -> tuple[Any, bool]:
    """轮询 ``probe()`` 直到返回真值或超时，返回最后一次结果。"""
    deadline = time.monotonic() + max(0.0, timeout)
    last = None
    while True:
        last = probe(session)
        if last:
            return last, True
        if time.monotonic() >= deadline:
            return last, False
        time.sleep(interval)


def _open_view(session: Any, agent_id: str, timeout: float) -> dict[str, Any]:
    """右键 Agent 行 -> 桌面管理，等到 canvas 与 fps 状态出现。"""
    deadline = time.monotonic() + max(0.0, timeout)

    def _row_ready(sess: Any) -> bool:
        info = sess.evaluate(build_find_row_expression(agent_id)) or {}
        return bool(info.get("found"))

    _, row_ok = _wait_until(
        session,
        _row_ready,
        timeout=max(0.0, deadline - time.monotonic()),
        interval=_ROW_POLL_SECS,
    )
    if not row_ok:
        return {"ok": False, "detail": "overview 没有找到 Agent 行", "state": _read_state(session)}
    opened = session.evaluate(build_context_menu_expression(agent_id)) or {}
    if not opened.get("ok"):
        return {"ok": False, "detail": f"右键菜单未弹出: {opened}", "state": _read_state(session)}

    def _menu_ready(sess: Any) -> bool:
        items = sess.evaluate(build_menu_items_expression()) or []
        return any(DESKTOP_MENU_LABEL in str(item) for item in items)

    _, menu_ok = _wait_until(
        session,
        _menu_ready,
        timeout=min(5.0, max(0.0, deadline - time.monotonic())),
        interval=_MENU_POLL_SECS,
    )
    if not menu_ok:
        items = session.evaluate(build_menu_items_expression()) or []
        return {"ok": False, "detail": f"右键菜单缺少 {DESKTOP_MENU_LABEL}: {items}", "state": _read_state(session)}
    clicked = session.evaluate(build_click_menu_expression()) or {}
    if not clicked.get("ok"):
        return {"ok": False, "detail": "点击桌面管理失败", "state": _read_state(session)}

    def _ready(sess: Any) -> bool:
        state = _read_state(sess)
        status = str(state.get("statusText") or "").lower()
        return bool(state.get("hasCanvas")) and "fps" in status

    last_state, ready = _wait_until(
        session,
        lambda sess: (_read_state(sess) if _ready(sess) else False),
        timeout=max(0.0, deadline - time.monotonic()),
        interval=_STATE_POLL_SECS,
    )
    state = last_state if isinstance(last_state, dict) else _read_state(session)
    if not ready:
        return {"ok": False, "detail": "桌面管理已打开但画布/帧率状态未就绪", "state": state}
    return {"ok": True, "detail": "screen view opened", "state": state}


def _read_state(session: Any) -> dict[str, Any]:
    """读取当前屏幕面板状态；页面上下文异常时返回空状态。"""
    try:
        state = session.evaluate(build_state_expression())
    except Exception as exc:  # noqa: BLE001 - 状态读取失败按未打开处理
        return {"hasPanel": False, "hasCanvas": False, "statusText": "", "error": str(exc)}
    return state if isinstance(state, dict) else {}


def _close_view(session: Any, timeout: float) -> dict[str, Any]:
    """点击关闭按钮并等待屏幕面板卸载。"""
    clicked = session.evaluate(build_close_expression()) or {}
    if not clicked.get("ok"):
        return {"ok": False, "detail": "没有可关闭的工作台标签", "state": _read_state(session)}

    def _panel_gone(sess: Any) -> bool:
        state = _read_state(sess)
        return not state.get("hasPanel") and not state.get("hasCanvas")

    last_state, gone = _wait_until(
        session,
        lambda sess: (_read_state(sess) if _panel_gone(sess) else False),
        timeout=min(_CLOSE_SETTLE_TIMEOUT_SECS, max(0.0, timeout)),
        interval=_STATE_POLL_SECS,
    )
    state = last_state if isinstance(last_state, dict) else _read_state(session)
    if not gone:
        return {"ok": False, "detail": "关闭标签后屏幕面板仍未卸载", "state": state}
    return {"ok": True, "detail": "screen view closed", "state": state}


def perform_action(
    action: str,
    *,
    agent_id: str,
    cdp_port: int = 9333,
    timeout: float = 25.0,
) -> dict[str, Any]:
    """连接 CDP 并执行一次视图动作，返回结果字典（不抛业务异常）。"""
    if action not in VALID_ACTIONS:
        return {"ok": False, "action": action, "detail": f"未知动作 {action!r}"}
    session: Any = None
    try:
        ws_url = _find_page_ws_url(str(int(cdp_port)))
        session = _CdpSession(ws_url)
        session.send("Runtime.enable")
        if action == "status":
            state = _read_state(session)
            ok = bool(state.get("hasCanvas"))
            return {"ok": ok, "action": action, "detail": "screen view status", "state": state}
        if action == "toggle":
            state = _read_state(session)
            action = "close" if state.get("hasPanel") else "open"
        if action == "open":
            result = _open_view(session, agent_id, timeout)
        else:
            result = _close_view(session, timeout)
        return {"ok": bool(result.get("ok")), "action": action, "detail": result.get("detail", ""), "state": result.get("state") or {}}
    except Exception as exc:  # noqa: BLE001 - CLI 需把错误落在 JSON 里
        return {"ok": False, "action": action, "detail": f"{type(exc).__name__}: {exc}"}
    finally:
        if session is not None:
            session.close()


def run_view_control(
    action: str,
    *,
    agent_id: str,
    cdp_port: int = 9333,
    timeout: float = 25.0,
    python_exe: str | None = None,
) -> dict[str, Any]:
    """以子进程方式调用本脚本并解析 JSON 结果（场景 40 使用）。"""
    script = Path(__file__).resolve()
    command = [
        python_exe or sys.executable,
        str(script),
        "--action",
        action,
        "--agent-id",
        str(agent_id),
        "--cdp-port",
        str(int(cdp_port)),
        "--timeout",
        str(float(timeout)),
    ]
    try:
        completed = subprocess.run(
            command,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=max(5.0, float(timeout) + 15.0),
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return {"ok": False, "action": action, "detail": f"子进程失败: {exc}"}
    payload = parse_control_output(completed.stdout)
    if payload is None:
        return {
            "ok": False,
            "action": action,
            "detail": f"输出不是 JSON（退出码 {completed.returncode}）: "
            f"{(completed.stdout or completed.stderr or '').strip()[-300:]}",
        }
    return payload


def build_arg_parser() -> argparse.ArgumentParser:
    """构造命令行解析器。"""
    parser = argparse.ArgumentParser(description="通过 WebView2 CDP 控制 SmartLink 屏幕视图")
    parser.add_argument("--action", choices=VALID_ACTIONS, required=True)
    parser.add_argument("--agent-id", default="", help="目标 Agent 十六进制 ID")
    parser.add_argument("--cdp-port", type=int, default=9333)
    parser.add_argument("--timeout", type=float, default=25.0)
    return parser


def main(argv: list[str] | None = None) -> int:
    """CLI 入口：成功返回 0，动作失败返回 3，参数/连接错误返回 2。"""
    args = build_arg_parser().parse_args(argv)
    if args.action in ("open", "toggle") and not args.agent_id:
        print(json.dumps({"ok": False, "action": args.action, "detail": "--agent-id 必填"}, ensure_ascii=False))
        return 2
    result = perform_action(
        args.action,
        agent_id=args.agent_id,
        cdp_port=args.cdp_port,
        timeout=args.timeout,
    )
    print(json.dumps(result, ensure_ascii=False))
    if result.get("ok"):
        return 0
    return 3 if "未知动作" not in str(result.get("detail")) else 2


if __name__ == "__main__":
    sys.exit(main())
