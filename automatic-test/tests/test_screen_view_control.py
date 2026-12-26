"""lib/screen_view_control.py 的纯逻辑单测：JS 片段、输出解析与假会话动作。"""

from __future__ import annotations

import json
import subprocess
import sys
import unittest
from pathlib import Path
from unittest.mock import MagicMock, patch

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib import screen_view_control as svc  # noqa: E402


class _FakeSession:
    """按表达式内容返回预设结果的假 CDP 会话。"""

    def __init__(self, *, opened: bool = False, menu: list[str] | None = None, close_click: bool = True) -> None:
        self.opened = opened
        self.menu = menu if menu is not None else [svc.DESKTOP_MENU_LABEL]
        self.close_click = close_click

    def send(self, *_args, **_kwargs) -> dict:
        return {}

    def evaluate(self, expression: str):
        if "screen-canvas" in expression:
            return {
                "hasPanel": self.opened,
                "hasCanvas": self.opened,
                "canvas": {"w": 1920, "h": 1080} if self.opened else None,
                "statusText": "H.264 30 fps 首帧 120 ms" if self.opened else "",
                "errorText": "",
            }
        if "workbench-tab-close" in expression:
            clicked = self.close_click
            if clicked:
                self.opened = False
            return {"ok": clicked}
        if "contextmenu" in expression:
            return {"ok": True}
        if "menuitem" in expression and "includes" in expression:
            self.opened = True
            return {"ok": True}
        if "menuitem" in expression:
            return list(self.menu)
        if "tr.session-row" in expression:
            return {"count": 1, "found": True, "text": "1A2B3C4D Windows"}
        return None

    def close(self) -> None:
        return None


class TestExpressions(unittest.TestCase):
    def test_expressions_embed_agent_and_selectors(self) -> None:
        find_row = svc.build_find_row_expression("1a2b3c4d")
        self.assertIn("tr.session-row", find_row)
        self.assertIn("1A2B3C4D", find_row)
        context = svc.build_context_menu_expression("1a2b3c4d")
        self.assertIn("contextmenu", context)
        self.assertIn("1A2B3C4D", context)
        self.assertIn(".row-menu [role=menuitem]", svc.build_menu_items_expression())
        self.assertIn(svc.DESKTOP_MENU_LABEL, svc.build_click_menu_expression())
        self.assertIn(".workbench-tab-close", svc.build_close_expression())
        self.assertIn(".screen-canvas", svc.build_state_expression())


class TestParseControlOutput(unittest.TestCase):
    def test_parses_last_json_line(self) -> None:
        output = 'noise\n{"ok": true, "action": "open"}\n'
        self.assertEqual(svc.parse_control_output(output), {"ok": True, "action": "open"})
        self.assertIsNone(svc.parse_control_output("not json"))
        self.assertIsNone(svc.parse_control_output(""))
        # 末行损坏时向前找合法对象。
        self.assertEqual(
            svc.parse_control_output('{"ok": false}\n{broken'),
            {"ok": False},
        )


class TestActionsWithFakeSession(unittest.TestCase):
    def test_open_view_success(self) -> None:
        session = _FakeSession(opened=False)
        result = svc._open_view(session, "1A2B3C4D", timeout=1.0)
        self.assertTrue(result["ok"], result)
        self.assertTrue(result["state"]["hasCanvas"])

    def test_open_view_missing_menu_item_fails(self) -> None:
        session = _FakeSession(opened=False, menu=["查看详情"])
        result = svc._open_view(session, "1A2B3C4D", timeout=0.1)
        self.assertFalse(result["ok"])
        self.assertIn("桌面管理", result["detail"])

    def test_close_view_success_and_missing_tab(self) -> None:
        session = _FakeSession(opened=True)
        result = svc._close_view(session, timeout=1.0)
        self.assertTrue(result["ok"], result)
        self.assertFalse(result["state"]["hasPanel"])
        missing = _FakeSession(opened=True, close_click=False)
        failed = svc._close_view(missing, timeout=0.1)
        self.assertFalse(failed["ok"])
        self.assertIn("没有可关闭", failed["detail"])

    def test_perform_action_rejects_unknown(self) -> None:
        result = svc.perform_action("bogus", agent_id="1")
        self.assertFalse(result["ok"])
        self.assertIn("未知动作", result["detail"])

    @patch("lib.screen_view_control._CdpSession")
    @patch("lib.screen_view_control._find_page_ws_url", return_value="ws://x/1")
    def test_perform_action_status_uses_connection(self, _find, mock_cls) -> None:
        session = _FakeSession(opened=True)
        mock_cls.return_value = session
        result = svc.perform_action("status", agent_id="1", cdp_port=9333)
        self.assertTrue(result["ok"])
        self.assertTrue(result["state"]["hasCanvas"])
        session.close()


class TestRunViewControlSubprocess(unittest.TestCase):
    @patch("lib.screen_view_control.subprocess.run")
    def test_run_view_control_parses_json_and_handles_failure(self, mock_run: MagicMock) -> None:
        payload = {"ok": True, "action": "open", "detail": "screen view opened", "state": {}}
        mock_run.return_value = MagicMock(
            returncode=0, stdout=json.dumps(payload) + "\n", stderr=""
        )
        result = svc.run_view_control("open", agent_id="1A2B3C4D", cdp_port=9333, timeout=5)
        self.assertEqual(result, payload)
        argv = mock_run.call_args.args[0]
        self.assertIn("--action", argv)
        self.assertIn("open", argv)

        mock_run.return_value = MagicMock(returncode=1, stdout="", stderr="boom")
        failed = svc.run_view_control("close", agent_id="1", timeout=5)
        self.assertFalse(failed["ok"])
        self.assertIn("不是 JSON", failed["detail"])

    @patch("lib.screen_view_control.subprocess.run")
    def test_run_view_control_timeout_is_tolerated(self, mock_run: MagicMock) -> None:
        mock_run.side_effect = subprocess.TimeoutExpired("cmd", 1)
        failed = svc.run_view_control("open", agent_id="1", timeout=1)
        self.assertFalse(failed["ok"])
        self.assertIn("子进程失败", failed["detail"])


if __name__ == "__main__":
    unittest.main()
