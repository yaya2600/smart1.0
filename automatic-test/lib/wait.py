"""
lib/wait.py — polling helpers for the test harness.
"""

from __future__ import annotations

import random
import socket
import time
from typing import Callable, TypeVar

T = TypeVar("T")


class TimeoutError(Exception):
    pass


class ScenarioFailed(Exception):
    pass


# Set by :func:`configure_wait_defaults` from ``config/env.toml`` ``[timeouts]``.
_POLL_INTERVAL_SECS = 2.0


def configure_wait_defaults(*, poll_interval_secs: float) -> None:
    """Apply the harness poll interval (call once from ``test.py`` main)."""

    global _POLL_INTERVAL_SECS
    _POLL_INTERVAL_SECS = float(poll_interval_secs)


def wait_for_port(host: str, port: int, timeout: float = 10.0, interval: float = 0.2) -> None:
    """Block until *host:port* accepts a TCP connection or *timeout* seconds elapse.

    Raises :class:`ScenarioFailed` when the port does not open in time.
    """
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((host, port), timeout=1.0):
                return
        except OSError:
            time.sleep(interval)
    raise ScenarioFailed(f"port {host}:{port} did not open within {timeout}s")


def poll(
    fn: Callable[[], T],
    predicate: Callable[[T], bool],
    timeout: int = 60,
    interval: float | None = None,
    description: str = "condition",
    backoff: float = 1.0,
    max_interval: float = 10.0,
    jitter: float = 0.0,
    periodic_interval: float | None = None,
    periodic_callback: Callable[[], None] | None = None,
) -> T:
    """Call *fn* until *predicate*(result) is true or *timeout* seconds elapse.

    Between attempts the loop sleeps. With ``backoff=1.0`` (default) and
    ``jitter=0``, sleep duration stays at *interval* (same as legacy behaviour).
    With ``backoff`` greater than 1, the delay grows exponentially up to
    *max_interval*. Each sleep adds uniform random jitter in ``[0, jitter]``.

    When *periodic_interval* and *periodic_callback* are both set, *callback*
    runs (best-effort, failures swallowed) at least every *periodic_interval*
    seconds while polling --- useful for mid-wait diagnostics (e.g. netstat).

    ``poll_until`` in older docs refers to this function.
    """
    eff_interval = interval if interval is not None else _POLL_INTERVAL_SECS
    deadline = time.monotonic() + timeout
    last_exc: Exception | None = None
    current_interval = eff_interval
    p_iv = periodic_interval
    p_cb = periodic_callback
    periodic_on = p_iv is not None and p_cb is not None and p_iv > 0
    next_periodic_at = time.monotonic() + p_iv if periodic_on else None
    while time.monotonic() < deadline:
        try:
            result = fn()
            if predicate(result):
                return result
        except Exception as exc:
            last_exc = exc
        if periodic_on and next_periodic_at is not None and time.monotonic() >= next_periodic_at:
            next_periodic_at = time.monotonic() + p_iv
            try:
                p_cb()
            except Exception:
                pass
        sleep_time = current_interval + random.uniform(0.0, jitter)
        time.sleep(min(sleep_time, max_interval))
        current_interval = min(current_interval * backoff, max_interval)
    msg = f"Timed out after {timeout}s waiting for {description}"
    if last_exc:
        msg += f" (last error: {last_exc})"
    raise TimeoutError(msg)


# Backwards-compatible name used in some docs / issue descriptions.
poll_until = poll
