"""单 exe 黑盒入口选择：按修改时间取最新产物，同刻按候选顺序优先新名 SmartLink.exe。"""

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
#: P7 起的正式产物名：cargo bin 目标名为 SmartLink，Windows 产物为 SmartLink.exe。
_EXE = "SmartLink.exe"
#: 更名前的旧产物名：harness 仍保留为兜底候选，避免旧工作副本无法跑场景。
_LEGACY_EXE = "master.exe"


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
        self._touch("target", "release", _EXE, mtime_ns=_BASE_NS)
        debug = self._touch("target", "debug", _EXE, mtime_ns=_BASE_NS + _STEP_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), debug)

    def test_prefers_newer_release_build(self) -> None:
        # 反过来 release 更新时也要选 release，避免场景误用慢速 debug 产物。
        release = self._touch("target", "release", _EXE, mtime_ns=_BASE_NS + _STEP_NS)
        self._touch("target", "debug", _EXE, mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), release)

    def test_equal_mtime_keeps_release_first(self) -> None:
        # 时间完全相同时按候选顺序取 release，保持默认发布产物的稳定选择。
        release = self._touch("target", "release", _EXE, mtime_ns=_BASE_NS)
        self._touch("target", "debug", _EXE, mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), release)

    def test_release_only(self) -> None:
        release = self._touch("target", "release", _EXE, mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), release)

    def test_debug_only(self) -> None:
        debug = self._touch("target", "debug", _EXE, mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), debug)

    def test_no_build_returns_none(self) -> None:
        self.assertIsNone(self.harness.resolve_app_exe(self.repo_root))

    def test_directory_named_like_exe_is_ignored(self) -> None:
        # 同名目录不能让 is_file() 之外的判断误命中。
        (self.repo_root / "target" / "release" / _EXE).mkdir(parents=True)
        debug = self._touch("target", "debug", _EXE, mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), debug)

    def test_smartlink_name_wins_over_legacy_at_equal_mtime(self) -> None:
        # P7 更名后新旧产物可能同时存在（旧 master.exe 未清理）：
        # 修改时间完全一致时按候选顺序必须取 SmartLink.exe，避免场景跑在旧产物上。
        smartlink = self._touch("target", "release", _EXE, mtime_ns=_BASE_NS)
        self._touch("target", "release", _LEGACY_EXE, mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), smartlink)

    def test_newer_legacy_build_still_wins_by_mtime(self) -> None:
        # 选择规则以修改时间为准：旧名产物若确实更新（刚手工构建过），仍优先用它，
        # 防止开发者刚构建的产物被更早的 SmartLink.exe 遮蔽。
        legacy = self._touch(
            "target", "debug", _LEGACY_EXE, mtime_ns=_BASE_NS + _STEP_NS
        )
        self._touch("target", "release", _EXE, mtime_ns=_BASE_NS)
        self.assertEqual(self.harness.resolve_app_exe(self.repo_root), legacy)


if __name__ == "__main__":
    unittest.main()
