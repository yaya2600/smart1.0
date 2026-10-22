"""Unit tests for lib.openssl_probe — openssl executable probing.

Covers the three states an autotest host can be in:

1. openssl is on PATH                       -> probe returns that path
2. PATH has nothing but a known Windows dir -> probe returns the fallback path
3. nothing anywhere                          -> probe returns None, callers skip
"""

from __future__ import annotations

import subprocess
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

# Ensure the automatic-test root is on the path so lib.* is importable.
sys.path.insert(0, str(Path(__file__).parent.parent))

from lib.openssl_probe import (
    OpenSslMissing,
    find_openssl,
    openssl_cmd,
    run_openssl,
)

# A path that exists nowhere on any supported OS; used as the "missing" stub.
_MISSING_PATH = "/nonexistent/openssl-not-installed-here"


class TestFindOpenssl(unittest.TestCase):
    """find_openssl resolves PATH first, then known Windows install dirs."""

    def test_returns_path_entry_when_on_path(self) -> None:
        with patch("shutil.which", return_value="C:/tools/openssl.exe") as which:
            result = find_openssl()
        self.assertEqual(result, "C:/tools/openssl.exe")
        which.assert_called_once()

    def test_falls_back_to_known_windows_dir_when_not_on_path(self) -> None:
        # shutil.which fails, but Git for Windows' bundled openssl exists.
        with patch("shutil.which", return_value=None), \
             patch("pathlib.Path.is_file", return_value=True) as is_file:
            result = find_openssl()
        self.assertIsNotNone(result)
        self.assertIn("Git", result)
        self.assertTrue(is_file.called)

    def test_returns_none_when_nowhere_to_be_found(self) -> None:
        with patch("shutil.which", return_value=None), \
             patch("pathlib.Path.is_file", return_value=False):
            result = find_openssl()
        self.assertIsNone(result)

    def test_falls_back_only_when_on_windows(self) -> None:
        # On POSIX the known Windows dirs must never be consulted.
        with patch("shutil.which", return_value=None), \
             patch("os.name", "posix"), \
             patch("pathlib.Path.is_file") as is_file:
            result = find_openssl()
        self.assertIsNone(result)
        is_file.assert_not_called()


class TestOpenSslCmd(unittest.TestCase):
    """openssl_cmd builds an argv list, or raises when openssl is absent."""

    def test_builds_argv_with_resolved_executable(self) -> None:
        with patch("lib.openssl_probe.find_openssl", return_value="C:/ossl/openssl.exe"):
            cmd = openssl_cmd(["enc", "-aes-256-ctr"])
        self.assertEqual(cmd[0], "C:/ossl/openssl.exe")
        self.assertEqual(cmd[1:], ["enc", "-aes-256-ctr"])

    def test_raises_opensslmissing_when_absent(self) -> None:
        with patch("lib.openssl_probe.find_openssl", return_value=None):
            with self.assertRaises(OpenSslMissing):
                openssl_cmd(["version"])

    def test_error_message_names_the_tool_and_hints(self) -> None:
        with patch("lib.openssl_probe.find_openssl", return_value=None):
            with self.assertRaises(OpenSslMissing) as ctx:
                openssl_cmd(["version"])
        message = str(ctx.exception)
        self.assertIn("openssl", message.lower())
        # The message must tell the operator how to fix it.
        self.assertIn("apt install", message)


class TestRunOpenssl(unittest.TestCase):
    """run_openssl forwards to subprocess and never leaks FileNotFoundError."""

    def test_passes_argv_and_kwargs_to_subprocess(self) -> None:
        sentinel = subprocess.CompletedProcess(args=[], returncode=0)
        with patch("lib.openssl_probe.find_openssl", return_value="C:/ossl/openssl.exe"), \
             patch("subprocess.run", return_value=sentinel) as run:
            result = run_openssl(["version"], capture_output=True, timeout=5)
        self.assertIs(result, sentinel)
        args, kwargs = run.call_args
        self.assertEqual(args[0][0], "C:/ossl/openssl.exe")
        self.assertEqual(args[0][1:], ["version"])
        self.assertEqual(kwargs["capture_output"], True)
        self.assertEqual(kwargs["timeout"], 5)

    def test_raises_opensslmissing_not_filenotfound(self) -> None:
        with patch("lib.openssl_probe.find_openssl", return_value=None):
            with self.assertRaises(OpenSslMissing):
                run_openssl(["version"])

    def test_opensslmissing_is_runtimeerror_subclass(self) -> None:
        # 兼容旧调用方：openssl 执行失败原本也是 RuntimeError。
        self.assertTrue(issubclass(OpenSslMissing, RuntimeError))


if __name__ == "__main__":
    unittest.main()
