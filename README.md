# Burst

Run a command once or fan it out across local, SSH, or [Boat](https://boat.dev) workers. One Rust binary, no daemon.

```sh
cargo install --git https://github.com/siddhantdubey/burst --locked

burst run -- cargo test
burst plan -- pytest -q
burst auto -w 4 -- pytest -q
burst map --empty -j 8 -w 2 -- echo 'job {i}'
burst map --ssh buildbox -j 20 -w 4 -- python3 simulate.py --seed '{i}'
burst run --boat --from my-snapshot -- cargo bench
```

Use `burst skill install codex` or `burst skill install claude` for [agent integration](docs/agents.md).

`plan` previews [file-level parallelism](docs/planning.md) for pytest, Node tests and custom file patterns. `auto` runs the plan.

`-j` sets the task count and `-w` limits parallel workers. Each task gets a zero-based `BURST_INDEX` and a `BURST_OUT` directory. Write regular files there to keep them alongside stdout, stderr and the exit code. `--expect report.json` fails with exit 65 if an otherwise successful task leaves that file out. Repeat the option for multiple files.

```sh
burst files            # inspect inputs before uploading
burst verify <id>      # compare current files with the captured snapshot
burst status
burst logs <id> 3      # tail task 3
burst artifacts <id> --verify   # recheck recorded output contents
burst collect <id>     # print the local results directory
burst stop <id>        # request cancellation
burst costs <id>       # reported Boat usage
```

Use `--canary` to try task 0 before launching more workers. `--fail-fast` stops dispatch after a failure. For repeatable work, `--retries 2` retries temporary exits (75) twice. Set `--retry-on 75,124` to include timeouts. `--retry-transport` opts into rerunning remote commands whose outcome may be unknown. Each attempt has a one-based `BURST_ATTEMPT`. Earlier outputs stay under `attempts/<task>/<attempt>` in the run directory.

Use `--detach` to get the run ID immediately after snapshotting. `burst wait <id>` returns the exit code. A wait timeout of `--timeout 5` returns 124 and leaves the job running.

For repeatable batches, `--resumable` keeps the original arguments and snapshot on disk. Avoid secrets in arguments. `burst resume <id>` uses that snapshot and the current environment. It skips successful tasks whose output files still match. Resuming can start new paid workers.

Local `run` uses your current directory unless isolated with `--empty` or `--resumable`. Maps and remote runs snapshot tracked files below it, including unstaged edits. Use `--untracked` to include non-ignored extras or `--empty` to skip the snapshot. A .burstignore file in the working directory applies Git-style exclusions. Each task gets a fresh copy. Use trusted code and hosts. Check what you upload. Symlinks and submodules are unsupported.

Named pools keep a private `BURST_CACHE` directory per worker across runs. Tasks still get fresh workspaces. Pick a separate pool for each trust boundary. Busy slots stay leased to the current run. A remote slot receives only changed files after its initial upload. The JSON summary reports source archive bytes in `uploaded_bytes` and each worker’s `sync` mode.

```sh
burst pool create build --ssh buildbox -w 2    # or --local
burst run --pool build -- sh -c 'CARGO_TARGET_DIR="$BURST_CACHE" cargo test'
burst auto --compare build -- pytest -q        # use recorded local and pool times
burst pool list
burst pool close build                         # deletes caches
```

`burst pool create vm --boat --from my-snapshot --ttl 900` starts paid workers immediately. Close them when finished. TTL is in seconds. Use `burst budget set --workers 2 --starts 10 --seconds 7200` to [share limits across agent sessions](docs/budget.md).

Requires Unix and Git for snapshots. Remote workers need tar and GNU timeout. SSH uses your OpenSSH config and reuses a private connection for up to 60 idle seconds. Set `BURST_NO_MUX=1` to disable Burst’s connection sharing. See the [SSH benchmark](bench/ssh.py). Boat uses the signed-in Boat CLI and incurs usage charges. Cancellation is best effort remotely. Detached jobs still need the local machine running.

Use `--json` for scripting and `--timeout` for a per-task limit in seconds. Results stay under `~/.burst` or `BURST_HOME`.

[Unlicense](LICENSE)
