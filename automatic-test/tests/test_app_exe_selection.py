"""单 exe 黑盒入口选择：release 与 debug 产物之间按修改时间取新者。"""

from __future__ import annotations

import importlib.util
import os
import sys
import tempfile
import unittest
from pathlib import Path

_PKG_ROOT = Path(__file__).resolve().parent.parent


def _load_harness():
    name = "red_cell_automatic_test_harness_app_exe"
    spec = importlib.util.spec_from_file_location(name, _PKG_ROOT / "test.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    assert spec.loader is not None
    spec.loader.exec_module(mod)
    return mod


#: 基础时间戳（纳秒）：2023-11-14 前后，仅用于制造确定的先后关系。
_BASE_NS = 1_700_000_000_000_000_000
#: 两次写入之间人为拉开的间隔（纳秒）：1 秒。
_STEP_NS = 1_000_000_000


class TestResolveAppExe(unittest.TestCase):
    def setUp(self) -> None:
        self.harness = _load_harness()
        self._tmp = tempfile.TemporaryDirectory()
        self.repo_root = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _touch(self, *parts: str, mtime_ns: int) -> Path:
        """在临时仓库里造一个可执行文件，并把修改时间钉到指定纳秒。"""
        path = self.repo_root.joinpath(*parts)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"MZ")
        os.utime(path, ns=(mtime_ns, mtime_ns))
        return path

    def test_prefers_newer_debug_build(self) -> None:
        # release 是旧产物、debug 刚构建：必须选 debug，否则场景会跑过期 exe。
        self._touch("target", "release", "master.exe", mtime_ns=_BASE_NS)
        debug = self._touch(
            "target", "debug", "master.exe", mtime_ns=_BASE_NS + _STEP_NS
        )
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), debug)

    def test_prefers_newer_release_build(self) -> None:
        # 反过来 release 更新时也要选 release，避免场景误用慢速 debug 产物。
        release = self._touch(
            "target", "release", "master.exe", mtime_ns=_BASE_NS + _STEP_NS
        )
        self._touch("target", "debug", "master.exe", mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), release)

    def test_equal_mtime_keeps_release_first(self) -> None:
        # 时间完全相同时按候选顺序取 release，保持默认发布产物的稳定选择。
        release = self._touch("target", "release", "master.exe", mtime_ns=_BASE_NS)
        self._touch("target", "debug", "master.exe", mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), release)

    def test_release_only(self) -> None:
        release = self._touch("target", "release", "master.exe", mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), release)

    def test_debug_only(self) -> None:
        debug = self._touch("target", "debug", "master.exe", mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), debug)

    def test_no_build_returns_none(self) -> None:
        self.assertIsNone(self.harness.resolve_app_exe(self.repo_root))

    def test_directory_named_like_exe_is_ignored(self) -> None:
        # 同名目录不能让 is_file() 之外的判断误命中。
        (self.repo_root / "target" / "release" / "master.exe").mkdir(parents=True)
        debug = self._touch("target", "debug", "master.exe", mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), debug)


if __name__ == "__main__":
    unittest.main()