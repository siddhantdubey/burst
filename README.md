# Burst

Run a command once or fan it out across local, SSH, or [Boat](https://boat.dev) workers. One Rust binary, no daemon.

```sh
cargo install --git https://github.com/siddhantdubey/burst --locked

burst run -- cargo test
burst map --empty -j 8 -w 2 -- echo 'job {i}'
burst map --ssh buildbox -j 20 -w 4 -- python3 simulate.py --seed '{i}'
burst run --boat --from my-snapshot -- cargo bench
```

`-j` sets the task count and `-w` limits parallel workers. Each task gets a zero-based `BURST_INDEX` and a `BURST_OUT` directory. Write files there to keep them alongside stdout, stderr and the exit code.

```sh
burst status
burst logs <id> 3      # tail task 3
burst collect <id>     # print the local results directory
burst stop <id>        # request cancellation
burst costs <id>       # reported Boat usage
```

Local `run` uses your current directory. Maps and remote runs snapshot tracked files below it, including unstaged edits. Use `--untracked` to include non-ignored extras or `--empty` to skip the snapshot. Each task gets a fresh copy. Use trusted code and hosts. Check what you upload. Symlinks and submodules are unsupported.

Requires Unix and Git for snapshots. Remote workers need tar and GNU timeout. SSH uses your OpenSSH config. Boat uses the signed-in Boat CLI and incurs usage charges. Cancellation is best effort remotely. Keep Burst running until it finishes.

Use `--json` for scripting and `--timeout` for a per-task limit in seconds. Results stay under `~/.burst` or `BURST_HOME`.

[Unlicense](LICENSE)
