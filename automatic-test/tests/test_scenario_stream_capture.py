"""Unit tests for harness stdout/stderr capture during scenario runs."""

from __future__ import annotations

import importlib.util
import io
import sys
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

_PKG_ROOT = Path(__file__).resolve().parent.parent


def _load_harness():
    name = "red_cell_automatic_test_harness"
    spec = importlib.util.spec_from_file_location(name, _PKG_ROOT / "test.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    assert spec.loader is not None
    spec.loader.exec_module(mod)
    return mod


class TestScenarioStreamCapture(unittest.TestCase):
    def test_bounded_tail_utf8(self) -> None:
        harness = _load_harness()
        sink = io.StringIO()
        old_out, old_err = sys.stdout, sys.stderr
        try:
            sys.stdout = sink
            sys.stderr = sink
            with harness._ScenarioStreamCapture(max_chars=8) as cap:
                sys.stdout.write("abcdefghi")
            out, err = cap.tails()
        finally:
            sys.stdout, sys.stderr = old_out, old_err

        self.assertEqual(out, "bcdefghi")
        self.assertEqual(err, "")
        self.assertEqual(sink.getvalue(), "abcdefghi")

    def test_stderr_captured_separately(self) -> None:
        harness = _load_harness()
        out_sink = io.StringIO()
        err_sink = io.StringIO()
        old_out, old_err = sys.stdout, sys.stderr
        try:
            sys.stdout = out_sink
            sys.stderr = err_sink
            with harness._ScenarioStreamCapture(max_chars=256) as cap:
                sys.stdout.write("out\n")
                sys.stderr.write("err\n")
            out, err = cap.tails()
        finally:
            sys.stdout, sys.stderr = old_out, old_err

        self.assertEqual(out, "out\n")
        self.assertEqual(err, "err\n")
        self.assertEqual(out_sink.getvalue(), "out\n")
        self.assertEqual(err_sink.getvalue(), "err\n")

    def test_parallel_captures_are_thread_scoped_and_prefixed(self) -> None:
        """两条轨道同时捕获时必须各记各的，输出行带各自前缀。"""
        harness = _load_harness()
        sink = io.StringIO()
        old_out, old_err = sys.stdout, sys.stderr
        barrier = threading.Barrier(2)
        results: dict[str, tuple[str, str]] = {}
        try:
            sys.stdout = sink
            sys.stderr = sink

            def worker(name: str) -> None:
                with harness._ScenarioStreamCapture(max_chars=4096, prefix=f"[{name}] ") as cap:
                    # 等两条轨道都进入捕获状态，确保共享同一个 tee。
                    barrier.wait(timeout=5)
                    for _ in range(20):
                        sys.stdout.write(f"{name}-line\n")
                    results[name] = cap.tails()

            with ThreadPoolExecutor(max_workers=2) as pool:
                list(pool.map(worker, ["a", "b"]))
            self.assertIs(sys.stdout, sink)
        finally:
            sys.stdout, sys.stderr = old_out, old_err

        self.assertEqual(results["a"][0].count("a-line\n"), 20)
        self.assertEqual(results["a"][0].count("b-line\n"), 0)
        self.assertEqual(results["b"][0].count("b-line\n"), 20)
        self.assertEqual(results["b"][0].count("a-line\n"), 0)

        rendered = [line for line in sink.getvalue().splitlines() if line]
        self.assertEqual(len(rendered), 40)
        self.assertTrue(all(line.startswith(("[a] ", "[b] ")) for line in rendered))

    def test_concurrent_stdout_writes_bounded_atomic_tail(self) -> None:
        """Regression: concurrent prints must not corrupt the captured tail buffer."""
        harness = _load_harness()
        sink = io.StringIO()
        old_out, old_err = sys.stdout, sys.stderr
        try:
            sys.stdout = sink
            sys.stderr = sink
            max_chars = 4000
            with harness._ScenarioStreamCapture(max_chars=max_chars) as cap:

                def burst(tid: int) -> None:
                    token = f"<{tid:03d}>"
                    for _ in range(120):
                        sys.stdout.write(token)

                with ThreadPoolExecutor(max_workers=16) as pool:
                    list(pool.map(burst, range(16)))
                out, err = cap.tails()
        finally:
            sys.stdout, sys.stderr = old_out, old_err

        self.assertEqual(err, "")
        self.assertLessEqual(len(out), max_chars)
        # Only expected characters from tokens and angle brackets / digits
        self.assertTrue(set(out) <= set("0123456789<>"))
