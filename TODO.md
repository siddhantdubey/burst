# Burst to-do list

Checkpoint on 2026-12-16 at [4b7de3a](https://github.com/siddhantdubey/burst/commit/4b7de3ac910afcec0382bbe26c18a0fde6f16b3c). All seven original improvements have working implementations. The next feature is a batch of different named commands sharing one snapshot.

## Done

### Running and recovering work

- [x] Publish the Rust CLI, [Unlicense](LICENSE), [quick start](README.md) and Linux/macOS CI.
- [x] Run individual commands and indexed maps locally, over SSH or on Boat. Limit concurrency, isolate workspaces, preserve arguments and collect logs, exit codes and outputs.
- [x] Gate fan-out with `--canary`, stop dispatch with `--fail-fast` and opt into bounded retries for selected exit codes. Keep every attempt's evidence.
- [x] Detach jobs, wait for the real exit code, cancel a run and detect interrupted drivers. Prevent concurrent resumes.
- [x] Save arguments and inputs only for opt-in replay. Resume from the original snapshot, skipping successful tasks whose outputs still verify.
- [x] Record failed indices and filenames, expose bounded log tails and return machine-readable summaries.
- [x] Require output files with `--expect`. Save per-task manifests and recheck outputs with `burst artifacts ID --verify`.

### Files, workers and spending

- [x] Preview Git inputs, include working-tree edits, honor `.burstignore`, opt into untracked files and detect stale results with `burst verify`.
- [x] Use streaming BLAKE3 file fingerprints and keep verification compatible with earlier SHA-256 manifests.
- [x] Lease named local, SSH and Boat pools across processes. Keep a separate `BURST_CACHE` per slot and refuse to close a busy pool.
- [x] Reuse SSH connections and transfer changes, deletions and mode changes. Skip unchanged source uploads and fall back to a full refresh when the remote marker is missing.
- [x] Bound helper processes, recover remote exit codes from the result archive and retry a failed download without rerunning the command.
- [x] [Reserve Boat capacity and costs](docs/budget.md) before launching a batch. Share limits on starts, workers, seconds and estimated USD across processes using one local `BURST_HOME`. Retain uncertain reservations for reconciliation.

### Planning and agent workflows

- [x] [Preview and run parallel work](docs/planning.md) for conventional pytest and Node tests, plus custom `--each` file patterns. Preserve unsupported invocations as a single task.
- [x] Compare local execution with an explicitly named pool using recent successful timings. Prefer local execution without enough evidence. Start historically slow files first while preserving stable indices.
- [x] Embed the [Burst skill](skills/burst/SKILL.md) and provide [Codex and Claude Code installers](docs/agents.md) with user and project scopes, a check mode and protection for local edits.

## Verified at this checkpoint

- [x] All 40 tests passed locally. Formatting, Clippy and tests passed on [Ubuntu and macOS CI](https://github.com/siddhantdubey/burst/actions/runs/49934576634).
- [x] Ran real pytest and Node suites, identified a deliberately failing file and verified the fixed suite.
- [x] Exercised real loopback OpenSSH with two workers, cache reuse, incremental transfer, partial artifacts after a timeout and placement decisions in both directions. Closed the test pools and server.
- [x] Used a fake Boat CLI for launch, reuse, cleanup, dropped connections, stalled transfers and budget tests. Only one of 12 competing processes launched under a one-start cap. No paid workers were started.
- [x] Validated the skill and tested both installers in temporary directories, including customized files and symlinks.
- [x] Ran the [SSH benchmark](bench/ssh.py) after the hashing improvement at `8f78c88`. For a 16 MiB loopback fixture, seven-run medians were 817 ms on the original CLI, 443 ms for a new one-off run, 168 ms for a warm pool with one edit and 131 ms unchanged. Source uploads fell from 16,779,776 bytes to 3,072 and zero. These measurements cover this fixture and machine only.

## Next up

- [ ] **Support mixed command batches.** Let `plan` and `auto` accept an explicit JSON file of named commands with argument arrays, required outputs and optional timeouts. Capture inputs once. Keep names and indices stable in logs, status and resume. No batch-file implementation has started.
- [ ] **Catch bad batches before provisioning.** Validate names, paths, timeouts and shell syntax where supported. Preview input size, worker count, maximum requested lifetime and budget impact without launching anything.
- [ ] **Handle contention.** Offer a bounded, cancellable wait for busy pool slots. Today an explicit pool request fails when all slots are busy. Test two agents submitting and cancelling concurrently.
- [ ] **Make failures easier to act on.** Return the first useful error, task name, artifact verification and cleanup state together. Define a consistent JSON error response for failures before a run starts.

## Before a release

- [ ] Reinstall from the public Git URL into a clean prefix and run every quick-start example against the final binary. Check actual skill discovery in fresh Codex and Claude Code sessions.
- [ ] Automate the loopback SSH smoke test. Exercise driver termination during sync, a lost worker, pool expiration, failed shutdown and recovery without duplicate execution. Remote cancellation remains best effort.
- [ ] With explicit authorization and a small spending cap, validate the real Boat CLI's provisioning events, usage reporting, expiry, shutdown and reconciliation. The USD limit is a local model based on supplied rates. Provider charges can differ.
- [ ] Benchmark representative CPU-heavy suites and large repositories against their native runners. Measure both cold and warm results, time to first failure and end-to-end completion. Investigate grouping tiny files when process startup dominates.
- [ ] Review custom test discovery, shared fixtures and missing dependencies. Make skipped coverage visible. Static filename matching cannot establish independence or full suite coverage.
- [ ] Add a storage usage report and safe pruning for finished runs, retained snapshots, logs, timing data and caches. Protect active runs and make deletion explicit.
- [ ] Keep the README short, document the remaining limits and prepare a versioned release with reproducible installation instructions.
