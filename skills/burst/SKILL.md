---
name: burst
description: Use the Burst CLI to split independent tests, fan out file-processing jobs or parameter sweeps, and diagnose or resume existing Burst runs. Use when the user wants parallel execution or asks about a Burst job.
---

# Burst

Keep the run ID and use `--json` for machine-readable output. Check `burst --version` if command support is uncertain.

## Choose the work

- Preview `burst plan --json -- pytest -q` or `burst plan --json -- node --test`. Check `files` and `reason` against the intended suite. Only split files that can run independently. Use `burst run -- COMMAND...` for shared fixtures, custom collection or ordered work.
- Run the reviewed command with `burst auto -w 4 --json -- pytest -q`. For custom file jobs use `burst auto --each 'inputs/*.json' --json -- python3 process.py '{file}'`. Keep the filename in its own argument.
- Use `burst map -j 16 -w 4 --json -- python3 simulate.py --seed '{i}'` for indexed work. Each task gets a fresh snapshot and zero-based `BURST_INDEX`. Write durable artifacts under `$BURST_OUT`. Start with `--canary` when setup is uncertain.
- Maps, auto and remote runs use tracked files below the working directory including local edits. Check `burst files --json`. Include needed non-ignored extras with `--untracked`, or use `--empty` for jobs requiring no source. A local plain `run` uses the current directory.

## Follow through

For a long job add `--detach`. Use `burst wait ID --timeout 30 --json` and check `state`. Exit 124 with a running state means the wait expired. The job continues. Use `burst stop ID` for cancellation.

Read `burst status ID --json` for `failed_files`, `failed_indices`, `errors` and progress. Inspect the relevant failure with `burst logs ID INDEX --bytes 8192 --json`. `burst collect ID` prints the local tasks directory. Use `--expect report.json` for required outputs. Check `burst artifacts ID --verify --json` and look in `INDEX/out/` for artifacts. Use `burst verify ID` before applying results to an edited checkout.

Only retry repeatable work. `--retries 2` retries exit 75. A transport failure can leave the command running remotely. `--resumable` stores argv and the original source locally. Keep secrets out of arguments. `burst resume ID` reuses those inputs, so start a new run to test a fix.

## Remote workers

Stay local unless remote execution and the destination are authorized. Review the upload, including tracked secrets. `burst pool list --json` lists existing pools. Use `--pool NAME` to select one or `--compare NAME` on auto to choose by observed timings. A pool's `$BURST_CACHE` persists across jobs.

Creating Boat workers and resuming one-off Boat runs can incur charges. Check the approved scope and `burst budget status --json` before launching. A configured budget alone grants no authorization. Report any outstanding sandboxes or cleanup errors alongside the run ID, results and artifact paths.
