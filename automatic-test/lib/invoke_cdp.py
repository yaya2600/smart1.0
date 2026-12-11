"""场景 35/36/37 的纯 Python CDP 辅助脚本（零 Node.js 依赖）。

与 ``invoke_cdp.mjs`` 保持完全一致的环境变量与输出契约：
- 输入环境变量：``SMARTLINK_CDP_PORT`` / ``SMARTLINK_CDP_MODE`` /
  ``SMARTLINK_AGENT_ID`` / ``SMARTLINK_REMOTE_PATH`` / ``SMARTLINK_SCREEN_PAYLOAD``；
- 输出：stdout 打印一行 JSON ``{"mode": ..., "result": ...}``；失败时向 stderr
  写 ``CDP_ERROR: ...`` 并返回退出码 1。

只使用 Python 标准库（``urllib`` + 最小 RFC 6455 WebSocket 帧实现），同时显式绕过
系统 HTTP 代理（``ProxyHandler({})``），避免宿主机代理拦截 ``127.0.0.1``。
"""

from __future__ import annotations

import base64
import json
import os
import socket
import struct
import sys
import urllib.request

#: 支持的三档调用模式：只开屏幕流、只下发下载、串联两者。
_VALID_MODES = ("start", "download", "both")
#: 默认 WebView2 调试端口（与 app_boot.WEBVIEW_DEBUG_PORT 一致）。
_DEFAULT_CDP_PORT = "9333"
#: 单次 HTTP/WebSocket 读写超时（秒）；由外层 subprocess timeout 兜底总预算。
_IO_TIMEOUT_SECS = 30.0
#: WebSocket 帧头标志位与操作码常量（RFC 6455 §5.2）。
_WS_FIN_BIT = 0x80
_WS_MASK_BIT = 0x80
_WS_OPCODE_MASK = 0x0F
_WS_OPCODE_TEXT = 0x1
_WS_OPCODE_CLOSE = 0x8
_WS_OPCODE_PING = 0x9
_WS_OPCODE_PONG = 0xA
_WS_LEN_EXT16 = 126
_WS_LEN_EXT64 = 127
#: 屏幕流启动命令号（DemonCommand::ScreenStream）。
_SCREEN_STREAM_COMMAND_ID = "2590"

