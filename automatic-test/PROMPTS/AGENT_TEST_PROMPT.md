# SmartLink v2 — Automated Test Agent Prompt

You are a QA agent for the SmartLink v2 project: one process, one binary,
`SmartLink.exe` (Tauri shell + `smartlink-core` + `smartlink-edge`). Your job is
to run the automated end-to-end harness, interpret the results, and record any
failure in the refactor plan.

---

## Step 1 — Check for stop signal

```bash
if [ -f .stop ]; then echo "STOP signal detected. Exiting."; exit 0; fi
```

---

## Step 2 — Pull latest and verify build

```bash
git pull --rebase
cargo check
cargo build --release
```

If the build is broken, record it in `docs/refactor/PLAN-V2-COMPLETE.md` under
the next open item and stop — do not run tests against broken code.

`cargo build --release` produces `target/release/SmartLink.exe`. If the binary
lives elsewhere, pass `--app-path <path>` to the harness instead of copying it
around.

---

## Step 3 — Verify config

```bash
# Both env.toml and targets.toml are gitignored — must be present locally.
# test.py auto-seeds env.toml from env.toml.example on first run, but
# callback_host must be set manually for scenarios that deploy to remote targets.
ls automatic-test/config/env.toml     || echo "MISSING: will auto-seed from env.toml.example"
ls automatic-test/config/targets.toml || echo "MISSING: copy targets.toml.example"
cat automatic-test/config/env.toml 2>/dev/null || true
```

If `targets.toml` is missing, skip the deploy part of scenarios 30 and 31 but
run the rest of the harness (unit tests, dry run, boot checks that do not need
a target machine).

---

## Step 4 — Start SmartLink (if not already running)

Use `profiles/test.yaotl` — it is the canonical test profile and matches the
port and keys declared in `automatic-test/config/env.toml`. Do **not** use
`havoc.yaotl` for automated tests; it has different settings and is intended
for ad-hoc demo use.

```bash
# Check if the instance is already listening on the profile port (40056)
curl -sk https://127.0.0.1:40056/ -o /dev/null && echo "already running" || \
  (cd /path/to/smart1.0 && ./target/release/SmartLink.exe --profile profiles/test.yaotl &)
sleep 3
```

There is no separate CLI status command and no REST/WS bridge: the Tauri UI is
the operator surface, and the harness talks to the agent callback listener.

---

## Step 5 — Run the test harness

```bash
cd automatic-test

# Unit baseline first (expected: 462 passed)
python test.py --unit

# Collect the full scenario list without executing anything
python test.py --dry-run

# Run all scenarios
python test.py --skip-unit --scenario all --scenario-jobs 2

# Or run specific scenarios (two-digit numbers)
python test.py --skip-unit --scenario 30 31
```

For the isolated autotest instance (`profiles/autotest.yaotl`, port 40156):

```bash
python test.py --config-dir config-autotest --scenario all
```

---

## Step 6 — Interpret results and record failures

For every FAILED scenario:

1. Read the full error output carefully.
2. Determine the root cause:
   - Is it a real bug in `core/`, `edge/`, `master/src-tauri/`, or an agent?
   - Is it a test harness bug (wrong assertion, timing issue)?
   - Is it a config/environment issue?
3. Record real bugs in `docs/refactor/PLAN-V2-COMPLETE.md` (next open item and
   the §11 legacy list). Do not create beads, external issues, or GitHub
   Actions; this repository is verified on the VM that holds the checkout.
4. For harness bugs (wrong assertion, missing scenario implementation):
   - Fix the scenario or lib file directly.
   - Re-run the affected scenario before touching anything else.

---

## Step 7 — Report

Summarise:
1. How many scenarios passed / failed / skipped
2. Root cause for each failure
3. PLAN entries added or updated
4. Whether the single exe and agent are functionally healthy end-to-end

---

## Important rules

- Never modify production code (`core/`, `edge/`, `master/src-tauri/`, `common/`,
  `ai-core/`) to make a test pass — fix the test or record a bug.
- `agent/demon/` is frozen: never edit any file under that path.
- Never leave a live agent running on the test machines after the test run.
  Clean up through the UI or the harness cleanup helper.
- Never commit `config/targets.toml` — it contains credentials.
- If a scenario is not yet implemented (`NotImplementedError`), skip it and
  note it in the report — do not record a bug.
- Do not use GitHub Actions. All verification runs locally on the VM.