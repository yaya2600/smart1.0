# Agent Capability Matrix

This document tracks which commands each agent variant supports. Update it as
agent implementations progress.

Status legend: ✅ implemented · 🔨 in progress · ☐ planned · — not applicable

---

## Command support by agent

| Command / Feature          | Demon (C/ASM) | Archon (C/ASM) | Phantom (Rust/Linux) | Specter (Rust/Win) |
|----------------------------|:-------------:|:--------------:|:--------------------:|:------------------:|
| **Checkin / beacon**       | ✅            | ✅             | ✅                   | ✅                 |
| **Shell exec**             | ✅            | ✅             | ✅                   | ✅                 |
| **File upload**            | ✅            | ✅             | ✅                   | ✅                 |
| **File download**          | ✅            | ✅             | ✅                   | ✅                 |
| **Directory listing**      | ✅            | ✅             | ✅                   | ✅                 |
| **Process list**           | ✅            | ✅             | ✅                   | ✅                 |
| **Process kill**           | ✅            | ✅             | ✅                   | ✅                 |
| **Screenshot**             | ✅            | ✅             | ✅                   | ✅                 |
| **Live screen stream (2590)** | —          | ☐ ⁴           | ☐ ⁴                  | ✅                 |
| **Kerberos (ask TGT)**     | ✅            | ✅             | — ¹                  | ✅                 |
| **Kerberos (ask ST)**      | ✅            | ✅             | — ¹                  | ✅                 |
| **Kerberos klist**         | —             | —              | ✅                   | —                  |
| **Kerberos purge**         | —             | —              | ✅                   | —                  |
| **Kerberos PTT**           | —             | —              | ✅                   | —                  |
| **Pivot dispatch**         | ✅            | ✅             | ✅                   | ✅                 |
| **Token impersonation**    | ✅            | ✅             | —                    | ✅                 |
| **Memory injection**       | ✅            | ✅             | ✅                   | ✅                 |
| **AMSI / ETW bypass** ⁵    | ✅            | ✅             | —                    | ✅                 |
| **Sleep / jitter control** | ✅            | ✅             | ✅                   | ✅                 |
| **Self-destruct / exit**   | ✅            | ✅             | ✅                   | ✅                 |
| **Net enumeration**        | ✅            | ✅             | ✅                   | ✅                 |
| **SOCKS / socket relay**   | ✅            | ✅             | ✅                   | ✅                 |
| **In-memory file staging** | ✅            | ✅             | ✅                   | ✅                 |
| **Persist** ²              | —             | —              | ✅                   | —                  |
| **Harvest** ³              | —             | —              | ✅                   | —                  |

### Archon-specific enhancements

| Enhancement                              | Archon | Notes                                          |
|------------------------------------------|:------:|------------------------------------------------|
| **ARC-01: Persistent AMSI/ETW bypass**   | ✅     | Patches AMSI/ETW in-process at init and re-applies after each job |
| **ARC-02: Synthetic call-stack frames**  | ✅     | Spoofs return addresses to look like legitimate call chains |
| **ARC-03: Cronos timer-callback sleep**  | ✅     | Sleep via NtSetTimer2/timer callbacks instead of NtDelayExecution |
| **ARC-04: Heap encryption during sleep** | ✅     | Encrypts heap segments while sleeping to foil memory scanners |
| **ARC-05: Module-stomping loader**       | ✅     | Loads reflective DLL into a legitimate module's memory region |
| **ARC-06: JA3 fingerprint randomization**| ✅     | Randomizes TLS cipher-suite order per connection |
| **ARC-07: PE header erasure**            | ✅     | Zeroes DOS/PE headers in-memory after load |
| **ARC-08: DNS-over-HTTPS fallback**      | ✅     | Falls back to DoH (Cloudflare/Google) when direct DNS is blocked |
| **ARC-09: Thread-pool post-ex execution**| ✅     | Dispatches post-ex jobs via the system thread pool to avoid suspicious thread creation |

Notes:
- Phantom **Screenshot** uses best-effort Linux tooling (`import`, `scrot`, `gnome-screenshot`).
- ¹ Linux has no LSA/TGT-request API. Phantom implements Linux Kerberos via ccache/keytab
  (`klist`, `purge`, `PTT`) rather than Windows-style TGT/ST requests.
- ² Phantom **Persist** supports install/remove via cron, systemd user units, and shell RC files
  (`~/.bashrc`, `~/.zshrc`, etc.).
- ³ Phantom **Harvest** collects SSH private keys, browser cookies/passwords (Chrome, Firefox),
  `/etc/shadow` (when readable), `.netrc`, and git credential cache — without spawning
  subprocesses.
- ⁵ Demon / Archon / Specter 都支持 `patch`（改写函数入口机器码）与 `hwbp`
  （Dr0 + VEH 硬件断点）两种模式。Specter 的 `hwbp` 是线程级方案：只在
  `execute-assembly` 的工作线程上安装 Dr0 / Dr1，执行结束立即恢复，不修改任何代码页。

---

## Protocol compliance

All agents must implement the core binary protocol to interoperate with the
teamserver:

| Protocol requirement              | Demon | Archon | Phantom | Specter |
|-----------------------------------|:-----:|:------:|:-------:|:-------:|
| Magic bytes (`0xDEADBEEF`)        | ✅    | ✅     | ✅      | ✅      |
| AES-256-CTR encryption            | ✅    | ✅     | ✅      | ✅      |
| Per-agent key derivation          | ✅    | ✅     | ✅      | ✅      |
| DEMON_INIT (cmd 99) handshake     | ✅    | ✅     | ✅      | ✅      |
| CHECKIN (cmd 100) registration    | ✅    | ✅     | ✅      | ✅      |
| GET_JOB (cmd 1) poll loop         | ✅    | ✅     | ✅      | ✅      |

See `teamserver/src/protocol/` for the full specification（该树仅作 v1 参考，v2 协议实现在
`common/src/demon/` 与 `core/src/demon/`）；agent 兼容性由 `agent/*/tests/` 与
`core/tests/callback_framing.rs` / `core/tests/wire_replay.rs` 覆盖。

---

## Platform targets

| Agent   | Windows x64 | Windows x86 | Linux x64 | Linux aarch64 |
|---------|:-----------:|:-----------:|:---------:|:-------------:|
| Demon   | ✅          | ✅          | —         | —             |
| Archon  | ✅          | ✅          | —         | —             |
| Phantom | —           | —           | ✅        | ☐             |
| Specter | ✅          | ☐           | —         | —             |

---

⁴ Demon / Archon / Phantom 只有 2510 单张截图，尚未实现 2590 实时屏幕流。
Specter 的 2590 基于 DXGI Desktop Duplication + Media Foundation H.264；Archon 若要支持，优先评估 GDI BitBlt + JPEG 低帧率方案（见 red-cell-c2-elpus），暂不移植 D3D11/MF。
master 端已按家族门控，不会对不支持的 agent 下发 2590；屏幕页对所有在线家族提供
「抓取截图」按钮，走 2510 单张截图。

*Last updated: 2026-10-25. Update this file as agent work progresses.*