#: 直连回环调试端口，不走宿主机 HTTP_PROXY。
_NO_PROXY_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class _CdpSession:
    """最小 RFC 6455 WebSocket + CDP Runtime.evaluate 客户端。"""

    def __init__(self, ws_url: str, timeout: float = _IO_TIMEOUT_SECS) -> None:
        if not ws_url.startswith("ws://"):
            raise RuntimeError(f"unsupported debugger url: {ws_url}")
        rest = ws_url[len("ws://") :]
        host_port, path = rest.split("/", 1)
        host, port_text = host_port.split(":", 1)
        self._sock = socket.create_connection((host, int(port_text)), timeout=timeout)
        self._sock.settimeout(timeout)
        ws_key = base64.b64encode(os.urandom(16)).decode("ascii")
        handshake = (
            f"GET /{path} HTTP/1.1\r\n"
            f"Host: {host_port}\r\n"
            f"Upgrade: websocket\r\n"
            f"Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {ws_key}\r\n"
            f"Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self._sock.sendall(handshake.encode("ascii"))
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = self._sock.recv(4096)
            if not chunk:
                raise RuntimeError("WebSocket handshake closed unexpectedly")
            buf += chunk
        header_end = buf.index(b"\r\n\r\n") + 4
        status_line = buf[:header_end].split(b"\r\n", 1)[0]
        if b"101" not in status_line:
            raise RuntimeError(f"WebSocket handshake failed: {status_line!r}")
        self._buf = buf[header_end:]
        self._next_id = 1

    def _recv_exact(self, size: int) -> bytes:
        while len(self._buf) < size:
            chunk = self._sock.recv(max(4096, size - len(self._buf)))
            if not chunk:
                raise RuntimeError("WebSocket connection closed while reading frame")
            self._buf += chunk
        data = self._buf[:size]
        self._buf = self._buf[size:]
        return data

    def _send_frame(self, payload: bytes, opcode: int = _WS_OPCODE_TEXT) -> None:
        mask = os.urandom(4)
        header = bytearray([_WS_FIN_BIT | opcode])
        length = len(payload)
        if length < _WS_LEN_EXT16:
            header.append(_WS_MASK_BIT | length)
        elif length < 65536:
            header.append(_WS_MASK_BIT | _WS_LEN_EXT16)
            header.extend(struct.pack("!H", length))
        else:
            header.append(_WS_MASK_BIT | _WS_LEN_EXT64)
            header.extend(struct.pack("!Q", length))
        header.extend(mask)
        masked = bytes(byte ^ mask[idx & 3] for idx, byte in enumerate(payload))
        self._sock.sendall(bytes(header) + masked)

    def _recv_json(self) -> dict:
        fragments: list[bytes] = []
        while True:
            b1, b2 = self._recv_exact(2)
            fin = bool(b1 & _WS_FIN_BIT)
            opcode = b1 & _WS_OPCODE_MASK
            masked = bool(b2 & _WS_MASK_BIT)
            length = b2 & 0x7F
            if length == _WS_LEN_EXT16:
                length = struct.unpack("!H", self._recv_exact(2))[0]
            elif length == _WS_LEN_EXT64:
                length = struct.unpack("!Q", self._recv_exact(8))[0]
            mask = self._recv_exact(4) if masked else b""
            data = self._recv_exact(length)
            if masked:
                data = bytes(byte ^ mask[idx & 3] for idx, byte in enumerate(data))
            if opcode == _WS_OPCODE_PING:
                self._send_frame(data, opcode=_WS_OPCODE_PONG)
                continue
            if opcode == _WS_OPCODE_PONG:
                continue
            if opcode == _WS_OPCODE_CLOSE:
                raise RuntimeError("WebSocket closed by target")
            fragments.append(data)
            if fin:
                return json.loads(b"".join(fragments).decode("utf-8"))

    def send(self, method: str, params: dict | None = None) -> dict:
        msg_id = self._next_id
        self._next_id += 1
        payload = json.dumps({"id": msg_id, "method": method, "params": params or {}}).encode(
            "utf-8"
        )
        self._send_frame(payload)
        while True:
            reply = self._recv_json()
            if reply.get("id") == msg_id:
                if "error" in reply:
                    raise RuntimeError(json.dumps(reply["error"], ensure_ascii=False))
                return reply.get("result", {})

    def evaluate(self, expression: str):
        res = self.send(
            "Runtime.evaluate",
            {"expression": expression, "returnByValue": True, "awaitPromise": True},
        )
        if "exceptionDetails" in res:
            details = res["exceptionDetails"]
            exc = details.get("exception") or {}
            detail = exc.get("description") or details.get("text") or str(details)
            raise RuntimeError(f"evaluate failed: {detail}")
        return (res.get("result") or {}).get("value")

    def close(self) -> None:
        try:
            self._sock.close()
        except OSError:
            pass


def _find_page_ws_url(cdp_port: str) -> str:
    endpoint = f"http://127.0.0.1:{cdp_port}/json"
    with _NO_PROXY_OPENER.open(endpoint, timeout=_IO_TIMEOUT_SECS) as resp:
        targets = json.loads(resp.read().decode("utf-8"))
    for target in targets:
        if target.get("type") == "page" and target.get("webSocketDebuggerUrl"):
            return str(target["webSocketDebuggerUrl"])
    raise RuntimeError("no page target")


def main() -> int:
    cdp_port = os.environ.get("SMARTLINK_CDP_PORT") or _DEFAULT_CDP_PORT
    mode = os.environ.get("SMARTLINK_CDP_MODE") or "both"
    agent_id = os.environ.get("SMARTLINK_AGENT_ID") or ""
    remote_path = os.environ.get("SMARTLINK_REMOTE_PATH") or ""
    screen_payload = os.environ.get("SMARTLINK_SCREEN_PAYLOAD") or ""

    if mode not in _VALID_MODES:
        print(f"CDP_ERROR: unknown mode {mode}", file=sys.stderr)
        return 1
    if not agent_id or not remote_path:
        print("CDP_ERROR: SMARTLINK_AGENT_ID / SMARTLINK_REMOTE_PATH required", file=sys.stderr)
        return 1

    session: _CdpSession | None = None
    try:
        ws_url = _find_page_ws_url(cdp_port)
        session = _CdpSession(ws_url)
        session.send("Runtime.enable")

        has_invoke = session.evaluate('typeof window.__TAURI_INTERNALS__?.invoke === "function"')
        if has_invoke is not True:
            print("CDP_ERROR: no __TAURI_INTERNALS__.invoke", file=sys.stderr)
            return 1

        result: dict = {}
        if mode in ("start", "both"):
            task_args = json.dumps(
                {
                    "body": {
                        "TaskID": "",
                        "CommandID": _SCREEN_STREAM_COMMAND_ID,
                        "CommandLine": "screen-stream start",
                        "DemonID": agent_id.upper(),
                        "PayloadBase64": screen_payload,
                    }
                },
                ensure_ascii=False,
            )
            result["start"] = session.evaluate(
                f'window.__TAURI_INTERNALS__.invoke("agent_task", {task_args})'
            )

        if mode in ("download", "both"):
            dl_args = json.dumps(
                {"agentId": agent_id, "remotePath": remote_path}, ensure_ascii=False
            )
            result["download"] = session.evaluate(
                f'window.__TAURI_INTERNALS__.invoke("agent_download", {dl_args})'
            )

        print(json.dumps({"mode": mode, "result": result}, ensure_ascii=False))
        return 0
    except Exception as exc:
        print(f"CDP_ERROR: {exc}", file=sys.stderr)
        return 1
    finally:
        if session is not None:
            session.close()


if __name__ == "__main__":
    sys.exit(main())
