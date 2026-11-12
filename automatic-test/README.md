# Automated Test Harness

> **v2 状态（2026-11）**：`client-cli` 已随单进程收敛删除，本目录的驱动层（`lib/cli.py`、
> `test.py`、`scenarios/`、`PROMPTS/`）仍按旧 CLI 编写，属 P6「测试重写」待改项，
> 重写完成前不要依赖本目录跑通。测试口径以 `docs/test-plan.md` 为准。

v1 时代本目录通过 `red-cell-cli`（JSON 输出、稳定退出码、零交互）驱动
`teamserver → agent` 全链路，对着真实目标机无人值守跑并自动记失败。`client-cli` 删除后
这条驱动链失效，重写方案见上方状态说明。

## Structure

```
automatic-test/
  test.py                     # main runner: --scenario all|01|02|...
  config/
    env.toml                  # teamserver URL + operator credentials — GITIGNORED
    env.toml.example          # template with placeholders (callback_host commented)
    targets.toml              # test-machine SSH details — GITIGNORED
    targets.toml.example      # template with placeholders
  scenarios/
    01_auth.py                # login, token expiry, RBAC enforcement
    02_listeners.py           # HTTP/DNS/SMB create/start/stop/delete
    03_payload_build.py       # all format × arch combos, PE validation
    04_agent_linux.py         # deploy → checkin → command suite on Ubuntu
    05_agent_windows.py       # deploy → checkin → command suite on Windows 11
    06_file_transfer.py       # upload + download round-trip
    07_process_ops.py         # list, kill, inject
    08_screenshot.py          # screenshot capture + loot entry
    09_kerberos.py            # token operations
    10_pivot.py               # pivot chain dispatch
    11_loot_audit.py          # loot entries, audit log completeness
    12_rbac.py                # role enforcement across all endpoints
  lib/
    cli.py                    # subprocess wrapper for red-cell-cli
    deploy.py                 # SSH/SCP helpers (Linux + Windows)
    wait.py                   # poll helpers: wait_for_agent, wait_for_output
  PROMPTS/
    AGENT_TEST_PROMPT.md      # prompt for AI-agent-driven test runs
  KNOWN_FAILURES.md           # diagnostic shortcuts for the autotest agent
                              # — match new failures here before investigating
```

## Running

```bash
cd automatic-test

# Run all scenarios against both targets
python3 test.py --scenario all

# Run a single scenario
python3 test.py --scenario 04

# Dry-run (validate config only, no actual deployment)
python3 test.py --dry-run
```

## Target machines

| Target | OS | Deploy method |
|--------|----|---------------|
| `linux-test` | Ubuntu Desktop (latest LTS) | SSH + SCP |
| `windows-test` | Windows 11 | SSH (OpenSSH for Windows) |

Connection details live in `automatic-test/config/targets.toml` (gitignored).
See `automatic-test/config/targets.toml.example` for the required fields.

Teamserver URL, operator credentials, and the host-specific `callback_host`
live in `automatic-test/config/env.toml` (gitignored). `test.py` auto-seeds
it from `env.toml.example` on first run, but `callback_host` must be set
manually before scenarios that deploy agents to remote targets will pass.

For test-machine SSH setup (Ubuntu / Windows 11), see `docs/setup.md` §6.

## Manual test plan

A checklist-style test plan for manual validation lives in `docs/test-plan.md`.
It covers listeners, payload generation, agent check-in, command dispatch, events,
loot / audit, stability limits, and screen-stream performance.
